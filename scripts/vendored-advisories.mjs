#!/usr/bin/env node
// RustSec advisories for the crates TableMax vendors (#619 / #671: bson; #770 / #777: mongodb).
// A vendored crate is a path dependency: Cargo.lock gives it no source and no checksum, so
// neither cargo-deny nor Dependabot matches it against advisories any more.
// scripts/check-advisories.sh runs this on the advisory database cargo-deny has just fetched:
// an advisory that covers the vendored version fails the check like a cargo-deny finding.
// Remove a crate from VENDORED with its copy (its test checks VENDORED against the copies).
//
// The advisory ids of deny.toml's `ignore` list are honoured, as cargo-deny does (an id or an
// alias of the advisory): an advisory judged irrelevant is silenced in that one place.
//
// Usage: node scripts/vendored-advisories.mjs <advisory-db-dir> [deny.toml]
// Exit 0: none; 1: advisories listed on stdout; 2: usage, unreadable or incomplete database.
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

/** Fewer crate folders than this: a database not (fully) fetched, refused (RustSec has 1000+). */
export const MIN_CRATES = 100;

/** Crates copied under src-tauri/vendor, at the version each copy is. */
export const VENDORED = [
  { name: "bson", version: "2.15.0" },
  { name: "mongodb", version: "3.9.1" },
  { name: "mysql_common", version: "0.37.3" },
  { name: "tiberius-ng", version: "0.13.2" },
];

/**
 * "1.2.3" (or "1.2", "1") as [major, minor, patch], missing parts null.
 * @param {string} text
 * @returns {(number | null)[]}
 */
function parts(text) {
  const m = /^(\d+)(?:\.(\d+))?(?:\.(\d+))?(?:[-+].*)?$/.exec(text.trim());
  if (!m) throw new Error(`not a version: ${text}`);
  return [m[1], m[2], m[3]].map((p) => (p === undefined ? null : Number(p)));
}

/**
 * @param {(number | null)[]} a
 * @param {(number | null)[]} b
 * @returns {number}
 */
function compare(a, b) {
  for (let i = 0; i < 3; i++) {
    const x = a[i] ?? 0;
    const y = b[i] ?? 0;
    if (x !== y) return x < y ? -1 : 1;
  }
  return 0;
}

/**
 * Whether `version` (full) satisfies one comparator of a Cargo requirement.
 * @param {string} version
 * @param {string} comparator
 * @returns {boolean}
 */
function satisfies(version, comparator) {
  const m = /^\s*(>=|<=|>|<|=|\^|~)?\s*(.+?)\s*$/.exec(comparator);
  if (!m) throw new Error(`not a requirement: ${comparator}`);
  const op = m[1] ?? "^";
  const req = parts(m[2]);
  /** @type {number[]} */
  const low = req.map((p) => p ?? 0);
  const v = parts(version);
  // The first version past a partial or caret / tilde requirement.
  /** @param {number} i */
  const bump = (i) => {
    const up = low.slice();
    up[i] += 1;
    for (let j = i + 1; j < 3; j++) up[j] = 0;
    return up;
  };
  const given = req.filter((p) => p !== null).length;
  switch (op) {
    case ">=":
      return compare(v, low) >= 0;
    case ">":
      return given === 3 ? compare(v, low) > 0 : compare(v, bump(given - 1)) >= 0;
    case "<":
      return compare(v, low) < 0;
    case "<=":
      return given === 3 ? compare(v, low) <= 0 : compare(v, bump(given - 1)) < 0;
    case "=":
      return compare(v, low) >= 0 && (given === 3 ? compare(v, low) === 0 : compare(v, bump(given - 1)) < 0);
    case "~":
      return compare(v, low) >= 0 && compare(v, bump(given >= 2 ? 1 : 0)) < 0;
    default: {
      // Caret: the first non-zero part given may not change.
      let i = low.findIndex((p) => p !== 0);
      if (i === -1 || i >= given) i = Math.max(0, given - 1);
      return compare(v, low) >= 0 && compare(v, bump(i)) < 0;
    }
  }
}

/**
 * Whether `version` satisfies a requirement ("comparator, comparator…", all of them).
 * @param {string} version
 * @param {string} requirement
 * @returns {boolean}
 */
export function matches(version, requirement) {
  return requirement.split(",").every((c) => satisfies(version, c));
}

/**
 * @typedef {object} Advisory
 * @property {string | null} id
 * @property {string[]} aliases
 * @property {string | null} package
 * @property {string | null} withdrawn
 * @property {string[]} patched
 * @property {string[]} unaffected
 */

/**
 * The fields this check reads from an advisory's TOML front matter.
 * @param {string} text
 * @returns {Advisory}
 */
export function parseAdvisory(text) {
  const front = /```toml\s*\n([\s\S]*?)\n```/.exec(text);
  if (!front) throw new Error("no TOML front matter");
  const toml = front[1]
    .split("\n")
    .filter((line) => !line.trim().startsWith("#"))
    .join("\n");
  /** @param {string} name */
  const section = (name) => {
    const m = new RegExp(`^\\[${name}\\]\\s*$([\\s\\S]*?)(?=^\\[|(?![\\s\\S]))`, "m").exec(toml);
    return m ? m[1] : "";
  };
  const advisory = section("advisory");
  const versions = section("versions");
  /**
   * @param {string} body
   * @param {string} key
   * @returns {string | null}
   */
  const string = (body, key) => new RegExp(`^${key}\\s*=\\s*"([^"]*)"`, "m").exec(body)?.[1] ?? null;
  /**
   * @param {string} body
   * @param {string} key
   * @returns {string[]}
   */
  const list = (body, key) => {
    const m = new RegExp(`^${key}\\s*=\\s*\\[([\\s\\S]*?)\\]`, "m").exec(body);
    return m ? [...m[1].matchAll(/"([^"]*)"/g)].map((s) => s[1]) : [];
  };
  return {
    id: string(advisory, "id"),
    aliases: list(advisory, "aliases"),
    package: string(advisory, "package"),
    withdrawn: string(advisory, "withdrawn"),
    patched: list(versions, "patched"),
    unaffected: list(versions, "unaffected"),
  };
}

/**
 * Whether `advisory` covers `version`: not withdrawn, neither patched nor unaffected.
 * @param {Advisory} advisory
 * @param {string} version
 * @returns {boolean}
 */
export function covers(advisory, version) {
  if (advisory.withdrawn) return false;
  return ![...advisory.patched, ...advisory.unaffected].some((req) => matches(version, req));
}

/**
 * The advisory ids of the `ignore` list of `[advisories]` in a deny.toml text: plain strings
 * or `{ id = "…", reason = "…" }` entries (a `crate = …` entry ignores no id here).
 * @param {string} denyToml
 * @returns {string[]}
 */
export function ignoredIds(denyToml) {
  const text = denyToml
    .split("\n")
    .map((line) => line.replace(/^\s*#.*$/, ""))
    .join("\n");
  const section = /^\[advisories\]\s*$([\s\S]*?)(?=^\[|(?![\s\S]))/m.exec(text)?.[1] ?? "";
  const list = /^ignore\s*=\s*\[([\s\S]*?)^\]/m.exec(section)?.[1] ?? "";
  return [...list.matchAll(/(?:^|[[,{]|\bid\s*=)\s*"([A-Z]+-[\w-]+)"/gm)].map((m) => m[1]);
}

/**
 * The advisories of `db` (a RustSec advisory-db checkout) that cover a vendored crate.
 * @param {string} db
 * @param {{ vendored?: { name: string, version: string }[], ignore?: string[] }} [options]
 * @returns {{ crate: string, version: string, id: string }[]}
 */
export function findAdvisories(db, { vendored = VENDORED, ignore = [] } = {}) {
  const crates = join(db, "crates");
  if (!existsSync(crates) || !statSync(crates).isDirectory()) {
    throw new Error(`not an advisory database: ${db}`);
  }
  const count = readdirSync(crates).length;
  if (count < MIN_CRATES) {
    throw new Error(`incomplete advisory database (${count} crates, at least ${MIN_CRATES} expected): ${db}`);
  }
  /** @type {{ crate: string, version: string, id: string }[]} */
  const found = [];
  for (const { name, version } of vendored) {
    const dir = join(crates, name);
    if (!existsSync(dir)) continue;
    for (const file of readdirSync(dir).filter((f) => f.endsWith(".md")).sort()) {
      const advisory = parseAdvisory(readFileSync(join(dir, file), "utf8"));
      if (!covers(advisory, version)) continue;
      if ([advisory.id, ...advisory.aliases].some((id) => id !== null && ignore.includes(id))) continue;
      found.push({ crate: name, version, id: advisory.id ?? file });
    }
  }
  return found;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const [db, deny = "deny.toml"] = process.argv.slice(2);
  if (!db) {
    console.error("usage: node scripts/vendored-advisories.mjs <advisory-db-dir> [deny.toml]");
    process.exit(2);
  }
  /** @type {ReturnType<typeof findAdvisories>} */
  let found;
  try {
    found = findAdvisories(db, { ignore: ignoredIds(readFileSync(deny, "utf8")) });
  } catch (e) {
    console.error(`vendored-advisories: ${e instanceof Error ? e.message : String(e)}`);
    process.exit(2);
  }
  for (const f of found) console.log(`${f.id}: ${f.crate} ${f.version} (vendored under src-tauri/vendor)`);
  if (found.length === 0) console.log(`no advisory covers the vendored crates (${VENDORED.map((c) => `${c.name} ${c.version}`).join(", ")})`);
  process.exit(found.length ? 1 : 0);
}
