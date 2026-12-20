import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import { type BackupFormState, defaultForm, formRules, localStamp, toRequest, withPrefs } from "./backupForm";

const S = strings.backup;

test("defaults_per_dialect", () => {
  const pg = defaultForm("postgres", "app");
  expect(pg).toEqual({
    database: "app",
    content: "full",
    tablesMode: "all",
    tables: [],
    format: "custom",
    gzip: false,
    toolId: null,
    pg: { noOwner: false, noPrivileges: false, create: false, clean: false },
    mysql: { routines: true, events: false, singleTransaction: true, gtid: false, createDatabase: false },
  });
  expect(defaultForm("mySql", "shop")).toMatchObject({ database: "shop", format: "plain", gzip: false });
  expect(defaultForm("sqlite", null)).toMatchObject({ database: null, format: "sqliteFile", gzip: false });
});

test("to_request_local_stamp", () => {
  // A local time: the file name the backend proposes is in the user's own hour.
  const now = new Date(2026, 0, 5, 7, 8, 9);
  expect(localStamp(now)).toBe("20260105-070809");
  const req = toRequest(defaultForm("postgres", "app"), now);
  expect(req).toEqual({
    database: "app",
    tables: [],
    content: "full",
    format: "custom",
    gzip: false,
    toolId: null,
    pg: { noOwner: false, noPrivileges: false, create: false, clean: false },
    mysql: { routines: true, events: false, singleTransaction: true, gtid: false, createDatabase: false },
    stamp: "20260105-070809",
  });
  expect(Object.keys(req).sort()).toEqual(
    ["content", "database", "format", "gzip", "mysql", "pg", "stamp", "tables", "toolId"].sort(),
  );
});

test("toRequest sends only what the form shows", () => {
  const now = new Date(2026, 11, 31, 23, 59, 58);
  const t = { schema: "public", name: "orders" };
  // Tables only in Selected mode; gzip and clean never with Custom.
  const pg: BackupFormState = {
    ...defaultForm("postgres", "app"),
    tables: [t],
    gzip: true,
    pg: { noOwner: true, noPrivileges: false, create: false, clean: true },
  };
  expect(toRequest(pg, now)).toMatchObject({ tables: [], gzip: false, pg: { noOwner: true, clean: false } });
  expect(toRequest({ ...pg, tablesMode: "selected", format: "plain" }, now)).toMatchObject({
    tables: [t],
    gzip: true,
    pg: { clean: true },
  });
  // MySQL: CREATE DATABASE never with selected tables; GTID only for a MySQL server.
  const my: BackupFormState = {
    ...defaultForm("mySql", "shop"),
    tablesMode: "selected",
    tables: [{ schema: "shop", name: "items" }],
    mysql: { routines: true, events: false, singleTransaction: true, gtid: true, createDatabase: true },
  };
  expect(toRequest(my, now, "mariadb").mysql).toMatchObject({ gtid: false, createDatabase: false });
  expect(toRequest({ ...my, tablesMode: "all" }, now, "mysql").mysql).toMatchObject({ gtid: true, createDatabase: true });
  // SQLite: a file copy, nothing else.
  expect(toRequest({ ...defaultForm("sqlite", null), gzip: true, content: "schemaOnly" }, now)).toMatchObject({
    format: "sqliteFile",
    gzip: false,
    content: "full",
    tables: [],
  });
});

test("rules_hide_and_disable_with_reasons", () => {
  const pg = defaultForm("postgres", "app");
  const ctxPg = { dialect: "postgres" as const, workspaceDatabase: "app", flavor: "postgres" as const };
  let r = formRules(pg, ctxPg);
  expect(r.formats).toEqual(["custom", "plain"]);
  expect(r.gzip).toBe(false); // Custom is already compressed
  expect(r.pgClean).toBe(false);
  expect(r.selectedTables).toEqual({ off: false, reason: null });
  r = formRules({ ...pg, format: "plain" }, ctxPg);
  expect(r.gzip).toBe(true);
  expect(r.pgClean).toBe(true);
  // Another PostgreSQL database than the workspace's: its tables are not listed.
  r = formRules({ ...pg, database: "other" }, ctxPg);
  expect(r.selectedTables).toEqual({ off: true, reason: S.selectedOtherDatabase });

  const my = defaultForm("mySql", "shop");
  const ctxMy = { dialect: "mySql" as const, workspaceDatabase: "shop", flavor: "mysql" as const };
  r = formRules(my, ctxMy);
  expect(r.formats).toEqual(["plain"]);
  expect(r.gzip).toBe(true);
  expect(r.gtid).toBe(true);
  expect(formRules(my, { ...ctxMy, flavor: "mariadb" }).gtid).toBe(false);
  expect(formRules(my, { ...ctxMy, flavor: null }).gtid).toBe(false);
  // CREATE DATABASE and a table selection exclude each other, each saying why.
  r = formRules({ ...my, mysql: { ...my.mysql, createDatabase: true } }, ctxMy);
  expect(r.selectedTables).toEqual({ off: true, reason: S.selectedWithCreateDatabase });
  r = formRules({ ...my, tablesMode: "selected" }, ctxMy);
  expect(r.createDatabase).toEqual({ off: true, reason: S.createDatabaseWithTables });
  // MySQL schemas are databases: any of them lists its tables.
  expect(formRules({ ...my, database: "other" }, ctxMy).selectedTables.off).toBe(false);

  const lite = formRules(defaultForm("sqlite", null), { dialect: "sqlite", workspaceDatabase: null, flavor: null });
  expect(lite).toMatchObject({ formats: ["sqliteFile"], gzip: false, content: false, tables: false, gtid: false });
});

test("withPrefs keeps only what fits the engine", () => {
  const base = defaultForm("mySql", "shop");
  expect(withPrefs(base, { format: "custom", gzip: true, content: "dataOnly" }, "mySql")).toMatchObject({
    format: "plain",
    gzip: true,
    content: "dataOnly",
  });
  const pg = withPrefs(defaultForm("postgres", "app"), { format: "plain", toolId: "abc" }, "postgres");
  expect(pg).toMatchObject({ format: "plain", toolId: "abc" });
});
