// Redis connection URLs: parse a pasted `redis://` or `rediss://` one and write a saved
// connection's (never its password). The rules are those of the Redis spec (§4 "URL", R13,
// R14) and of plan redis-01, Task 2:
//
//   redis[s]://[user[:password]@]host[:port][/db][?sslmode=…&ssh=…&ssh-auth=…][#insecure]
//
// A refusal never repeats any part of the URL: a URL that does not parse may hold a password
// anywhere (a raw "/" or "@" in it moves every other part).
import { tlsRisk } from "./ssl";
import { strings } from "./strings";
import type { ConnectionConfig, SshAuth, SshSettings, SslMode } from "./types";
import {
  bracket,
  decode,
  droppedParam,
  holdsSecretParam,
  NOT_A_HOST,
  parseSsh,
  parseSshAuth,
  rawAtAfterHost,
  sshQuery,
  userInfoEnd,
  withSshAuth,
} from "./urlParts";

export const REDIS_DEFAULT_PORT = 6379;
/** The highest database index a Redis server can have (its `databases` setting is an int). */
export const REDIS_MAX_DB = 2147483647;

const SCHEME = /^(rediss?):\/\//i;

/** `sslmode` values (libpq's names, as the other connection URLs) that are Redis modes. */
const FROM_SSLMODE: Record<string, SslMode> = {
  disable: "disable",
  require: "require",
  "verify-ca": "verifyCa",
  "verify-full": "verifyFull",
};
const TO_SSLMODE: Record<SslMode, string> = {
  disable: "disable",
  prefer: "verify-full",
  require: "require",
  verifyCa: "verify-ca",
  verifyFull: "verify-full",
};

/**
 * The database index written in `text`: ASCII digits only, 0 to `REDIS_MAX_DB`. Null for
 * anything else (empty, a sign, a fraction, another script's digits, too large).
 */
export function redisDbIndex(text: string): number | null {
  if (!/^[0-9]+$/.test(text)) return null;
  const digits = text.replace(/^0+(?=[0-9])/, "");
  if (digits.length > 10) return null;
  const n = Number(digits);
  return n <= REDIS_MAX_DB ? n : null;
}

/**
 * Whether `host` can be a Redis host at all: no "@", "/" nor white space (the rule of the
 * form's `hostProblem`). A URL written in a host field (`redis://user:password@host`,
 * `:password@host`) fails it, so that `toRedisUrl` never writes it.
 */
export const isRedisHost = (host: string): boolean => !/[@/\s]/.test(host);

/** `host`, `host:port`, `[v6]` or `[v6]:port` as [host, port]; null when malformed. */
function splitHost(entry: string): [string, number] | null {
  const m = /^(\[[0-9a-f:.]+\]|[^:[\]/@?#%\s]+)(?::([0-9]{1,5}))?$/i.exec(entry);
  if (!m) return null;
  const port = m[2] === undefined ? REDIS_DEFAULT_PORT : Number(m[2]);
  if (port < 1 || port > 65535) return null;
  return [m[1].replace(/^\[|\]$/g, ""), port];
}

/**
 * Where the user info of a Redis URL's text after the scheme ends (the index of its "@"),
 * or -1. The last "@" of the authority; when the authority has none and reads as a
 * `host[:port]`, there is no user info, whatever follows (`redis://cache:6379?ssh=me@bastion`:
 * that "@" belongs to the parameter). Only an authority that is not a host may be a
 * password cut short by a raw "/", "?" or "#" (`userInfoEnd`).
 */
function redisUserInfoEnd(rest: string): number {
  return userInfoEnd(rest, (authority) => splitHost(authority) !== null);
}

/**
 * A `redis://` or `rediss://` URL as the fields of a connection. The password comes apart
 * (for the password field, then the keyring) and is in no other part of the result; the
 * user `default` is the empty user. `rediss://` is TLS with the certificate and the host
 * name verified; `#insecure` (redis-rs) is "require"; `sslmode=` wins over both.
 *
 * Throws, with a message that holds no part of the URL, for: a URL that is not one, a
 * database that is not an index, `rediss://` with `sslmode=disable`, `sslmode=prefer`
 * (Redis has no opportunistic TLS). Parameters it does not know are named in `warnings`
 * (their values never), as is a mode that leaves a remote host unencrypted or unverified.
 */
export function parseRedisUrl(url: string): {
  patch: Partial<ConnectionConfig>;
  password: string | null;
  warnings: string[];
} {
  const invalid = () => new Error(strings.url.invalid);
  const text = url.trim();
  const scheme = SCHEME.exec(text);
  if (!scheme) throw invalid();
  const tlsScheme = scheme[1].toLowerCase() === "rediss";
  const afterScheme = text.slice(scheme[0].length);
  const at = redisUserInfoEnd(afterScheme);
  const userinfo = at >= 0 ? afterScheme.slice(0, at) : "";
  const m = /^([^/?#]*)(?:\/([^?#]*))?(?:\?([^#]*))?(?:#(.*))?$/.exec(afterScheme.slice(at + 1));
  const hostPort = m ? splitHost(m[1]) : null;
  if (!m || !hostPort) throw invalid();
  const [host, port] = hostPort;
  if (NOT_A_HOST.test(host)) throw invalid();

  const colon = userinfo.indexOf(":");
  const name = decode(colon >= 0 ? userinfo.slice(0, colon) : userinfo);
  const rawPassword = colon >= 0 ? userinfo.slice(colon + 1) : "";
  const password = rawPassword !== "" ? decode(rawPassword) : null;
  // A connection string's `;password=` in the user would be saved as the user (#483).
  if (holdsSecretParam(name)) throw new Error(strings.url.misplacedSecret);

  const path = m[2] ?? "";
  const index = path === "" ? 0 : redisDbIndex(path);
  if (index === null) throw new Error(strings.url.redisDatabase);
  // A raw "@" left after the host is a password cut short (#483): never a parameter or a fragment.
  if (rawAtAfterHost(path, m[3], m[4])) throw new Error(strings.url.rawAt);

  const warnings: string[] = [];
  let sslmode: SslMode | null = null;
  let ssh: SshSettings | null = null;
  let sshAuth: SshAuth | null = null;
  for (const [key, value] of new URLSearchParams(m[3] ?? "")) {
    if (key === "sslmode") {
      const lower = value.toLowerCase();
      if (lower === "prefer" || lower === "allow") throw new Error(strings.url.redisNoPrefer);
      const found = FROM_SSLMODE[lower];
      if (found) sslmode = found;
      else warnings.push(strings.url.invalidSslMode(value));
    } else if (key === "ssh") {
      ssh = parseSsh(value, warnings);
      if (!ssh) throw invalid();
    } else if (key === "ssh-auth") {
      sshAuth = parseSshAuth(value, warnings) ?? sshAuth;
    } else warnings.push(droppedParam(key));
  }
  ssh = withSshAuth(ssh, sshAuth, warnings);

  if (tlsScheme && sslmode === "disable") throw new Error(strings.url.redisTlsConflict);
  const insecure = m[4]?.toLowerCase() === "insecure";
  if (m[4] !== undefined && !insecure) warnings.push(strings.url.redisFragmentIgnored);
  if (insecure && !tlsScheme) warnings.push(strings.url.redisInsecureIgnored);
  // sslmode wins: a fragment it overrules is said (both saying "require" overrules nothing).
  else if (insecure && sslmode !== null && sslmode !== "require") warnings.push(strings.url.redisInsecureOverruled);
  const mode: SslMode = sslmode ?? (!tlsScheme ? "disable" : insecure ? "require" : "verifyFull");
  // What the form says under its SSL mode line, said here too: redis:// does not look unsafe.
  const risk = tlsRisk(host, ssh !== null, mode);
  if (risk) warnings.push(risk === "cleartext" ? strings.ssl.cleartextWarning : strings.ssl.unverifiedWarning);

  return {
    patch: {
      kind: "redis",
      host,
      port,
      user: name === "default" ? "" : name,
      database: index === 0 ? null : String(index),
      sqlitePath: null,
      ssl: { mode, caFile: null, certFile: null, keyFile: null },
      ssh,
    },
    password,
    warnings: [...new Set(warnings)],
  };
}

/**
 * The URL of a Redis connection; it never contains a password. `rediss://` when TLS is on,
 * with `sslmode` only for a mode other than verify-full; no user for the default one, no
 * path for database 0. A host that is not one (`isRedisHost`: a URL typed in the host
 * field, with its password) is left out, never written.
 */
export function toRedisUrl(cfg: ConnectionConfig): string {
  // "prefer" is not a Redis mode: the form shows verify-full for it.
  const mode: SslMode = cfg.ssl.mode === "prefer" ? "verifyFull" : cfg.ssl.mode;
  const tls = mode !== "disable";
  const user = cfg.user && cfg.user !== "default" ? `${encodeURIComponent(cfg.user)}@` : "";
  const index = redisDbIndex(cfg.database ?? "");
  const db = index ? `/${index}` : "";
  const params: string[] = [];
  if (tls && mode !== "verifyFull") params.push(`sslmode=${TO_SSLMODE[mode]}`);
  params.push(...sshQuery(cfg.ssh));
  const query = params.length ? `?${params.join("&")}` : "";
  const name = cfg.host.trim();
  const host = isRedisHost(name) ? bracket(name) : "";
  return `${tls ? "rediss" : "redis"}://${user}${host}:${cfg.port}${db}${query}`;
}
