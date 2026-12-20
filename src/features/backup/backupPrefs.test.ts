import { beforeEach, expect, test } from "vitest";
import { BACKUP_PREFS_KEY, loadBackupPrefs, saveBackupPrefs } from "./backupPrefs";

beforeEach(() => localStorage.clear());

test("per_connection_without_tables", () => {
  saveBackupPrefs("c1", {
    content: "schemaOnly",
    format: "plain",
    gzip: true,
    toolId: "0123456789abcdef",
    pg: { noOwner: true, noPrivileges: false, create: false, clean: true },
    // A caller passing more is cut down to the remembered choices.
    ...({ tables: [{ schema: "public", name: "t" }], database: "app" } as object),
  });
  saveBackupPrefs("c2", { format: "custom" });
  expect(loadBackupPrefs("c1")).toEqual({
    content: "schemaOnly",
    format: "plain",
    gzip: true,
    toolId: "0123456789abcdef",
    pg: { noOwner: true, noPrivileges: false, create: false, clean: true },
  });
  expect(loadBackupPrefs("c2")).toEqual({ format: "custom" });
  expect(loadBackupPrefs("c3")).toEqual({});
  const stored = localStorage.getItem(BACKUP_PREFS_KEY) ?? "";
  expect(stored).not.toContain("tables");
  expect(stored).not.toContain("database");
});

test("broken_storage_gives_defaults", () => {
  localStorage.setItem(BACKUP_PREFS_KEY, "{not json");
  expect(loadBackupPrefs("c1")).toEqual({});
  localStorage.setItem(BACKUP_PREFS_KEY, JSON.stringify([1, 2]));
  expect(loadBackupPrefs("c1")).toEqual({});
  // Unknown values are ignored one by one; the valid ones stay.
  localStorage.setItem(
    BACKUP_PREFS_KEY,
    JSON.stringify({
      c1: {
        content: "everything",
        format: "plain",
        gzip: "yes",
        toolId: "../../bin/sh",
        pg: { noOwner: true, clean: 1, extra: true },
        mysql: { routines: false, events: "x" },
      },
    }),
  );
  expect(loadBackupPrefs("c1")).toEqual({ format: "plain", pg: { noOwner: true }, mysql: { routines: false } });
  // A save over broken storage starts again from nothing.
  localStorage.setItem(BACKUP_PREFS_KEY, "{not json");
  saveBackupPrefs("c1", { gzip: true });
  expect(loadBackupPrefs("c1")).toEqual({ gzip: true });
});
