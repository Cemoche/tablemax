import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { QueryRun } from "../../stores/queryRuns";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { ResultsPanel } from "./ResultsPanel";

// The canvas grid does not run in jsdom.
vi.mock("../grid/DataGrid", () => ({ DataGrid: () => <div data-testid="grid" /> }));

afterEach(() => useSettings.setState({ settings: DEFAULT_SETTINGS }));

test("before any run, the hint names the effective Run shortcut", () => {
  const { unmount } = render(<ResultsPanel run={undefined} />);
  expect(screen.getByText(strings.query.empty("Ctrl+Enter"))).toBeInTheDocument();
  unmount();
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "editor.run": "Mod+Shift+R" } } });
  render(<ResultsPanel run={undefined} />);
  expect(screen.getByText(strings.query.empty("Ctrl+Shift+R"))).toBeInTheDocument();
});

test("a statement with rows and a row count shows both in Message", async () => {
  // A PostgreSQL INSERT whose DO ALSO SELECT rule sent a row: 3 rows were inserted.
  const run: QueryRun = {
    id: 1,
    running: false,
    statements: ["insert into r select generate_series(1, 3)"],
    results: [
      {
        index: 0,
        outcome: {
          result: { columns: [{ name: "answer", typeName: "" }], rows: [[{ t: "text", v: "42" }]], truncated: false },
          rowsAffected: 3,
          elapsedMs: 4,
        },
      },
    ],
    error: null,
    cancelled: false,
  };
  render(<ResultsPanel run={run} />);
  await userEvent.click(screen.getByRole("tab", { name: strings.query.messageTab }));
  expect(screen.getByText(strings.query.statementRows(1, 1, 4))).toBeInTheDocument();
  expect(screen.getByText(strings.query.rowsAffected(1, 3, 4))).toBeInTheDocument();
});

const baseRun = (over: Partial<QueryRun>): QueryRun => ({
  id: 1,
  running: false,
  statements: ["select 1"],
  results: [],
  error: null,
  cancelled: false,
  ...over,
});

test("status_running_line_is_a_status_region_that_keeps_its_element", async () => {
  const { rerender } = render(<ResultsPanel run={baseRun({ running: true })} />);
  await userEvent.click(screen.getByRole("tab", { name: strings.query.dataTab }));
  const region = screen.getByText(strings.query.running);
  expect(region).toHaveAttribute("role", "status");
  rerender(<ResultsPanel run={baseRun({ running: false })} />);
  expect(screen.getByText(strings.query.noData)).toBe(region);
});

test("status_message_view_running_and_cancelled_lines_are_status_regions", async () => {
  const { rerender } = render(<ResultsPanel run={baseRun({ running: true, cancelled: false })} />);
  await userEvent.click(screen.getByRole("tab", { name: strings.query.messageTab }));
  const region = screen.getByText(strings.query.running);
  expect(region).toHaveAttribute("role", "status");
  rerender(<ResultsPanel run={baseRun({ running: false, cancelled: true })} />);
  expect(screen.getByText(strings.query.cancelled)).toBe(region);
});

test("status_finished_run_announces_the_last_statement_once_not_per_statement", () => {
  const out = (rowsAffected: number) => ({ result: null, rowsAffected, elapsedMs: 3 });
  const running = baseRun({ running: true, statements: ["a", "b"], results: [{ index: 0, outcome: out(1) }] });
  const { rerender } = render(<ResultsPanel run={running} />);
  const regions = () => screen.getAllByRole("status").map((r) => r.textContent);
  // A statement ended, the run goes on: nothing is announced for it.
  expect(regions().join("")).not.toContain(strings.query.rowsAffected(1, 1, 3));
  rerender(
    <ResultsPanel
      run={{ ...running, running: false, results: [...running.results, { index: 1, outcome: out(2) }] }}
    />,
  );
  expect(regions()).toContain(strings.query.runFinished(strings.query.rowsAffected(2, 2, 3)));
  expect(regions().join("")).not.toContain(strings.query.rowsAffected(1, 1, 3));
});
