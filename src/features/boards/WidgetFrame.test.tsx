import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { AppError, CellValue, StatementOutcome, Widget } from "../../lib/types";
import { type WidgetRun, idleRun } from "../../stores/boardRuns";
import { DRAG_HANDLE_PROPS } from "./BoardGrid";
import { MAX_WIDGET_ROWS } from "./limits";
import { MAX_MESSAGE_CHARS, WidgetFrame, type WidgetFrameProps, boundedMessage, updatedLabel } from "./WidgetFrame";

const F = strings.boards.frame;
const NOW = new Date("2026-12-09T10:00:00Z").getTime();

const int = (v: number): CellValue => ({ t: "int", v });
const rows = (values: number[], truncated = false): StatementOutcome => ({
  result: { columns: [{ name: "n", typeName: "int" }], rows: values.map((v) => [int(v)]), truncated },
  rowsAffected: null,
  elapsedMs: 34,
});
const widget = (over: Partial<Widget> = {}): Widget => ({
  id: "w1",
  title: "Orders today",
  kind: "value",
  sql: "select count(*) from orders",
  refreshSecs: 5,
  layout: { x: 0, y: 0, w: 3, h: 2 },
  options: { labelColumn: null, valueColumns: [], xAxis: "column" },
  ...over,
});
const run = (over: Partial<WidgetRun> = {}): WidgetRun => ({ ...idleRun(widget().sql), ...over });
const ok = (value: number, agoMs = 0): WidgetRun => run({ status: "ok", outcome: rows([value]), updatedAt: NOW - agoMs });
const refresh = vi.fn();

function show(r: WidgetRun, over: Partial<WidgetFrameProps> = {}) {
  return render(<WidgetFrame widget={widget()} run={r} onRefresh={refresh} dragHandleProps={DRAG_HANDLE_PROPS} {...over} />);
}
const frame = () => screen.getByRole("region", { name: "Orders today" });
const age = () => frame().querySelector("[data-widget-age]");
/** The frame's failure, as plain labelled text (no live region of its own). */
const failure = () => frame().querySelector<HTMLElement>("[data-widget-error]");
/** The frame's menu, opened: its Refresh item. */
function refreshItem() {
  fireEvent.click(within(frame()).getByRole("button", { name: F.actions }));
  return screen.getByRole("menuitem", { name: F.refresh });
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  refresh.mockReset();
});
afterEach(() => {
  vi.useRealTimers();
});

test("shows_title_body_and_update_time", async () => {
  show(ok(42, 12_000));
  // A region named by its title; the title is the grid's drag handle, cut with its tooltip.
  const title = within(frame()).getByRole("heading", { level: 3, name: "Orders today" });
  expect(title).toHaveClass("truncate");
  expect(title).toHaveAttribute(TIP_ATTR, "Orders today");
  expect(title).toHaveAttribute(TIP_OVERFLOW_ATTR);
  expect(title.closest("[data-drag-handle]")).not.toBeNull();
  expect(within(frame()).getByText("42")).toBeInTheDocument();
  // How old the value is, with the query's duration as its tooltip.
  expect(age()).toHaveTextContent(F.updatedSeconds(12));
  expect(age()).toHaveAttribute(TIP_ATTR, F.took(34));
  expect(within(frame()).queryByText(F.stale, { exact: false })).toBeNull();
  expect(failure()).toBeNull();
  expect(frame()).not.toHaveAttribute("aria-describedby");

  // The age goes on by itself, from one clock.
  await act(() => vi.advanceTimersByTimeAsync(3000));
  expect(age()).toHaveTextContent(F.updatedSeconds(15));
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(age()).toHaveTextContent(F.updatedMinutes(1));
});

test("the age is words for every span, and never negative", () => {
  expect(updatedLabel(-500)).toBe(F.updatedNow);
  expect(updatedLabel(4_999)).toBe(F.updatedNow);
  expect(updatedLabel(5_000)).toBe(F.updatedSeconds(5));
  expect(updatedLabel(59_999)).toBe(F.updatedSeconds(59));
  expect(updatedLabel(60_000)).toBe(F.updatedMinutes(1));
  expect(updatedLabel(3_600_000)).toBe(F.updatedHours(1));
  expect(updatedLabel(3 * 86_400_000)).toBe(F.updatedDays(3));
});

test("the menu refreshes the widget; the frames on screen share one clock, stopped when none is left", async () => {
  vi.useRealTimers();
  const user = userEvent.setup();
  const view = show(ok(42));
  await user.click(within(frame()).getByRole("button", { name: F.actions }));
  await user.click(screen.getByRole("menuitem", { name: F.refresh }));
  expect(refresh).toHaveBeenCalledExactlyOnceWith("w1");
  view.unmount();

  vi.useFakeTimers();
  render(
    <>
      <WidgetFrame widget={widget({ id: "a", title: "A" })} run={ok(1)} onRefresh={refresh} />
      <WidgetFrame widget={widget({ id: "b", title: "B" })} run={ok(2)} onRefresh={refresh} />
      <WidgetFrame widget={widget({ id: "c", title: "C" })} run={run()} onRefresh={refresh} />
    </>,
  );
  // Two ages, one timer; a frame without a value has no age.
  expect(vi.getTimerCount()).toBe(1);
});

test("loading: the first query says so, in plain text; before it, no data yet", () => {
  const view = show(run());
  expect(within(frame()).getByText(strings.widgets.noData)).toBeInTheDocument();
  expect(age()).toBeNull();
  view.rerender(<WidgetFrame widget={widget()} run={run({ status: "running" })} onRefresh={refresh} />);
  const loading = within(frame()).getByText(F.loading);
  // Not a live region: fifty widgets loading are not fifty announcements.
  expect(loading.closest("[role='status'], [role='alert'], [aria-live]")).toBeNull();
  expect(within(frame()).queryByText(F.refreshing)).toBeNull();
});

test("a refresh keeps the value and its age on screen: the frame is never emptied between two results", () => {
  const view = show(ok(42, 8000));
  const value = within(frame()).getByText("42");
  view.rerender(<WidgetFrame widget={widget()} run={{ ...ok(42, 8000), status: "running" }} onRefresh={refresh} />);
  // The same node, with a discreet word in the header that no live region reads out.
  expect(within(frame()).getByText("42")).toBe(value);
  expect(age()).toHaveTextContent(F.updatedSeconds(8));
  const note = within(frame()).getByText(F.refreshing);
  expect(note.closest("[role='status'], [role='alert'], [aria-live]")).toBeNull();
  expect(within(frame()).queryByText(F.loading)).toBeNull();

  view.rerender(<WidgetFrame widget={widget()} run={ok(43)} onRefresh={refresh} />);
  expect(within(frame()).getByText("43")).toBeInTheDocument();
  expect(within(frame()).queryByText(F.refreshing)).toBeNull();
  expect(age()).toHaveTextContent(F.updatedNow);
});

test("error_keeps_last_data_and_offers_retry", async () => {
  vi.useRealTimers();
  const user = userEvent.setup();
  const error: AppError = { kind: "query", message: 'relation "orders" does not exist' };
  const failed: WidgetRun = { ...ok(42, 0), status: "error", error, failures: 1, updatedAt: Date.now() - 180_000 };
  const view = show(failed);
  const alert = failure() as HTMLElement;
  expect(alert).toHaveTextContent(`${F.failed} relation "orders" does not exist`);
  // Plain text that describes the region: no alert, no live region (the board says once
  // how many widgets failed).
  expect(frame()).toHaveAccessibleDescription(`${F.failed} relation "orders" does not exist`);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(alert.closest("[role='status'], [role='alert'], [aria-live]")).toBeNull();
  // The last result stays, said to be stale in words (not by a colour), with its age.
  expect(within(frame()).getByText("42")).toBeInTheDocument();
  expect(age()).toHaveTextContent(`${F.stale}${F.staleSeparator}${F.updatedMinutes(3)}`);
  await user.click(within(frame()).getByRole("button", { name: F.retryWidget("Orders today") }));
  expect(refresh).toHaveBeenCalledExactlyOnceWith("w1");

  // While the retry runs the message stays where it is.
  view.rerender(<WidgetFrame widget={widget()} run={{ ...failed, status: "running" }} onRefresh={refresh} />);
  expect(failure()).toBe(alert);
  expect(within(frame()).getByText("42")).toBeInTheDocument();
  expect(within(frame()).getByText(F.refreshing)).toBeInTheDocument();

  // A failure before any result: the message alone, no "No data yet" beside it.
  view.rerender(<WidgetFrame widget={widget()} run={run({ status: "error", error, failures: 1 })} onRefresh={refresh} />);
  expect(failure()).toHaveTextContent('relation "orders" does not exist');
  expect(within(frame()).queryByText(strings.widgets.noData)).toBeNull();
  expect(age()).toBeNull();
});

test("an error is text, cut to a bounded length", () => {
  const markup = '<img src=x onerror="window.pwned=1">';
  const long = markup + "x".repeat(5000);
  const { container } = show(run({ status: "error", error: { kind: "query", message: long }, failures: 1 }));
  expect(container.querySelector("img")).toBeNull();
  const alert = failure() as HTMLElement;
  expect(alert).toHaveTextContent(markup);
  expect(alert.textContent?.length).toBeLessThan(MAX_MESSAGE_CHARS + 60);
  expect(alert.textContent).toContain(F.ellipsis);
  // The tooltip is bounded too.
  const line = alert.querySelector(`[${TIP_ATTR}]`) as HTMLElement;
  expect(line.getAttribute(TIP_ATTR)?.length).toBeLessThanOrEqual(MAX_MESSAGE_CHARS + F.ellipsis.length);
  expect(boundedMessage("short")).toBe("short");
  expect([...boundedMessage("é".repeat(MAX_MESSAGE_CHARS + 1))]).toHaveLength(MAX_MESSAGE_CHARS + 1);
});

test("stopped_widget_explains_why", () => {
  // The backend refused the query: its reason, as it gave it.
  const reason = "a widget runs one read statement: pg_terminate_backend is not allowed";
  show(run({ status: "stopped", error: { kind: "invalid", message: reason }, failures: 1 }));
  const alert = failure() as HTMLElement;
  expect(alert).toHaveTextContent(`${F.refused} ${reason}`);
  expect(alert).toHaveTextContent(F.refusedHint);
  expect(screen.queryByRole("alert")).toBeNull();
  // No way to send the same text again from here: no Retry, and the menu's Refresh is off,
  // with the reason (the menu itself opens: it keeps its tooltip, and Task 12's entries).
  expect(within(frame()).queryByRole("button", { name: F.retryWidget("Orders today") })).toBeNull();
  const item = refreshItem();
  expect(item).toHaveAttribute("aria-disabled", "true");
  expect(item).toHaveAttribute(TIP_ATTR, strings.boards.off.refused);
  fireEvent.click(item);
  expect(refresh).not.toHaveBeenCalled();
});

test("needs_confirmation_state", () => {
  const view = show(run({ status: "needsConfirm" }), { refreshOff: strings.boards.off.confirm });
  expect(within(frame()).getByText(F.needsConfirm)).toBeInTheDocument();
  expect(within(frame()).queryByText(strings.widgets.noData)).toBeNull();
  expect(refreshItem()).toHaveAttribute(TIP_ATTR, strings.boards.off.confirm);

  // A mode tightened while the board ran: the last value stays, stale, under the same words.
  view.rerender(
    <WidgetFrame
      widget={widget()}
      run={{ ...ok(42, 20_000), status: "needsConfirm" }}
      onRefresh={refresh}
      refreshOff={strings.boards.off.confirm}
    />,
  );
  expect(within(frame()).getByText("42")).toBeInTheDocument();
  expect(within(frame()).getByText(F.needsConfirm)).toBeInTheDocument();
  expect(age()).toHaveTextContent(`${F.stale}${F.staleSeparator}${F.updatedSeconds(20)}`);
});

test("an empty result says so, and a result cut by the backend says how many rows are shown", () => {
  const view = show(run({ status: "ok", outcome: rows([]), updatedAt: NOW }));
  expect(within(frame()).getByText(strings.widgets.noRows)).toBeInTheDocument();
  expect(age()).toHaveTextContent(F.updatedNow);

  const many = Array.from({ length: MAX_WIDGET_ROWS }, (_, i) => i);
  view.rerender(<WidgetFrame widget={widget()} run={run({ status: "ok", outcome: rows(many, true), updatedAt: NOW })} onRefresh={refresh} />);
  expect(within(frame()).getByText(strings.widgets.truncated(MAX_WIDGET_ROWS))).toBeInTheDocument();
  expect(strings.widgets.truncated(MAX_WIDGET_ROWS)).toContain("1,000");
});

test("Retry is off, with the reason, while the board cannot run it (it would wait and look dead)", async () => {
  vi.useRealTimers();
  const user = userEvent.setup();
  const error: AppError = { kind: "query", message: "timeout" };
  show(run({ status: "error", error, failures: 1 }), { refreshOff: strings.boards.off.paused });
  const retry = within(frame()).getByRole("button", { name: F.retryWidget("Orders today") });
  expect(retry).toHaveAttribute("aria-disabled", "true");
  expect(retry).toHaveAttribute(TIP_ATTR, strings.boards.off.paused);
  await user.click(retry);
  expect(refresh).not.toHaveBeenCalled();
});

test("a frame outside the viewport keeps its name and draws nothing of its result", () => {
  show(ok(42, 9000), { offscreen: true });
  expect(within(frame()).getByRole("heading", { name: "Orders today" })).toBeInTheDocument();
  expect(within(frame()).queryByText("42")).toBeNull();
  expect(age()).toBeNull();
  // No age shown: no clock either.
  expect(vi.getTimerCount()).toBe(0);
});

test("a widget without a title is still a named region", () => {
  render(<WidgetFrame widget={widget({ title: "" })} run={run()} onRefresh={refresh} />);
  expect(screen.getByRole("region", { name: F.untitled })).toBeInTheDocument();
});

test("menu_offers_edit_duplicate_delete_refresh", async () => {
  vi.useRealTimers();
  const user = userEvent.setup();
  const E = strings.boards.edit;
  const onEdit = vi.fn();
  const onDuplicate = vi.fn();
  const onDelete = vi.fn();
  const view = show(ok(42), { onEdit, onDuplicate, onDelete });
  const menuButton = within(frame()).getByRole("button", { name: F.actions });
  await user.click(menuButton);
  // Refresh first (where it was), the destructive entry last.
  expect(screen.getAllByRole("menuitem").map((i) => i.textContent)).toEqual([F.refresh, E.edit, E.duplicate, E.delete]);
  // By keyboard: the arrows reach every entry, Enter chooses; the focus is back on the menu
  // button before the action runs (a dialog it opens returns the focus there).
  await user.keyboard("{ArrowDown}");
  expect(screen.getByRole("menuitem", { name: E.edit })).toHaveFocus();
  onEdit.mockImplementation(() => expect(menuButton).toHaveFocus());
  await user.keyboard("{Enter}");
  expect(onEdit).toHaveBeenCalledExactlyOnceWith("w1");
  expect(screen.queryByRole("menu")).toBeNull();
  await user.click(menuButton);
  await user.keyboard("{ArrowDown}{ArrowDown}{Enter}");
  expect(onDuplicate).toHaveBeenCalledExactlyOnceWith("w1");
  await user.click(menuButton);
  await user.keyboard("{End}{Enter}");
  expect(onDelete).toHaveBeenCalledExactlyOnceWith("w1");
  expect(refresh).not.toHaveBeenCalled();
  view.unmount();

  // Off, with the reason: in the menu, focusable, and choosing them does nothing.
  show(ok(42), { onEdit, onDuplicate, onDelete, duplicateOff: E.full(50), deleteOff: E.locked });
  await user.click(within(frame()).getByRole("button", { name: F.actions }));
  const duplicate = screen.getByRole("menuitem", { name: E.duplicate });
  const remove = screen.getByRole("menuitem", { name: E.delete });
  expect(duplicate).toHaveAttribute("aria-disabled", "true");
  expect(duplicate).toHaveAttribute(TIP_ATTR, E.full(50));
  expect(remove).toHaveAttribute(TIP_ATTR, E.locked);
  expect(screen.getByRole("menuitem", { name: E.edit })).not.toHaveAttribute("aria-disabled");
  await user.click(duplicate);
  await user.click(remove);
  expect(onDuplicate).toHaveBeenCalledTimes(1);
  expect(onDelete).toHaveBeenCalledTimes(1);
});

test("a frame given no edit actions offers Refresh only", async () => {
  vi.useRealTimers();
  const user = userEvent.setup();
  show(ok(42));
  await user.click(within(frame()).getByRole("button", { name: F.actions }));
  expect(screen.getAllByRole("menuitem").map((i) => i.textContent)).toEqual([F.refresh]);
});
