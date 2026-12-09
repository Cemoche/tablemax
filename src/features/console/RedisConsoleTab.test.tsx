import { CompletionContext } from "@codemirror/autocomplete";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { CommandCheck, CommandClass, ConsoleEvent, RespReply } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { snapshot } from "../../stores/session";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Workspace, keyValueCapabilities, useWorkspaces } from "../../stores/workspaces";
import { insertSql, runActiveTab } from "../sidebar/sqlActions";
import { PaneContext } from "../workspace/paneContext";
import { RedisConsoleTab, confirmationView, consoleCompletionSource } from "./RedisConsoleTab";
import { REDIS_COMMANDS } from "./redisCommands";
import { MAX_CONFIRM_LINES, MAX_CONFIRM_LINE_CHARS, resetConsoleRuns, useConsoleRuns } from "./useConsoleRun";

/** The last item of `list` (or the one `back` from the end). */
const last = <T,>(list: T[], back = 1): T | undefined => list[list.length - back];

vi.mock("../../lib/ipc");
// CodeMirror measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const S = strings.console;

function workspace(text: string, extra: Partial<Workspace> = {}): Workspace {
  return {
    id: "w1",
    connectionId: "c1",
    name: "Cache",
    color: "swatch-1",
    envTag: "prod",
    safeMode: "confirmWrites",
    dialect: null,
    kind: "redis",
    capabilities: keyValueCapabilities,
    status: "connected",
    database: null,
    schemas: ["db0", "db3"],
    currentSchema: "db3",
    tabs: [
      { id: "t1", kind: "query", title: "Query 1", sql: text, sqlSessionId: null },
      { id: "t2", kind: "query", title: "Query 2", sql: "GET other", sqlSessionId: null, pane: 1 },
    ],
    activeTabId: "t1",
    mru: [],
    ...extra,
  } satisfies Workspace;
}

interface RunCall {
  sessionId: string;
  lines: string[];
  confirmed: boolean;
  emit: (e: ConsoleEvent) => void;
}
let calls: RunCall[];
/** What the mocked backend answers, by the first word of a line. */
let classes: Record<string, CommandClass>;
let reasons: Record<string, string>;
/** Words the mocked `console_run` wants confirmed while `confirmed` is false. */
let confirmWords: string[];

const finished = (index: number, reply: RespReply = { t: "simple", v: "OK" }, db = 3): ConsoleEvent => ({
  event: "commandFinished",
  data: { index, reply, elapsedMs: 3, db },
});
const done: ConsoleEvent = { event: "batchFinished", data: { cancelled: false } };
const bulk = (text: string): RespReply => ({ t: "bulk", v: { text, len: text.length, binary: false, truncated: false } });
const word = (line: string) => line.trim().split(/\s+/)[0];

beforeEach(() => {
  vi.resetAllMocks();
  resetConsoleRuns();
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useConnections.setState({ items: [] });
  useChrome.setState({ editorInserts: {}, runRequests: {} });
  calls = [];
  classes = {};
  reasons = {};
  confirmWords = [];
  let sessions = 0;
  vi.mocked(ipc.consoleCheck).mockImplementation(async (_ws, lines) =>
    lines.map((l): CommandCheck => ({ class: classes[word(l)] ?? "read", reason: reasons[word(l)] ?? null })),
  );
  vi.mocked(ipc.sqlSessionOpen).mockImplementation(async () => `s${++sessions}`);
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.consoleRun).mockImplementation((sessionId, lines, confirmed, onEvent) => {
    const flagged = lines.flatMap((l, i) => (confirmWords.includes(word(l)) ? [i] : []));
    if (!confirmed && flagged.length > 0) return Promise.reject({ kind: "confirmationRequired", message: flagged.join(",") });
    calls.push({ sessionId, lines, confirmed, emit: onEvent });
    return new Promise<void>(() => {});
  });
});

/** Renders the console of tab `t1` holding `text`. */
async function setup(text: string, extra: Partial<Workspace> = {}) {
  useWorkspaces.setState({ workspaces: [workspace(text, extra)], activeWorkspaceId: "w1" });
  const ws = useWorkspaces.getState().workspaces[0];
  const tab = ws.tabs[0];
  if (tab.kind !== "query") throw new Error("not a query tab");
  const r = render(<RedisConsoleTab workspace={ws} tab={tab} />);
  await act(async () => {});
  return r;
}

const viewIn = (root: ParentNode = document) => {
  const content = root.querySelector(".cm-content");
  const view = content && EditorView.findFromDOM(content as HTMLElement);
  if (!view) throw new Error("no editor");
  return view;
};
/** Puts the cursor (or a selection) by line and column, 1-based lines. */
const select = (view: EditorView, line: number, col = 0, toLine = line, toCol = col) =>
  act(() => {
    const anchor = view.state.doc.line(line).from + col;
    const head = view.state.doc.line(toLine).from + toCol;
    view.dispatch({ selection: { anchor, head } });
  });
const RUN = { key: "Enter", code: "Enter", keyCode: 13, ctrlKey: true };
const RUN_ALL = { ...RUN, shiftKey: true };
/** A key pressed in the editor, the focus being there (as in the app). */
const press = async (view: EditorView, init: KeyboardEventInit & { keyCode: number }) => {
  await act(async () => {
    view.focus();
    fireEvent.keyDown(view.contentDOM, init);
  });
  await act(async () => {});
};
const emit = (call: RunCall, ...events: ConsoleEvent[]) => act(() => events.forEach((e) => call.emit(e)));
const log = () => screen.getByRole("log", { name: S.outputLabel });
const logLines = () => [...log().querySelectorAll("[data-row]")].map((r) => r.textContent);
const alerts = () => screen.getByRole("alert");

test("run_current_line", async () => {
  await setup("SET a 1\nGET a\nDEL a");
  const view = viewIn();
  select(view, 2, 3);
  await press(view, RUN);
  expect(ipc.consoleCheck).toHaveBeenCalledExactlyOnceWith("w1", ["GET a"]);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledExactlyOnceWith("w1", "db3");
  expect(calls).toHaveLength(1);
  expect(calls[0]).toMatchObject({ sessionId: "s1", lines: ["GET a"], confirmed: false });
  emit(calls[0], finished(0, bulk("1")), done);
  // The reply, its type and its duration, named by the editor line: never the command's text.
  expect(logLines()).toEqual([`${S.lineLabel(2)}${S.types.bulk} · 1 byte${S.elapsed(3)}`, '"1"']);
  expect(log()).not.toHaveTextContent("GET a");
});

test("run_selection_lines", async () => {
  await setup("SET a 1\nGET a\nDEL a\nPING");
  const view = viewIn();
  // From the middle of line 2 to the middle of line 3: both lines, whole.
  select(view, 2, 2, 3, 1);
  await press(view, RUN);
  expect(calls[0].lines).toEqual(["GET a", "DEL a"]);
  emit(calls[0], finished(0), finished(1), done);
  expect(logLines().filter((l) => l?.startsWith("Line"))).toEqual([
    expect.stringContaining(S.lineLabel(2)),
    expect.stringContaining(S.lineLabel(3)),
  ]);
  // A selection that ends at the very start of a line does not take that line.
  select(view, 1, 0, 3, 0);
  await press(view, RUN);
  expect(calls[1].lines).toEqual(["SET a 1", "GET a"]);
});

test("run_all_skips_blank_and_comments", async () => {
  await setup("# warm the cache\nSET a 1\n\n   \n  # GET b\nGET a  ");
  await press(viewIn(), RUN_ALL);
  // The two commands exactly as typed (the trailing spaces too): nothing trimmed or rebuilt.
  expect(ipc.consoleCheck).toHaveBeenCalledExactlyOnceWith("w1", ["SET a 1", "GET a  "]);
  expect(calls[0].lines).toEqual(["SET a 1", "GET a  "]);
  emit(calls[0], finished(0), finished(1), done);
  expect(logLines().filter((l) => l?.startsWith("Line")).map((l) => l?.slice(0, 6))).toEqual([S.lineLabel(2), S.lineLabel(6)]);
  // From the toolbar's menu too.
  await userEvent.click(screen.getByRole("button", { name: S.runMenu }));
  await userEvent.click(screen.getByRole("menuitem", { name: S.runAll }));
  expect(calls).toHaveLength(2);
  expect(calls[1].lines).toEqual(["SET a 1", "GET a  "]);
});

test("cancel_button_cancels", async () => {
  await setup("BLPOP q 0");
  expect(screen.queryByRole("button", { name: S.cancel })).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: S.runCurrent }));
  await act(async () => {});
  emit(calls[0], { event: "commandStarted", data: { index: 0 } });
  expect(document.querySelector("[data-console-running]")).toHaveTextContent(S.running(1));
  // One batch at a time: Run is off while it runs.
  expect(screen.getByRole("button", { name: S.runCurrent })).toBeDisabled();
  await userEvent.click(screen.getByRole("button", { name: S.cancel }));
  expect(ipc.sqlCancel).toHaveBeenCalledExactlyOnceWith("s1");
  expect(screen.queryByRole("button", { name: S.cancel })).toBeNull();
  expect(screen.getByRole("button", { name: S.runCurrent })).toBeEnabled();
  expect(log()).toHaveTextContent(S.cancelledNote);
  // The cancelled command answers late: dropped.
  emit(calls[0], finished(0, bulk("late")), done);
  expect(log()).not.toHaveTextContent("late");
  // The editor has the focus back (the pressed button is gone).
  expect(viewIn().hasFocus).toBe(true);
});

test("select_updates_db_badge", async () => {
  await setup("SELECT 7\nGET a");
  const badge = () => document.querySelector("[data-console-db]");
  // Before any command: the workspace's current database.
  expect(badge()).toHaveTextContent(S.dbLabel("db3"));
  await press(viewIn(), RUN_ALL);
  emit(calls[0], finished(0, { t: "simple", v: "OK" }, 7));
  expect(badge()).toHaveTextContent(S.dbLabel("db7"));
  emit(calls[0], finished(1, { t: "nil" }, 7), done);
  expect(badge()).toHaveTextContent(S.dbLabel("db7"));
});

test("completion_offers_commands", async () => {
  const complete = (doc: string, explicit = false) =>
    consoleCompletionSource(new CompletionContext(EditorState.create({ doc }), doc.length, explicit));
  const first = complete("GET a\n  hge");
  expect(first?.from).toBe("GET a\n  ".length);
  expect(first?.options.map((o) => o.label)).toEqual([...REDIS_COMMANDS]);
  expect(first?.options.map((o) => o.label)).toEqual(expect.arrayContaining(["HGETALL", "LRANGE", "SCAN", "TTL"]));
  // The first word only: never inside the arguments, nor on an empty line unless asked.
  expect(complete("GET hge")).toBeNull();
  expect(complete("")).toBeNull();
  expect(complete("", true)?.options.length).toBe(REDIS_COMMANDS.length);
  // Names only, each once, and no command that would sign the connection in.
  expect(new Set(REDIS_COMMANDS).size).toBe(REDIS_COMMANDS.length);
  for (const name of ["AUTH", "HELLO", "MONITOR", "SUBSCRIBE", "QUIT"]) expect(REDIS_COMMANDS).not.toContain(name);

  // In the editor: the completion key opens the list on a command name.
  await setup("hge");
  const view = viewIn();
  select(view, 1, 3);
  await press(view, { key: " ", code: "Space", keyCode: 32, ctrlKey: true });
  expect(await screen.findByRole("option", { name: "HGETALL" })).toBeInTheDocument();
});

test("admin_command_dialog_marks_it_dangerous", async () => {
  classes = { SET: "write", FLUSHDB: "admin" };
  confirmWords = ["SET", "FLUSHDB"];
  await setup("GET a\n# careful\nSET a 1\nFLUSHDB");
  await press(viewIn(), RUN_ALL);
  const dialog = screen.getByRole("dialog");
  // The existing confirmation: connection, environment tag, safe mode, the commands.
  expect(dialog).toHaveAttribute("aria-modal", "true");
  expect(dialog).toHaveTextContent("Cache");
  expect(dialog).toHaveTextContent("PROD");
  expect(dialog).toHaveTextContent(strings.safety.bannerMode(strings.safety.bannerModeConfirmWrites));
  const items = within(dialog).getAllByRole("listitem");
  expect(items.map((i) => i.querySelector("pre")?.textContent)).toEqual(["GET a", "SET a 1", "FLUSHDB"]);
  expect(items.map((i) => i.querySelector("span")?.textContent)).toEqual([S.lineLabel(1), S.lineLabel(3), S.lineLabel(4)]);
  // Exactly the lines the backend named need the confirmation; the admin one is dangerous.
  expect(items.map((i) => i.getAttribute("data-flagged"))).toEqual([null, "true", "true"]);
  expect(items.map((i) => i.getAttribute("data-dangerous"))).toEqual([null, null, "true"]);
  expect(items[2]).toHaveTextContent(S.confirm.dangerous);
  // The shared modal focus: Cancel first, Tab stays inside, nothing ran.
  expect(within(dialog).getByRole("button", { name: strings.safety.confirmCancel })).toHaveFocus();
  await userEvent.tab();
  expect(within(dialog).getByRole("button", { name: strings.safety.confirmRun })).toHaveFocus();
  await userEvent.tab();
  expect(within(dialog).getByRole("button", { name: strings.safety.confirmCancel })).toHaveFocus();
  expect(calls).toHaveLength(0);

  await userEvent.click(within(dialog).getByRole("button", { name: strings.safety.confirmRun }));
  await act(async () => {});
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(calls).toHaveLength(1);
  expect(calls[0]).toMatchObject({ lines: ["GET a", "SET a 1", "FLUSHDB"], confirmed: true });
});

test("cancelling_the_confirmation_runs_nothing", async () => {
  confirmWords = ["DEL"];
  await setup("DEL a");
  await press(viewIn(), RUN);
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(calls).toHaveLength(0);
  expect(ipc.consoleRun).toHaveBeenCalledTimes(1);
});

test("a_confirmation_is_void_when_the_text_changed_while_it_was_open", async () => {
  classes = { DEL: "write" };
  confirmWords = ["DEL"];
  await setup("DEL session:1\nGET a");
  const view = viewIn();
  await press(view, RUN_ALL);
  const dialog = screen.getByRole("dialog");
  expect(within(dialog).getAllByRole("listitem")[0]).toHaveTextContent("DEL session:1");
  // The text changes under the open dialog (History's Insert, a paste from elsewhere…).
  act(() => view.dispatch({ changes: { from: 4, to: "DEL session:1".length, insert: "*" } }));
  expect(view.state.doc.line(1).text).toBe("DEL *");
  await userEvent.click(within(dialog).getByRole("button", { name: strings.safety.confirmRun }));
  await act(async () => {});
  // Neither the confirmed lines nor the new ones were sent.
  expect(calls).toHaveLength(0);
  expect(vi.mocked(ipc.consoleRun).mock.calls.every((c) => c[2] === false)).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(alerts()).toHaveTextContent(S.confirmationVoid);
  expect(alerts()).toHaveTextContent(S.nothingSent);
});

test("a_refused_line_shows_the_backends_reason_and_nothing_runs", async () => {
  classes = { MONITOR: "refused", EVAL: "admin", SET: "write" };
  reasons = { MONITOR: "MONITOR is not available in the console" };
  await setup("SET a 1\nMONITOR\nGET a");
  // Mounted empty, so that a refusal is announced when it arrives.
  expect(alerts()).toBeEmptyDOMElement();
  await press(viewIn(), RUN_ALL);
  expect(alerts()).toHaveTextContent(S.lineProblem(2, reasons.MONITOR));
  expect(alerts()).toHaveTextContent(S.nothingSent);
  expect(ipc.consoleRun).not.toHaveBeenCalled();
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(logLines()).toEqual([]);

  // Safe mode on a prod connection: the run's own guard refuses an admin line the check let through.
  vi.mocked(ipc.consoleRun).mockRejectedValue({
    kind: "invalid",
    message: "0: dangerous command refused on a production connection while safe mode is on: turn safe mode off for this connection first",
  });
  act(() => viewIn().dispatch({ changes: { from: 0, to: viewIn().state.doc.length, insert: 'EVAL "return 1" 0' } }));
  await press(viewIn(), RUN_ALL);
  expect(alerts()).toHaveTextContent(S.lineProblem(1, "dangerous command refused on a production connection"));
  expect(alerts()).not.toHaveTextContent("MONITOR");
  // Refused is refused: no dialog offers to run it, and it was asked once, unconfirmed.
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(vi.mocked(ipc.consoleRun).mock.calls.map((c) => c[2])).toEqual([false]);
  expect(logLines()).toEqual([]);
  await userEvent.click(screen.getByRole("button", { name: S.dismissAlerts }));
  expect(alerts()).toBeEmptyDOMElement();
});

test("the_confirmation_lists_every_line_to_confirm: 300 of them, all shown, all sent", async () => {
  classes = { DEL: "write" };
  confirmWords = ["DEL"];
  const typed = Array.from({ length: 300 }, (_, i) => `DEL key:${i + 1}`);
  await setup(typed.join("\n"));
  await press(viewIn(), RUN_ALL);
  const dialog = screen.getByRole("dialog");
  const items = within(dialog).getAllByRole("listitem");
  // Every line the confirmed call will send is in the dialog, the last one included.
  expect(items.map((i) => i.querySelector("pre")?.textContent)).toEqual(typed);
  expect(items.every((i) => i.getAttribute("data-flagged") === "true")).toBe(true);
  expect(items[299]).toHaveTextContent("DEL key:300");
  expect(items[299].querySelector("span")).toHaveTextContent(S.lineLabel(300));
  await userEvent.click(within(dialog).getByRole("button", { name: strings.safety.confirmRun }));
  await act(async () => {});
  expect(calls).toHaveLength(1);
  expect(calls[0]).toMatchObject({ lines: typed, confirmed: true });
});

test("a_long_batch_lists_only_the_lines_to_confirm, all of them, and says how many are sent", async () => {
  classes = { DEL: "write", FLUSHDB: "admin" };
  confirmWords = ["DEL", "FLUSHDB"];
  // 250 lines: three need the confirmation (lines 10, 120 and 250).
  const typed = Array.from({ length: 250 }, (_, i) => (i === 9 ? "DEL a" : i === 119 ? "FLUSHDB" : i === 249 ? "DEL z" : `GET k${i}`));
  await setup(typed.join("\n"));
  await press(viewIn(), RUN_ALL);
  const dialog = screen.getByRole("dialog");
  const items = within(dialog).getAllByRole("listitem");
  expect(items.map((i) => i.querySelector("pre")?.textContent)).toEqual(["DEL a", "FLUSHDB", "DEL z"]);
  expect(items.map((i) => i.querySelector("span")?.textContent)).toEqual([S.lineLabel(10), S.lineLabel(120), S.lineLabel(250)]);
  expect(items.map((i) => i.getAttribute("data-flagged"))).toEqual(["true", "true", "true"]);
  expect(items.map((i) => i.getAttribute("data-dangerous"))).toEqual([null, "true", null]);
  // What is not listed is counted: 250 lines go, 3 of them asked about.
  expect(dialog).toHaveTextContent(S.confirm.onlyFlagged(3, 250));
  await userEvent.click(within(dialog).getByRole("button", { name: strings.safety.confirmRun }));
  await act(async () => {});
  expect(calls[0]).toMatchObject({ lines: typed, confirmed: true });

  // The view itself: a short batch lists every line, with no note.
  const short = confirmationView({
    batch: ["GET a", "DEL a"].map((text, i) => ({ text, line: i + 1 })),
    sent: ["GET a", "DEL a"],
    flagged: [1],
    dangerous: [],
  });
  expect(short).toMatchObject({ statements: ["GET a", "DEL a"], flagged: [1], dangerous: [], note: undefined });
});

test("a_line_to_confirm_is_shown_whole: its tail is in the dialog; another long line shows head and tail", async () => {
  classes = { DEL: "write" };
  confirmWords = ["DEL"];
  const flagged = `DEL a ${"k".repeat(3000)} prod:critical`;
  const other = `GET start-${"x".repeat(5000)}-end`;
  await setup(`${flagged}\n${other}`);
  await press(viewIn(), RUN_ALL);
  const [first, second] = within(screen.getByRole("dialog")).getAllByRole("listitem");
  // The line asked about: every character, to its last word.
  expect(first.querySelector("pre")?.textContent).toBe(flagged);
  expect(first).toHaveTextContent(/prod:critical$/);
  // A line that needs no confirmation: its head and its tail, the cut marked with its size.
  const shown = second.querySelector("pre")?.textContent ?? "";
  expect(shown.startsWith("GET start-xxx")).toBe(true);
  expect(shown.endsWith("xxx-end")).toBe(true);
  expect(shown).toContain(S.confirm.cut(other.length - 2000));
  expect(shown.length).toBeLessThan(2100);
});

test("too_many_or_too_long_lines_to_confirm: no dialog, an alert, and no confirmed call", async () => {
  classes = { DEL: "write" };
  confirmWords = ["DEL"];
  const count = MAX_CONFIRM_LINES + 1;
  await setup(Array.from({ length: count }, (_, i) => `DEL key:${i + 1}`).join("\n"));
  await press(viewIn(), RUN_ALL);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(alerts()).toHaveTextContent(S.confirmTooMany(count, MAX_CONFIRM_LINES));
  expect(alerts()).toHaveTextContent(S.nothingSent);
  expect(vi.mocked(ipc.consoleRun).mock.calls.map((c) => c[2])).toEqual([false]);

  // One line longer than the dialog shows whole: named by its line, refused the same way.
  const view = viewIn();
  const long = `DEL a ${"k".repeat(MAX_CONFIRM_LINE_CHARS)} prod:critical`;
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: `GET a\n${long}` } }));
  await press(view, RUN_ALL);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(alerts()).toHaveTextContent(S.lineProblem(2, S.confirmLineTooLong(long.length, MAX_CONFIRM_LINE_CHARS)));
  expect(vi.mocked(ipc.consoleRun).mock.calls.map((c) => c[2])).toEqual([false, false]);
  expect(calls).toHaveLength(0);
});

test("the_alert_says_nothing_was_sent_only_when_it_is_known", async () => {
  let fail!: (e: unknown) => void;
  vi.mocked(ipc.consoleRun).mockImplementation(
    (sessionId, lines, confirmed, onEvent) =>
      new Promise<void>((_resolve, reject) => {
        calls.push({ sessionId, lines, confirmed, emit: onEvent });
        fail = reject;
      }),
  );
  await setup("SET a 1\nSET b 2");
  await press(viewIn(), RUN_ALL);
  emit(calls[0], finished(0));
  await act(async () => fail({ kind: "io", message: "boom" }));
  // "Line 1 … OK" is in the log: the alert reports the failure without denying it.
  expect(log()).toHaveTextContent("OK");
  expect(alerts()).toHaveTextContent(S.runFailed("boom"));
  expect(alerts()).toHaveTextContent(S.maybeSent);
  expect(alerts()).not.toHaveTextContent(S.nothingSent);
});

test("a_confirmation_left_open_is_given_up_when_the_tab_leaves_the_screen", async () => {
  confirmWords = ["DEL"];
  const r = await setup("DEL session:1");
  await press(viewIn(), RUN);
  expect(useConsoleRuns.getState().tabs.t1.pending?.sent).toEqual(["DEL session:1"]);
  r.unmount();
  // The typed lines the dialog held go with it.
  expect(useConsoleRuns.getState().tabs.t1.pending).toBeNull();
  expect(JSON.stringify(useConsoleRuns.getState())).not.toContain("session:1");
  expect(calls).toHaveLength(0);
});

test("history_run_and_insert_reach_the_console", async () => {
  await setup("GET a");
  const view = viewIn();
  // History's Insert puts the text at the cursor of the console on screen…
  select(view, 1, 5);
  act(() => insertSql("w1", "\nTTL a"));
  expect(view.state.doc.toString()).toBe("GET a\nTTL a");
  // …and its Run runs the whole tab.
  await act(async () => runActiveTab("w1"));
  await act(async () => {});
  expect(calls).toHaveLength(1);
  expect(calls[0].lines).toEqual(["GET a", "TTL a"]);
});

test("a_typed_credential_stays_out_of_the_output_the_clipboard_the_messages_and_the_session", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  const secret = "s3cr3t-pw";
  classes = { ACL: "admin", AUTH: "refused" };
  reasons = { AUTH: "TableMax signs the console's connection in: change the user or the password in the connection's settings" };
  confirmWords = ["ACL"];
  const { container } = await setup(`ACL SETUSER app on >${secret} ~* +@all\nGET a`);
  const view = viewIn();
  const outsideEditor = () => {
    const copy = container.cloneNode(true) as HTMLElement;
    copy.querySelector(".cm-editor")?.remove();
    return copy.textContent ?? "";
  };

  // 1. A command with a password that runs (confirmed): its reply is logged, never its text.
  await press(view, RUN_ALL);
  await userEvent.click(screen.getByRole("button", { name: strings.safety.confirmRun }));
  await act(async () => {});
  emit(calls[0], finished(0), finished(1, bulk("v")), done);
  expect(logLines()).toHaveLength(4);
  expect(outsideEditor()).not.toContain(secret);
  expect(outsideEditor()).not.toContain("SETUSER");
  expect(JSON.stringify(useConsoleRuns.getState())).not.toContain(secret);

  // 2. Copy output copies what the log shows.
  await userEvent.click(screen.getByRole("button", { name: S.copy }));
  expect(writeText).toHaveBeenCalledExactlyOnceWith([S.lineLabel(1), "OK", S.lineLabel(2), '"v"'].join("\n"));
  expect(writeText.mock.calls[0][0]).not.toContain(secret);
  expect(screen.getByText(S.copied)).toHaveAttribute("role", "status");

  // 3. A refused line and a line that does not parse: the message names the line, never quotes it.
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: `AUTH ${secret}` } }));
  await press(view, RUN_ALL);
  expect(alerts()).toHaveTextContent(S.lineProblem(1, reasons.AUTH));
  expect(outsideEditor()).not.toContain(secret);
  vi.mocked(ipc.consoleCheck).mockRejectedValueOnce({ kind: "invalid", message: "0: unbalanced quotes" });
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: `AUTH "${secret}` } }));
  await press(view, RUN_ALL);
  expect(alerts()).toHaveTextContent(S.lineProblem(1, "unbalanced quotes"));
  expect(outsideEditor()).not.toContain(secret);
  expect(JSON.stringify(useConsoleRuns.getState())).not.toContain(secret);

  // 4. The session snapshot (what is written to disk) holds no console text at all.
  await act(async () => new Promise((r) => setTimeout(r, 350))); // the debounced text reaches the tab
  const state = useWorkspaces.getState();
  const tab = state.workspaces[0].tabs[0];
  expect(tab.kind === "query" && tab.sql).toBe(`AUTH "${secret}`);
  const saved = snapshot(state);
  expect(JSON.stringify(saved)).not.toContain(secret);
  expect(saved.workspaces[0].tabs[0]).toEqual({ kind: "query", title: "Query 1", sql: "" });
});

test("replies_are_inert_text_whatever_the_server_sends", async () => {
  await setup("GET page\nLRANGE l 0 -1");
  await press(viewIn(), RUN_ALL);
  const hostile = '<img src=x onerror="window.pwned=1"><script>window.pwned=1</script>\u001b[2J\u001b[31mred‮';
  emit(
    calls[0],
    finished(0, bulk(hostile)),
    finished(1, { t: "array", v: { items: [bulk("<b>bold</b>"), { t: "error", v: "ERR <i>x</i>\nforged line" }], len: 2, truncated: false } }),
    done,
  );
  // Text nodes only: no element was made from a reply, no control character reached the page.
  expect(log().querySelector("img, script, b, i")).toBeNull();
  expect((window as unknown as { pwned?: number }).pwned).toBeUndefined();
  const text = log().textContent ?? "";
  expect(text).toContain('"<img src=x onerror=\\"window.pwned=1\\"><script>window.pwned=1</script>\\x1b[2J\\x1b[31mred\\xe2\\x80\\xae"');
  expect(text).toContain('1) "<b>bold</b>"');
  expect(text).toContain("2) (error) ERR <i>x</i>\\nforged line");
  // eslint-disable-next-line no-control-regex
  expect(text).not.toMatch(/[\u0000-\u001f\u007f-\u009f‪-‮]/);
  // The reply's type is shown beside it.
  expect(logLines()[0]).toContain(S.types.bulk);
  expect(logLines()[2]).toContain(`${S.types.array} · 2 items`);
});

test("a_huge_reply_is_capped_and_the_log_is_virtualized", async () => {
  await setup("LRANGE big 0 -1");
  await press(viewIn(), RUN);
  const items = Array.from({ length: 1_000_000 }, (): RespReply => ({ t: "int", v: 1 }));
  emit(calls[0], finished(0, { t: "array", v: { items, len: 1_000_000, truncated: false } }), done);
  const s = useConsoleRuns.getState().tabs.t1;
  // Kept: the cap, plus the two lines that say what is missing.
  expect(s.entries[0].lines).toHaveLength(10_002);
  expect(last(s.entries[0].lines, 2)).toBe(S.reply.more(990_000));
  expect(last(s.entries[0].lines)).toBe(S.reply.replyCut);
  // Drawn: a screenful, at the end of the log (the truncation is in view).
  const rows = log().querySelectorAll("[data-row]");
  expect(rows.length).toBeGreaterThan(10);
  expect(rows.length).toBeLessThan(80);
  expect(log()).toHaveTextContent(S.reply.more(990_000));
  expect(log()).toHaveTextContent(S.reply.replyCut);
  // Scrolling to the top draws the head and the first items instead.
  act(() => {
    log().scrollTop = 0;
    fireEvent.scroll(log());
  });
  expect(logLines()[0]).toContain(`${S.types.array} · 1,000,000 items`);
  expect(log().querySelectorAll("[data-row]").length).toBeLessThan(80);
  expect(log()).not.toHaveTextContent(S.reply.replyCut);
});

test("the_editor_is_labelled_and_the_log_is_a_quiet_log", async () => {
  await setup("PING");
  expect(screen.getByRole("textbox", { name: S.editorLabel })).toBe(viewIn().contentDOM);
  expect(viewIn().contentDOM).toHaveAttribute("data-shortcut-scope", "editor");
  // A log that does not talk over a busy batch: off, focusable to scroll it by keyboard.
  expect(log()).toHaveAttribute("aria-live", "off");
  expect(log()).toHaveAttribute("tabindex", "0");
  expect(log()).toHaveTextContent(S.outputEmpty);
  expect(screen.getByRole("group", { name: S.toolbarLabel })).toBeInTheDocument();
  await press(viewIn(), RUN);
  emit(calls[0], { event: "commandStarted", data: { index: 0 } }, finished(0, { t: "simple", v: "PONG" }));
  // While it runs nothing is announced; the end of the batch is said once.
  const said = () => screen.getAllByRole("status").map((el) => el.textContent);
  expect(said()).toEqual(["", ""]);
  emit(calls[0], done);
  expect(said()).toEqual(["", S.batchDone(1, 0)]);
});

test("clear_output_empties_the_log", async () => {
  await setup("PING");
  await press(viewIn(), RUN);
  emit(calls[0], finished(0, { t: "simple", v: "PONG" }), done);
  expect(log()).toHaveTextContent("PONG");
  await userEvent.click(screen.getByRole("button", { name: S.clear }));
  expect(log()).not.toHaveTextContent("PONG");
  expect(log()).toHaveTextContent(S.outputEmpty);
});

test("two_panes: a key acts on the console of the pane that holds the focus, a button on its own", async () => {
  useWorkspaces.setState({
    workspaces: [workspace("GET left", { split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "t2" } })],
    activeWorkspaceId: "w1",
  });
  const Panes = ({ focused }: { focused: 0 | 1 }) => {
    const ws = useWorkspaces.getState().workspaces[0];
    return (
      <>
        {([0, 1] as const).map((pane) => {
          const tab = ws.tabs[pane];
          if (tab.kind !== "query") return null;
          return (
            <PaneContext.Provider key={pane} value={{ focused: focused === pane }}>
              <div data-pane={pane} data-testid={`pane${pane}`}>
                <RedisConsoleTab workspace={ws} tab={tab} />
              </div>
            </PaneContext.Provider>
          );
        })}
      </>
    );
  };
  const r = render(<Panes focused={0} />);
  await act(async () => {});
  const left = viewIn(screen.getByTestId("pane0"));
  const right = viewIn(screen.getByTestId("pane1"));
  const key = (view: EditorView) => act(async () => void fireEvent.keyDown(view.contentDOM, RUN));

  // The focus is in the left pane: its console runs, each console its own text and state.
  act(() => left.focus());
  await key(left);
  expect(calls.map((c) => c.lines)).toEqual([["GET left"]]);
  expect(useConsoleRuns.getState().tabs.t1.running).toBe(true);
  expect(useConsoleRuns.getState().tabs.t2).toBeUndefined();

  // A key event that reaches the right editor while the focus is still in the left pane does nothing.
  await key(right);
  expect(calls).toHaveLength(1);

  // The focus moves to the right pane (PaneView then makes it the focused one).
  r.rerender(<Panes focused={1} />);
  act(() => right.focus());
  await key(right);
  expect(calls.map((c) => c.lines)).toEqual([["GET left"], ["GET other"]]);
  // And the left editor, no longer in the focused pane, does not answer a stray key.
  emit(calls[0], finished(0), done);
  await key(left);
  expect(calls).toHaveLength(2);

  // A pane's controls act on that pane's console: the left Run button, the right Cancel.
  await userEvent.click(within(screen.getByTestId("pane1")).getByRole("button", { name: S.cancel }));
  expect(useConsoleRuns.getState().tabs.t2.running).toBe(false);
  expect(within(screen.getByTestId("pane0")).queryByRole("button", { name: S.cancel })).toBeNull();
  await userEvent.click(within(screen.getByTestId("pane0")).getByRole("button", { name: S.runCurrent }));
  await act(async () => {});
  expect(calls.map((c) => c.lines)).toEqual([["GET left"], ["GET other"], ["GET left"]]);
  // Each output is its tab's.
  expect(within(screen.getByTestId("pane0")).getByRole("log")).toHaveTextContent("OK");
  expect(within(screen.getByTestId("pane1")).getByRole("log")).not.toHaveTextContent("OK");
});
