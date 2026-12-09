import { completionStatus, currentCompletions, startCompletion } from "@codemirror/autocomplete";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { readFileSync, readdirSync } from "node:fs";
import { join, posix } from "node:path";
import { useState } from "react";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR } from "../../lib/tooltip";
import type { CellValue, StatementOutcome, Widget, WidgetOptions } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { type Workspace, sqlCapabilities } from "../../stores/workspaces";
import { testWidget } from "../../test/boards";
import { MAX_COLUMN_CHARS, MAX_NAME_CHARS, MAX_SQL_BYTES, MAX_VALUE_COLUMNS, MAX_WIDGETS } from "./limits";
import { WidgetEditor, type WidgetEditorProps, lengthCap } from "./WidgetEditor";
import type { WidgetBodyProps } from "./widgets/WidgetBody";

vi.mock("../../lib/ipc");

// CodeMirror measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

/** Most tests read what the preview is given; `body.real` draws Task 9's body. */
const body = vi.hoisted(() => ({ real: false, props: null as unknown }));
vi.mock("./widgets/WidgetBody", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./widgets/WidgetBody")>();
  return {
    ...actual,
    WidgetBody: (p: WidgetBodyProps) => {
      body.props = p;
      return body.real ? <actual.WidgetBody {...p} /> : <div data-testid="body" />;
    },
  };
});
const bodyProps = () => body.props as WidgetBodyProps;

const S = strings.widgetEditor;
/** The backend's refusal of a statement that is not one read (`boards::NOT_A_READ`). */
const NOT_A_READ = "a widget runs one read statement (SELECT, WITH, SHOW, EXPLAIN…)";
const cp = (...points: number[]) => String.fromCodePoint(...points);
const RLO = cp(0x202e);

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "Shop",
  color: "swatch-1",
  envTag: "prod",
  dialect: "postgres",
  kind: "postgres",
  capabilities: sqlCapabilities("postgres"),
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});

const options = (o: Partial<WidgetOptions> = {}): WidgetOptions => ({
  labelColumn: null,
  valueColumns: [],
  xAxis: "column",
  ...o,
});
const int = (v: number): CellValue => ({ t: "int", v });
const text = (v: string): CellValue => ({ t: "text", v });
const outcome = (columns: string[], rows: CellValue[][] = []): StatementOutcome => ({
  result: { columns: columns.map((name) => ({ name, typeName: "int4" })), rows, truncated: false },
  rowsAffected: null,
  elapsedMs: 1,
});

beforeEach(() => {
  vi.resetAllMocks();
  body.real = false;
  body.props = null;
  useCatalog.setState({ catalogs: {}, errors: {}, loading: {} });
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] });
});

function open(props: Partial<WidgetEditorProps> = {}) {
  const run = vi.fn<WidgetEditorProps["run"]>().mockResolvedValue(outcome(["n"], [[int(42)]]));
  const onSave = vi.fn<WidgetEditorProps["onSave"]>();
  const onCancel = vi.fn();
  const utils = render(
    <WidgetEditor
      workspace={workspace()}
      initial={testWidget("w1", { title: "Orders", kind: "bar" })}
      title="Edit Widget"
      confirmEach={false}
      run={run}
      onSave={onSave}
      onCancel={onCancel}
      {...props}
    />,
  );
  return { run, onSave, onCancel, ...utils };
}

/** The editor's dialog (a confirmation over it is another one). */
const dialog = () => document.querySelector('form[role="dialog"]') as HTMLFormElement;
const titleField = () => screen.getByRole("textbox", { name: S.titleLabel }) as HTMLInputElement;
const queryField = () => screen.getByRole("textbox", { name: S.queryLabel });
const saveButton = () => screen.getByRole("button", { name: S.save });
/** "Run", or "Running…" while a preview is in flight. */
const runButton = () =>
  within(dialog())
    .getAllByRole("button")
    .find((b) => b.textContent === S.run || b.textContent === S.running) as HTMLElement;
const view = () => {
  const v = EditorView.findFromDOM(document.querySelector(".cm-content") as HTMLElement);
  if (!v) throw new Error("no editor");
  return v;
};
const sqlText = () => view().state.doc.toString();
const setSql = (sql: string) =>
  act(() => {
    const v = view();
    v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: sql }, selection: { anchor: sql.length } });
  });
const pressInEditor = (init: KeyboardEventInit & { keyCode: number }) => {
  let taken = false;
  act(() => {
    taken = !fireEvent.keyDown(view().contentDOM, init);
  });
  return taken;
};
const ENTER = { key: "Enter", code: "Enter", keyCode: 13 };
const ESCAPE = { key: "Escape", code: "Escape", keyCode: 27 };
/** The elements a field names with `aria-describedby`. */
const describers = (el: Element) =>
  (el.getAttribute("aria-describedby") ?? "")
    .split(/\s+/)
    .map((id) => document.getElementById(id))
    .filter((e): e is HTMLElement => e !== null);
const describedBy = (el: Element, textPart: string) => describers(el).some((d) => d.textContent?.includes(textPart));
const isOff = (el: Element) => el.getAttribute("aria-disabled") === "true";
const linux = () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
};
const deferred = <T,>() => {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

// ---- The plan's tests ----

test("edits_fields_and_saves_a_widget", async () => {
  const initial = testWidget("w1", { title: "Widget 1", kind: "value", layout: { x: 3, y: 4, w: 3, h: 2 } });
  const { onSave } = open({ initial });
  expect(screen.getByRole("dialog", { name: "Edit Widget" })).toBe(dialog());
  expect(dialog()).toHaveAttribute("aria-modal", "true");
  await userEvent.clear(titleField());
  await userEvent.type(titleField(), "  Orders per day ");
  await userEvent.click(screen.getByRole("radio", { name: S.kind.table }));
  await userEvent.selectOptions(screen.getByRole("combobox", { name: S.refreshLabel }), S.refreshEvery(300));
  setSql("select * from orders\n");
  await userEvent.click(saveButton());
  expect(onSave).toHaveBeenCalledTimes(1);
  expect(onSave).toHaveBeenCalledWith({
    id: "w1",
    title: "Orders per day",
    kind: "table",
    // The query is the user's text, untouched.
    sql: "select * from orders\n",
    refreshSecs: 300,
    layout: { x: 3, y: 4, w: 3, h: 2 },
    options: options(),
  } satisfies Widget);
});

test("run_previews_with_the_widget_body", async () => {
  body.real = true;
  const { run } = open({ initial: testWidget("w1", { kind: "value", sql: "select count(*) as n from orders" }) });
  expect(screen.getByText(S.previewEmpty)).toBeInTheDocument();
  await userEvent.click(runButton());
  // Through `run` (the board's read-only path), unconfirmed: the backend decides.
  expect(run).toHaveBeenCalledWith("select count(*) as n from orders", false);
  expect(await within(screen.getByRole("region", { name: S.previewLabel })).findByText("42")).toBeInTheDocument();
  expect(screen.queryByText(S.previewEmpty)).toBeNull();
  // The dialog itself reaches no query command.
  expect(ipc.sqlExecute).not.toHaveBeenCalled();
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  expect(ipc.boardSave).not.toHaveBeenCalled();
  // An edit after the run: the preview says it is of an earlier text.
  setSql("select 2");
  expect(screen.getByText(S.previewStale)).toBeInTheDocument();
});

test("columns_pickers_follow_the_preview", async () => {
  const { run, onSave } = open();
  run.mockResolvedValue(outcome(["day", "orders", "returns"], [[text("mon"), int(4), int(1)]]));
  const labelSelect = () => screen.getByRole("combobox", { name: S.labelColumn });
  // No result yet: nothing to choose from, and the dialog says how to get the list.
  expect(screen.getByText(S.columnsHint)).toBeInTheDocument();
  expect(within(labelSelect()).getAllByRole("option").map((o) => o.textContent)).toEqual([S.automatic]);
  expect(screen.queryAllByRole("checkbox")).toHaveLength(0);

  await userEvent.click(runButton());
  await screen.findByTestId("body");
  expect(screen.queryByText(S.columnsHint)).toBeNull();
  expect(within(labelSelect()).getAllByRole("option").map((o) => o.textContent)).toEqual([
    S.automatic,
    "day",
    "orders",
    "returns",
  ]);
  await userEvent.selectOptions(labelSelect(), "day");
  await userEvent.click(screen.getByRole("checkbox", { name: "returns" }));
  await userEvent.click(screen.getByRole("checkbox", { name: "orders" }));
  // The preview follows the choices without another run.
  expect(bodyProps().widget.options).toEqual(options({ labelColumn: "day", valueColumns: ["returns", "orders"] }));
  expect(run).toHaveBeenCalledTimes(1);
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[0][0].options).toEqual(options({ labelColumn: "day", valueColumns: ["returns", "orders"] }));
});

test("chosen_columns_the_result_lacks_stay_listed: and the dialog says what the widget does with them", async () => {
  const initial = testWidget("w1", { kind: "bar", options: options({ labelColumn: "day", valueColumns: ["gone"] }) });
  const { run, onSave } = open({ initial });
  // Before any run they are shown as chosen, so that they can be seen and taken out.
  expect(screen.getByRole("combobox", { name: S.labelColumn })).toHaveDisplayValue("day");
  expect(screen.getByRole("checkbox", { name: "gone" })).toBeChecked();
  // What happens to a missing column is the widget body's doing (Task 9): said, not redone.
  const group = screen.getByRole("group", { name: S.valueColumns });
  expect(describedBy(group, S.missingHint)).toBe(true);

  run.mockResolvedValue(outcome(["day", "orders"], [[text("mon"), int(4)]]));
  await userEvent.click(runButton());
  await screen.findByTestId("body");
  expect(screen.getByRole("checkbox", { name: S.notInResult("gone") })).toBeChecked();
  // A name is only a shape here: it is saved as chosen, the result is known at run time.
  await userEvent.click(screen.getByRole("checkbox", { name: "orders" }));
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[0][0].options.valueColumns).toEqual(["gone", "orders"]);
});

test("x_axis_only_for_line", async () => {
  const initial = testWidget("w1", { kind: "bar", options: options({ labelColumn: "day", valueColumns: ["a"] }) });
  const { onSave } = open({ initial });
  expect(screen.queryByRole("combobox", { name: S.xAxisLabel })).toBeNull();
  await userEvent.click(screen.getByRole("radio", { name: S.kind.line }));
  const xAxis = screen.getByRole("combobox", { name: S.xAxisLabel });
  expect(xAxis).toHaveDisplayValue(S.xAxisColumn);
  // Bar to line keeps the columns.
  expect(screen.getByRole("combobox", { name: S.labelColumn })).toHaveDisplayValue("day");

  await userEvent.selectOptions(xAxis, S.xAxisRefreshTime);
  // The time is on X: no label column.
  expect(screen.queryByRole("combobox", { name: S.labelColumn })).toBeNull();
  expect(screen.getByText(S.xAxisRefreshTimeHint)).toBeInTheDocument();
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[0][0]).toMatchObject({ kind: "line", options: options({ valueColumns: ["a"], xAxis: "refreshTime" }) });

  // Back to a bar chart: "Time of refresh" does not apply and is cleared.
  await userEvent.click(screen.getByRole("radio", { name: S.kind.bar }));
  expect(screen.queryByRole("combobox", { name: S.xAxisLabel })).toBeNull();
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[1][0]).toMatchObject({ kind: "bar", options: options({ valueColumns: ["a"] }) });
});

test("changing_kind_clears_what_does_not_apply", async () => {
  const initial = testWidget("w1", { kind: "bar", options: options({ labelColumn: "day", valueColumns: ["a", "b"] }) });
  const { onSave } = open({ initial });
  // A value widget shows one value column: a single choice, the first one kept.
  await userEvent.click(screen.getByRole("radio", { name: S.kind.value }));
  expect(screen.getByRole("combobox", { name: S.valueColumn })).toHaveDisplayValue("a");
  expect(screen.queryAllByRole("checkbox")).toHaveLength(0);
  // A table has no column choice at all.
  await userEvent.click(screen.getByRole("radio", { name: S.kind.table }));
  expect(screen.queryByRole("region", { name: S.columnsLabel })).toBeNull();
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[0][0]).toMatchObject({ kind: "table", options: options() });
});

test("write_statement_error_is_shown", async () => {
  const { run, onSave } = open();
  run.mockRejectedValue({ kind: "invalid", message: NOT_A_READ });
  setSql("delete from orders");
  await userEvent.click(runButton());
  const alert = await screen.findByRole("alert");
  // The backend's reason, next to the query and read with it.
  expect(alert).toHaveTextContent(S.previewRefused(NOT_A_READ));
  expect(describers(queryField()).some((d) => d.contains(alert))).toBe(true);
  expect(queryField()).toHaveAttribute("aria-invalid", "true");
  // The text is the user's: kept as typed.
  expect(sqlText()).toBe("delete from orders");
  expect(screen.queryByTestId("body")).toBeNull();
  // The dialog never rules on a query itself: Save stays on, and the save is the backend's to refuse.
  expect(isOff(saveButton())).toBe(false);
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[0][0].sql).toBe("delete from orders");
});

test("save_off_without_title_or_sql", async () => {
  const { onSave } = open();
  expect(isOff(saveButton())).toBe(false);
  await userEvent.clear(titleField());
  expect(isOff(saveButton())).toBe(true);
  expect(saveButton()).toHaveAttribute(TIP_ATTR, S.titleEmpty);
  expect(describedBy(saveButton(), S.titleEmpty)).toBe(true);
  expect(titleField()).toHaveAttribute("aria-invalid", "true");
  expect(describedBy(titleField(), S.titleEmpty)).toBe(true);
  await userEvent.click(saveButton());
  await userEvent.type(titleField(), "{Enter}");
  expect(onSave).not.toHaveBeenCalled();

  await userEvent.type(titleField(), "Orders");
  expect(isOff(saveButton())).toBe(false);
  setSql("  \n ");
  expect(isOff(saveButton())).toBe(true);
  expect(saveButton()).toHaveAttribute(TIP_ATTR, S.sqlEmpty);
  expect(describedBy(queryField(), S.sqlEmpty)).toBe(true);
  // Nothing to run either.
  expect(isOff(runButton())).toBe(true);
  await userEvent.click(saveButton());
  expect(onSave).not.toHaveBeenCalled();
});

test("a_new_widget_does_not_open_on_errors: an empty field says so once the user has been in it", async () => {
  open({ initial: testWidget("w1", { title: "", sql: "" }) });
  expect(isOff(saveButton())).toBe(true);
  expect(screen.queryByRole("alert")).toBeNull();
  await userEvent.tab();
  expect(screen.getByRole("alert")).toHaveTextContent(S.titleEmpty);
});

test("escape_cancels", async () => {
  const { onCancel } = open();
  await userEvent.keyboard("{Escape}");
  // Nothing changed: no question.
  expect(onCancel).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole("dialog", { name: S.discardTitle })).toBeNull();
});

test("cancel_closes: the Cancel button, like Escape", async () => {
  const { onCancel } = open();
  await userEvent.click(screen.getByRole("button", { name: S.cancel }));
  expect(onCancel).toHaveBeenCalledTimes(1);
});

test("confirm_all_asks_before_preview", async () => {
  const { run, onCancel } = open({ confirmEach: true, initial: testWidget("w1", { sql: "select count(*) from orders" }) });
  await userEvent.click(runButton());
  // Nothing is sent before the answer.
  expect(run).not.toHaveBeenCalled();
  const confirm = screen.getByRole("dialog", { name: strings.safety.dialogTitle });
  expect(within(confirm).getByText("select count(*) from orders")).toBeInTheDocument();
  expect(within(confirm).getByText(strings.safety.dialogIntro("Shop", "PROD"))).toBeInTheDocument();
  // Escape answers the confirmation only: the editor stays, nothing ran.
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog", { name: strings.safety.dialogTitle })).toBeNull();
  expect(dialog()).toBeInTheDocument();
  expect(run).not.toHaveBeenCalled();
  expect(onCancel).not.toHaveBeenCalled();

  await userEvent.click(runButton());
  await userEvent.click(
    within(screen.getByRole("dialog", { name: strings.safety.dialogTitle })).getByRole("button", {
      name: strings.safety.confirmRun,
    }),
  );
  expect(run).toHaveBeenCalledTimes(1);
  expect(run).toHaveBeenCalledWith("select count(*) from orders", true);
  expect(await screen.findByTestId("body")).toBeInTheDocument();
});

test("mod_enter_runs_the_preview", async () => {
  linux();
  const { run, onSave } = open({ initial: testWidget("w1", { sql: "select 1" }) });
  // The editor's run key, inside its own dialog.
  expect(pressInEditor({ ...ENTER, ctrlKey: true })).toBe(true);
  expect(run).toHaveBeenCalledTimes(1);
  expect(run).toHaveBeenCalledWith("select 1", false);
  await screen.findByTestId("body");
  // Held down: once.
  pressInEditor({ ...ENTER, ctrlKey: true, repeat: true });
  expect(run).toHaveBeenCalledTimes(1);
  expect(onSave).not.toHaveBeenCalled();
});

// ---- The query is the backend's to judge ----

test("backend_confirmation_is_asked_then_sent_confirmed: also when the dialog did not expect it", async () => {
  const { run } = open({ confirmEach: false });
  run.mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  await userEvent.click(runButton());
  const confirm = await screen.findByRole("dialog", { name: strings.safety.dialogTitle });
  expect(run).toHaveBeenCalledTimes(1);
  expect(run).toHaveBeenLastCalledWith("select 1", false);
  await userEvent.click(within(confirm).getByRole("button", { name: strings.safety.confirmRun }));
  expect(run).toHaveBeenCalledTimes(2);
  expect(run).toHaveBeenLastCalledWith("select 1", true);
  expect(await screen.findByTestId("body")).toBeInTheDocument();
  expect(screen.queryByRole("alert")).toBeNull();
});

test("a_cancelled_preview_is_ignored: the board tab was left (issue #260's note from Task 7)", async () => {
  const { run } = open();
  run.mockRejectedValue({ kind: "cancelled", message: "query cancelled" });
  await userEvent.click(runButton());
  await waitFor(() => expect(isOff(runButton())).toBe(false));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByText(S.previewEmpty)).toBeInTheDocument();
});

test("a_failed_preview_shows_the_database_message_and_keeps_the_columns", async () => {
  const { run } = open();
  run.mockResolvedValueOnce(outcome(["day", "orders"], [[text("mon"), int(4)]]));
  await userEvent.click(runButton());
  await screen.findByTestId("body");
  const pending = deferred<StatementOutcome>();
  run.mockReturnValueOnce(pending.promise);
  await userEvent.click(runButton());
  // In flight: said, and Run is off (one preview at a time).
  expect(screen.getByRole("status")).toHaveTextContent(S.running);
  expect(isOff(runButton())).toBe(true);
  await userEvent.click(runButton());
  expect(run).toHaveBeenCalledTimes(2);
  await act(async () => pending.reject({ kind: "query", message: 'relation "orders" does not exist' }));
  expect(screen.getByRole("alert")).toHaveTextContent(S.previewFailed('relation "orders" does not exist'));
  expect(screen.queryByTestId("body")).toBeNull();
  expect(screen.getByRole("checkbox", { name: "orders" })).toBeInTheDocument();
  expect(isOff(runButton())).toBe(false);
});

test("save_refusal_is_shown_next_to_the_query_and_keeps_the_text", async () => {
  const { onSave } = open();
  const refusal = `widget "Orders": ${NOT_A_READ}`;
  onSave.mockRejectedValue({ kind: "invalid", message: refusal });
  setSql("select 1 into outfile '/tmp/x'");
  await userEvent.click(saveButton());
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(S.saveFailed(refusal));
  expect(describers(queryField()).some((d) => d.contains(alert))).toBe(true);
  expect(queryField()).toHaveAttribute("aria-invalid", "true");
  expect(sqlText()).toBe("select 1 into outfile '/tmp/x'");
  expect(titleField()).toHaveValue("Orders");
  // On again: the user corrects the text and saves once more.
  expect(isOff(saveButton())).toBe(false);
  onSave.mockResolvedValue(undefined);
  setSql("select 1");
  await userEvent.click(saveButton());
  expect(onSave).toHaveBeenCalledTimes(2);
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
});

test("save_in_flight_turns_save_off_and_a_failure_turns_it_back_on_with_the_reason", async () => {
  const pending = deferred<void>();
  const { onSave, onCancel } = open();
  onSave.mockReturnValueOnce(pending.promise);
  await userEvent.type(titleField(), " 2");
  await userEvent.click(saveButton());
  const saving = screen.getByRole("button", { name: S.saving });
  expect(isOff(saving)).toBe(true);
  expect(saving).toHaveAttribute("aria-busy", "true");
  // Nothing else goes out.
  await userEvent.click(saving);
  fireEvent.submit(dialog());
  expect(onSave).toHaveBeenCalledTimes(1);
  // Cancel does not drop the changes behind the user's back: it says the save has not answered.
  await userEvent.click(screen.getByRole("button", { name: S.cancel }));
  const question = screen.getByRole("dialog", { name: S.leaveSavingTitle });
  expect(within(question).getByText(S.leaveSavingBody)).toBeInTheDocument();
  await userEvent.click(within(question).getByRole("button", { name: S.leaveSavingCancel }));
  expect(screen.queryByRole("dialog", { name: S.leaveSavingTitle })).toBeNull();
  expect(onCancel).not.toHaveBeenCalled();

  await act(async () => pending.reject({ kind: "io", message: "boards: disk full" }));
  expect(screen.getByRole("alert")).toHaveTextContent(S.saveFailed("boards: disk full"));
  expect(isOff(saveButton())).toBe(false);
  expect(titleField()).toHaveValue("Orders 2");
  await userEvent.click(saveButton());
  expect(onSave).toHaveBeenCalledTimes(2);
});

test("a_save_that_never_answers_can_be_left: Cancel and Escape still close the dialog", async () => {
  vi.useFakeTimers();
  onTestFinished(() => {
    vi.useRealTimers();
  });
  const { onSave, onCancel } = open();
  // A promise that never settles: a backend that never answers.
  onSave.mockReturnValue(new Promise<void>(() => {}));
  fireEvent.change(titleField(), { target: { value: "Orders 2" } });
  fireEvent.click(saveButton());
  expect(onSave).toHaveBeenCalledTimes(1);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(60 * 60 * 1000);
  });
  // An hour later the save is still out, and the dialog is not a trap.
  expect(screen.getByRole("button", { name: S.saving })).toBeInTheDocument();
  const cancel = screen.getByRole("button", { name: S.cancel });
  expect(isOff(cancel)).toBe(false);
  expect(cancel).toBeEnabled();

  // Escape asks; Escape again goes back to waiting.
  fireEvent.keyDown(titleField(), ESCAPE);
  expect(screen.getByRole("dialog", { name: S.leaveSavingTitle })).toBeInTheDocument();
  fireEvent.keyDown(document.activeElement ?? document.body, ESCAPE);
  expect(screen.queryByRole("dialog", { name: S.leaveSavingTitle })).toBeNull();
  expect(onCancel).not.toHaveBeenCalled();

  // Cancel, then "Close Anyway": closed, and nothing is sent again.
  fireEvent.click(cancel);
  fireEvent.click(
    within(screen.getByRole("dialog", { name: S.leaveSavingTitle })).getByRole("button", {
      name: S.leaveSavingConfirm,
    }),
  );
  expect(onCancel).toHaveBeenCalledTimes(1);
  expect(onSave).toHaveBeenCalledTimes(1);
});

test("an_answer_that_comes_while_the_user_is_asked_takes_the_question_away", async () => {
  const pending = deferred<void>();
  const { onSave, onCancel } = open();
  onSave.mockReturnValueOnce(pending.promise);
  await userEvent.type(titleField(), " 2");
  await userEvent.click(saveButton());
  await userEvent.keyboard("{Escape}");
  expect(screen.getByRole("dialog", { name: S.leaveSavingTitle })).toBeInTheDocument();
  await act(async () => pending.reject({ kind: "io", message: "boards: disk full" }));
  // The save answered: there is nothing left to wait for, and the reason is on screen.
  expect(screen.queryByRole("dialog", { name: S.leaveSavingTitle })).toBeNull();
  expect(screen.getByRole("alert")).toHaveTextContent(S.saveFailed("boards: disk full"));
  expect(onCancel).not.toHaveBeenCalled();
  expect(titleField()).toHaveValue("Orders 2");
});

test("a_late_answer_after_the_dialog_closed_is_ignored", async () => {
  const pending = deferred<void>();
  const errors = vi.spyOn(console, "error").mockImplementation(() => {});
  onTestFinished(() => errors.mockRestore());
  const { onSave, onCancel, unmount } = open();
  onSave.mockReturnValueOnce(pending.promise);
  await userEvent.type(titleField(), " 2");
  await userEvent.click(saveButton());
  await userEvent.click(screen.getByRole("button", { name: S.cancel }));
  await userEvent.click(screen.getByRole("button", { name: S.leaveSavingConfirm }));
  expect(onCancel).toHaveBeenCalledTimes(1);
  unmount();
  await act(async () => pending.reject({ kind: "io", message: "too late" }));
  expect(errors).not.toHaveBeenCalled();
});

test("a_refusal_that_is_not_this_widgets_is_shown_by_the_buttons: the query is not marked", async () => {
  const { onSave } = open();
  for (const refusal of [
    `widget "Revenue": ${NOT_A_READ}`,
    'widgets "Orders" and "Revenue" overlap',
    "a board holds at most 50 widgets",
  ]) {
    onSave.mockRejectedValueOnce({ kind: "invalid", message: refusal });
    await userEvent.type(titleField(), "{Backspace}s");
    await userEvent.click(saveButton());
    const alert = await screen.findByRole("alert");
    expect(alert, refusal).toHaveTextContent(S.saveFailed(refusal));
    // Not under the query, and the query is not called invalid for another widget's fault.
    expect(describers(queryField()).some((d) => d.contains(alert)), refusal).toBe(false);
    expect(queryField()).not.toHaveAttribute("aria-invalid");
    expect(isOff(saveButton())).toBe(false);
  }
  expect(titleField()).toHaveValue("Orders");
});

test("enter_held_down_submits_once", async () => {
  const { onSave } = open();
  titleField().focus();
  // A repeat of Enter presses nothing (its default action is taken away).
  expect(fireEvent.keyDown(titleField(), { ...ENTER, repeat: true })).toBe(false);
  expect(fireEvent.keyDown(saveButton(), { ...ENTER, repeat: true })).toBe(false);
  // Enter with a modifier is not a submit either.
  expect(fireEvent.keyDown(titleField(), { ...ENTER, ctrlKey: true })).toBe(false);
  expect(onSave).not.toHaveBeenCalled();

  // One press saves; whatever comes before the answer is dropped.
  await userEvent.type(titleField(), "{Enter}");
  fireEvent.submit(dialog());
  fireEvent.submit(dialog());
  expect(onSave).toHaveBeenCalledTimes(1);
  // Saved, and the caller has not closed the dialog yet: still nothing to send twice.
  await act(async () => {});
  fireEvent.submit(dialog());
  expect(onSave).toHaveBeenCalledTimes(1);
  expect(isOff(saveButton())).toBe(true);
  expect(saveButton()).toHaveAttribute(TIP_ATTR, S.saved);
  // A change is something new to save.
  await userEvent.type(titleField(), "!");
  expect(isOff(saveButton())).toBe(false);
  await userEvent.click(saveButton());
  expect(onSave).toHaveBeenCalledTimes(2);
});

// ---- Keys: the editor's and the dialog's ----

test("enter_in_the_query_is_a_line_break_never_a_submit", async () => {
  const { onSave, run } = open({ initial: testWidget("w1", { sql: "select 1" }) });
  act(() => view().dispatch({ selection: { anchor: 8 } }));
  expect(pressInEditor(ENTER)).toBe(true);
  expect(sqlText()).toBe("select 1\n");
  // What reaches the form from the editor is left alone.
  fireEvent.keyDown(view().contentDOM, { ...ENTER, repeat: true });
  expect(onSave).not.toHaveBeenCalled();
  expect(run).not.toHaveBeenCalled();
});

test("escape_closes_the_completion_first_then_asks_before_discarding", async () => {
  vi.mocked(ipc.catalogGet).mockResolvedValue({
    schema: "public",
    tables: [{ name: "orders", kind: "table", columns: [] }],
  });
  const { onCancel } = open({ initial: testWidget("w1", { sql: "select * from x" }) });
  // The completion is the workspace's: its connection, its current schema.
  await waitFor(() => expect(ipc.catalogGet).toHaveBeenCalledWith("w1", "public", false));
  await waitFor(() => expect(useCatalog.getState().catalogs.w1?.public).toBeDefined());
  setSql("select * from ord");
  act(() => {
    view().focus();
    startCompletion(view());
  });
  await waitFor(() => expect(completionStatus(view().state)).toBe("active"));
  expect(currentCompletions(view().state).map((c) => c.label)).toContain("orders");

  // First Escape: the list closes, the dialog does not move.
  expect(pressInEditor(ESCAPE)).toBe(true);
  expect(completionStatus(view().state)).toBeNull();
  expect(onCancel).not.toHaveBeenCalled();
  expect(screen.queryByRole("dialog", { name: S.discardTitle })).toBeNull();

  // Second Escape: the widget changed, so the dialog asks.
  pressInEditor(ESCAPE);
  const question = screen.getByRole("dialog", { name: S.discardTitle });
  expect(within(question).getByText(S.discardBody)).toBeInTheDocument();
  expect(onCancel).not.toHaveBeenCalled();
  // "Keep Editing" (or Escape there) comes back to the text as typed.
  await userEvent.click(within(question).getByRole("button", { name: S.discardCancel }));
  expect(screen.queryByRole("dialog", { name: S.discardTitle })).toBeNull();
  expect(sqlText()).toBe("select * from ord");
  expect(onCancel).not.toHaveBeenCalled();

  await userEvent.click(screen.getByRole("button", { name: S.cancel }));
  await userEvent.click(
    within(screen.getByRole("dialog", { name: S.discardTitle })).getByRole("button", { name: S.discardConfirm }),
  );
  expect(onCancel).toHaveBeenCalledTimes(1);
});

test("escape_on_the_discard_question_keeps_editing", async () => {
  const { onCancel } = open();
  await userEvent.type(titleField(), " v2");
  await userEvent.keyboard("{Escape}");
  expect(screen.getByRole("dialog", { name: S.discardTitle })).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog", { name: S.discardTitle })).toBeNull();
  expect(onCancel).not.toHaveBeenCalled();
  expect(titleField()).toHaveValue("Orders v2");
});

test("escape_is_the_topmost_dialogs: a question that arrives over the editor from elsewhere keeps it open", async () => {
  const { onCancel, rerender } = open();
  const editor = (
    <WidgetEditor
      workspace={workspace()}
      initial={testWidget("w1", { title: "Orders", kind: "bar" })}
      title="Edit Widget"
      confirmEach={false}
      run={() => Promise.resolve(outcome([]))}
      onSave={() => {}}
      onCancel={onCancel}
    />
  );
  rerender(
    <>
      {editor}
      <div role="dialog" aria-modal="true" aria-label="Close the window?" />
    </>,
  );
  await userEvent.keyboard("{Escape}");
  expect(onCancel).not.toHaveBeenCalled();
  rerender(<>{editor}</>);
  await userEvent.keyboard("{Escape}");
  expect(onCancel).toHaveBeenCalledTimes(1);
});

// ---- Limits (board-limits.json) ----

test("title_limit_is_said_with_its_number", async () => {
  const { onSave } = open();
  fireEvent.change(titleField(), { target: { value: "x".repeat(MAX_NAME_CHARS + 1) } });
  const message = S.titleTooLong(MAX_NAME_CHARS + 1, MAX_NAME_CHARS);
  expect(message).toContain(String(MAX_NAME_CHARS));
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  expect(describedBy(titleField(), message)).toBe(true);
  expect(titleField()).toHaveAttribute("aria-invalid", "true");
  expect(isOff(saveButton())).toBe(true);
  await userEvent.click(saveButton());
  expect(onSave).not.toHaveBeenCalled();
  fireEvent.change(titleField(), { target: { value: "x".repeat(MAX_NAME_CHARS) } });
  expect(screen.queryByRole("alert")).toBeNull();
  expect(isOff(saveButton())).toBe(false);
});

test("sql_limit_is_in_bytes_and_said_with_its_number", async () => {
  const { onSave, run } = open();
  // 30 000 characters of 3 bytes: under the limit as a length, over it in bytes.
  const sql = "€".repeat(30_000);
  expect(sql.length).toBeLessThan(MAX_SQL_BYTES);
  setSql(sql);
  const message = S.sqlTooLong(90_000, MAX_SQL_BYTES);
  expect(message).toContain(MAX_SQL_BYTES.toLocaleString("en-US"));
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  expect(describedBy(queryField(), message)).toBe(true);
  expect(isOff(saveButton())).toBe(true);
  expect(isOff(runButton())).toBe(true);
  await userEvent.click(saveButton());
  await userEvent.click(runButton());
  expect(onSave).not.toHaveBeenCalled();
  expect(run).not.toHaveBeenCalled();
  // The text is kept for the user to shorten.
  expect(sqlText()).toBe(sql);
});

test("pasting_a_megabyte_is_refused_before_any_highlighting", async () => {
  const { onSave } = open({ initial: testWidget("w1", { sql: "select 1" }) });
  const big = `select '${"x".repeat(1024 * 1024)}'`;
  act(() => {
    const v = view();
    v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: big }, userEvent: "input.paste" });
  });
  // Nothing of it reached the editor's text (nor its parser, nor the draft).
  expect(sqlText()).toBe("select 1");
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(S.sqlNotInserted(MAX_SQL_BYTES));
  expect(alert.textContent).toContain(MAX_SQL_BYTES.toLocaleString("en-US"));
  expect(describers(queryField()).some((d) => d.contains(alert))).toBe(true);
  // The widget is still the one before the paste.
  expect(isOff(saveButton())).toBe(false);
  // The next edit that fits takes the message away.
  setSql("select 2");
  expect(screen.queryByRole("alert")).toBeNull();
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[0][0].sql).toBe("select 2");
});

test("length_cap_refuses_growth_only: a text over the cap can still be shortened", () => {
  const refused = vi.fn();
  let state = EditorState.create({ doc: "abcdefgh", extensions: lengthCap(10, refused) });
  state = state.update({ changes: { from: 8, insert: "ij" } }).state;
  expect(state.doc.toString()).toBe("abcdefghij");
  state = state.update({ changes: { from: 10, insert: "k" } }).state;
  expect(state.doc.toString()).toBe("abcdefghij");
  expect(refused).toHaveBeenCalledTimes(1);
  // A replacement of the same size, and a deletion, pass.
  state = state.update({ changes: { from: 0, to: 1, insert: "A" } }).state;
  expect(state.doc.toString()).toBe("Abcdefghij");
  const over = EditorState.create({ doc: "x".repeat(20), extensions: lengthCap(10, refused) });
  expect(over.update({ changes: { from: 0, to: 5 } }).state.doc.length).toBe(15);
  expect(over.update({ changes: { from: 0, insert: "y" } }).state.doc.length).toBe(20);
  expect(refused).toHaveBeenCalledTimes(2);
});

test("a_stored_query_over_the_limit_is_not_opened_in_the_editor", async () => {
  open({ initial: testWidget("w1", { sql: "x".repeat(MAX_SQL_BYTES + 1) }) });
  expect(document.querySelector(".cm-editor")).toBeNull();
  const tooLong = S.sqlTooLongToEdit(MAX_SQL_BYTES + 1, MAX_SQL_BYTES);
  expect(tooLong).toContain(MAX_SQL_BYTES.toLocaleString("en-US"));
  expect(screen.getByText(tooLong)).toBeInTheDocument();
  expect(isOff(saveButton())).toBe(true);
  expect(saveButton()).toHaveAttribute(TIP_ATTR, S.sqlTooLong(MAX_SQL_BYTES + 1, MAX_SQL_BYTES));
  await userEvent.click(screen.getByRole("button", { name: S.sqlClear }));
  expect(sqlText()).toBe("");
  expect(screen.getByRole("alert")).toHaveTextContent(S.sqlEmpty);
});

test("value_columns_stop_at_the_limit", async () => {
  const columns = Array.from({ length: MAX_VALUE_COLUMNS + 2 }, (_, i) => `c${i}`);
  const { run, onSave } = open();
  run.mockResolvedValue(outcome(columns, [columns.map((_, i) => int(i))]));
  await userEvent.click(runButton());
  await screen.findByTestId("body");
  expect(screen.getByText(S.valueColumnsHint(MAX_VALUE_COLUMNS))).toHaveTextContent(String(MAX_VALUE_COLUMNS));
  for (const name of columns.slice(0, MAX_VALUE_COLUMNS)) await userEvent.click(screen.getByRole("checkbox", { name }));
  const extra = screen.getByRole("checkbox", { name: columns[MAX_VALUE_COLUMNS] });
  expect(isOff(extra)).toBe(true);
  await userEvent.click(extra);
  expect(extra).not.toBeChecked();
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[0][0].options.valueColumns).toEqual(columns.slice(0, MAX_VALUE_COLUMNS));
});

test("too_many_stored_value_columns_are_a_problem_with_the_limit", () => {
  const seven = Array.from({ length: MAX_VALUE_COLUMNS + 1 }, (_, i) => `c${i}`);
  open({ initial: testWidget("w1", { kind: "bar", options: options({ valueColumns: seven }) }) });
  const message = S.tooManyValueColumns(MAX_VALUE_COLUMNS);
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  // Read with the group it is about.
  const group = screen.getByRole("group", { name: S.valueColumns });
  expect(describedBy(group, message)).toBe(true);
  expect(group).toHaveAttribute("aria-invalid", "true");
  expect(describedBy(screen.getByRole("combobox", { name: S.labelColumn }), message)).toBe(true);
  expect(isOff(saveButton())).toBe(true);
});

test("a_chosen_column_name_over_the_limit_is_refused_with_the_limit", async () => {
  const long = "c".repeat(MAX_COLUMN_CHARS + 1);
  const fits = "d".repeat(MAX_COLUMN_CHARS);
  const { run, onSave } = open({ initial: testWidget("w1", { title: "Orders", kind: "value" }) });
  run.mockResolvedValue(outcome([long, fits], [[int(1), int(2)]]));
  await userEvent.click(runButton());
  await screen.findByTestId("body");
  const valueColumn = screen.getByRole("combobox", { name: S.valueColumn });
  fireEvent.change(valueColumn, { target: { value: "0" } });
  const message = S.columnNameTooLong(MAX_COLUMN_CHARS);
  expect(message).toContain(String(MAX_COLUMN_CHARS));
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  expect(describedBy(valueColumn, message)).toBe(true);
  expect(isOff(saveButton())).toBe(true);
  // Exactly at the limit: accepted, as by the backend.
  fireEvent.change(valueColumn, { target: { value: "1" } });
  expect(screen.queryByRole("alert")).toBeNull();
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[0][0].options.valueColumns).toEqual([fits]);
});

test("a_refresh_rate_that_is_not_a_choice_is_shown_and_refused", async () => {
  const { onSave } = open({ initial: testWidget("w1", { refreshSecs: 7 }) });
  const refresh = screen.getByRole("combobox", { name: S.refreshLabel });
  expect(refresh).toHaveDisplayValue(S.refreshEvery(7));
  const message = S.refreshNotAChoice(S.refreshEvery(1), S.refreshEvery(1800));
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  expect(describedBy(refresh, message)).toBe(true);
  expect(isOff(saveButton())).toBe(true);
  await userEvent.selectOptions(refresh, S.refreshOff);
  expect(screen.queryByRole("alert")).toBeNull();
  await userEvent.click(saveButton());
  expect(onSave.mock.calls[0][0].refreshSecs).toBeNull();
});

test("a_full_board_takes_no_other_widget", async () => {
  const { onSave } = open({ otherWidgets: MAX_WIDGETS });
  const message = S.tooManyWidgets(MAX_WIDGETS);
  expect(message).toContain(String(MAX_WIDGETS));
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  expect(isOff(saveButton())).toBe(true);
  await userEvent.click(saveButton());
  expect(onSave).not.toHaveBeenCalled();
});

test("the_last_free_place_is_taken", async () => {
  const { onSave } = open({ otherWidgets: MAX_WIDGETS - 1 });
  await userEvent.click(saveButton());
  expect(onSave).toHaveBeenCalledTimes(1);
});

// ---- Dialog hygiene ----

function Host() {
  const [shown, setShown] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setShown(true)}>
        Add Widget
      </button>
      {shown && (
        <WidgetEditor
          workspace={workspace()}
          initial={testWidget("w1", { title: "Widget 1" })}
          title="Edit Widget"
          confirmEach={false}
          run={() => Promise.resolve(outcome([]))}
          onSave={() => setShown(false)}
          onCancel={() => setShown(false)}
        />
      )}
    </>
  );
}

test("focus_opens_on_the_title_stays_inside_and_returns_to_the_opener", async () => {
  render(<Host />);
  const opener = screen.getByRole("button", { name: "Add Widget" });
  await userEvent.click(opener);
  expect(titleField()).toHaveFocus();
  // Typing replaces the title that is there.
  expect([titleField().selectionStart, titleField().selectionEnd]).toEqual([0, "Widget 1".length]);
  for (let i = 0; i < 12; i++) {
    await userEvent.tab();
    expect(dialog().contains(document.activeElement), `tab ${i}`).toBe(true);
  }
  await userEvent.tab({ shift: true });
  expect(dialog().contains(document.activeElement)).toBe(true);
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(opener).toHaveFocus();
});

test("focus_returns_to_the_opener_after_a_save", async () => {
  render(<Host />);
  const opener = screen.getByRole("button", { name: "Add Widget" });
  await userEvent.click(opener);
  await userEvent.click(saveButton());
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(opener).toHaveFocus();
});

test("every_field_has_a_name", () => {
  open({ initial: testWidget("w1", { kind: "line" }) });
  expect(titleField()).toBeInTheDocument();
  expect(queryField()).toBeInTheDocument();
  expect(describedBy(queryField(), S.queryHint)).toBe(true);
  expect(screen.getByRole("group", { name: S.typeLabel })).toBeInTheDocument();
  for (const kind of ["value", "table", "bar", "line"] as const) {
    expect(screen.getByRole("radio", { name: S.kind[kind] })).toBeInTheDocument();
  }
  for (const name of [S.refreshLabel, S.xAxisLabel, S.labelColumn]) {
    expect(screen.getByRole("combobox", { name })).toBeInTheDocument();
  }
  expect(screen.getByRole("group", { name: S.valueColumns })).toBeInTheDocument();
});

// ---- Untrusted text ----

test("stored_text_is_only_ever_text: markup, control and direction-changing characters are inert", async () => {
  const markup = '<img src=x onerror="window.hacked=1"><b>bold</b>';
  const { run } = open({
    title: `Edit ${RLO}Widget`,
    initial: testWidget("w1", { title: `${markup}${RLO}x`, kind: "bar", sql: `select 1 -- ${RLO}${markup}` }),
  });
  // Nothing of it became an element.
  expect(document.querySelector("img[src], img[onerror], b")).toBeNull();
  expect(titleField()).toHaveValue(`${markup}${RLO}x`);
  expect(sqlText()).toBe(`select 1 -- ${RLO}${markup}`);
  // The dialog's name shows the character as a mark.
  expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Edit �Widget");
  // The title: the backend takes these characters, so this is a note, not a refusal, and
  // it shows the title with each of them made visible.
  const noteText = S.titleInvisible(`${markup}�x`);
  expect(screen.getByText(noteText)).toBeInTheDocument();
  expect(describedBy(titleField(), noteText)).toBe(true);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(isOff(saveButton())).toBe(false);
  // The query: the editor draws the override as a visible placeholder, not as a reordering.
  expect(view().contentDOM.querySelector(".cm-specialChar")).not.toBeNull();

  // A database message and a column name are cleaned the same way.
  run.mockResolvedValueOnce(outcome([`day${RLO}`, "<i>n</i>"], [[text("mon"), int(1)]]));
  await userEvent.click(runButton());
  await screen.findByTestId("body");
  expect(screen.getByRole("checkbox", { name: "day�" })).toBeInTheDocument();
  expect(screen.getByRole("checkbox", { name: "<i>n</i>" })).toBeInTheDocument();
  expect(document.querySelector("i")).toBeNull();
  run.mockRejectedValueOnce({ kind: "query", message: `syntax error near ${RLO}<b>x</b>` });
  await userEvent.click(runButton());
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(S.previewFailed("syntax error near �<b>x</b>"));
  expect(alert.textContent).not.toContain(RLO);
  expect(document.querySelector("b")).toBeNull();
});

test("a_control_character_in_a_stored_title_is_refused_as_by_the_backend", () => {
  open({ initial: testWidget("w1", { title: `a${cp(7)}b` }) });
  expect(screen.getByRole("alert")).toHaveTextContent(S.titleControl);
  expect(isOff(saveButton())).toBe(true);
});

// ---- Not reachable yet ----

/** A source path with forward slashes. */
const slashes = (path: string) => path.split("\\").join("/");
/** What a specifier names: the file without its extension, or the folder of an index file. */
const moduleOf = (path: string) => path.replace(/\.(ts|tsx)$/, "").replace(/\/index$/, "");
/** The module a relative specifier of `from` names (null: a package). */
const resolved = (from: string, specifier: string) =>
  specifier.startsWith(".") ? moduleOf(posix.normalize(posix.join(posix.dirname(from), specifier))) : null;
/** Every module a source names: `from "…"` (imports and re-exports), `import "…"`, `import("…")`, `require("…")`. */
const namedModules = (source: string) =>
  [...source.matchAll(/(?:\bfrom\s*|\bimport\s*\(\s*|\brequire\s*\(\s*|\bimport\s+)(["'`])([^"'`\n]+)\1/g)].map((m) => m[2]);
/** The modules a source hands on: `export * from "…"`, `export { … } from "…"`. */
const reExported = (source: string) =>
  [...source.matchAll(/\bexport\s+(?:type\s+)?(?:\*(?:\s+as\s+\w+)?|\{[^}]*\})\s*from\s*(["'])([^"'\n]+)\1/g)].map(
    (m) => m[2],
  );

/**
 * The files outside `features/boards/` that reach the dialog: by a static or dynamic import
 * of its module, or of a module that re-exports it (an index file), however many times.
 */
function reachesTheDialog(files: { path: string; text: string }[], dialog: string): string[] {
  const pinned = new Set([moduleOf(dialog)]);
  for (let grew = true; grew; ) {
    grew = false;
    for (const file of files) {
      if (pinned.has(moduleOf(file.path))) continue;
      if (reExported(file.text).some((spec) => pinned.has(resolved(file.path, spec) ?? ""))) {
        pinned.add(moduleOf(file.path));
        grew = true;
      }
    }
  }
  return files
    .filter((file) => !file.path.includes("/src/features/boards/"))
    .filter((file) => namedModules(file.text).some((spec) => pinned.has(resolved(file.path, spec) ?? "")))
    .map((file) => file.path);
}

test("only_the_boards_feature_mounts_it: nothing outside it reaches the dialog (it stays behind capabilities.boards)", () => {
  const root = slashes(join(process.cwd(), "src"));
  const sources = (dir: string): string[] =>
    readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
      const path = join(dir, e.name);
      if (e.isDirectory()) return sources(path);
      return /\.(ts|tsx)$/.test(e.name) ? [path] : [];
    });
  const dialog = `${root}/features/boards/WidgetEditor.tsx`;
  const files = sources(root).map((path) => ({ path: slashes(path), text: readFileSync(path, "utf8") }));
  // The scan sees this file's own import of the dialog: it is not blind.
  const here = files.find((f) => f.path.endsWith("/features/boards/WidgetEditor.test.tsx"));
  expect(namedModules(here?.text ?? "").map((spec) => resolved(here?.path ?? "", spec))).toContain(moduleOf(dialog));
  // Task 12 mounts it from the board tab, which shows nothing without the capability.
  expect(reachesTheDialog(files, dialog)).toEqual([]);

  // What it would catch, were it written: a direct import, a dynamic one, an index file passing it on.
  const at = (path: string, text: string) => ({ path: `${root}/${path}`, text });
  const index = at("features/boards/index.ts", 'export { WidgetEditor } from "./WidgetEditor";');
  const barrel = at("features/index.ts", 'export * from "./boards";');
  const cases = [
    at("features/workspace/A.tsx", 'import { WidgetEditor } from "../boards/WidgetEditor";'),
    at("features/workspace/B.tsx", 'const load = () => import("../boards/WidgetEditor");'),
    at("features/workspace/C.tsx", "const { WidgetEditor } = require('../boards/WidgetEditor');"),
    at("features/workspace/D.tsx", 'import { WidgetEditor } from "../boards";'),
    at("App.tsx", 'import * as features from "./features";'),
    at("features/palette/E.ts", 'export * from "../boards/index";'),
  ];
  expect(reachesTheDialog([...files, index, barrel, ...cases], dialog)).toEqual([
    `${root}/features/index.ts`,
    ...cases.map((c) => c.path),
  ]);
  // Inside the feature it is at home, and other imports are nobody's business.
  expect(
    reachesTheDialog(
      [
        at("features/boards/BoardTab.tsx", 'import { WidgetEditor } from "./WidgetEditor";'),
        at("features/workspace/F.tsx", 'import { BoardTab } from "../boards/BoardTab";'),
      ],
      dialog,
    ),
  ).toEqual([]);
});
