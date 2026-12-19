import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";

import {
  covers, findAdvisories, ignoredIds, matches, MIN_CRATES, parseAdvisory, VENDORED,
} from "./vendored-advisories.mjs";

// #619 / #671, #770 / #777: the vendored bson and mongodb are path dependencies that cargo-deny no longer matches
// against RustSec; scripts/check-advisories.sh runs vendored-advisories.mjs on the database
// cargo-deny fetched. Fixture advisories only: no network.
const tmp = realpathSync(mkdtempSync(join(tmpdir(), "tablemax-vendored-advisories-")));
afterAll(() => rmSync(tmp, { recursive: true, force: true }));

/**
 * @param {{ id?: string, pkg?: string, withdrawn?: string, patched?: string[], unaffected?: string[], aliases?: string[], multiline?: boolean }} fields
 * @returns {string}
 */
function advisory({ id, pkg = "bson", withdrawn, patched = [], unaffected = [], aliases = [], multiline = false }) {
  /** @param {string[]} xs */
  const list = (xs) =>
    multiline ? `[\n${xs.map((x) => `    "${x}",`).join("\n")}\n]` : `[${xs.map((x) => `"${x}"`).join(", ")}]`;
  return [
    "```toml",
    "[advisory]",
    `id = "${id}"`,
    `package = "${pkg}"`,
    `aliases = [${aliases.map((a) => `"${a}"`).join(", ")}]`,
    'date = "2026-01-01"',
    withdrawn ? `withdrawn = "${withdrawn}"` : '#withdrawn = "YYYY-MM-DD"',
    'categories = ["denial-of-service"]',
    "",
    "[affected.functions]",
    '"bson::Document::from_reader" = ["< 9.0.0"]',
    "",
    "[versions]",
    `patched = ${list(patched)}`,
    unaffected.length ? `unaffected = ${list(unaffected)}` : "",
    "```",
    "",
    "# A fixture advisory",
    "",
    "[not a section] text of the advisory.",
  ].join("\n");
}

/**
 * A database with `crates` crate folders in all (bson, mongodb and "other" among them).
 * `files` go to bson's folder, `mongodb` to mongodb's.
 * @param {string} name
 * @param {Record<string, string>} files
 * @param {number} [crates]
 * @param {Record<string, string>} [mongodb]
 * @returns {string}
 */
function database(name, files, crates = MIN_CRATES, mongodb = {}) {
  const db = join(tmp, name);
  mkdirSync(join(db, "crates", "bson"), { recursive: true });
  mkdirSync(join(db, "crates", "mongodb"), { recursive: true });
  mkdirSync(join(db, "crates", "other"), { recursive: true });
  for (let i = 3; i < crates; i++) mkdirSync(join(db, "crates", `filler-${i}`));
  for (const [file, text] of Object.entries(files)) writeFileSync(join(db, "crates", "bson", file), text);
  for (const [file, text] of Object.entries(mongodb)) writeFileSync(join(db, "crates", "mongodb", file), text);
  writeFileSync(join(db, "crates", "other", "RUSTSEC-2026-0999.md"), advisory({ id: "RUSTSEC-2026-0999" }));
  return db;
}

describe("Cargo version requirements", () => {
  it.each([
    [">= 2.15.1", false],
    [">= 2.15.0", true],
    ["> 2.14", true],
    ["> 2.15", false],
    ["< 2.15.0", false],
    ["<= 2.15", true],
    ["^2.15", true],
    ["^2.16", false],
    ["^3.0.0", false],
    ["~2.15.0", true],
    ["~2.14", false],
    ["= 2.15", true],
    ["= 2.15.1", false],
    [">= 2.0.0, < 2.15.0", false],
    [">= 2.0.0, < 2.16.0", true],
    ["2.15.0", true],
  ])("2.15.0 against %s: %s", (req, expected) => {
    expect(matches("2.15.0", req)).toBe(expected);
  });

  it("caret on zero versions", () => {
    expect(matches("0.2.5", "^0.2.3")).toBe(true);
    expect(matches("0.3.0", "^0.2.3")).toBe(false);
    expect(matches("0.0.4", "^0.0.3")).toBe(false);
  });
});

describe("advisories of the vendored crates", () => {
  it("lists exactly the copies under src-tauri/vendor, at their versions", () => {
    const vendor = join(import.meta.dirname, "..", "src-tauri", "vendor");
    const copies = readdirSync(vendor).sort().map((dir) => {
      const toml = readFileSync(join(vendor, dir, "Cargo.toml"), "utf8");
      const pkg = /^\[package\]$([\s\S]*?)(?=^\[)/m.exec(toml)?.[1] ?? "";
      return {
        name: /^name = "([^"]+)"$/m.exec(pkg)?.[1],
        version: /^version = "([^"]+)"$/m.exec(pkg)?.[1],
      };
    });
    expect(copies).toEqual([
      { name: "bson", version: "2.15.0" },
      { name: "mongodb", version: "3.9.1" },
      { name: "mysql_common", version: "0.37.3" },
      { name: "tiberius-ng", version: "0.13.2" },
    ]);
    expect(VENDORED).toEqual(copies);
  });

  it("checks the vendored mongodb against its own advisories", () => {
    const db = database("mongodb", {}, MIN_CRATES, {
      "RUSTSEC-2026-0011.md": advisory({ id: "RUSTSEC-2026-0011", pkg: "mongodb", patched: [">= 3.9.2"] }),
      "RUSTSEC-2026-0012.md": advisory({ id: "RUSTSEC-2026-0012", pkg: "mongodb", patched: ["^3.9.1"] }),
    });
    expect(findAdvisories(db)).toEqual([{ crate: "mongodb", version: "3.9.1", id: "RUSTSEC-2026-0011" }]);
  });

  it("reads the front matter, comments and multi-line lists included", () => {
    const a = parseAdvisory(advisory({ id: "RUSTSEC-1", patched: [">= 3.2.0", "^2.15.1"], multiline: true }));
    expect(a).toEqual({
      id: "RUSTSEC-1",
      aliases: [],
      package: "bson",
      withdrawn: null,
      patched: [">= 3.2.0", "^2.15.1"],
      unaffected: [],
    });
  });

  it("an advisory covers the version unless withdrawn, patched or unaffected", () => {
    /** @param {Parameters<typeof advisory>[0]} o */
    const parse = (o) => parseAdvisory(advisory({ id: "X", ...o }));
    expect(covers(parse({ patched: [">= 3.2.0", ">= 2.15.1, < 3.0.0"] }), "2.15.0")).toBe(true);
    expect(covers(parse({ patched: [] }), "2.15.0")).toBe(true); // unmaintained, no fix
    expect(covers(parse({ patched: [">= 2.15.0"] }), "2.15.0")).toBe(false);
    expect(covers(parse({ patched: [">= 3.0.0"], unaffected: ["< 2.0.0"] }), "2.15.0")).toBe(true);
    expect(covers(parse({ patched: [">= 1.2.0"], unaffected: ["< 1.0.0"] }), "2.15.0")).toBe(false);
    expect(covers(parse({ patched: [">= 3.0.0"], unaffected: ["^2.15"] }), "2.15.0")).toBe(false);
    expect(covers(parse({ patched: [">= 3.0.0"], withdrawn: "2026-02-01" }), "2.15.0")).toBe(false);
  });

  it("lists the covering advisories of a database, only for the vendored crates", () => {
    const db = database("db", {
      "RUSTSEC-2026-0001.md": advisory({ id: "RUSTSEC-2026-0001", patched: [">= 2.16.0"] }),
      "RUSTSEC-2026-0002.md": advisory({ id: "RUSTSEC-2026-0002", patched: [">= 2.15.0"] }),
      "RUSTSEC-2026-0003.md": advisory({ id: "RUSTSEC-2026-0003", patched: [], withdrawn: "2026-03-01" }),
    });
    expect(findAdvisories(db)).toEqual([{ crate: "bson", version: "2.15.0", id: "RUSTSEC-2026-0001" }]);
  });

  it("refuses a database that is missing or not fully fetched", () => {
    const partial = database("partial", {
      "RUSTSEC-2026-0005.md": advisory({ id: "RUSTSEC-2026-0005", patched: [">= 3.2.0"] }),
    }, MIN_CRATES - 1);
    expect(() => findAdvisories(partial)).toThrow(/incomplete advisory database \(99 crates/);
    expect(() => findAdvisories(join(tmp, "nowhere"))).toThrow(/not an advisory database/);
  });

  it("reads the ignore list of deny.toml: plain ids and { id } entries, comments skipped", () => {
    const deny = [
      "[graph]",
      'ignore = ["RUSTSEC-0000-0000"]',
      "",
      "[advisories]",
      'yanked = "deny"',
      "ignore = [",
      '    # { id = "RUSTSEC-2026-0099", reason = "commented out" },',
      '    { id = "RUSTSEC-2026-0006", reason = "unlike RUSTSEC-2026-0098, not reachable" },',
      '    "RUSTSEC-2026-0007",',
      '    { crate = "bson@2.15.0", reason = "a crate entry ignores no id here" },',
      "]",
      "",
      "[bans]",
      'deny = ["RUSTSEC-0000-0001"]',
    ].join("\n");
    expect(ignoredIds(deny)).toEqual(["RUSTSEC-2026-0006", "RUSTSEC-2026-0007"]);
    expect(ignoredIds("[advisories]\n")).toEqual([]);
  });

  it("an ignored advisory, by id or alias, is not listed", () => {
    const db = database("ignored", {
      "RUSTSEC-2026-0006.md": advisory({ id: "RUSTSEC-2026-0006", patched: [">= 3.2.0"] }),
      "RUSTSEC-2026-0008.md": advisory({ id: "RUSTSEC-2026-0008", aliases: ["GHSA-aaaa-bbbb-cccc"] }),
      "RUSTSEC-2026-0009.md": advisory({ id: "RUSTSEC-2026-0009", patched: [">= 3.2.0"] }),
    });
    const ignore = ["RUSTSEC-2026-0006", "GHSA-aaaa-bbbb-cccc"];
    expect(findAdvisories(db, { ignore }).map((f) => f.id)).toEqual(["RUSTSEC-2026-0009"]);
    expect(findAdvisories(db).map((f) => f.id)).toEqual([
      "RUSTSEC-2026-0006", "RUSTSEC-2026-0008", "RUSTSEC-2026-0009",
    ]);
  });

  it("the command: exit 1 with the ids, 0 when none, 2 without a database", () => {
    const script = join(import.meta.dirname, "vendored-advisories.mjs");
    const deny = join(tmp, "deny.toml");
    writeFileSync(deny, '[advisories]\nignore = [\n    { id = "RUSTSEC-2026-0010", reason = "fixture" },\n]\n');
    /** @param {string} db */
    const run = (db) => {
      try {
        const args = [script, db, deny];
        return { code: 0, out: execFileSync(process.execPath, args, { encoding: "utf8", stdio: "pipe" }) };
      } catch (e) {
        const err = /** @type {{ status: number, stdout: string, stderr: string }} */ (e);
        return { code: err.status, out: `${err.stdout}${err.stderr}` };
      }
    };
    const bad = database("bad", {
      "RUSTSEC-2026-0004.md": advisory({ id: "RUSTSEC-2026-0004", patched: [">= 3.2.0"] }),
      "RUSTSEC-2026-0010.md": advisory({ id: "RUSTSEC-2026-0010", patched: [">= 3.2.0"] }),
    });
    expect(run(bad)).toEqual({ code: 1, out: expect.stringContaining("RUSTSEC-2026-0004: bson 2.15.0") });
    const clean = database("clean", {});
    expect(run(clean).code).toBe(0);
    expect(run(bad).out).not.toContain("RUSTSEC-2026-0010");
    expect(run(database("small", {}, 10)).code).toBe(2);
    const empty = join(tmp, "empty");
    mkdirSync(empty);
    expect(run(empty).code).toBe(2);
  });
});
