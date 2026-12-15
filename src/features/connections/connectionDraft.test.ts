import { describe, expect, test } from "vitest";
import type { ConnectionConfig, SshSettings } from "../../lib/types";
import { strings } from "../../lib/strings";
import { defaultSslModeFor, sslModesFor } from "../../lib/ssl";
import {
  connectionKey,
  sameAccount,
  tlsWeaker,
  blankConnection,
  clickHousePortFor,
  defaultModeFor,
  editDraft,
  isNativeClickHousePort,
  takesClientCert,
  withClickHousePort,
  blankMongo,
  blankRedis,
  connectionEndpoint,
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
  sslChoiceOf,
  sslModePicked,
  takeUriPassword,
  tidyHost,
  unwrapMongoUri,
  urlPasswordMovesStorage,
  withMongoUri,
  withSslChoice,
  withSslMode,
  withUrlImport,
  applyUriEdit,
  maskUri,
  uriEditIsSafe,
  uriEditOf,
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

  test("every engine's Host is a server name or an IP address (#483); SQLite has no host", () => {
    for (const kind of ["postgres", "mySql", "mariaDb", "mongoDb", "clickHouse", "redis", "sqlServer"] as const) {
      for (const host of [
        "postgres://app:fixture-pass@db.example.com/shop",
        "app:fixture-pass@db.example.com",
        ":fixture-pass@db.example.com",
        "db.example.com;password=fixture-pass",
        "Server=db.example.com;Pwd=fixture-pass",
        "db.example.com?password=fixture-pass",
        "db.example.com/shop",
        "db example.com",
        "db.example.com\u0000",
      ]) {
        expect(hostProblem({ ...ms, kind, host }), `${kind} ${host}`).toBe(strings.form.hostOnly);
      }
      for (const host of ["db.example.com", "10.0.0.5", "::1", "[fe80::1]", "db_1", " db.example.com "]) {
        expect(hostProblem({ ...ms, kind, host }), `${kind} ${host}`).toBeNull();
      }
    }
    // PostgreSQL's Host may be the directory of its Unix socket, never a user info.
    expect(hostProblem({ ...ms, kind: "postgres", host: "/var/run/postgresql" })).toBeNull();
    expect(hostProblem({ ...ms, kind: "postgres", host: "/tmp/app:fixture-pass@x" })).toBe(strings.form.hostOnly);
    for (const kind of ["mySql", "mariaDb", "mongoDb", "redis"] as const) {
      expect(hostProblem({ ...ms, kind, host: "/var/run/mysqld" }), kind).toBe(strings.form.hostOnly);
    }
    // The other engines take no SQL Server syntax, and SQLite has no host.
    for (const host of ["(local)", "h,1433", "tcp:h"]) expect(hostProblem({ ...ms, kind: "postgres", host }), host).toBeNull();
    expect(hostProblem({ ...ms, kind: "sqlite", host: "u:PW@h" })).toBeNull();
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
    for (const ok of ["localhost", "cache.example.com", "10.0.0.5", "::1", "[::1]", "2001:db8::7", "", " h "]) {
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
      // No engine's Host holds a backslash (#483).
      "srv\\x",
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

describe("ClickHouse drafts (plan ClickHouse step 1, Task 12)", () => {
  const ssl = (mode: ConnectionConfig["ssl"]["mode"]) => ({ ...blankConnection().ssl, mode });
  /** A new connection switched to ClickHouse the way the form does it (`editDraft`), then edited. */
  const ch = (over: Partial<ConnectionConfig> = {}): ConnectionConfig => {
    const blank = blankConnection();
    return editDraft(editDraft(blank, driverPatch(blank, "clickHouse"), null), over, null);
  };

  test("clickhouse_ssl_defaults_mirror_rust", () => {
    // `tls::default_ssl_mode_for(ClickHouse, host, over_ssh)` and `is_local_host` (tls.rs):
    // disable for a local host or through SSH, verify-full for a remote host reached
    // directly. The rows of `default_ssl_mode_for_clickhouse` come first. "Local" is the
    // shared `isLocalHost` (ssl.ts), never a look-alike name.
    const local = ["localhost", "LocalHost", "127.0.0.1", "127.1.2.3", "::1", "[::1]", "0:0:0:0:0:0:0:1", "/var/run/ch"];
    const remote = [
      "ch.example.com",
      "10.0.0.5",
      "0.0.0.0",
      "192.168.1.10",
      "::2",
      "[fe80::1]",
      "localhost.evil.com",
      "localhost.",
      "127.0.0.1.nip.io",
      "127.0.0.256",
      "evil-localhost",
      "128.0.0.1",
    ];
    const rows: [string, boolean, "disable" | "verifyFull"][] = [
      ["ch.example.com", false, "verifyFull"],
      ["ch.example.com", true, "disable"],
      ["localhost", false, "disable"],
      ["127.0.0.1", true, "disable"],
      ...local.flatMap((h): [string, boolean, "disable"][] => [[h, false, "disable"], [h, true, "disable"]]),
      ...remote.flatMap((h): [string, boolean, "disable" | "verifyFull"][] => [[h, false, "verifyFull"], [h, true, "disable"]]),
    ];
    for (const [host, overSsh, expected] of rows) {
      const why = `${host} ssh=${overSsh}`;
      expect(defaultSslModeFor("clickHouse", host, overSsh), why).toBe(expected);
      // What a new ClickHouse connection starts with in the form, and its port.
      const draft = ch({ host, ssh: overSsh ? ssh() : null });
      expect(draft.ssl.mode, why).toBe(expected);
      expect(defaultModeFor(draft), why).toBe(expected);
      expect(sslModePicked(draft, false), why).toBe(false);
      expect(draft.port, why).toBe(expected === "disable" ? 8123 : 8443);
      expect(sslModesFor("clickHouse"), why).toContain(draft.ssl.mode);
    }
  });

  test("ssl_modes_without_prefer: the four ClickHouse modes are kept as picked", () => {
    expect(sslModesFor("clickHouse")).toEqual(["disable", "require", "verifyCa", "verifyFull"]);
    const remote = ch({ host: "ch.example.com" });
    for (const mode of ["disable", "require", "verifyCa", "verifyFull"] as const) {
      expect(withSslChoice(remote, mode).ssl.mode, mode).toBe(mode);
      expect(normalize({ ...remote, ssl: ssl(mode) }).ssl.mode, mode).toBe(mode);
    }
  });

  test("prefer_becomes_disable when stored; carried over from another driver it is the host's default", () => {
    const remote = ch({ host: "ch.example.com" });
    const local = ch({ host: "localhost" });
    // As the plan says: a STORED prefer is disable, for a local host and a remote one alike
    // (the form then shows the clear-text warning for the remote one: ConnectionForm.test.tsx).
    expect(normalize({ ...remote, ssl: ssl("prefer") }).ssl.mode).toBe("disable");
    expect(normalize({ ...local, ssl: ssl("prefer") }).ssl.mode).toBe("disable");
    // ...and it stays the form's choice: another edit does not move it.
    const stored = { ...remote, ssl: ssl("prefer") };
    expect(sslModePicked(stored, false)).toBe(true);
    expect(sslChoiceOf(stored, false)).toBe("disable");
    expect(editDraft(normalize(stored), { name: "x" }, sslChoiceOf(stored, false)).ssl.mode).toBe("disable");
    expect(sslChoiceOf({ ...local, ssl: ssl("prefer") }, false)).toBeNull();
    // Loading never moves the port: a stored 8443 with prefer stays 8443 (an HTTP request to
    // an HTTPS port fails; a silent 8123 would send everything in clear text).
    expect(normalize({ ...remote, port: 8443, ssl: ssl("prefer") }).port).toBe(8443);
    // A prefer chosen on another driver and carried over by a switch (review of #558): the
    // ClickHouse default for the host, never plain HTTP to a remote host.
    expect(withSslChoice(remote, "prefer").ssl.mode).toBe("verifyFull");
    expect(withSslChoice(local, "prefer").ssl.mode).toBe("disable");
    const pg = { ...blankConnection(), host: "ch.example.com", ssl: ssl("prefer") };
    const choice = sslChoiceOf(pg, false);
    expect(choice).toBe("prefer");
    expect(editDraft(pg, driverPatch(pg, "clickHouse"), choice)).toMatchObject({ ssl: { mode: "verifyFull" }, port: 8443 });
    const pgSsh = { ...pg, ssh: ssh() };
    expect(editDraft(pgSsh, driverPatch(pgSsh, "clickHouse"), "prefer")).toMatchObject({ ssl: { mode: "disable" }, port: 8123 });
    // Redis does the same.
    expect(editDraft(pg, driverPatch(pg, "redis"), choice).ssl.mode).toBe("verifyFull");
    // A value written by hand that is no mode: the default for the host, not the first mode.
    const bogus = "verify-everything" as ConnectionConfig["ssl"]["mode"];
    expect(normalize({ ...remote, ssl: ssl(bogus) }).ssl.mode).toBe("verifyFull");
    expect(normalize({ ...remote, ssl: ssl(bogus), ssh: ssh() }).ssl.mode).toBe("disable");
    expect(normalize({ ...local, ssl: ssl(bogus) }).ssl.mode).toBe("disable");
  });

  test("default_port_follows_tls_until_edited", () => {
    expect(clickHousePortFor("disable")).toBe(8123);
    for (const mode of ["require", "verifyCa", "verifyFull"] as const) expect(clickHousePortFor(mode)).toBe(8443);
    // A new local connection: HTTP on 8123; a TLS mode picked: 8443; back to disable: 8123.
    let c = ch();
    expect(c).toMatchObject({ host: "localhost", port: 8123, ssl: { mode: "disable" } });
    c = withClickHousePort(c, { ...c, ssl: ssl("verifyFull") });
    expect(c.port).toBe(8443);
    c = withClickHousePort(c, { ...c, ssl: ssl("require") });
    expect(c.port).toBe(8443);
    c = withClickHousePort(c, { ...c, ssl: ssl("disable") });
    expect(c.port).toBe(8123);
    // The default following the host moves the port too, while it is a default.
    c = editDraft(c, { host: "ch.example.com" }, null);
    expect(c).toMatchObject({ port: 8443, ssl: { mode: "verifyFull" } });
    c = editDraft(c, { ssh: ssh() }, null);
    expect(c).toMatchObject({ port: 8123, ssl: { mode: "disable" } });
    // A typed port is the user's: no TLS change moves it, whatever it is.
    for (const typed of [18123, 9000, 443, 80, 8124]) {
      let t = editDraft(ch(), { port: typed }, null);
      expect(t.port).toBe(typed);
      t = withClickHousePort(t, { ...t, ssl: ssl("verifyFull") });
      expect(t.port, `${typed}`).toBe(typed);
      t = editDraft(t, { host: "ch.example.com" }, null);
      expect(t.port, `${typed}`).toBe(typed);
    }
    // 8443 typed while on disable is not 8123's default: it stays when TLS is turned on and off.
    let https = editDraft(ch(), { port: 8443 }, null);
    https = withClickHousePort(https, { ...https, ssl: ssl("verifyFull") });
    expect(https.port).toBe(8443);
    // The port never changes the TLS mode.
    expect(editDraft(ch(), { port: 8443 }, null).ssl.mode).toBe("disable");
    expect(editDraft(ch({ host: "ch.example.com" }), { port: 8123 }, null).ssl.mode).toBe("verifyFull");
    // Other drivers: the port is never touched by a TLS change.
    const pg = blankConnection();
    expect(withClickHousePort(pg, { ...pg, ssl: ssl("verifyFull") }).port).toBe(5432);
    // Leaving ClickHouse gives the other engine its port.
    expect(editDraft(c, driverPatch(c, "postgres"), null).port).toBe(5432);
  });

  test("native_port_warns: 9000 and 9440 are the native protocol's", () => {
    expect(isNativeClickHousePort(9000)).toBe(true);
    expect(isNativeClickHousePort(9440)).toBe(true);
    for (const p of [8123, 8443, 18123, 9001, 0]) expect(isNativeClickHousePort(p), `${p}`).toBe(false);
  });

  test("the Host is a server name or an IP address: a URL or user:password@host typed there is held", () => {
    for (const host of ["ch.example.com", "10.0.0.5", "::1", "[fe80::1]", " ch.example.com "]) {
      expect(hostProblem(ch({ host })), host).toBeNull();
    }
    for (const host of [
      "clickhouse://u:PW@ch.example.com",
      "u:PW@ch.example.com",
      "u@ch",
      "ch/db",
      "ch db",
      "/var/run/ch",
      // Review of #558: nothing a host name holds, and the field is saved.
      "ch\\db",
      "ch;readonly=0",
      "ch?x",
      "ch#x",
      "ch\u0001x",
      "ch\u007f",
    ]) {
      expect(hostProblem(ch({ host })), host).toBe(strings.form.hostOnly);
      expect(hostProblem(ch({ host, ssh: ssh() })), host).toBe(strings.form.hostOnly);
    }
  });

  test("password storages: keyring, ask or none; none goes back to the keyring on another SQL engine", () => {
    const c = ch();
    expect(c).toMatchObject({ kind: "clickHouse", passwordMode: "keyring", database: null, mongo: null, redis: null });
    const none = { ...c, passwordMode: "none" as const };
    expect(driverPatch(none, "clickHouse").passwordMode).toBe("none");
    expect(driverPatch(none, "postgres").passwordMode).toBe("keyring");
    expect(driverPatch(none, "redis").passwordMode).toBe("none");
    expect(driverPatch({ ...c, passwordMode: "ask" }, "mySql").passwordMode).toBe("ask");
    // A PostgreSQL URL imported over a ClickHouse draft without a password.
    expect(withUrlImport(none, { kind: "postgres", host: "db" }).passwordMode).toBe("keyring");
    expect(withUrlImport(none, { kind: "clickHouse", host: "ch" }).passwordMode).toBe("none");
    expect(withUrlImport(none, { kind: "clickHouse", host: "ch" }, "pw").passwordMode).toBe("keyring");
  });

  test("a client certificate and key are kept: ClickHouse takes them (spec §4, shared tls.rs)", () => {
    expect(takesClientCert("clickHouse")).toBe(true);
    const withCert = { ...blankConnection(), ssl: { mode: "verifyFull" as const, caFile: "/ca", certFile: "/c", keyFile: "/k" } };
    expect(driverPatch(withCert, "clickHouse").ssl).toBeUndefined();
  });

  test("forBackend sends the user as typed: empty is the server's default user", () => {
    const c = ch({ host: "ch.example.com", user: "" });
    expect(forBackend(c, null, null)).toBe(c);
    expect(forBackend(c, null, null).user).toBe("");
  });
});

describe("connectionKey and sameAccount (#597)", () => {
  test("the key leaves out what stays in the app, and holds everything sent", () => {
    const c = cfg(null);
    const local: Partial<ConnectionConfig>[] = [
      { name: "other" },
      { color: "swatch-5" },
      { envTag: "prod" },
      { group: "team" },
      { safeMode: "confirmAll" },
      { id: "x" },
    ];
    for (const over of local) expect(connectionKey({ ...c, ...over })).toBe(connectionKey(c));
    const sent: Partial<ConnectionConfig>[] = [
      { host: "elsewhere" },
      { port: 1 },
      { user: "other" },
      { database: "other" },
      { kind: "mySql" },
      { passwordMode: "ask" },
      { ssl: { ...c.ssl, mode: "disable" } },
      { ssh: ssh() },
    ];
    for (const over of sent) expect(connectionKey({ ...c, ...over })).not.toBe(connectionKey(c));
  });

  test("the same account: driver, host, port and user", () => {
    const c = cfg(null);
    expect(sameAccount(c, { ...c, database: "other", ssl: { ...c.ssl, mode: "disable" } })).toBe(true);
    for (const over of [{ host: "x" }, { port: 1 }, { user: "x" }, { kind: "mySql" as const }]) {
      expect(sameAccount(c, { ...c, ...over })).toBe(false);
    }
  });
});

describe("sameAccount covers the MongoDB topology; tlsWeaker mirrors store.rs (#597)", () => {
  const mongo = (over: Partial<NonNullable<ConnectionConfig["mongo"]>> = {}): ConnectionConfig => ({
    ...cfg(null, { kind: "mongoDb", port: 27017 }),
    mongo: { srv: false, extraHosts: [], authSource: null, authMechanism: "default", replicaSet: null, options: [], ...over },
  });
  test("an added host, SRV or another mechanism is another account; auth source and options are not", () => {
    const m = mongo();
    expect(sameAccount(m, mongo({ extraHosts: ["evil.example:27017"] }))).toBe(false);
    expect(sameAccount(m, mongo({ srv: true }))).toBe(false);
    expect(sameAccount(m, mongo({ authMechanism: "plain" }))).toBe(false);
    expect(sameAccount(m, mongo({ authSource: "admin", replicaSet: "rs0", options: [["appName", "tm"]] }))).toBe(true);
  });

  const MODES = ["disable", "prefer", "require", "verifyCa", "verifyFull"] as const;
  test.each(MODES.flatMap((from, i) => MODES.map((to, j) => [from, to, j < i] as const)))(
    "%s -> %s weaker: %s",
    (from, to, weaker) => {
      const ssl = (mode: (typeof MODES)[number]) => ({ mode, caFile: null, certFile: null, keyFile: null });
      expect(tlsWeaker(ssl(from), ssl(to))).toBe(weaker);
    },
  );
  test("another CA file is weaker only under a verify mode", () => {
    const ssl = (mode: (typeof MODES)[number], caFile: string | null) => ({ mode, caFile, certFile: null, keyFile: null });
    expect(tlsWeaker(ssl("verifyFull", "/x.pem"), ssl("verifyFull", "/y.pem"))).toBe(true);
    expect(tlsWeaker(ssl("verifyCa", null), ssl("verifyFull", "/x.pem"))).toBe(true);
    expect(tlsWeaker(ssl("require", "/x.pem"), ssl("verifyFull", "/y.pem"))).toBe(false);
    expect(tlsWeaker(ssl("verifyFull", "/x.pem"), { ...ssl("verifyFull", "/x.pem"), certFile: "/c.pem" })).toBe(false);
  });
});

describe("a password typed in the MongoDB URI before its @ (#651)", () => {
  test.each([
    ["mongodb://alice:se", "mongodb://alice:••"],
    ["mongodb://alice:", "mongodb://alice:"],
    ["mongodb://:pw", "mongodb://:••"],
    ["mongodb://alice:12", "mongodb://alice:12"],
    ["mongodb://alice:123456", "mongodb://alice:••••••"],
    ["mongodb://alice:p:w,x", "mongodb://alice:•••••"],
    // A raw "/", "?" or "#" does not end it: everything up to the end is hidden.
    ["mongodb://alice:pa/s?s#t", "mongodb://alice:••••••••"],
    ["mongodb://alice:pw🔑", "mongodb://alice:••••"],
    ["\"mongodb+srv://alice:pw", "\"mongodb+srv://alice:••"],
    // ":," is no port; ":12," reads as a host list (residual).
    ["mongodb://alice:,pw", "mongodb://alice:•••"],
    ["mongodb://alice:12,pw", "mongodb://alice:12,pw"],
    ["mongodb://host:27017", "mongodb://host:27017"],
    ["mongodb://host:27017/db", "mongodb://host:27017/db"],
    ["mongodb://h1:27017,h2:27017/db?replicaSet=rs", "mongodb://h1:27017,h2:27017/db?replicaSet=rs"],
    ["mongodb://h1,h2:x", "mongodb://h1,h2:x"],
    ["mongodb+srv://cluster.example/db", "mongodb+srv://cluster.example/db"],
    ["mongodb://[::1]:27017", "mongodb://[::1]:27017"],
    ["mongodb://[::1", "mongodb://[::1"],
    ["mongodb://alice@h:27017", "mongodb://alice@h:27017"],
    ["mongodb://alice@h:2x", "mongodb://alice@h:••"],
    ["mongodb://alice:pw@h", "mongodb://alice:pw@h"],
    ["postgresql://alice:pw", "postgresql://alice:pw"],
  ])("%s shows %s", (text, shown) => {
    expect(maskUri(text, null)).toBe(shown);
  });

  const at = "mongodb://alice:".length;
  test("a hidden part stays hidden while its ':' is there: digits typed into it are not a port", () => {
    const real = "mongodb://alice:secret";
    let next = applyUriEdit(real, at, { start: at, end: real.length, insert: "" });
    expect(next).toEqual({ text: "mongodb://alice:", maskFrom: at, caret: at });
    next = applyUriEdit(real, at, { start: at, end: real.length, insert: "123" });
    expect(next.maskFrom).toBe(at);
    expect(maskUri(next.text, next.maskFrom)).toBe("mongodb://alice:•••");
    // Never hidden: a port stays in clear.
    expect(applyUriEdit("mongodb://host:", null, { start: 15, end: 15, insert: "2" }).maskFrom).toBeNull();
    // An edit before the ":" moves the hidden part; one over the ":" takes the hidden text with it.
    expect(applyUriEdit(real, at, { start: 10, end: 10, insert: "x" })).toEqual({ text: "mongodb://xalice:secret", maskFrom: at + 1, caret: 11 });
    expect(applyUriEdit(real, at, { start: at - 1, end: at, insert: "" })).toEqual({ text: "mongodb://alice", maskFrom: null, caret: at - 1 });
  });

  test("an edit inside a surrogate pair moves to its ends: no lone surrogate", () => {
    const real = "mongodb://alice:a🔑b";
    const inside = at + 2; // between the two halves of the key
    const next = applyUriEdit(real, at, { start: inside, end: inside, insert: "x" });
    expect(next.text).toBe("mongodb://alice:ax🔑b");
    expect(applyUriEdit(real, at, { start: inside, end: inside + 1, insert: "" }).text).toBe("mongodb://alice:a🔑b".replace("🔑", ""));
  });

  test("each handled inputType says what it changes; anything else is not handled", () => {
    const t = "mongodb://alice:se-cret";
    expect(uriEditOf(t, 18, 18, "insertText", "x")).toEqual({ start: 18, end: 18, insert: "x" });
    expect(uriEditOf(t, 16, 18, "insertFromPaste", "a\nb")).toEqual({ start: 16, end: 18, insert: "ab" });
    expect(uriEditOf(t, 18, 18, "deleteContentBackward", null)).toEqual({ start: 17, end: 18, insert: "" });
    expect(uriEditOf(t, 18, 18, "deleteContentForward", null)).toEqual({ start: 18, end: 19, insert: "" });
    expect(uriEditOf(t, t.length, t.length, "deleteWordBackward", null)).toEqual({ start: 19, end: t.length, insert: "" });
    expect(uriEditOf(t, 16, 16, "deleteWordForward", null)).toEqual({ start: 16, end: 18, insert: "" });
    expect(uriEditOf("a🔑", 3, 3, "deleteContentBackward", null)).toEqual({ start: 1, end: 3, insert: "" });
    for (const type of ["historyUndo", "historyRedo", "insertFromDrop", "deleteByDrag", "insertReplacementText", "formatBold", "insertText-"]) {
      expect(uriEditOf(t, 18, 18, type, "x"), type).toBeNull();
    }
    expect(uriEditOf(t, 18, 18, "insertText", null)).toBeNull();
  });

  test("the last check refuses a dot read back as text, or a shown text of another length", () => {
    expect(uriEditIsSafe("mongodb://alice:pw", "mongodb://alice:pwx", "x", "mongodb://alice:•••")).toBe(true);
    expect(uriEditIsSafe("mongodb://alice:pw", "mongodb://alice:•wx", "x", "mongodb://alice:•••")).toBe(false);
    expect(uriEditIsSafe("mongodb://alice:pw", "mongodb://alice:pw•", "•", "mongodb://alice:•••")).toBe(true);
    expect(uriEditIsSafe("mongodb://alice:pw", "mongodb://alice:pwx", "x", "mongodb://alice:••")).toBe(false);
  });
});

describe("connectionEndpoint and connectionSubtitle: every shape a saved connection can take", () => {
  const mongo = (over: Partial<ConnectionConfig> = {}, m: Partial<NonNullable<ConnectionConfig["mongo"]>> = {}) =>
    cfg(null, { kind: "mongoDb", host: "db.example.com", port: 27017, mongo: { ...blankMongo(), ...m }, ...over });
  const leaks = (text: string) => /undefined|NaN|:0\b|secret|fake|user:|@/.test(text);

  test("host and port; a missing, zero or invalid port is not shown", () => {
    expect(connectionEndpoint(mongo())).toBe("db.example.com:27017");
    expect(connectionEndpoint(mongo({ port: 0 }))).toBe("db.example.com");
    expect(connectionEndpoint(mongo({ port: Number.NaN }))).toBe("db.example.com");
    expect(connectionEndpoint(mongo({ port: 70000 }))).toBe("db.example.com");
    expect(connectionEndpoint(mongo({ port: undefined as unknown as number }))).toBe("db.example.com");
    expect(connectionEndpoint(cfg(null, { kind: "postgres", host: "pg", port: 5432 }))).toBe("pg:5432");
  });

  test("a mongodb+srv connection never shows a port, whatever the saved one is", () => {
    expect(connectionEndpoint(mongo({ host: "cluster0.example.net" }, { srv: true }))).toBe("cluster0.example.net");
    expect(connectionEndpoint(mongo({ host: "cluster0.example.net", port: 0 }, { srv: true }))).toBe("cluster0.example.net");
    expect(connectionEndpoint(mongo({ host: "cluster0.example.net" }, { srv: true, extraHosts: ["x:1"] }))).toBe("cluster0.example.net");
    expect(connectionEndpoint(mongo({ host: "cluster0.example.net" }, { srv: false }))).toBe("cluster0.example.net:27017");
    expect(connectionEndpoint({ ...mongo({ host: "cluster0.example.net" }), mongo: null })).toBe("cluster0.example.net:27017");
  });

  test("a replica set shows two hosts, then how many more", () => {
    expect(connectionEndpoint(mongo({}, { extraHosts: ["b.example.com:27018"] }))).toBe("db.example.com:27017, b.example.com:27018");
    const many = mongo({}, { extraHosts: ["b:1", "c:2", "d:3"] });
    expect(connectionEndpoint(many)).toBe("db.example.com:27017, b:1 +2");
    expect(connectionEndpoint(mongo({}, { extraHosts: ["", "  "] }))).toBe("db.example.com:27017");
  });

  test("an IPv6 literal is bracketed", () => {
    expect(connectionEndpoint(mongo({ host: "::1" }))).toBe("[::1]:27017");
    expect(connectionEndpoint(mongo({ host: "[::1]" }))).toBe("[::1]:27017");
    expect(connectionEndpoint(mongo({ host: "::1", port: 0 }))).toBe("[::1]");
    expect(connectionEndpoint(mongo({}, { extraHosts: ["[fe80::1]:27018"] }))).toBe("db.example.com:27017, [fe80::1]:27018");
  });

  test("a host that was saved as a whole URI never shows its user info", () => {
    const uris = [
      "mongodb://user:fakepw@db.example.com:27017/shop?replicaSet=rs0",
      "mongodb+srv://user:fakepw@cluster0.example.net/shop?retryWrites=true",
      "mongodb://user:fakepw@a.example.com,b.example.com/shop",
      "mongodb://user:fake/pw@db.example.com/shop",
      "user:fakepw@db.example.com",
      "mongodb://user:fakepw",
      "mongodb://user:fakepw@",
      "mongodb://user:fakepw@@@",
    ];
    for (const host of uris) {
      for (const srv of [false, true]) {
        const c = mongo({ host, port: 27017 }, { srv });
        const text = [connectionEndpoint(c), connectionSubtitle(c)].join("|");
        expect(text, host).not.toMatch(/fake|user/);
        expect(text, host).not.toMatch(/undefined|NaN|:0\b|mongodb|\//);
      }
    }
    expect(connectionEndpoint(mongo({ host: "mongodb://user:fakepw@db.example.com:27017/shop?x=1" }))).toBe("db.example.com:27017");
    expect(connectionEndpoint(mongo({ host: "mongodb+srv://u:fakepw@cluster0.example.net/shop" }, { srv: true }))).toBe("cluster0.example.net");
    expect(connectionEndpoint(mongo({}, { extraHosts: ["user:fakepw@b.example.com:27018"] }))).toBe("db.example.com:27017, b.example.com:27018");
  });

  test("an empty or malformed host gives an empty endpoint, never a stray port or word", () => {
    for (const host of ["", "  ", "mongodb://", "mongodb://user:fakepw@", undefined as unknown as string, null as unknown as string]) {
      const c = mongo({ host });
      expect(connectionEndpoint(c), String(host)).toBe("");
      expect(leaks(connectionSubtitle(c)), String(host)).toBe(false);
    }
    expect(connectionSubtitle(mongo({ host: "" }))).toBe("local");
  });

  test("an overlong host is cut", () => {
    expect(connectionEndpoint(mongo({ host: "h".repeat(300) })).length).toBeLessThan(100);
  });

  test("an SSH tunnel does not change the endpoint of the database", () => {
    expect(connectionEndpoint(mongo({ ssh: ssh() }))).toBe("db.example.com:27017");
  });

  test("connectionSubtitle uses the endpoint: srv, IPv6 and several hosts", () => {
    expect(connectionSubtitle(mongo({ host: "cluster0.example.net", database: "shop" }, { srv: true }))).toBe("local : cluster0.example.net : shop");
    expect(connectionSubtitle(mongo({ host: "::1" }))).toBe("local : [::1]:27017");
    expect(connectionSubtitle(mongo({}, { extraHosts: ["b:1"] }))).toBe("local : db.example.com:27017, b:1");
    expect(connectionSubtitle({ ...mongo({ host: "c.example.net" }), mongo: null })).toBe("local : c.example.net:27017");
  });
});
