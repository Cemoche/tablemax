// The board a Metrics Board tab shows, by tab id (metrics boards étape 1, Task 10): it ends
// with its tab on every path, like the tab's runs, and never reaches the session snapshot.
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { Capabilities } from "../lib/types";
import { fakeBoardStore, testBoard, testWidget } from "../test/boards";
import { useBoardDocs } from "./boardDocs";
import { useBoardRuns } from "./boardRuns";
import { snapshot } from "./session";
import { type Workspace, sqlCapabilities, useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");

const BOARDS: Capabilities = { ...sqlCapabilities("postgres"), boards: true };
const SECRET_SQL = "select api_key from billing_accounts";

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  kind: "postgres",
  capabilities: BOARDS,
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [
    { id: "q1", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
    { id: "bt", kind: "board", title: "Revenue", boardId: "b1" },
  ],
  activeTabId: "bt",
  mru: ["bt", "q1"],
  ...over,
});

const docs = () => useBoardDocs.getState();
const flush = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};

/** The workspace with its board tab, the tab's board read and its list known. */
async function shown() {
  fakeBoardStore([testBoard("b1", "Revenue", { widgets: [testWidget("w1", { sql: SECRET_SQL })] })]);
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  docs().open("bt", "c1", "b1");
  docs().setList("bt", "c1", [{ id: "b1", name: "Revenue", widgetCount: 1, updatedAt: 100 }]);
  await flush();
  expect(docs().tabs.bt.doc.board?.name).toBe("Revenue");
}

beforeEach(() => {
  vi.resetAllMocks();
  // The runs and the documents first: emptying the workspaces ends those of the last test's tab.
  useBoardRuns.setState({ tabs: {} });
  useBoardDocs.setState({ tabs: {} });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, closeRequest: null, connectRequest: null });
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
});

test("opening the board a tab already shows reads nothing; another board is read, and the list is kept for the connection", async () => {
  await shown();
  docs().open("bt", "c1", "b1");
  await flush();
  expect(ipc.boardGet).toHaveBeenCalledTimes(1);
  expect(docs().tabs.bt.list?.boards.map((b) => b.id)).toEqual(["b1"]);

  // Another board of the same connection: read, the list stays.
  docs().open("bt", "c1", "b2");
  expect(docs().tabs.bt.doc).toMatchObject({ boardId: "b2", board: null, loading: true });
  expect(docs().tabs.bt.list?.boards.map((b) => b.id)).toEqual(["b1"]);
  await flush();
  expect(ipc.boardGet).toHaveBeenCalledTimes(2);
  expect(docs().tabs.bt.doc).toMatchObject({ board: null, loading: false, error: { kind: "notFound" } });

  // Another connection's list is not this one's.
  docs().open("bt", "c2", null);
  expect(docs().tabs.bt.list).toBeNull();
});

test("closing_the_board_tab_drops_its_document", async () => {
  await shown();
  useWorkspaces.getState().closeTab("w1", "bt");
  expect(docs().tabs.bt).toBeUndefined();
  // A change that arrives for a closed tab goes nowhere.
  docs().update("bt", (b) => ({ ...b, locked: true }));
  docs().reload("bt");
  await flush();
  expect(ipc.boardSave).not.toHaveBeenCalled();
  expect(docs().tabs).toEqual({});
});

test("closing the workspace drops the documents of its board tab", async () => {
  await shown();
  await useWorkspaces.getState().closeWorkspace("w1");
  expect(useWorkspaces.getState().workspaces).toEqual([]);
  expect(docs().tabs).toEqual({});
});

test("a board tab that leaves the store by any other path loses its document too; one the store never held is not its to drop", async () => {
  await shown();
  docs().open("elsewhere", "c1", null);
  useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, tabs: [], activeTabId: null })) }));
  expect(docs().tabs.bt).toBeUndefined();
  expect(docs().tabs.elsewhere).toBeDefined();
});

test("a tab that changes pane, or whose workspace changes database or id, keeps its document: nothing is read again", async () => {
  await shown();
  const doc = docs().tabs.bt.doc;
  useWorkspaces.setState((s) => ({
    workspaces: s.workspaces.map((w) => ({
      ...w,
      id: "w2",
      database: "other",
      tabs: w.tabs.map((t) => (t.id === "bt" ? { ...t, pane: 1 as const } : t)),
    })),
  }));
  expect(docs().tabs.bt.doc).toBe(doc);
  expect(ipc.boardGet).toHaveBeenCalledTimes(1);
});

test("the session snapshot names the tab's board by id and holds nothing of the document", async () => {
  await shown();
  // Even with a change waiting to be saved.
  vi.mocked(ipc.boardSave).mockReturnValue(new Promise(() => {}));
  docs().update("bt", (b) => ({ ...b, name: "Renamed but not saved" }));
  const saved = snapshot(useWorkspaces.getState());
  expect(saved.workspaces[0].tabs).toContainEqual({ kind: "board", boardId: "b1" });
  const json = JSON.stringify(saved);
  expect(json).not.toContain(SECRET_SQL);
  expect(json).not.toContain("api_key");
  expect(json).not.toContain("Renamed but not saved");
  expect(json).not.toContain("widgets");
  // The tab's own title is not saved either: it comes back as "Metrics Board" until read.
  expect(json).not.toContain("Revenue");
  expect(strings.boards.tabTitle).toBe("Metrics Board");
});
