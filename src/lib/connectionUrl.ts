// Connection URLs: export a saved connection (never its password) and parse a pasted one.
import { parseMongoUri, toMongoUri } from "./mongoUri";
import { parseRedisUrl, toRedisUrl } from "./redisUrl";
import { defaultSslMode } from "./ssl";
import { strings } from "./strings";
import type { ConnectionConfig, DriverKind, SshAuth, SshSettings, SslMode } from "./types";
import { bracket, decode, parseSsh, parseSshAuth, sshQuery, withSshAuth } from "./urlParts";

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

/** The URL of a connection; it never contains a password. */
export function toConnectionUrl(cfg: ConnectionConfig): string {
  if (cfg.kind === "mongoDb") return toMongoUri(cfg);
  if (cfg.kind === "redis") return toRedisUrl(cfg);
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

export function parseConnectionUrl(input: string): {
  config: Partial<ConnectionConfig>;
  password: string | null;
  /** The URL carried a valid sslmode / ssl-mode (else the mode is just a default). */
  sslExplicit: boolean;
  warnings: string[];
} {
  const invalid = () => new Error(strings.url.invalid);
  const text = input.trim();
  // Unix sockets are not supported (Redis spec §3: a later step); said without repeating the URL.
  if (/^(?:rediss?\+)?unix:/i.test(text)) throw new Error(strings.url.unixRefused);
  const scheme = /^([a-z][a-z0-9+.-]*):\/\//i.exec(text)?.[1].toLowerCase();
  if (scheme === "mongodb" || scheme === "mongodb+srv") {
    const { patch, password, ignored, refused } = parseMongoUri(text);
    if (refused.length > 0) throw new Error(strings.url.mongoRefused(refused));
    // The TLS mode always comes from the URI's own rules, never from the host.
    return { config: patch, password, sslExplicit: true, warnings: ignored.map(strings.url.unknownParam) };
  }
  if (scheme === "redis" || scheme === "rediss") {
    const { patch, password, warnings } = parseRedisUrl(text);
    // The scheme states the TLS mode (rediss:// or not): it never follows the host afterwards.
    return { config: patch, password, sslExplicit: true, warnings };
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
  const host = url.hostname.replace(/^\[|\]$/g, "");
  if (!host) throw invalid();
  const port = url.port ? Number(url.port) : DEFAULT_PORT[kind];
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
      sshAuth = parseSshAuth(value, warnings) ?? sshAuth;
    } else warnings.push(strings.url.unknownParam(key));
  }
  ssh = withSshAuth(ssh, sshAuth, warnings);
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
