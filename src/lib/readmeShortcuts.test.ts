import { readFileSync } from "node:fs";
import { expect, test } from "vitest";
import { engineOffers } from "../stores/workspaces";
import { KEYMAP_ACTIONS, effectiveShortcuts, isActionListed } from "./keymapRegistry";
import { formatShortcut } from "./platform";

// The README's shortcut table is written by hand: it must name every default (and
// alternate) of the registry, off macOS, and the macOS ones where they differ; only for the
// actions a default build lists (no experimental flag, no workspace open): an action of a
// hidden feature is not documented until its feature ships.
const DEFAULT_BUILD = { mongodb: false, sqlserver: false, redis: false, clickhouse: false };
const listed = KEYMAP_ACTIONS.filter((a) => isActionListed(a.id, (cap) => engineOffers(cap, DEFAULT_BUILD, [])));
const hidden = KEYMAP_ACTIONS.filter((a) => !listed.includes(a));
const readme = readFileSync("README.md", "utf8");
const start = readme.indexOf("## Settings and keyboard shortcuts");
const end = readme.indexOf("\n## ", start + 1);
const section = readme.slice(start, end);
const quoted = new Set([...section.matchAll(/`([^`]+)`/g)].map((m) => m[1]));

test("readme_shortcuts: the README lists every default shortcut", () => {
  expect(start).toBeGreaterThan(-1);
  const missing = listed.flatMap((a) =>
    effectiveShortcuts(a.id, {}, false)
      .map((spec) => formatShortcut(spec, false))
      .filter((label) => !quoted.has(label))
      .map((label) => `${a.id}: ${label}`),
  );
  expect(missing).toEqual([]);
});

test("readme_shortcuts: the README's macOS column names the macOS-only defaults", () => {
  const missing = listed.flatMap((a) => {
    const mac = effectiveShortcuts(a.id, {}, true);
    const other = effectiveShortcuts(a.id, {}, false);
    if (mac.join() === other.join()) return [];
    return mac
      .filter((spec) => !other.includes(spec))
      .map((spec) => formatShortcut(spec, true))
      .filter((label) => !quoted.has(label))
      .map((label) => `${a.id}: ${label}`);
  });
  expect(missing).toEqual([]);
});

test("readme_shortcuts: the README does not document the shortcuts of hidden features", () => {
  expect(hidden.map((a) => a.id)).toEqual(["processes.open", "documents.cycleView"]);
  const shownLabels = new Set(listed.flatMap((a) => effectiveShortcuts(a.id, {}, false).map((s) => formatShortcut(s, false))));
  const documented = hidden.flatMap((a) =>
    effectiveShortcuts(a.id, {}, false)
      .map((spec) => formatShortcut(spec, false))
      .filter((label) => quoted.has(label) && !shownLabels.has(label))
      .map((label) => `${a.id}: ${label}`),
  );
  expect(documented).toEqual([]);
});
