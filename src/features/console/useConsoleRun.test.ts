import { act, renderHook } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { CommandCheck, CommandClass, ConsoleEvent, RespReply } from "../../lib/types";
import { type Workspace, keyValueCapabilities, useWorkspaces } from "../../stores/workspaces";
import {
  MAX_CONFIRM_CHARS,
  MAX_CONFIRM_LINES,
  MAX_CONFIRM_LINE_CHARS,
  MAX_LOG_ROWS,
  MAX_PROBLEMS,
  isSkippedLine,
  outputText,
  resetConsoleRuns,
  useConsoleRun,
  useConsoleRuns,
} from "./useConsoleRun";

/** The last item of `list` (or the one `back` from the end). */
const last = <T,>(list: T[], back = 1): T | undefined => list[list.length - back];

vi.mock("../../lib/ipc");

const S = strings.console;
const WS = "w1";
const TAB = "t1";

function workspace(extra: Partial<Workspace> = {}): Workspace {
  return {
    id: WS,
    connectionId: "c1",
    name: "cache",
    color: "swatch-1",
    envTag: "prod",
    dialect: null,
    kind: "redis",
    capabilities: keyValueCapabilities,
    status: "connected",
    database: null,
    schemas: ["db0", "db3"],
    currentSchema: "db3",
    tabs: [{ id: TAB, kind: "query", title: "Query 1", sql: "", sqlSessionId: null }],
    activeTabId: TAB,
    mru: [],
    ...extra,
  } satisfies Workspace;
}

/** The mocked backend: what each `consoleRun` call got, and its event sink. */
interface RunCall {
  sessionId: string;
  lines: string[];
  confirmed: boolean;
  emit: (e: ConsoleEvent) => void;
  end: () => void;
}
let calls: RunCall[];
/** The class the mocked `console_check` gives a line: by its first word, as the test says. */
let classes: Record<string, CommandClass>;
let reasons: Record<string, string>;
let sessions: number;

const ok = (index: number, reply: RespReply = { t: "simple", v: "OK" }, db = 3): ConsoleEvent => ({
  event: "commandFinished",
  data: { index, reply, elapsedMs: 2, db },
});
const done = (cancelled = false): ConsoleEvent => ({ event: "batchFinished", data: { cancelled } });

beforeEach(() => {
  vi.resetAllMocks();
  resetConsoleRuns();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: WS });
  calls = [];
  classes = {};
  reasons = {};
  sessions = 0;
  vi.mocked(ipc.consoleCheck).mockImplementation(async (_ws, lines) =>
    lines.map((l): CommandCheck => {
      const word = l.trim().split(/\s+/)[0];
      return { class: classes[word] ?? "read", reason: reasons[word] ?? null };
    }),
  );
  vi.mocked(ipc.sqlSessionOpen).mockImplementation(async () => `s${++sessions}`);
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.consoleRun).mockImplementation(
    (sessionId, lines, confirmed, onEvent) =>
      new Promise<void>((resolve) => {
        calls.push({ sessionId, lines, confirmed, emit: onEvent, end: resolve });
      }),
  );
});

const mount = () => renderHook(() => useConsoleRun({ id: WS }, { id: TAB }));
const state = () => useConsoleRuns.getState().tabs[TAB];
const sessionId = () => {
  const t = useWorkspaces.getState().workspaces[0].tabs[0];
  return t.kind === "query" ? t.sqlSessionId : null;
};
/** Starts a run and lets the check and the session open settle. */
async function start(h: ReturnType<typeof mount>, lines: string[], firstLine = 1) {
  await act(async () => {
    void h.result.current.run(lines, firstLine);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}
const emit = (call: RunCall, ...events: ConsoleEvent[]) => act(() => events.forEach((e) => call.emit(e)));

test("opens_session_on_current_db", async () => {
  const h = mount();
  await start(h, ["GET a"]);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledExactlyOnceWith(WS, "db3");
  expect(sessionId()).toBe("s1");
  expect(calls).toHaveLength(1);
  expect(calls[0]).toMatchObject({ sessionId: "s1", lines: ["GET a"], confirmed: false });
  expect(h.result.current.running).toBe(true);
  emit(calls[0], { event: "commandStarted", data: { index: 0 } }, ok(0, { t: "bulk", v: { text: "1", len: 1, binary: false, truncated: false } }), done());
  expect(h.result.current.running).toBe(false);
  expect(h.result.current.db).toBe(3);
  expect(h.result.current.entries).toMatchObject([{ kind: "reply", line: 1, lines: ['"1"'], elapsedMs: 2 }]);
  expect(h.result.current.announce).toBe(S.batchDone(1, 0));
  // The session serves the next run: no second open.
  await start(h, ["GET b"]);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(calls[1].sessionId).toBe("s1");
});

test("lines_go_as_typed_and_blank_or_comment_lines_are_not_sent", async () => {
  const h = mount();
  const typed = ["  SET  a   'x y'  ", "", "   ", "# FLUSHALL", "\t#x", 'GET "a"\t'];
  await start(h, typed, 10);
  expect(ipc.consoleCheck).toHaveBeenCalledExactlyOnceWith(WS, ["  SET  a   'x y'  ", 'GET "a"\t']);
  // Exactly the strings of the editor: not trimmed, not re-quoted, not rebuilt.
  expect(calls[0].lines).toEqual(["  SET  a   'x y'  ", 'GET "a"\t']);
  emit(calls[0], ok(0), ok(1), done());
  // Each reply is named by the editor line its command was on.
  expect(h.result.current.entries.map((e) => e.line)).toEqual([10, 15]);

  // Nothing but blanks and comments: no backend call at all.
  vi.mocked(ipc.consoleCheck).mockClear();
  await start(h, ["", "# only a comment"]);
  expect(ipc.consoleCheck).not.toHaveBeenCalled();
  expect(calls).toHaveLength(1);

  // The rule is the backend's `parse_line`: only spaces, tabs and line ends are blanks.
  for (const skipped of ["", "   ", "\t", "\r\n", "# FLUSHALL", "   # GET a", "#", "#GET a"]) expect(isSkippedLine(skipped)).toBe(true);
  for (const sent of ["GET a # b", '"#" a', " ", " # x", "x#"]) expect(isSkippedLine(sent)).toBe(false);
});

test("reopens_after_cancel", async () => {
  const h = mount();
  await start(h, ["SELECT 5", "BLPOP q 0"]);
  emit(calls[0], ok(0, { t: "simple", v: "OK" }, 5), { event: "commandStarted", data: { index: 1 } });
  expect(h.result.current.db).toBe(5);
  await act(async () => h.result.current.cancel());
  // At once: not running, the session cancelled then closed, and forgotten by the tab.
  expect(h.result.current.running).toBe(false);
  expect(ipc.sqlCancel).toHaveBeenCalledExactlyOnceWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledExactlyOnceWith("s1");
  expect(sessionId()).toBeNull();
  expect(last(h.result.current.entries)).toMatchObject({ kind: "note", lines: [S.cancelledNote] });
  expect(h.result.current.announce).toBe(S.batchCancelled);

  // The next run opens a new connection, on the database the console was on, and says so.
  await start(h, ["PING"]);
  expect(ipc.sqlSessionOpen).toHaveBeenLastCalledWith(WS, "db5");
  expect(calls[1].sessionId).toBe("s2");
  emit(calls[1], ok(0, { t: "simple", v: "PONG" }, 5), done());
  expect(h.result.current.entries.slice(-2)).toMatchObject([
    { kind: "note", lines: [S.reopenedNote("db5")] },
    { kind: "reply", lines: ["PONG"] },
  ]);
});

test("late_results_of_a_cancelled_run_are_dropped", async () => {
  const h = mount();
  await start(h, ["BLPOP q 0"]);
  await act(async () => h.result.current.cancel());
  const before = h.result.current.entries;
  // The old run answers after all: nothing of it reaches the output, the database or the state.
  emit(calls[0], ok(0, { t: "bulk", v: { text: "late", len: 4, binary: false, truncated: false } }, 9), done(true));
  await act(async () => calls[0].end());
  expect(h.result.current.entries).toEqual(before);
  expect(h.result.current.db).toBeNull();

  // Nor while the next run is on: its own events only.
  await start(h, ["GET a"]);
  emit(calls[0], ok(0, { t: "simple", v: "stale" }), done());
  expect(h.result.current.running).toBe(true);
  expect(JSON.stringify(h.result.current.entries)).not.toContain("stale");
  emit(calls[1], ok(0, { t: "simple", v: "fresh" }), done());
  expect(h.result.current.running).toBe(false);
  expect(last(h.result.current.entries)?.lines).toEqual(["fresh"]);
});

test("one_batch_at_a_time_per_tab", async () => {
  const h = mount();
  await start(h, ["GET a"]);
  await start(h, ["GET b"]);
  expect(ipc.consoleCheck).toHaveBeenCalledTimes(1);
  expect(calls).toHaveLength(1);
  emit(calls[0], ok(0), done());
  await start(h, ["GET b"]);
  expect(calls).toHaveLength(2);
});

test("a_session_that_opens_after_a_cancel_is_closed_and_the_next_run_has_its_own", async () => {
  const opens: ((sid: string) => void)[] = [];
  vi.mocked(ipc.sqlSessionOpen).mockImplementation(() => new Promise<string>((r) => opens.push(r)));
  const h = mount();
  await start(h, ["GET a"]);
  await act(async () => h.result.current.cancel());
  // Nothing reached `console_run`: no session to cancel, and the note says so.
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(last(h.result.current.entries)?.lines).toEqual([S.cancelledUnsent]);
  // Run again while the first session is still opening: a second one is asked for.
  await start(h, ["GET b"]);
  expect(opens).toHaveLength(2);
  await act(async () => opens[1]("s2"));
  expect(sessionId()).toBe("s2");
  expect(calls.map((c) => [c.sessionId, c.lines])).toEqual([["s2", ["GET b"]]]);
  // The cancelled run's session arrives at last: closed, never kept, never the tab's.
  await act(async () => opens[0]("s1"));
  expect(ipc.sqlSessionClose).toHaveBeenCalledExactlyOnceWith("s1");
  expect(sessionId()).toBe("s2");
  expect(calls).toHaveLength(1);
});

test("a_cancel_says_nothing_was_sent_only_when_nothing_was", async () => {
  const h = mount();
  // 1. The tab forgot its session while the batch ran (a reconnect): the batch was sent all the
  //    same, so the run's own session is cancelled and the note does not say "nothing was sent".
  await start(h, ["BLPOP q 0"]);
  act(() => useWorkspaces.getState().updateTab(WS, TAB, { sqlSessionId: null }));
  await act(async () => h.result.current.cancel());
  expect(last(h.result.current.entries)?.lines).toEqual([S.cancelledNote]);
  expect(ipc.sqlCancel).toHaveBeenCalledExactlyOnceWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledExactlyOnceWith("s1");

  // 2. The connection was lost mid-batch (its session is already closed) and no end came yet.
  vi.mocked(ipc.sqlCancel).mockClear();
  await start(h, ["GET a", "BLPOP q 0"]);
  emit(calls[1], ok(0), { event: "commandFailed", data: { index: 1, error: { kind: "connectionLost", message: "gone" } } });
  expect(h.result.current.running).toBe(true);
  await act(async () => h.result.current.cancel());
  expect(last(h.result.current.entries)?.lines).toEqual([S.cancelledSent]);
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  for (const e of h.result.current.entries) expect(e.lines.join(" ")).not.toContain(S.nothingSent);
});

test("a_run_that_fails_after_a_reply_does_not_say_nothing_was_sent", async () => {
  let fail!: (e: unknown) => void;
  vi.mocked(ipc.consoleRun).mockImplementation(
    (sessionId, lines, confirmed, onEvent) =>
      new Promise<void>((_resolve, reject) => {
        calls.push({ sessionId, lines, confirmed, emit: onEvent, end: () => {} });
        fail = reject;
      }),
  );
  const h = mount();
  await start(h, ["SET a 1", "SET b 2"]);
  emit(calls[0], ok(0));
  await act(async () => fail({ kind: "io", message: "boom" }));
  // The first command ran and its reply is in the output: the alert must not deny it.
  expect(h.result.current.entries).toMatchObject([{ kind: "reply", line: 1, lines: ["OK"] }]);
  expect(h.result.current.problems).toEqual([{ line: null, text: S.runFailed("boom") }]);
  expect(h.result.current.nothingSent).toBe(false);
  expect(h.result.current.running).toBe(false);

  // Rejected with no event, but not by the guard: nothing is known either.
  await start(h, ["SET a 1"]);
  await act(async () => fail({ kind: "connectionLost", message: "gone" }));
  expect(h.result.current.nothingSent).toBe(false);
  // The guard's own refusal before any event: nothing was sent, and it is said.
  await start(h, ["FLUSHDB"]);
  await act(async () => fail({ kind: "invalid", message: "0: refused on a production connection" }));
  expect(h.result.current.problems).toEqual([{ line: 1, text: "refused on a production connection" }]);
  expect(h.result.current.nothingSent).toBe(true);
  // A session that could not be opened: `console_run` was never called.
  act(() => useWorkspaces.getState().updateTab(WS, TAB, { sqlSessionId: null }));
  vi.mocked(ipc.sqlSessionOpen).mockRejectedValueOnce({ kind: "connection", message: "refused" });
  await start(h, ["GET a"]);
  expect(h.result.current.problems).toEqual([{ line: null, text: S.runFailed("refused") }]);
  expect(h.result.current.nothingSent).toBe(true);
  expect(h.result.current.running).toBe(false);
});

test("confirmation_flow_sends_confirmed", async () => {
  classes = { SET: "write", FLUSHDB: "admin" };
  const h = mount();
  const typed = ["GET a", "SET a 1", "", "FLUSHDB"];
  // The backend refuses the unconfirmed batch and names the lines to confirm by index.
  vi.mocked(ipc.consoleRun).mockImplementationOnce(async (_sid, _lines, confirmed) => {
    expect(confirmed).toBe(false);
    throw { kind: "confirmationRequired", message: "1,2" };
  });
  await start(h, typed, 4);
  const pending = h.result.current.pending;
  expect(h.result.current.running).toBe(false);
  expect(h.result.current.entries).toEqual([]);
  expect(pending).toMatchObject({
    sent: ["GET a", "SET a 1", "FLUSHDB"],
    flagged: [1, 2],
    dangerous: [2],
    batch: [
      { text: "GET a", line: 4 },
      { text: "SET a 1", line: 5 },
      { text: "FLUSHDB", line: 7 },
    ],
  });
  expect(calls).toHaveLength(0);

  // Confirmed with the editor unchanged: the very same list goes again, with `confirmed`.
  const editor = ["", "", "", ...typed];
  await act(async () => h.result.current.confirm(editor));
  expect(calls).toHaveLength(1);
  expect(calls[0].confirmed).toBe(true);
  expect(calls[0].lines).toBe(pending?.sent);
  expect(h.result.current.pending).toBeNull();
  // The lines were checked once: the confirmed run asks nothing again.
  expect(ipc.consoleCheck).toHaveBeenCalledTimes(1);
  emit(calls[0], ok(0), ok(1), ok(2), done());
  expect(h.result.current.entries.map((e) => e.line)).toEqual([4, 5, 7]);
});

async function askConfirmation(h: ReturnType<typeof mount>, lines: string[], firstLine = 1) {
  vi.mocked(ipc.consoleRun).mockImplementationOnce(async () => {
    throw { kind: "confirmationRequired", message: "0" };
  });
  await start(h, lines, firstLine);
  expect(h.result.current.pending).not.toBeNull();
}

test("a_confirmation_is_void_when_the_editor_changed", async () => {
  classes = { DEL: "write" };
  const h = mount();
  for (const changed of [
    ["DEL other", "GET a"], // the confirmed line was edited
    ["", "DEL a", "GET a"], // it moved to another line
    ["DEL a "], // a space more
    [], // the text was cleared
  ]) {
    await askConfirmation(h, ["DEL a", "GET a"]);
    await act(async () => h.result.current.confirm(changed));
    expect(calls, JSON.stringify(changed)).toHaveLength(0);
    expect(h.result.current.pending).toBeNull();
    expect(h.result.current.running).toBe(false);
    expect(h.result.current.problems).toEqual([{ line: null, text: S.confirmationVoid }]);
    // A void confirmation cannot be used again.
    await act(async () => h.result.current.confirm(["DEL a", "GET a"]));
    expect(calls).toHaveLength(0);
  }
  // A change on a line that is not part of the batch does not void it.
  await askConfirmation(h, ["DEL a", "GET a"]);
  await act(async () => h.result.current.confirm(["DEL a", "GET a", "# a note typed meanwhile"]));
  expect(calls).toHaveLength(1);
  expect(calls[0]).toMatchObject({ lines: ["DEL a", "GET a"], confirmed: true });
});

test("a_dismissed_confirmation_runs_nothing", async () => {
  const h = mount();
  await askConfirmation(h, ["DEL a"]);
  act(() => h.result.current.dismiss());
  expect(h.result.current.pending).toBeNull();
  await act(async () => h.result.current.confirm(["DEL a"]));
  expect(calls).toHaveLength(0);
});

test("refused_line_shows_error_and_sends_nothing", async () => {
  classes = { AUTH: "refused", MONITOR: "refused", SET: "write" };
  reasons = { AUTH: "TableMax signs the console's connection in", MONITOR: "MONITOR is not available in the console" };
  const h = mount();
  await start(h, ["SET a 1", "", "AUTH hunter2", "MONITOR"], 20);
  expect(h.result.current.problems).toEqual([
    { line: 22, text: reasons.AUTH },
    { line: 23, text: reasons.MONITOR },
  ]);
  expect(h.result.current.running).toBe(false);
  // Nothing was sent, not even the write before the refused lines; no connection was opened.
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  expect(ipc.consoleRun).not.toHaveBeenCalled();
  expect(h.result.current.pending).toBeNull();
  // And nothing can release it: there is no confirmation to give.
  await act(async () => h.result.current.confirm(["SET a 1", "", "AUTH hunter2", "MONITOR"]));
  expect(ipc.consoleRun).not.toHaveBeenCalled();
  // The typed line is nowhere in the console's state.
  expect(JSON.stringify(state())).not.toContain("hunter2");
});

test("a_run_the_backend_refuses_cannot_be_confirmed", async () => {
  // The check lets the line through (an admin command), the run's guard refuses it on prod.
  classes = { FLUSHDB: "admin" };
  vi.mocked(ipc.consoleRun).mockImplementation(async () => {
    throw { kind: "invalid", message: "1: dangerous command refused on a production connection while safe mode is on" };
  });
  const h = mount();
  await start(h, ["GET a", "FLUSHDB"], 3);
  expect(h.result.current.problems).toEqual([
    { line: 4, text: "dangerous command refused on a production connection while safe mode is on" },
  ]);
  expect(h.result.current.pending).toBeNull();
  expect(h.result.current.entries).toEqual([]);
  await act(async () => h.result.current.confirm(["", "", "GET a", "FLUSHDB"]));
  // One call, unconfirmed, refused: never a second one with `confirmed`.
  expect(ipc.consoleRun).toHaveBeenCalledTimes(1);
  expect(vi.mocked(ipc.consoleRun).mock.calls[0][2]).toBe(false);

  // A confirmed run the backend still refuses is not asked about again.
  vi.mocked(ipc.consoleRun).mockReset();
  vi.mocked(ipc.consoleRun).mockImplementationOnce(async () => {
    throw { kind: "confirmationRequired", message: "0" };
  });
  vi.mocked(ipc.consoleRun).mockImplementation(async () => {
    throw { kind: "confirmationRequired", message: "0" };
  });
  await start(h, ["FLUSHDB"]);
  await act(async () => h.result.current.confirm(["FLUSHDB"]));
  expect(ipc.consoleRun).toHaveBeenCalledTimes(2);
  expect(h.result.current.pending).toBeNull();
  expect(h.result.current.problems).toHaveLength(1);
});

test("a_malformed_line_is_reported_on_its_editor_line", async () => {
  vi.mocked(ipc.consoleCheck).mockRejectedValue({ kind: "invalid", message: "1: unbalanced quotes" });
  const h = mount();
  await start(h, ["GET a", "# c", 'AUTH "hunter2'], 7);
  expect(h.result.current.problems).toEqual([{ line: 9, text: "unbalanced quotes" }]);
  expect(ipc.consoleRun).not.toHaveBeenCalled();
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  expect(JSON.stringify(state())).not.toContain("hunter2");
});

test("an_answer_that_decides_nothing_sends_nothing", async () => {
  const h = mount();
  for (const answer of [
    [], // fewer checks than lines
    [{ class: "read", reason: null }, { class: "read", reason: null }, { class: "read", reason: null }],
    [{ class: "safe", reason: null }, { class: "read", reason: null }], // a class this version does not know
    [null, { class: "read", reason: null }],
    "ok",
  ]) {
    vi.mocked(ipc.consoleCheck).mockResolvedValueOnce(answer as unknown as CommandCheck[]);
    await start(h, ["GET a", "GET b"]);
    expect(h.result.current.problems, JSON.stringify(answer)).toEqual([{ line: null, text: S.checkMismatch }]);
    expect(h.result.current.running).toBe(false);
  }
  expect(ipc.consoleRun).not.toHaveBeenCalled();
  // A failed check (the backend is gone) is a failure, not a pass.
  vi.mocked(ipc.consoleCheck).mockRejectedValueOnce({ kind: "connection", message: "workspace closed" });
  await start(h, ["GET a"]);
  expect(h.result.current.problems).toEqual([{ line: null, text: S.runFailed("workspace closed") }]);
  expect(ipc.consoleRun).not.toHaveBeenCalled();
});

test("many_refused_lines_are_counted_not_listed", async () => {
  classes = { AUTH: "refused" };
  const h = mount();
  await start(h, Array.from({ length: 500 }, () => "AUTH x"));
  expect(h.result.current.problems).toHaveLength(MAX_PROBLEMS + 1);
  expect(last(h.result.current.problems)).toEqual({ line: null, text: S.moreProblems(500 - MAX_PROBLEMS) });
});

test("a_failed_command_and_a_lost_connection", async () => {
  const h = mount();
  await start(h, ["GET a", "LPUSH a 1", "GET b"]);
  emit(
    calls[0],
    ok(0),
    { event: "commandFailed", data: { index: 1, error: { kind: "query", message: "WRONGTYPE \u001b[31mbad\nkey" } } },
    done(),
  );
  // The error is the server's text, made inert, on the command's line.
  expect(last(h.result.current.entries)).toMatchObject({
    kind: "error",
    line: 2,
    lines: ["(error) WRONGTYPE \\x1b[31mbad\\nkey"],
  });
  expect(h.result.current.announce).toBe(S.batchDone(2, 1));
  expect(sessionId()).toBe("s1");

  await start(h, ["GET a"]);
  emit(calls[1], { event: "commandFailed", data: { index: 0, error: { kind: "connectionLost", message: "connection lost" } } }, done());
  await act(async () => {});
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(sessionId()).toBeNull();
  expect(last(h.result.current.entries)).toMatchObject({ kind: "note", lines: [S.lostNote] });
  await start(h, ["GET a"]);
  expect(calls[2].sessionId).toBe("s2");
});

test("the_output_is_capped_and_says_what_it_dropped", async () => {
  const h = mount();
  const big: RespReply = {
    t: "array",
    v: { items: Array.from({ length: 9_998 }, () => ({ t: "int", v: 1 }) as RespReply), len: 9_998, truncated: false },
  };
  // Each reply is 9 999 rows (its head and its lines): the sixth pushes the first out.
  await start(h, Array.from({ length: 6 }, (_, i) => `LRANGE l${i} 0 -1`));
  emit(calls[0], ok(0, big), ok(1, big), ok(2, big), ok(3, big), ok(4, big));
  expect(h.result.current.dropped).toBe(0);
  emit(calls[0], ok(5, big), done());
  const s = h.result.current;
  expect(s.dropped).toBe(1);
  expect(s.entries).toHaveLength(5);
  expect(s.entries[0].line).toBe(2);
  expect(s.rows).toBeLessThanOrEqual(MAX_LOG_ROWS);
  expect(s.rows).toBe(s.entries.reduce((n, e) => n + e.lines.length + 1, 0));
  act(() => h.result.current.clear());
  expect(h.result.current).toMatchObject({ entries: [], rows: 0, chars: 0, dropped: 0 });
});

test("the_output_never_holds_a_typed_command", async () => {
  // A credential in an admin command the backend lets run once confirmed.
  classes = { ACL: "admin", CONFIG: "admin" };
  const h = mount();
  const typed = ["ACL SETUSER app on >s3cr3t-pw ~* +@all", "CONFIG SET requirepass s3cr3t-pw"];
  await askConfirmation(h, typed);
  await act(async () => h.result.current.confirm(typed));
  emit(calls[0], ok(0), ok(1), done());
  expect(h.result.current.entries).toHaveLength(2);
  const kept = { ...state(), pending: null };
  expect(JSON.stringify(kept)).not.toContain("s3cr3t-pw");
  expect(JSON.stringify(kept)).not.toContain("SETUSER");
  expect(outputText(TAB)).toBe([S.lineLabel(1), "OK", S.lineLabel(2), "OK"].join("\n"));
  // Once the run is over nothing of the batch is left: not even the pending confirmation.
  expect(state().pending).toBeNull();
  expect(JSON.stringify(state())).not.toContain("s3cr3t-pw");
});

test("a_closed_tab_takes_its_console_state_with_it", async () => {
  const h = mount();
  await start(h, ["GET a"]);
  emit(calls[0], ok(0));
  expect(state()).toBeDefined();
  act(() => useWorkspaces.setState({ workspaces: [workspace({ tabs: [], activeTabId: null })] }));
  expect(state()).toBeUndefined();
  // Its run is over for this console: a late event writes nothing.
  emit(calls[0], ok(0), done());
  expect(state()).toBeUndefined();
});

/** A mocked `console_run` that wants every `DEL` line confirmed. */
function confirmEveryDel() {
  vi.mocked(ipc.consoleRun).mockImplementation((sessionId, lines, confirmed, onEvent) => {
    const flagged = lines.flatMap((l, i) => (l.startsWith("DEL") ? [i] : []));
    if (!confirmed && flagged.length > 0) return Promise.reject({ kind: "confirmationRequired", message: flagged.join(",") });
    return new Promise<void>((resolve) => {
      calls.push({ sessionId, lines, confirmed, emit: onEvent, end: resolve });
    });
  });
}
const confirmedCalls = () => vi.mocked(ipc.consoleRun).mock.calls.filter((c) => c[2] === true);

test("a_confirmation_holds_every_line_it_asks_about_or_is_not_asked", async () => {
  confirmEveryDel();
  const h = mount();
  // 300 lines to confirm: all 300 are in the confirmation, and the confirmed call is those 300.
  const many = Array.from({ length: 300 }, (_, i) => `DEL key:${i + 1}`);
  await start(h, many);
  expect(h.result.current.pending?.flagged).toEqual(many.map((_, i) => i));
  expect(h.result.current.pending?.sent).toEqual(many);
  await act(async () => h.result.current.confirm(many));
  expect(calls).toHaveLength(1);
  expect(calls[0]).toMatchObject({ lines: many, confirmed: true });
  emit(calls[0], done());

  // More than can be listed: no confirmation at all, so nothing can be confirmed unseen.
  const tooMany = Array.from({ length: MAX_CONFIRM_LINES + 1 }, (_, i) => `DEL key:${i + 1}`);
  await start(h, tooMany);
  expect(h.result.current.pending).toBeNull();
  expect(h.result.current.problems).toEqual([{ line: null, text: S.confirmTooMany(MAX_CONFIRM_LINES + 1, MAX_CONFIRM_LINES) }]);
  expect(h.result.current.nothingSent).toBe(true);
  await act(async () => h.result.current.confirm(tooMany));
  expect(confirmedCalls()).toHaveLength(1);

  // A line too long to be shown whole (the backend takes 1 MiB): refused, on its line.
  const long = `DEL a ${"k".repeat(MAX_CONFIRM_LINE_CHARS)} prod:critical`;
  await start(h, ["GET a", long], 7);
  expect(h.result.current.pending).toBeNull();
  expect(h.result.current.problems).toEqual([{ line: 8, text: S.confirmLineTooLong(long.length, MAX_CONFIRM_LINE_CHARS) }]);
  // Lines that fit one by one but not together.
  const wide = Array.from({ length: 30 }, (_, i) => `DEL ${String(i).repeat(MAX_CONFIRM_LINE_CHARS / 2)}`.slice(0, MAX_CONFIRM_LINE_CHARS));
  expect(wide.reduce((n, l) => n + l.length, 0)).toBeGreaterThan(MAX_CONFIRM_CHARS);
  await start(h, wide);
  expect(h.result.current.pending).toBeNull();
  expect(h.result.current.problems).toEqual([{ line: null, text: S.confirmTooLong }]);
  expect(confirmedCalls()).toHaveLength(1);
  // A long line that needs no confirmation does not stand in the way.
  await start(h, [`GET ${"k".repeat(MAX_CONFIRM_LINE_CHARS * 2)}`, "DEL a"]);
  expect(h.result.current.pending?.flagged).toEqual([1]);

  // An answer that names no line readably asks about every line (and the cap counts them all).
  vi.mocked(ipc.consoleRun).mockRejectedValueOnce({ kind: "confirmationRequired", message: "all of them" });
  act(() => h.result.current.dismiss());
  await start(h, ["GET a", "GET b"]);
  expect(h.result.current.pending?.flagged).toEqual([0, 1]);
});
