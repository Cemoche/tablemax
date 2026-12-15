import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { QueryRun } from "../../stores/queryRuns";
import { ResultsPanel } from "./ResultsPanel";

// The canvas grid does not run in jsdom.
vi.mock("../grid/DataGrid", () => ({ DataGrid: () => <div data-testid="grid" /> }));

const VIEWPORT = 400;
/** jsdom lays nothing out: a row is 20 px a line of its text (the list adds its 8 px gap). */
const LINE = 20;
/** The height a row measures, by default LINE per line of its text; tests change it. */
let heightOf = (li: HTMLElement) => (li.textContent ?? "").split("\n").length * LINE;

/** A ResizeObserver the tests fire by hand (jsdom has none). */
class FakeResizeObserver {
  static all: FakeResizeObserver[] = [];
  static observed = 0;
  static unobserved = 0;
  els = new Set<Element>();
  constructor(private cb: ResizeObserverCallback) {
    FakeResizeObserver.all.push(this);
  }
  observe(el: Element) {
    FakeResizeObserver.observed++;
    this.els.add(el);
  }
  unobserve(el: Element) {
    FakeResizeObserver.unobserved++;
    this.els.delete(el);
  }
  disconnect() {
    this.els.clear();
  }
  fire() {
    if (this.els.size === 0) return;
    this.cb([...this.els].map((target) => ({ target }) as ResizeObserverEntry), this as unknown as ResizeObserver);
  }
}
/** Every observed element reports its (new) size. */
const resizeAll = () => act(() => FakeResizeObserver.all.forEach((o) => o.fire()));

beforeEach(() => {
  FakeResizeObserver.all = [];
  FakeResizeObserver.observed = 0;
  FakeResizeObserver.unobserved = 0;
  heightOf = (li) => (li.textContent ?? "").split("\n").length * LINE;
  vi.stubGlobal("ResizeObserver", FakeResizeObserver);
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(VIEWPORT);
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    return { top: 0, height: this.tagName === "LI" ? heightOf(this) : 0 } as DOMRect;
  });
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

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
const topOf = (li: HTMLElement) => Number.parseFloat(li.style.top);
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
  expect(list.parentElement).not.toHaveAttribute("role");
  expect(screen.queryByRole("region")).not.toBeInTheDocument();
  expect(screen.getByText(strings.query.running)).toBeInTheDocument();
});

const failedRun = (n: number, statements = statementsOf(n)) =>
  runOf(statements, {
    results: statements.slice(0, n - 1).map((_, index) => ({ index, outcome: { result: null, rowsAffected: 1, elapsedMs: 2 } })),
    error: { index: n - 1, kind: "query", message: "syntax error at or near x" },
  });
/** The failed entry is mounted and wholly inside the viewport. */
const expectFailedInView = (height: number) => {
  const li = screen.getByRole("alert").closest("li") as HTMLElement;
  const top = topOf(li);
  const st = scroller().scrollTop;
  expect(top).toBeGreaterThanOrEqual(st);
  expect(top + height).toBeLessThanOrEqual(st + VIEWPORT);
};

test("tall entries: the failed one is really in view after the jump, and stays there as rows above measure taller", async () => {
  // Rows far taller than the estimate (2000 characters of SQL and status lines).
  heightOf = () => 320;
  await openMessages(failedRun(5000));
  expectFailedInView(320);
  // Mounted rows are measured again, taller (a width change rewraps them): still in view.
  heightOf = () => 380;
  resizeAll();
  expectFailedInView(380);
});

test("a user scroll releases the pin: later measures no longer pull the list back to the failed entry", async () => {
  heightOf = () => 320;
  await openMessages(failedRun(3000));
  const pinnedAt = scroller().scrollTop;
  scrollTo(pinnedAt - 5000);
  const at = scroller().scrollTop;
  heightOf = () => 330;
  resizeAll();
  // Only the anchoring of the rows above moved it, by much less than the way back to the end.
  expect(Math.abs(scroller().scrollTop - at)).toBeLessThan(1000);
});

test("rows above the viewport measured taller do not move what is under the user's eyes", async () => {
  await openMessages(runOf(statementsOf(500)));
  scrollTo(200 * (LINE + 8));
  const watched = rowCovering(scroller().scrollTop + 100) as HTMLElement;
  const name = watched.textContent;
  const before = topOf(watched) - scroller().scrollTop;
  const firstShown = Number(rowCovering(scroller().scrollTop)?.getAttribute("aria-posinset"));
  // The overscan rows above the first visible one rewrap to three lines.
  heightOf = (li) => (Number(li.getAttribute("aria-posinset")) < firstShown ? 3 * LINE : LINE);
  resizeAll();
  const again = screen.getAllByRole("listitem").find((li) => li.textContent === name) as HTMLElement;
  expect(topOf(again) - scroller().scrollTop).toBe(before);
});

test("crossing the window threshold mid-run keeps the scroller, the rows and the scroll position", async () => {
  const statements = statementsOf(200);
  const running = (n: number) =>
    runOf(statements, {
      running: true,
      results: statements.slice(0, n).map((_, index) => ({ index, outcome: { result: null, rowsAffected: 1, elapsedMs: 2 } })),
    });
  const { rerender } = render(<ResultsPanel run={running(59)} />);
  await userEvent.click(screen.getByRole("tab", { name: strings.query.messageTab }));
  const box = scroller();
  const first = screen.getByText("select 3").closest("li");
  act(() => {
    box.scrollTop = 60;
    fireEvent.scroll(box);
  });
  rerender(<ResultsPanel run={running(60)} />);
  expect(scroller()).toBe(box);
  expect(screen.getByText("select 3").closest("li")).toBe(first);
  expect(box.scrollTop).toBe(60);
  expect(box).toHaveAttribute("tabindex", "0");
  expect(screen.getAllByRole("listitem").length).toBeLessThan(60);
});

test("the windowed scroller is a region named after the Message tab", async () => {
  await openMessages(runOf(statementsOf(500)));
  expect(screen.getByRole("region", { name: strings.query.messageTab })).toBe(scroller());
});

test("scrolling within the mounted rows does not re-observe them (stable ref callbacks)", async () => {
  await openMessages(runOf(statementsOf(500)));
  scrollTo(100 * (LINE + 8));
  const observed = FakeResizeObserver.observed;
  const unobserved = FakeResizeObserver.unobserved;
  scrollTo(scroller().scrollTop + 3);
  expect(FakeResizeObserver.observed).toBe(observed);
  expect(FakeResizeObserver.unobserved).toBe(unobserved);
});

/** The live region of the copy notice (mounted empty, filled after a copy). */
const notice = () => document.querySelector('[aria-live="polite"]') as HTMLElement;

const mockClipboard = (writeText: (text: string) => Promise<void>) => {
  const fn = vi.fn(writeText);
  Object.defineProperty(navigator, "clipboard", { value: { writeText: fn }, configurable: true });
  return fn;
};

test("Copy all messages copies every entry of a small batch, in order, as the list shows it", async () => {
  const writeText = mockClipboard(async () => {});
  const statements = statementsOf(3);
  await openMessages(
    runOf(statements, {
      results: statements.slice(0, 2).map((_, index) => ({ index, outcome: { result: null, rowsAffected: 1, elapsedMs: 2 } })),
      error: { index: 2, kind: "query", message: "boom" },
    }),
  );
  await userEvent.click(screen.getByRole("button", { name: strings.query.copyAllMessages }));
  expect(writeText).toHaveBeenCalledWith(
    [
      `#1\nselect 1\n${strings.query.rowsAffected(1, 1, 2)}`,
      `#2\nselect 2\n${strings.query.rowsAffected(2, 1, 2)}`,
      `#3\nselect 3\n${strings.query.failed(3, "boom")}`,
    ].join("\n\n"),
  );
  expect(notice()).toHaveTextContent(strings.query.messagesCopied(3, 3));
});

test("Copy all messages covers entries that are not mounted, cuts SQL like the list, and stops at 1 MiB", async () => {
  const writeText = mockClipboard(async () => {});
  const statements = Array.from({ length: 3000 }, (_, i) => `select ${i + 1} ${"x".repeat(2500)}`);
  await openMessages(runOf(statements));
  await userEvent.click(screen.getByRole("button", { name: strings.query.copyAllMessages }));
  const text = writeText.mock.calls[0][0];
  expect(new TextEncoder().encode(text).length).toBeLessThanOrEqual(1024 * 1024 + 200);
  const blocks = text.split("\n\n");
  const copied = blocks.length - 1;
  expect(copied).toBeGreaterThan(400);
  expect(blocks[0]).toBe(`#1\n${strings.query.sqlCut(statements[0].slice(0, 2000))}\n${strings.query.rowsAffected(1, 1, 2)}`);
  expect(blocks[copied - 1].startsWith(`#${copied}\n`)).toBe(true);
  expect(blocks[copied]).toBe(strings.query.messagesCopyCut(3000 - copied));
  expect(notice()).toHaveTextContent(strings.query.messagesCopied(copied, 3000));
});

test("over 1 MiB the copy cuts the middle: the failed entry and the run's own lines are always there", async () => {
  const writeText = mockClipboard(async () => {});
  const statements = Array.from({ length: 3000 }, (_, i) => `select ${i + 1} ${"x".repeat(2500)}`);
  await openMessages(
    runOf(statements, {
      results: statements.slice(0, 2999).map((_, index) => ({ index, outcome: { result: null, rowsAffected: 1, elapsedMs: 2 } })),
      error: { index: 2999, kind: "connectionLost", message: "server closed the connection" },
    }),
  );
  expect(notice()).toBeEmptyDOMElement();
  await userEvent.click(screen.getByRole("button", { name: strings.query.copyAllMessages }));
  const text = writeText.mock.calls[0][0];
  expect(new TextEncoder().encode(text).length).toBeLessThanOrEqual(1024 * 1024);
  const blocks = text.split("\n\n");
  expect(blocks[0].startsWith("#1\n")).toBe(true);
  expect(blocks[blocks.length - 1]).toBe(strings.query.connectionLostHint);
  expect(blocks[blocks.length - 2]).toBe(
    `#3000\n${strings.query.sqlCut(statements[2999].slice(0, 2000))}\n${strings.query.failed(3000, "server closed the connection")}`,
  );
  const head = blocks.length - 3;
  expect(blocks[head - 1].startsWith(`#${head}\n`)).toBe(true);
  expect(blocks[head]).toBe(strings.query.messagesCopyCut(2999 - head));
  expect(notice()).toHaveTextContent(strings.query.messagesCopied(head + 1, 3000));
});

test("a copy during a run says it holds the entries so far", async () => {
  mockClipboard(async () => {});
  await openMessages(runOf(statementsOf(4), { running: true }));
  await userEvent.click(screen.getByRole("button", { name: strings.query.copyAllMessages }));
  expect(notice()).toHaveTextContent(strings.query.messagesCopied(4, 4, true));
});

test("the user's intent to scroll (wheel, key, press) releases the pin before any scroll event", async () => {
  heightOf = () => 320;
  for (const intent of [
    (el: HTMLElement) => fireEvent.wheel(el, { deltaY: -100 }),
    (el: HTMLElement) => fireEvent.keyDown(el, { key: "PageUp" }),
    (el: HTMLElement) => fireEvent.pointerDown(el),
  ]) {
    const { unmount } = render(<ResultsPanel run={failedRun(3000)} />);
    await userEvent.click(screen.getByRole("tab", { name: strings.query.messageTab }));
    const box = scroller();
    const pinnedAt = box.scrollTop;
    intent(box);
    // A move that lands before its scroll event, then rows measure taller: no pull back.
    box.scrollTop = pinnedAt - 3000;
    heightOf = () => 330;
    resizeAll();
    expect(Math.abs(box.scrollTop - (pinnedAt - 3000))).toBeLessThan(1000);
    heightOf = () => 320;
    unmount();
  }
});

test("a clipboard failure says so", async () => {
  mockClipboard(async () => {
    throw new Error("denied");
  });
  await openMessages(runOf(statementsOf(5)));
  await userEvent.click(screen.getByRole("button", { name: strings.query.copyAllMessages }));
  expect(notice()).toHaveTextContent(strings.query.messagesCopyFailed);
});
