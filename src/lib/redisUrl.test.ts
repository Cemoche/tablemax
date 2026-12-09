import { expect, test } from "vitest";
import { REDIS_MAX_DB, isRedisHost, parseRedisUrl, redisDbIndex, toRedisUrl } from "./redisUrl";
import { strings } from "./strings";
import type { ConnectionConfig, SslMode } from "./types";

const ssl = (mode: SslMode) => ({ mode, caFile: null, certFile: null, keyFile: null });
const cfg = (over: Partial<ConnectionConfig> = {}): ConnectionConfig => ({
  id: "r1",
  name: "cache",
  color: "swatch-1",
  envTag: "local",
  kind: "redis",
  host: "cache.example.com",
  port: 6379,
  user: "",
  database: null,
  sqlitePath: null,
  passwordMode: "none",
  group: null,
  ssl: ssl("verifyFull"),
  ssh: null,
  redis: { separator: ":" },
  ...over,
});
/** What a refused URL says. */
const refusal = (url: string): string => {
  try {
    parseRedisUrl(url);
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
  throw new Error(`accepted: ${url}`);
};

test("parses_redis_and_rediss", () => {
  const plain = parseRedisUrl("redis://localhost");
  expect(plain.patch).toEqual({
    kind: "redis",
    host: "localhost",
    port: 6379,
    user: "",
    database: null,
    sqlitePath: null,
    ssl: ssl("disable"),
    ssh: null,
  });
  expect(plain.password).toBeNull();
  expect(plain.warnings).toEqual([]);

  const tls = parseRedisUrl("  rediss://alice:s3cret@cache.example.com:6380/2  ");
  expect(tls.patch).toMatchObject({
    kind: "redis",
    host: "cache.example.com",
    port: 6380,
    user: "alice",
    database: "2",
    ssl: ssl("verifyFull"),
  });
  expect(tls.password).toBe("s3cret");
  // The scheme is not case-sensitive.
  expect(parseRedisUrl("REDISS://h.example").patch.ssl?.mode).toBe("verifyFull");
});

test("default_user_becomes_empty", () => {
  expect(parseRedisUrl("redis://default:pw@h").patch.user).toBe("");
  expect(parseRedisUrl("redis://default@h").patch.user).toBe("");
  // The ACL user is optional: `:password@` is a password alone.
  const alone = parseRedisUrl("redis://:pw@h");
  expect(alone.patch.user).toBe("");
  expect(alone.password).toBe("pw");
  // A user without a password, or with an empty one.
  expect(parseRedisUrl("redis://alice@h")).toMatchObject({ patch: { user: "alice" }, password: null });
  expect(parseRedisUrl("redis://alice:@h")).toMatchObject({ patch: { user: "alice" }, password: null });
  // No user info at all: the default user, not the one the form held.
  expect(parseRedisUrl("redis://h").patch.user).toBe("");
});

test("user and password are percent-decoded; a raw @ / ? # in the password stays in it", () => {
  const encoded = parseRedisUrl("redis://a%40corp%3Ax:p%40ss%2Fw%3Ard%23%3F%25@h/1");
  expect(encoded.patch.user).toBe("a@corp:x");
  expect(encoded.password).toBe("p@ss/w:rd#?%");
  expect(encoded.patch).toMatchObject({ host: "h", database: "1" });
  // Unencoded: the user info ends at the last @ of the authority, or at the first @ after
  // a raw / ? # of the password. No part of the password is read as a host, port or database.
  for (const [url, password] of [
    ["redis://u:p@ss@localhost:6380/3", "p@ss"],
    ["redis://:pa/ss@localhost:6380/3", "pa/ss"],
    ["redis://u:pa?ss=1@localhost:6380/3", "pa?ss=1"],
    ["redis://u:pa#ss@localhost:6380/3", "pa#ss"],
  ] as const) {
    const r = parseRedisUrl(url);
    expect(r.password, url).toBe(password);
    expect(r.patch, url).toMatchObject({ host: "localhost", port: 6380, database: "3" });
    expect(r.warnings, url).toEqual([]);
  }
  // A malformed escape is kept as written.
  expect(parseRedisUrl("redis://u:100%zz@h").password).toBe("100%zz");
});

test("host:port without user info is the host, whatever comes after: an @ in a parameter is not a password's end (review of #479)", () => {
  // The fallback for a raw / ? # in a password must not fire here: it read `cache` as the
  // user, `6379?ssh=deploy` as the password and the bastion as the host, with no tunnel.
  for (const url of [
    "redis://cache:6379?ssh=deploy@bastion",
    "redis://cache:6379/0?ssh=deploy@bastion",
    "redis://cache?ssh=deploy@bastion",
    "redis://[2001:db8::7]:6379/0?ssh=deploy@bastion",
  ]) {
    const r = parseRedisUrl(url);
    expect(r.password, url).toBeNull();
    expect(r.patch.user, url).toBe("");
    expect(r.patch.host, url).toBe(url.includes("2001") ? "2001:db8::7" : "cache");
    expect(r.patch.port, url).toBe(6379);
    expect(r.patch.ssh, url).toMatchObject({ host: "bastion", user: "deploy", port: null });
    // Through the tunnel: no clear-text warning, nothing else to say.
    expect(r.warnings, url).toEqual([]);
  }
  // The fallback still serves what it is for: an authority that is not a host[:port].
  expect(parseRedisUrl("redis://:pa/ss@localhost")).toMatchObject({ password: "pa/ss", patch: { host: "localhost" } });
  expect(parseRedisUrl("redis://u:pa?x@localhost")).toMatchObject({ password: "pa?x", patch: { user: "u" } });
  // A host:port followed by a path that is not an index is a database error, never a password.
  expect(refusal("redis://cache:6379/x@bastion")).toBe(strings.url.redisDatabase);
});

test("hosts: names, IPv4, bracketed IPv6 literals, ports", () => {
  expect(parseRedisUrl("redis://[::1]:6379").patch).toMatchObject({ host: "::1", port: 6379 });
  expect(parseRedisUrl("redis://[2001:db8::7]").patch).toMatchObject({ host: "2001:db8::7", port: 6379 });
  expect(parseRedisUrl("rediss://u:pw@[2001:db8::7]:6380/4").patch).toMatchObject({
    host: "2001:db8::7",
    port: 6380,
    database: "4",
  });
  expect(parseRedisUrl("redis://10.0.0.5:7000").patch).toMatchObject({ host: "10.0.0.5", port: 7000 });
  for (const bad of [
    "redis://",
    "redis://:6379",
    "redis://h:",
    "redis://h:0",
    "redis://h:65536",
    "redis://h:port",
    "redis://::1:6379",
    "redis://[::1",
    "redis://[not-an-ip]",
    "redis://a b",
    "redis:/h",
    "redis:h",
    "http://h",
    "",
  ]) {
    expect(refusal(bad), bad).toBe(strings.url.invalid);
  }
});

test("db_path_must_be_an_index", () => {
  expect(parseRedisUrl("redis://h/3").patch.database).toBe("3");
  expect(parseRedisUrl("redis://h/15").patch.database).toBe("15");
  // Database 0 is the default: no path, an empty one or /0.
  for (const url of ["redis://h", "redis://h/", "redis://h/0", "redis://h/00"]) {
    expect(parseRedisUrl(url).patch.database, url).toBeNull();
  }
  expect(parseRedisUrl("redis://h/007").patch.database).toBe("7");
  expect(parseRedisUrl(`redis://h/${REDIS_MAX_DB}`).patch.database).toBe("2147483647");
  for (const bad of [
    "redis://h/abc",
    "redis://h/-1",
    "redis://h/+1",
    "redis://h/1.5",
    "redis://h/1e3",
    "redis://h/3/",
    "redis://h/3/4",
    "redis://h/%33",
    "redis://h/ 3",
    "redis://h/2147483648",
    "redis://h/4294967296",
    "redis://h/99999999999999999999999999",
  ]) {
    expect(refusal(bad), bad).toBe(strings.url.redisDatabase);
  }
});

test("redisDbIndex: digits only, 0 to 2^31 - 1", () => {
  expect(redisDbIndex("0")).toBe(0);
  expect(redisDbIndex("15")).toBe(15);
  expect(redisDbIndex("2147483647")).toBe(REDIS_MAX_DB);
  for (const bad of ["", " ", "-1", "+1", "1.0", "1e3", "0x10", " 3", "3 ", "2147483648", "٣"]) {
    expect(redisDbIndex(bad), bad).toBeNull();
  }
});

test("tls_from_scheme_fragment_and_sslmode", () => {
  const mode = (url: string) => parseRedisUrl(url).patch.ssl?.mode;
  // The scheme: rediss:// verifies the certificate and the host name, redis:// has no TLS.
  expect(mode("rediss://h.example")).toBe("verifyFull");
  expect(mode("redis://h.example")).toBe("disable");
  expect(mode("redis://localhost")).toBe("disable");
  // #insecure (redis-rs): encrypted, certificate not verified. Never the default.
  expect(mode("rediss://h.example#insecure")).toBe("require");
  expect(mode("rediss://h.example/2#INSECURE")).toBe("require");
  // sslmode wins over the scheme's default and over the fragment.
  expect(mode("rediss://h.example?sslmode=verify-ca")).toBe("verifyCa");
  expect(mode("rediss://h.example?sslmode=require")).toBe("require");
  expect(mode("rediss://h.example?sslmode=VERIFY-FULL#insecure")).toBe("verifyFull");
  // …and the fragment it overrules is said, not dropped in silence (review of #479).
  expect(parseRedisUrl("rediss://h.example?sslmode=verify-full#insecure").warnings).toEqual([
    strings.url.redisInsecureOverruled,
  ]);
  expect(parseRedisUrl("rediss://h.example?sslmode=verify-ca#insecure").warnings).toEqual([
    strings.url.redisInsecureOverruled,
  ]);
  // Both say "require": nothing is overruled (the unverified warning is the mode's own).
  expect(parseRedisUrl("rediss://h.example?sslmode=require#insecure").warnings).toEqual([strings.ssl.unverifiedWarning]);
  expect(mode("redis://h.example?sslmode=verify-full")).toBe("verifyFull");
  expect(mode("redis://h.example?sslmode=disable")).toBe("disable");
  // Files are local choices: a URL never sets them.
  expect(parseRedisUrl("rediss://h.example").patch.ssl).toEqual(ssl("verifyFull"));
  // #insecure without TLS, or another fragment, is ignored and said.
  const plain = parseRedisUrl("redis://localhost#insecure");
  expect(plain.patch.ssl?.mode).toBe("disable");
  expect(plain.warnings).toEqual([strings.url.redisInsecureIgnored]);
  expect(parseRedisUrl("rediss://h.example#frag").warnings).toEqual([strings.url.redisFragmentIgnored]);
  expect(mode("rediss://h.example#frag")).toBe("verifyFull");
  // An sslmode that is not one: a warning, the scheme decides.
  const odd = parseRedisUrl("rediss://h.example?sslmode=strict");
  expect(odd.patch.ssl?.mode).toBe("verifyFull");
  expect(odd.warnings).toEqual([strings.url.invalidSslMode("strict")]);
});

test("conflicting_tls_is_refused", () => {
  expect(refusal("rediss://h.example?sslmode=disable")).toBe(strings.url.redisTlsConflict);
  expect(refusal("rediss://h.example?sslmode=DISABLE#insecure")).toBe(strings.url.redisTlsConflict);
  // Redis has no opportunistic TLS: "prefer" (or libpq's "allow") would fall back to clear text.
  for (const url of [
    "redis://h.example?sslmode=prefer",
    "rediss://h.example?sslmode=prefer",
    "rediss://h.example?sslmode=Allow",
  ]) {
    expect(refusal(url), url).toBe(strings.url.redisNoPrefer);
  }
});

test("a redis:// URL to a remote host says that nothing is encrypted; not on a local host or through SSH", () => {
  expect(parseRedisUrl("redis://cache.example.com").warnings).toEqual([strings.ssl.cleartextWarning]);
  expect(parseRedisUrl("rediss://cache.example.com#insecure").warnings).toEqual([strings.ssl.unverifiedWarning]);
  expect(parseRedisUrl("redis://127.0.0.1").warnings).toEqual([]);
  expect(parseRedisUrl("redis://[::1]").warnings).toEqual([]);
  expect(parseRedisUrl("redis://cache.internal?ssh=me%40bastion").warnings).toEqual([]);
  expect(parseRedisUrl("rediss://cache.example.com").warnings).toEqual([]);
});

test("unknown_params_warned", () => {
  const r = parseRedisUrl("redis://localhost/1?timeout=5&protocol=3&timeout=9&ssl-mode=REQUIRED");
  expect(r.patch).toMatchObject({ host: "localhost", database: "1", ssl: ssl("disable") });
  // Each name once, never its value.
  expect(r.warnings).toEqual([
    strings.url.unknownParam("timeout"),
    strings.url.unknownParam("protocol"),
    strings.url.unknownParam("ssl-mode"),
  ]);
  // A password given as a parameter (some clients) is not kept, and its value is not shown.
  const leaky = parseRedisUrl("redis://localhost?password=s3cret&db=3");
  expect(leaky.password).toBeNull();
  expect(leaky.patch.database).toBeNull();
  expect(JSON.stringify(leaky)).not.toContain("s3cret");
  expect(leaky.warnings).toEqual([strings.url.secretParamDropped("password"), strings.url.unknownParam("db")]);
});

test("ssh= and ssh-auth= as the other connection URLs", () => {
  const r = parseRedisUrl("redis://cache.internal:6379?ssh=deploy%40bastion.example.com%3A2222&ssh-auth=key");
  expect(r.patch.ssh).toEqual({
    host: "bastion.example.com",
    port: 2222,
    user: "deploy",
    auth: "key",
    keyFile: null,
    secretMode: "keyring",
  });
  expect(parseRedisUrl("redis://h?ssh=bastion&ssh-auth=agent").patch.ssh).toMatchObject({
    auth: "agent",
    secretMode: "none",
  });
  // A password after the SSH user is dropped, and said.
  const withPassword = parseRedisUrl("redis://h?ssh=deploy%3Atunnel-pass%40bastion");
  expect(withPassword.patch.ssh).toMatchObject({ host: "bastion", user: "deploy" });
  expect(withPassword.warnings).toEqual([strings.url.sshPasswordIgnored]);
  expect(JSON.stringify(withPassword)).not.toContain("tunnel-pass");
  expect(parseRedisUrl("redis://localhost?ssh-auth=key").warnings).toEqual([strings.url.sshAuthWithoutSsh]);
  expect(parseRedisUrl("redis://localhost?ssh=b&ssh-auth=cert").warnings).toEqual([strings.url.invalidSshAuth("cert")]);
  expect(refusal("redis://h?ssh=")).toBe(strings.url.invalid);
});

test("password_never_in_output", () => {
  for (const url of [
    "redis://default:s3cret@cache.example.com:6380/2",
    "rediss://alice:s3cret@cache.example.com/2?sslmode=require&ssh=bob%40bastion",
    "redis://:s3cret@localhost",
    "redis://alice:s3%63ret@[::1]:6379/9",
  ]) {
    const { patch, password, warnings } = parseRedisUrl(url);
    expect(password, url).toBe("s3cret");
    // Not in what is saved, not in what is shown.
    expect(JSON.stringify(patch), url).not.toContain("s3cret");
    expect(warnings.join(" "), url).not.toContain("s3cret");
    const out = toRedisUrl(cfg(patch));
    expect(out, url).not.toContain("s3cret");
    expect(out, url).not.toContain(":@");
    expect(parseRedisUrl(out).password, url).toBeNull();
  }
});

test("a URL that is refused never says its password, user or any other part of it", () => {
  const secret = "s3cret-Pa55";
  for (const url of [
    `redis://alice:${secret}@`,
    `redis://alice:${secret}@:6379`,
    `redis://alice:${secret}@h:99999`,
    `redis://alice:${secret}@h:port/2`,
    `redis://alice:${secret}@h/abc`,
    `redis://alice:${secret}@h/${secret}`,
    `redis://alice:${secret}@h/2147483648`,
    `rediss://alice:${secret}@h?sslmode=disable`,
    `rediss://alice:${secret}@h?sslmode=prefer`,
    `redis://alice:${secret}@h?ssh=`,
    `redis://alice:${secret}@h?ssh=${secret}%40%40`,
    `redis://alice:${secret}@[::1`,
    `redis://alice:${secret}@a b`,
    // No @: nothing here is a password by the grammar, and still nothing is echoed.
    `redis://alice:${secret}`,
    `redis://h/${secret}`,
    `redis://h:${secret}/2`,
    `redis://${secret}:6379:6379`,
  ]) {
    const message = refusal(url);
    expect(message, url).not.toContain(secret);
    expect(message, url).not.toContain("alice");
    expect(
      [strings.url.invalid, strings.url.redisDatabase, strings.url.redisTlsConflict, strings.url.redisNoPrefer],
      url,
    ).toContain(message);
  }
});

test("round_trip", () => {
  const cases: [ConnectionConfig, string][] = [
    [cfg(), "rediss://cache.example.com:6379"],
    [cfg({ host: "localhost", ssl: ssl("disable") }), "redis://localhost:6379"],
    [cfg({ ssl: ssl("disable"), database: "3" }), "redis://cache.example.com:6379/3"],
    [cfg({ ssl: ssl("require"), port: 6380 }), "rediss://cache.example.com:6380?sslmode=require"],
    [cfg({ ssl: ssl("verifyCa"), database: "12" }), "rediss://cache.example.com:6379/12?sslmode=verify-ca"],
    [cfg({ user: "a b@c:d", database: "1" }), "rediss://a%20b%40c%3Ad@cache.example.com:6379/1"],
    [cfg({ host: "::1", ssl: ssl("disable") }), "redis://[::1]:6379"],
    [
      cfg({
        host: "cache.internal",
        ssl: ssl("disable"),
        ssh: { host: "bastion", port: 2222, user: "deploy", auth: "key", keyFile: "/k", secretMode: "keyring" },
      }),
      "redis://cache.internal:6379?ssh=deploy%40bastion%3A2222&ssh-auth=key",
    ],
  ];
  for (const [config, url] of cases) {
    expect(toRedisUrl(config)).toBe(url);
    const back = parseRedisUrl(url).patch;
    expect(back.host, url).toBe(config.host);
    expect(back.port, url).toBe(config.port);
    expect(back.user, url).toBe(config.user);
    expect(back.database, url).toBe(config.database);
    expect(back.ssl?.mode, url).toBe(config.ssl.mode);
    expect(back.ssh?.host ?? null, url).toBe(config.ssh?.host ?? null);
    expect(toRedisUrl(cfg(back)), url).toBe(url);
  }
});

test("toRedisUrl never writes a host that is not one: a URL typed in Host would carry its password (review of #479)", () => {
  for (const host of ["redis://u:s3cretPW@cache.example.com", ":s3cretPW@h", "u:s3cretPW@h", "h/s3cretPW", "h s3cretPW"]) {
    const out = toRedisUrl(cfg({ host }));
    expect(out, host).not.toContain("s3cretPW");
    expect(out, host).toBe("rediss://:6379");
    expect(isRedisHost(host), host).toBe(false);
  }
  for (const host of ["cache.example.com", "10.0.0.5", "::1", "[::1]", "2001:db8::7", "redis7", ""]) {
    expect(isRedisHost(host), host).toBe(true);
  }
});

test("toRedisUrl: database 0 and the default user are left out; a mode Redis does not have is never written", () => {
  expect(toRedisUrl(cfg({ database: "0" }))).toBe("rediss://cache.example.com:6379");
  expect(toRedisUrl(cfg({ database: "" }))).toBe("rediss://cache.example.com:6379");
  expect(toRedisUrl(cfg({ user: "default" }))).toBe("rediss://cache.example.com:6379");
  // Not an index (a config edited by hand): left out, never written as is.
  expect(toRedisUrl(cfg({ database: "app" }))).toBe("rediss://cache.example.com:6379");
  // "prefer" is not a Redis mode (the form shows verify-full for it).
  const legacy = toRedisUrl(cfg({ ssl: ssl("prefer") }));
  expect(legacy).toBe("rediss://cache.example.com:6379");
  expect(legacy).not.toContain("prefer");
});
