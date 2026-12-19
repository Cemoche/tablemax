import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { useConnections } from "../../stores/connections";
import { usePendingChanges } from "../../stores/pendingChanges";
import { useFlags } from "../../stores/flags";
import { type Workspace, clickHouseCapabilities, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { CloseConfirm } from "./CloseConfirm";
import { WorkspaceView } from "./WorkspaceView";

/** A capsule's close button (mouse only, hidden from assistive tech). */
const closeButtonOf = (tabName: string) =>
  screen
    .getByRole("tab", { name: tabName })
    .closest("[data-tab-id]")
    ?.querySelector<HTMLButtonElement>('button[aria-hidden="true"]') as HTMLButtonElement;

vi.mock("../../lib/ipc");
vi.mock("./ObjectSidebar", () => ({ ObjectSidebar: () => <div /> }));
vi.mock("../grid/TableDataTab", () => ({ TableDataTab: () => <div data-testid="table-tab" /> }));
vi.mock("../editor/QueryTab", () => ({ QueryTab: () => <div data-testid="query-tab" /> }));

const object = { schema: "public", name: "users" };
const base: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "dev",
  dialect: "postgres",
  capabilities: sqlCapabilities("postgres"),
  status: "connected",
  database: null,
  schemas: ["public"],
  currentSchema: "public",
  tabs: [
    { id: "t1", kind: "table", object, title: "users", preview: false },
    { id: "q1", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
  ],
  activeTabId: "t1",
  mru: ["t1", "q1"],
};
const current = () => useWorkspaces.getState().workspaces[0];
const View = () => {
  const ws = useWorkspaces((s) => s.workspaces[0]);
  return (
    <>
      {ws && <WorkspaceView workspace={ws} />}
      <CloseConfirm />
    </>
  );
};

beforeEach(() => {
  vi.resetAllMocks();
  useConnections.setState({ items: [] });
  useWorkspaces.setState({ workspaces: [base], activeWorkspaceId: "w1", closeRequest: null });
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
  });
  vi.mocked(ipc.changesApply).mockResolvedValue({
    applied: true,
    affected: [1],
    failedIndex: null,
    error: null,
  });
});

test("Ctrl+S commits the pending changes of the active table tab", async () => {
  usePendingChanges.getState().addInsert("t1", object);
  render(<View />);
  await userEvent.keyboard("{Control>}s{/Control}");
  await waitFor(() =>
    expect(ipc.changesApply).toHaveBeenCalledWith("w1", null, null, object, [{ kind: "insert", values: [] }], null, false),
  );
  await waitFor(() => expect(usePendingChanges.getState().count("t1")).toBe(0));
});

test("Ctrl+S does nothing on a connection without grid editing (ClickHouse), whatever sits in the store", async () => {
  useFlags.setState({ clickhouse: true });
  onTestFinished(() => useFlags.setState({ clickhouse: false }));
  useWorkspaces.setState({
    workspaces: [{ ...base, dialect: "clickHouse", kind: "clickHouse", capabilities: { ...clickHouseCapabilities } }],
    activeWorkspaceId: "w1",
  });
  const commit = vi.spyOn(usePendingChanges.getState(), "commit");
  usePendingChanges.setState({ commit });
  usePendingChanges.getState().addInsert("t1", object);
  render(<View />);
  await userEvent.keyboard("{Control>}s{/Control}");
  expect(commit).not.toHaveBeenCalled();
  expect(ipc.changesApply).not.toHaveBeenCalled();
});

test("Ctrl+S on a protected connection asks for confirmation instead of committing", async () => {
  vi.mocked(ipc.changesApply).mockReset();
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  vi.mocked(ipc.changesPreview).mockResolvedValue(["INSERT INTO users DEFAULT VALUES"]);
  usePendingChanges.getState().addInsert("t1", object);
  render(<View />);
  await userEvent.keyboard("{Control>}s{/Control}");
  await waitFor(() => expect(usePendingChanges.getState().confirming.t1).toBeDefined());
  expect(usePendingChanges.getState().confirming.t1.statements).toEqual(["INSERT INTO users DEFAULT VALUES"]);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(usePendingChanges.getState().count("t1")).toBe(1);
});

test("Ctrl+S does nothing in a query tab or while a modal is open", async () => {
  usePendingChanges.getState().addInsert("t1", object);
  render(<View />);
  // The close confirmation is a modal.
  await userEvent.keyboard("{Control>}w{/Control}");
  expect(await screen.findByRole("dialog")).toBeInTheDocument();
  await userEvent.keyboard("{Control>}s{/Control}");
  expect(ipc.changesApply).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: strings.grid.discardCancel }));
  useWorkspaces.getState().activateTab("w1", "q1");
  await userEvent.keyboard("{Control>}s{/Control}");
  expect(ipc.changesApply).not.toHaveBeenCalled();
});

test("closing a tab with pending changes asks to discard them", async () => {
  usePendingChanges.getState().addInsert("t1", object);
  usePendingChanges.getState().addInsert("t1", object);
  render(<View />);
  await userEvent.click(closeButtonOf("users"));
  const dialog = await screen.findByRole("dialog", { name: strings.grid.discardTitle });
  expect(dialog).toHaveTextContent(strings.grid.discardConfirm(2, "public.users"));
  await userEvent.click(screen.getByRole("button", { name: strings.grid.discardCancel }));
  expect(current().tabs).toHaveLength(2);
  await userEvent.click(closeButtonOf("users"));
  await userEvent.click(await screen.findByRole("button", { name: strings.grid.discardOk }));
  expect(current().tabs.map((t) => t.id)).toEqual(["q1"]);
  expect(usePendingChanges.getState().count("t1")).toBe(0);
});

test("after Ctrl+W → Discard the focus goes to the tab now shown; Cancel gives it back (Task 11)", async () => {
  usePendingChanges.getState().addInsert("t1", object);
  render(<View />);
  const users = screen.getByRole("tab", { name: "users" });
  act(() => users.focus());
  await userEvent.keyboard("{Control>}w{/Control}");
  await userEvent.click(await screen.findByRole("button", { name: strings.grid.discardCancel }));
  expect(screen.queryByRole("dialog")).toBeNull();
  await waitFor(() => expect(users).toHaveFocus());
  await userEvent.keyboard("{Control>}w{/Control}");
  await userEvent.click(await screen.findByRole("button", { name: strings.grid.discardOk }));
  expect(current().tabs.map((t) => t.id)).toEqual(["q1"]);
  // The closed tab took its opener along: the shown tab's content has the focus, not <body>.
  await waitFor(() => expect(document.activeElement).toHaveAttribute("data-tab-content"));
});

test("Ctrl+S does nothing while the grid's cell editor is open", async () => {
  usePendingChanges.getState().addInsert("t1", object);
  usePendingChanges.getState().setEditorOpen("t1", true);
  render(<View />);
  await userEvent.keyboard("{Control>}s{/Control}");
  expect(ipc.changesApply).not.toHaveBeenCalled();
  usePendingChanges.getState().setEditorOpen("t1", false);
  await userEvent.keyboard("{Control>}s{/Control}");
  await waitFor(() => expect(ipc.changesApply).toHaveBeenCalledOnce());
});

test("closing the workspace with pending changes asks with the tab count", async () => {
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
  usePendingChanges.getState().addInsert("t1", object);
  render(<View />);
  void useWorkspaces.getState().closeWorkspace("w1");
  const dialog = await screen.findByRole("dialog", { name: strings.grid.discardTitle });
  expect(dialog).toHaveTextContent(strings.grid.discardConfirmWorkspace(1, 1));
  await userEvent.click(screen.getByRole("button", { name: strings.grid.discardOk }));
  await waitFor(() => expect(useWorkspaces.getState().workspaces).toHaveLength(0));
  expect(ipc.workspaceClose).toHaveBeenCalledWith("w1");
});

test("while a commit runs the tab's close button waits (Committing…)", async () => {
  usePendingChanges.getState().addInsert("t1", object);
  usePendingChanges.setState({ committing: { t1: true } });
  render(<View />);
  const close = closeButtonOf("users");
  // aria-disabled (review #109): its tooltip says why; a press does nothing.
  expect(close).not.toBeDisabled();
  expect(close).toHaveAttribute("aria-disabled", "true");
  expect(close).toHaveAttribute("data-tooltip", strings.grid.closeWhileCommitting);
  await userEvent.click(close);
  act(() => close.focus());
  await userEvent.keyboard("{Enter}");
  await userEvent.keyboard(" ");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(current().tabs).toHaveLength(2);
  await userEvent.keyboard("{Control>}w{/Control}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(current().tabs).toHaveLength(2);
});

test("ctrl_s_commits_structure_changes", async () => {
  const { toggleDropColumn } = await import("../structure/draft");
  const p = () => usePendingChanges.getState();
  const outcome = { applied: true, failedIndex: null, error: null, committed: 0 };
  vi.mocked(ipc.structureApply).mockResolvedValue(outcome);
  act(() => {
    p().editStructure("t1", object, [], (d) => toggleDropColumn(d, "note"));
  });
  const ops = p().structureList("t1").map((e) => e.op);
  const shown = { statements: ['ALTER TABLE "users" DROP COLUMN "note"'], transactional: true, notes: [] };
  render(<View />);
  // Before the SQL of the changes is shown (the tab's panel asks for it), Ctrl+S sends nothing.
  await userEvent.keyboard("{Control>}s{/Control}");
  expect(ipc.structureApply).not.toHaveBeenCalled();
  expect(p().tabs.t1.refusal).toBe(strings.structureEdit.changes.previewFirst);
  expect(p().count("t1")).toBe(1);
  // Shown: Ctrl+S commits the structure changes, with the plan shown.
  act(() => {
    p().reviewStructure("t1", "w1", object, p().structureList("t1"), shown);
  });
  await userEvent.keyboard("{Control>}s{/Control}");
  await waitFor(() => expect(p().count("t1")).toBe(0));
  expect(ipc.structureApply).toHaveBeenCalledTimes(1);
  expect(ipc.structureApply).toHaveBeenCalledWith("w1", null, null, object, ops, false, shown);
  expect(ipc.changesApply).not.toHaveBeenCalled();
  // Nothing left to commit: Ctrl+S is quiet.
  await userEvent.keyboard("{Control>}s{/Control}");
  expect(ipc.structureApply).toHaveBeenCalledTimes(1);
});
