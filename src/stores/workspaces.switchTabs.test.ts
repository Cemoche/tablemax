// #725: a table tab never commits into another database than the one it was opened on. It
// records that database and sends it with its commits and previews; while the workspace
// switches database its table tabs take no edit and no commit; the switch closes them; and a
// tab left open on the old database (whatever kept it) commits nothing.
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { ApplyOutcome, ConnectionConfig, RowKey, WorkspaceInfo } from "../lib/types";
import { patchColumn } from "../features/structure/draft";
import { tableInfo } from "../test/tableInfo";
import { useGridViews } from "./gridViews";
import { usePendingChanges } from "./pendingChanges";
import { useConnections } from "./connections";
import { type Workspace, sqlCapabilities, tabDatabaseLock, useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");

const obj = { schema: "public", name: "orders" };
const key: RowKey = [["id", { t: "int", v: 1 }]];
const row = [{ t: "int" as const, v: 1 }, { t: "text" as const, v: "a" }];
const note = tableInfo().columns.find((c) => c.name === "note")!;
const OK: ApplyOutcome = { applied: true, affected: [1], failedIndex: null, error: null };

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [{ id: "q1", kind: "query", title: "Query 1", sql: "", sqlSessionId: null }],
  activeTabId: "q1",
  mru: ["q1"],
  ...over,
});
const ws = () => useWorkspaces.getState().workspaces[0];
const pending = () => usePendingChanges.getState();
const info = (database: string): WorkspaceInfo => ({
  workspaceId: "w1",
  connectionId: "c1",
  dialect: "postgres",
  capabilities: null as unknown as WorkspaceInfo["capabilities"],
  serverVersion: "16",
  security: { tls: "none", sshTunnel: false } as unknown as WorkspaceInfo["security"],
  database,
  target: "server-1",
});
/** Opens the table tab of `obj` and returns its id. */
const openTable = () => {
  useWorkspaces.getState().openTableTab("w1", obj);
  return ws().tabs.find((t) => t.kind === "table")!.id;
};
const edit = (tabId: string, v = "b") =>
  pending().setCell(tabId, obj, key, "name", { t: "text", v }, row, ["id", "name"]);
/** A switch to `database` held open until `land` is called. */
const heldSwitch = (database: string) => {
  let land!: () => void;
  vi.mocked(ipc.workspaceSwitchDatabase).mockImplementation(
    () => new Promise((resolve) => (land = () => resolve(info(database)))),
  );
  const done = useWorkspaces.getState().switchDatabase("w1", database);
  return { done, land: () => land() };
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
  useGridViews.setState({ views: {}, trails: {}, ahead: {} });
  useWorkspaces.setState({
    workspaces: [workspace()],
    activeWorkspaceId: "w1",
    closeRequest: null,
    connectRequest: null,
    switchingDatabase: {},
  });
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  vi.mocked(ipc.changesApply).mockResolvedValue(OK);
});

test("a table tab records the database it was opened on and names it in its commits and previews", async () => {
  const t1 = openTable();
  expect(ws().tabs.find((t) => t.id === t1)).toMatchObject({ kind: "table", database: "app" });
  expect(edit(t1)).toBe(true);
  const changes = pending().toChanges(t1);
  await expect(pending().commit(t1, "w1", obj)).resolves.toBe(true);
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", "app", null, obj, changes, null, false);
  // A protected connection: the confirmation's preview and the confirmed commit name it too.
  expect(edit(t1, "c")).toBe(false); // locked until the reload lands
  pending().pageSettled(t1, pending().epochOf(t1), true);
  expect(edit(t1, "c")).toBe(true);
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  vi.mocked(ipc.changesPreview).mockResolvedValue(["UPDATE …"]);
  await pending().commit(t1, "w1", obj);
  expect(ipc.changesPreview).toHaveBeenCalledWith("w1", "app", null, obj, pending().toChanges(t1));
  await pending().confirmCommit(t1);
  expect(ipc.changesApply).toHaveBeenLastCalledWith("w1", "app", null, obj, expect.any(Array), null, true);
});

test("a structure commit names the tab's database too", async () => {
  const t1 = openTable();
  pending().editStructure(t1, obj, [], (d) => patchColumn(d, note, { nullable: false }));
  pending().reviewStructure(t1, "w1", obj, pending().structureList(t1), {
    statements: ["ALTER TABLE shown"],
    transactional: true,
    notes: [],
  });
  vi.mocked(ipc.structureApply).mockResolvedValue({ applied: true, failedIndex: null, error: null, committed: 0 });
  await pending().commit(t1, "w1", obj);
  expect(ipc.structureApply).toHaveBeenCalledWith("w1", "app", null, obj, expect.any(Array), false, expect.any(Object));
});

test("while the database switches, the table tabs take no edit and no commit; then they close", async () => {
  const t1 = openTable();
  const { done, land } = heldSwitch("other");
  expect(useWorkspaces.getState().switchingDatabase).toEqual({ w1: "other" });
  // Row edits, inserts and structure edits are refused, and the tab says why.
  expect(edit(t1)).toBe(false);
  expect(pending().addInsert(t1, obj, {})).toBeNull();
  expect(pending().editStructure(t1, obj, [], (d) => patchColumn(d, note, { nullable: false }))).toBe(false);
  expect(pending().count(t1)).toBe(0);
  expect(pending().tabs[t1]?.refusal).toBe(strings.workspace.switchingDatabaseTab);
  // A commit sends nothing: there is nothing to send (a tab with changes: see below).
  await pending().commit(t1, "w1", obj);
  expect(ipc.changesApply).not.toHaveBeenCalled();
  land();
  await done;
  expect(useWorkspaces.getState().switchingDatabase).toEqual({});
  // Nothing was pending: the tab closed without asking.
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(ws().tabs.map((t) => t.id)).toEqual(["q1"]);
  expect(ws().database).toBe("other");
});

test("the issue's scenario: an edit during the switch, Cancel on the discard prompt, then Commit writes nothing", async () => {
  const t1 = openTable();
  const { done, land } = heldSwitch("other");
  // The edit made while the switch runs is refused: nothing can be pending at its end.
  expect(edit(t1)).toBe(false);
  // Whatever got changes into the tab anyway (a path that bypassed the store's checks):
  usePendingChanges.setState((s) => ({
    tabs: { ...s.tabs, [t1]: { ...s.tabs[t1], edits: { k: { key, set: { name: { t: "text", v: "b" } }, original: row } }, inserts: [], deletes: {}, errors: {}, error: null, refusal: null, object: obj } },
  }));
  land();
  await done;
  // The close asks first: Cancel keeps the tab open, under the new database.
  expect(useWorkspaces.getState().closeRequest).toMatchObject({ wsId: "w1", tabId: t1 });
  useWorkspaces.getState().cancelClose();
  expect(ws().tabs.some((t) => t.id === t1)).toBe(true);
  // Its commit goes nowhere; the tab says why; it takes no new edit.
  await expect(pending().commit(t1, "w1", obj)).resolves.toBe(false);
  expect(ipc.changesApply).not.toHaveBeenCalled();
  expect(pending().tabs[t1]?.refusal).toBe(strings.workspace.tabOnOtherDatabase("app"));
  expect(edit(t1, "c")).toBe(false);
  // Its changes can still be dropped, and the tab closed.
  expect(pending().discard(t1)).toBe(true);
  useWorkspaces.getState().closeTab("w1", t1);
  expect(ws().tabs.map((t) => t.id)).toEqual(["q1"]);
});

test("a commit confirmed after the workspace moved to another database is not sent", async () => {
  const t1 = openTable();
  expect(edit(t1)).toBe(true);
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  vi.mocked(ipc.changesPreview).mockResolvedValue(["UPDATE …"]);
  await pending().commit(t1, "w1", obj);
  expect(pending().confirming[t1]).toBeDefined();
  useWorkspaces.setState({ workspaces: [{ ...ws(), database: "other" }] });
  await expect(pending().confirmCommit(t1)).resolves.toBe(false);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(pending().tabs[t1]?.refusal).toBe(strings.workspace.tabOnOtherDatabase("app"));
  expect(pending().count(t1)).toBe(1);
});

test("the backend's refusal of a commit for another database is shown in the tab like a running switch, changes kept", async () => {
  const t1 = openTable();
  for (const message of [
    "the workspace switched to another database since this tab was opened",
    "the workspace is switching database",
  ]) {
    expect(edit(t1, message.slice(0, 5))).toBe(true);
    vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "invalid", message });
    await expect(pending().commit(t1, "w1", obj)).resolves.toBe(false);
    const t = pending().tabs[t1];
    expect(t?.error).toBe(message);
    // Not a lost connection: nothing is said to be unknown, the changes stay pending.
    expect(t?.outcomeUnknown ?? false).toBe(false);
    expect(pending().count(t1)).toBe(1);
  }
});

test("a reconnect waits while the database switches", async () => {
  openTable();
  const { done, land } = heldSwitch("other");
  useWorkspaces.getState().reconnect("w1");
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  land();
  await done;
});

test("a table tab that recorded no database names none: the backend decides", async () => {
  // A restored tab records its database when its workspace connects; until then it has none.
  useWorkspaces.setState({
    workspaces: [workspace({ tabs: [{ id: "t9", kind: "table", object: obj, title: obj.name, preview: false }] })],
  });
  expect(edit("t9")).toBe(true);
  await pending().commit("t9", "w1", obj);
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", null, null, obj, expect.any(Array), null, false);
});

test("a reconnect that lands on the configured database does not relabel a tab opened on another: it stays on its database, locked, and commits nothing", async () => {
  // Configured on "a", switched to "b"; the table is opened on "b" and edited.
  useWorkspaces.setState({ workspaces: [workspace({ database: "b" })] });
  const t1 = openTable();
  expect(ws().tabs.find((t) => t.id === t1)).toMatchObject({ database: "b" });
  expect(edit(t1)).toBe(true);
  // The connection drops and a reconnect failed: disconnected, tabs and changes kept.
  useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, status: "disconnected" as const })) }));
  // Connect again: it opens on "a" and the switch back to "b" fails.
  useConnections.setState({ items: [{ id: "c1", name: "PG", color: "swatch-1", envTag: "local", kind: "postgres", host: "h", port: 5432, user: "u", database: "a", sqlitePath: null, passwordMode: "keyring", group: null, ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null }, ssh: null } as ConnectionConfig] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue({ ...info("a"), capabilities: { ...sqlCapabilities("postgres"), databaseSwitch: true } });
  vi.mocked(ipc.workspaceSwitchDatabase).mockRejectedValue({ kind: "connection", message: "transient" });
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ws()).toMatchObject({ status: "connected", database: "a" });
  // The discard question for the stale tab is cancelled: the tab stays, on "b".
  expect(useWorkspaces.getState().closeRequest).toMatchObject({ wsId: "w1", tabId: t1 });
  useWorkspaces.getState().cancelClose();
  const tab = ws().tabs.find((t) => t.id === t1)!;
  expect(tab).toMatchObject({ kind: "table", database: "b" });
  expect(tabDatabaseLock(false, ws(), tab)).toBe(strings.workspace.tabOnOtherDatabase("b"));
  // A commit attempt never reaches the backend and the tab says why.
  await expect(pending().commit(t1, "w1", obj)).resolves.toBe(false);
  expect(ipc.changesApply).not.toHaveBeenCalled();
  expect(pending().tabs[t1]?.refusal).toBe(strings.workspace.tabOnOtherDatabase("b"));
  // Belt and braces: were the IPC reached, it would name "b", never "a".
  useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, database: "b" })) }));
  await pending().commit(t1, "w1", obj);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(vi.mocked(ipc.changesApply).mock.calls[0][1]).toBe("b");
});

// #767: several dirty tabs that must close at a reconnect get ONE question for the set.
const tableOf = (name: string) => {
  const o = { schema: "public", name };
  useWorkspaces.getState().openTableTab("w1", o);
  const id = ws().tabs.find((t) => t.kind === "table" && t.object.name === name)!.id;
  pending().setCell(id, o, key, "name", { t: "text", v: "b" }, row, ["id", "name"]);
  return id;
};
/** Reconnects in place on "a" while the tabs were opened on "b" (the switch back fails). */
const reconnectLandingOnA = async () => {
  useWorkspaces.setState({ workspaces: [workspace({ database: "b" })] });
};
const connectAgain = async () => {
  useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, status: "disconnected" as const })) }));
  useConnections.setState({ items: [{ id: "c1", name: "PG", color: "swatch-1", envTag: "local", kind: "postgres", host: "h", port: 5432, user: "u", database: "a", sqlitePath: null, passwordMode: "keyring", group: null, ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null }, ssh: null } as ConnectionConfig] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue({ ...info("a"), capabilities: { ...sqlCapabilities("postgres"), databaseSwitch: true } });
  vi.mocked(ipc.workspaceSwitchDatabase).mockRejectedValue({ kind: "connection", message: "transient" });
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  await useWorkspaces.getState().openWorkspace("c1");
};
const tableTabs = () => ws().tabs.filter((t) => t.kind === "table").map((t) => t.id);

test("three dirty tabs closing at a reconnect: one question covers the three; Cancel keeps all three, locked", async () => {
  await reconnectLandingOnA();
  const ids = ["orders", "items", "users"].map(tableOf);
  await connectAgain();
  const req = useWorkspaces.getState().closeRequest;
  expect(req).toMatchObject({ wsId: "w1", tabId: null, tabs: 3, count: 3 });
  expect([...(req?.tabIds ?? [])].sort()).toEqual([...ids].sort());
  useWorkspaces.getState().cancelClose();
  expect(tableTabs().sort()).toEqual([...ids].sort());
  for (const id of ids) {
    expect(tabDatabaseLock(false, ws(), ws().tabs.find((t) => t.id === id)!)).toBe(strings.workspace.tabOnOtherDatabase("b"));
  }
});

test("three dirty tabs at a reconnect: Discard closes the three", async () => {
  await reconnectLandingOnA();
  ["orders", "items", "users"].forEach(tableOf);
  await connectAgain();
  await useWorkspaces.getState().confirmClose();
  expect(tableTabs()).toEqual([]);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
});

test("one clean and two dirty tabs at a reconnect: the clean one closes at once, one question for the two", async () => {
  await reconnectLandingOnA();
  useWorkspaces.getState().openTableTab("w1", { schema: "public", name: "clean" });
  const clean = ws().tabs.find((t) => t.kind === "table")!.id;
  // A second tab on another table is a new tab only when pinned: pin the clean one.
  useWorkspaces.getState().pinTab("w1", clean);
  const d1 = tableOf("orders");
  const d2 = tableOf("items");
  await connectAgain();
  expect(ws().tabs.some((t) => t.id === clean)).toBe(false);
  const req = useWorkspaces.getState().closeRequest;
  expect(req).toMatchObject({ tabs: 2, count: 2 });
  expect([...(req?.tabIds ?? [])].sort()).toEqual([d1, d2].sort());
});

test("a single dirty tab at a reconnect keeps its own question, naming the tab", async () => {
  await reconnectLandingOnA();
  const t = tableOf("orders");
  await connectAgain();
  expect(useWorkspaces.getState().closeRequest).toMatchObject({ wsId: "w1", tabId: t, count: 1, tabs: 1 });
});
