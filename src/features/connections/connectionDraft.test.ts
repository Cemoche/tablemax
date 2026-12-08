import { describe, expect, test } from "vitest";
import type { ConnectionConfig, SshSettings } from "../../lib/types";
import { strings } from "../../lib/strings";
import {
  blankConnection,
  blankMongo,
  connectionSubtitle,
  driverPatch,
  forBackend,
  hostProblem,
  mongoHostsText,
  normalize,
  parseMongoHosts,
  rebaseDraft,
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

  test("only SQL Server is checked for now (#483); SQLite has no host", () => {
    for (const kind of ["postgres", "mySql", "mariaDb", "mongoDb", "redis", "sqlite"] as const) {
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
