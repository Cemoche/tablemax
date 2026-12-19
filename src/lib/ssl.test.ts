import { expect, test } from "vitest";
import { connectionTlsRisk, defaultSslMode, defaultSslModeFor, isLocalHost, sessionTlsRisk, sslModesFor, tlsRisk } from "./ssl";
import type { DriverKind, SessionSecurity, SslMode, TlsState } from "./types";

// Same cases as default_ssl_mode_verifies_remote_direct_hosts_only (driver/tls.rs).
test("remote hosts reached directly default to verifyFull, over SSH to prefer", () => {
  for (const h of ["db.example.com", "10.0.0.5", "0.0.0.0", "pg16", ""]) {
    expect(defaultSslMode(h, false), h).toBe("verifyFull");
    expect(defaultSslMode(h, true), h).toBe("prefer");
  }
});

test("local hosts default to prefer", () => {
  for (const h of [
    "localhost",
    "LocalHost",
    "127.0.0.1",
    "127.1.2.3",
    "::1",
    "[::1]",
    "0:0:0:0:0:0:0:1",
    "/var/run/postgresql",
  ]) {
    expect(isLocalHost(h), h).toBe(true);
    expect(defaultSslMode(h, false), h).toBe("prefer");
    expect(defaultSslMode(h, true), h).toBe("prefer");
  }
});

test("look-alikes of local hosts are not local", () => {
  for (const h of ["localhost.example.com", "127.0.0.256", "128.0.0.1", "::2", "127.0.0", "my-localhost"]) {
    expect(isLocalHost(h), h).toBe(false);
  }
});

// Mirror of ssl_modes_for (driver/tls.rs).
test("sql_server_ssl_modes", () => {
  expect(sslModesFor("sqlServer")).toEqual(["disable", "prefer", "require", "verifyFull"]);
  // The other drivers keep theirs.
  expect(sslModesFor("postgres")).toEqual(["disable", "prefer", "require", "verifyCa", "verifyFull"]);
  expect(sslModesFor("sqlite")).toEqual(["disable", "prefer", "require", "verifyCa", "verifyFull"]);
  expect(sslModesFor("mySql")).toEqual(["disable", "prefer", "require", "verifyFull"]);
  expect(sslModesFor("mariaDb")).toEqual(["disable", "prefer", "require", "verifyFull"]);
  expect(sslModesFor("mongoDb")).toEqual(["disable", "require", "verifyFull"]);
});

test("TLS risk of a mode for a remote host reached directly", () => {
  const remote = "db.example.com";
  expect(tlsRisk(remote, false, "disable")).toBe("cleartext");
  expect(tlsRisk(remote, false, "prefer")).toBe("cleartext");
  expect(tlsRisk(remote, false, "require")).toBe("unverified");
  expect(tlsRisk(remote, false, "verifyCa")).toBeNull();
  expect(tlsRisk(remote, false, "verifyFull")).toBeNull();
  // Local hosts and SSH tunnels carry no such risk.
  expect(tlsRisk("localhost", false, "require")).toBeNull();
  expect(tlsRisk("127.0.0.1", false, "disable")).toBeNull();
  expect(tlsRisk(remote, true, "require")).toBeNull();
});

// Same cases as ssl_modes_and_defaults_for_redis (driver/tls.rs).
test("redis_modes_have_no_prefer", () => {
  // Redis has no opportunistic TLS: a "prefer" that falls back would send the password in clear.
  expect(sslModesFor("redis")).toEqual(["disable", "require", "verifyCa", "verifyFull"]);
  expect(sslModesFor("redis")).not.toContain("prefer");
  // The other drivers keep theirs.
  expect(sslModesFor("postgres")).toEqual(["disable", "prefer", "require", "verifyCa", "verifyFull"]);
  expect(sslModesFor("mySql")).toEqual(["disable", "prefer", "require", "verifyFull"]);
  expect(sslModesFor("mongoDb")).toEqual(["disable", "require", "verifyFull"]);
});

test("redis_default_by_host_and_ssh", () => {
  for (const h of ["cache.example.com", "10.0.0.5", "redis7", ""]) {
    expect(defaultSslModeFor("redis", h, false), h).toBe("verifyFull");
    expect(defaultSslModeFor("redis", h, true), h).toBe("disable");
  }
  for (const h of ["localhost", "127.0.0.1", "::1", "[::1]"]) {
    expect(defaultSslModeFor("redis", h, false), h).toBe("disable");
    expect(defaultSslModeFor("redis", h, true), h).toBe("disable");
  }
  // Every Redis default is a mode Redis offers.
  for (const [h, ssh] of [["cache.example.com", false], ["localhost", false], ["cache.example.com", true]] as const) {
    expect(sslModesFor("redis")).toContain(defaultSslModeFor("redis", h, ssh));
  }
  // The other drivers: defaultSslMode.
  for (const kind of ["postgres", "mySql", "mariaDb", "sqlite", "mongoDb"] as const) {
    expect(defaultSslModeFor(kind, "db.example.com", false), kind).toBe("verifyFull");
    expect(defaultSslModeFor(kind, "localhost", false), kind).toBe("prefer");
    expect(defaultSslModeFor(kind, "db.example.com", true), kind).toBe("prefer");
  }
  // A disabled TLS to a remote host reached directly is the clear-text risk the form warns about.
  expect(tlsRisk("cache.example.com", false, "disable")).toBe("cleartext");
});

test("clickhouse_modes_and_defaults_have_no_prefer", () => {
  // Mirror of `ssl_modes_for_clickhouse` / `default_ssl_mode_for_clickhouse` (#509).
  expect(sslModesFor("clickHouse")).toEqual(["disable", "require", "verifyCa", "verifyFull"]);
  expect(defaultSslModeFor("clickHouse", "ch.example.com", false)).toBe("verifyFull");
  expect(defaultSslModeFor("clickHouse", "ch.example.com", true)).toBe("disable");
  expect(defaultSslModeFor("clickHouse", "localhost", false)).toBe("disable");
});

// #602: what a saved connection shows outside its form, every mode × local / remote /
// through SSH × engine. Engines without prefer (Redis, ClickHouse, MongoDB): a stored prefer
// (hand-written; the backend refuses it) is shown as the plain text the form reads it as; a
// prefer on an engine that has it may have fallen back to clear text: "maybeCleartext".
const MODES: SslMode[] = ["disable", "prefer", "require", "verifyCa", "verifyFull"];
const NETWORK: DriverKind[] = ["postgres", "mySql", "mariaDb", "sqlServer", "clickHouse", "mongoDb", "redis"];
const ssh = { host: "bastion.example.com", port: 22, user: "u", auth: "agent", keyFile: null } as never;
const remoteExpected = (kind: DriverKind, mode: SslMode) => {
  if (mode === "disable") return "cleartext";
  if (mode === "prefer") return kind === "redis" || kind === "clickHouse" || kind === "mongoDb" ? "cleartext" : "maybeCleartext";
  return mode === "require" ? "unverified" : null;
};
const pastSsh = (risk: string | null) => (risk === "cleartext" ? "cleartextPastSsh" : risk);
const table = NETWORK.flatMap((kind) =>
  MODES.flatMap((mode) => [
    { kind, mode, where: "remote", host: "db.example.com", over: false, want: remoteExpected(kind, mode) },
    { kind, mode, where: "remote ip", host: "203.0.113.7", over: false, want: remoteExpected(kind, mode) },
    { kind, mode, where: "localhost", host: "localhost", over: false, want: null },
    { kind, mode, where: "loopback v4", host: "127.0.0.1", over: false, want: null },
    { kind, mode, where: "loopback v6", host: "[::1]", over: false, want: null },
    { kind, mode, where: "socket", host: "/var/run/postgresql", over: false, want: null },
    // #612: the tunnel ends at the SSH server; a database on another host is past it.
    { kind, mode, where: "remote through SSH", host: "db.example.com", over: true, want: pastSsh(remoteExpected(kind, mode)) },
    { kind, mode, where: "on the SSH server", host: "127.0.0.1", over: true, want: null },
    { kind, mode, where: "localhost on the SSH server", host: "localhost", over: true, want: null },
  ]),
);

test.each(table)("connectionTlsRisk $kind $mode $where → $want", ({ kind, mode, host, over, want }) => {
  const ssl = { mode, caFile: null, certFile: null, keyFile: null };
  expect(connectionTlsRisk({ kind, host, ssh: over ? ssh : null, ssl })).toBe(want);
  // It never contradicts the form's rule: a risk only where tlsRisk sees one, except past
  // an SSH tunnel, which the form treats as safe (#612).
  if (tlsRisk(host, over, mode) === null && !over) expect(want).toBeNull();
});

test("connectionTlsRisk: SQLite never, whatever its stored mode; a broken config never throws", () => {
  for (const mode of MODES) {
    const ssl = { mode, caFile: null, certFile: null, keyFile: null };
    expect(connectionTlsRisk({ kind: "sqlite", host: "", ssh: null, ssl })).toBeNull();
  }
  expect(() => connectionTlsRisk({ kind: "future" as DriverKind, host: "db.example.com", ssh: null, ssl: { mode: "prefer" } as never })).not.toThrow();
  expect(connectionTlsRisk({ kind: "postgres", host: "db.example.com", ssh: null, ssl: undefined as never })).toBeNull();
});

test("connectionTlsRisk: an empty or malformed host is remote, so an indicator is shown and nothing throws", () => {
  const ssl = (mode: SslMode) => ({ mode, caFile: null, certFile: null, keyFile: null });
  for (const host of ["", "   ", "not a host!!", "999.1.1.1", "::::", "db..example.com"]) {
    expect(connectionTlsRisk({ kind: "postgres", host, ssh: null, ssl: ssl("disable") })).toBe("cleartext");
    expect(connectionTlsRisk({ kind: "postgres", host, ssh: null, ssl: ssl("prefer") })).toBe("maybeCleartext");
    expect(connectionTlsRisk({ kind: "postgres", host, ssh: null, ssl: ssl("require") })).toBe("unverified");
    expect(connectionTlsRisk({ kind: "postgres", host, ssh: null, ssl: ssl("verifyFull") })).toBeNull();
  }
  expect(connectionTlsRisk({ kind: "postgres", host: undefined as never, ssh: null, ssl: ssl("disable") })).toBe("cleartext");
});

// driver/mongo/options.rs:247 sets the TLS option from the stored mode after the URI is
// parsed, so mongodb+srv:// (TLS by default in the URI) does not force TLS over a stored disable.
test("connectionTlsRisk: mongodb+srv with disable is clear text, with require it is unverified", () => {
  const cfg = (mode: SslMode) => ({
    kind: "mongoDb" as const,
    host: "cluster0.example.mongodb.net",
    ssh: null,
    ssl: { mode, caFile: null, certFile: null, keyFile: null },
    mongo: { srv: true },
  });
  expect(connectionTlsRisk(cfg("disable"))).toBe("cleartext");
  expect(connectionTlsRisk(cfg("require"))).toBe("unverified");
  expect(connectionTlsRisk(cfg("verifyFull"))).toBeNull();
});

// #612: an OPEN session shows what its driver's handshake negotiated, not the mode's guess.
const sec = (tls: TlsState, sshTunnel = false): SessionSecurity => ({ tls, sshTunnel });
const remote = (kind: DriverKind, mode: SslMode, host = "db.example.com", over = false) => ({
  kind,
  host,
  ssh: over ? ssh : null,
  ssl: { mode, caFile: null, certFile: null, keyFile: null },
});

test("sessionTlsRisk: prefer may only make it worse: clear text says so, TLS keeps 'not guaranteed'", () => {
  for (const kind of ["postgres", "mySql", "mariaDb"] as DriverKind[]) {
    const cfg = remote(kind, "prefer");
    expect(connectionTlsRisk(cfg), kind).toBe("maybeCleartext");
    expect(sessionTlsRisk(cfg, sec("off")), kind).toBe("cleartext");
    // One browse connection, now: other connections of the workspace run their own prefer.
    expect(sessionTlsRisk(cfg, sec("unverified")), kind).toBe("maybeCleartext");
  }
});

test("sessionTlsRisk: each reported state on a remote direct host", () => {
  expect(sessionTlsRisk(remote("postgres", "disable"), sec("off"))).toBe("cleartext");
  expect(sessionTlsRisk(remote("postgres", "require"), sec("unverified"))).toBe("unverified");
  expect(sessionTlsRisk(remote("postgres", "verifyFull"), sec("verified"))).toBeNull();
  expect(sessionTlsRisk(remote("postgres", "verifyCa"), sec("verifiedCa"))).toBeNull();
});

test("sessionTlsRisk: only the known values are read; anything else keeps the configured wording", () => {
  for (const mode of MODES) {
    const cfg = remote("postgres", mode);
    for (const odd of ["", "VERIFIED", "encrypted", 1, null, {}] as unknown[]) {
      expect(sessionTlsRisk(cfg, { tls: odd, sshTunnel: false } as never), `${mode} ${String(odd)}`).toBe(
        connectionTlsRisk(cfg),
      );
    }
  }
  expect(sessionTlsRisk(remote("postgres", "disable"), "garbage" as never)).toBe("cleartext");
});

test("sessionTlsRisk: unknown, not applicable or no session keeps the configured wording", () => {
  for (const kind of NETWORK) {
    for (const mode of MODES) {
      const cfg = remote(kind, mode);
      const configured = connectionTlsRisk(cfg);
      expect(sessionTlsRisk(cfg, null), `${kind} ${mode}`).toBe(configured);
      expect(sessionTlsRisk(cfg, undefined), `${kind} ${mode}`).toBe(configured);
      expect(sessionTlsRisk(cfg, sec("unknown")), `${kind} ${mode}`).toBe(configured);
      expect(sessionTlsRisk(cfg, sec("notApplicable")), `${kind} ${mode}`).toBe(configured);
    }
  }
});

test("sessionTlsRisk: local hosts (the SSH server itself included) and SQLite show nothing", () => {
  const states: TlsState[] = ["verified", "verifiedCa", "unverified", "off"];
  for (const tls of states) {
    for (const host of ["localhost", "127.0.0.1", "[::1]", "/var/run/postgresql"]) {
      expect(sessionTlsRisk(remote("postgres", "prefer", host), sec(tls)), `${host} ${tls}`).toBeNull();
      expect(sessionTlsRisk(remote("postgres", "disable", host, true), sec(tls, true)), `ssh ${host} ${tls}`).toBeNull();
    }
    expect(sessionTlsRisk(remote("sqlite", "disable"), sec(tls))).toBeNull();
  }
});

test("sessionTlsRisk: a database behind the SSH server without TLS is clear text past it, open or closed", () => {
  const behind = remote("postgres", "disable", "db.internal", true);
  expect(connectionTlsRisk(behind)).toBe("cleartextPastSsh");
  expect(sessionTlsRisk(behind, sec("off", true))).toBe("cleartextPastSsh");
  // The backend's word that the session went through a tunnel is enough.
  expect(sessionTlsRisk(remote("postgres", "disable"), sec("off", true))).toBe("cleartextPastSsh");
  const preferBehind = remote("postgres", "prefer", "db.internal", true);
  expect(connectionTlsRisk(preferBehind)).toBe("maybeCleartext");
  expect(sessionTlsRisk(preferBehind, sec("off", true))).toBe("cleartextPastSsh");
  expect(sessionTlsRisk(preferBehind, sec("unverified", true))).toBe("maybeCleartext");
  expect(sessionTlsRisk(remote("postgres", "require", "db.internal", true), sec("unverified", true))).toBe("unverified");
  expect(sessionTlsRisk(remote("postgres", "verifyFull", "db.internal", true), sec("verified", true))).toBeNull();
});

test("sessionTlsRisk: verified is only taken from the driver, never from a verify mode alone", () => {
  // A verify mode with an unknown state stays as configured (no indicator either way)...
  expect(sessionTlsRisk(remote("sqlServer", "verifyFull"), sec("unknown"))).toBeNull();
  // ...and an unknown state on prefer never turns into "encrypted".
  expect(sessionTlsRisk(remote("sqlServer", "prefer"), sec("unknown"))).toBe("maybeCleartext");
});

test("sessionTlsRisk: a verified state that contradicts the mode never hides the mode's warning", () => {
  for (const tls of ["verified", "verifiedCa"] as TlsState[]) {
    expect(sessionTlsRisk(remote("postgres", "require"), sec(tls)), tls).toBe("unverified");
    expect(sessionTlsRisk(remote("postgres", "prefer"), sec(tls)), tls).toBe("maybeCleartext");
    expect(sessionTlsRisk(remote("postgres", "disable"), sec(tls)), tls).toBe("cleartext");
    expect(sessionTlsRisk(remote("postgres", "verifyFull"), sec(tls)), tls).toBeNull();
  }
});
