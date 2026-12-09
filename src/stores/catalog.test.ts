import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import type { Catalog } from "../lib/types";
import { useCatalog } from "./catalog";
import { type Workspace, useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");

const cat = (schema: string): Catalog => ({
  schema,
  tables: [{ name: "users", kind: "table", columns: [] }],
});

beforeEach(() => {
  vi.resetAllMocks();
  useCatalog.setState({ catalogs: {}, errors: {}, loading: {} });
});

test("ensureCatalog dedupes concurrent calls and loads once per schema", async () => {
  vi.mocked(ipc.catalogGet).mockResolvedValue(cat("public"));
  const [a, b] = await Promise.all([
    useCatalog.getState().ensureCatalog("w1", "public"),
    useCatalog.getState().ensureCatalog("w1", "public"),
  ]);
  expect(a).toBe(b);
  await useCatalog.getState().ensureCatalog("w1", "public");
  expect(ipc.catalogGet).toHaveBeenCalledTimes(1);
  expect(ipc.catalogGet).toHaveBeenCalledWith("w1", "public", false);
  expect(useCatalog.getState().catalogs.w1.public.catalog.tables).toHaveLength(1);
  await useCatalog.getState().ensureCatalog("w1", "other");
  expect(ipc.catalogGet).toHaveBeenCalledTimes(2);
});

test("a failed load is stored as an error, not thrown, and can be retried", async () => {
  vi.mocked(ipc.catalogGet).mockRejectedValueOnce({ kind: "io", message: "boom" });
  await expect(useCatalog.getState().ensureCatalog("w1", "public")).resolves.toBeNull();
  expect(Object.values(useCatalog.getState().errors)).toEqual(["boom"]);
  vi.mocked(ipc.catalogGet).mockResolvedValueOnce(cat("public"));
  await useCatalog.getState().ensureCatalog("w1", "public");
  expect(useCatalog.getState().errors).toEqual({});
  expect(useCatalog.getState().loading).toEqual({});
});

test("refreshCatalog asks the backend to rebuild and replaces the entry", async () => {
  vi.mocked(ipc.catalogGet).mockResolvedValue(cat("public"));
  await useCatalog.getState().ensureCatalog("w1", "public");
  const fresh: Catalog = { schema: "public", tables: [] };
  vi.mocked(ipc.catalogGet).mockResolvedValue(fresh);
  await useCatalog.getState().refreshCatalog("w1", "public");
  expect(ipc.catalogGet).toHaveBeenLastCalledWith("w1", "public", true);
  expect(useCatalog.getState().catalogs.w1.public.catalog).toBe(fresh);
});

test("a load started before dropWorkspace never writes after it", async () => {
  const deferred: Array<(c: Catalog) => void> = [];
  vi.mocked(ipc.catalogGet).mockImplementation(() => new Promise<Catalog>((r) => deferred.push(r)));
  const stale = useCatalog.getState().ensureCatalog("w1", "public");
  expect(useCatalog.getState().loading).not.toEqual({});
  useCatalog.getState().dropWorkspace("w1");
  expect(useCatalog.getState().loading).toEqual({});

  // A load after the drop does not reuse the stale call.
  const fresh = useCatalog.getState().ensureCatalog("w1", "public");
  expect(ipc.catalogGet).toHaveBeenCalledTimes(2);

  const newDb: Catalog = { schema: "public", tables: [] };
  deferred[1](newDb);
  await expect(fresh).resolves.toBe(newDb);
  deferred[0](cat("public")); // the old database answers last
  await expect(stale).resolves.toBeNull();
  expect(useCatalog.getState().catalogs.w1.public.catalog).toBe(newDb);
  expect(useCatalog.getState().loading).toEqual({});

  // Same for a failure of the stale call: no error is recorded.
  vi.mocked(ipc.catalogGet).mockRejectedValueOnce({ kind: "io", message: "old db gone" });
  const failing = useCatalog.getState().refreshCatalog("w1", "public");
  useCatalog.getState().dropWorkspace("w1");
  await expect(failing).resolves.toBeNull();
  expect(useCatalog.getState().errors).toEqual({});
  expect(useCatalog.getState().catalogs.w1).toBeUndefined();
});

test("an applied structure commit rebuilds the catalog of its schema, once", async () => {
  const { usePendingChanges } = await import("./pendingChanges");
  const { useWorkspaces } = await import("./workspaces");
  const { toggleDropColumn } = await import("../features/structure/draft");
  const object = { schema: "sales", name: "orders" };
  useWorkspaces.setState({
    workspaces: [
      {
        id: "w1",
        connectionId: "c1",
        name: "PG",
        color: "swatch-1",
        envTag: "local",
        dialect: "postgres",
        status: "connected",
        database: null,
        schemas: ["public", "sales"],
        currentSchema: "public",
        // The table is shown by two tabs (both panes of a split).
        tabs: [
          { id: "t1", kind: "table", object, title: "orders", preview: false },
          { id: "t2", kind: "table", object, title: "orders", preview: false, pane: 1 },
        ],
        activeTabId: "t1",
        mru: [],
        split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "t2" },
      },
    ],
    activeWorkspaceId: "w1",
  });
  const p = () => usePendingChanges.getState();
  const commit = async (workspaceId: string) => {
    p().editStructure("t1", object, [], (d) => toggleDropColumn(d, "note"));
    p().reviewStructure("t1", workspaceId, object, p().structureList("t1"), { statements: ["x"], transactional: true, notes: [] });
    await p().commit("t1", workspaceId, object);
    p().pageSettled("t1", p().epochOf("t1"), true);
  };
  // A load of that schema is in flight when the commit lands: it may predate it.
  const loads: Array<(c: Catalog) => void> = [];
  vi.mocked(ipc.catalogGet).mockImplementation(() => new Promise<Catalog>((r) => loads.push(r)));
  const early = useCatalog.getState().ensureCatalog("w1", "sales");
  vi.mocked(ipc.structureApply).mockResolvedValue({ applied: true, failedIndex: null, error: null, committed: 0 });
  await commit("w1");
  expect(ipc.catalogGet).toHaveBeenCalledTimes(1);
  loads[0](cat("sales"));
  await early;
  await vi.waitFor(() => expect(ipc.catalogGet).toHaveBeenCalledTimes(2));
  // Rebuilt after it, from the database, for the table's schema (not the one browsed).
  expect(ipc.catalogGet).toHaveBeenLastCalledWith("w1", "sales", true);
  const fresh: Catalog = { schema: "sales", tables: [] };
  loads[1](fresh);
  await vi.waitFor(() => expect(useCatalog.getState().catalogs.w1.sales.catalog).toBe(fresh));
  expect(ipc.catalogGet).toHaveBeenCalledTimes(2);
  // A commit that did not apply rebuilds nothing; nor does one of a workspace since closed.
  vi.mocked(ipc.structureApply).mockResolvedValueOnce({
    applied: false,
    failedIndex: 0,
    error: { kind: "query", message: "no" },
    committed: 0,
  });
  await commit("w1");
  p().discard("t1");
  await commit("gone");
  await Promise.resolve();
  expect(ipc.catalogGet).toHaveBeenCalledTimes(2);
  p().drop("t1");
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
});

test("a workspace that stops being connected (a reconnect, #123) forgets its catalogs", async () => {
  vi.mocked(ipc.catalogGet).mockResolvedValue(cat("public"));
  const w = { id: "w1", status: "connected", database: "app" } as Workspace;
  useWorkspaces.setState({ workspaces: [w] });
  await useCatalog.getState().ensureCatalog("w1", "public");
  // Another field changes: kept.
  useWorkspaces.setState({ workspaces: [{ ...w, name: "renamed" }] });
  expect(useCatalog.getState().catalogs.w1).toBeDefined();
  useWorkspaces.setState({ workspaces: [{ ...w, status: "connecting" }] });
  expect(useCatalog.getState().catalogs.w1).toBeUndefined();
  useWorkspaces.setState({ workspaces: [] });
});
