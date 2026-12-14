// #483: a password in an imported connection URL reaches the keyring path only (the
// `password` of the answer, which the form sends apart). Every scheme the importer takes ×
// every place a URL can carry a password: what each saved field, the derived name, the
// subtitle, Copy URL, the warnings and the error messages hold. Fake passwords only (CLAUDE.md).
import { describe, expect, test } from "vitest";
import { blankConnection, connectionSubtitle, hostProblem, withUrlImport } from "../features/connections/connectionDraft";
import { importConnectionUrl, toConnectionUrl } from "./connectionUrl";
import { strings } from "./strings";
import type { ConnectionConfig } from "./types";

const FLAGS = { mongodb: true, sqlserver: true, redis: true, clickhouse: true };

/** Every scheme the URL importer takes (experimental ones with their flag on). */
const SCHEMES = [
  "postgres",
  "postgresql",
  "mysql",
  "mariadb",
  "sqlserver",
  "mssql",
  "clickhouse",
  "mongodb",
  "mongodb+srv",
  "redis",
  "rediss",
] as const;
type Scheme = (typeof SCHEMES)[number];

/** A database path each engine takes (a Redis database is an index). */
const db = (s: Scheme) => (s.startsWith("redis") ? "2" : "shop");

/** What must appear nowhere but in `password`: the password, its encoded form, its distinctive part. */
const traces = (pw: string) => [
  ...new Set([pw, encodeURIComponent(pw), ...["fixture", "tunnel"].filter((t) => pw.includes(t))]),
];

/** Everything of an accepted URL that is kept, shown or saved, the password aside. */
function keptText(answer: ReturnType<typeof importConnectionUrl>): string {
  if (!("ok" in answer)) return answer.error;
  const { config, password, warnings } = answer.ok;
  const draft: ConnectionConfig = withUrlImport(blankConnection(), config, password);
  return JSON.stringify({ config, warnings, draft, subtitle: connectionSubtitle(draft), url: toConnectionUrl(draft) });
}

function expectNoTrace(url: string, pw: string) {
  const answer = importConnectionUrl(url, FLAGS);
  const text = keptText(answer);
  for (const t of traces(pw)) expect(text, `${url} keeps "${t}"`).not.toContain(t);
  return answer;
}

describe("a password in user:password@ goes to the keyring path only", () => {
  const cases: [string, (s: Scheme) => string, string][] = [
    ["plain", (s) => `${s}://app:fixture-pass@db.example.com/${db(s)}`, "fixture-pass"],
    ["percent-encoded", (s) => `${s}://app:${encodeURIComponent("fixture@:/?#%pass")}@db.example.com/${db(s)}`, "fixture@:/?#%pass"],
    ["empty user", (s) => `${s}://:fixture-pass@db.example.com/${db(s)}`, "fixture-pass"],
    ["raw @", (s) => `${s}://app:fixture@pass@db.example.com/${db(s)}`, "fixture@pass"],
    ["raw :", (s) => `${s}://app:fixture:pass@db.example.com/${db(s)}`, "fixture:pass"],
    ["raw /", (s) => `${s}://app:fixture/pass@db.example.com/${db(s)}`, "fixture/pass"],
    ["raw ?", (s) => `${s}://app:fixture?pass@db.example.com/${db(s)}`, "fixture?pass"],
    ["raw #", (s) => `${s}://app:fixture#pass@db.example.com/${db(s)}`, "fixture#pass"],
  ];
  for (const [what, build, pw] of cases) {
    test.each(SCHEMES)(`${what}: %s`, (scheme) => {
      const url = build(scheme);
      const answer = expectNoTrace(url, pw);
      expect(answer, url).toHaveProperty("ok");
      if (!("ok" in answer)) return;
      expect(answer.ok.password, url).toBe(pw);
      expect(answer.ok.config.host, url).toBe("db.example.com");
      expect(hostProblem(withUrlImport(blankConnection(), answer.ok.config, pw)), url).toBeNull();
    });
  }

  test.each(SCHEMES)("a raw %% that is no escape: taken as written, or refused without a trace: %s", (scheme) => {
    const url = `${scheme}://app:fixture%pass@db.example.com/${db(scheme)}`;
    const answer = expectNoTrace(url, "fixture%pass");
    if ("ok" in answer) expect(answer.ok.password).toBe("fixture%pass");
  });
});

describe("a password cut short by a raw / ? # after digits is never read as a port, a database or a parameter", () => {
  // `app:1234` reads as a host and a port: what follows would be saved (database), shown
  // (a parameter's name) or lost (a fragment) while 1234 became the port (review of #558).
  // Refused, or (MongoDB, as its Node.js driver) read whole as the password.
  for (const sep of ["/", "?", "#"]) {
    test.each(SCHEMES)(`after "${sep}": %s`, (scheme) => {
      const pw = `1234${sep}fixture-pass`;
      const url = `${scheme}://app:${pw}@db.example.com/${db(scheme)}`;
      const answer = importConnectionUrl(url, FLAGS);
      if ("ok" in answer) {
        expect(scheme, url).toMatch(/^mongodb/);
        expect(answer.ok.password, url).toBe(pw);
        expect(answer.ok.config).toMatchObject({ host: "db.example.com", user: "app" });
        expect(keptText(answer), url).not.toMatch(/1234|fixture/);
        return;
      }
      for (const t of ["1234", "fixture", "app", "db.example.com"]) expect(answer.error, url).not.toContain(t);
    });
  }
});

describe("a password elsewhere than the user info is never kept", () => {
  test.each(SCHEMES)("a secret-named parameter is dropped with a note naming it, never its value: %s", (scheme) => {
    for (const name of ["password", "pwd", "sslpassword", "pass", "token", "secret", "apiKey"]) {
      const url = `${scheme}://app@db.example.com/${db(scheme)}?${name}=fixture-pass`;
      const answer = expectNoTrace(url, "fixture-pass");
      if ("ok" in answer) {
        expect(answer.ok.password, url).toBeNull();
        expect(answer.ok.warnings, url).toContain(strings.url.secretParamDropped(name));
      }
    }
  });

  test.each(SCHEMES)("JDBC / ADO style ;password= in the host, the user or the database is refused: %s", (scheme) => {
    for (const url of [
      `${scheme}://db.example.com;password=fixture-pass/${db(scheme)}`,
      `${scheme}://app;password=fixture-pass@db.example.com/${db(scheme)}`,
      `${scheme}://app@db.example.com/${db(scheme)};password=fixture-pass`,
      `${scheme}://app@db.example.com/${db(scheme)};Pwd=fixture-pass`,
    ]) {
      const answer = expectNoTrace(url, "fixture-pass");
      expect(answer, url).toHaveProperty("error");
    }
  });

  test.each(SCHEMES)("an ssh= tunnel's password is dropped: %s", (scheme) => {
    const url = `${scheme}://app@db.example.com/${db(scheme)}?ssh=${encodeURIComponent("deploy:tunnel-pass@bastion")}`;
    const answer = expectNoTrace(url, "tunnel-pass");
    if ("ok" in answer) expect(answer.ok.password).toBeNull();
  });

  test.each(SCHEMES)("a URL that cannot be read says what is wrong, never the URL: %s", (scheme) => {
    for (const url of [
      `${scheme}://app:fixture-pass@db.example.com:notaport/${db(scheme)}`,
      `${scheme}://app:fixture-pass@db.example.com:99999/${db(scheme)}`,
      `${scheme}://app:fixture-pass@/${db(scheme)}`,
      `${scheme}://app:fixture-pass@db example.com/${db(scheme)}`,
    ]) {
      const answer = importConnectionUrl(url, FLAGS);
      expect(answer, url).toHaveProperty("error");
      if ("error" in answer) for (const t of ["fixture", "app", "example"]) expect(answer.error, url).not.toContain(t);
    }
  });

  test("MongoDB options that hold a secret make the import impossible, named, never their value", () => {
    for (const option of [
      "proxyPassword=fixture-pass",
      "tlsCertificateKeyFilePassword=fixture-pass",
      "authMechanismProperties=AWS_SESSION_TOKEN:fixture-pass",
    ]) {
      const url = `mongodb://app@db.example.com/shop?${option}`;
      const answer = expectNoTrace(url, "fixture-pass");
      expect(answer, url).toHaveProperty("error");
    }
  });
});

describe("what a warning repeats is never a value (review of #586)", () => {
  test.each(SCHEMES)("an sslmode, an ssh-auth or a parameter name that holds a password: %s", (scheme) => {
    for (const query of [
      "sslmode=require;password=fixture-pass",
      "ssh-auth=fixture-pass",
      "password%3Dfixture-pass",
      "password:fixture-pass",
    ]) {
      expectNoTrace(`${scheme}://app@db.example.com/${db(scheme)}?${query}`, "fixture-pass");
    }
  });
});

describe("SQLite: a file has no password", () => {
  test("user info and secret parameters never reach the path", () => {
    for (const url of ["sqlite://app:fixture-pass@localhost/tmp/x.db", "sqlite:///tmp/x.db?password=fixture-pass"]) {
      const answer = expectNoTrace(url, "fixture-pass");
      if ("ok" in answer) {
        expect(answer.ok.password).toBeNull();
        expect(answer.ok.config.sqlitePath).toBe("/tmp/x.db");
      }
    }
    // A password cut short after digits (or none) would be the path.
    for (const url of ["sqlite://app:1234/fixture-pass@x/tmp/x.db", "sqlite://app:/fixture-pass@x/tmp/x.db"]) {
      const answer = importConnectionUrl(url, FLAGS);
      expect(answer, url).toHaveProperty("error");
    }
  });
});

describe("MongoDB: an @ after a host:port belongs to what follows it (#483, review of #479)", () => {
  test("without the / before ?, a MongoDB URI is refused: app:12?appName=x@host is no host app", () => {
    for (const url of ["mongodb://app:12?appName=fixture@db.example.com/shop", "mongodb://h:27017?appName=a"]) {
      expect(expectNoTrace(url, "fixture"), url).toHaveProperty("error");
    }
  });

  test("mongodb://h:27017/?appName=a@b is host h, not user h at host b", () => {
    const answer = importConnectionUrl("mongodb://h:27017/?appName=a@b", FLAGS);
    expect(answer).toMatchObject({ ok: { config: { host: "h", port: 27017, user: "" }, password: null } });
  });
});
