import { describe, expect, test } from "vitest";
import type { ConnectionConfig, SshSettings } from "../../lib/types";
import { strings } from "../../lib/strings";
import {
  blankConnection,
  blankMongo,
  blankRedis,
  connectionSubtitle,
  driverPatch,
  forBackend,
  hostProblem,
  mongoHostsText,
  normalize,
  parseMongoHosts,
  rebaseDraft,
  redisDatabaseError,
  redisProblem,
  redisSeparatorError,
  sameDraft,
  sqliteFileDraft,
  sslModePicked,
  takeUriPassword,
  tidyHost,
  unwrapMongoUri,
  urlPasswordMovesStorage,
  withMongoUri,
  withSslChoice,
  withSslMode,
  withUrlImport,
} from "./connectionDraft";

const ssh = (over: Partial<SshSettings> = {}): SshSettings => ({
  host: "bastion",
  port: null,
  user: null,
  auth: "key",
  keyFile: null,
  secretMode: "keyring",
  ...over,
});
const cfg = (s: SshSettings | null, over: Partial<ConnectionConfig> = {}): ConnectionConfig => ({
  ...blankConnection(),
  ssh: s,
  ...over,
});

test("key auth without a typed or stored passphrase is sent as secret mode none", () => {
  expect(forBackend(cfg(ssh()), null, null).ssh?.secretMode).toBe("none");
  expect(forBackend(cfg(ssh()), null, "pp").ssh?.secretMode).toBe("keyring");
  expect(forBackend(cfg(ssh()), ssh(), null).ssh?.secretMode).toBe("keyring");
  expect(forBackend(cfg(ssh()), ssh({ auth: "password" }), null).ssh?.secretMode).toBe("none");
  expect(forBackend(cfg(ssh({ secretMode: "ask" })), null, null).ssh?.secretMode).toBe("ask");
});

test("the agent never has a secret; password auth is sent unchanged", () => {
  expect(forBackend(cfg(ssh({ auth: "agent" })), null, null).ssh?.secretMode).toBe("none");
  const pw = cfg(ssh({ auth: "password" }));
  expect(forBackend(pw, null, null)).toBe(pw);
  const direct = cfg(null);
  expect(forBackend(direct, null, null)).toBe(direct);
});

test("withSslMode defaults until picked and never keeps verify-ca on MySQL", () => {
  const remote = cfg(null, { host: "db.example.com" });
  expect(withSslMode(remote, false).ssl.mode).toBe("verifyFull");
  expect(withSslMode(cfg(ssh(), { host: "db.example.com" }), false).ssl.mode).toBe("prefer");
  expect(withSslMode(remote, true).ssl.mode).toBe("prefer");
  const verifyCa = { ...remote, ssl: { ...remote.ssl, mode: "verifyCa" as const } };
  expect(withSslMode(verifyCa, true).ssl.mode).toBe("verifyCa");
  expect(withSslMode({ ...verifyCa, kind: "mySql" }, true).ssl.mode).toBe("verifyFull");
  expect(withSslMode({ ...verifyCa, kind: "mariaDb" }, true).ssl.mode).toBe("verifyFull");
});

test("default_port_1433", () => {
  const pg = cfg(null, { host: "db.example.com" });
  const patch = driverPatch(pg, "sqlServer");
  expect(patch).toMatchObject({ kind: "sqlServer", port: 1433, passwordMode: "keyring", mongo: null });
  // Leaving SQL Server puts the other driver's port back.
  const ms = { ...pg, ...patch };
  expect(driverPatch(ms, "postgres").port).toBe(5432);
  expect(driverPatch(ms, "mySql").port).toBe(3306);
  // SQLite has no port: the one in place stays.
  expect(driverPatch(ms, "sqlite").port).toBe(1433);
});

test("SQL Server drafts: no verify-ca, no client certificate", () => {
  const remote = cfg(null, { kind: "sqlServer", host: "db.example.com", port: 1433 });
  // Defaults as the other SQL drivers: verify-full for a remote host, prefer locally or over SSH.
  expect(withSslMode(remote, false).ssl.mode).toBe("verifyFull");
  expect(withSslMode({ ...remote, host: "localhost" }, false).ssl.mode).toBe("prefer");
  expect(withSslMode({ ...remote, ssh: ssh() }, false).ssl.mode).toBe("prefer");
  // verify-ca is not offered: the closest stricter mode; the four offered ones are kept.
  expect(withSslChoice(remote, "verifyCa").ssl.mode).toBe("verifyFull");
  for (const mode of ["disable", "prefer", "require", "verifyFull"] as const) {
    expect(withSslChoice(remote, mode).ssl.mode).toBe(mode);
  }
  expect(normalize({ ...remote, ssl: { ...remote.ssl, mode: "verifyCa" } }).ssl.mode).toBe("verifyFull");
  // Switching to SQL Server drops the client certificate and key it cannot use; the CA file stays.
  const pg = cfg(null, { ssl: { mode: "verifyFull", caFile: "/ca.pem", certFile: "/c.pem", keyFile: "/k.pem" } });
  expect(driverPatch(pg, "sqlServer").ssl).toEqual({ mode: "verifyFull", caFile: "/ca.pem", certFile: null, keyFile: null });
  expect(driverPatch(pg, "mariaDb").ssl).toBeUndefined();
  expect(driverPatch(pg, "sqlite").ssl).toBeUndefined();
  // The password is kept like the other server drivers; no MongoDB settings.
  expect(normalize(remote).passwordMode).toBe("keyring");
  expect(normalize(remote).mongo ?? null).toBeNull();
});

describe("hostProblem: a Host that cannot be used, with fixed text (#327)", () => {
  const ms = cfg(null, { kind: "sqlServer", host: "db.example.com", port: 1433 });
  const t = strings.sqlServer.form;

  test("a plain server name, an IP address or an IPv6 literal is fine", () => {
    for (const host of ["srv", "db.example.com", "10.0.0.5", "::1", "[fe80::1]", " db.example.com "]) {
      expect(hostProblem({ ...ms, host }), host).toBeNull();
    }
  });

  test("a URL or user:password@host is not a server: its password would be saved as the host", () => {
    const hosts = [
      "sqlserver://sa:PW@db.example.com",
      "mssql://sa:PW@db.example.com",
      "sa:PW@db.example.com",
      "sa@db.example.com",
      "db.example.com/shop",
      "db example com",
      "db.example.com\tshop",
    ];
    for (const host of hosts) {
      expect(hostProblem({ ...ms, host }), host).toBe(strings.form.hostOnly);
      // Through a tunnel too.
      expect(hostProblem({ ...ms, host, ssh: ssh() }), host).toBe(strings.form.hostOnly);
    }
  });

  test("named instance: server\\INSTANCE says to give the port", () => {
    expect(hostProblem({ ...ms, host: "srv\\SQLEXPRESS" })).toBe(t.namedInstance);
    expect(hostProblem({ ...ms, host: "10.0.0.5\\INST", ssh: ssh() })).toBe(t.namedInstance);
    expect(t.namedInstance).toMatch(/port/i);
  });

  test("protocol prefix: tcp:server, np:, lpc:, admin:", () => {
    for (const host of ["tcp:db.example.com", "TCP:db.example.com,1433", "np:srv", "lpc:srv", "admin:srv"]) {
      expect(hostProblem({ ...ms, host }), host).toBe(t.protocolPrefix);
    }
  });

  test("local aliases: (local), (localdb)\\…, a dot", () => {
    for (const host of ["(local)", "(LocalDB)\\MSSQLLocalDB", ".", " . "]) {
      expect(hostProblem({ ...ms, host }), host).toBe(t.localAlias);
    }
  });

  test("server,port is fine (tidyHost splits it); a comma without a port is not", () => {
    expect(hostProblem({ ...ms, host: "db.example.com,1433" })).toBeNull();
    // The port is still to be typed: no error flashes under the field.
    expect(hostProblem({ ...ms, host: "db.example.com," })).toBeNull();
    for (const host of ["db.example.com,0", "db.example.com,70000", "db.example.com,abc", "a,b,1433"]) {
      expect(hostProblem({ ...ms, host }), host).toBe(t.commaPort);
    }
  });

  test("only SQL Server and Redis (#297) are checked for now (#483); SQLite has no host", () => {
    for (const kind of ["postgres", "mySql", "mariaDb", "mongoDb", "sqlite"] as const) {
      for (const host of ["srv\\SQLEXPRESS", "/var/run/postgresql", "u:PW@h", "(local)", "h,1433"]) {
        expect(hostProblem({ ...ms, kind, host }), `${kind} ${host}`).toBeNull();
      }
    }
  });
});

test("tidyHost: SQL Server's server,port becomes Host and Port; spaces around a host go", () => {
  const ms = cfg(null, { kind: "sqlServer", host: "db.example.com,1444", port: 1433 });
  expect(tidyHost(ms)).toMatchObject({ host: "db.example.com", port: 1444 });
  expect(tidyHost({ ...ms, host: " 10.0.0.5 , 50123 " })).toMatchObject({ host: "10.0.0.5", port: 50123 });
  // Not a port: left for hostProblem to refuse.
  const bad = { ...ms, host: "db.example.com,0" };
  expect(tidyHost(bad)).toBe(bad);
  expect(tidyHost({ ...ms, host: " db.example.com " })).toMatchObject({ host: "db.example.com", port: 1433 });
  // A comma left without its port is dropped.
  expect(tidyHost({ ...ms, host: "db.example.com, " })).toMatchObject({ host: "db.example.com", port: 1433 });
  expect(tidyHost({ ...ms, kind: "mySql", host: "db.example.com," }).host).toBe("db.example.com,");
  const clean = { ...ms, host: "db.example.com" };
  expect(tidyHost(clean)).toBe(clean);
  // A comma means nothing to the other engines.
  expect(tidyHost({ ...ms, kind: "postgres" })).toMatchObject({ host: "db.example.com,1444", port: 1433 });
  const lite = cfg(null, { kind: "sqlite", host: " x " });
  expect(tidyHost(lite)).toBe(lite);
});

test("a URL's password sets the storage to the keyring, where its field is; without one the storage stays (#327)", () => {
  const ask = cfg(null, { passwordMode: "ask" });
  const imported = { kind: "sqlServer" as const, host: "db.example.com", port: 1433 };
  expect(withUrlImport(ask, imported, "pw").passwordMode).toBe("keyring");
  expect(urlPasswordMovesStorage(ask, imported, "pw")).toBe(true);
  expect(withUrlImport(ask, imported, null).passwordMode).toBe("ask");
  expect(withUrlImport(ask, imported).passwordMode).toBe("ask");
  expect(urlPasswordMovesStorage(ask, imported, null)).toBe(false);
  // Already the keyring: nothing to say.
  expect(urlPasswordMovesStorage(cfg(null), imported, "pw")).toBe(false);
  // The password is no part of the draft.
  expect(JSON.stringify(withUrlImport(ask, imported, "s3cret"))).not.toContain("s3cret");
});

test("SQLite is sent without SSH settings", () => {
  const lite = cfg(ssh({ auth: "password" }), { kind: "sqlite" });
  expect(forBackend(lite, null, null).ssh).toBeNull();
});

test("a stored MySQL verify-ca connection loads as verify-full", () => {
  const stored = cfg(null, { kind: "mySql", ssl: { ...blankConnection().ssl, mode: "verifyCa" } });
  expect(normalize(stored).ssl.mode).toBe("verifyFull");
  const pg = { ...stored, kind: "postgres" as const };
  expect(normalize(pg).ssl.mode).toBe("verifyCa");
});

test("a loaded SSL mode counts as picked only when it is not the default", () => {
  const ssl = (mode: ConnectionConfig["ssl"]["mode"]) => ({ ...blankConnection().ssl, mode });
  expect(sslModePicked(null, false)).toBe(false);
  expect(sslModePicked(cfg(null, { host: "localhost", ssl: ssl("prefer") }), false)).toBe(false);
  expect(sslModePicked(cfg(null, { host: "db.example.com", ssl: ssl("verifyFull") }), false)).toBe(false);
  expect(sslModePicked(cfg(ssh(), { host: "db.example.com", ssl: ssl("prefer") }), false)).toBe(false);
  expect(sslModePicked(cfg(null, { host: "db.example.com", ssl: ssl("require") }), false)).toBe(true);
  expect(sslModePicked(cfg(null, { host: "localhost", ssl: ssl("verifyFull") }), false)).toBe(true);
  // A URL that stated its sslmode keeps it even when it is the default.
  expect(sslModePicked(cfg(null, { host: "localhost", ssl: ssl("prefer") }), true)).toBe(true);
});

test("connectionSubtitle: tag : host:port : database, the file path for SQLite", () => {
  const pg = cfg(null, { envTag: "prod", host: "db.example.com", port: 5432, database: "shop" });
  expect(connectionSubtitle(pg)).toBe("prod : db.example.com:5432 : shop");
  expect(connectionSubtitle({ ...pg, database: null })).toBe("prod : db.example.com:5432");
  const lite = cfg(null, { kind: "sqlite", host: "", port: 0, sqlitePath: "/data/a.db" });
  expect(connectionSubtitle(lite)).toBe("local : /data/a.db");
  expect(connectionSubtitle({ ...lite, sqlitePath: null })).toBe("local");
});

test("withUrlImport: the URL's fields over the draft; a nameless draft is named after the database", () => {
  const blank = blankConnection();
  const imported = withUrlImport(blank, { kind: "mySql", host: "db.example.com", port: 3306, database: "shop" });
  expect(imported).toMatchObject({ kind: "mySql", host: "db.example.com", port: 3306, database: "shop", name: "shop" });
  expect(withUrlImport(blank, { host: "h", database: null }).name).toBe("h");
  expect(withUrlImport(blank, { kind: "sqlite", sqlitePath: "/data/a.db" }).name).toBe("a.db");
  // A saved connection keeps who it is: id, name, colour, tag, group, safe mode.
  const saved = cfg(null, {
    id: "abc",
    name: "Shop",
    color: "swatch-3",
    envTag: "prod",
    group: "Work",
    safeMode: "confirmAll",
  });
  expect(withUrlImport(saved, { host: "other", database: "x" })).toMatchObject({
    id: "abc",
    name: "Shop",
    color: "swatch-3",
    envTag: "prod",
    group: "Work",
    safeMode: "confirmAll",
    host: "other",
    database: "x",
  });
});

test("sameDraft ignores key order and null / absent fields, not a changed value", () => {
  const a = blankConnection();
  expect("safeMode" in a).toBe(false);
  expect(sameDraft(a, { ...a, safeMode: null })).toBe(true);
  expect(sameDraft(a, { ...a, safeMode: undefined })).toBe(true);
  expect(sameDraft(a, { ...a, ssl: { keyFile: null, certFile: null, caFile: null, mode: a.ssl.mode } })).toBe(true);
  expect(sameDraft(a, { ...a, name: "x" })).toBe(false);
  expect(sameDraft(a, { ...a, ssl: { ...a.ssl, caFile: "/ca.pem" } })).toBe(false);
  expect(sameDraft(a, { ...a, safeMode: "off" })).toBe(false);
});

test("rebaseDraft: untouched fields take the stored value, edited ones stay", () => {
  const baseline = cfg(null, { id: "x", name: "Shop", host: "a", safeMode: null });
  const draft = { ...baseline, host: "b" };
  const stored = { ...baseline, safeMode: "confirmAll" as const, name: "Shop (renamed)" };
  expect(rebaseDraft(draft, baseline, stored)).toEqual({ ...stored, host: "b" });
  // An edit that puts back the stored value is kept as is.
  expect(rebaseDraft({ ...baseline, safeMode: "off" }, baseline, stored).safeMode).toBe("off");
});

test("sqliteFileDraft: a new SQLite connection on the file, named after it without its extension (#117)", () => {
  const d = sqliteFileDraft("/home/u/data/app.sqlite3");
  expect(d).toMatchObject({ id: "", name: "app", kind: "sqlite", sqlitePath: "/home/u/data/app.sqlite3" });
  expect(d.passwordMode).toBe("none");
  expect(d.ssh).toBeNull();
  expect(sqliteFileDraft("C:\\data\\shop.db").name).toBe("shop");
  expect(sqliteFileDraft("/x/archive.tar.db").name).toBe("archive.tar");
  expect(sqliteFileDraft("/x/noext").name).toBe("noext");
  expect(sqliteFileDraft("/x/.hidden").name).toBe(".hidden");
});

describe("MongoDB drafts (#70)", () => {
  const mongo = (over: Partial<ConnectionConfig> = {}): ConnectionConfig =>
    normalize({ ...blankConnection(), ...driverPatch(blankConnection(), "mongoDb"), ...over });
  const ssl = (mode: ConnectionConfig["ssl"]["mode"]) => ({ ...blankConnection().ssl, mode });

  test("switching to MongoDB adds its settings and port 27017; leaving it drops them", () => {
    const m = mongo();
    expect(m.port).toBe(27017);
    expect(m.mongo).toEqual(blankMongo());
    const back = { ...m, ...driverPatch(m, "postgres") };
    expect(back.port).toBe(5432);
    expect(back.mongo ?? null).toBeNull();
    // A loaded MongoDB connection without its settings gets the defaults (the backend needs them).
    expect(normalize({ ...blankConnection(), kind: "mongoDb", ssl: ssl("disable") }).mongo).toEqual(blankMongo());
  });

  test("default TLS: disable on a local host or through SSH, verify-full for a remote host or SRV", () => {
    expect(mongo({ host: "localhost" }).ssl.mode).toBe("disable");
    expect(mongo({ host: "db.example.com" }).ssl.mode).toBe("verifyFull");
    expect(mongo({ host: "db.example.com", ssh: ssh() }).ssl.mode).toBe("disable");
    expect(mongo({ host: "localhost", mongo: { ...blankMongo(), srv: true } }).ssl.mode).toBe("verifyFull");
  });

  test("a picked mode MongoDB does not offer falls back; verify-full through SSH becomes require", () => {
    const local = mongo({ host: "localhost" });
    expect(withSslMode({ ...local, ssl: ssl("prefer") }, true).ssl.mode).toBe("disable");
    expect(withSslMode({ ...local, ssl: ssl("verifyCa") }, true).ssl.mode).toBe("verifyFull");
    expect(withSslMode({ ...local, ssl: ssl("verifyFull"), ssh: ssh() }, true).ssl.mode).toBe("require");
    expect(withSslMode({ ...local, ssl: ssl("require"), ssh: ssh() }, true).ssl.mode).toBe("require");
    // A stored MongoDB mode equal to its own default keeps following host and SSH.
    expect(sslModePicked(mongo({ host: "localhost" }), false)).toBe(false);
    expect(sslModePicked(mongo({ host: "db.example.com" }), false)).toBe(false);
    expect(sslModePicked({ ...mongo({ host: "localhost" }), ssl: ssl("require") }, false)).toBe(true);
  });

  test("withMongoUri: the URI's fields over the draft, which keeps its name, SSH and password storage", () => {
    const draft = mongo({ name: "Shop", passwordMode: "ask", ssh: ssh() });
    const next = withMongoUri(draft, {
      kind: "mongoDb",
      host: "db.example.com",
      port: 27018,
      user: "alice",
      database: "shop",
      ssl: ssl("verifyFull"),
      ssh: null,
      mongo: { ...blankMongo(), authSource: "admin" },
    });
    expect(next).toMatchObject({ name: "Shop", passwordMode: "ask", host: "db.example.com", port: 27018 });
    expect(next.ssh).toEqual(ssh());
    // The URI states the TLS mode; through the tunnel verify-full is not possible.
    expect(next.ssl.mode).toBe("require");
    expect(next.mongo?.authSource).toBe("admin");
  });

  test("takeUriPassword: the password leaves the URI text, valid or not", () => {
    expect(takeUriPassword("mongodb://alice:s3cret@db/shop")).toEqual({ text: "mongodb://alice@db/shop", password: "s3cret" });
    expect(takeUriPassword("mongodb+srv://a:p%40ss@cluster0.example.net")).toEqual({
      text: "mongodb+srv://a@cluster0.example.net",
      password: "p@ss",
    });
    // Not yet valid (no host): the password is taken all the same.
    expect(takeUriPassword("mongodb://alice:s3cret@")).toEqual({ text: "mongodb://alice@", password: "s3cret" });
    // A ":" just typed in the user part stays until a password follows it.
    expect(takeUriPassword("mongodb://alice:@db")).toEqual({ text: "mongodb://alice:@db", password: null });
    expect(takeUriPassword("mongodb://alice@db/x?a=b:c@d")).toEqual({ text: "mongodb://alice@db/x?a=b:c@d", password: null });
    expect(takeUriPassword("mongodb://db")).toEqual({ text: "mongodb://db", password: null });
  });

  test("takeUriPassword: a raw /, ? or # in the password, a quoted or NAME= paste (review of #280)", () => {
    expect(takeUriPassword("mongodb://alice:12/cret@db.example.com/shop")).toEqual({
      text: "mongodb://alice@db.example.com/shop",
      password: "12/cret",
    });
    expect(takeUriPassword("mongodb://alice:pa?ss@db/shop")).toEqual({ text: "mongodb://alice@db/shop", password: "pa?ss" });
    expect(takeUriPassword("mongodb://alice:pa#ss@db/shop")).toEqual({ text: "mongodb://alice@db/shop", password: "pa#ss" });
    expect(takeUriPassword('"mongodb://alice:s3cret@db/shop"')).toEqual({ text: '"mongodb://alice@db/shop"', password: "s3cret" });
    expect(takeUriPassword("MONGO_URL=mongodb+srv://alice:s3/cret@cluster0.example.net/shop")).toEqual({
      text: "MONGO_URL=mongodb+srv://alice@cluster0.example.net/shop",
      password: "s3/cret",
    });
  });

  test("unwrapMongoUri: the URI out of quotes or a NAME= line; anything else is left alone", () => {
    expect(unwrapMongoUri('"mongodb://alice@db/shop"')).toBe("mongodb://alice@db/shop");
    expect(unwrapMongoUri("MONGO_URL=mongodb://db/shop")).toBe("mongodb://db/shop");
    expect(unwrapMongoUri("export MONGO_URL='mongodb+srv://c.example.net/?appName=x';")).toBe(
      "mongodb+srv://c.example.net/?appName=x",
    );
    expect(unwrapMongoUri("mongodb://db")).toBe("mongodb://db");
    expect(unwrapMongoUri("see mongodb://db")).toBeNull();
    expect(unwrapMongoUri('"mongodb://db')).toBeNull();
  });

  test("withSslChoice: a chosen verify-full is require through SSH and verify-full again without it", () => {
    const local = mongo({ host: "localhost" });
    expect(withSslChoice({ ...local, ssh: ssh() }, "verifyFull").ssl.mode).toBe("require");
    expect(withSslChoice(local, "verifyFull").ssl.mode).toBe("verifyFull");
    // No choice: the default for the host and tunnel.
    expect(withSslChoice({ ...local, host: "db.example.com" }, null).ssl.mode).toBe("verifyFull");
    expect(withSslChoice({ ...local, host: "db.example.com", ssh: ssh() }, null).ssl.mode).toBe("disable");
  });

  test("switching to MongoDB drops the client certificate and key it cannot use", () => {
    const pg = cfg(null, { ssl: { mode: "verifyFull", caFile: "/ca.pem", certFile: "/c.pem", keyFile: "/k.pem" } });
    expect(driverPatch(pg, "mongoDb").ssl).toEqual({ mode: "verifyFull", caFile: "/ca.pem", certFile: null, keyFile: null });
    expect(driverPatch(pg, "mySql").ssl).toBeUndefined();
  });

  test("other hosts: a comma-separated list, the default port added", () => {
    expect(parseMongoHosts("h2, h3:27018,,[::1]:27019 ")).toEqual(["h2:27017", "h3:27018", "[::1]:27019"]);
    expect(parseMongoHosts(" ")).toEqual([]);
    expect(mongoHostsText(["h2:27017", "h3:27018"])).toBe("h2:27017, h3:27018");
  });

  test("forBackend drops advanced options without a value", () => {
    const m = mongo({ mongo: { ...blankMongo(), options: [["appName", "tm"], ["maxPoolSize", " "]] } });
    expect(forBackend(m, null, null).mongo?.options).toEqual([["appName", "tm"]]);
  });
});

describe("Redis drafts (#297)", () => {
  const redis = (over: Partial<ConnectionConfig> = {}): ConnectionConfig =>
    normalize({ ...blankConnection(), ...driverPatch(blankConnection(), "redis"), ...over });
  const ssl = (mode: ConnectionConfig["ssl"]["mode"]) => ({ ...blankConnection().ssl, mode });

  test("switching to Redis: port 6379, no password, database 0, separator ':'; leaving it undoes that", () => {
    const r = redis();
    expect(r).toMatchObject({ kind: "redis", port: 6379, passwordMode: "none", database: null });
    expect(r.redis).toEqual({ separator: ":" });
    expect(blankRedis()).toEqual({ separator: ":" });
    const back = { ...r, ...driverPatch(r, "postgres") };
    expect(back).toMatchObject({ kind: "postgres", port: 5432, passwordMode: "keyring" });
    expect(back.redis ?? null).toBeNull();
    // A database name is not an index, and an index is not a name: neither is carried over.
    const pg = { ...blankConnection(), database: "shop" };
    expect(driverPatch(pg, "redis").database).toBeNull();
    expect(driverPatch({ ...r, database: "3" }, "mySql").database).toBeNull();
    expect("database" in driverPatch(pg, "mySql")).toBe(false);
    // A chosen storage is kept on Redis; "ask" is kept when leaving it.
    expect(driverPatch({ ...r, passwordMode: "keyring" }, "redis").passwordMode).toBe("keyring");
    expect(driverPatch({ ...r, passwordMode: "ask" }, "postgres").passwordMode).toBe("ask");
    // A client certificate and key are kept (Redis takes them).
    const withCert = { ...blankConnection(), ssl: { mode: "verifyFull" as const, caFile: "/ca", certFile: "/c", keyFile: "/k" } };
    expect(driverPatch(withCert, "redis").ssl).toBeUndefined();
    // A stored Redis connection without its settings gets the defaults.
    expect(normalize({ ...blankConnection(), kind: "redis", ssl: ssl("disable") }).redis).toEqual({ separator: ":" });
    expect(normalize({ ...r, redis: { separator: "/" } }).redis).toEqual({ separator: "/" });
  });

  test("default TLS: disable on a local host or through SSH, verify-full for a remote host; never prefer", () => {
    expect(redis({ host: "localhost" }).ssl.mode).toBe("disable");
    expect(redis({ host: "127.0.0.1" }).ssl.mode).toBe("disable");
    expect(redis({ host: "cache.example.com" }).ssl.mode).toBe("verifyFull");
    expect(redis({ host: "cache.example.com", ssh: ssh() }).ssl.mode).toBe("disable");
    // A default mode is not a picked one: it follows the host.
    expect(sslModePicked(redis({ host: "localhost" }), false)).toBe(false);
    expect(sslModePicked(redis({ host: "cache.example.com" }), false)).toBe(false);
    expect(sslModePicked({ ...redis({ host: "cache.example.com" }), ssl: ssl("disable") }, false)).toBe(true);
    // "prefer" (picked on another driver, or in a config written by hand) is not a Redis
    // mode: the default for the host, never a mode that could fall back to clear text.
    const remote = redis({ host: "cache.example.com" });
    expect(withSslChoice(remote, "prefer").ssl.mode).toBe("verifyFull");
    expect(withSslChoice(redis({ host: "localhost" }), "prefer").ssl.mode).toBe("disable");
    expect(normalize({ ...remote, ssl: ssl("prefer") }).ssl.mode).toBe("verifyFull");
    // The four Redis modes are kept as picked.
    for (const mode of ["disable", "require", "verifyCa", "verifyFull"] as const) {
      expect(withSslChoice(remote, mode).ssl.mode, mode).toBe(mode);
    }
  });

  test("the database is an index from 0 to 2^31 - 1, or empty for 0", () => {
    for (const ok of [null, "", "0", "3", "15", "2147483647"]) expect(redisDatabaseError(ok), `${ok}`).toBeNull();
    for (const bad of ["abc", "-1", "+1", "1.5", " 3", "3 ", "db3", "2147483648", "99999999999999999999"]) {
      expect(redisDatabaseError(bad), bad).toBe(strings.redisForm.databaseInvalid);
    }
  });

  test("the key separator: empty or up to 8 characters, never a backslash", () => {
    for (const ok of [":", "", "/", "::", "|", ".", "12345678", "→→→→→→→→", "😀😀😀😀😀😀😀😀"]) {
      expect(redisSeparatorError(ok), ok).toBeNull();
    }
    expect(redisSeparatorError("\\")).toBe(strings.redisForm.separatorBackslash);
    expect(redisSeparatorError("a\\b")).toBe(strings.redisForm.separatorBackslash);
    expect(redisSeparatorError("123456789")).toBe(strings.redisForm.separatorTooLong);
  });

  test("a Redis host with @, / or a space inside is not a host: a URL typed there carries its password (review of #479)", () => {
    for (const ok of ["localhost", "cache.example.com", "10.0.0.5", "::1", "[::1]", "2001:db8::7", "", " h ", "srv\\x"]) {
      expect(hostProblem(redis({ host: ok })), ok).toBeNull();
    }
    for (const bad of [
      "redis://u:s3cretPW@cache.example.com",
      "rediss://cache.example.com",
      ":s3cretPW@h",
      "u@h",
      "h/2",
      "/run/redis.sock",
      "h :6379",
    ]) {
      expect(hostProblem(redis({ host: bad })), bad).toBe(strings.form.hostOnly);
      expect(hostProblem(redis({ host: bad, ssh: ssh() })), bad).toBe(strings.form.hostOnly);
    }
    // The one rule and the one fixed message of every checked engine: nothing of the field.
    expect(strings.form.hostOnly).not.toMatch(/s3cretPW|cache\.example/);
    // Not `redisProblem`'s: the Host has its own line and its own hold.
    expect(redisProblem(redis({ host: "u:pw@h" }))).toBeNull();
  });

  test("forBackend writes a Redis database index in its plain form: 007 is 7 (review of #479)", () => {
    expect(forBackend(redis({ database: "007" }), null, null).database).toBe("7");
    expect(forBackend(redis({ database: "00" }), null, null).database).toBe("0");
    expect(forBackend(redis({ database: "0" }), null, null).database).toBe("0");
    expect(forBackend(redis({ database: null }), null, null).database).toBeNull();
    // Through SSH too, and nothing else changes.
    const tunnelled = redis({ database: "012", ssh: ssh({ auth: "password" }) });
    expect(forBackend(tunnelled, null, null)).toEqual({ ...tunnelled, database: "12" });
    // Another driver's database is a name: left as written.
    expect(forBackend({ ...blankConnection(), database: "007" }, null, null).database).toBe("007");
  });

  test("redisProblem: what holds Save, Test and Connect; nothing for another driver", () => {
    expect(redisProblem(redis())).toBeNull();
    expect(redisProblem(redis({ database: "x" }))).toBe(strings.redisForm.databaseInvalid);
    expect(redisProblem(redis({ redis: { separator: "\\" } }))).toBe(strings.redisForm.separatorBackslash);
    expect(redisProblem({ ...blankConnection(), database: "x", redis: { separator: "\\" } })).toBeNull();
  });

  test("withUrlImport: a Redis URL names a new connection after its host and proposes its password", () => {
    const blank = blankConnection();
    const patch = { kind: "redis" as const, host: "cache.example.com", port: 6380, user: "", database: "2", ssh: null };
    // A password in the URL: storage goes to the keyring, where the form shows its field.
    const withPassword = withUrlImport(blank, patch, "pw");
    expect(withPassword).toMatchObject({ kind: "redis", name: "cache.example.com", database: "2", passwordMode: "keyring" });
    expect(withPassword.redis).toEqual({ separator: ":" });
    expect(JSON.stringify(withPassword)).not.toContain("pw");
    expect(withUrlImport({ ...redis(), passwordMode: "ask" }, patch, "pw").passwordMode).toBe("keyring");
    // No password in the URL: a connection that becomes a Redis one has none; a Redis one keeps its storage.
    expect(withUrlImport(blank, patch, null).passwordMode).toBe("none");
    expect(withUrlImport(blank, patch).passwordMode).toBe("none");
    expect(withUrlImport({ ...redis(), passwordMode: "ask" }, patch, null).passwordMode).toBe("ask");
    // The separator is a local choice: the URL does not reset it.
    expect(withUrlImport(redis({ redis: { separator: "/" } }), patch, null).redis).toEqual({ separator: "/" });
    // A Redis draft that takes another engine's URL loses what is Redis only.
    const pg = withUrlImport(redis({ redis: { separator: "/" } }), { kind: "postgres", host: "db", port: 5432, database: "shop" }, null);
    expect(pg).toMatchObject({ kind: "postgres", passwordMode: "keyring", database: "shop" });
    expect(pg.redis ?? null).toBeNull();
    // The other engines: the shared rule (a URL's password sets the keyring), nothing of Redis.
    expect(withUrlImport({ ...blank, passwordMode: "ask" }, { kind: "mySql", host: "h" }, "pw").passwordMode).toBe("keyring");
    expect(withUrlImport({ ...blank, passwordMode: "ask" }, { kind: "mySql", host: "h" }, null).passwordMode).toBe("ask");
  });

  test("connectionSubtitle names a Redis database db<N>", () => {
    expect(connectionSubtitle(redis({ host: "cache", database: "3" }))).toBe("local : cache:6379 : db3");
    expect(connectionSubtitle(redis({ host: "cache" }))).toBe("local : cache:6379");
    // Not an index (a config written by hand): shown as it is.
    expect(connectionSubtitle(redis({ host: "cache", database: "x" }))).toBe("local : cache:6379 : x");
  });

  test("forBackend sends a Redis connection as the form holds it", () => {
    const r = redis({ database: "3", redis: { separator: "" } });
    expect(forBackend(r, null, null)).toBe(r);
  });
});
