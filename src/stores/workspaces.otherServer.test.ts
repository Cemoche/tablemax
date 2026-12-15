// #768: a table tab records the server its workspace reached (WorkspaceInfo.target) and sends
// it with its commits and previews. When a disconnected workspace connects again after its
// saved connection was edited to reach another server (host, port, user, SSH, SQLite file…),
// its table tabs are closed, except one with pending changes: it keeps them (the user's work)
// but is locked, commits nothing, and closing it asks first.
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { ApplyOutcome, ConnectionConfig, RowKey, WorkspaceInfo } from "../lib/types";
import { usePendingChanges } from "./pendingChanges";
import { useConnections } from "./connections";
import { type Workspace, sqlCapabilities, tabDatabaseLock, useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");

const orders = { schema: "public", name: "orders" };
const users = { schema: "public", name: "users" };
const key: RowKey = [["id", { t: "int", v: 1 }]];
const row = [{ t: "int" as const, v: 1 }, { t: "text" as const, v: "a" }];
const OK: ApplyOutcome = { applied: true, affected: [1], failedIndex: null, error: null };

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "MySQL",
  color: "swatch-1",
  envTag: "local",
  dialect: "mySql",
  status: "connected",
  database: "app",
  target: "server-1",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});
const cfg = { id: "c1", name: "MySQL", color: "swatch-1", envTag: "local", kind: "mySql", host: "h", port: 3306, user: "u", database: "app", sqlitePath: null, passwordMode: "keyring", group: null, ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null }, ssh: null } as unknown as ConnectionConfig;
const info = (target: string): WorkspaceInfo => ({
  workspaceId: "w2",
  connectionId: "c1",
  dialect: "mySql",
  capabilities: sqlCapabilities("mySql"),
  serverVersion: "8",
  security: { tls: "none", sshTunnel: false } as unknown as WorkspaceInfo["security"],
  database: "app",
  target,
});
const ws = () => useWorkspaces.getState().workspaces[0];
const pending = () => usePendingChanges.getState();
const open = (object: typeof orders) => {
  useWorkspaces.getState().openTableTab("w1", object);
  return ws().tabs.find((t) => t.kind === "table" && t.object.name === object.name)!.id;
};
const edit = (tabId: string, v = "b") =>
  pending().setCell(tabId, orders, key, "name", { t: "text", v }, row, ["id", "name"]);
/** The connection drops and its reconnect fails: disconnected, tabs and changes kept. */
const disconnect = () =>
  useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, status: "disconnected" as const })) }));
/** Connects the disconnected workspace again, to `target`. */
const connect = async (target: string) => {
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info(target));
  await useWorkspaces.getState().openWorkspace("c1");
};

beforeEach(() => {
  vi.resetAllMocks();
  usePendingChanges.setState({
    tabs: {},
    blocked: {},
    committing: {},
    committingIn: {},
    confirming: {},
    applied: {},
    editorOpen: {},
    awaitingReload: {},
    epoch: {},
    revisions: {},
    structureCommits: {},
    structureReviews: {},
  });
  useWorkspaces.setState({
    workspaces: [workspace()],
    activeWorkspaceId: "w1",
    closeRequest: null,
    connectRequest: null,
    switchingDatabase: {},
  });
  useConnections.setState({ items: [cfg] });
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  vi.mocked(ipc.changesApply).mockResolvedValue(OK);
});

test("a table tab records the workspace's target and names it in its commits", async () => {
  const t1 = open(orders);
  expect(ws().tabs.find((t) => t.id === t1)).toMatchObject({ target: "server-1" });
  expect(edit(t1)).toBe(true);
  await pending().commit(t1, "w1", orders);
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", "app", "server-1", orders, expect.any(Array), false);
});

test("connected again to another server: tabs with pending changes are kept but locked and commit nothing; the others close", async () => {
  const t1 = open(orders);
  open(users);
  expect(edit(t1)).toBe(true);
  disconnect();
  // The saved connection's port was edited: the same database name on another server.
  await connect("server-2");
  expect(ws()).toMatchObject({ id: "w2", status: "connected", database: "app", target: "server-2" });
  // The tab without changes is gone; the one with changes stays, its changes kept.
  expect(ws().tabs.map((t) => t.id)).toEqual([t1]);
  expect(pending().count(t1)).toBe(1);
  expect(ws().notice).toBe(strings.workspace.otherServer(1));
  const tab = ws().tabs[0];
  expect(tab).toMatchObject({ target: "server-1", database: "app" });
  expect(tabDatabaseLock(false, ws(), tab)).toBe(strings.workspace.tabOnOtherServer);
  // No commit reaches the backend, and the tab says why.
  await expect(pending().commit(t1, "w2", orders)).resolves.toBe(false);
  expect(ipc.changesApply).not.toHaveBeenCalled();
  expect(pending().tabs[t1]?.refusal).toBe(strings.workspace.tabOnOtherServer);
  // No new edit either.
  expect(edit(t1, "c")).toBe(false);
  expect(pending().count(t1)).toBe(1);
  // Closing it asks before the changes are dropped.
  useWorkspaces.getState().closeTab("w2", t1);
  expect(useWorkspaces.getState().closeRequest).toMatchObject({ wsId: "w2", tabId: t1, count: 1 });
  // Discarding is always possible.
  pending().discard(t1);
  expect(pending().count(t1)).toBe(0);
  // Belt and braces: were the lock bypassed, the commit would name the old target, which the
  // backend refuses (TAB_ON_OTHER_TARGET).
  useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, target: undefined })) }));
  expect(edit(t1, "d")).toBe(true);
  await pending().commit(t1, "w2", orders);
  expect(vi.mocked(ipc.changesApply).mock.calls[0][2]).toBe("server-1");
});

test("connected again to another server without pending changes: the table tabs close and the workspace says why", async () => {
  open(orders);
  disconnect();
  await connect("server-2");
  expect(ws().tabs).toEqual([]);
  expect(ws().notice).toBe(strings.workspace.otherServer(0));
});

test("connected again to the same server: the tabs and their changes stay, unlocked, and commit there", async () => {
  const t1 = open(orders);
  const t2 = open(users);
  expect(edit(t1)).toBe(true);
  disconnect();
  await connect("server-1");
  expect(ws().tabs.map((t) => t.id)).toEqual([t1, t2]);
  expect(ws().notice ?? null).toBeNull();
  expect(tabDatabaseLock(false, ws(), ws().tabs[0])).toBeNull();
  await expect(pending().commit(t1, "w2", orders)).resolves.toBe(true);
  expect(ipc.changesApply).toHaveBeenCalledWith("w2", "app", "server-1", orders, expect.any(Array), false);
});

test("a restored workspace (never connected in this session) gives its tabs the target it connects to", async () => {
  useWorkspaces.setState({
    workspaces: [
      workspace({
        status: "disconnected",
        target: undefined,
        tabs: [{ id: "r1", kind: "table", object: orders, title: "orders", preview: false }],
        activeTabId: "r1",
        mru: ["r1"],
      }),
    ],
  });
  await connect("server-2");
  expect(ws().tabs).toHaveLength(1);
  expect(ws().tabs[0]).toMatchObject({ id: "r1", target: "server-2", database: "app" });
  expect(ws().notice ?? null).toBeNull();
  expect(tabDatabaseLock(false, ws(), ws().tabs[0])).toBeNull();
});
