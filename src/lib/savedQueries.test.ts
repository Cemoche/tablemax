import { expect, test } from "vitest";
import { savedQueriesText, extractSavedQueries } from "./savedQueries";

const session = (tabs: unknown[]) =>
  JSON.stringify({
    version: 1,
    activeWorkspaceIndex: 0,
    workspaces: [{ connectionId: "c1", currentSchema: null, database: null, activeTabIndex: 0, tabs }],
  });

test("extracts_names_and_sql_of_query_tabs_only", () => {
  const r = extractSavedQueries(
    session([
      { kind: "query", title: "Query 1", sql: "select 1", savedName: "daily", database: "prod" },
      { kind: "table", object: { schema: "public", name: "users" }, preview: false },
      { kind: "board", boardId: "b" },
      { kind: "query", title: "Query 2", sql: "select 2\nfrom t" },
    ]),
  );
  expect(r).toEqual({
    queries: [
      { title: "Query 1", sql: "select 1" },
      { title: "Query 2", sql: "select 2\nfrom t" },
    ],
    partial: false,
  });
  const text = savedQueriesText(r);
  expect(text).toContain("select 1");
  expect(text).toContain("Query 2");
  // Nothing but names and SQL: no connection id, database or table name.
  for (const leak of ["c1", "prod", "users", "daily"]) expect(text).not.toContain(leak);
});

test("a_malformed_tab_is_skipped_and_the_rest_is_kept", () => {
  const r = extractSavedQueries(
    session([{ kind: "query", title: "Ok", sql: "select 1" }, { kind: "query", title: 3, sql: null }, null, "x", { kind: "query", sql: "select 9" }]),
  );
  expect(r.queries).toEqual([
    { title: "Ok", sql: "select 1" },
    { title: "", sql: "select 9" },
  ]);
  expect(r.partial).toBe(true);
});

test("unparsable_text_gives_what_can_be_read", () => {
  const broken = `{"version":1,"workspaces":[{"tabs":[{"kind":"query","title":"A \\"q\\"","sql":"select 'a\\nb'"},{"kind":"query","title":"B","sql":"sel` ;
  const r = extractSavedQueries(broken);
  expect(r.queries).toEqual([{ title: 'A "q"', sql: "select 'a\nb'" }]);
  expect(r.partial).toBe(true);
});

test("nothing_readable_gives_no_queries_and_no_throw", () => {
  for (const raw of [null, "", "not json at all", "[1,2]", "{}", '{"workspaces":5}']) {
    const r = extractSavedQueries(raw);
    expect(r.queries).toEqual([]);
  }
});
