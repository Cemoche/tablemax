// MongoDB connection strings: parse a pasted one and write a saved connection's (never its
// password). The rules (TLS mapping, authSource, allowed and refused options) are the
// "Global Constraints" of docs/superpowers/plans/2026-10-19-tablemax-mongodb-01-read.md.
import { strings } from "./strings";
import type { ConnectionConfig, MongoAuth, MongoSettings, SslMode } from "./types";
import { bracket, decode, holdsSecretParam, NOT_A_HOST, paramName, rawAtAfterHost, userInfoEnd } from "./urlParts";

/** Advanced options that are kept (and the only ones saved) in `MongoSettings.options`. */
export const MONGO_ALLOWED_OPTIONS = [
  "readPreference",
  "readPreferenceTags",
  "maxStalenessSeconds",
  "appName",
  "connectTimeoutMS",
  "serverSelectionTimeoutMS",
  "socketTimeoutMS",
  "heartbeatFrequencyMS",
  "localThresholdMS",
  "maxPoolSize",
  "minPoolSize",
  "maxIdleTimeMS",
  "retryReads",
  "directConnection",
] as const;

/**
 * Options that make an import impossible. `authMechanism` is refused only for a value
 * other than SCRAM / PLAIN, and every `autoEncryption*` option is refused.
 */
export const MONGO_REFUSED_OPTIONS = [
  "authMechanismProperties",
  "tlsCertificateKeyFile",
  "tlsCertificateKeyFilePassword",
  "tlsAllowInvalidHostnames",
  "proxyHost",
  "proxyPort",
  "proxyUsername",
  "proxyPassword",
] as const;

/** The one advanced option that may repeat: each value is a tag set, in order of preference. */
export const MONGO_REPEATABLE_OPTION = "readPreferenceTags";

const DEFAULT_PORT = 27017;
const SCHEME = /mongodb(\+srv)?:\/\//i;
/** What MongoDB refuses in a database name (its Unix rules). */
const BAD_DATABASE = /[/\\. "$\0]/;
const CANONICAL = new Map<string, string>(
  [...MONGO_ALLOWED_OPTIONS, ...MONGO_REFUSED_OPTIONS].map((k) => [k.toLowerCase(), k]),
);
const MECHANISM: Record<string, MongoAuth> = {
  "SCRAM-SHA-1": "scramSha1",
  "SCRAM-SHA-256": "scramSha256",
  PLAIN: "plain",
};
const MECHANISM_NAME: Record<MongoAuth, string | null> = {
  default: null,
  scramSha1: "SCRAM-SHA-1",
  scramSha256: "SCRAM-SHA-256",
  plain: "PLAIN",
};

/** `host`, `host:port`, `[v6]` or `[v6]:port` as [host, port | null]; null when malformed. */
function splitHost(entry: string): [string, number | null] | null {
  const m = /^(\[[^\]]+\]|[^:[\]/@]+)(?::(\d{1,5}))?$/.exec(entry);
  if (!m) return null;
  const port = m[2] ? Number(m[2]) : null;
  if (port !== null && (port < 1 || port > 65535)) return null;
  return [m[1].replace(/^\[|\]$/g, ""), port];
}

/**
 * The host list of an authority without user info: every comma-separated entry a host[:port]
 * that no Host refuses (`NOT_A_HOST`; a "%" only in an IPv6 literal's zone).
 */
function hostList(authority: string): [string, number | null][] | null {
  const hosts = authority.split(",").map(splitHost);
  if (hosts.some((h) => h === null || NOT_A_HOST.test(h[0]) || (h[0].includes("%") && !h[0].includes(":")))) return null;
  return hosts as [string, number | null][];
}

/**
 * Whether the first raw "@" of `after` (what follows an authority without user info) ends a
 * password cut short by a raw "/", "?" or "#", as the Node.js driver reads it: in the path (a
 * database never holds one), a fragment, a parameter's name or the value of a parameter that
 * is not an option kept here. In a kept option's value it is the value's own
 * (`h:27017/?appName=a@b` is host `h`, #483).
 */
function atEndsPassword(after: string): boolean {
  const at = after.indexOf("@");
  if (at < 0) return false;
  const q = after.indexOf("?");
  if (q < 0 || at < q) return true;
  const before = after.slice(q + 1, at);
  const pair = before.slice(before.lastIndexOf("&") + 1);
  const eq = pair.indexOf("=");
  return eq < 0 || !CANONICAL.has(decode(pair.slice(0, eq)).toLowerCase());
}

/**
 * Where the password of a URI typed in the URI field ends (`mongoUriPassword`), as the Node.js
 * driver reads it: a host list followed by an "@" that belongs to a kept option's value has
 * none (#483); any other "@" after it ends a password cut short, which then leaves the field.
 */
const typedUserInfoEnd = (rest: string): number =>
  userInfoEnd(rest, (authority) => hostList(authority) !== null && !atEndsPassword(rest.slice(authority.length)));

/**
 * Where a MongoDB URI's user info ends when it is imported: as every other reader and the
 * start-up repair of saved connections (`store::user_info_end`, `user-info-cases.json`), a
 * host list has none; an "@" after it is refused (`rawAtAfterHost`), never guessed.
 */
const importUserInfoEnd = (rest: string): number => userInfoEnd(rest, (authority) => hostList(authority) !== null);

const isTrue = (v: string) => v.toLowerCase() === "true";

/**
 * Where the password of a MongoDB URI lies in `text`, as [start, end): from the ":" after
 * the user name to the "@" (both as `parseMongoUri` reads them); null when there is none.
 * The scheme may stand anywhere in `text` (a quoted or `NAME=` paste), and `text` need not
 * be a valid URI yet.
 */
export function mongoUriPassword(text: string): { start: number; end: number } | null {
  const scheme = SCHEME.exec(text);
  if (!scheme) return null;
  const from = scheme.index + scheme[0].length;
  const rest = text.slice(from);
  const at = typedUserInfoEnd(rest);
  const colon = at < 0 ? -1 : rest.slice(0, at).indexOf(":");
  return colon < 0 ? null : { start: from + colon, end: from + at };
}

/**
 * A password still being typed in the URI field (#651): before its "@" it cannot be told from a
 * host:port, so the text after the first ":" of the host part is taken for one as soon as it
 * cannot be a port: not 0 to 5 digits alone, nor 1 to 5 digits then a "," (the next host of a
 * list). `alice:s`, `host:2x`, `alice:,pw`; never `host:27017`, `h1:1,h2`, `[::1]:27017`.
 * Residuals: a password of up to 5 digits, or of digits then a ",", reads as a port (and a host
 * list) until more is typed. It runs to the end of the text (a raw "/", "?" or "#" may be in a
 * password, #483; before its "@" nothing after it is a usable host). As [start, end) of the
 * hidden text; null when there is none, or when `mongoUriPassword` finds the whole password.
 */
export function mongoUriPendingPassword(text: string): { start: number; end: number } | null {
  if (mongoUriPassword(text)) return null;
  const scheme = SCHEME.exec(text);
  if (!scheme) return null;
  const from = scheme.index + scheme[0].length;
  const authority = /^[^/?#]*/.exec(text.slice(from))![0];
  const hostFrom = authority.lastIndexOf("@") + 1;
  const host = authority.slice(hostFrom);
  if (host.startsWith("[")) return null;
  const colon = host.indexOf(":");
  if (colon < 0 || host.slice(0, colon).includes(",")) return null;
  if (/^(?:\d{0,5}$|\d{1,5},)/.test(host.slice(colon + 1))) return null;
  return { start: from + hostFrom + colon + 1, end: text.length };
}

export function parseMongoUri(uri: string): {
  patch: Partial<ConnectionConfig>;
  password: string | null;
  /** Options that are not kept. */
  ignored: string[];
  /** Options that make the import impossible. */
  refused: string[];
} {
  const invalid = () => new Error(strings.url.invalid);
  const text = uri.trim();
  const scheme = SCHEME.exec(text);
  if (!scheme || scheme.index !== 0) throw invalid();
  const srv = scheme[1] !== undefined;
  const afterScheme = text.slice(scheme[0].length);
  const at = importUserInfoEnd(afterScheme);
  const userinfo = at >= 0 ? afterScheme.slice(0, at) : "";
  // MongoDB's connection string needs the "/" before "?" (`mongodb://h/?appName=x`): without it,
  // `app:12?appName=x@host` would read as host `app`, port 12 (a password cut short, #483).
  const m = /^([^/?#]*)(?:\/([^?#]*)(?:\?([^#]*))?)?$/.exec(afterScheme.slice(at + 1));
  if (!m) throw invalid();
  // A raw "@" in the path, a parameter's name or the value of an option that is not kept is a
  // password cut short (`alice:12/cret@host`), never a database or an option (#483); %40 is one.
  if (rawAtAfterHost(m[2], m[3], "", (name) => CANONICAL.has(name.toLowerCase()))) throw new Error(strings.url.rawAt);
  const hosts = hostList(m[1]);
  if (!hosts) throw invalid();
  const [first, ...rest] = hosts;
  if (srv && (rest.length > 0 || first[1] !== null)) throw invalid();

  const colon = userinfo.indexOf(":");
  const user = decode(colon >= 0 ? userinfo.slice(0, colon) : userinfo);
  const password = colon >= 0 && userinfo.slice(colon + 1) !== "" ? decode(userinfo.slice(colon + 1)) : null;
  const database = decode(m[2] ?? "") || null;
  if (database !== null && BAD_DATABASE.test(database)) throw invalid();
  // A connection string's `;password=` in the user or the database would be saved (#483).
  if ([user, database ?? ""].some(holdsSecretParam)) throw new Error(strings.url.misplacedSecret);

  const ignored: string[] = [];
  const refused: string[] = [];
  const options: [string, string][] = [];
  let authSource: string | null = null;
  let mechanism: MongoAuth = "default";
  let replicaSet: string | null = null;
  let tls: boolean | null = null;
  let insecure = false;
  let caFile: string | null = null;
  const tlsOptions: string[] = [];
  for (const pair of (m[3] ?? "").split("&")) {
    if (pair === "") continue;
    const eq = pair.indexOf("=");
    const key = decode(eq >= 0 ? pair.slice(0, eq) : pair);
    const value = eq >= 0 ? decode(pair.slice(eq + 1)) : "";
    const lower = key.toLowerCase();
    if (lower === "tls" || lower === "ssl") tls = isTrue(value);
    else if (lower === "tlsinsecure" || lower === "tlsallowinvalidcertificates") {
      insecure ||= isTrue(value);
      if (isTrue(value)) tlsOptions.push(paramName(key));
    } else if (lower === "tlscafile") {
      caFile = value || null;
      if (caFile) tlsOptions.push(paramName(key));
    }
    else if (lower === "authsource") authSource = value || null;
    else if (lower === "replicaset") replicaSet = value || null;
    else if (lower === "authmechanism") {
      const found = MECHANISM[value.toUpperCase()];
      if (found) mechanism = found;
      else refused.push("authMechanism");
    } else if (lower.startsWith("autoencryption")) refused.push(paramName(key));
    else {
      const canonical = CANONICAL.get(lower);
      if (canonical === undefined) ignored.push(paramName(key));
      else if ((MONGO_REFUSED_OPTIONS as readonly string[]).includes(canonical)) refused.push(canonical);
      else {
        // A repeated option keeps its last value, as the drivers do (tag sets are a list).
        const before = options.findIndex(([k]) => k === canonical);
        if (before >= 0 && canonical !== MONGO_REPEATABLE_OPTION) options.splice(before, 1);
        options.push([canonical, value]);
      }
    }
  }

  // Any TLS option implies TLS; an explicit tls=false next to one is a conflict.
  if (tls === false) for (const k of tlsOptions) refused.push(strings.url.mongoTlsConflict(k));
  const enabled = tls ?? (srv || insecure || caFile !== null);
  const mode: SslMode = !enabled ? "disable" : insecure ? "require" : "verifyFull";
  const mongo: MongoSettings = {
    srv,
    extraHosts: rest.map(([h, p]) => `${bracket(h)}:${p ?? DEFAULT_PORT}`),
    authSource: authSource ?? (mechanism === "plain" ? "$external" : (database ?? "admin")),
    authMechanism: mechanism,
    replicaSet,
    options,
  };
  return {
    patch: {
      kind: "mongoDb",
      host: first[0],
      port: first[1] ?? DEFAULT_PORT,
      user,
      database,
      sqlitePath: null,
      ssl: { mode, caFile, certFile: null, keyFile: null },
      ssh: null,
      mongo,
    },
    password,
    ignored,
    refused,
  };
}

/** The connection string of a MongoDB connection; it never contains a password, nor a Host that is not one. */
export function toMongoUri(cfg: ConnectionConfig): string {
  const mongo: MongoSettings = cfg.mongo ?? {
    srv: false,
    extraHosts: [],
    authSource: null,
    authMechanism: "default",
    replicaSet: null,
    options: [],
  };
  // A Host that is not one (a URL or `user:password@host` typed in the field) is left out,
  // never written: the URI field shows this text (#483).
  const host = NOT_A_HOST.test(cfg.host.trim()) ? "" : bracket(cfg.host.trim());
  const primary = mongo.srv ? host : `${host}:${cfg.port}`;
  const hosts = [primary, ...mongo.extraHosts.filter((h) => !/[@/\s]/.test(h))].join(",");
  const user = cfg.user ? `${encodeURIComponent(cfg.user)}@` : "";
  const db = cfg.database ? encodeURIComponent(cfg.database) : "";
  const authSource =
    mongo.authSource ?? (mongo.authMechanism === "plain" ? "$external" : (cfg.database ?? "admin"));
  const q = (k: string, v: string) => `${k}=${encodeURIComponent(v)}`;
  const params = [q("authSource", authSource)];
  const mechanism = MECHANISM_NAME[mongo.authMechanism];
  if (mechanism) params.push(q("authMechanism", mechanism));
  if (mongo.replicaSet) params.push(q("replicaSet", mongo.replicaSet));
  const { mode } = cfg.ssl;
  params.push(mode === "disable" ? "tls=false" : "tls=true");
  if (mode === "require") params.push("tlsAllowInvalidCertificates=true");
  if (cfg.ssl.caFile && mode !== "disable") params.push(q("tlsCAFile", cfg.ssl.caFile));
  for (const [k, v] of mongo.options) params.push(q(k, v));
  return `mongodb${mongo.srv ? "+srv" : ""}://${user}${hosts}/${db}?${params.join("&")}`;
}
