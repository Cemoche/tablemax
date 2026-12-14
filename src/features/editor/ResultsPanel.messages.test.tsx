import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { QueryRun } from "../../stores/queryRuns";
import { ResultsPanel } from "./ResultsPanel";

// The canvas grid does not run in jsdom.
vi.mock("../grid/DataGrid", () => ({ DataGrid: () => <div data-testid="grid" /> }));

const VIEWPORT = 400;
/** jsdom lays nothing out: a row is 20 px a line of its text, plus its 8 px gap. */
const LINE = 20;

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(VIEWPORT);
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    const lines = this.tagName === "LI" ? (this.textContent ?? "").split("\n").length : 0;
    return { height: this.tagName === "LI" ? lines * LINE + 8 : 0 } as DOMRect;
  });
});
afterEach(() => vi.restoreAllMocks());

const statementsOf = (n: number) => Array.from({ length: n }, (_, i) => `select ${i + 1}`);
const runOf = (statements: string[], extra: Partial<QueryRun> = {}): QueryRun => ({
  id: 1,
  running: false,
  statements,
  results: statements.map((_, index) => ({ index, outcome: { result: null, rowsAffected: 1, elapsedMs: 2 } })),
  error: null,
  cancelled: false,
  ...extra,
});

async function openMessages(run: QueryRun) {
  render(<ResultsPanel run={run} />);
  await userEvent.click(screen.getByRole("tab", { name: strings.query.messageTab }));
  return screen.getByRole("list");
}
const scroller = () => screen.getByRole("list").parentElement as HTMLElement;
const scrollTo = (y: number) => {
  act(() => {
    scroller().scrollTop = y;
    fireEvent.scroll(scroller());
  });
};
/** The mounted row that covers vertical offset `y`: its `top` is at or above it, the next one's below. */
const rowCovering = (y: number) => {
  const rows = screen.getAllByRole("listitem");
  const tops = rows.map((li) => Number.parseFloat(li.style.top));
  let at = -1;
  tops.forEach((t, i) => {
    if (t <= y) at = i;
  });
  return at < 0 ? null : rows[at];
};
const last = (a: number[]) => a[a.length - 1];
const positions = () => screen.getAllByRole("listitem").map((li) => Number(li.getAttribute("aria-posinset")));

test("10,000 statements mount a bounded number of rows, and scrolling brings the right ones", async () => {
  const list = await openMessages(runOf(statementsOf(10_000)));
  const rows = within(list).getAllByRole("listitem");
  expect(rows.length).toBeLessThanOrEqual(40);
  expect(positions()[0]).toBe(1);
  expect(screen.queryByText("select 5000")).not.toBeInTheDocument();
  // Rows not drawn yet count for an estimate: whatever the offset, the row at it is mounted.
  scrollTo(120_000);
  const covering = rowCovering(120_000);
  expect(covering).not.toBeNull();
  expect(covering).toHaveAttribute("aria-posinset");
  expect(Number(covering?.getAttribute("aria-posinset"))).toBeGreaterThan(1000);
  expect(within(screen.getByRole("list")).getAllByRole("listitem").length).toBeLessThanOrEqual(40);
  expect(screen.queryByText("select 1")).not.toBeInTheDocument();
});

test("rows of different heights are stacked without overlap or gap", async () => {
  const statements = statementsOf(200).map((s, i) => (i % 7 === 0 ? `${s}\nfrom t\nwhere a = 1` : s));
  await openMessages(runOf(statements));
  const rows = screen.getAllByRole("listitem");
  let expectedTop = 0;
  for (const li of rows.slice(0, 20)) {
    expect(li.style.top).toBe(`${expectedTop}px`);
    expectedTop += li.textContent?.includes("\n") || /from t/.test(li.textContent ?? "") ? 3 * LINE + 8 : LINE + 8;
  }
  // The list's own height is the sum of the heights it knows, so the scrollbar is stable.
  const total = Number.parseFloat((screen.getByRole("list") as HTMLElement).style.height);
  expect(total).toBeGreaterThan(200 * (LINE + 8) - 1);
});

test("the scroller is a Tab stop, and a focused row that scrolls out leaves focus on it, not <body>", async () => {
  await openMessages(runOf(statementsOf(500)));
  const box = scroller();
  expect(box).toHaveAttribute("tabindex", "0");
  box.focus();
  scrollTo(300 * 28);
  expect(document.activeElement).toBe(box);
  expect(rowCovering(300 * 28)).not.toBeNull();
  // Home / End reach both ends: native scrolling of the focused container.
  scrollTo(0);
  expect(screen.getByText("select 1")).toBeInTheDocument();
  scrollTo(10_000_000);
  expect(last(positions())).toBe(500);
  expect(screen.getByText("select 500")).toBeInTheDocument();
});

test("each mounted row says its position among all of them", async () => {
  await openMessages(runOf(statementsOf(300)));
  expect(screen.getByRole("list")).toBeInTheDocument();
  for (const li of screen.getAllByRole("listitem")) expect(li).toHaveAttribute("aria-setsize", "300");
  expect(positions().slice(0, 3)).toEqual([1, 2, 3]);
  scrollTo(100 * 28);
  const at = positions();
  expect(at).toEqual([...at].sort((a, b) => a - b));
  expect(Math.abs(at[0] - 1)).toBeGreaterThan(10);
  expect(rowCovering(100 * 28)).not.toBeNull();
});

test("a run that stopped on an error scrolls to the failed statement, though it is not mounted", async () => {
  const statements = statementsOf(5000);
  const run = runOf(statements, {
    results: statements.slice(0, 4999).map((_, index) => ({ index, outcome: { result: null, rowsAffected: 1, elapsedMs: 2 } })),
    error: { index: 4999, kind: "query", message: "syntax error at or near x" },
  });
  await openMessages(run);
  expect(screen.getByRole("alert")).toHaveTextContent(strings.query.failed(5000, "syntax error at or near x"));
  expect(last(positions())).toBe(5000);
  expect(screen.queryByText("select 1")).not.toBeInTheDocument();
});

test("there is no Copy all in the Message view: only the mounted rows can be selected", async () => {
  await openMessages(runOf(statementsOf(1000)));
  expect(screen.queryByRole("button", { name: /copy/i })).not.toBeInTheDocument();
});

test("a small batch is drawn as before: plain list, every row, no window attributes", async () => {
  const list = await openMessages(runOf(statementsOf(12), { running: true }));
  expect(within(list).getAllByRole("listitem")).toHaveLength(12);
  for (const li of within(list).getAllByRole("listitem")) {
    expect(li).not.toHaveAttribute("aria-setsize");
    expect(li).not.toHaveAttribute("style");
  }
  expect(list.className).toBe("flex flex-col gap-2");
  expect(list).not.toHaveAttribute("style");
  expect(list.parentElement).not.toHaveAttribute("tabindex");
  expect(screen.getByText(strings.query.running)).toBeInTheDocument();
});
