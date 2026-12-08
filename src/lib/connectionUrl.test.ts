import { expect, test } from "vitest";
import { importConnectionUrl, looksLikeUrl, parseConnectionUrl, splitCommaPort, toConnectionUrl } from "./connectionUrl";
import { strings } from "./strings";
import type { ConnectionConfig } from "./types";

const noSsl = { mode: "prefer" as const, caFile: null, certFile: null, keyFile: null };
const pgCfg: ConnectionConfig = {
  id: "x",
  name: "n",
  color: "swatch-1",
  envTag: "local",
  kind: "postgres",
  host: "db.example.com",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: noSsl,
  ssh: null,
};

test("round-trips a postgres config without the password", () => {
  const url = toConnectionUrl({ ...pgCfg, user: "a b", database: "shop", ssl: { ...noSsl, mode: "verifyFull" } });
  expect(url).toBe("postgresql://a%20b@db.example.com:5432/shop?sslmode=verify-full");
  expect(parseConnectionUrl(url).config).toMatchObject({
    kind: "postgres",
    user: "a b",
    database: "shop",
    ssl: { mode: "verifyFull" },
  });
});

test("a remote prefer mode is kept explicit so it round-trips", () => {
  const url = toConnectionUrl(pgCfg);
  expect(url).toBe("postgresql://u@db.example.com:5432?sslmode=prefer");
  expect(parseConnectionUrl(url).config.ssl?.mode).toBe("prefer");
});

test("a local prefer mode adds no param", () => {
  expect(toConnectionUrl({ ...pgCfg, host: "localhost" })).toBe("postgresql://u@localhost:5432");
});

test("password in URL is returned separately", () => {
  const r = parseConnectionUrl("mysql://root:s3cret@127.0.0.1/app");
  expect(r.password).toBe("s3cret");
  expect(r.config.port).toBe(3306);
  expect(r.config.kind).toBe("mySql");
  expect(JSON.stringify(r.config)).not.toContain("s3cret");
});

test("sqlite absolute path", () => {
  expect(parseConnectionUrl("sqlite:///home/u/x.db").config).toMatchObject({
    kind: "sqlite",
    sqlitePath: "/home/u/x.db",
  });
  expect(
    toConnectionUrl({ ...pgCfg, kind: "sqlite", sqlitePath: "/home/u/x.db" }),
  ).toBe("sqlite:///home/u/x.db");
});

test("mysql ssl-mode and unknown params warn", () => {
  const r = parseConnectionUrl("mysql://u@db.example.com/app?ssl-mode=REQUIRED&foo=1");
  expect(r.config.ssl?.mode).toBe("require");
  expect(r.warnings).toEqual(['unknown parameter "foo"']);
});

test("verify-ca on mysql becomes verify-full with a warning", () => {
  const r = parseConnectionUrl("mariadb://u@db.example.com/app?sslmode=verify-ca");
  expect(r.config).toMatchObject({ kind: "mariaDb", ssl: { mode: "verifyFull" } });
  expect(r.warnings).toEqual(["verify-ca is not supported for MySQL; using verify-full"]);
});

test("a SQL Server URL's server,port is its host and port; port 0 and a stray comma are not a URL (#327)", () => {
  expect(parseConnectionUrl("sqlserver://sa:pw@db.example.com,1444/shop").config).toMatchObject({
    kind: "sqlServer",
    host: "db.example.com",
    port: 1444,
    database: "shop",
  });
  const bad = [
    "sqlserver://sa:pw@db.example.com:0/shop",
    "sqlserver://sa:pw@db.example.com,0/shop",
    "sqlserver://sa:pw@db.example.com,70000/shop",
    "sqlserver://sa:pw@db.example.com,abc/shop",
    "sqlserver://sa:pw@db.example.com,1444:1445/shop",
    "mssql://sa:pw@a,b,1433/shop",
  ];
  for (const url of bad) expect(() => parseConnectionUrl(url), url).toThrow(strings.url.invalid);
  // The other engines' hosts are read as before.
  expect(parseConnectionUrl("postgresql://u@h:0/db").config.port).toBe(0);
});

test("splitCommaPort: server,port with a port from 1 to 65535, nothing else", () => {
  expect(splitCommaPort("db.example.com,1433")).toEqual({ host: "db.example.com", port: 1433 });
  expect(splitCommaPort(" 10.0.0.5, 50123 ")).toEqual({ host: "10.0.0.5", port: 50123 });
  for (const host of ["db.example.com", "db,0", "db,65536", "db,", ",1433", "db,14a", "a,b,1433", "db,1433,"]) {
    expect(splitCommaPort(host), host).toBeNull();
  }
});

test("importConnectionUrl: one answer for the dialog and a paste in Host; an experimental engine's URL only with its flag", () => {
  const off = {};
  expect(importConnectionUrl("postgresql://me:pw@localhost/app", off)).toMatchObject({
    ok: { config: { kind: "postgres", host: "localhost" }, password: "pw" },
  });
  for (const url of ["sqlserver://sa:s3cret@db.example.com/shop", "  MSSQL://sa:s3cret@db.example.com/shop"]) {
    // As any unknown scheme: nothing names the engine, nothing of the URL is repeated.
    expect(importConnectionUrl(url, off)).toEqual({ error: strings.url.invalid });
    expect(importConnectionUrl(url, { mongodb: true })).toEqual({ error: strings.url.invalid });
    expect(importConnectionUrl(url, { sqlserver: true })).toMatchObject({
      ok: { config: { kind: "sqlServer", host: "db.example.com" }, password: "s3cret" },
    });
  }
  expect(importConnectionUrl("mongodb://u:s3cret@h/db", off)).toEqual({ error: strings.url.mongoOff });
  expect(importConnectionUrl("mongodb://u:s3cret@h/db", { mongodb: true })).toMatchObject({ ok: { password: "s3cret" } });
  for (const url of ["https://u:s3cret@example.com/x", "sqlserver://sa:s3cret@srv\\SQLEXPRESS/shop", "not a url"]) {
    const answer = importConnectionUrl(url, { mongodb: true, sqlserver: true });
    expect(answer, url).toEqual({ error: strings.url.invalid });
  }
  // What a paste in Host takes for a URL: any scheme://, with or without a space before.
  for (const text of ["postgresql://h", " sqlserver://h", "https://example.com", "x+y.z-1://h"]) {
    expect(looksLikeUrl(text), text).toBe(true);
  }
  for (const text of ["db.example.com", "sa:pw@db.example.com", "tcp:db.example.com", "::1", "/var/run/postgresql", ""]) {
    expect(looksLikeUrl(text), text).toBe(false);
  }
});

test("parses_and_writes_sqlserver_urls", () => {
  // mssql:// and sqlserver:// both read as SQL Server; the port defaults to 1433.
  const short = parseConnectionUrl("mssql://u@h/db");
  expect(short.config).toMatchObject({ kind: "sqlServer", host: "h", port: 1433, user: "u", database: "db" });
  expect(short.config.sqlitePath).toBeNull();
  expect(short.config.ssl?.mode).toBe("verifyFull"); // the default of a remote host
  expect(short.sslExplicit).toBe(false);
  expect(short.warnings).toEqual([]);
  const full = parseConnectionUrl("SQLServer://sa:pw@db.example.com:14330/shop?sslmode=require&ssh=me@bastion:2222");
  expect(full.config).toMatchObject({
    kind: "sqlServer",
    host: "db.example.com",
    port: 14330,
    user: "sa",
    database: "shop",
    ssl: { mode: "require" },
    ssh: { host: "bastion", port: 2222, user: "me" },
  });
  expect(full.password).toBe("pw");
  expect(full.sslExplicit).toBe(true);
  // No database: the login's default one.
  expect(parseConnectionUrl("sqlserver://sa@localhost").config).toMatchObject({
    database: null,
    port: 1433,
    ssl: { mode: "prefer" },
  });

  // Written with the sqlserver scheme, never a password; the sslmode is read back.
  const cfg: ConnectionConfig = { ...pgCfg, kind: "sqlServer", port: 1433, user: "sa", database: "shop" };
  for (const mode of ["disable", "prefer", "require", "verifyFull"] as const) {
    const url = toConnectionUrl({ ...cfg, ssl: { ...noSsl, mode } });
    expect(url.startsWith("sqlserver://sa@db.example.com:1433/shop?sslmode=")).toBe(true);
    const back = parseConnectionUrl(url);
    expect(back.config).toMatchObject({ kind: "sqlServer", port: 1433, database: "shop", ssl: { mode } });
    expect(back.sslExplicit).toBe(true);
    expect(back.warnings).toEqual([]);
  }
  expect(toConnectionUrl({ ...cfg, host: "localhost", database: null })).toBe("sqlserver://sa@localhost:1433");

  // verify-ca is not offered for SQL Server: read and written as verify-full.
  const ca = parseConnectionUrl("sqlserver://sa@db.example.com/shop?sslmode=verify-ca");
  expect(ca.config.ssl?.mode).toBe("verifyFull");
  expect(ca.warnings).toEqual([strings.sqlServer.url.verifyCa]);
  expect(toConnectionUrl({ ...cfg, ssl: { ...noSsl, mode: "verifyCa" } })).toContain("sslmode=verify-full");
});

test("ipv6 host", () => {
  const r = parseConnectionUrl("postgresql://u@[::1]:5433/db");
  expect(r.config).toMatchObject({ host: "::1", port: 5433, database: "db" });
  expect(toConnectionUrl({ ...pgCfg, host: "::1", port: 5433, database: "db" })).toBe(
    "postgresql://u@[::1]:5433/db",
  );
});

test("ssh param round-trips", () => {
  const cfg = {
    ...pgCfg,
    host: "db.internal",
    ssh: { host: "bastion.example", port: 2200, user: "deploy", auth: "agent" as const, keyFile: null, secretMode: "none" as const },
  };
  const url = toConnectionUrl(cfg);
  expect(url).toBe("postgresql://u@db.internal:5432?ssh=deploy%40bastion.example%3A2200&ssh-auth=agent");
  expect(parseConnectionUrl(url).config.ssh).toMatchObject({ host: "bastion.example", port: 2200, user: "deploy" });
  expect(parseConnectionUrl("postgresql://u@db.internal/x?ssh=bastion").config.ssh).toMatchObject({
    host: "bastion",
    port: null,
    user: null,
  });
});

test("default ssl mode follows the host when sslmode is absent", () => {
  expect(parseConnectionUrl("postgresql://u@db.example.com/x").config.ssl?.mode).toBe("verifyFull");
  expect(parseConnectionUrl("postgresql://u@localhost/x").config.ssl?.mode).toBe("prefer");
  expect(parseConnectionUrl("postgresql://u@db.example.com/x?ssh=b").config.ssl?.mode).toBe("prefer");
});

test("rejects unknown scheme and garbage", () => {
  expect(() => parseConnectionUrl("ftp://x")).toThrow("Not a valid connection URL");
  expect(() => parseConnectionUrl("not a url")).toThrow("Not a valid connection URL");
});

const roundTrip = (cfg: ConnectionConfig) => parseConnectionUrl(toConnectionUrl(cfg));

test("sqlite paths with # ? % and spaces round-trip", () => {
  for (const path of ["/tmp/a#b.db", "/tmp/a?b=1.db", "/tmp/100%25.db", "/tmp/my dir/x y.db"]) {
    const r = roundTrip({ ...pgCfg, kind: "sqlite", sqlitePath: path });
    expect(r.config.sqlitePath).toBe(path);
    expect(r.warnings).toEqual([]);
  }
});

test("user and database with @ : / ? # % round-trip", () => {
  const user = "a@b:c/d?e#f%g";
  const database = "d@b:n/m?x#y%z";
  const r = roundTrip({ ...pgCfg, user, database });
  expect(r.config).toMatchObject({ user, database, host: "db.example.com" });
  expect(r.password).toBeNull();
  expect(r.warnings).toEqual([]);
});

test("ssh auth round-trips and password auth adds no param", () => {
  const ssh = { host: "bastion", port: null, user: null, auth: "agent" as const, keyFile: null, secretMode: "none" as const };
  const agent = toConnectionUrl({ ...pgCfg, ssh });
  expect(agent).toContain("ssh-auth=agent");
  expect(parseConnectionUrl(agent).config.ssh).toMatchObject({ auth: "agent", secretMode: "none" });
  const key = toConnectionUrl({ ...pgCfg, ssh: { ...ssh, auth: "key", keyFile: "/home/u/id", secretMode: "keyring" } });
  expect(key).toContain("ssh-auth=key");
  expect(key).not.toContain("/home/u/id");
  expect(parseConnectionUrl(key).config.ssh).toMatchObject({ auth: "key", keyFile: null });
  const pw = toConnectionUrl({ ...pgCfg, ssh: { ...ssh, auth: "password", secretMode: "keyring" } });
  expect(pw).not.toContain("ssh-auth");
  expect(parseConnectionUrl(pw).config.ssh?.auth).toBe("password");
});

test("sslExplicit is true only for a valid sslmode", () => {
  expect(parseConnectionUrl("postgresql://u@localhost/x").sslExplicit).toBe(false);
  expect(parseConnectionUrl("postgresql://u@localhost/x?sslmode=prefer").sslExplicit).toBe(true);
  expect(parseConnectionUrl("mysql://u@localhost/x?ssl-mode=PREFERRED").sslExplicit).toBe(true);
  expect(parseConnectionUrl("postgresql://u@localhost/x?sslmode=allow").sslExplicit).toBe(false);
});

test("an unrecognized sslmode warns as invalid, not unknown", () => {
  const r = parseConnectionUrl("postgresql://u@db.example.com/x?sslmode=bogus");
  expect(r.warnings).toEqual(['invalid sslmode "bogus"']);
  expect(r.config.ssl?.mode).toBe("verifyFull");
});

test("a password in the ssh user is dropped with a warning", () => {
  const r = parseConnectionUrl("postgresql://u@db.internal/x?ssh=deploy%3Ahunter2%40bastion%3A22");
  expect(r.config.ssh).toMatchObject({ host: "bastion", port: 22, user: "deploy" });
  expect(JSON.stringify(r)).not.toContain("hunter2");
  expect(r.warnings).toEqual(["ssh password in the URL was ignored"]);
});

test("a missing username is left unset and round-trips", () => {
  const r = parseConnectionUrl("postgresql://db.example.com/x");
  expect(r.config.user).toBeUndefined();
  expect(toConnectionUrl({ ...pgCfg, user: "", database: "x" })).toBe(
    "postgresql://db.example.com:5432/x?sslmode=prefer",
  );
});

test("libpq's sslmode=allow warns as unsupported, not invalid (#27)", () => {
  const r = parseConnectionUrl("postgresql://u@db.example.com/x?sslmode=allow");
  expect(r.warnings).toEqual([strings.url.sslAllowUnsupported]);
  expect(r.sslExplicit).toBe(false);
  expect(r.config.ssl?.mode).toBe("verifyFull");
});

test("ssh-auth without ssh warns (#27)", () => {
  const r = parseConnectionUrl("postgresql://u@db.example.com/x?ssh-auth=agent");
  expect(r.warnings).toEqual([strings.url.sshAuthWithoutSsh]);
  expect(r.config.ssh).toBeNull();
});

test("an ssh user name with ':' round-trips (#27)", () => {
  const ssh = { host: "bastion", port: 22, user: "dom:ain@odd%", auth: "agent" as const, keyFile: null, secretMode: "none" as const };
  const r = parseConnectionUrl(toConnectionUrl({ ...pgCfg, ssh }));
  expect(r.config.ssh).toMatchObject({ host: "bastion", port: 22, user: "dom:ain@odd%" });
  expect(r.warnings).toEqual([]);
});

test("a legacy MySQL verifyCa connection exports verify-full (#27)", () => {
  const url = toConnectionUrl({ ...pgCfg, kind: "mySql", port: 3306, ssl: { ...pgCfg.ssl, mode: "verifyCa" } });
  expect(url).toContain("sslmode=verify-full");
  expect(url).not.toContain("verify-ca");
  const pg = toConnectionUrl({ ...pgCfg, ssl: { ...pgCfg.ssl, mode: "verifyCa" } });
  expect(pg).toContain("sslmode=verify-ca");
});

test("unix_scheme_refused", () => {
  // Unix sockets are a later step (Redis spec §3): refused with a message of their own.
  for (const url of [
    "unix:///var/run/redis/redis.sock",
    "unix:/var/run/redis.sock?db=2",
    "redis+unix:///run/redis.sock",
    "rediss+unix:///run/redis.sock",
    "UNIX:///run/redis.sock",
    "  unix:///run/redis.sock",
  ]) {
    expect(() => parseConnectionUrl(url), url).toThrow(strings.url.unixRefused);
  }
  // The message never repeats the URL (a redis+unix URL may carry a password).
  expect(() => parseConnectionUrl("redis+unix://:s3cret@/run/redis.sock")).toThrow(strings.url.unixRefused);
  expect(strings.url.unixRefused).not.toContain("s3cret");
});

test("redis_delegated_both_ways", () => {
  const r = parseConnectionUrl("rediss://alice:s3cret@cache.example.com:6380/2?foo=1");
  expect(r.config).toMatchObject({
    kind: "redis",
    host: "cache.example.com",
    port: 6380,
    user: "alice",
    database: "2",
    ssl: { mode: "verifyFull" },
    ssh: null,
  });
  expect(r.password).toBe("s3cret");
  expect(JSON.stringify(r.config)).not.toContain("s3cret");
  expect(r.warnings).toEqual([strings.url.unknownParam("foo")]);
  // The scheme states the TLS mode: it does not follow the host afterwards.
  expect(r.sslExplicit).toBe(true);
  expect(parseConnectionUrl("redis://localhost").sslExplicit).toBe(true);
  expect(parseConnectionUrl("redis://localhost").config.ssl?.mode).toBe("disable");
  // Its own refusals come through as they are.
  expect(() => parseConnectionUrl("redis://h/abc")).toThrow(strings.url.redisDatabase);
  expect(() => parseConnectionUrl("rediss://h?sslmode=disable")).toThrow(strings.url.redisTlsConflict);

  const redis: ConnectionConfig = {
    ...pgCfg,
    kind: "redis",
    host: "cache.example.com",
    port: 6380,
    user: "alice",
    database: "2",
    passwordMode: "keyring",
    ssl: { ...noSsl, mode: "verifyFull" },
    redis: { separator: ":" },
  };
  expect(toConnectionUrl(redis)).toBe("rediss://alice@cache.example.com:6380/2");
  expect(toConnectionUrl({ ...redis, user: "", database: null, ssl: { ...noSsl, mode: "disable" } })).toBe(
    "redis://cache.example.com:6380",
  );
  expect(parseConnectionUrl(toConnectionUrl(redis)).config).toMatchObject({ kind: "redis", user: "alice", database: "2" });
});
