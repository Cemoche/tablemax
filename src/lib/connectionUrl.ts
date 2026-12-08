// Connection URLs: export a saved connection (never its password) and parse a pasted one.
import { parseMongoUri, toMongoUri } from "./mongoUri";
import { defaultSslMode } from "./ssl";
import { strings } from "./strings";
import type { ConnectionConfig, DriverKind, SshAuth, SshSettings, SslMode } from "./types";

const SCHEME: Record<DriverKind, string> = {
  postgres: "postgresql",
  mySql: "mysql",
  mariaDb: "mariadb",
  sqlite: "sqlite",
  sqlServer: "sqlserver",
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

const bracket = (host: string) => (host.includes(":") && !host.startsWith("[") ? `[${host}]` : host);

function sshParam(ssh: SshSettings): string {
  // The user is percent-encoded so a ":" in it is not read back as a password separator.
  return `${ssh.user ? `${encodeURIComponent(ssh.user)}@` : ""}${bracket(ssh.host)}${ssh.port !== null ? `:${ssh.port}` : ""}`;
}

/** The URL of a connection; it never contains a password. */
export function toConnectionUrl(cfg: ConnectionConfig): string {
  if (cfg.kind === "mongoDb") return toMongoUri(cfg);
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
  if (cfg.ssh) {
    params.push(`ssh=${encodeURIComponent(sshParam(cfg.ssh))}`);
    // Key file and secret storage are local choices and are not exported.
    if (cfg.ssh.auth !== "password") params.push(`ssh-auth=${cfg.ssh.auth}`);
  }
  const query = params.length ? `?${params.join("&")}` : "";
  return `${scheme}://${user}${bracket(cfg.host)}:${cfg.port}${db}${query}`;
}

/** The SSH settings of an `ssh=` value; a password after "user:" is never kept. */
function parseSsh(value: string, warnings: string[]): SshSettings | null {
  const m = /^(?:([^@]+)@)?(\[[^\]]+\]|[^:@[\]]+)(?::(\d{1,5}))?$/.exec(value);
  if (!m) return null;
  const host = m[2].replace(/^\[|\]$/g, "");
  let user: string | null = m[1] ?? null;
  if (user?.includes(":")) {
    user = user.slice(0, user.indexOf(":")) || null;
    warnings.push(strings.url.sshPasswordIgnored);
  }
  if (user) user = decode(user) || null;
  return {
    host,
    port: m[3] ? Number(m[3]) : null,
    user,
    auth: "password",
    keyFile: null,
    secretMode: "keyring",
  };
}

const decode = (s: string) => {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
};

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
}

/** A text that starts like a URL of any scheme (`scheme://`): it may carry `user:password@`. */
export const looksLikeUrl = (text: string): boolean => /^\s*[a-z][a-z0-9+.-]*:\/\//i.test(text);

/**
 * `text` as a connection to import, or why not: the one answer of Import from URL… and of a
 * URL pasted or dropped in the form's Host field. The URL of an experimental engine that is
 * off is refused before it is parsed (SQL Server: as any unknown scheme, nothing names the
 * engine). No error text holds any part of the URL's user, password or host.
 */
export function importConnectionUrl(
  text: string,
  flags: UrlImportFlags,
): { ok: ParsedConnectionUrl } | { error: string } {
  if (!flags.mongodb && /^\s*mongodb(\+srv)?:/i.test(text)) return { error: strings.url.mongoOff };
  if (!flags.sqlserver && /^\s*(sqlserver|mssql):/i.test(text)) return { error: strings.url.invalid };
  try {
    return { ok: parseConnectionUrl(text) };
  } catch (e) {
    return { error: e instanceof Error ? e.message : strings.url.invalid };
  }
}

export function parseConnectionUrl(input: string): ParsedConnectionUrl {
  const invalid = () => new Error(strings.url.invalid);
  const text = input.trim();
  const scheme = /^([a-z][a-z0-9+.-]*):\/\//i.exec(text)?.[1].toLowerCase();
  if (scheme === "mongodb" || scheme === "mongodb+srv") {
    const { patch, password, ignored, refused } = parseMongoUri(text);
    if (refused.length > 0) throw new Error(strings.url.mongoRefused(refused));
    // The TLS mode always comes from the URI's own rules, never from the host.
    return { config: patch, password, sslExplicit: true, warnings: ignored.map(strings.url.unknownParam) };
  }
  const kind = scheme ? KIND[scheme] : undefined;
  if (!kind) throw invalid();
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    throw invalid();
  }
  const noSsl = { caFile: null, certFile: null, keyFile: null };
  if (kind === "sqlite") {
    const path = decode(url.pathname);
    if (!path) throw invalid();
    const warnings = [...url.searchParams.keys()].map((k) => strings.url.unknownParam(k));
    return {
      config: { kind, sqlitePath: path, passwordMode: "none", ssl: { mode: "prefer", ...noSsl }, ssh: null },
      password: null,
      sslExplicit: false,
      warnings,
    };
  }
  let host = url.hostname.replace(/^\[|\]$/g, "");
  if (!host) throw invalid();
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
      else warnings.push(strings.url.invalidSslMode(value));
    } else if (key === "ssh") {
      ssh = parseSsh(value, warnings);
      if (!ssh) throw invalid();
    } else if (key === "ssh-auth") {
      if (value === "password" || value === "key" || value === "agent") sshAuth = value;
      else warnings.push(strings.url.invalidSshAuth(value));
    } else warnings.push(strings.url.unknownParam(key));
  }
  if (!ssh && sshAuth) warnings.push(strings.url.sshAuthWithoutSsh);
  if (ssh && sshAuth) {
    ssh = { ...ssh, auth: sshAuth, secretMode: sshAuth === "agent" ? "none" : "keyring" };
  }
  const sslExplicit = mode !== null;
  if (mode === "verifyCa" && noVerifyCa !== null) {
    mode = "verifyFull";
    warnings.push(noVerifyCa);
  }
  const password = url.password ? decode(url.password) : null;
  const database = decode(url.pathname.replace(/^\//, ""));
  return {
    config: {
      kind,
      host,
      port,
      ...(url.username ? { user: decode(url.username) } : {}),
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
