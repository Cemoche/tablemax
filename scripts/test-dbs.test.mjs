import { execFileSync, spawnSync } from "node:child_process";
import {
  chmodSync, cpSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";

// #157: `test-dbs.sh env` must point at the secrets of the stack that is running, else at
// the checkout's own .test-secrets/, else (a worktree before `up`) at the main checkout's.
const tmp = realpathSync(mkdtempSync(join(tmpdir(), "tablemax-test-dbs-")));
afterAll(() => rmSync(tmp, { recursive: true, force: true }));

/** @param {string} cwd @param {string[]} args */
const git = (cwd, ...args) =>
  execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd, stdio: "pipe" });
/** @param {string} name */
const which = (name) => execFileSync("bash", ["-c", `command -v ${name}`], { encoding: "utf8" }).trim();

// A PATH holding the tools the script needs, with no docker, or with a fake one that
// reports a running pg16 container whose compose working_dir is `stackDir` ("" = none).
/** @param {string} name @param {string} [stackDir] */
function pathWith(name, stackDir) {
  const bin = join(tmp, `bin-${name}`);
  mkdirSync(bin, { recursive: true });
  for (const tool of ["bash", "git", "head", "dirname", "cat", "cut", "sha256sum"]) {
    symlinkSync(which(tool), join(bin, tool));
  }
  if (stackDir !== undefined) {
    const script = stackDir
      ? `#!/bin/bash\\ncase "$1" in ps) echo abc123;; inspect) echo '${stackDir}';; esac\\n`
      : `#!/bin/bash\\n:\\n`;
    writeFileSync(join(bin, "docker"), script.replace(/\\n/g, "\n"));
    chmodSync(join(bin, "docker"), 0o755);
  }
  return bin;
}
/** @param {string} root @param {string} bin */
const env = (root, bin) =>
  execFileSync(which("bash"), [join(root, "scripts/test-dbs.sh"), "env"], {
    cwd: tmp,
    encoding: "utf8",
    env: { ...process.env, PATH: bin },
  });
/** The first capture group of `re` in `text`; fails the test when there is no match. */
const capture = (/** @type {RegExp} */ re, /** @type {string} */ text) => {
  const match = re.exec(text);
  if (!match) throw new Error(`${re} does not match`);
  return match[1];
};
/** @param {string} out */
const dirs = (out) => ({
  tls: capture(/TABLEMAX_TEST_TLS_DIR=(.*)/, out),
  ssh: capture(/TABLEMAX_TEST_SSH_DIR=(.*)/, out),
});
/** @param {string} root */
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
  cpSync(join(import.meta.dirname, "test-tools.sh"), join(main, "scripts/test-tools.sh"));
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

  // #977: the tools folder is the pinned list's own folder inside TABLEMAX_TEST_TOOLS_DIR.
  it("prints the tools folder of the pinned list, inside the tools base folder", () => {
    const base = join(tmp, "tools-base-env");
    const out = execFileSync(which("bash"), [join(main, "scripts/test-dbs.sh"), "env"], {
      cwd: tmp,
      encoding: "utf8",
      env: { ...process.env, TABLEMAX_TEST_TOOLS_DIR: base, PATH: noDocker },
    });
    expect(capture(/^export TABLEMAX_TEST_TOOLS_DIR=(.*)$/m, out)).toMatch(
      new RegExp(`^${base}/[0-9a-f]{12}$`),
    );
  });

  // ClickHouse: two URLs over HTTP (owner and read-only user) and the HTTPS host port.
  const clickhouseEnv = (/** @type {Record<string, number | string>} */ ports) => {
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

  // Redis: the owner and the read-only user on the plain port, the TLS port's URL.
  const redisEnv = (/** @type {Record<string, number | string>} */ ports) => {
    const { TABLEMAX_TEST_REDIS_PORT: _plain, TABLEMAX_TEST_REDIS_TLS_PORT: _tls, ...rest } =
      process.env;
    return execFileSync(which("bash"), [join(main, "scripts/test-dbs.sh"), "env"], {
      cwd: tmp,
      encoding: "utf8",
      env: { ...rest, ...ports, PATH: noDocker },
    });
  };

  it("prints the three Redis variables with the default ports", () => {
    expect(redisEnv({}).split("\n").filter((line) => line.includes("REDIS"))).toEqual([
      "export TABLEMAX_TEST_REDIS_URLS='redis://default:tablemax@127.0.0.1:63791/0'",
      "export TABLEMAX_TEST_REDIS_READER_URL='redis://reader:tablemax@127.0.0.1:63791/0'",
      "export TABLEMAX_TEST_REDIS_TLS_URL='rediss://default:tablemax@127.0.0.1:63792/0'",
    ]);
  });

  it("prints the Redis variables with the chosen ports and switches its flag on", () => {
    const out = redisEnv({ TABLEMAX_TEST_REDIS_PORT: "64791", TABLEMAX_TEST_REDIS_TLS_PORT: "64792" });
    expect(out).toContain("@127.0.0.1:64791/0'\n");
    expect(out).toContain("rediss://default:tablemax@127.0.0.1:64792/0'\n");
    expect(out).not.toMatch(/:6379[12]\//);
    expect(capture(/TABLEMAX_EXPERIMENTAL=(.*)/, out).split(",")).toContain("redis");
  });

  it("switches the experimental ClickHouse flag on; MongoDB is no longer a flag (#76)", () => {
    const flags = capture(/TABLEMAX_EXPERIMENTAL=(.*)/, clickhouseEnv({})).split(",");
    expect(flags).not.toContain("mongodb");
    expect(flags).toContain("clickhouse");
  });
});

// #781: a failed `up --wait` explains itself (state, log of the stopped service) and is
// retried once from clean containers.
describe.skipIf(onWindows)("scripts/test-dbs.sh when up --wait fails", () => {
  if (onWindows) return;
  const root = join(tmp, "retry");
  const bin = join(tmp, "bin-retry");
  const log = join(tmp, "retry-docker.log");
  const marker = join(tmp, "retry-first-up-done");
  mkdirSync(join(root, "scripts"), { recursive: true });
  cpSync(join(import.meta.dirname, "test-dbs.sh"), join(root, "scripts/test-dbs.sh"));
  writeFileSync(join(root, "scripts/test-secrets.sh"), "exit 0\n");
  writeFileSync(join(root, "scripts/test-tools.sh"), "exit 0\n"); // never download in a unit test
  mkdirSync(bin, { recursive: true });
  for (const tool of ["bash", "git", "head", "dirname", "awk", "touch"]) symlinkSync(which(tool), join(bin, tool));
  // `up` fails the first time only; `ps` reports mongo7 as exited, `logs` prints its error.
  writeFileSync(
    join(bin, "docker"),
    `#!/bin/bash
echo "$*" >> '${log}'
case "$*" in
  *" up -d "*) if [ -e '${marker}' ]; then exit 0; fi; touch '${marker}'; exit 1;;
  *" ps -a --format "*) printf 'pg16 running\\nmongo7 exited\\n';;
  *" logs "*) echo "Error setting up listener: Address already in use";;
esac
exit 0
`,
  );
  chmodSync(join(bin, "docker"), 0o755);

  it("prints the log of the stopped service, removes it and starts once more", () => {
    rmSync(marker, { force: true });
    writeFileSync(log, "");
    const result = spawnSync(which("bash"), [join(root, "scripts/test-dbs.sh"), "up"], {
      cwd: tmp,
      encoding: "utf8",
      env: { ...process.env, PATH: bin },
    });
    expect(result.status).toBe(0);
    expect(result.stderr).toContain("log of mongo7");
    expect(result.stderr).toContain("Address already in use");
    expect(result.stderr).toContain("RETRYING ONCE after removing: mongo7");
    const calls = readFileSync(log, "utf8").split("\n").filter((line) => line.startsWith("compose "));
    const ups = calls.filter((call) => / up -d /.test(call));
    expect(ups).toHaveLength(2);
    expect(calls.some((call) => / rm -sfv mongo7$/.test(call))).toBe(true);
  });
});

// SQL Server is on demand (about 2 GB of RAM): only TABLEMAX_TEST_SQLSERVER=1 starts it and
// prints its URLs. A fake docker records every call, one per line.
describe.skipIf(onWindows)("scripts/test-dbs.sh and SQL Server on demand", () => {
  if (onWindows) return;
  const root = join(tmp, "mssql");
  const bin = join(tmp, "bin-mssql");
  const log = join(tmp, "mssql-docker.log");
  mkdirSync(join(root, "scripts"), { recursive: true });
  cpSync(join(import.meta.dirname, "test-dbs.sh"), join(root, "scripts/test-dbs.sh"));
  writeFileSync(join(root, "scripts/test-secrets.sh"), "exit 0\n"); // no openssl, no keys
  // No download either: the stub records that `up` ran the tools step.
  const toolsLog = join(tmp, "mssql-tools.log");
  writeFileSync(
    join(root, "scripts/test-tools.sh"),
    `[ "$1" = --print-dir ] && { echo /cache/tablemax/test-tools/0123456789ab; exit 0; }\necho ran >> '${toolsLog}'\n`,
  );
  mkdirSync(bin, { recursive: true });
  for (const tool of ["bash", "git", "head", "dirname"]) symlinkSync(which(tool), join(bin, tool));
  writeFileSync(join(bin, "docker"), `#!/bin/bash\necho "$*" >> '${log}'\n`);
  chmodSync(join(bin, "docker"), 0o755);

  // Runs one sub-command; `vars` replaces every TABLEMAX_TEST_* of the caller.
  const run = (/** @type {string} */ command, /** @type {Record<string, string | undefined>} */ vars = {}) => {
    const clean = Object.fromEntries(
      Object.entries(process.env).filter(([name]) => !name.startsWith("TABLEMAX_TEST_")),
    );
    writeFileSync(log, "");
    const out = execFileSync(which("bash"), [join(root, "scripts/test-dbs.sh"), command], {
      cwd: tmp,
      encoding: "utf8",
      stdio: "pipe",
      env: { ...clean, ...vars, PATH: bin },
    });
    const calls = readFileSync(log, "utf8").split("\n").filter((line) => line.startsWith("compose "));
    return { out, calls };
  };
  const SA = "sqlserver://sa:Tablemax-test-1@127.0.0.1";
  const READER = "sqlserver://reader:Tablemax-test-1@127.0.0.1";

  it("up runs the backup tools step, and env prints the tools folder", () => {
    writeFileSync(toolsLog, "");
    run("up");
    expect(readFileSync(toolsLog, "utf8")).toBe("ran\n");
    expect(run("env").out).toMatch(/^export TABLEMAX_TEST_TOOLS_DIR=\/cache\/tablemax\/test-tools\/0123456789ab$/m);
    expect(readFileSync(toolsLog, "utf8")).toBe("ran\n"); // `env` installs nothing
  });

  it("env prints no SQL Server URL unless it was asked for", () => {
    expect(run("env").out).not.toMatch(/MSSQL/);
    expect(run("env", { TABLEMAX_TEST_SQLSERVER: "" }).out).not.toMatch(/MSSQL/);
    expect(run("env", { TABLEMAX_TEST_MSSQL_PORT: "15331" }).out).not.toMatch(/MSSQL/);
  });

  it("env prints the sa and reader URLs when asked, on the chosen port", () => {
    const { out } = run("env", { TABLEMAX_TEST_SQLSERVER: "1" });
    expect(out).toContain(`export TABLEMAX_TEST_MSSQL_URLS=${SA}:14331/tablemax_test\n`);
    expect(out).toContain(`export TABLEMAX_TEST_MSSQL_READER_URL=${READER}:14331/tablemax_test\n`);
    const other = run("env", { TABLEMAX_TEST_SQLSERVER: "1", TABLEMAX_TEST_MSSQL_PORT: "15331" }).out;
    expect(other).toContain(`export TABLEMAX_TEST_MSSQL_URLS=${SA}:15331/tablemax_test\n`);
    expect(other).toContain(`export TABLEMAX_TEST_MSSQL_READER_URL=${READER}:15331/tablemax_test\n`);
  });

  it("env switches the experimental SQL Server flag on, asked or not", () => {
    for (const vars of [{}, { TABLEMAX_TEST_SQLSERVER: "1" }]) {
      const flags = capture(/TABLEMAX_EXPERIMENTAL=(.*)/, run("env", vars).out).split(",");
      expect(flags).not.toContain("mongodb");
      expect(flags).toContain("sqlserver");
    }
  });

  it("up leaves SQL Server out by default", () => {
    const { calls } = run("up");
    expect(calls.some((call) => / up -d /.test(call))).toBe(true);
    expect(calls.join("\n")).not.toMatch(/sqlserver|mssql/);
    expect(run("up", { TABLEMAX_TEST_SQLSERVER: "" }).calls.join("\n")).not.toMatch(/sqlserver|mssql/);
  });

  it("up and env refuse a value other than 1 instead of reading it as no", () => {
    for (const value of ["0", "true", "yes", " 1"]) {
      for (const command of ["up", "env"]) {
        /** @type {any} the error thrown by execFileSync (status, stdout, stderr) */
        let error;
        try {
          run(command, { TABLEMAX_TEST_SQLSERVER: value });
        } catch (e) {
          error = e;
        }
        expect(error?.status, `${command} with '${value}'`).toBe(2);
        expect(error.stderr).toContain(`TABLEMAX_TEST_SQLSERVER='${value}'`);
        expect(error.stderr).toContain("set it to 1");
        expect(error.stdout).toBe(""); // nothing for `eval` to take as a valid environment
        expect(readFileSync(log, "utf8")).not.toMatch(/^compose /m); // and nothing started
      }
    }
  });

  it("up adds the sqlserver profile and seeds the server when asked", () => {
    const { calls } = run("up", { TABLEMAX_TEST_SQLSERVER: "1", TABLEMAX_TEST_PROJECT: "p1" });
    const up = calls.findIndex((call) => / up -d /.test(call));
    const seed = calls.findIndex((call) => / exec -T mssql .*sqlcmd .*-b .*-i \/mssql-init\.sql/.test(call));
    expect(calls[up]).toMatch(/^compose -p p1 -f docker-compose\.test\.yml --profile sqlserver up -d /);
    expect(seed).toBeGreaterThan(up);
    expect(calls[seed]).toMatch(/^compose -p p1 /);
  });

  it("down always names the profile, so a SQL Server started earlier is removed too", () => {
    for (const vars of [{}, { TABLEMAX_TEST_SQLSERVER: "1" }, { TABLEMAX_TEST_SQLSERVER: "true" }]) {
      expect(run("down", vars).calls).toEqual([
        "compose -p tablemax-test -f docker-compose.test.yml --profile sqlserver down -v",
      ]);
    }
  });
});

// #977: a changed list of pinned packages gets a folder of its own inside the base folder, so an
// existing base (an install of another list, or of the first layout, files directly in it)
// picks it up without a manual step, and checkouts on the old list keep theirs. No download.
describe.skipIf(onWindows)("scripts/test-tools.sh folders", () => {
  if (onWindows) return;
  const script = join(import.meta.dirname, "test-tools.sh");
  const bin = join(tmp, "bin-tools");
  mkdirSync(bin, { recursive: true });
  for (const tool of ["bash", "cat", "cut", "dirname", "sha256sum", "uname"]) symlinkSync(which(tool), join(bin, tool));
  // Any download or unpack fails loudly: these tests must not reach them.
  for (const tool of ["curl", "dpkg-deb", "ldd"]) {
    writeFileSync(join(bin, tool), `#!/bin/bash\necho "${tool} called" >&2\nexit 99\n`);
    chmodSync(join(bin, tool), 0o755);
  }
  const tools = (/** @type {string} */ base, /** @type {string[]} */ ...args) =>
    spawnSync(which("bash"), [script, ...args], {
      cwd: tmp,
      encoding: "utf8",
      env: { ...process.env, TABLEMAX_TEST_TOOLS_DIR: base, PATH: bin },
    });
  const fingerprint = tools(join(tmp, "unused"), "--fingerprint").stdout.trim();

  it("puts the list in a folder named by its fingerprint", () => {
    expect(fingerprint).toMatch(/^[0-9a-f]{64}$/);
    const base = join(tmp, "tools-fresh");
    expect(tools(base, "--print-dir").stdout).toBe(`${join(base, fingerprint.slice(0, 12))}\n`);
  });

  it("leaves an install of another list in the base folder alone and installs beside it", () => {
    const base = join(tmp, "tools-old-layout");
    mkdirSync(join(base, "mariadb1011/bin"), { recursive: true });
    writeFileSync(join(base, ".installed"), "fingerprint of the first layout\n");
    const dir = join(base, fingerprint.slice(0, 12));
    expect(tools(base, "--print-dir").stdout).toBe(`${dir}\n`);
    // This list already installed there: nothing to download, the old install is not in the way.
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, ".installed"), `${fingerprint}\n`);
    const run = tools(base);
    expect(run.stderr).toBe("");
    expect(run.status).toBe(0);
    expect(readFileSync(join(base, ".installed"), "utf8")).toBe("fingerprint of the first layout\n");
  });

  it("uses a finished install of this list as is (the folder `env` printed)", () => {
    const dir = join(tmp, "tools-printed", fingerprint.slice(0, 12));
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, ".installed"), `${fingerprint}\n`);
    expect(tools(dir, "--print-dir").stdout).toBe(`${dir}\n`);
    expect(tools(dir).status).toBe(0);
  });
});
