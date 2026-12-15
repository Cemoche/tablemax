// Pure rules of the connection form: defaults, driver switches, SSL mode defaults and
// what is sent to the backend.
import {
  isPasswordRequired,
  isSshPassphraseRequired,
  isSshPasswordRequired,
} from "../../lib/errors";
import { HOST_REFUSED, splitCommaPort } from "../../lib/connectionUrl";
import { MONGO_REPEATABLE_OPTION, mongoUriPassword, mongoUriPendingPassword } from "../../lib/mongoUri";
import { redisDbIndex } from "../../lib/redisUrl";
import { bracket } from "../../lib/urlParts";
import { defaultSslMode, defaultSslModeFor, isLocalHost, sslModesFor } from "../../lib/ssl";
import { strings } from "../../lib/strings";
import {
  SWATCHES,
  type AppError,
  type ConnectionConfig,
  type DriverKind,
  type MongoSettings,
  type PasswordMode,
  type RedisSettings,
  type SshSettings,
  type SslConfig,
  type SslMode,
} from "../../lib/types";

const DEFAULT_PORT: Record<DriverKind, number> = {
  postgres: 5432,
  mySql: 3306,
  mariaDb: 3306,
  sqlite: 0,
  sqlServer: 1433,
  clickHouse: 8123,
  mongoDb: 27017,
  redis: 6379,
};

/**
 * Does the driver take a client certificate and key? MongoDB and SQL Server take a CA file
 * only. ClickHouse takes both (spec §4: its TLS is the shared `tls::rustls_client_config`).
 */
export const takesClientCert = (kind: DriverKind): boolean => {
  switch (kind) {
    case "postgres":
    case "mySql":
    case "mariaDb":
    case "sqlite":
    case "redis":
    case "clickHouse":
      return true;
    case "sqlServer":
    case "mongoDb":
      return false;
  }
};

/**
 * The port of ClickHouse's HTTP interface for a TLS mode (spec §4): 8123 for HTTP, 8443
 * for HTTPS. A new ClickHouse connection's port follows its mode while it is one of these
 * (`withClickHousePort`).
 */
export const clickHousePortFor = (mode: SslMode): number => (mode === "disable" ? 8123 : 8443);

/** 9000 and 9440: the ports of ClickHouse's native protocol, which TableMax does not speak (spec K1). */
export const isNativeClickHousePort = (port: number): boolean => port === 9000 || port === 9440;

/**
 * `next`, the draft after an edit of `prev`, with a ClickHouse port that follows the TLS
 * mode (spec §4): when the edit changed the mode (picked, or the default following host and
 * SSH) and the port was the previous mode's default, it becomes the new mode's; switching
 * to ClickHouse gives the port of the mode it lands on. A port the user typed (in this edit,
 * or any port that is not the previous mode's default) is never changed, and the port
 * never changes the mode. Other drivers are left alone.
 */
export function withClickHousePort(prev: ConnectionConfig, next: ConnectionConfig): ConnectionConfig {
  if (next.kind !== "clickHouse") return next;
  const port = clickHousePortFor(next.ssl.mode);
  if (next.port === port) return next;
  // Switching to ClickHouse: `driverPatch` gave the HTTP port.
  if (prev.kind !== "clickHouse") return next.port === DEFAULT_PORT.clickHouse ? { ...next, port } : next;
  if (next.port !== prev.port || next.ssl.mode === prev.ssl.mode) return next;
  return next.port === clickHousePortFor(prev.ssl.mode) ? { ...next, port } : next;
}

export const blankConnection = (): ConnectionConfig => ({
  id: "",
  name: "",
  color: SWATCHES[0],
  envTag: "local",
  kind: "postgres",
  host: "localhost",
  port: 5432,
  user: "",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: defaultSslMode("localhost", false), caFile: null, certFile: null, keyFile: null },
  ssh: null,
});

/** The MongoDB settings of a new MongoDB connection: one host, SCRAM, no option. */
export const blankMongo = (): MongoSettings => ({
  srv: false,
  extraHosts: [],
  authSource: null,
  authMechanism: "default",
  replicaSet: null,
  options: [],
});

/** The Redis settings of a new Redis connection (store.rs `RedisSettings::default`). */
export const blankRedis = (): RedisSettings => ({ separator: ":" });

/** Longest Redis key separator, in characters (manager.rs `REDIS_SEPARATOR_MAX_CHARS`). */
const REDIS_SEPARATOR_MAX_CHARS = 8;

/**
 * What is wrong with a Redis database field: it is an index (digits, 0 to 2^31 - 1), or
 * empty for database 0. Null when it is fine.
 */
export function redisDatabaseError(database: string | null | undefined): string | null {
  if (database === null || database === undefined || database === "") return null;
  return redisDbIndex(database) === null ? strings.redisForm.databaseInvalid : null;
}

/** What is wrong with a Redis key separator (spec R7): a backslash, or more than 8 characters. */
export function redisSeparatorError(separator: string): string | null {
  if (separator.includes("\\")) return strings.redisForm.separatorBackslash;
  return [...separator].length > REDIS_SEPARATOR_MAX_CHARS ? strings.redisForm.separatorTooLong : null;
}

/**
 * Why a Redis draft cannot be saved, tested or opened as it is (what the backend's
 * `check_redis_config` would refuse, said next to the field instead); null for a draft
 * that can, and for the other drivers. Its Host is checked with every engine's (`hostProblem`).
 */
export function redisProblem(c: ConnectionConfig): string | null {
  if (c.kind !== "redis") return null;
  return redisDatabaseError(c.database) ?? redisSeparatorError((c.redis ?? blankRedis()).separator);
}

/**
 * A loaded config as the form edits it. SQLite has no password: never keyring/ask (the
 * backend forces "none" too). A stored verify-ca on MySQL/MariaDB (unsupported there)
 * shows as verify-full, the closest stricter mode, instead of a blank select. A MongoDB
 * connection always has its MongoDB settings (the backend refuses one without), a Redis
 * one its Redis settings (the defaults when it was stored without). A stored ClickHouse
 * prefer is disable (`storedClickHouse`).
 */
export const normalize = (c: ConnectionConfig): ConnectionConfig => {
  const withMongo = c.kind === "mongoDb" && !c.mongo ? { ...c, mongo: blankMongo() } : c;
  const withRedis = withMongo.kind === "redis" && !withMongo.redis ? { ...withMongo, redis: blankRedis() } : withMongo;
  const out = withSslMode(storedClickHouse(withRedis), true);
  const noPassword = out.kind === "sqlite" && out.passwordMode !== "none";
  return noPassword ? { ...out, passwordMode: "none" } : out;
};

/**
 * Open SQLite file… (#117): a new, unsaved SQLite connection on `path`, named after the
 * file without its extension. The form shows it; nothing is stored until Save or Connect.
 */
export function sqliteFileDraft(path: string): ConnectionConfig {
  const file = path.split(/[\\/]/).pop() ?? "";
  const dot = file.lastIndexOf(".");
  const blank = blankConnection();
  return normalize({
    ...blank,
    ...driverPatch(blank, "sqlite"),
    name: dot > 0 ? file.slice(0, dot) : file,
    sqlitePath: path,
  });
}

/**
 * The password storage of `c` once it is a `kind` connection. "none" exists for SQLite
 * (always) and Redis (the default: most servers have no password) only: leaving one of
 * them with it restores the keyring.
 */
function passwordModeFor(c: ConnectionConfig, kind: DriverKind): PasswordMode {
  if (kind === "sqlite") return "none";
  if (kind === "redis") return c.kind === "redis" ? c.passwordMode : "none";
  // ClickHouse offers "none" too (its `default` user often has no password), and keeps it.
  if (kind === "clickHouse" && c.kind === "clickHouse") return c.passwordMode;
  const hadNone = (c.kind === "sqlite" || c.kind === "redis" || c.kind === "clickHouse") && c.passwordMode === "none";
  return hadNone ? "keyring" : c.passwordMode;
}

/**
 * The engines whose form offers the "none" storage (no password): SQLite (always none),
 * Redis and ClickHouse. The others' storage is the keyring or "ask".
 */
export const offersNoPassword = (kind: DriverKind): boolean =>
  kind === "sqlite" || kind === "redis" || kind === "clickHouse";

/** The changes of switching `c` to the `kind` driver. */
export const driverPatch = (c: ConnectionConfig, kind: DriverKind): Partial<ConnectionConfig> => ({
  kind,
  port: DEFAULT_PORT[kind] || c.port,
  passwordMode: passwordModeFor(c, kind),
  // The MongoDB settings exist on a MongoDB connection only.
  mongo: kind === "mongoDb" ? (c.mongo ?? blankMongo()) : null,
  // The Redis settings exist on a Redis connection only.
  redis: kind === "redis" ? (c.redis ?? blankRedis()) : null,
  // MongoDB and SQL Server take no client certificate (their forms have no field to clear one).
  ...(takesClientCert(kind) ? {} : { ssl: { ...c.ssl, certFile: null, keyFile: null } }),
  // A Redis database is an index, the others' a name: neither is carried to the other.
  ...((kind === "redis") !== (c.kind === "redis") ? { database: null } : {}),
});

/**
 * The SSL mode a connection starts with (and follows until the user picks one): SQL
 * drivers as `defaultSslMode`; MongoDB, which has no opportunistic TLS, disable on a local
 * host or through SSH and verify-full for a remote host or an SRV record (spec §5); Redis
 * and ClickHouse the same without SRV (`defaultSslModeFor`, mirror of `tls::default_ssl_mode_for`).
 */
export function defaultModeFor(c: ConnectionConfig): SslMode {
  if (c.kind !== "mongoDb") return defaultSslModeFor(c.kind, c.host, c.ssh !== null);
  if (c.ssh !== null) return "disable";
  return c.mongo?.srv || !isLocalHost(c.host) ? "verifyFull" : "disable";
}

/**
 * A MongoDB mode for `mode`: verify-ca becomes verify-full, prefer the default for the
 * host; through SSH verify-full becomes require (the certificate would be checked against
 * 127.0.0.1, `check_tunnel` refuses it).
 */
function mongoMode(c: ConnectionConfig, mode: SslMode): SslMode {
  const m = mode === "verifyCa" ? "verifyFull" : mode === "prefer" ? defaultModeFor(c) : mode;
  return m === "verifyFull" && c.ssh !== null ? "require" : m;
}

/**
 * `c` with the SSL mode of the user's `choice` (null: none, the default for its host and
 * SSH tunnel), as its driver supports it: verify-full instead of verify-ca on MySQL/MariaDB
 * (the closest stricter mode); MongoDB as `mongoMode`; Redis, which has no prefer, the
 * default for its host instead, and so does ClickHouse (a prefer carried over from another
 * driver must not land on plain HTTP: review of #558; a stored one is `storedClickHouse`'s).
 * The choice outlives what the driver or the tunnel make of it: a verify-full that is
 * require through SSH is verify-full again once the tunnel is removed.
 */
export function withSslChoice(c: ConnectionConfig, choice: SslMode | null): ConnectionConfig {
  const mode = choice ?? defaultModeFor(c);
  const allowed =
    c.kind === "mongoDb"
      ? mongoMode(c, mode)
      : sslModesFor(c.kind).includes(mode)
        ? mode
        : c.kind === "redis" || c.kind === "clickHouse"
          ? defaultModeFor(c)
          : "verifyFull";
  return allowed === c.ssl.mode ? c : { ...c, ssl: { ...c.ssl, mode: allowed } };
}

/**
 * A STORED ClickHouse config with prefer (written by hand: the backend refuses it) as the
 * disable the plan says it is (HTTP or HTTPS is the port, there is nothing to fall back to;
 * on a remote host the form then shows its clear-text warning, and its port is kept). Not
 * for a prefer carried over from another driver by a switch, which `withSslChoice` makes
 * the host's default.
 */
function storedClickHouse(c: ConnectionConfig): ConnectionConfig {
  return c.kind === "clickHouse" && c.ssl.mode === "prefer" ? { ...c, ssl: { ...c.ssl, mode: "disable" } } : c;
}

/**
 * The form's draft after an edit `p` of `prev`, under the user's SSL `choice`: the mode as
 * the driver supports it (`withSslChoice`), then a ClickHouse port that follows it
 * (`withClickHousePort`).
 */
export const editDraft = (prev: ConnectionConfig, p: Partial<ConnectionConfig>, choice: SslMode | null): ConnectionConfig =>
  withClickHousePort(prev, withSslChoice({ ...prev, ...p }, choice));

/** `withSslChoice` with the mode `c` holds as the choice (`picked`), or none. */
export const withSslMode = (c: ConnectionConfig, picked: boolean): ConnectionConfig =>
  withSslChoice(c, picked ? c.ssl.mode : null);

/**
 * Whether the SSL mode of a config loaded into the form counts as picked by the user
 * (kept as is) rather than following host and SSH (`defaultSslMode`): a URL draft that
 * stated it, or a mode other than the default for the config's host and tunnel. A
 * stored mode equal to the default keeps following, so editing the host of a local
 * "prefer" connection to a remote one switches it to verify-full.
 */
export function sslModePicked(c: ConnectionConfig | null, sslExplicit: boolean): boolean {
  if (!c) return false;
  const stored = storedClickHouse(c);
  return sslExplicit || stored.ssl.mode !== defaultModeFor(stored);
}

/** The user's SSL choice for `withSslChoice` in a config loaded into the form (`sslModePicked`). */
export const sslChoiceOf = (c: ConnectionConfig | null, sslExplicit: boolean): SslMode | null =>
  c && sslModePicked(c, sslExplicit) ? storedClickHouse(c).ssl.mode : null;

/** `server,` with no port after the comma (yet). */
const TRAILING_COMMA = /\s*,\s*$/;

/**
 * What SQL Server tools accept as a server and this form cannot use: `(local)`, `(localdb)…`
 * and `.`; `server\INSTANCE`, which would have to be looked up on the server (SQL Browser,
 * UDP 1434); a protocol prefix; a comma not followed by a port (`server,1433` itself is
 * fine: `tidyHost` makes it Host and Port; so is `server,` while its port is being typed,
 * which `tidyHost` reads as `server`).
 */
function sqlServerHostProblem(host: string): string | null {
  const t = strings.sqlServer.form;
  if (host === "." || host.startsWith("(")) return t.localAlias;
  if (host.includes("\\")) return t.namedInstance;
  if (/^(?:tcp|np|lpc|admin):/i.test(host)) return t.protocolPrefix;
  const named = host.replace(TRAILING_COMMA, "");
  if (named.includes(",") && splitCommaPort(named) === null) return t.commaPort;
  return null;
}

/**
 * Why the Host of `c` cannot be used, or null. The form says it under the field and holds
 * Save, Test and Connect, so the text goes nowhere: not to the store, not to a command.
 * A host with "@", "/" (so "://" too) or a space inside is a URL or `user:password@host`,
 * not a server: saved, its password would sit in the stored settings. Every message is
 * fixed text: what to do instead, nothing of what was typed.
 */
export function hostProblem(c: ConnectionConfig): string | null {
  if (c.kind === "sqlite") return null;
  const host = c.host.trim();
  // PostgreSQL's Host may be the directory of its Unix socket: a path, never a user info.
  if (c.kind === "postgres" && host.startsWith("/")) return /[@\p{Cc}]/u.test(host) ? strings.form.hostOnly : null;
  if (/[@/\s]/.test(host)) return strings.form.hostOnly;
  // SQL Server's own syntaxes first (`srv\INSTANCE` says to give the port), then what no
  // engine's Host holds: a backslash, ";", "?", "#", "=", "&" or a control character (#483).
  const sqlServer = c.kind === "sqlServer" ? sqlServerHostProblem(host) : null;
  return sqlServer ?? (HOST_REFUSED.test(host) ? strings.form.hostOnly : null);
}

/**
 * `c` with its Host as the form keeps it once typed (on leaving the field, and before the
 * config is sent): no space around it, and SQL Server's `server,1433` as Host and Port.
 */
export function tidyHost(c: ConnectionConfig): ConnectionConfig {
  if (c.kind === "sqlite") return c;
  const comma = c.kind === "sqlServer" ? splitCommaPort(c.host) : null;
  if (comma) return { ...c, ...comma };
  const trimmed = c.host.trim();
  const host = c.kind === "sqlServer" ? trimmed.replace(TRAILING_COMMA, "") : trimmed;
  return host === c.host ? c : { ...c, host };
}

/**
 * The config sent to the backend. The agent has no secret; key auth with no
 * passphrase typed nor stored (`stored` = the saved SSH settings) is an unencrypted
 * key ("none"), so Save does not ask for a passphrase the key does not have. A MongoDB
 * advanced option left without a value is not sent. A Redis database index goes in its
 * plain form ("007" is "7").
 */
export function forBackend(
  c: ConnectionConfig,
  stored: SshSettings | null,
  typedSshSecret: string | null,
): ConnectionConfig {
  if (c.kind === "sqlite") return c.ssh ? { ...c, ssh: null } : c;
  const index = c.kind === "redis" && c.database ? redisDbIndex(c.database) : null;
  if (index !== null && String(index) !== c.database) {
    return forBackend({ ...c, database: String(index) }, stored, typedSshSecret);
  }
  const sent = ([k, v]: [string, string]) => v.trim() !== "" || k === MONGO_REPEATABLE_OPTION;
  if (c.kind === "mongoDb" && c.mongo && !c.mongo.options.every(sent)) {
    const options = c.mongo.options.filter(sent);
    return forBackend({ ...c, mongo: { ...c.mongo, options } }, stored, typedSshSecret);
  }
  const ssh = c.ssh;
  if (!ssh) return c;
  const passphraseStored = stored?.auth === "key" && stored.secretMode === "keyring";
  const noSecret =
    ssh.auth === "agent" ||
    (ssh.auth === "key" && ssh.secretMode === "keyring" && typedSshSecret === null && !passphraseStored);
  return noSecret ? { ...c, ssh: { ...ssh, secretMode: "none" } } : c;
}

/** Inline text of a form error; a re-asked secret on Save means the identity was edited. */
export function errorText(err: AppError): string {
  if (isPasswordRequired(err)) return strings.form.passwordRequired;
  if (isSshPasswordRequired(err)) return strings.form.sshPasswordRequired;
  if (isSshPassphraseRequired(err)) return strings.form.sshPassphraseRequired;
  return err.message;
}

/** Longest host shown, in characters (a saved host is free text). */
const HOST_SHOWN_MAX = 64;
/** Hosts of a replica set named before "+N". */
const HOSTS_SHOWN = 2;

const validPort = (port: unknown): number | null =>
  typeof port === "number" && Number.isInteger(port) && port >= 1 && port <= 65535 ? port : null;

/**
 * One saved host as [host, port | null] for display, or null when nothing safe is left.
 * A host saved before validation existed may be a whole URI: the scheme, the user info
 * (everything up to the last "@", password included), the path and the options are dropped,
 * and a "user:word" with no "@" is refused, not printed.
 */
function shownHost(raw: unknown): [string, number | null] | null {
  if (typeof raw !== "string") return null;
  let s = raw.trim().replace(/^[a-z][a-z0-9+.-]*:\/\//i, "");
  const at = s.lastIndexOf("@");
  if (at >= 0) s = s.slice(at + 1);
  s = s.split(/[/?#,\s]/)[0] ?? "";
  let host = s;
  let port: number | null = null;
  const bracketed = /^\[([^\]]+)\](?::(\d{1,5}))?$/.exec(s);
  if (bracketed) {
    host = bracketed[1];
    port = bracketed[2] ? validPort(Number(bracketed[2])) : null;
  } else {
    const colons = s.split(":").length - 1;
    if (colons === 1) {
      const [h, tail] = s.split(":");
      if (!/^\d{1,5}$/.test(tail)) return null;
      host = h;
      port = validPort(Number(tail));
    } else if (/[[\]]/.test(s)) return null;
  }
  if (!host) return null;
  if (host.length > HOST_SHOWN_MAX) host = `${host.slice(0, HOST_SHOWN_MAX)}…`;
  return [host, port];
}

const hostText = ([host, port]: [string, number | null]) => `${bracket(host)}${port === null ? "" : `:${port}`}`;

/**
 * Where a saved connection points, for a label: `host:port`; the SRV name alone for a MongoDB
 * `+srv` connection (DNS gives host and port); IPv6 in brackets; the first two hosts of a MongoDB
 * replica set then `+N`. No port that is missing, zero or out of range. Never the user info of
 * a host that was saved as a URI. "" when there is nothing to show (SQLite, an empty host).
 */
export function connectionEndpoint(c: ConnectionConfig): string {
  if (c.kind === "sqlite") return "";
  const srv = c.kind === "mongoDb" && c.mongo?.srv === true;
  const first = shownHost(c.host);
  const hosts = first ? [hostText([first[0], srv ? null : (first[1] ?? validPort(c.port))])] : [];
  if (c.kind === "mongoDb" && !srv) {
    for (const extra of c.mongo?.extraHosts ?? []) {
      const h = shownHost(extra);
      if (h) hosts.push(hostText(h));
    }
  }
  const more = hosts.length - HOSTS_SHOWN;
  const shown = hosts.slice(0, HOSTS_SHOWN).join(", ");
  return more > 0 ? `${shown} ${strings.connections.moreHosts(more)}` : shown;
}

/**
 * The subtitle of a connection row: `tag : host:port : database` (no database part when
 * there is none; no port for MongoDB +srv connections), `tag : path` for SQLite.
 * A Redis database is named as in the sidebar: `db3`.
 */
export function connectionSubtitle(c: ConnectionConfig): string {
  const tag = strings.env[c.envTag] ?? c.envTag;
  const sep = strings.connections.subtitleSeparator;
  const index = c.kind === "redis" && c.database ? redisDbIndex(c.database) : null;
  const endpoint = connectionEndpoint(c);
  const where =
    c.kind === "sqlite"
      ? [c.sqlitePath]
      : [endpoint, index === null ? c.database : `db${index}`];
  return [tag, ...where.filter((p): p is string => !!p)].join(sep);
}

/**
 * The form's draft after Import from URL…: the URL's fields over `c`. The connection keeps
 * who it is (id, name, colour, tag, group, safe mode); a draft without a name takes the
 * database (the file name for SQLite, the host for Redis, else the host). A URL with a
 * `password` sets the storage to the keyring, where the Password field is: under "Ask each
 * time" the password would otherwise wait unseen in the form (`urlPasswordMovesStorage`
 * tells the form to say so). Redis only: without a password in the URL, a draft that
 * becomes a Redis connection has none (the Redis default), and a Redis draft keeps its storage.
 */
export function withUrlImport(
  c: ConnectionConfig,
  imported: Partial<ConnectionConfig>,
  password: string | null = null,
): ConnectionConfig {
  const next: ConnectionConfig = {
    ...c,
    ...imported,
    id: c.id,
    name: c.name,
    color: c.color,
    envTag: c.envTag,
    group: c.group,
    safeMode: c.safeMode,
  };
  // MongoDB settings belong to a MongoDB connection only.
  if (next.kind !== "mongoDb" && next.mongo) next.mongo = null;
  if (password !== null && next.kind !== "sqlite") next.passwordMode = "keyring";
  if (next.kind === "redis") {
    // The separator is a local choice, not in a URL.
    next.redis = (c.kind === "redis" ? c.redis : null) ?? blankRedis();
    if (password === null && c.kind !== "redis") next.passwordMode = "none";
  } else if (c.kind === "redis") {
    next.redis = null;
    if (next.passwordMode === "none" && next.kind !== "sqlite") next.passwordMode = "keyring";
  } else if (c.kind === "clickHouse" && next.passwordMode === "none" && !offersNoPassword(next.kind)) {
    // A ClickHouse draft without a password becomes an engine whose form has no "none".
    next.passwordMode = "keyring";
  }
  if (next.name.trim()) return next;
  const name =
    next.kind === "sqlite"
      ? (next.sqlitePath?.split("/").pop() ?? "")
      : next.kind === "redis"
        ? next.host
        : (next.database ?? next.host);
  return { ...next, name };
}

/** Did importing a URL with `password` over `c` change its password storage (`withUrlImport`)? */
export const urlPasswordMovesStorage = (
  c: ConnectionConfig,
  imported: Partial<ConnectionConfig>,
  password: string | null,
): boolean => password !== null && imported.kind !== "sqlite" && c.passwordMode !== "keyring";

/**
 * The form's draft after a MongoDB URI typed in its URI field: the URI's fields over `c`.
 * The URI has no SSH tunnel nor password storage, so the draft keeps its own; its TLS
 * mode is the URI's (as picked), made possible through the tunnel.
 */
export function withMongoUri(c: ConnectionConfig, patch: Partial<ConnectionConfig>): ConnectionConfig {
  const passwordMode = c.passwordMode === "none" ? "keyring" : c.passwordMode;
  return withSslMode({ ...c, ...patch, ssh: c.ssh, passwordMode }, true);
}

/**
 * A typed MongoDB URI without its password (the user info's part after ":"), so that the
 * URI field never shows one: the password goes to the password field. Works on a URI
 * that is not valid yet; null password when there is none.
 */
export function takeUriPassword(text: string): { text: string; password: string | null } {
  const span = mongoUriPassword(text);
  const raw = span ? text.slice(span.start + 1, span.end) : "";
  // No password yet: a ":" just typed after the user name stays where it is.
  if (!span || raw === "") return { text, password: null };
  let password = raw;
  try {
    password = decodeURIComponent(raw);
  } catch {
    // Kept as typed.
  }
  return { text: text.slice(0, span.start) + text.slice(span.end), password };
}

export const URI_MASK = "•";

/**
 * The hidden part of the URI field's text (#651), as [start, end): from after the ":" of a
 * password still waiting for its "@" to the end of the text. `maskFrom` is where the hidden
 * part of this text started after the last edit: once hidden, a part stays hidden (digits typed
 * there later included, and while it is empty) while its ":" is there and no "@" ended it; else
 * `mongoUriPendingPassword` decides (a never hidden `host:27017` stays in clear).
 */
export function uriHiddenSpan(text: string, maskFrom: number | null): { start: number; end: number } | null {
  if (mongoUriPassword(text)) return null;
  const sticky = maskFrom !== null && maskFrom > 0 && maskFrom <= text.length && text[maskFrom - 1] === ":" ? maskFrom : null;
  // The earlier of the two: a ":" typed in the credentials before a hidden part starts the
  // password there (the first ":" of the user info), so the text between the two is hidden too.
  // A ":" elsewhere (after a "/", "?" or "#", in an IPv6 "[…]", in the scheme) is no such
  // start: the rule finds none, and the hidden part stays where it was.
  const rule = mongoUriPendingPassword(text)?.start ?? null;
  const start = sticky === null ? rule : rule === null ? sticky : Math.min(sticky, rule);
  return start === null ? null : { start, end: text.length };
}

/** The URI field's text as shown: the hidden part a dot per UTF-16 unit, so positions match. */
export function maskUri(text: string, maskFrom: number | null): string {
  const span = uriHiddenSpan(text, maskFrom);
  return span ? text.slice(0, span.start) + URI_MASK.repeat(span.end - span.start) + text.slice(span.end) : text;
}

const isLow = (c: number) => c >= 0xdc00 && c <= 0xdfff;
const isHigh = (c: number) => c >= 0xd800 && c <= 0xdbff;

/** `i` moved off the middle of a surrogate pair of `text`, towards `dir`. */
function codePointBoundary(text: string, i: number, dir: -1 | 1): number {
  if (i > 0 && i < text.length && isLow(text.charCodeAt(i)) && isHigh(text.charCodeAt(i - 1))) return i + (dir < 0 ? -1 : 1);
  return i;
}

/** One edit of the URI field's real text: [start, end) replaced by `insert`. */
export interface UriEdit {
  start: number;
  end: number;
  insert: string;
}

/**
 * An edit of the URI field, applied to its real text (#651). The edit is known exactly (the
 * selection and the event's data), never guessed from the field's text. Its ends move outwards
 * to code-point boundaries (a dot is one UTF-16 unit: the caret can sit inside a pair). An
 * edit that removes the ":" before a hidden part removes the hidden part with it: shown again,
 * it would read as a host name, in clear. Returns the text, the new `maskFrom` and the caret.
 */
export function applyUriEdit(
  before: string,
  maskFrom: number | null,
  edit: UriEdit,
): { text: string; maskFrom: number | null; caret: number } {
  const start = codePointBoundary(before, Math.max(0, Math.min(edit.start, before.length)), -1);
  // A caret inside a pair goes before it; a range takes the whole pairs it cuts.
  let end = edit.end <= edit.start ? start : codePointBoundary(before, Math.max(start, Math.min(edit.end, before.length)), 1);
  const span = uriHiddenSpan(before, maskFrom);
  let from: number | null = null;
  if (span) {
    if (start < span.start && end >= span.start) end = Math.max(end, span.end);
    else if (end < span.start) from = span.start + edit.insert.length - (end - start);
    else from = span.start;
  }
  const text = before.slice(0, start) + edit.insert + before.slice(end);
  return { text, maskFrom: uriHiddenSpan(text, from)?.start ?? null, caret: start + edit.insert.length };
}

const dots = (text: string) => text.split(URI_MASK).length - 1;

/**
 * The last check of an edit of the URI field (#651), whatever computed it: the real text gains
 * no "•" the edit did not insert (a dot read back as text), and what is shown keeps one
 * character per real one (positions match). False: the edit is refused.
 */
export function uriEditIsSafe(before: string, after: string, insert: string, shown: string): boolean {
  return dots(after) <= dots(before) + dots(insert) && shown.length === after.length;
}

/** Where an edit of `inputType` at the selection [from, to) of `text` applies; null when it is not one handled here. */
export function uriEditOf(
  text: string,
  from: number,
  to: number,
  inputType: string,
  data: string | null,
): UriEdit | null {
  const word = /[\p{L}\p{N}_]/u;
  const cut = (start: number, end: number): UriEdit => ({ start, end, insert: "" });
  switch (inputType) {
    case "insertText":
    case "insertFromPaste":
    case "insertFromYank":
      return data === null ? null : { start: from, end: to, insert: data.replace(/[\r\n]+/g, "") };
    case "deleteByCut":
    case "deleteContent":
      return cut(from, to);
    case "deleteContentBackward":
      return from < to ? cut(from, to) : cut(codePointBoundary(text, Math.max(0, from - 1), -1), from);
    case "deleteContentForward":
      return from < to ? cut(from, to) : cut(from, codePointBoundary(text, Math.min(text.length, to + 1), 1));
    case "deleteWordBackward": {
      if (from < to) return cut(from, to);
      let i = from;
      while (i > 0 && !word.test(text[i - 1])) i--;
      while (i > 0 && word.test(text[i - 1])) i--;
      return cut(codePointBoundary(text, i, -1), from);
    }
    case "deleteWordForward": {
      if (from < to) return cut(from, to);
      let i = to;
      while (i < text.length && !word.test(text[i])) i++;
      while (i < text.length && word.test(text[i])) i++;
      return cut(to, codePointBoundary(text, i, 1));
    }
    case "deleteSoftLineBackward":
    case "deleteHardLineBackward":
      return cut(0, to);
    case "deleteSoftLineForward":
    case "deleteHardLineForward":
      return cut(from, text.length);
    default:
      return null;
  }
}

const WRAPPED = /^\s*(?:(?:export\s+)?[A-Za-z_][A-Za-z0-9_]*\s*=\s*)?(["'`]?)(mongodb(?:\+srv)?:\/\/[^\s"'`]*)\1\s*;?\s*$/i;

/**
 * The URI of a paste that wraps it in quotes or a `NAME=` line (a `.env` or shell line), or
 * the text itself when it is just a URI; null for anything else.
 */
export function unwrapMongoUri(text: string): string | null {
  return WRAPPED.exec(text)?.[2] ?? null;
}

/** The "Other hosts" field: comma-separated `host[:port]`, 27017 when no port is given. */
export function parseMongoHosts(text: string): string[] {
  return text
    .split(",")
    .map((h) => h.trim())
    .filter((h) => h !== "")
    .map((h) => (/:\d+$/.test(h.replace(/^\[[^\]]*\]/, "")) ? h : `${h}:27017`));
}

export const mongoHostsText = (hosts: string[]): string => hosts.join(", ");

/** A canonical text of a draft: keys sorted, an absent field the same as null. */
function canonical(v: unknown): string {
  if (v === undefined || v === null) return "null";
  if (Array.isArray(v)) return `[${v.map(canonical).join(",")}]`;
  if (typeof v === "object") {
    const o = v as Record<string, unknown>;
    const keys = Object.keys(o)
      .filter((k) => o[k] !== undefined && o[k] !== null)
      .sort();
    return `{${keys.map((k) => `${JSON.stringify(k)}:${canonical(o[k])}`).join(",")}}`;
  }
  return JSON.stringify(v);
}

/** Do two drafts hold the same settings (key order and null / absent fields aside)? */
export const sameDraft = (a: ConnectionConfig, b: ConnectionConfig): boolean => canonical(a) === canonical(b);

/**
 * What a Test, Save or Connect of `c` is about (#597): every setting that reaches the
 * server, as a comparable text. Not the ones that stay in the app (id, name, colour, tag,
 * group, safe mode). A message about an attempt holds the key of the draft it was made
 * with, and goes when the draft no longer has it.
 */
export function connectionKey(c: ConnectionConfig): string {
  const { id: _id, name: _name, color: _color, envTag: _tag, group: _group, safeMode: _safe, ...sent } = c;
  return canonical(sent);
}

/** TLS modes, weakest first (`store.rs` `tls_rank`). */
const TLS_RANK: Record<SslMode, number> = { disable: 0, prefer: 1, require: 2, verifyCa: 3, verifyFull: 4 };

/**
 * Whether `next` accepts a server that `stored` refused: a weaker mode, or another CA file
 * while `stored` verifies certificates. Mirror of `store.rs` `tls_weaker`, which decides;
 * the form only uses it to say why the password is asked again (#597).
 */
export const tlsWeaker = (stored: SslConfig, next: SslConfig): boolean =>
  TLS_RANK[next.mode] < TLS_RANK[stored.mode] ||
  (TLS_RANK[stored.mode] >= TLS_RANK.verifyCa && (next.caFile ?? null) !== (stored.caFile ?? null));

/**
 * The same login on the same servers: driver, host, port and user, and for MongoDB the
 * whole topology and the way the password is sent (SRV or not, the other hosts, the
 * authentication mechanism: PLAIN sends it in clear). A password typed for one is kept by
 * an Import from URL… that leaves them as they are (#597), dropped otherwise: it must not
 * go unseen to another server, nor in another way.
 */
export function sameAccount(a: ConnectionConfig, b: ConnectionConfig): boolean {
  const mongo = (c: ConnectionConfig) =>
    c.mongo ? canonical([c.mongo.srv, c.mongo.extraHosts, c.mongo.authMechanism]) : "null";
  return a.kind === b.kind && a.host === b.host && a.port === b.port && a.user === b.user && mongo(a) === mongo(b);
}

/**
 * `draft` moved onto `stored`, the connection as saved now (changed behind the form, the
 * toolbar's safe mode say): each field the user left as it was in `baseline` takes the
 * stored value, each field they edited keeps their value.
 */
export function rebaseDraft(
  draft: ConnectionConfig,
  baseline: ConnectionConfig,
  stored: ConnectionConfig,
): ConnectionConfig {
  const out: Record<string, unknown> = { ...stored };
  const keys = new Set([...Object.keys(draft), ...Object.keys(baseline), ...Object.keys(stored)]);
  const d = draft as unknown as Record<string, unknown>;
  const b = baseline as unknown as Record<string, unknown>;
  for (const k of keys) if (canonical(d[k]) !== canonical(b[k])) out[k] = d[k];
  return out as unknown as ConnectionConfig;
}
