import { execFileSync } from "node:child_process";
import {
  chmodSync, cpSync, mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";

// #157: `test-dbs.sh env` must point at the secrets of the stack that is running, else at
// the checkout's own .test-secrets/, else (a worktree before `up`) at the main checkout's.
const tmp = realpathSync(mkdtempSync(join(tmpdir(), "tablemax-test-dbs-")));
afterAll(() => rmSync(tmp, { recursive: true, force: true }));

const git = (cwd, ...args) =>
  execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd, stdio: "pipe" });
const which = (name) => execFileSync("bash", ["-c", `command -v ${name}`], { encoding: "utf8" }).trim();

// A PATH holding the tools the script needs, with no docker, or with a fake one that
// reports a running pg16 container whose compose working_dir is `stackDir` ("" = none).
function pathWith(name, stackDir) {
  const bin = join(tmp, `bin-${name}`);
  mkdirSync(bin, { recursive: true });
  for (const tool of ["bash", "git", "head", "dirname"]) symlinkSync(which(tool), join(bin, tool));
  if (stackDir !== undefined) {
    const script = stackDir
      ? `#!/bin/bash\\ncase "$1" in ps) echo abc123;; inspect) echo '${stackDir}';; esac\\n`
      : `#!/bin/bash\\n:\\n`;
    writeFileSync(join(bin, "docker"), script.replace(/\\n/g, "\n"));
    chmodSync(join(bin, "docker"), 0o755);
  }
  return bin;
}
const env = (root, bin) =>
  execFileSync(which("bash"), [join(root, "scripts/test-dbs.sh"), "env"], {
    cwd: tmp,
    encoding: "utf8",
    env: { ...process.env, PATH: bin },
  });
const dirs = (out) => ({
  tls: /TABLEMAX_TEST_TLS_DIR=(.*)/.exec(out)[1],
  ssh: /TABLEMAX_TEST_SSH_DIR=(.*)/.exec(out)[1],
});
const secretsOf = (root) => ({ tls: join(root, ".test-secrets/tls"), ssh: join(root, ".test-secrets/ssh") });

// test-dbs.sh is a bash script for Docker on Linux/macOS dev machines; not meant to run on Windows.
// (vitest still runs the factory of a skipped suite, so the setup below is guarded too.)
const onWindows = process.platform === "win32";
describe.skipIf(onWindows)("scripts/test-dbs.sh env", () => {
  if (onWindows) return;
  const main = join(tmp, "main");
  const worktree = join(tmp, "wt");
  const other = join(tmp, "other");
  const noDocker = pathWith("none"); // no docker at all: only the symlinked tools
  const noStack = pathWith("nostack", "");
  mkdirSync(join(main, "scripts"), { recursive: true });
  cpSync(join(import.meta.dirname, "test-dbs.sh"), join(main, "scripts/test-dbs.sh"));
  writeFileSync(join(main, "README"), "x");
  git(main, "init", "-q", "-b", "main");
  git(main, "add", "-A");
  git(main, "commit", "-q", "-m", "init");
  git(main, "worktree", "add", "-q", "-b", "feature", worktree);
  mkdirSync(join(other, ".test-secrets"), { recursive: true });
  const stack = pathWith("stack", other);

  it("uses the checkout's own .test-secrets when no stack runs", () => {
    mkdirSync(join(main, ".test-secrets"), { recursive: true });
    expect(dirs(env(main, noDocker))).toEqual(secretsOf(main));
    expect(dirs(env(main, noStack))).toEqual(secretsOf(main));
  });

  it("in a worktree without its own, resolves them from the main checkout", () => {
    mkdirSync(join(main, ".test-secrets"), { recursive: true });
    expect(dirs(env(worktree, noDocker))).toEqual(secretsOf(main));
    expect(dirs(env(worktree, noStack))).toEqual(secretsOf(main));
  });

  it("takes them from the checkout that owns the running stack", () => {
    expect(dirs(env(main, stack))).toEqual(secretsOf(other));
    expect(dirs(env(worktree, stack))).toEqual(secretsOf(other));
  });

  it("in a worktree that generated its own, keeps its own when no stack runs", () => {
    mkdirSync(join(worktree, ".test-secrets"), { recursive: true });
    expect(dirs(env(worktree, noDocker))).toEqual(secretsOf(worktree));
  });

  // ClickHouse: two URLs over HTTP (owner and read-only user) and the HTTPS host port.
  const clickhouseEnv = (ports) => {
    const { TABLEMAX_TEST_CLICKHOUSE_PORT: _http, TABLEMAX_TEST_CLICKHOUSE_TLS_PORT: _tls, ...rest } =
      process.env;
    return execFileSync(which("bash"), [join(main, "scripts/test-dbs.sh"), "env"], {
      cwd: tmp,
      encoding: "utf8",
      env: { ...rest, ...ports, PATH: noDocker },
    });
  };

  it("prints the three ClickHouse variables with the default ports", () => {
    const out = clickhouseEnv({});
    expect(out.split("\n").filter((line) => line.includes("CLICKHOUSE"))).toEqual([
      "export TABLEMAX_TEST_CLICKHOUSE_URLS='http://tablemax:tablemax@127.0.0.1:18123/tablemax_test'",
      "export TABLEMAX_TEST_CLICKHOUSE_READER_URL='http://reader:tablemax@127.0.0.1:18123/tablemax_test'",
      "export TABLEMAX_TEST_CLICKHOUSE_TLS_PORT=18443",
    ]);
  });

  it("prints the ClickHouse variables with the chosen ports", () => {
    const out = clickhouseEnv({
      TABLEMAX_TEST_CLICKHOUSE_PORT: "19123",
      TABLEMAX_TEST_CLICKHOUSE_TLS_PORT: "19443",
    });
    expect(out).toContain("@127.0.0.1:19123/tablemax_test'\n");
    expect(out).not.toContain(":18123/");
    expect(out).toContain("export TABLEMAX_TEST_CLICKHOUSE_TLS_PORT=19443\n");
  });

  it("switches the experimental ClickHouse flag on, beside MongoDB", () => {
    const flags = /TABLEMAX_EXPERIMENTAL=(.*)/.exec(clickhouseEnv({}))[1].split(",");
    expect(flags).toContain("mongodb");
    expect(flags).toContain("clickhouse");
  });
});
