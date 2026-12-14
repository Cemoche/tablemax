// Mirrors is_local_host / default_ssl_mode / default_ssl_mode_for / ssl_modes_for of
// src-tauri/src/driver/tls.rs.
import type { ConnectionConfig, DriverKind, SessionSecurity, SslMode } from "./types";

const IPV4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/;

/** The four octets of a dotted IPv4 address, or null. */
function ipv4(s: string): number[] | null {
  const m = IPV4.exec(s);
  if (!m) return null;
  const octets = m.slice(1).map(Number);
  return octets.every((o) => o <= 255) ? octets : null;
}

/** The eight 16-bit groups of an IPv6 address (incl. "::" and a trailing IPv4), or null. */
function ipv6(s: string): number[] | null {
  const halves = s.split("::");
  if (halves.length > 2) return null;
  const parse = (part: string): number[] | null => {
    if (part === "") return [];
    const groups: number[] = [];
    const items = part.split(":");
    for (const [i, item] of items.entries()) {
      const v4 = i === items.length - 1 ? ipv4(item) : null;
      if (v4) groups.push((v4[0] << 8) | v4[1], (v4[2] << 8) | v4[3]);
      else if (/^[0-9a-f]{1,4}$/i.test(item)) groups.push(parseInt(item, 16));
      else return null;
    }
    return groups;
  };
  const head = parse(halves[0]);
  const tail = halves.length === 2 ? parse(halves[1]) : [];
  if (!head || !tail) return null;
  if (halves.length === 1) return head.length === 8 ? head : null;
  const gap = 8 - head.length - tail.length;
  return gap >= 1 ? [...head, ...Array<number>(gap).fill(0), ...tail] : null;
}

/** Is `s` an IPv6 address (without brackets)? */
export const isIpv6 = (s: string): boolean => ipv6(s) !== null;

/** `localhost`, a loopback IP (127.0.0.0/8 or ::1, bracketed or not) or a socket path. */
export function isLocalHost(host: string): boolean {
  if (host.startsWith("/") || host.toLowerCase() === "localhost") return true;
  const ip = host.replace(/^[[\]]+|[[\]]+$/g, "");
  const v4 = ipv4(ip);
  if (v4) return v4[0] === 127;
  const v6 = ipv6(ip);
  return v6 !== null && v6.slice(0, 7).every((g) => g === 0) && v6[7] === 1;
}

/**
 * The SSL mode a new connection starts with: verifyFull for a remote host reached
 * directly, prefer for a local host or through an SSH tunnel.
 */
export function defaultSslMode(host: string, overSsh: boolean): SslMode {
  return overSsh || isLocalHost(host) ? "prefer" : "verifyFull";
}

/**
 * `defaultSslMode` for a driver (mirror of `tls::default_ssl_mode_for`). Redis and ClickHouse
 * have no "prefer" (its TLS is not negotiated in the protocol): disable for a local host or
 * through an SSH tunnel, verifyFull for a remote host reached directly.
 */
export function defaultSslModeFor(kind: DriverKind, host: string, overSsh: boolean): SslMode {
  if (kind !== "redis" && kind !== "clickHouse") return defaultSslMode(host, overSsh);
  return overSsh || isLocalHost(host) ? "disable" : "verifyFull";
}

const ALL_MODES: SslMode[] = ["disable", "prefer", "require", "verifyCa", "verifyFull"];

const MONGO_MODES: SslMode[] = ["disable", "require", "verifyFull"];

/** No "prefer": TLS or not is decided before the first byte, there is nothing to fall back from. */
const REDIS_MODES: SslMode[] = ["disable", "require", "verifyCa", "verifyFull"];

/**
 * Modes offered for a driver: MySQL/MariaDB do not support verifyCa yet (mysql_async);
 * SQL Server has no verifyCa either (its driver checks the whole certificate or nothing);
 * MongoDB only disable, require and verifyFull; Redis all but prefer, which would be a
 * silent fall back to clear text, and so does ClickHouse (HTTP or HTTPS is the port, spec K16)
 * (mirror of `tls::ssl_modes_for`).
 */
export function sslModesFor(kind: DriverKind): SslMode[] {
  switch (kind) {
    case "postgres":
    case "sqlite":
      return ALL_MODES;
    case "mySql":
    case "mariaDb":
    case "sqlServer":
      return ALL_MODES.filter((m) => m !== "verifyCa");
    case "mongoDb":
      return MONGO_MODES;
    case "redis":
    case "clickHouse": // HTTP and HTTPS are two ports: nothing to fall back from either
      return REDIS_MODES;
  }
}

/**
 * What a mode risks on a remote host reached without a tunnel: "cleartext" for
 * disable/prefer (traffic may be unencrypted, certificate never checked), "unverified"
 * for require (encrypted, but any certificate is accepted), null otherwise.
 */
export function tlsRisk(host: string, overSsh: boolean, mode: SslMode): TlsRisk | null {
  if (overSsh || isLocalHost(host)) return null;
  if (mode === "disable" || mode === "prefer") return "cleartext";
  return mode === "require" ? "unverified" : null;
}

/**
 * "cleartextPastSsh": through an SSH tunnel to a database on ANOTHER host than the SSH
 * server, without TLS: the tunnel ends at the SSH server, the rest of the path is clear text.
 */
export type TlsRisk = "cleartext" | "cleartextPastSsh" | "maybeCleartext" | "unverified";

/**
 * What a SAVED connection shows wherever it is named outside its form (#602): the list row,
 * the status pill and its popover, the open-connections tile. Nothing for SQLite (a file)
 * and for a local host (127/8, ::1, localhost, a socket: through SSH, the database on the
 * SSH server itself). Otherwise, what the saved mode implies for the path to the database:
 * - "cleartext" for disable, and for a prefer the engine does not have (Redis, ClickHouse,
 *   MongoDB: such a stored prefer is hand-written, the backend refuses it, and the form reads
 *   it as plain text or a default; the indicator stays on the cautious side);
 *   "cleartextPastSsh" instead through an SSH tunnel (#612: the tunnel stops at the SSH
 *   server, the database is further on);
 * - "maybeCleartext" for a prefer the engine has: the session may fall back to clear text;
 * - "unverified" for require (encrypted, any certificate accepted);
 * - nothing for verify-ca / verify-full.
 * A mongodb+srv connection is no exception: the backend sets the TLS option from the stored
 * mode after parsing the URI, so disable stays clear text (driver/mongo/options.rs:247).
 * Never throws, whatever the engine or the mode.
 */
export function connectionTlsRisk(cfg: Pick<ConnectionConfig, "kind" | "host" | "ssh" | "ssl">): TlsRisk | null {
  if (cfg.kind === "sqlite") return null;
  const mode = cfg.ssl?.mode;
  if (!mode || isLocalHost(cfg.host ?? "")) return null;
  const clear: TlsRisk = cfg.ssh != null ? "cleartextPastSsh" : "cleartext";
  if (mode === "disable") return clear;
  if (mode === "prefer") return sslModesFor(cfg.kind)?.includes("prefer") ? "maybeCleartext" : clear;
  return mode === "require" ? "unverified" : null;
}

/**
 * What an OPEN session shows (#612): the state its driver's handshake reported
 * (`WorkspaceInfo.security`), never safer than the saved mode implies. Only the values
 * below are read; any other one (unknown, not applicable, malformed, no session) keeps the
 * configured wording. SQLite and a local host: nothing. Then:
 * - verified / verifiedCa: nothing (verify-ca's limit is said in the popover);
 * - off: "cleartext", or "cleartextPastSsh" through a tunnel;
 * - unverified: "unverified", except under prefer, which may only make things worse: the
 *   proof covers this one browse connection now, not the query, board or job connections
 *   that run their own prefer, nor a rebuilt one; the configured "maybeCleartext" stays.
 */
export function sessionTlsRisk(
  cfg: Pick<ConnectionConfig, "kind" | "host" | "ssh" | "ssl">,
  security: SessionSecurity | null | undefined,
): TlsRisk | null {
  const configured = connectionTlsRisk(cfg);
  const tls: unknown = security?.tls;
  if (tls !== "verified" && tls !== "verifiedCa" && tls !== "off" && tls !== "unverified") return configured;
  if (cfg.kind === "sqlite" || isLocalHost(cfg.host ?? "")) return null;
  const pastSsh = cfg.ssh != null || security?.sshTunnel === true;
  if (tls === "off") return pastSsh ? "cleartextPastSsh" : "cleartext";
  if (tls === "unverified") return cfg.ssl?.mode === "prefer" ? configured : "unverified";
  // verified / verifiedCa: nothing to add. A verify mode has no configured risk, so this is
  // null; under any other mode a "verified" would contradict the mode, and the mode's warning stays.
  return configured;
}
