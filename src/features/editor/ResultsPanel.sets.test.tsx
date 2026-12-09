import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { MAX_RESULT_ROWS, MAX_RESULT_SETS, type ResultSet, type StatementOutcome } from "../../lib/types";
import type { QueryRun } from "../../stores/queryRuns";
import type { DataGridProps } from "../grid/DataGrid";
import { ResultsPanel } from "./ResultsPanel";

// Several result sets for one statement (a MySQL / MariaDB CALL, #36). The canvas grid does
// not run in jsdom: the mock shows which set it was given.
vi.mock("../grid/DataGrid", () => ({
  DataGrid: (p: DataGridProps) => (
    <div data-testid="grid" data-rows={p.data.rows.length} data-first={p.data.columns[0]?.name} />
  ),
}));

const rs = (n: number, column = "a", truncated = false): ResultSet => ({
  columns: [{ name: column, typeName: "int" }],
  rows: Array.from({ length: n }, (_, i) => [{ t: "int" as const, v: i }]),
  truncated,
});

const outcome = (sets: ResultSet[], extra: Partial<StatementOutcome> = {}): StatementOutcome => ({
  result: sets[0] ?? null,
  rowsAffected: null,
  elapsedMs: 5,
  ...(sets.length > 1 && { more: sets.slice(1) }),
  ...extra,
});

const runOf = (statements: string[], outcomes: StatementOutcome[], over: Partial<QueryRun> = {}): QueryRun => ({
  id: 1,
  running: false,
  statements,
  results: outcomes.map((o, index) => ({ index, outcome: o })),
  error: null,
  cancelled: false,
  ...over,
});

const tab = (name: string) => screen.getByRole("tab", { name });
const header = (text: string) => expect(screen.getByText(text)).toBeInTheDocument();

test("each set of a CALL has its own tab, row count and header; the time is the statement's", async () => {
  render(<ResultsPanel run={runOf(["call p()"], [outcome([rs(1, "a"), rs(3, "b")])])} />);
  const sets = screen.getByRole("tablist", { name: strings.query.resultSetsLabel });
  expect(within(sets).getAllByRole("tab").map((t) => t.textContent)).toEqual([
    strings.query.resultTab(1),
    strings.query.resultTab(2),
  ]);
  expect(screen.getByTestId("grid")).toHaveAttribute("data-first", "a");
  header(strings.query.setHeader(1, 2, 0, 1, 5, null, false));

  await userEvent.click(tab(strings.query.resultTab(2)));
  expect(screen.getByTestId("grid")).toHaveAttribute("data-first", "b");
  expect(screen.getByTestId("grid")).toHaveAttribute("data-rows", "3");
  header(strings.query.setHeader(2, 2, 0, 3, 5, null, false));
  // The grid is the panel of the selected set's tab.
  const panel = screen.getByTestId("grid").closest('[role="tabpanel"]') as HTMLElement;
  expect(panel).toHaveAccessibleName(strings.query.resultTab(2));
  expect(tab(strings.query.resultTab(2))).toHaveAttribute("aria-controls", panel.id);

  // Keyboard: one Tab stop, the arrows choose.
  expect(tab(strings.query.resultTab(2))).toHaveAttribute("tabindex", "0");
  expect(tab(strings.query.resultTab(1))).toHaveAttribute("tabindex", "-1");
  tab(strings.query.resultTab(2)).focus();
  await userEvent.keyboard("{ArrowLeft}");
  expect(tab(strings.query.resultTab(1))).toHaveFocus();
  expect(screen.getByTestId("grid")).toHaveAttribute("data-first", "a");

  // Message: one line for the statement, every set counted.
  await userEvent.click(tab(strings.query.messageTab));
  header(strings.query.statementSets(1, 2, 4, 5, null));
});

test("next to one-set statements, a CALL's sets follow in the same tabs; the others read as before", async () => {
  const run = runOf(["select 1", "call p()"], [outcome([rs(2)]), outcome([rs(1, "x"), rs(4, "y")])]);
  render(<ResultsPanel run={run} />);
  expect(screen.getAllByRole("tab", { name: /^Result / })).toHaveLength(3);
  // The one-set statement's header and Message line are the ones it always had.
  header(strings.query.resultHeader(2, 5));
  await userEvent.click(tab(strings.query.resultTab(3)));
  expect(screen.getByTestId("grid")).toHaveAttribute("data-first", "y");
  header(strings.query.setHeader(2, 2, 0, 4, 5, null, false));
  await userEvent.click(tab(strings.query.messageTab));
  header(strings.query.statementRows(1, 2, 5));
  header(strings.query.statementSets(2, 2, 5, 5, null));
});

test("50 sets: 50 tabs and one grid; the sets past the limit and the cut ones say so", async () => {
  const many = Array.from({ length: 50 }, (_, i) => rs(1, `c${i}`));
  many[49] = rs(0, "c49", true);
  render(<ResultsPanel run={runOf(["call many()"], [outcome(many, { setsDropped: 7 })])} />);
  expect(screen.getAllByRole("tab", { name: /^Result / })).toHaveLength(50);
  expect(screen.getAllByTestId("grid")).toHaveLength(1);
  header(strings.query.setHeader(1, 50, 7, 1, 5, null, false));
  await userEvent.click(tab(strings.query.resultTab(50)));
  expect(screen.getAllByTestId("grid")).toHaveLength(1);
  header(strings.query.setHeader(50, 50, 7, 0, 5, MAX_RESULT_ROWS, false));
  await userEvent.click(tab(strings.query.messageTab));
  header(strings.query.statementSets(1, 50, 49, 5, MAX_RESULT_ROWS));
  header(strings.query.setsDropped(1, 7, MAX_RESULT_SETS));
});

test("a CALL whose procedure ended with a write shows its count next to its sets", async () => {
  render(<ResultsPanel run={runOf(["call p()"], [outcome([rs(1), rs(1, "b")], { rowsAffected: 2 })])} />);
  await userEvent.click(tab(strings.query.messageTab));
  header(strings.query.statementSets(1, 2, 2, 5, null));
  header(strings.query.rowsAffected(1, 2, 5));
});

test("the sets sent before an error are shown with it, and said to be", async () => {
  const run = runOf(["select 1", "call p()"], [outcome([rs(1)]), outcome([rs(1, "a"), rs(2, "b")])], {
    error: { index: 1, kind: "query", message: "boom" },
  });
  render(<ResultsPanel run={run} />);
  // An error: Message first, which tells what was received and the error.
  expect(tab(strings.query.messageTab)).toHaveAttribute("aria-selected", "true");
  header(strings.query.statementRows(1, 1, 5));
  header(strings.query.receivedBeforeError(2, 2, 3));
  expect(screen.getByRole("alert")).toHaveTextContent(strings.query.failed(2, "boom"));
  expect(screen.queryByText(strings.query.statementSets(2, 2, 3, 5, null))).toBeNull();
  // Data has them, marked.
  await userEvent.click(tab(strings.query.dataTab));
  await userEvent.click(tab(strings.query.resultTab(3)));
  expect(screen.getByTestId("grid")).toHaveAttribute("data-first", "b");
  header(strings.query.setHeader(2, 2, 0, 2, 5, null, true));
});

// SQL Server (#329): one element of a run is a whole GO batch, many lines long. A batch with
// three SELECTs is one statement with `result` + two `more`; the tab labels never carry its
// text (always one short line), and Message shows the batch once, above its line.
test("a GO batch with three SELECTs is one statement: three one-line tabs, the batch's text in Message only", async () => {
  const batch = "DECLARE @x int = 1;\nSELECT @x AS a;\nSELECT 2 AS b\nSELECT 3 AS c";
  render(<ResultsPanel dialect="sqlServer" run={runOf([batch], [outcome([rs(1, "a"), rs(1, "b"), rs(1, "c")])])} />);
  const sets = screen.getByRole("tablist", { name: strings.query.resultSetsLabel });
  expect(within(sets).getAllByRole("tab").map((t) => t.textContent)).toEqual([1, 2, 3].map((n) => strings.query.resultTab(n)));
  expect(screen.queryByText(/DECLARE/)).toBeNull();
  await userEvent.click(tab(strings.query.resultTab(3)));
  expect(screen.getByTestId("grid")).toHaveAttribute("data-first", "c");
  header(strings.query.setHeader(3, 3, 0, 1, 5, null, false));
  await userEvent.click(tab(strings.query.messageTab));
  expect(screen.getByText(/DECLARE @x int = 1;/).textContent).toBe(batch);
  header(strings.query.statementSets(1, 3, 3, 5, null));
});
