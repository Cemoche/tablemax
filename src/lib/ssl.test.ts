import { expect, test } from "vitest";
import { defaultSslMode, defaultSslModeFor, isLocalHost, sslModesFor, tlsRisk } from "./ssl";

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
