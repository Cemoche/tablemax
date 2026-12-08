// Pure rules of the connection form: defaults, driver switches, SSL mode defaults and
// what is sent to the backend.
import {
  isPasswordRequired,
  isSshPassphraseRequired,
  isSshPasswordRequired,
} from "../../lib/errors";
import { MONGO_REPEATABLE_OPTION, mongoUriPassword } from "../../lib/mongoUri";
import { defaultSslMode, isLocalHost, sslModesFor } from "../../lib/ssl";
import { strings } from "../../lib/strings";
import {
  SWATCHES,
  type AppError,
  type ConnectionConfig,
  type DriverKind,
  type MongoSettings,
  type SshSettings,
  type SslMode,
} from "../../lib/types";

const DEFAULT_PORT: Record<DriverKind, number> = {
  postgres: 5432,
  mySql: 3306,
  mariaDb: 3306,
  sqlite: 0,
  sqlServer: 1433,
  mongoDb: 27017,
  redis: 6379,
};

/** Does the driver take a client certificate and key? MongoDB and SQL Server take a CA file only. */
export const takesClientCert = (kind: DriverKind): boolean => {
  switch (kind) {
    case "postgres":
    case "mySql":
    case "mariaDb":
    case "sqlite":
    case "redis":
      return true;
    case "sqlServer":
    case "mongoDb":
      return false;
  }
};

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

/**
 * A loaded config as the form edits it. SQLite has no password: never keyring/ask (the
 * backend forces "none" too). A stored verify-ca on MySQL/MariaDB (unsupported there)
 * shows as verify-full, the closest stricter mode, instead of a blank select. A MongoDB
 * connection always has its MongoDB settings (the backend refuses one without).
 */
export const normalize = (c: ConnectionConfig): ConnectionConfig => {
  const withMongo = c.kind === "mongoDb" && !c.mongo ? { ...c, mongo: blankMongo() } : c;
  const out = withSslMode(withMongo, true);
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

/** The changes of switching `c` to the `kind` driver. */
export const driverPatch = (c: ConnectionConfig, kind: DriverKind): Partial<ConnectionConfig> => ({
  kind,
  port: DEFAULT_PORT[kind] || c.port,
  // "none" only exists for SQLite in this form: leaving SQLite restores the default.
  passwordMode:
    kind === "sqlite"
      ? "none"
      : c.kind === "sqlite" && c.passwordMode === "none"
        ? "keyring"
        : c.passwordMode,
  // The MongoDB settings exist on a MongoDB connection only.
  mongo: kind === "mongoDb" ? (c.mongo ?? blankMongo()) : null,
  // MongoDB and SQL Server take no client certificate (their forms have no field to clear one).
  ...(takesClientCert(kind) ? {} : { ssl: { ...c.ssl, certFile: null, keyFile: null } }),
});

/**
 * The SSL mode a connection starts with (and follows until the user picks one): SQL
 * drivers as `defaultSslMode`; MongoDB, which has no opportunistic TLS, disable on a local
 * host or through SSH and verify-full for a remote host or an SRV record (spec §5).
 */
export function defaultModeFor(c: ConnectionConfig): SslMode {
  if (c.kind !== "mongoDb") return defaultSslMode(c.host, c.ssh !== null);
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
 * (the closest stricter mode); MongoDB as `mongoMode`. The choice outlives what the driver
 * or the tunnel make of it: a verify-full that is require through SSH is verify-full again
 * once the tunnel is removed.
 */
export function withSslChoice(c: ConnectionConfig, choice: SslMode | null): ConnectionConfig {
  const mode = choice ?? defaultModeFor(c);
  const allowed =
    c.kind === "mongoDb" ? mongoMode(c, mode) : sslModesFor(c.kind).includes(mode) ? mode : "verifyFull";
  return allowed === c.ssl.mode ? c : { ...c, ssl: { ...c.ssl, mode: allowed } };
}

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
  return sslExplicit || c.ssl.mode !== defaultModeFor(c);
}

/** The user's SSL choice for `withSslChoice` in a config loaded into the form (`sslModePicked`). */
export const sslChoiceOf = (c: ConnectionConfig | null, sslExplicit: boolean): SslMode | null =>
  c && sslModePicked(c, sslExplicit) ? c.ssl.mode : null;

/**
 * Why the host of a SQL Server connection cannot be used, or null: `server\INSTANCE` names
 * an instance, which would have to be looked up on the server (SQL Browser, UDP 1434) and
 * is not supported yet. The backend refuses it too (`check_sqlserver_config_with`); the
 * form says it under the field and holds Save, Test and Connect, so the name goes nowhere.
 * The text is fixed: what to do instead, nothing of what was typed.
 */
export function sqlServerHostProblem(c: ConnectionConfig): string | null {
  return c.kind === "sqlServer" && c.host.includes("\\") ? strings.sqlServer.form.namedInstance : null;
}

/**
 * The config sent to the backend. The agent has no secret; key auth with no
 * passphrase typed nor stored (`stored` = the saved SSH settings) is an unencrypted
 * key ("none"), so Save does not ask for a passphrase the key does not have. A MongoDB
 * advanced option left without a value is not sent.
 */
export function forBackend(
  c: ConnectionConfig,
  stored: SshSettings | null,
  typedSshSecret: string | null,
): ConnectionConfig {
  if (c.kind === "sqlite") return c.ssh ? { ...c, ssh: null } : c;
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

/**
 * The subtitle of a connection row: `tag : host:port : database` (no database part when
 * there is none), `tag : path` for SQLite.
 */
export function connectionSubtitle(c: ConnectionConfig): string {
  const tag = strings.env[c.envTag] ?? c.envTag;
  const sep = strings.connections.subtitleSeparator;
  const where =
    c.kind === "sqlite"
      ? [c.sqlitePath]
      : [`${c.host}:${c.port}`, c.database];
  return [tag, ...where.filter((p): p is string => !!p)].join(sep);
}

/**
 * The form's draft after Import from URL…: the URL's fields over `c`. The connection keeps
 * who it is (id, name, colour, tag, group, safe mode); a draft without a name takes the
 * database (the file name for SQLite, else the host).
 */
export function withUrlImport(c: ConnectionConfig, imported: Partial<ConnectionConfig>): ConnectionConfig {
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
  if (next.name.trim()) return next;
  const name = next.kind === "sqlite" ? (next.sqlitePath?.split("/").pop() ?? "") : (next.database ?? next.host);
  return { ...next, name };
}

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
