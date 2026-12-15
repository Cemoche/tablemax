import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";

import { covers, findAdvisories, matches, parseAdvisory, VENDORED } from "./vendored-advisories.mjs";

// #619 / #671: the vendored bson is a path dependency that cargo-deny no longer matches
// against RustSec; scripts/check-advisories.sh runs vendored-advisories.mjs on the database
// cargo-deny fetched. Fixture advisories only: no network.
const tmp = realpathSync(mkdtempSync(join(tmpdir(), "tablemax-vendored-advisories-")));
afterAll(() => rmSync(tmp, { recursive: true, force: true }));

function advisory({ id, withdrawn, patched = [], unaffected = [], multiline = false }) {
  const list = (xs) =>
    multiline ? `[\n${xs.map((x) => `    "${x}",`).join("\n")}\n]` : `[${xs.map((x) => `"${x}"`).join(", ")}]`;
  return [
    "```toml",
    "[advisory]",
    `id = "${id}"`,
    'package = "bson"',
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

function database(name, files) {
  const db = join(tmp, name);
  mkdirSync(join(db, "crates", "bson"), { recursive: true });
  mkdirSync(join(db, "crates", "other"), { recursive: true });
  for (const [file, text] of Object.entries(files)) writeFileSync(join(db, "crates", "bson", file), text);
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
  it("vendors bson 2.15.0 (keep in step with src-tauri/vendor)", () => {
    expect(VENDORED).toEqual([{ name: "bson", version: "2.15.0" }]);
  });

  it("reads the front matter, comments and multi-line lists included", () => {
    const a = parseAdvisory(advisory({ id: "RUSTSEC-1", patched: [">= 3.2.0", "^2.15.1"], multiline: true }));
    expect(a).toEqual({
      id: "RUSTSEC-1",
      package: "bson",
      withdrawn: null,
      patched: [">= 3.2.0", "^2.15.1"],
      unaffected: [],
    });
  });

  it("an advisory covers the version unless withdrawn, patched or unaffected", () => {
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

  it("the command: exit 1 with the ids, 0 when none, 2 without a database", () => {
    const script = join(import.meta.dirname, "vendored-advisories.mjs");
    const run = (db) => {
      try {
        return { code: 0, out: execFileSync(process.execPath, [script, db], { encoding: "utf8", stdio: "pipe" }) };
      } catch (e) {
        return { code: e.status, out: `${e.stdout}${e.stderr}` };
      }
    };
    const bad = database("bad", {
      "RUSTSEC-2026-0004.md": advisory({ id: "RUSTSEC-2026-0004", patched: [">= 3.2.0"] }),
    });
    expect(run(bad)).toEqual({ code: 1, out: expect.stringContaining("RUSTSEC-2026-0004: bson 2.15.0") });
    const clean = database("clean", {});
    expect(run(clean).code).toBe(0);
    const empty = join(tmp, "empty");
    mkdirSync(empty);
    expect(run(empty).code).toBe(2);
  });
});
