// Mirrors is_local_host / default_ssl_mode / default_ssl_mode_for / ssl_modes_for of
// src-tauri/src/driver/tls.rs.
import type { DriverKind, SslMode } from "./types";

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
export function tlsRisk(host: string, overSsh: boolean, mode: SslMode): "cleartext" | "unverified" | null {
  if (overSsh || isLocalHost(host)) return null;
  if (mode === "disable" || mode === "prefer") return "cleartext";
  return mode === "require" ? "unverified" : null;
}
