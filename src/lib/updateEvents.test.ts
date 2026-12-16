import { expect, test } from "vitest";
import { updateInfoOf } from "./updateEvents";

test("update-available payloads: only a well-formed UpdateInfo is announced", () => {
  const good = {
    version: "0.3.0",
    currentVersion: "0.2.0",
    date: "2026-12-16T00:00:00Z",
    notes: "<b>n</b>",
    install: { kind: "downloadPage", url: "https://github.com/Cemoche/tablemax/releases/tag/v0.3.0" },
  };
  expect(updateInfoOf(good)).toEqual(good);
  expect(updateInfoOf({ ...good, date: 5, extra: "x" })).toEqual({ ...good, date: null });
  for (const bad of [
    null,
    "0.3.0",
    { ...good, version: 3 },
    { ...good, notes: null },
    { ...good, install: { kind: "inPlace2" } },
    { ...good, install: { kind: "downloadPage" } },
    { ...good, install: { kind: "unsupported", reason: 1 } },
  ]) {
    expect(updateInfoOf(bad)).toBeNull();
  }
  // Only the fields of the type are kept.
  expect(updateInfoOf({ ...good, install: { kind: "inPlace", url: "x" } })?.install).toEqual({ kind: "inPlace" });
});
