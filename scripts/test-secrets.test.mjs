import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";

// The server certificate of the test stack carries one DNS name per service that offers TLS.
// A checkout whose .test-secrets/ predates a service gets a new server certificate from the
// same CA on the next run; nothing else changes.
const NAMES = ["localhost", "pg16", "mysql8", "mariadb11", "mongo7", "mssql", "clickhouse25", "redis7"];

// test-secrets.sh is a bash script for Linux/macOS dev machines (openssl, ssh-keygen); not
// meant to run on Windows. (vitest still runs the factory of a skipped suite.)
const onWindows = process.platform === "win32";
const tmp = realpathSync(mkdtempSync(join(tmpdir(), "tablemax-test-secrets-")));
afterAll(() => rmSync(tmp, { recursive: true, force: true }));

describe.skipIf(onWindows)("scripts/test-secrets.sh server certificate", () => {
  if (onWindows) return;
  const root = join(tmp, "checkout");
  const tls = join(root, ".test-secrets/tls");
  mkdirSync(join(root, "scripts"), { recursive: true });
  cpSync(join(import.meta.dirname, "test-secrets.sh"), join(root, "scripts/test-secrets.sh"));

  const run = () => execFileSync("bash", [join(root, "scripts/test-secrets.sh")], { cwd: tmp, encoding: "utf8" });
  const openssl = (/** @type {string[]} */ ...args) => execFileSync("openssl", args, { cwd: tmp, encoding: "utf8", stdio: "pipe" });
  const file = (/** @type {string} */ name) => readFileSync(join(tls, name), "utf8");
  // The DNS names of server.pem, in the order of the certificate.
  const names = () =>
    [...openssl("x509", "-noout", "-ext", "subjectAltName", "-in", join(tls, "server.pem")).matchAll(/DNS:([^,\s]+)/g)]
      .map((match) => match[1]);
  // Replaces server.pem and server.key by a certificate of the same CA for `dnsNames` only,
  // as an older version of the script would have written it.
  const olderServer = (/** @type {string[]} */ dnsNames) => {
    const ext = join(tmp, "older.ext");
    writeFileSync(ext, `subjectAltName=${dnsNames.map((name) => `DNS:${name}`).join(",")}\n`);
    openssl("genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", join(tls, "server.key"));
    openssl("req", "-new", "-key", join(tls, "server.key"), "-subj", "/CN=localhost", "-out", join(tmp, "older.csr"));
    openssl(
      "x509", "-req", "-in", join(tmp, "older.csr"), "-CA", join(tls, "ca.pem"), "-CAkey", join(tls, "ca.key"),
      "-CAcreateserial", "-days", "1", "-extfile", ext, "-out", join(tls, "server.pem"),
    );
  };

  it("writes a server certificate with every service name, and no IP address", () => {
    expect(run()).toContain("test TLS material written");
    expect(names()).toEqual(NAMES);
    expect(openssl("x509", "-noout", "-ext", "subjectAltName", "-in", join(tls, "server.pem"))).not.toMatch(/IP/);
  }, 120_000); // four RSA keys and seven SSH keys: slow on a busy machine

  it("keeps a complete certificate on the next run", () => {
    const before = file("server.pem");
    expect(run()).not.toContain("re-issued");
    expect(file("server.pem")).toBe(before);
  });

  it.each([
    ["material from before mongo7, mssql, clickhouse25 and redis7", "mongo7 mssql clickhouse25 redis7", ["localhost", "pg16", "mysql8", "mariadb11"]],
    ["material from before mssql", "mssql", NAMES.filter((name) => name !== "mssql")],
    ["material from before redis7", "redis7", NAMES.filter((name) => name !== "redis7")],
    // A longer name that only starts like a wanted one does not count for it.
    ["a look-alike name", "clickhouse25", [...NAMES.filter((name) => name !== "clickhouse25"), "clickhouse255"]],
  ])("re-issues the certificate from the same CA: %s", (_case, missing, olderNames) => {
    const kept = Object.fromEntries(["ca.pem", "ca.key", "foreign-ca.pem", "client.pem", "client.key"].map((name) => [name, file(name)]));
    olderServer(olderNames);
    const older = file("server.pem");

    expect(run()).toContain(`test server certificate re-issued with ${missing} in`);

    expect(file("server.pem")).not.toBe(older);
    expect(names()).toEqual(NAMES);
    for (const [name, content] of Object.entries(kept)) expect(file(name)).toBe(content);
    expect(openssl("verify", "-CAfile", join(tls, "ca.pem"), join(tls, "server.pem"))).toContain("OK");
    // mongod reads the certificate and its key from one file: it follows the new pair.
    expect(file("mongo.pem")).toBe(file("server.pem") + file("server.key"));
  }, 120_000);
});
