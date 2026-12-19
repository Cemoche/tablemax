import { undo } from "@codemirror/commands";
import { EditorView } from "@codemirror/view";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { ConnectionConfig, Dialect, ExecEvent } from "../../lib/types";
import { useAutoLimit } from "../../stores/autoLimit";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { useQueryRuns } from "../../stores/queryRuns";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { useTransfers } from "../../stores/transfers";
import { type Workspace, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import type { DataGridProps } from "../grid/DataGrid";
import { runEditorCommand } from "./editorCommands";
import { QueryTab } from "./QueryTab";

vi.mock("../../lib/ipc");
/** The props of the results grid last rendered (the canvas grid does not run in jsdom). */
let grid: DataGridProps | null = null;
vi.mock("../grid/DataGrid", () => ({
  DataGrid: (p: DataGridProps) => {
    grid = p;
    return <div data-testid="grid" data-rows={p.data.rows.length} data-sortable={String(!!p.onSort)} />;
  },
}));
// CodeMirror measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

/** Most tests use a textarea stand-in; `editorMode.real` mounts the CodeMirror editor. */
const editorMode = vi.hoisted(() => ({ real: false }));
vi.mock("./SqlEditor", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./SqlEditor")>();
  return {
    ...actual,
    SqlEditor: (p: Parameters<typeof actual.SqlEditor>[0]) =>
      editorMode.real ? (
        <actual.SqlEditor {...p} />
      ) : (
        <textarea
          aria-label="SQL editor"
          value={p.value}
          onChange={(e) => p.onChange(e.target.value)}
          onKeyDown={(e) => {
            if (e.ctrlKey && e.key === "Enter") p.onRun(e.shiftKey ? "all" : "current");
          }}
        />
      ),
  };
});

const rs = (n: number, truncated = false) => ({
  columns: [{ name: "a", typeName: "int" }],
  rows: Array.from({ length: n }, (_, i) => [{ t: "int" as const, v: i }]),
  truncated,
});

/** Run All, from the Run Current ⌄ menu of the toolbar. */
const runAll = async () => {
  await userEvent.click(screen.getByRole("button", { name: strings.query.runMenu }));
  await userEvent.click(screen.getByRole("menuitem", { name: strings.query.runAll }));
};

/** The "No limit ⌄" button of the toolbar and the row limit it shows. */
const limitButton = () => screen.getByRole("button", { name: /^Row limit:/ });
const expectLimit = (rows: number | null) =>
  expect(limitButton()).toHaveAccessibleName(
    strings.query.limitButton(rows === null ? strings.query.noLimit : strings.query.limitRows(rows)),
  );
const pickLimit = async (rows: number | null) => {
  await userEvent.click(limitButton());
  await userEvent.click(
    screen.getByRole("menuitemradio", { name: rows === null ? strings.query.noLimit : strings.query.limitRows(rows) }),
  );
};

let emit: (e: ExecEvent) => void;
let resolveExec: () => void;

const setup = async (sql = "select 1; select 2", dialect: Dialect = "postgres", tabExtra: object = {}) => {
  useWorkspaces.setState({
    workspaces: [
      {
        id: "w1",
        connectionId: "c1",
        name: "n",
        color: "swatch-1",
        envTag: "dev",
        dialect,
        status: "connected",
        database: null,
        schemas: ["public"],
        currentSchema: "public",
        tabs: [{ id: "t1", kind: "query", title: "Query 1", sql, sqlSessionId: null, ...tabExtra }],
        activeTabId: "t1",
        mru: [],
      } satisfies Workspace,
    ],
    activeWorkspaceId: "w1",
  });
  const ws = useWorkspaces.getState().workspaces[0];
  const tab = ws.tabs[0];
  if (tab.kind !== "query") throw new Error("x");
  const r = render(<QueryTab workspace={ws} tab={tab} />);
  await act(async () => {}); // let the catalog load settle
  return r;
};

beforeEach(() => {
  vi.resetAllMocks();
  useConnections.setState({ items: [] });
  editorMode.real = false;
  useQueryRuns.setState({ runs: {} });
  useCatalog.setState({ catalogs: {}, errors: {}, loading: {} });
  useAutoLimit.setState({ override: {} });
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useChrome.setState({ runRequests: {}, editorInserts: {}, historyBumps: {}, rowDetailsOpen: false });
  grid = null;
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] });
  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s1");
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlExecute).mockImplementation((_s, _stmts, onEvent) => {
    emit = onEvent;
    return new Promise<void>((r) => {
      resolveExec = r;
    });
  });
});

test("run shows the result set, the statements and the error with its index", async () => {
  await setup("select 1; update t set a=1; select boom");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1", null);
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][0]).toBe("s1");
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["select 1", "update t set a=1", "select boom"]);
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ sqlSessionId: "s1" });

  act(() => {
    emit({ event: "statementStarted", data: { index: 0 } });
    emit({
      event: "statementFinished",
      data: { index: 0, outcome: { result: rs(3), rowsAffected: null, elapsedMs: 7 } },
    });
    emit({
      event: "statementFinished",
      data: { index: 1, outcome: { result: null, rowsAffected: 5, elapsedMs: 2 } },
    });
    emit({
      event: "statementFailed",
      data: { index: 2, error: { kind: "query", message: "relation boom missing" } },
    });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });

  // An error: the Message tab is shown.
  expect(screen.getByRole("tab", { name: strings.query.messageTab })).toHaveAttribute("aria-selected", "true");
  expect(screen.getByText(strings.query.statementRows(1, 3, 7))).toBeInTheDocument();
  expect(screen.getByText("Statement 2: 5 rows affected (2 ms)")).toBeInTheDocument();
  expect(screen.getByRole("alert")).toHaveTextContent("Statement 3: relation boom missing");
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();

  await userEvent.click(screen.getByRole("tab", { name: strings.query.dataTab }));
  // One result set: no Result N tabs.
  expect(screen.queryByRole("tab", { name: "Result 1" })).toBeNull();
  expect(screen.getByTestId("grid")).toHaveAttribute("data-rows", "3");
  expect(screen.getByTestId("grid")).toHaveAttribute("data-sortable", "false");
  expect(screen.getByText("3 rows · 7 ms")).toBeInTheDocument();
});

test("a second Run reuses the session", async () => {
  await setup("select 1");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
  act(() => emit({ event: "batchFinished", data: { cancelled: false } }));
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
});

test("cancel button calls sqlCancel while running and disappears on batchFinished", async () => {
  await setup("select pg_sleep(10)");
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  await runAll();
  const cancel = await screen.findByRole("button", { name: "Cancel" });
  // Red, without text-text (a later rule in the CSS, it would win, #129).
  expect(cancel).toHaveClass("text-danger-text");
  expect(cancel).not.toHaveClass("text-text");
  await userEvent.click(cancel);
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  act(() => emit({ event: "batchFinished", data: { cancelled: true } }));
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  expect(screen.getByText("Cancelled")).toBeInTheDocument();
});

test("a cancel that fails is said in the tab while the query still runs, and goes when the run ends (#437)", async () => {
  await setup("select pg_sleep(60)");
  await runAll();
  const status = within(screen.getByRole("toolbar", { name: strings.query.toolbarLabel })).getByRole("status");
  const timedOut = { kind: "connection", message: "cancel timed out: the statement is still running" };
  vi.mocked(ipc.sqlCancel).mockRejectedValueOnce(timedOut);
  await userEvent.click(await screen.findByRole("button", { name: strings.query.cancel }));
  await waitFor(() => expect(status).toHaveTextContent(strings.query.cancelFailed(timedOut.message)));
  // Still running: Cancel stays.
  expect(screen.getByRole("button", { name: strings.query.cancel })).toBeInTheDocument();
  // The statement ends on its own: the failure no longer holds.
  act(() => emit({ event: "batchFinished", data: { cancelled: false } }));
  expect(status).toBeEmptyDOMElement();
});

test("a cancel failure answered after the run ended is not shown (#437)", async () => {
  await setup("select pg_sleep(60)");
  await runAll();
  let reject: (e: unknown) => void = () => {};
  vi.mocked(ipc.sqlCancel).mockReturnValueOnce(new Promise((_, r) => (reject = r)));
  await userEvent.click(await screen.findByRole("button", { name: strings.query.cancel }));
  act(() => emit({ event: "batchFinished", data: { cancelled: true } }));
  await act(async () => reject({ kind: "connection", message: "cancel request timed out" }));
  expect(screen.queryByText(/cancel request timed out/)).toBeNull();
});

test("Ctrl+Enter runs the statement under the cursor, Ctrl+Shift+Enter everything", async () => {
  await setup("select 1; select 2");
  const ed = screen.getByLabelText("SQL editor");
  await userEvent.type(ed, "{Control>}{Enter}{/Control}");
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["select 1"]);
  act(() => emit({ event: "batchFinished", data: { cancelled: false } }));
  await userEvent.type(ed, "{Control>}{Shift>}{Enter}{/Shift}{/Control}");
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
  expect(vi.mocked(ipc.sqlExecute).mock.calls[1][1]).toEqual(["select 1", "select 2"]);
});

test("rejected execute shows an index-less error and stops running", async () => {
  await setup("select 1");
  vi.mocked(ipc.sqlExecute).mockRejectedValueOnce({ kind: "invalid", message: "a query is already running" });
  await runAll();
  expect(await screen.findByRole("alert")).toHaveTextContent("a query is already running");
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
});

test("run state survives unmount/remount and events keep landing while unmounted", async () => {
  const { unmount } = await setup("select 1");
  await runAll();
  await screen.findByRole("button", { name: "Cancel" });
  unmount();
  expect(useQueryRuns.getState().runs.t1.running).toBe(true);
  act(() => {
    emit({
      event: "statementFinished",
      data: { index: 0, outcome: { result: rs(1), rowsAffected: null, elapsedMs: 1 } },
    });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  expect(useQueryRuns.getState().runs.t1.results).toHaveLength(1);
  expect(useQueryRuns.getState().runs.t1.running).toBe(false);
  resolveExec();
});

test("closing the tab while the session is opening closes the session and never executes", async () => {
  let resolveOpen: (id: string) => void = () => {};
  vi.mocked(ipc.sqlSessionOpen).mockImplementation(
    () => new Promise<string>((r) => (resolveOpen = r)),
  );
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  await setup("select 1");
  await runAll();
  await waitFor(() => expect(ipc.sqlSessionOpen).toHaveBeenCalled());
  act(() => useWorkspaces.getState().closeTab("w1", "t1"));
  await act(async () => resolveOpen("s9"));
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s9");
  expect(ipc.sqlExecute).not.toHaveBeenCalled();
  expect(useQueryRuns.getState().runs.t1).toBeUndefined();
});

test("a capped result says it was truncated", async () => {
  await setup("select * from big");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  act(() => {
    emit({
      event: "statementFinished",
      data: { index: 0, outcome: { result: rs(10_000, true), rowsAffected: null, elapsedMs: 9 } },
    });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  expect(screen.getByText("10,000 rows (truncated to first 10,000) · 9 ms")).toBeInTheDocument();
  // Message says so too.
  await userEvent.click(screen.getByRole("tab", { name: strings.query.messageTab }));
  expect(screen.getByText("Statement 1: 10,000 rows returned (truncated to first 10,000) (9 ms)")).toBeInTheDocument();
});

test("a lost connection drops the session and the next Run reconnects", async () => {
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  await setup("select 1");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
  act(() => {
    emit({
      event: "statementFailed",
      data: { index: 0, error: { kind: "connectionLost", message: "connection lost" } },
    });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ sqlSessionId: null });
  expect(useQueryRuns.getState().runs.t1.error).toMatchObject({ kind: "connectionLost" });
  expect(screen.getByText("Connection lost — run again to reconnect")).toBeInTheDocument();

  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s2");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
  expect(vi.mocked(ipc.sqlExecute).mock.calls[1][0]).toBe("s2");
  expect(screen.queryByText("Connection lost — run again to reconnect")).toBeNull();
});

test("a query tab keeps its database: a lost session reopens there after a database switch", async () => {
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  await setup("select 1");
  act(() => useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, database: "app" })) })));
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
  expect(ipc.sqlSessionOpen).toHaveBeenLastCalledWith("w1", "app");
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ sqlSessionId: "s1", database: "app" });
  act(() => {
    emit({ event: "statementFailed", data: { index: 0, error: { kind: "connectionLost", message: "lost" } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  // The workspace moved to another database meanwhile.
  act(() => useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, database: "other" })) })));
  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s2");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
  expect(ipc.sqlSessionOpen).toHaveBeenLastCalledWith("w1", "app");
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ sqlSessionId: "s2", database: "app" });
});

test("tab_keeps_its_database_when_the_workspace_switches", async () => {
  // SQL Server switches database like PostgreSQL: the capability decides, not the dialect.
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  await setup("select 1", "sqlServer");
  act(() => useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, database: "app" })) })));
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
  expect(ipc.sqlSessionOpen).toHaveBeenLastCalledWith("w1", "app");
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ sqlSessionId: "s1", database: "app" });
  act(() => {
    emit({ event: "statementFailed", data: { index: 0, error: { kind: "connectionLost", message: "lost" } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  // The workspace moved to another database meanwhile: the tab reopens on its own.
  act(() => useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, database: "other" })) })));
  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s2");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
  expect(ipc.sqlSessionOpen).toHaveBeenLastCalledWith("w1", "app");
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ sqlSessionId: "s2", database: "app" });
});

test("the reported capabilities decide whether a query tab pins a database, not the dialect", async () => {
  // A PostgreSQL-dialect connection whose backend says it does not switch database.
  const r = await setup("select 1");
  r.unmount();
  const ws = {
    ...useWorkspaces.getState().workspaces[0],
    database: "app",
    capabilities: { ...sqlCapabilities("postgres"), databaseSwitch: false },
  };
  useWorkspaces.setState({ workspaces: [ws] });
  const tab = ws.tabs[0];
  if (tab.kind !== "query") throw new Error("x");
  render(<QueryTab workspace={ws} tab={tab} />);
  await act(async () => {});
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1", null);
});

test("only PostgreSQL query tabs pin a database", async () => {
  await setup("select 1", "mySql");
  act(() => useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, database: "shop" })) })));
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1", null);
});

test("an execute rejected with connectionLost also drops the session", async () => {
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  await setup("select 1");
  vi.mocked(ipc.sqlExecute).mockRejectedValueOnce({ kind: "connectionLost", message: "gone" });
  await runAll();
  expect(await screen.findByText("Connection lost — run again to reconnect")).toBeInTheDocument();
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ sqlSessionId: null });
});

test("other errors keep the session", async () => {
  await setup("select boom");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  act(() => {
    emit({ event: "statementFailed", data: { index: 0, error: { kind: "query", message: "x" } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ sqlSessionId: "s1" });
});

describe("safe mode confirmation", () => {
  const refuse = (indices: string) => {
    vi.mocked(ipc.sqlExecute).mockRejectedValueOnce({ kind: "confirmationRequired", message: indices });
  };

  test("a refused batch opens the dialog listing every statement, flagged ones marked", async () => {
    await setup("select 1; delete from t; select 2");
    refuse("1");
    await runAll();
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent("n · DEV");
    const items = screen.getAllByRole("listitem");
    expect(items).toHaveLength(3);
    expect(items[1]).toHaveAttribute("data-flagged", "true");
    expect(items[0]).not.toHaveAttribute("data-flagged");
    expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();
  });

  test("Run resends exactly the same statements with confirmed: true", async () => {
    await setup("select 1; delete from t; select 2");
    refuse("1");
    await runAll();
    await screen.findByRole("dialog");
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Run" }));
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
    const [first, second] = vi.mocked(ipc.sqlExecute).mock.calls;
    expect(second[1]).toEqual(first[1]);
    expect(first[3] ?? false).toBe(false);
    expect(second[3]).toBe(true);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    act(() => resolveExec());
  });

  test("Cancel runs nothing more and clears the pending run", async () => {
    await setup("delete from t");
    refuse("0");
    await runAll();
    await screen.findByRole("dialog");
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(ipc.sqlExecute).toHaveBeenCalledTimes(1);
    expect(useQueryRuns.getState().runs["t1"]).toBeUndefined();
    expect(screen.getByText(strings.query.empty("Ctrl+Enter"))).toBeInTheDocument();
    expect(screen.getByRole("button", { name: strings.query.runCurrent })).toBeEnabled();
  });

  test("a cancelled confirmation keeps the previous results", async () => {
    await setup("select 1");
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
    act(() => {
      emit({
        event: "statementFinished",
        data: { index: 0, outcome: { result: rs(3), rowsAffected: null, elapsedMs: 1 } },
      });
      emit({ event: "batchFinished", data: { cancelled: false } });
    });
    expect(await screen.findByTestId("grid")).toHaveAttribute("data-rows", "3");
    const before = useQueryRuns.getState().runs["t1"];
    refuse("0");
    await runAll();
    await screen.findByRole("dialog");
    expect(screen.getByTestId("grid")).toHaveAttribute("data-rows", "3");
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByTestId("grid")).toHaveAttribute("data-rows", "3");
    expect(useQueryRuns.getState().runs["t1"]).toEqual(before);
  });

  test("a refusal arriving after the tab was closed leaves no run and no dialog", async () => {
    await setup("delete from t");
    let reject: (e: unknown) => void = () => {};
    vi.mocked(ipc.sqlExecute).mockImplementationOnce(
      () =>
        new Promise<void>((_, rej) => {
          reject = rej;
        }),
    );
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
    act(() => useWorkspaces.getState().closeTab("w1", "t1"));
    await act(async () => reject({ kind: "confirmationRequired", message: "0" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(useQueryRuns.getState().runs["t1"]).toBeUndefined();
  });

  test("the dialog shows the live tag and the enforced mode", async () => {
    // Opened as dev (setup), saved as prod since: protection applies at once.
    useConnections.setState({ items: [{ id: "c1", envTag: "prod", safeMode: null } as ConnectionConfig] });
    await setup("delete from t");
    refuse("0");
    await runAll();
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent("n · PROD");
    expect(dialog).toHaveTextContent("Safe mode: confirm writes");
  });

  test("with Auto LIMIT on, the dialog shows the SQL as it will run and Run resends exactly that", async () => {
    autoLimitSettings(true, 50);
    await setup("select * from t; delete from t");
    refuse("1");
    await runAll();
    const dialog = await screen.findByRole("dialog");
    const items = within(dialog).getAllByRole("listitem");
    expect(items[0]).toHaveTextContent("select * from t LIMIT 50");
    expect(items[1]).toHaveTextContent("delete from t");
    const sent = vi.mocked(ipc.sqlExecute).mock.calls[0][1];
    expect(sent).toEqual(["select * from t LIMIT 50", "delete from t"]);

    // A settings change while the dialog is open does not alter what was shown.
    act(() => autoLimitSettings(true, 7));
    await userEvent.click(within(dialog).getByRole("button", { name: "Run" }));
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
    const second = vi.mocked(ipc.sqlExecute).mock.calls[1];
    expect(second[1]).toEqual(sent);
    expect(second[3]).toBe(true);
    act(() => resolveExec());
  });

  test("an unparsable refusal flags every statement", async () => {
    await setup("select 1; select 2");
    refuse("???");
    await runAll();
    await screen.findByRole("dialog");
    expect(screen.getAllByRole("listitem").every((i) => i.getAttribute("data-flagged") === "true")).toBe(true);
  });
});

test("the tab loads the completion catalog of the current schema", async () => {
  await setup("select 1");
  expect(ipc.catalogGet).toHaveBeenCalledWith("w1", "public", false);
});

const autoLimitSettings = (autoLimitDefault: boolean, autoLimitValue = 1000) =>
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, autoLimitDefault, autoLimitValue } });

test("the row limit (Auto LIMIT) rewrites the SELECTs sent by Run", async () => {
  await setup("select * from t; update t set a = 1");
  expectLimit(null);
  await pickLimit(1000);
  expectLimit(1000);
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["select * from t LIMIT 1000", "update t set a = 1"]);
  act(() => emit({ event: "batchFinished", data: { cancelled: false } }));

  // No limit again: statements go as typed.
  await pickLimit(null);
  expectLimit(null);
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
  expect(vi.mocked(ipc.sqlExecute).mock.calls[1][1]).toEqual(["select * from t", "update t set a = 1"]);
});

test("default on: a new query tab runs with LIMIT <value>", async () => {
  autoLimitSettings(true);
  await setup("select * from t");
  expectLimit(1000);
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["select * from t LIMIT 1000"]);
});

test("the configured value is the one sent and the one the button, menu and hint name", async () => {
  autoLimitSettings(true, 50);
  await setup("select * from t");
  expectLimit(50);
  expect(limitButton()).toHaveTextContent(strings.query.limitRows(50));
  expect(limitButton()).toHaveAttribute("data-tooltip", strings.query.autoLimitHint(50));
  await userEvent.click(limitButton());
  expect(screen.getByRole("menuitemradio", { name: strings.query.limitRows(50) })).toHaveAttribute("aria-checked", "true");
  expect(screen.getByRole("menuitemradio", { name: strings.query.noLimit })).toHaveAttribute("aria-checked", "false");
  await userEvent.keyboard("{Escape}");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["select * from t LIMIT 50"]);
});

test("limit_presets: the menu offers No limit, 100, 500, 1000 and the settings' value, per tab (#156)", async () => {
  autoLimitSettings(true, 250);
  await setup("select * from t");
  await userEvent.click(limitButton());
  const items = screen.getAllByRole("menuitemradio");
  expect(items.map((i) => i.textContent)).toEqual([
    strings.query.noLimit,
    ...[100, 250, 500, 1000].map((n) => strings.query.limitRows(n)),
  ]);
  expect(screen.getByRole("menuitemradio", { name: strings.query.limitRows(250) })).toHaveAttribute("aria-checked", "true");
  await userEvent.click(screen.getByRole("menuitemradio", { name: strings.query.limitRows(500) }));
  expectLimit(500);
  expect(limitButton()).toHaveAttribute("data-tooltip", strings.query.autoLimitHint(500));
  // The pick holds for this tab, whatever the settings do next.
  act(() => autoLimitSettings(false));
  expectLimit(500);
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["select * from t LIMIT 500"]);
});

test("default off: no LIMIT", async () => {
  autoLimitSettings(false, 50);
  await setup("select * from t");
  expectLimit(null);
  expect(limitButton()).toHaveTextContent(strings.query.noLimit);
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["select * from t"]);
});

test("a tab set to No limit by hand stays so when the default changes", async () => {
  autoLimitSettings(true);
  await setup("select * from t");
  await pickLimit(null);
  expectLimit(null);
  act(() => autoLimitSettings(false));
  act(() => autoLimitSettings(true));
  expectLimit(null);
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["select * from t"]);
});

test("a tab not set by hand follows the default as it changes", async () => {
  await setup("select * from t");
  expectLimit(null);
  act(() => autoLimitSettings(true));
  expectLimit(1000);
});

test("the row limit is remembered per tab, in memory only", async () => {
  const { unmount } = await setup("select 1");
  await pickLimit(1000);
  unmount();
  const ws = useWorkspaces.getState().workspaces[0];
  const tab = ws.tabs[0];
  if (tab.kind !== "query") throw new Error("x");
  render(<QueryTab workspace={ws} tab={tab} />);
  await act(async () => {});
  expectLimit(1000);
  expect(Object.keys(tab)).not.toContain("autoLimit"); // not part of the session snapshot
});

const editorView = () => {
  const content = document.querySelector(".cm-content");
  const view = content && EditorView.findFromDOM(content as HTMLElement);
  if (!view) throw new Error("no editor");
  return view;
};
const press = (view: EditorView, init: KeyboardEventInit & { keyCode: number }) =>
  act(() => {
    fireEvent.keyDown(view.contentDOM, init);
  });

test("Mod+I (Beautify) formats the selection in one undoable transaction", async () => {
  editorMode.real = true;
  const sql = "select a,b from t; select c from u";
  await setup(sql);
  const view = editorView();
  act(() => view.dispatch({ selection: { anchor: 0, head: "select a,b from t".length } }));
  press(view, { key: "i", code: "KeyI", keyCode: 73, ctrlKey: true });
  await waitFor(() => expect(view.state.doc.toString()).toBe("SELECT\n  a,\n  b\nFROM\n  t; select c from u"));
  expect(view.state.selection.main).toMatchObject({ from: 0, to: "SELECT\n  a,\n  b\nFROM\n  t".length });

  // The text reaches the tab (it is what Run sends).
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["SELECT\n  a,\n  b\nFROM\n  t", "select c from u"]);

  act(() => {
    undo(view);
  });
  expect(view.state.doc.toString()).toBe(sql);
});

test("the format command formats the whole text, and a parse error leaves it untouched", async () => {
  editorMode.real = true;
  await setup("select `x` from t where a = 1", "mySql");
  const view = editorView();
  act(() => {
    expect(runEditorCommand("t1", "format")).toBe(true);
  });
  await waitFor(() =>
    expect(view.state.doc.toString()).toBe("SELECT\n  `x`\nFROM\n  t\nWHERE\n  a = 1"),
  );

  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: "select (1" } }));
  act(() => {
    runEditorCommand("t1", "format");
  });
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(strings.query.formatFailed));
  expect(view.state.doc.toString()).toBe("select (1");
});

test("the tab's notice is a live region already there, empty, before its first message (#42)", async () => {
  editorMode.real = true;
  await setup("select (1");
  const region = screen.getByRole("status");
  expect(region).toBeEmptyDOMElement();
  act(() => {
    runEditorCommand("t1", "format");
  });
  await waitFor(() => expect(region).toHaveTextContent(strings.query.formatFailed));
  expect(screen.getByRole("status")).toBe(region);
});

test("the format command formats T-SQL in the real editor (brackets, N'…', TOP)", async () => {
  editorMode.real = true;
  await setup("select top 5 [my col], N'it''s' from [dbo].[t] where a = 1", "sqlServer");
  const view = editorView();
  act(() => {
    expect(runEditorCommand("t1", "format")).toBe(true);
  });
  // sql-formatter's "transactsql": the brackets and the N prefix are kept as they are.
  await waitFor(() =>
    expect(view.state.doc.toString()).toBe(
      "SELECT\n  TOP 5 [my col],\n  N'it''s'\nFROM\n  [dbo].[t]\nWHERE\n  a = 1",
    ),
  );
});

test("formatting is refused for MySQL text with DELIMITER lines (sql-formatter would break them)", async () => {
  editorMode.real = true;
  const sql = "DELIMITER //\ncreate procedure p() begin select 1; end//\nDELIMITER ;\nselect a,b from t";
  await setup(sql, "mySql");
  const view = editorView();
  act(() => {
    runEditorCommand("t1", "format");
  });
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(strings.query.formatDelimiter));
  expect(view.state.doc.toString()).toBe(sql);
  // A selection inside the `//` region is refused too, even without the DELIMITER line.
  act(() => view.dispatch({ selection: { anchor: 13, head: 13 + "create procedure p()".length } }));
  act(() => {
    runEditorCommand("t1", "format");
  });
  await act(async () => {});
  expect(view.state.doc.toString()).toBe(sql);
  // Indented DELIMITER line in a selection.
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: "select 1;\n  delimiter $$\nselect 2$$" } }));
  act(() => view.dispatch({ selection: { anchor: 0, head: view.state.doc.length } }));
  act(() => {
    runEditorCommand("t1", "format");
  });
  await act(async () => {});
  expect(view.state.doc.toString()).toBe("select 1;\n  delimiter $$\nselect 2$$");
});

test("PostgreSQL text with a DELIMITER word still formats", async () => {
  editorMode.real = true;
  await setup("select delimiter from t", "postgres");
  const view = editorView();
  act(() => {
    runEditorCommand("t1", "format");
  });
  await waitFor(() => expect(view.state.doc.toString()).toBe("SELECT\n  delimiter\nFROM\n  t"));
});

test("Mod+/ toggles a line comment with a space after --", async () => {
  editorMode.real = true;
  await setup("select 1", "mySql");
  const view = editorView();
  press(view, { key: "/", code: "Slash", keyCode: 191, ctrlKey: true });
  expect(view.state.doc.toString()).toBe("-- select 1");
  press(view, { key: "/", code: "Slash", keyCode: 191, ctrlKey: true });
  expect(view.state.doc.toString()).toBe("select 1");
});

test("an insert request from the sidebar goes in at the cursor, one undo step (real editor)", async () => {
  editorMode.real = true;
  await setup("select 1;\n");
  const view = editorView();
  act(() => view.dispatch({ selection: { anchor: 10 } }));
  act(() => useChrome.getState().requestInsert("t1", "select 42"));
  await waitFor(() => expect(view.state.doc.toString()).toBe("select 1;\nselect 42"));
  expect(useChrome.getState().editorInserts.t1).toBeUndefined();
  act(() => {
    undo(view);
  });
  expect(view.state.doc.toString()).toBe("select 1;\n");
});

test("a run request runs the whole tab once, even when it was made before the tab mounted", async () => {
  useChrome.getState().requestRun("t1");
  const r = await setup("select 1; select 2");
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["select 1", "select 2"]);
  expect(useChrome.getState().runRequests.t1).toBeUndefined();
  // Back to the tab later: nothing runs again.
  r.unmount();
  await setup("select 1; select 2");
  await act(async () => {});
  expect(ipc.sqlExecute).toHaveBeenCalledTimes(1);
});

test("a finished run tells the sidebar's History of its connection to reload", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  onTestFinished(() => {
    vi.useRealTimers();
  });
  await setup("select 1");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  act(() => {
    emit({ event: "batchFinished", data: { cancelled: false } });
    resolveExec();
  });
  await waitFor(() => expect(useChrome.getState().historyBumps.c1).toBe(1));
  await act(() => vi.advanceTimersByTimeAsync(600));
  expect(useChrome.getState().historyBumps.c1).toBe(2);
});

test("a run with a DELIMITER block sends the procedure whole, without the DELIMITER lines", async () => {
  await setup("DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END //\nDELIMITER ;\nCALL p();", "mySql");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual([
    "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
    "CALL p()",
  ]);
});

test("the Save button names the effective shortcut; History and Saved queries left for the sidebar", async () => {
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "query.save": "Mod+Shift+S" } },
  });
  onTestFinished(() => useSettings.setState({ settings: DEFAULT_SETTINGS }));
  await setup();
  const save = screen.getByRole("button", { name: strings.savedQueries.save });
  expect(save).toHaveAttribute("data-tooltip", strings.savedQueries.saveHint);
  expect(save).toHaveAttribute("data-tooltip-key", "Ctrl+Shift+S");
  expect(screen.queryByRole("complementary", { name: strings.history.label })).toBeNull();
  expect(screen.queryByRole("region", { name: strings.savedQueries.label })).toBeNull();
});

test("Ctrl+[ / Ctrl+] in the editor are left to the tab shortcuts: they do not indent", async () => {
  editorMode.real = true;
  await setup("select 1");
  const view = editorView();
  press(view, { key: "]", code: "BracketRight", keyCode: 221, ctrlKey: true });
  expect(view.state.doc.toString()).toBe("select 1");
  act(() => view.dispatch({ changes: { from: 0, insert: "  " } }));
  press(view, { key: "[", code: "BracketLeft", keyCode: 219, ctrlKey: true });
  expect(view.state.doc.toString()).toBe("  select 1");
});

test("Ctrl+Shift+K in the editor is left to the connection list: it does not delete the line (#88)", async () => {
  editorMode.real = true;
  await setup("select 1\nselect 2");
  const view = editorView();
  press(view, { key: "K", code: "KeyK", keyCode: 75, ctrlKey: true, shiftKey: true });
  expect(view.state.doc.toString()).toBe("select 1\nselect 2");
});

test("a linked saved query names itself for assistive tech too, not only in its tooltip (review #109)", async () => {
  await setup("select 1", "postgres", { savedName: "report", savedSql: "select 1" });
  const described = screen.getByText(strings.savedQueries.linked("report"));
  expect(described).toHaveClass("sr-only");
  expect(described.parentElement).toHaveAttribute("data-tooltip", strings.savedQueries.linked("report"));
});

test("toolbar_actions_and_shortcuts: limit, Beautify and Run Current ⌄ act and name their keys", async () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  editorMode.real = true;
  await setup("select a,b from t; select 2");
  const toolbar = screen.getByRole("toolbar", { name: strings.query.toolbarLabel });

  // Beautify: the editor's format (Ctrl+I), whole text with no selection.
  const beautify = within(toolbar).getByRole("button", { name: strings.query.beautify });
  expect(beautify).toHaveAttribute("data-tooltip", strings.query.beautifyHint);
  expect(beautify).toHaveAttribute("data-tooltip-key", "Ctrl+I");
  expect(beautify).toHaveAttribute("aria-keyshortcuts", "Control+I");
  await userEvent.click(beautify);
  const view = editorView();
  await waitFor(() => expect(view.state.doc.toString()).toBe("SELECT\n  a,\n  b\nFROM\n  t;\n\nSELECT\n  2"));

  // Run Current: the statement under the cursor (Ctrl+Enter).
  act(() => view.dispatch({ selection: { anchor: view.state.doc.length } }));
  const runCurrent = within(toolbar).getByRole("button", { name: strings.query.runCurrent });
  expect(runCurrent).toHaveAttribute("data-tooltip", strings.query.runCurrentHint);
  expect(runCurrent).toHaveAttribute("data-tooltip-key", "Ctrl+Enter");
  expect(runCurrent).toHaveAttribute("aria-keyshortcuts", "Control+Enter");
  await userEvent.click(runCurrent);
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["SELECT\n  2"]);
  // While it runs: Run Current is disabled and Cancel is offered; the focus went to the
  // editor (not to <body> with the disabled button).
  expect(runCurrent).toBeDisabled();
  expect(view.hasFocus).toBe(true);
  expect(within(toolbar).getByRole("button", { name: strings.query.cancel })).toBeInTheDocument();
  act(() => emit({ event: "batchFinished", data: { cancelled: false } }));
  expect(runCurrent).toBeEnabled();

  // The ⌄ menu: Run Current and Run All with their keys, as a menu button.
  const more = within(toolbar).getByRole("button", { name: strings.query.runMenu });
  expect(more).toHaveAttribute("aria-haspopup", "menu");
  expect(more).toHaveAttribute("aria-expanded", "false");
  await userEvent.click(more);
  expect(more).toHaveAttribute("aria-expanded", "true");
  const menu = screen.getByRole("menu", { name: strings.query.runMenuLabel });
  const items = within(menu).getAllByRole("menuitem");
  expect(items.map((i) => i.getAttribute("aria-label"))).toEqual([strings.query.runCurrent, strings.query.runAll]);
  expect(items.map((i) => i.getAttribute("aria-keyshortcuts"))).toEqual(["Control+Enter", "Control+Shift+Enter"]);
  expect(items[1]).toHaveTextContent("Ctrl+Shift+Enter");
  await userEvent.click(items[1]);
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
  expect(more).toBeDisabled();
  expect(view.hasFocus).toBe(true);
  expect(vi.mocked(ipc.sqlExecute).mock.calls[1][1]).toEqual(["SELECT\n  a,\n  b\nFROM\n  t", "SELECT\n  2"]);
  act(() => emit({ event: "batchFinished", data: { cancelled: false } }));

  // The limit menu button.
  expect(limitButton()).toHaveAttribute("aria-haspopup", "menu");
  await pickLimit(1000);
  expectLimit(1000);

  // The keys follow the keymap: a custom Run combination is the one shown.
  await act(async () =>
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "editor.run": "Alt+Enter", "editor.format": "Mod+Shift+B" } } }),
  );
  expect(runCurrent).toHaveAttribute("data-tooltip-key", "Alt+Enter");
  expect(beautify).toHaveAttribute("data-tooltip-key", "Ctrl+Shift+B");

  // Left / Right move along the toolbar.
  limitButton().focus();
  await userEvent.keyboard("{ArrowRight}");
  expect(beautify).toHaveFocus();
  await userEvent.keyboard("{ArrowLeft}");
  expect(limitButton()).toHaveFocus();
});

test("the toolbar is 36 px high at least, under the tab (it wraps taller only in a pane too narrow for one row, #899)", async () => {
  await setup("select 1");
  expect(screen.getByRole("toolbar", { name: strings.query.toolbarLabel })).toHaveClass("min-h-9");
});

test("results_tabs_data_message: Data for rows, Message for statements without rows, errors and cancels", async () => {
  await setup("select 1; update t set a = 1; select 2");
  const tab = (name: string) => screen.getByRole("tab", { name });
  const selected = () => screen.getAllByRole("tab").find((t) => t.getAttribute("aria-selected") === "true" && ["Data", "Message"].includes(t.textContent ?? ""))?.textContent;
  // Before any run: the hint, no tabs.
  expect(screen.queryByRole("tablist", { name: strings.query.resultsLabel })).toBeNull();

  // Rows: Data, with one tab per result set when there are several.
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
  expect(screen.getByRole("tablist", { name: strings.query.resultsLabel })).toBeInTheDocument();
  expect(selected()).toBe(strings.query.messageTab); // running, nothing yet
  expect(screen.getByText(strings.query.running)).toBeInTheDocument();
  act(() => {
    emit({ event: "statementFinished", data: { index: 0, outcome: { result: rs(2), rowsAffected: null, elapsedMs: 3 } } });
    emit({ event: "statementFinished", data: { index: 1, outcome: { result: null, rowsAffected: 4, elapsedMs: 1 } } });
    emit({ event: "statementFinished", data: { index: 2, outcome: { result: rs(5), rowsAffected: null, elapsedMs: 2 } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  expect(selected()).toBe(strings.query.dataTab);
  expect(tab(strings.query.dataTab)).toHaveAttribute("aria-controls", screen.getAllByRole("tabpanel")[0].id);
  expect(screen.getByRole("tablist", { name: strings.query.resultSetsLabel })).toBeInTheDocument();
  expect(screen.getByTestId("grid")).toHaveAttribute("data-rows", "2");
  await userEvent.click(tab(strings.query.resultTab(2)));
  expect(screen.getByTestId("grid")).toHaveAttribute("data-rows", "5");
  // The grid is the panel of the selected Result N tab (with its copy notice and menu).
  const setPanel = screen.getByTestId("grid").closest('[role="tabpanel"]') as HTMLElement;
  expect(setPanel).toHaveAttribute("role", "tabpanel");
  expect(setPanel).toHaveAccessibleName(strings.query.resultTab(2));
  expect(tab(strings.query.resultTab(2))).toHaveAttribute("aria-controls", setPanel.id);

  // Message lists every statement.
  await userEvent.click(tab(strings.query.messageTab));
  expect(screen.queryByTestId("grid")).toBeNull();
  expect(screen.getByText(strings.query.statementRows(1, 2, 3))).toBeInTheDocument();
  expect(screen.getByText(strings.query.rowsAffected(2, 4, 1))).toBeInTheDocument();
  expect(screen.getByText(strings.query.statementRows(3, 5, 2))).toBeInTheDocument();
  // Arrow keys move between Data and Message.
  await userEvent.keyboard("{ArrowLeft}");
  expect(tab(strings.query.dataTab)).toHaveFocus();
  expect(selected()).toBe(strings.query.dataTab);

  // A new run follows its own outcome again: statements without rows → Message.
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
  act(() => {
    emit({ event: "statementFinished", data: { index: 0, outcome: { result: null, rowsAffected: 1, elapsedMs: 1 } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  expect(selected()).toBe(strings.query.messageTab);
  expect(screen.getByText(strings.query.rowsAffected(1, 1, 1))).toBeInTheDocument();
  // Data says there is nothing to show.
  await userEvent.click(tab(strings.query.dataTab));
  expect(screen.getByText(strings.query.noData)).toBeInTheDocument();

  // Rows then an error: Message, so the error is seen.
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(3));
  act(() => {
    emit({ event: "statementFinished", data: { index: 0, outcome: { result: rs(1), rowsAffected: null, elapsedMs: 1 } } });
    emit({ event: "statementFailed", data: { index: 1, error: { kind: "query", message: "boom" } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  expect(selected()).toBe(strings.query.messageTab);
  expect(screen.getByRole("alert")).toHaveTextContent("Statement 2: boom");

  // Cancelled: Message says so.
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(4));
  act(() => {
    emit({ event: "statementFinished", data: { index: 0, outcome: { result: rs(1), rowsAffected: null, elapsedMs: 1 } } });
    emit({ event: "batchFinished", data: { cancelled: true } });
  });
  expect(selected()).toBe(strings.query.messageTab);
  expect(screen.getByText(strings.query.cancelled)).toBeInTheDocument();
});

test("a tab chosen by hand stays chosen while the run goes on", async () => {
  await setup("select 1; select 2");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  act(() => emit({ event: "statementFinished", data: { index: 0, outcome: { result: rs(1), rowsAffected: null, elapsedMs: 1 } } }));
  expect(screen.getByRole("tab", { name: strings.query.dataTab })).toHaveAttribute("aria-selected", "true");
  await userEvent.click(screen.getByRole("tab", { name: strings.query.messageTab }));
  act(() => {
    emit({ event: "statementFinished", data: { index: 1, outcome: { result: rs(2), rowsAffected: null, elapsedMs: 1 } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  expect(screen.getByRole("tab", { name: strings.query.messageTab })).toHaveAttribute("aria-selected", "true");
});

test("message_sql: Message shows each statement's SQL text above what it did, the failed one above its error (#156)", async () => {
  await setup("select 1;\n  update t\n  set a = 1;\nselect boom");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  act(() => {
    emit({ event: "statementFinished", data: { index: 0, outcome: { result: rs(1), rowsAffected: null, elapsedMs: 1 } } });
    emit({ event: "statementFinished", data: { index: 1, outcome: { result: null, rowsAffected: 2, elapsedMs: 1 } } });
    emit({ event: "statementFailed", data: { index: 2, error: { kind: "query", message: "no column boom" } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  const items = within(screen.getByRole("tabpanel")).getAllByRole("listitem");
  expect(items.map((li) => li.querySelector("pre")?.textContent)).toEqual(["select 1", "update t\n  set a = 1", "select boom"]);
  expect(items[0]).toHaveTextContent(strings.query.statementRows(1, 1, 1));
  expect(items[1]).toHaveTextContent(strings.query.rowsAffected(2, 2, 1));
  expect(within(items[2]).getByRole("alert")).toHaveTextContent(strings.query.failed(3, "no column boom"));
});

test("message_sql: a very long statement is shown cut, never the whole text (#156)", async () => {
  const long = `select '${"x".repeat(5000)}'`;
  await setup(long);
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  act(() => {
    emit({ event: "statementFinished", data: { index: 0, outcome: { result: null, rowsAffected: null, elapsedMs: 1 } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  const shown = within(screen.getByRole("tabpanel")).getByRole("listitem").querySelector("pre")?.textContent ?? "";
  expect(shown.length).toBeLessThan(long.length);
  expect(shown).toBe(strings.query.sqlCut(long.slice(0, shown.length - 1)));
});

test("message_error_mark: an error while Data is shown marks the Message tab, until Message has been shown (#156)", async () => {
  await setup("select 1; select boom");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  act(() => emit({ event: "statementFinished", data: { index: 0, outcome: { result: rs(1), rowsAffected: null, elapsedMs: 1 } } }));
  // Data chosen by hand while the run goes on: it stays when the error comes.
  await userEvent.click(screen.getByRole("tab", { name: strings.query.dataTab }));
  const message = () => screen.getByRole("tab", { name: new RegExp(`^${strings.query.messageTab}`) });
  expect(message()).toHaveAccessibleName(strings.query.messageTab);
  act(() => {
    emit({ event: "statementFailed", data: { index: 1, error: { kind: "query", message: "boom" } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
  });
  expect(screen.getByRole("tab", { name: strings.query.dataTab })).toHaveAttribute("aria-selected", "true");
  expect(message()).toHaveAccessibleName(strings.query.messageTabError);
  expect(message().querySelector("svg")).toHaveClass("text-danger-text");
  // Shown: the error is in view, no mark.
  await userEvent.click(message());
  expect(message()).toHaveAccessibleName(strings.query.messageTab);
  expect(message().querySelector("svg")).toBeNull();
  // Back on Data: the error has been seen, no mark again.
  await userEvent.click(screen.getByRole("tab", { name: strings.query.dataTab }));
  expect(message()).toHaveAccessibleName(strings.query.messageTab);
  expect(message().querySelector("svg")).toBeNull();
});

describe("row details of the results (#115)", () => {
  const two: ExecEvent[] = [
    {
      event: "statementFinished",
      data: {
        index: 0,
        outcome: {
          result: {
            columns: [
              { name: "id", typeName: "int4" },
              { name: "doc", typeName: "jsonb" },
              { name: "note", typeName: "text" },
            ],
            rows: [
              [{ t: "int", v: 1 }, { t: "json", v: '{"a":1}' }, { t: "null" }],
              [{ t: "int", v: 2 }, { t: "json", v: "[]" }, { t: "text", v: "second" }],
            ],
            truncated: false,
          },
          rowsAffected: null,
          elapsedMs: 1,
        },
      },
    },
    {
      event: "statementFinished",
      data: {
        index: 1,
        outcome: {
          result: { columns: [{ name: "label", typeName: "text" }], rows: [[{ t: "text", v: "other set" }]], truncated: false },
          rowsAffected: null,
          elapsedMs: 1,
        },
      },
    },
    { event: "batchFinished", data: { cancelled: false } },
  ];
  const panel = () => screen.queryByRole("complementary", { name: strings.grid.rowDetails });
  const field = (name: string) => within(panel()!).getByLabelText(name) as HTMLTextAreaElement;
  const empty = () => within(panel()!).queryByText(strings.grid.rowDetailsEmpty);
  const run = async (events: ExecEvent[], calls: number) => {
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(calls));
    act(() => events.forEach((e) => emit(e)));
  };

  test("sql_row_details: the results grid toggles the panel, which shows the selected row read-only and follows Result N", async () => {
    await setup("select 1; select 2");
    await run(two, 1);
    expect(panel()).toBeNull();
    // Space / Ctrl+Space in the results grid (its own keydown, see DataGrid).
    act(() => grid!.onToggleDetails!());
    expect(useChrome.getState().rowDetailsOpen).toBe(true);
    expect(empty()).toBeInTheDocument();

    act(() => grid!.onSelectRow!(1));
    expect(field("id").value).toBe("2");
    expect(field("note").value).toBe("second");
    expect(field("doc").value).toBe("[]");
    for (const box of within(panel()!).getAllByRole("textbox")) expect(box).toHaveAttribute("readonly");
    act(() => grid!.onSelectRow!(0));
    // JSON indented, NULL as in the grid.
    expect(field("doc").value).toBe('{\n  "a": 1\n}');
    expect(field("note")).toHaveAttribute("placeholder", strings.grid.nullText);

    // Another result set: its own selection (none yet), then its row.
    await userEvent.click(screen.getByRole("tab", { name: strings.query.resultTab(2) }));
    expect(empty()).toBeInTheDocument();
    act(() => grid!.onSelectRow!(0));
    expect(field("label").value).toBe("other set");
    await userEvent.click(screen.getByRole("tab", { name: strings.query.resultTab(1) }));
    expect(empty()).toBeInTheDocument();

    // The Message view shows no row.
    await userEvent.click(screen.getByRole("tab", { name: strings.query.messageTab }));
    expect(empty()).toBeInTheDocument();
    await userEvent.click(screen.getByRole("tab", { name: strings.query.dataTab }));

    // The grid toggles it off again.
    act(() => grid!.onToggleDetails!());
    expect(panel()).toBeNull();
    expect(useChrome.getState().rowDetailsOpen).toBe(false);
  });

  test("Escape in the panel hands the focus back to the results grid; × closes it", async () => {
    await setup("select 1; select 2");
    await run(two, 1);
    act(() => useChrome.getState().setRowDetails(true));
    act(() => grid!.onSelectRow!(0));
    const before = grid!.focusRequest ?? 0;
    field("note").focus();
    await userEvent.keyboard("{Escape}");
    expect(grid!.focusRequest).toBe(before + 1);
    await userEvent.click(within(panel()!).getByRole("button", { name: strings.grid.rowDetailsClose }));
    expect(panel()).toBeNull();
    expect(useChrome.getState().rowDetailsOpen).toBe(false);
  });

  test("shown while results come (a run, empty), hidden without result sets: the switch stays on", async () => {
    await setup("select 1; select 2");
    act(() => useChrome.getState().setRowDetails(true));
    // No run yet: nothing to show.
    expect(panel()).toBeNull();
    await run(two, 1);
    expect(empty()).toBeInTheDocument();
    // A new run: empty while it runs.
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
    expect(empty()).toBeInTheDocument();
    // Statements without rows: no result set, no panel; the switch is still on.
    act(() => {
      emit({ event: "statementFinished", data: { index: 0, outcome: { result: null, rowsAffected: 3, elapsedMs: 1 } } });
      emit({ event: "batchFinished", data: { cancelled: false } });
    });
    expect(panel()).toBeNull();
    expect(useChrome.getState().rowDetailsOpen).toBe(true);
  });
});

describe("schema changes refresh the sidebar (#40)", () => {
  const finished = (index: number) =>
    emit({ event: "statementFinished", data: { index, outcome: { result: null, rowsAffected: 0, elapsedMs: 1 } } });

  test("a batch with a successful CREATE reloads the sidebar and rebuilds the catalog, once at its end", async () => {
    useChrome.setState({ reloads: {} });
    await setup("create function f() returns int as $$ select 1 $$ language sql; select 1");
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
    act(() => finished(0));
    expect(useChrome.getState().reloads.w1).toBeUndefined();
    act(() => {
      emit({ event: "statementFinished", data: { index: 1, outcome: { result: rs(1), rowsAffected: null, elapsedMs: 1 } } });
      emit({ event: "batchFinished", data: { cancelled: false } });
      resolveExec();
    });
    expect(useChrome.getState().reloads.w1).toBe(1);
    expect(ipc.catalogGet).toHaveBeenLastCalledWith("w1", "public", true);
  });

  test("also when the tab is no longer shown when the batch ends", async () => {
    useChrome.setState({ reloads: {} });
    const { unmount } = await setup("drop table t");
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
    unmount();
    act(() => {
      finished(0);
      emit({ event: "batchFinished", data: { cancelled: false } });
      resolveExec();
    });
    expect(useChrome.getState().reloads.w1).toBe(1);
  });

  test("a failed CREATE or a batch of queries does not", async () => {
    useChrome.setState({ reloads: {} });
    await setup("create table t (id int); select 1");
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
    act(() => {
      emit({ event: "statementFailed", data: { index: 0, error: { kind: "query", message: "exists" } } });
      emit({ event: "batchFinished", data: { cancelled: false } });
      resolveExec();
    });
    expect(useChrome.getState().reloads.w1).toBeUndefined();
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
    act(() => {
      emit({ event: "statementFinished", data: { index: 1, outcome: { result: rs(1), rowsAffected: null, elapsedMs: 1 } } });
      emit({ event: "batchFinished", data: { cancelled: false } });
      resolveExec();
    });
    expect(useChrome.getState().reloads.w1).toBeUndefined();
  });
});

test("a tab the user just opened takes the focus even when another element holds it (#39)", async () => {
  editorMode.real = true;
  const opener = document.createElement("button");
  document.body.append(opener);
  opener.focus();
  useWorkspaces.setState({ focusTabId: "t1" });
  await setup("");
  expect(editorView().hasFocus).toBe(true);
  expect(useWorkspaces.getState().focusTabId).toBeNull();
  opener.remove();
});

test("a restored tab does not steal the focus from another element (#39)", async () => {
  editorMode.real = true;
  const other = document.createElement("button");
  document.body.append(other);
  other.focus();
  await setup("");
  expect(document.activeElement).toBe(other);
  other.remove();
});

test("a dialog that holds the focus keeps it; the focus request is still cleared (#39)", async () => {
  editorMode.real = true;
  const dialog = document.createElement("div");
  dialog.setAttribute("role", "dialog");
  const field = document.createElement("input");
  dialog.append(field);
  document.body.append(dialog);
  field.focus();
  useWorkspaces.setState({ focusTabId: "t1" });
  await setup("");
  expect(document.activeElement).toBe(field);
  expect(useWorkspaces.getState().focusTabId).toBeNull();
  dialog.remove();
});

describe("SQL Server: GO batches, T-SQL statements and the automatic TOP", () => {
  const sent = (call = 0) => vi.mocked(ipc.sqlExecute).mock.calls[call][1];
  const ctrlEnter = { key: "Enter", code: "Enter", keyCode: 13, ctrlKey: true };

  test("run_all_sends_batches_on_sql_server", async () => {
    await setup("DECLARE @x int = 1; SELECT @x;\nGO\nselect 1 drop table t\ngo 2 -- twice\n-- nothing here\nGO", "sqlServer");
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
    // One element per batch, whole: the variable and its SELECT travel together, and the
    // backend classifies `select 1 drop table t` as the one text it is.
    expect(sent()).toEqual(["DECLARE @x int = 1; SELECT @x;", "select 1 drop table t", "select 1 drop table t"]);
  });

  test("run_current_statement_sends_one_statement", async () => {
    editorMode.real = true;
    const sql = "DECLARE @x int = 1; SELECT @x;\nGO\nBEGIN TRY\n  SELECT 1;\n  SELECT 2;\nEND TRY\nBEGIN CATCH\n  THROW;\nEND CATCH;\nselect [a;b] from t";
    await setup(sql, "sqlServer");
    const view = editorView();
    // The cursor in `SELECT @x`: that statement alone, cut at its `;`.
    act(() => view.dispatch({ selection: { anchor: sql.indexOf("SELECT @x") + 3 } }));
    press(view, ctrlEnter);
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
    expect(sent(0)).toEqual(["SELECT @x"]);
    act(() => emit({ event: "batchFinished", data: { cancelled: false } }));
    // The cursor inside the TRY block: the whole TRY / CATCH statement, `;` included.
    act(() => view.dispatch({ selection: { anchor: sql.indexOf("SELECT 2") } }));
    press(view, ctrlEnter);
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
    expect(sent(1)).toEqual(["BEGIN TRY\n  SELECT 1;\n  SELECT 2;\nEND TRY\nBEGIN CATCH\n  THROW;\nEND CATCH"]);
    act(() => emit({ event: "batchFinished", data: { cancelled: false } }));
    // A `;` in a bracketed name ends nothing.
    act(() => view.dispatch({ selection: { anchor: sql.length } }));
    press(view, ctrlEnter);
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(3));
    expect(sent(2)).toEqual(["select [a;b] from t"]);
  });

  test("Run Selection sends the batches of the selection", async () => {
    editorMode.real = true;
    const sql = "select 0;\nDECLARE @x int = 1; SELECT @x;\nGO\nselect 2;\nselect 3";
    await setup(sql, "sqlServer");
    const view = editorView();
    act(() => view.dispatch({ selection: { anchor: sql.indexOf("DECLARE"), head: sql.indexOf("select 3") } }));
    press(view, ctrlEnter);
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
    expect(sent()).toEqual(["DECLARE @x int = 1; SELECT @x;", "select 2;"]);
  });

  test("a GO count over 1000 runs nothing and says why", async () => {
    await setup("select 1\nGO 1001\nselect 2", "sqlServer");
    await runAll();
    // The results panel has status regions of its own: this one is the toolbar's span.
    const toolbarStatus = () => screen.getAllByRole("status").find((el) => el.tagName === "SPAN");
    expect(toolbarStatus()).toHaveTextContent(strings.sqlServer.editor.goCountTooLarge);
    expect(ipc.sqlExecute).not.toHaveBeenCalled();
    expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
    await userEvent.clear(screen.getByLabelText("SQL editor"));
    await userEvent.type(screen.getByLabelText("SQL editor"), "select 1");
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
    expect(sent()).toEqual(["select 1"]);
    expect(toolbarStatus()).toBeEmptyDOMElement();
  });

  test("the automatic TOP goes on a batch that is one SELECT, and the confirmation shows the text that runs", async () => {
    autoLimitSettings(true, 300);
    await setup("select a from [dbo].[t]\nGO\nselect a from t delete from t\nGO\nselect distinct a from t;", "sqlServer");
    expect(limitButton()).toHaveAttribute("data-tooltip", strings.sqlServer.editor.autoTopHint(300));
    vi.mocked(ipc.sqlExecute).mockRejectedValueOnce({ kind: "confirmationRequired", message: "1" });
    await runAll();
    const texts = ["select TOP (300) a from [dbo].[t]", "select a from t delete from t", "select distinct TOP (300) a from t;"];
    const dialog = await screen.findByRole("dialog");
    const items = within(dialog).getAllByRole("listitem");
    expect(items.map((li) => li.textContent)).toEqual(texts.map((t) => expect.stringContaining(t)));
    expect(items[1]).toHaveAttribute("data-flagged", "true");
    await userEvent.click(within(dialog).getByRole("button", { name: "Run" }));
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
    expect(sent(0)).toEqual(texts);
    expect(sent(1)).toEqual(texts);
    expect(vi.mocked(ipc.sqlExecute).mock.calls[1][3]).toBe(true);
    act(() => resolveExec());
  });

  test("No limit: the batches go as they are written", async () => {
    autoLimitSettings(false, 300);
    await setup("select a from t", "sqlServer");
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
    expect(sent()).toEqual(["select a from t"]);
  });

  test("the other dialects still send statements, and know no GO line", async () => {
    await setup("DECLARE @x int = 1; SELECT @x;\nGO\nselect 2", "mySql");
    await runAll();
    await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
    expect(sent()).toEqual(["DECLARE @x int = 1", "SELECT @x", "GO\nselect 2"]);
  });
});

// ---- Export of a result (import / export plan, Task 11) ----

test("export_result_skips_auto_limit: the result bar's Export… opens the window on the statement as written", async () => {
  autoLimitSettings(true, 50);
  useTransfers.setState({ dialog: null });
  await setup("update t set a = 1; select * from t");
  await runAll();
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalled());
  expect(vi.mocked(ipc.sqlExecute).mock.calls[0][1]).toEqual(["update t set a = 1", "select * from t LIMIT 50"]);
  expect(useQueryRuns.getState().runs.t1.written).toEqual(["update t set a = 1", "select * from t"]);
  act(() => {
    emit({ event: "statementFinished", data: { index: 0, outcome: { result: null, rowsAffected: 2, elapsedMs: 1 } } });
    emit({ event: "statementFinished", data: { index: 1, outcome: { result: rs(3, true), rowsAffected: null, elapsedMs: 1 } } });
    emit({ event: "batchFinished", data: { cancelled: false } });
    resolveExec();
  });
  await userEvent.click(await screen.findByRole("button", { name: strings.transfer.export.resultButton }));
  const req = useTransfers.getState().dialog;
  expect(req?.source).toEqual({ kind: "sqlResult", sessionId: "s1", sql: "select * from t", columns: [] });
  expect(req).toMatchObject({ workspaceId: "w1", columns: ["a"], checked: ["a"], tableSource: false });
  expect(req?.title).toBe(strings.transfer.export.resultTitle(2));
  // The palette's Export Result… asks the tab, which opens the window on the result shown.
  act(() => useTransfers.setState({ dialog: null }));
  act(() => useChrome.getState().requestExport("t1"));
  expect(useTransfers.getState().dialog?.source).toEqual(req?.source);
});

test("a confirmed run keeps the statements as written for a later export", async () => {
  autoLimitSettings(true, 50);
  await setup("select * from t; delete from t");
  vi.mocked(ipc.sqlExecute).mockRejectedValueOnce({ kind: "confirmationRequired", message: "1" });
  await runAll();
  const dialog = await screen.findByRole("dialog");
  await userEvent.click(within(dialog).getByRole("button", { name: "Run" }));
  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(2));
  expect(useQueryRuns.getState().runs.t1.statements).toEqual(["select * from t LIMIT 50", "delete from t"]);
  expect(useQueryRuns.getState().runs.t1.written).toEqual(["select * from t", "delete from t"]);
  act(() => resolveExec());
});

test("narrow_toolbar: under 32rem of the bar Beautify, Save and Run Current show their icon and keep their name (#899)", async () => {
  await setup("select 1");
  const toolbar = screen.getByRole("toolbar", { name: strings.query.toolbarLabel });
  // The bar's own width decides (a split pane is narrow in a wide window), not the window's;
  // narrower than the icons need, it wraps instead of sticking out of the pane.
  expect(toolbar).toHaveClass("@container/sqlbar", "flex-wrap");
  for (const [name, hint] of [
    [strings.query.beautify, strings.query.beautifyHint],
    [strings.savedQueries.save, strings.savedQueries.saveHint],
    [strings.query.runCurrent, strings.query.runCurrentHint],
  ]) {
    const button = within(toolbar).getByRole("button", { name });
    // The name stays the label (visually hidden when narrow), the tooltip stays too.
    expect(button).toHaveAccessibleName(name);
    expect(button).toHaveAttribute("data-tooltip", hint);
    expect(within(button).getByText(name)).toHaveClass("@max-[32rem]/sqlbar:sr-only");
    const icon = button.querySelector("svg");
    expect(icon).not.toBeNull();
    expect(icon).toHaveAttribute("aria-hidden", "true");
  }
  // Save's icon exists only for the narrow form: hidden while wide, shown when narrow.
  const saveIcon = within(toolbar).getByRole("button", { name: strings.savedQueries.save }).querySelector("svg");
  expect(saveIcon).toHaveClass("hidden", "@max-[32rem]/sqlbar:block");
});
