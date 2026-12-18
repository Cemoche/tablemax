import { afterEach, expect, test, vi } from "vitest";
import { DEFAULT_EXPORT_PREFS, EXPORT_PREFS_KEY, loadExportPrefs, saveExportPrefs } from "./exportPrefs";

afterEach(() => {
  vi.restoreAllMocks();
  localStorage.clear();
});

test("saved_prefs_come_back", () => {
  const prefs = {
    format: "sql" as const,
    csv: { delimiter: ";", header: false, nullText: "\\N", lineBreak: "crlf" as const, bom: true },
    sql: { rowsPerStatement: 250, dropTable: true, createTable: true },
  };
  saveExportPrefs(prefs);
  expect(JSON.parse(localStorage.getItem(EXPORT_PREFS_KEY)!)).toEqual(prefs);
  expect(loadExportPrefs()).toEqual(prefs);
});

test("broken_storage_gives_defaults", () => {
  expect(loadExportPrefs()).toEqual(DEFAULT_EXPORT_PREFS);
  localStorage.setItem(EXPORT_PREFS_KEY, "{not json");
  expect(loadExportPrefs()).toEqual(DEFAULT_EXPORT_PREFS);
  localStorage.setItem(EXPORT_PREFS_KEY, "[1,2]");
  expect(loadExportPrefs()).toEqual(DEFAULT_EXPORT_PREFS);
  // Unknown or out-of-range values are ignored one by one; the valid ones stay.
  localStorage.setItem(
    EXPORT_PREFS_KEY,
    JSON.stringify({
      format: "xml",
      csv: { delimiter: "ab", header: "yes", nullText: "\\N", lineBreak: "cr", bom: true },
      sql: { rowsPerStatement: 5000, dropTable: 1, createTable: true },
      extra: true,
    }),
  );
  expect(loadExportPrefs()).toEqual({
    format: DEFAULT_EXPORT_PREFS.format,
    csv: { ...DEFAULT_EXPORT_PREFS.csv, nullText: "\\N", bom: true },
    sql: { ...DEFAULT_EXPORT_PREFS.sql, createTable: true },
  });
  // DROP without CREATE is not a choice the window offers.
  localStorage.setItem(EXPORT_PREFS_KEY, JSON.stringify({ sql: { dropTable: true, createTable: false } }));
  expect(loadExportPrefs().sql).toMatchObject({ dropTable: false, createTable: false });

  // Storage that throws (blocked, full): defaults on read, nothing thrown on write.
  vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
    throw new Error("denied");
  });
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new Error("full");
  });
  expect(loadExportPrefs()).toEqual(DEFAULT_EXPORT_PREFS);
  expect(() => saveExportPrefs(DEFAULT_EXPORT_PREFS)).not.toThrow();
});
