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
    expect(importConnectionUrl(url, { redis: true, clickhouse: true })).toEqual({ error: strings.url.invalid });
    expect(importConnectionUrl(url, { sqlserver: true })).toMatchObject({
      ok: { config: { kind: "sqlServer", host: "db.example.com" }, password: "s3cret" },
    });
  }
  // MongoDB is in every build (#76): its URIs are taken without any flag.
  expect(importConnectionUrl("mongodb://u:s3cret@h/db", off)).toMatchObject({
    ok: { config: { kind: "mongoDb", host: "h" }, password: "s3cret" },
  });
  expect(importConnectionUrl(" mongodb+srv://u:s3cret@cluster.example.com/db", off)).toMatchObject({
    ok: { config: { kind: "mongoDb", host: "cluster.example.com" }, password: "s3cret" },
  });
  for (const url of ["https://u:s3cret@example.com/x", "sqlserver://sa:s3cret@srv\\SQLEXPRESS/shop", "not a url"]) {
    const answer = importConnectionUrl(url, { sqlserver: true });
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
  expect(r.warnings).toEqual([strings.url.invalidSslMode]);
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

// ---- ClickHouse (plan 2026-12-08 ClickHouse step 1, Task 12) ----

const chCfg: ConnectionConfig = {
  ...pgCfg,
  kind: "clickHouse",
  host: "ch.example.com",
  port: 8443,
  user: "analyst",
  database: "events",
  ssl: { mode: "verifyFull", caFile: null, certFile: null, keyFile: null },
};
const chSsh = { host: "bastion.example", port: 2200, user: "deploy", auth: "key" as const, keyFile: null, secretMode: "keyring" as const };
/** Everything a parsed URL gives, as text: no part of it may hold the password. */
const everything = (r: ReturnType<typeof parseConnectionUrl>) => JSON.stringify({ ...r, password: null });

test("clickhouse_url_round_trip", () => {
  const cases: [ConnectionConfig, string][] = [
    // A remote host in verify-full: stated, so that a reader of the URL sees it.
    [chCfg, "clickhouse://analyst@ch.example.com:8443/events?sslmode=verify-full"],
    // Local HTTP: disable is the default there, left out.
    [{ ...chCfg, host: "localhost", port: 8123, ssl: { ...chCfg.ssl, mode: "disable" } }, "clickhouse://analyst@localhost:8123/events"],
    // Remote HTTP: stated (it is not the default).
    [{ ...chCfg, port: 8123, ssl: { ...chCfg.ssl, mode: "disable" } }, "clickhouse://analyst@ch.example.com:8123/events?sslmode=disable"],
    [{ ...chCfg, ssl: { ...chCfg.ssl, mode: "verifyCa" } }, "clickhouse://analyst@ch.example.com:8443/events?sslmode=verify-ca"],
    [{ ...chCfg, ssl: { ...chCfg.ssl, mode: "require" } }, "clickhouse://analyst@ch.example.com:8443/events?sslmode=require"],
    // Through SSH: disable is the default, left out; verify-full stated, the host as typed.
    [
      { ...chCfg, host: "ch.internal", port: 8123, ssl: { ...chCfg.ssl, mode: "disable" }, ssh: chSsh },
      "clickhouse://analyst@ch.internal:8123/events?ssh=deploy%40bastion.example%3A2200&ssh-auth=key",
    ],
    [
      { ...chCfg, host: "ch.internal", ssh: chSsh },
      "clickhouse://analyst@ch.internal:8443/events?sslmode=verify-full&ssh=deploy%40bastion.example%3A2200&ssh-auth=key",
    ],
    // No user (the server's `default`), no database (the user's default one), an IPv6 host.
    [{ ...chCfg, user: "", database: null }, "clickhouse://ch.example.com:8443?sslmode=verify-full"],
    [{ ...chCfg, host: "::1", port: 8123, ssl: { ...chCfg.ssl, mode: "disable" } }, "clickhouse://analyst@[::1]:8123/events"],
    // User and database with characters that need escaping, a 4-byte character among them.
    [{ ...chCfg, user: "a@b:c/d", database: "db ü😀/%" }, "clickhouse://a%40b%3Ac%2Fd@ch.example.com:8443/db%20%C3%BC%F0%9F%98%80%2F%25?sslmode=verify-full"],
    // A port the user typed.
    [{ ...chCfg, port: 18443 }, "clickhouse://analyst@ch.example.com:18443/events?sslmode=verify-full"],
  ];
  for (const [cfg, url] of cases) {
    expect(toConnectionUrl(cfg), url).toBe(url);
    const back = parseConnectionUrl(url);
    expect(back.config, url).toMatchObject({
      kind: "clickHouse",
      host: cfg.host,
      port: cfg.port,
      database: cfg.database,
      sqlitePath: null,
      ssl: { mode: cfg.ssl.mode, caFile: null, certFile: null, keyFile: null },
    });
    if (cfg.user) expect(back.config.user, url).toBe(cfg.user);
    else expect(back.config.user, url).toBeUndefined();
    expect(back.config.ssh ?? null, url).toEqual(cfg.ssh ? { ...cfg.ssh } : null);
    expect(back.password, url).toBeNull();
  }
  // A saved prefer (written by hand) is exported as the disable the form shows for it.
  expect(toConnectionUrl({ ...chCfg, port: 8123, ssl: { ...chCfg.ssl, mode: "prefer" } })).toBe(
    "clickhouse://analyst@ch.example.com:8123/events?sslmode=disable",
  );
});

test("clickhouse_url_never_keeps_password", () => {
  // Copy URL: no password whatever the config holds, and a Host holding a URL is left out.
  expect(toConnectionUrl({ ...chCfg, host: "analyst:s3cret@ch.example.com" })).toBe(
    "clickhouse://analyst@:8443/events?sslmode=verify-full",
  );
  // Parsed: the password comes apart, and is nowhere else (not the host, not the user).
  for (const [url, pw] of [
    ["clickhouse://analyst:s3cret@ch.example.com:8443/events", "s3cret"],
    ["clickhouse://analyst:s3%2Fc%3Fr%23e%40t@ch.example.com/events", "s3/c?r#e@t"],
    // Raw "/", "?", "#" (or "@") in the password: still the password, never the host or the database.
    ["clickhouse://analyst:s3/c?r#et@ch.example.com/events", "s3/c?r#et"],
    ["clickhouse://analyst:s3@c:ret@ch.example.com/events", "s3@c:ret"],
    ["clickhouse://:s3cret@ch.example.com", "s3cret"],
    ["clickhouse://analyst:%F0%9F%98%80pw@ch.example.com", "😀pw"],
  ] as const) {
    const r = parseConnectionUrl(url);
    expect(r.password, url).toBe(pw);
    expect(r.config.host, url).toBe("ch.example.com");
    expect(everything(r), url).not.toContain(pw);
    expect(everything(r), url).not.toContain(encodeURIComponent(pw));
  }
  // A password in a parameter is not kept: named as a secret (#483), its value nowhere.
  const r = parseConnectionUrl("clickhouse://u@ch.example.com?password=s3cret&user=root");
  expect(r.password).toBeNull();
  expect(r.config.user).toBe("u");
  expect(everything(r)).not.toContain("s3cret");
  expect(r.warnings).toEqual([strings.url.secretParamDropped("password"), strings.url.unknownParam("user")]);
});

test("a ClickHouse URL's port defaults to its TLS mode's: 8123 for HTTP, 8443 for HTTPS", () => {
  const port = (url: string) => parseConnectionUrl(url).config.port;
  const mode = (url: string) => parseConnectionUrl(url).config.ssl?.mode;
  // No sslmode: the default for the host, as the form (tls.rs `default_ssl_mode_for`).
  expect([mode("clickhouse://localhost"), port("clickhouse://localhost")]).toEqual(["disable", 8123]);
  expect([mode("clickhouse://127.0.0.1/db"), port("clickhouse://127.0.0.1/db")]).toEqual(["disable", 8123]);
  expect([mode("clickhouse://ch.example.com"), port("clickhouse://ch.example.com")]).toEqual(["verifyFull", 8443]);
  expect([mode("clickhouse://localhost.evil.com"), port("clickhouse://localhost.evil.com")]).toEqual(["verifyFull", 8443]);
  expect([mode("clickhouse://ch.example.com?ssh=b"), port("clickhouse://ch.example.com?ssh=b")]).toEqual(["disable", 8123]);
  expect(parseConnectionUrl("clickhouse://ch.example.com").sslExplicit).toBe(false);
  // A stated mode: its port.
  expect(port("clickhouse://localhost?sslmode=require")).toBe(8443);
  expect(port("clickhouse://localhost?sslmode=verify-ca")).toBe(8443);
  expect(port("clickhouse://ch.example.com?sslmode=disable")).toBe(8123);
  expect(parseConnectionUrl("clickhouse://localhost?sslmode=require").sslExplicit).toBe(true);
  // A stated port wins.
  expect(port("clickhouse://ch.example.com:8123?sslmode=verify-full")).toBe(8123);
  // An invalid or unsupported sslmode: warned, then the default for the host.
  const bad = parseConnectionUrl("clickhouse://ch.example.com?sslmode=maybe");
  expect([bad.config.ssl?.mode, bad.config.port, bad.sslExplicit]).toEqual(["verifyFull", 8443, false]);
  expect(bad.warnings).toEqual([strings.url.invalidSslMode]);
  expect(parseConnectionUrl("clickhouse://ch.example.com?sslmode=allow").warnings).toEqual([strings.url.sslAllowUnsupported]);
  expect(parseConnectionUrl("clickhouse://ch.example.com?sslmode=allow").config.ssl?.mode).toBe("verifyFull");
});

test("a ClickHouse URL with sslmode=prefer is disable, said; to a remote host the clear-text warning too", () => {
  const local = parseConnectionUrl("clickhouse://localhost?sslmode=prefer");
  expect([local.config.ssl?.mode, local.config.port, local.sslExplicit]).toEqual(["disable", 8123, true]);
  expect(local.warnings).toEqual([strings.clickHouseForm.urlPrefer]);
  const remote = parseConnectionUrl("clickhouse://ch.example.com:8443?sslmode=prefer");
  expect(remote.config.ssl?.mode).toBe("disable");
  expect(remote.config.port).toBe(8443);
  expect(remote.warnings).toEqual([
    strings.clickHouseForm.urlPrefer,
    strings.clickHouseForm.urlHttpsPortWithoutTls,
    strings.ssl.cleartextWarning,
  ]);
  // Every mode that leaves a remote host unencrypted or unverified is said, as the form says it.
  expect(parseConnectionUrl("clickhouse://ch.example.com?sslmode=disable").warnings).toEqual([strings.ssl.cleartextWarning]);
  expect(parseConnectionUrl("clickhouse://ch.example.com?sslmode=require").warnings).toEqual([strings.ssl.unverifiedWarning]);
  expect(parseConnectionUrl("clickhouse://ch.example.com?sslmode=disable&ssh=b").warnings).toEqual([]);
  expect(parseConnectionUrl("clickhouse://localhost?sslmode=disable").warnings).toEqual([]);
});

test("a ClickHouse URL on a native protocol port (9000, 9440) is taken with a warning", () => {
  for (const url of ["clickhouse://localhost:9000", "clickhouse://ch.example.com:9440/db?sslmode=verify-full"]) {
    const r = parseConnectionUrl(url);
    expect(r.warnings, url).toContain(strings.clickHouseForm.nativePort);
  }
  expect(parseConnectionUrl("clickhouse://localhost:8123").warnings).toEqual([]);
});

test("a ClickHouse URL is read strictly: escapes, control characters, ports, IPv6 literals", () => {
  const refused = (url: string, message: string) => {
    expect(() => parseConnectionUrl(url), url).toThrow(message);
    // The message holds no part of the URL.
    for (const part of ["analyst", "s3cret", "ch.example.com", "events"]) expect(message, url).not.toContain(part);
  };
  // Malformed percent-escapes and invalid UTF-8 (a lone continuation byte, an encoded surrogate, overlong).
  for (const url of [
    "clickhouse://analyst:s3cret%zz@ch.example.com",
    "clickhouse://analyst:s3cret%@ch.example.com",
    "clickhouse://ana%2lyst@ch.example.com",
    "clickhouse://analyst@ch.example.com/events%C3%28",
    "clickhouse://analyst:%ED%A0%80s3cret@ch.example.com",
    "clickhouse://analyst:%C0%AFs3cret@ch.example.com",
    "clickhouse://analyst@ch.example.com/events?sslmode=%E0%A4",
  ]) {
    refused(url, strings.clickHouseForm.urlEncoding);
  }
  // Control characters in the user, the password or the database (they would end up in a header).
  for (const url of [
    "clickhouse://analyst:s3cret%00@ch.example.com",
    "clickhouse://analyst%0A:s3cret@ch.example.com",
    "clickhouse://analyst:s3%0D%0Acret@ch.example.com",
    "clickhouse://analyst:s3cret%7F@ch.example.com",
    "clickhouse://analyst:s3cret%C2%85@ch.example.com",
    "clickhouse://analyst@ch.example.com/events%09",
  ]) {
    refused(url, strings.clickHouseForm.urlControl);
  }
  // Ports out of range.
  for (const url of ["clickhouse://ch.example.com:0", "clickhouse://ch.example.com:65536", "clickhouse://ch.example.com:99999/events"]) {
    refused(url, strings.clickHouseForm.urlPort);
  }
  expect(parseConnectionUrl("clickhouse://ch.example.com:65535").config.port).toBe(65535);
  expect(parseConnectionUrl("clickhouse://ch.example.com:1").config.port).toBe(1);
  // Not URLs at all: raw spaces or control characters, a broken IPv6 literal, a bare IPv6
  // address, a port that is not a number, a host with an escape, two path segments.
  for (const url of [
    "clickhouse://analyst:s3 cret@ch.example.com",
    "clickhouse://analyst:s3\tcret@ch.example.com",
    "clickhouse://analyst@ch.example.com/events\u0000",
    "clickhouse://[::1",
    "clickhouse://[not:an:ipv6]:8123",
    "clickhouse://[ch.example.com]",
    "clickhouse://::1:8123",
    "clickhouse://ch.example.com:-1",
    "clickhouse://ch.example.com:8123a",
    "clickhouse://ch.example.com:",
    "clickhouse://ch%2Eexample.com",
    "clickhouse://ch.example.com/events/more",
    "clickhouse://",
    "clickhouse://analyst:s3cret@",
    // A raw "/" then a raw "@" in the password: where it ends cannot be told, so nothing is guessed.
    "clickhouse://analyst:s3/cret@x@ch.example.com",
  ]) {
    refused(url, strings.url.invalid);
  }
  // IPv6 literals in brackets.
  expect(parseConnectionUrl("clickhouse://u@[::1]:8123/db").config).toMatchObject({ host: "::1", port: 8123, ssl: { mode: "disable" } });
  expect(parseConnectionUrl("clickhouse://[fe80::1]/db").config).toMatchObject({ host: "fe80::1", port: 8443, ssl: { mode: "verifyFull" } });
  expect(parseConnectionUrl("clickhouse://[::ffff:10.0.0.1]:8123").config.host).toBe("::ffff:10.0.0.1");
  // 4-byte UTF-8 is fine everywhere a name goes.
  expect(parseConnectionUrl("clickhouse://%F0%9F%98%80@ch.example.com/%F0%9F%93%8A").config).toMatchObject({ user: "😀", database: "📊" });
  // A scheme in capitals, spaces around the URL.
  expect(parseConnectionUrl("  CLICKHOUSE://ch.example.com  ").config).toMatchObject({ kind: "clickHouse", host: "ch.example.com" });
});

test("a password cut by a raw '/' never lands in a saved field (review of #558)", () => {
  // `admin:1234` before the "/" reads like a host and a port: without the rule below, the
  // rest of the password would be the database (saved to disk), a parameter's name (shown)
  // or a fragment. Any raw "@" after the host, when no user info was found, is refused.
  for (const url of [
    "clickhouse://admin:1234/abc@ch.example.com",
    "clickhouse://admin:1234/abc@ch.example.com/events",
    "clickhouse://admin:1234?abc@ch.example.com",
    "clickhouse://admin:1234?abc=x@ch.example.com",
    "clickhouse://admin:1234#abc@ch.example.com",
    "clickhouse://ch.example.com/ev@nts",
    "clickhouse://ch.example.com?ssh=me@bastion",
  ]) {
    expect(() => parseConnectionUrl(url), url).toThrow(strings.clickHouseForm.urlRawAt);
    const answer = importConnectionUrl(url, { clickhouse: true });
    expect(answer, url).toEqual({ error: strings.clickHouseForm.urlRawAt });
    for (const part of ["admin", "1234", "abc", "ch.example.com"]) expect(strings.clickHouseForm.urlRawAt).not.toContain(part);
  }
  // With user info, a raw "@" in the database or the fragment is refused too (a password
  // holding "@" then "/"); in the query only an ssh= value may hold one (ssh=user@bastion).
  for (const url of ["clickhouse://admin:12@34/abc@ch.example.com", "clickhouse://u@ch.example.com#x@y", "clickhouse://admin:12@34?abc@ch.example.com"]) {
    expect(() => parseConnectionUrl(url), url).toThrow(strings.clickHouseForm.urlRawAt);
  }
  expect(parseConnectionUrl("clickhouse://u@ch.internal?ssh=deploy@bastion").config.ssh).toMatchObject({ host: "bastion", user: "deploy" });
  // Percent-encoded, every one of them is taken, the password whole.
  const r = parseConnectionUrl("clickhouse://admin:1234%2Fabc%40x%3Fy%23z@ch.example.com/events?ssh=me%40bastion");
  expect(r.password).toBe("1234/abc@x?y#z");
  expect(r.config).toMatchObject({ host: "ch.example.com", database: "events", ssh: { host: "bastion", user: "me" } });
  expect(everything(r)).not.toMatch(/1234|abc/);
});

test("a ClickHouse URL whose port is the other TLS mode's default is taken with a warning (review of #558)", () => {
  // HTTPS port without TLS, HTTP port with TLS: the request fails (closed), but say why now.
  const https = parseConnectionUrl("clickhouse://localhost:8443");
  expect([https.config.ssl?.mode, https.config.port]).toEqual(["disable", 8443]);
  expect(https.warnings).toEqual([strings.clickHouseForm.urlHttpsPortWithoutTls]);
  const http = parseConnectionUrl("clickhouse://ch.example.com:8123");
  expect([http.config.ssl?.mode, http.config.port]).toEqual(["verifyFull", 8123]);
  expect(http.warnings).toEqual([strings.clickHouseForm.urlHttpPortWithTls]);
  expect(parseConnectionUrl("clickhouse://ch.example.com:8123?sslmode=require").warnings).toContain(strings.clickHouseForm.urlHttpPortWithTls);
  // Matching, or a port of the user's own: nothing.
  for (const url of ["clickhouse://localhost:8123", "clickhouse://ch.example.com:8443", "clickhouse://ch.example.com:18123", "clickhouse://localhost:18443"]) {
    expect(parseConnectionUrl(url).warnings, url).toEqual([]);
  }
});

test("a ClickHouse URL's host is a name or an IP address: no \\, ; or control character (review of #558)", () => {
  for (const url of ["clickhouse://ho\\st", "clickhouse://h;readonly=0", "clickhouse://h;readonly=0:8123/db"]) {
    expect(() => parseConnectionUrl(url), url).toThrow(strings.url.invalid);
  }
  // Copy URL leaves out a Host the form refuses.
  for (const host of ["ho\\st", "h;readonly=0", "h?x", "h#x", "h\u0001x"]) {
    expect(toConnectionUrl({ ...chCfg, host }), host).toBe("clickhouse://analyst@:8443/events?sslmode=verify-full");
  }
});

test("a ClickHouse URL's parameters: sslmode, ssh and ssh-auth only; anything else is named and dropped", () => {
  const r = parseConnectionUrl(
    "clickhouse://u@ch.example.com/events?readonly=0&max_execution_time=1&database=other&secure=true&sslmode=verify-ca&allow_ddl=1#frag",
  );
  // Only the connection's own fields: no setting reaches the config, so none reaches the backend.
  expect(Object.keys(r.config).sort()).toEqual(["database", "host", "kind", "port", "sqlitePath", "ssh", "ssl", "user"]);
  expect(r.config).toMatchObject({ database: "events", ssl: { mode: "verifyCa" }, port: 8443 });
  expect(JSON.stringify(r.config)).not.toMatch(/readonly|max_execution_time|other|secure|allow_ddl/);
  expect(r.warnings).toEqual([
    strings.url.unknownParam("readonly"),
    strings.url.unknownParam("max_execution_time"),
    strings.url.unknownParam("database"),
    strings.url.unknownParam("secure"),
    strings.url.unknownParam("allow_ddl"),
    strings.clickHouseForm.urlFragmentIgnored,
  ]);
  // `secure=true` is not read: the mode is sslmode's, else the default for the host.
  expect(parseConnectionUrl("clickhouse://ch.example.com?secure=false").config.ssl?.mode).toBe("verifyFull");
  // ssh and ssh-auth as for the other engines; a password in the ssh user is dropped.
  const t = parseConnectionUrl("clickhouse://u@ch.internal?ssh=deploy:pw@bastion:2200&ssh-auth=agent");
  expect(t.config.ssh).toMatchObject({ host: "bastion", port: 2200, user: "deploy", auth: "agent", secretMode: "none" });
  expect(t.warnings).toEqual([strings.url.sshPasswordIgnored]);
  expect(everything(t)).not.toContain('"pw"');
  expect(() => parseConnectionUrl("clickhouse://ch.internal?ssh=")).toThrow(strings.url.invalid);
  // An empty parameter is no parameter.
  expect(parseConnectionUrl("clickhouse://ch.example.com?&").warnings).toEqual([]);
});

test("importConnectionUrl: a ClickHouse URL only with its flag; nothing else becomes a ClickHouse connection", () => {
  const url = "clickhouse://analyst:s3cret@ch.example.com:8443/events";
  for (const flags of [{}, { sqlserver: true, redis: true }]) {
    // As any unknown scheme: nothing names the engine, nothing of the URL is repeated.
    expect(importConnectionUrl(url, flags)).toEqual({ error: strings.url.invalid });
    expect(importConnectionUrl(`  CLICKHOUSE://ch.example.com`, flags)).toEqual({ error: strings.url.invalid });
  }
  expect(importConnectionUrl(url, { clickhouse: true })).toMatchObject({
    ok: { config: { kind: "clickHouse", host: "ch.example.com", port: 8443, database: "events" }, password: "s3cret" },
  });
  // Not ClickHouse URLs, with the flag on or off: never read as ClickHouse nor another engine.
  for (const other of [
    "clickhouses://analyst:s3cret@ch.example.com",
    "http://analyst:s3cret@ch.example.com:8123",
    "https://analyst:s3cret@ch.example.com:8443/?database=events",
    "ch://analyst:s3cret@ch.example.com",
  ]) {
    expect(importConnectionUrl(other, { clickhouse: true }), other).toEqual({ error: strings.url.invalid });
    expect(importConnectionUrl(other, {}), other).toEqual({ error: strings.url.invalid });
  }
  // A refusal of a ClickHouse URL with the flag on holds no part of it either.
  const refused = importConnectionUrl("clickhouse://analyst:s3cret%00@ch.example.com", { clickhouse: true });
  expect(refused).toEqual({ error: strings.clickHouseForm.urlControl });
});

// #588: a remote URL without sslmode gets verify-full (#567), and the import says so.
test("importConnectionUrl notes the verify-full a remote URL without sslmode gets", () => {
  const note = strings.url.sslModeDefault(strings.ssl.modes.verifyFull);
  expect(note).toBe("SSL mode: Verify CA and host name; the URL names none");
  for (const url of ["postgresql://u@db.example.test/app", "mysql://u@10.0.0.5/app", "mariadb://u@10.0.0.5:3307"]) {
    const answer = importConnectionUrl(url, {});
    if (!("ok" in answer)) throw new Error(url);
    expect(answer.ok.config.ssl?.mode, url).toBe("verifyFull");
    expect(answer.ok.warnings, url).toEqual([note]);
  }
  // Not said when the URL names the mode, when the host is local, through SSH, or for SQLite.
  for (const url of [
    "postgresql://u@db.example.test/app?sslmode=verify-full",
    "postgresql://u@db.example.test/app?sslmode=require",
    "postgresql://u@localhost/app",
    "mysql://u@127.0.0.1/app",
    "postgresql://u@db.example.test/app?ssh=me@bastion.example.test",
    "sqlite:///tmp/app.db",
  ]) {
    const answer = importConnectionUrl(url, {});
    if (!("ok" in answer)) throw new Error(url);
    expect(answer.ok.warnings, url).not.toContain(note);
  }
});
