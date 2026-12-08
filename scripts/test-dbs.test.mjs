import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";

// #157: `test-dbs.sh env` printed the worktree's own (missing) .test-secrets/.
const tmp = realpathSync(mkdtempSync(join(tmpdir(), "tablemax-test-dbs-")));
afterAll(() => rmSync(tmp, { recursive: true, force: true }));

const git = (cwd, ...args) =>
  execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd, stdio: "pipe" });
const env = (root) =>
  execFileSync("bash", [join(root, "scripts/test-dbs.sh"), "env"], { cwd: tmp, encoding: "utf8" });
const dirs = (out) => ({
  tls: /TABLEMAX_TEST_TLS_DIR=(.*)/.exec(out)[1],
  ssh: /TABLEMAX_TEST_SSH_DIR=(.*)/.exec(out)[1],
});

describe("scripts/test-dbs.sh env", () => {
  const main = join(tmp, "main");
  const worktree = join(tmp, "wt");
  mkdirSync(join(main, "scripts"), { recursive: true });
  cpSync(join(import.meta.dirname, "test-dbs.sh"), join(main, "scripts/test-dbs.sh"));
  writeFileSync(join(main, "README"), "x");
  git(main, "init", "-q", "-b", "main");
  git(main, "add", "-A");
  git(main, "commit", "-q", "-m", "init");
  git(main, "worktree", "add", "-q", "-b", "feature", worktree);

  it("uses the checkout's own .test-secrets", () => {
    mkdirSync(join(main, ".test-secrets"), { recursive: true });
    expect(dirs(env(main))).toEqual({
      tls: join(main, ".test-secrets/tls"),
      ssh: join(main, ".test-secrets/ssh"),
    });
  });

  it("in a worktree without its own, resolves them from the main checkout", () => {
    expect(dirs(env(worktree))).toEqual({
      tls: join(main, ".test-secrets/tls"),
      ssh: join(main, ".test-secrets/ssh"),
    });
  });

  it("in a worktree that generated its own, keeps its own", () => {
    mkdirSync(join(worktree, ".test-secrets"), { recursive: true });
    expect(dirs(env(worktree))).toEqual({
      tls: join(worktree, ".test-secrets/tls"),
      ssh: join(worktree, ".test-secrets/ssh"),
    });
  });
});
