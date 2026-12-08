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
