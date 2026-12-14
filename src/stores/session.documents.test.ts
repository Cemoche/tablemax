import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import type { ConnectionConfig, DocumentQuery } from "../lib/types";
import { useConnections } from "./connections";
import { EMPTY_QUERY, useDocumentTabs } from "./documentTabs";
import { SESSION_DOCUMENT_QUERY_MAX, parseSnapshot, restoreSession, snapshot, windowCloseTotals } from "./session";
import { type Workspace, documentCapabilities, useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");

const cfg: ConnectionConfig = {
  id: "c1",
  name: "Mongo",
  color: "swatch-2",
  envTag: "local",
  kind: "mongoDb",
  host: "localhost",
  port: 27017,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "ask",
  group: null,
  ssl: { mode: "disable", caFile: null, certFile: null, keyFile: null },
  ssh: null,
};

const workspace = (): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "Mongo",
  color: "swatch-2",
  envTag: "local",
  dialect: null,
  kind: "mongoDb",
  capabilities: documentCapabilities,
  status: "connected",
  database: null,
  schemas: ["shop"],
  currentSchema: "shop",
  tabs: [
    { id: "t1", kind: "table", object: { schema: "shop", name: "orders" }, title: "orders", preview: false },
    { id: "t2", kind: "table", object: { schema: "shop", name: "customers" }, title: "customers", preview: false },
  ],
  activeTabId: "t1",
  mru: ["t1", "t2"],
});

const paid: DocumentQuery = { ...EMPTY_QUERY, filter: "{status: 'paid'}", sort: '{ "total": -1 }', limit: 50, maxTimeMs: 5000 };

beforeEach(() => {
  vi.resetAllMocks();
  useConnections.setState({ items: [cfg] });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, connectRequest: null });
  useDocumentTabs.setState({ tabs: {}, queries: {}, docViews: {} });
  vi.mocked(ipc.sessionSave).mockResolvedValue(undefined);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
});
afterEach(() => {
  useDocumentTabs.setState({ tabs: {}, queries: {} });
});

test("a collection tab's query is kept with the session, never its results", async () => {
  useDocumentTabs.getState().ensure("t1", "w1", { schema: "shop", name: "orders" });
  useDocumentTabs.getState().update("t1", () => ({
    page: {
      columns: ["_id", "secret_column"],
      rows: [[{ t: "text", v: "secret_value" }, { t: "absent" }]],
      docs: [{ ejson: '{"secret_doc": 1}', size: 10 }],
      ids: ['{"$oid":"secret_id"}'],
      truncated: false,
      columnsCapped: false,
    },
    count: { t: "exact", v: 1 },
  }));
  useDocumentTabs.getState().setQuery("t1", paid);
  const s = snapshot({ workspaces: [workspace()], activeWorkspaceId: "w1" }, {
    documentQueries: useDocumentTabs.getState().queries,
  });
  expect(JSON.stringify(s)).not.toMatch(/secret/);
  expect(s.workspaces[0].tabs).toEqual([
    { kind: "table", object: { schema: "shop", name: "orders" }, preview: false, documentQuery: paid },
    // A tab whose query is the empty one stores none.
    { kind: "table", object: { schema: "shop", name: "customers" }, preview: false },
  ]);
  expect(parseSnapshot(JSON.stringify(s))).toEqual(s);
  // Restored: the query waits in the store for its tab, which runs it once connected.
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  useDocumentTabs.setState({ tabs: {}, queries: {} });
  await restoreSession();
  const w = useWorkspaces.getState().workspaces[0];
  expect(w.status).toBe("disconnected");
  expect(ipc.documentsPage).not.toHaveBeenCalled();
  const restored = useDocumentTabs.getState().queries[w.tabs[0].id];
  expect(restored).toEqual(paid);
  expect(useDocumentTabs.getState().queries[w.tabs[1].id]).toBeUndefined();
  const first = w.tabs[0];
  if (first.kind !== "table") throw new Error("a table tab");
  expect(useDocumentTabs.getState().ensure(first.id, w.id, first.object).draft).toMatchObject({
    filter: "{status: 'paid'}",
    limit: "50",
    maxTimeMS: "5000",
  });
});

test("a stored query that is too long or of a bad shape is dropped; the tab comes back", () => {
  const long = { ...EMPTY_QUERY, filter: "x".repeat(SESSION_DOCUMENT_QUERY_MAX + 1) };
  const s = snapshot({ workspaces: [workspace()], activeWorkspaceId: "w1" }, { documentQueries: { t1: long } });
  expect(s.workspaces[0].tabs[0]).not.toHaveProperty("documentQuery");
  const doc = JSON.parse(
    JSON.stringify(snapshot({ workspaces: [workspace()], activeWorkspaceId: "w1" }, { documentQueries: { t1: paid } })),
  );
  for (const bad of [{ filter: 1 }, { skip: -1 }, { limit: 1.5 }, "x", null]) {
    const d = JSON.parse(JSON.stringify(doc));
    d.workspaces[0].tabs[0].documentQuery = bad;
    const parsed = parseSnapshot(JSON.stringify(d));
    expect(parsed?.workspaces[0].tabs[0], JSON.stringify(bad)).toEqual({
      kind: "table",
      object: { schema: "shop", name: "orders" },
      preview: false,
    });
  }
});

test("a collection tab holds no changes when the window closes", () => {
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  useDocumentTabs.getState().ensure("t1", "w1", { schema: "shop", name: "orders" });
  useDocumentTabs.getState().update("t1", () => ({ requestId: 9, countId: 10 }));
  expect(windowCloseTotals()).toMatchObject({ count: 0, tabs: 0, unsure: false, queries: 0, tables: [] });
});

test("view_choice_restored_with_session: JSON or Tree is kept per tab, the table is the default", async () => {
  useDocumentTabs.getState().setDocView("t1", "tree");
  useDocumentTabs.getState().setDocView("t2", "table");
  const s = snapshot({ workspaces: [workspace()], activeWorkspaceId: "w1" }, {
    documentViews: useDocumentTabs.getState().docViews,
  });
  expect(s.workspaces[0].tabs[0]).toMatchObject({ documentView: "tree" });
  expect(s.workspaces[0].tabs[1]).not.toHaveProperty("documentView");
  expect(parseSnapshot(JSON.stringify(s))).toEqual(s);
  // A value of another shape is dropped; the tab comes back with the table.
  const bad = JSON.parse(JSON.stringify(s));
  bad.workspaces[0].tabs[0].documentView = "<b>grid</b>";
  expect(parseSnapshot(JSON.stringify(bad))?.workspaces[0].tabs[0]).not.toHaveProperty("documentView");
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  useDocumentTabs.setState({ tabs: {}, queries: {}, docViews: {} });
  await restoreSession();
  const w = useWorkspaces.getState().workspaces[0];
  expect(useDocumentTabs.getState().docViews[w.tabs[0].id]).toBe("tree");
  expect(useDocumentTabs.getState().docViews[w.tabs[1].id]).toBeUndefined();
  // Closing the tab forgets it.
  useDocumentTabs.getState().drop(w.tabs[0].id);
  expect(useDocumentTabs.getState().docViews).toEqual({});
  useDocumentTabs.setState({ docViews: {} });
});
