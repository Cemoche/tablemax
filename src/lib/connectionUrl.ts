// Connection URLs: export a saved connection (never its password) and parse a pasted one.
import { parseMongoUri, toMongoUri } from "./mongoUri";
import { parseRedisUrl, toRedisUrl } from "./redisUrl";
import { defaultSslMode, defaultSslModeFor, isIpv6, isLocalHost, sslModesFor, tlsRisk } from "./ssl";
import { strings } from "./strings";
import type { ConnectionConfig, DriverKind, SshAuth, SshSettings, SslMode } from "./types";
import {
  bracket,
  decode,
  droppedParam,
  holdsSecretParam,
  isHostPort,
  NOT_A_HOST,
  parseSsh,
  parseSshAuth,
  rawAtAfterHost,
  sshQuery,
  userInfoEnd,
  withSshAuth,
} from "./urlParts";

const SCHEME: Record<DriverKind, string> = {
  postgres: "postgresql",
  mySql: "mysql",
  mariaDb: "mariadb",
  sqlite: "sqlite",
  sqlServer: "sqlserver",
  clickHouse: "clickhouse",
  mongoDb: "mongodb",
  redis: "redis",
};

const KIND: Record<string, DriverKind> = {
  postgres: "postgres",
  postgresql: "postgres",
  mysql: "mySql",
  mariadb: "mariaDb",
  sqlite: "sqlite",
  sqlserver: "sqlServer",
  mssql: "sqlServer",
};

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
 * The warning of a verify-ca that became verify-full, for the drivers without verify-ca
 * (`sslModesFor`); null for the others.
 */
function verifyCaWarning(kind: DriverKind): string | null {
  switch (kind) {
    case "mySql":
    case "mariaDb":
      return strings.url.verifyCaMysql;
    case "sqlServer":
      return strings.sqlServer.url.verifyCa;
    case "postgres":
    case "sqlite":
    case "clickHouse":
    case "mongoDb":
    case "redis":
      return null;
  }
}

const LIBPQ: Record<SslMode, string> = {
  disable: "disable",
  prefer: "prefer",
  require: "require",
  verifyCa: "verify-ca",
  verifyFull: "verify-full",
};

const FROM_LIBPQ: Record<string, SslMode> = {
  disable: "disable",
  prefer: "prefer",
  require: "require",
  "verify-ca": "verifyCa",
  "verify-full": "verifyFull",
};

const FROM_MYSQL: Record<string, SslMode> = {
  DISABLED: "disable",
  PREFERRED: "prefer",
  REQUIRED: "require",
  VERIFY_CA: "verifyCa",
  VERIFY_IDENTITY: "verifyFull",
};

/** The URL of a connection; it never contains a password. */
export function toConnectionUrl(cfg: ConnectionConfig): string {
  if (cfg.kind === "mongoDb") return toMongoUri(cfg);
  if (cfg.kind === "redis") return toRedisUrl(cfg);
  if (cfg.kind === "clickHouse") return toClickHouseUrl(cfg);
  const scheme = SCHEME[cfg.kind];
  if (cfg.kind === "sqlite") {
    return `${scheme}://${(cfg.sqlitePath ?? "").split("/").map(encodeURIComponent).join("/")}`;
  }
  const user = cfg.user ? `${encodeURIComponent(cfg.user)}@` : "";
  const db = cfg.database ? `/${encodeURIComponent(cfg.database)}` : "";
  const params: string[] = [];
  // verify-ca is not offered for MySQL/MariaDB nor SQL Server (the backend refuses it): a
  // legacy config exports verify-full, the mode its form shows and saves (connectionDraft
  // `normalize`).
  const mode = cfg.ssl.mode === "verifyCa" && verifyCaWarning(cfg.kind) !== null ? "verifyFull" : cfg.ssl.mode;
  // Omitted only for prefer on a local host or tunnel, where parsing restores it.
  if (!(mode === "prefer" && defaultSslMode(cfg.host, cfg.ssh !== null) === "prefer")) {
    params.push(`sslmode=${LIBPQ[mode]}`);
  }
  params.push(...sshQuery(cfg.ssh));
  const query = params.length ? `?${params.join("&")}` : "";
  return `${scheme}://${user}${bracket(cfg.host)}:${cfg.port}${db}${query}`;
}

/**
 * SQL Server's `server,port` (what SSMS and ADO connection strings write) as host and port,
 * or null when `host` is not that form: one comma, a host before it, a port from 1 to 65535
 * after it.
 */
export function splitCommaPort(host: string): { host: string; port: number } | null {
  const m = /^([^,]+),\s*(\d{1,5})$/.exec(host.trim());
  if (!m) return null;
  const port = Number(m[2]);
  const name = m[1].trim();
  return name !== "" && port >= 1 && port <= 65535 ? { host: name, port } : null;
}

/** What a pasted connection URL gives (`parseConnectionUrl`). */
export interface ParsedConnectionUrl {
  config: Partial<ConnectionConfig>;
  password: string | null;
  /** The URL carried a valid sslmode / ssl-mode (else the mode is just a default). */
  sslExplicit: boolean;
  warnings: string[];
}

/** The experimental engines whose URLs are taken (`AppFlags`); the stable ones always are. */
export interface UrlImportFlags {
  mongodb?: boolean;
  sqlserver?: boolean;
  redis?: boolean;
  clickhouse?: boolean;
}

/** A text that starts like a URL of any scheme (`scheme://`): it may carry `user:password@`. */
export const looksLikeUrl = (text: string): boolean => /^\s*[a-z][a-z0-9+.-]*:\/\//i.test(text);

/**
 * `r` with a note of the mode a remote URL without sslmode gets (verify-full, #567): a later
 * certificate refusal is then no surprise (#588).
 */
function withSslDefaultNote(r: ParsedConnectionUrl): ParsedConnectionUrl {
  if (r.sslExplicit || r.config.ssl?.mode !== "verifyFull") return r;
  return { ...r, warnings: [...r.warnings, strings.url.sslModeDefault(strings.ssl.modes.verifyFull)] };
}

/**
 * `text` as a connection to import, or why not: the one answer of Import from URL… and of a
 * URL pasted or dropped in the form's Host field. The URL of an experimental engine that is
 * off is refused before it is parsed, as any unknown scheme: nothing names the engine or its
 * flag (a `unix:` URL too, whose own message comes with Redis). No error text
 * holds any part of the URL's user, password or host.
 */
export function importConnectionUrl(
  text: string,
  flags: UrlImportFlags,
): { ok: ParsedConnectionUrl } | { error: string } {
  if (!flags.mongodb && /^\s*mongodb(\+srv)?:/i.test(text)) return { error: strings.url.invalid };
  if (!flags.sqlserver && /^\s*(sqlserver|mssql):/i.test(text)) return { error: strings.url.invalid };
  if (!flags.redis && /^\s*(?:rediss?(?:\+unix)?|unix):/i.test(text)) return { error: strings.url.invalid };
  if (!flags.clickhouse && /^\s*clickhouse:/i.test(text)) return { error: strings.url.invalid };
  try {
    return { ok: withSslDefaultNote(parseConnectionUrl(text)) };
  } catch (e) {
    return { error: e instanceof Error ? e.message : strings.url.invalid };
  }
}


/**
 * `text` (a URL of the engines `URL` reads) with a user info that holds a raw "/", "?" or "#"
 * percent-encoded, so that `URL` reads the password whole, as the Redis, ClickHouse and
 * MongoDB readers do (`userInfoEnd`); and the parts after the host as written, for
 * `rawAtAfterHost`. A `host:port` authority has no user info, whatever follows (#483).
 */
function withEncodedUserInfo(text: string): { source: string; path?: string; query?: string; fragment?: string } {
  const start = text.indexOf("://") + 3;
  const afterScheme = text.slice(start);
  const at = userInfoEnd(afterScheme, isHostPort);
  const authority = /^[^/?#]*/.exec(afterScheme)?.[0] ?? "";
  const userinfo = afterScheme.slice(0, Math.max(at, 0));
  const source =
    at >= 0 && !authority.includes("@")
      ? `${text.slice(0, start)}${userinfo.replace(/[/?#]/g, encodeURIComponent)}${afterScheme.slice(at)}`
      : text;
  const m = /^[^/?#]*(?:\/([^?#]*))?(?:\?([^#]*))?(?:#(.*))?$/.exec(afterScheme.slice(at + 1));
  return { source, path: m?.[1], query: m?.[2], fragment: m?.[3] };
}

export function parseConnectionUrl(input: string): ParsedConnectionUrl {
  const invalid = () => new Error(strings.url.invalid);
  const text = input.trim();
  // Unix sockets are not supported (Redis spec §3: a later step); said without repeating the URL.
  if (/^(?:rediss?\+)?unix:/i.test(text)) throw new Error(strings.url.unixRefused);
  const scheme = /^([a-z][a-z0-9+.-]*):\/\//i.exec(text)?.[1].toLowerCase();
  if (scheme === "mongodb" || scheme === "mongodb+srv") {
    const { patch, password, ignored, refused } = parseMongoUri(text);
    if (refused.length > 0) throw new Error(strings.url.mongoRefused(refused));
    // The TLS mode always comes from the URI's own rules, never from the host.
    return { config: patch, password, sslExplicit: true, warnings: ignored.map(droppedParam) };
  }
  if (scheme === "redis" || scheme === "rediss") {
    const { patch, password, warnings } = parseRedisUrl(text);
    // The scheme states the TLS mode (rediss:// or not): it never follows the host afterwards.
    return { config: patch, password, sslExplicit: true, warnings };
  }
  if (scheme === "clickhouse") return parseClickHouseUrl(text);
  const kind = scheme ? KIND[scheme] : undefined;
  if (!kind) throw invalid();
  const { source, path: rawPath, query: rawQuery, fragment: rawFragment } = withEncodedUserInfo(text);
  let url: URL;
  try {
    url = new URL(source);
  } catch {
    throw invalid();
  }
  const noSsl = { caFile: null, certFile: null, keyFile: null };
  if (kind === "sqlite") {
    const path = decode(url.pathname);
    // A file has no port: `sqlite://app:1234/…@…` is a password cut short, not a path (#483);
    // so is `sqlite://app:/…@…`: with an authority and no user info, a raw "@" in the path.
    if (!path || url.port) throw invalid();
    const authority = /^[^/?#]*/.exec(text.slice(text.indexOf("://") + 3))?.[0] ?? "";
    if (authority !== "" && !authority.includes("@") && rawAtAfterHost(rawPath, rawQuery, rawFragment)) {
      throw new Error(strings.url.rawAt);
    }
    const warnings = [...url.searchParams.keys()].map(droppedParam);
    return {
      config: { kind, sqlitePath: path, passwordMode: "none", ssl: { mode: "prefer", ...noSsl }, ssh: null },
      password: null,
      sslExplicit: false,
      warnings,
    };
  }
  // A raw "@" after the host is a password cut short (#483): never a database or a parameter.
  if (rawAtAfterHost(rawPath, rawQuery, rawFragment)) throw new Error(strings.url.rawAt);
  let host = url.hostname.replace(/^\[|\]$/g, "");
  if (!host) throw invalid();
  // The host, the user and the database are parts of the URL, never a connection string's
  // `;password=` (JDBC, ADO.NET): such a part would be saved as it is (#483).
  const user = decode(url.username);
  const database = decode(url.pathname.replace(/^\//, ""));
  if ([host, user, database].some(holdsSecretParam)) throw new Error(strings.url.misplacedSecret);
  // A "%" is an IPv6 literal's zone only (`[fe80::1%25eth0]`); elsewhere an encoded part of something else.
  if (NOT_A_HOST.test(host) || (host.includes("%") && !host.includes(":"))) throw invalid();
  let port = url.port ? Number(url.port) : DEFAULT_PORT[kind];
  if (kind === "sqlServer") {
    // `server,1433`: the port SQL Server tools write after a comma, not part of the name.
    const comma = splitCommaPort(host);
    if (comma && !url.port) ({ host, port } = comma);
    else if (host.includes(",")) throw invalid();
    // Port 0 is no port: the backend refuses it at Save, better said here.
    if (port < 1) throw invalid();
  }
  const noVerifyCa = verifyCaWarning(kind);
  const warnings: string[] = [];
  let mode: SslMode | null = null;
  let ssh: SshSettings | null = null;
  let sshAuth: SshAuth | null = null;
  for (const [key, value] of url.searchParams) {
    if (key === "sslmode" || key === "ssl-mode") {
      const found = key === "sslmode" ? FROM_LIBPQ[value.toLowerCase()] : FROM_MYSQL[value.toUpperCase()];
      if (found) mode = found;
      else if (key === "sslmode" && value.toLowerCase() === "allow") warnings.push(strings.url.sslAllowUnsupported);
      else warnings.push(strings.url.invalidSslMode);
    } else if (key === "ssh") {
      ssh = parseSsh(value, warnings);
      if (!ssh) throw invalid();
    } else if (key === "ssh-auth") {
      sshAuth = parseSshAuth(value, warnings) ?? sshAuth;
    } else warnings.push(droppedParam(key));
  }
  ssh = withSshAuth(ssh, sshAuth, warnings);
  const sslExplicit = mode !== null;
  if (mode === "verifyCa" && noVerifyCa !== null) {
    mode = "verifyFull";
    warnings.push(noVerifyCa);
  }
  const password = url.password ? decode(url.password) : null;
  return {
    config: {
      kind,
      host,
      port,
      ...(user ? { user } : {}),
      database: database || null,
      sqlitePath: null,
      ssl: { mode: mode ?? defaultSslMode(host, ssh !== null), ...noSsl },
      ssh,
    },
    password,
    sslExplicit,
    warnings,
  };
}

// ---- ClickHouse (plan 2026-12-08 ClickHouse step 1, Task 12; spec §4 "URL") ----
//
//   clickhouse://[user[:password]@]host[:port][/database][?sslmode=…&ssh=…&ssh-auth=…]
//
// Read strictly: a malformed %-escape, invalid UTF-8 or a control character is refused, not
// kept as written (the user and password go into HTTP headers). Only sslmode, ssh and
// ssh-auth are read; any other parameter (a server setting such as readonly=0 among them) is
// named in the warnings and dropped, so none can become a setting of the connection. No
// message repeats a part of the URL.

/** The ClickHouse modes by their `sslmode` names; prefer is read apart (it is disable). */
const CLICKHOUSE_SSLMODE: Record<string, SslMode> = {
  disable: "disable",
  require: "require",
  "verify-ca": "verifyCa",
  "verify-full": "verifyFull",
};

/** A raw character no URL holds: white space or a control character. */
const RAW_REFUSED = /[\s\p{Cc}]/u;
/**
 * What a Host never holds (the form's `hostProblem` says so under the field): a user info, a
 * path, a query or fragment, a parameter, a space, a backslash or a control character
 * (`NOT_A_HOST`, every engine since #483).
 */
export const HOST_REFUSED = NOT_A_HOST;
/** A control character in a decoded name (C0, DEL, C1): it would end up in a header or a query. */
const CONTROL = /\p{Cc}/u;

/**
 * `s` percent-decoded, strictly: null for a "%" not followed by two hex digits, or bytes that
 * are not UTF-8 (`decodeURIComponent` refuses overlong forms and encoded surrogates).
 */
function strictDecode(s: string): string | null {
  if (/%(?![0-9a-f]{2})/i.test(s)) return null;
  try {
    return decodeURIComponent(s);
  } catch {
    return null;
  }
}

/**
 * `host`, `host:port`, `[v6]` or `[v6]:port` of a ClickHouse URL: the host (an IPv6 literal
 * without its brackets) and the port's digits (undefined when there is none). Null when the
 * host is not one (an escape, an "@", a backslash or ";", a broken or non-IPv6 bracket) or
 * what follows it is not ":" and digits (then it may be a `user:password` cut short by a raw
 * "/", "?" or "#").
 */
function clickHouseAuthority(authority: string): { host: string; port: string | undefined } | null {
  const m = /^(?:\[([^\]]*)\]|([^:[\]/@?#%\\;]+))(?::([0-9]*))?$/.exec(authority);
  if (!m) return null;
  if (m[1] !== undefined && !isIpv6(m[1])) return null;
  return { host: m[1] ?? m[2], port: m[3] };
}

/**
 * Whether a raw "@" after the host is what is left of a password cut short by a raw "/", "?"
 * or "#" (`clickhouse://admin:1234/abc@host` reads as host `admin`, port 1234, database
 * `abc@host`): with no user info found, any raw "@" after the host; with one, a raw "@" in
 * the database or the fragment, or in the query outside an `ssh=` value (`ssh=me@bastion`).
 * Such a URL is refused, never guessed: what is read there would be saved or shown.
 */
function strayAt(hasUserInfo: boolean, path = "", query = "", fragment = ""): boolean {
  if (!hasUserInfo) return `${path}${query}${fragment}`.includes("@");
  if (path.includes("@") || fragment.includes("@")) return true;
  return query.split("&").some((pair) => !pair.startsWith("ssh=") && pair.includes("@"));
}

/** Where the user info of a ClickHouse URL ends (the index of its "@"), or -1 (`redisUserInfoEnd`'s rule). */
function clickHouseUserInfoEnd(rest: string): number {
  const authority = /^[^/?#]*/.exec(rest)?.[0] ?? "";
  const at = authority.lastIndexOf("@");
  if (at >= 0) return at;
  return clickHouseAuthority(authority) ? -1 : userInfoEnd(rest);
}

function parseClickHouseUrl(input: string): ParsedConnectionUrl {
  const invalid = () => new Error(strings.url.invalid);
  const t = strings.clickHouseForm;
  const text = input.trim();
  if (RAW_REFUSED.test(text)) throw invalid();
  const afterScheme = text.replace(/^clickhouse:\/\//i, "");
  const at = clickHouseUserInfoEnd(afterScheme);
  const userinfo = at >= 0 ? afterScheme.slice(0, at) : "";
  const m = /^([^/?#]*)(?:\/([^?#]*))?(?:\?([^#]*))?(?:#(.*))?$/.exec(afterScheme.slice(at + 1));
  const authority = m ? clickHouseAuthority(m[1]) : null;
  if (!m || !authority) throw invalid();
  if (strayAt(at >= 0, m[2], m[3], m[4])) throw new Error(t.urlRawAt);
  const { host } = authority;
  if (authority.port !== undefined && !/^[0-9]+$/.test(authority.port)) throw invalid();
  const statedPort = authority.port === undefined ? null : Number(authority.port);
  if (statedPort !== null && (statedPort < 1 || statedPort > 65535)) throw new Error(t.urlPort);
  // One database, no deeper path.
  const path = m[2] ?? "";
  if (path.includes("/")) throw invalid();

  /** A decoded name: refused for a bad escape, then for a control character. */
  const name = (raw: string): string => {
    const decoded = strictDecode(raw);
    if (decoded === null) throw new Error(t.urlEncoding);
    if (CONTROL.test(decoded)) throw new Error(t.urlControl);
    return decoded;
  };
  const colon = userinfo.indexOf(":");
  const user = name(colon >= 0 ? userinfo.slice(0, colon) : userinfo);
  const rawPassword = colon >= 0 ? userinfo.slice(colon + 1) : "";
  const password = rawPassword !== "" ? name(rawPassword) : null;
  const database = name(path);
  if ([user, database].some(holdsSecretParam)) throw new Error(strings.url.misplacedSecret);
  if (NOT_A_HOST.test(host)) throw invalid();

  const warnings: string[] = [];
  let mode: SslMode | null = null;
  let ssh: SshSettings | null = null;
  let sshAuth: SshAuth | null = null;
  for (const pair of (m[3] ?? "").split("&")) {
    if (pair === "") continue;
    const eq = pair.indexOf("=");
    const key = name((eq >= 0 ? pair.slice(0, eq) : pair).replace(/\+/g, " "));
    const value = name((eq >= 0 ? pair.slice(eq + 1) : "").replace(/\+/g, " "));
    if (key === "sslmode") {
      const lower = value.toLowerCase();
      if (lower === "prefer") {
        mode = "disable";
        warnings.push(t.urlPrefer);
      } else if (CLICKHOUSE_SSLMODE[lower]) mode = CLICKHOUSE_SSLMODE[lower];
      else if (lower === "allow") warnings.push(strings.url.sslAllowUnsupported);
      else warnings.push(strings.url.invalidSslMode);
    } else if (key === "ssh") {
      ssh = parseSsh(value, warnings);
      if (!ssh) throw invalid();
    } else if (key === "ssh-auth") {
      sshAuth = parseSshAuth(value, warnings) ?? sshAuth;
    } else warnings.push(droppedParam(key));
  }
  if (m[4] !== undefined) warnings.push(t.urlFragmentIgnored);
  ssh = withSshAuth(ssh, sshAuth, warnings);

  const sslExplicit = mode !== null;
  const sslMode = mode ?? defaultSslModeFor("clickHouse", host, ssh !== null);
  const port = statedPort ?? (sslMode === "disable" ? 8123 : 8443);
  if (port === 9000 || port === 9440) warnings.push(t.nativePort);
  // The other mode's default port: the request would fail (closed), said now.
  if (port === 8443 && sslMode === "disable") warnings.push(t.urlHttpsPortWithoutTls);
  if (port === 8123 && sslMode !== "disable") warnings.push(t.urlHttpPortWithTls);
  // What the form says under its SSL mode line, said here too: clickhouse:// does not look unsafe.
  const risk = tlsRisk(host, ssh !== null, sslMode);
  if (risk) warnings.push(risk === "cleartext" ? strings.ssl.cleartextWarning : strings.ssl.unverifiedWarning);
  return {
    config: {
      kind: "clickHouse",
      host,
      port,
      ...(user ? { user } : {}),
      database: database || null,
      sqlitePath: null,
      ssl: { mode: sslMode, caFile: null, certFile: null, keyFile: null },
      ssh,
    },
    password,
    sslExplicit,
    warnings: [...new Set(warnings)],
  };
}

/**
 * The URL of a ClickHouse connection; it never contains a password. `sslmode` is left out
 * only for disable on a local host or through SSH, where it is the default (parsing restores
 * it). A Host that is not one (a URL or `user:password@host` typed in the field) is left out.
 */
function toClickHouseUrl(cfg: ConnectionConfig): string {
  // A stored prefer (written by hand) is the disable the form shows for it (connectionDraft).
  const mode: SslMode = sslModesFor("clickHouse").includes(cfg.ssl.mode)
    ? cfg.ssl.mode
    : cfg.ssl.mode === "prefer"
      ? "disable"
      : defaultSslModeFor("clickHouse", cfg.host, cfg.ssh !== null);
  const user = cfg.user ? `${encodeURIComponent(cfg.user)}@` : "";
  const db = cfg.database ? `/${encodeURIComponent(cfg.database)}` : "";
  const params: string[] = [];
  if (!(mode === "disable" && (cfg.ssh !== null || isLocalHost(cfg.host)))) params.push(`sslmode=${LIBPQ[mode]}`);
  params.push(...sshQuery(cfg.ssh));
  const query = params.length ? `?${params.join("&")}` : "";
  const name = cfg.host.trim();
  const host = HOST_REFUSED.test(name) ? "" : bracket(name);
  return `clickhouse://${user}${host}:${cfg.port}${db}${query}`;
}
