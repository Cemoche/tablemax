import { strings } from "../lib/strings";

// The error boundaries catch what renders under them and only log it (console.error with their
// log line first): TabErrorBoundary (`strings.workspace.tabFailedLog`) and RootErrorBoundary
// (`strings.window.failedLog`, #581). Without this watch, a test that throws by mistake would
// pass with an error panel on screen. setup.ts installs it and fails such a test, unless the
// test replaced console.error itself (`vi.spyOn(console, "error").mockImplementation`) or
// called `expectTabFailure()` / `expectRootFailure()`.

const ORIGINAL = Symbol.for("tablemax.test.consoleError");

interface Watch {
  boundary: string;
  log: string;
  failures: unknown[];
  expected: boolean;
}
const tab: Watch = { boundary: "TabErrorBoundary", log: strings.workspace.tabFailedLog, failures: [], expected: false };
const root: Watch = { boundary: "RootErrorBoundary", log: strings.window.failedLog, failures: [], expected: false };

/** Wraps console.error (once per test file, over the real one) to record caught failures. */
export function watchTabFailures(): void {
  const g = globalThis as unknown as Record<symbol, typeof console.error | undefined>;
  const forward = g[ORIGINAL] ?? console.error;
  g[ORIGINAL] = forward;
  console.error = (...args: unknown[]) => {
    for (const w of [tab, root]) if (args[0] === w.log) w.failures.push(args[1]);
    forward.apply(console, args);
  };
}

/** The current test shows a tab's error panel on purpose. */
export function expectTabFailure(): void {
  tab.expected = true;
}

/** The current test shows the window's error panel on purpose. */
export function expectRootFailure(): void {
  root.expected = true;
}

/** Takes what `w` recorded in this test (reset for the next one): the error to throw, if any. */
function unexpected(w: Watch, where: string, hint: string): Error | null {
  const caught = w.failures;
  const allowed = w.expected;
  w.failures = [];
  w.expected = false;
  if (caught.length === 0 || allowed) return null;
  const what = caught.map((e) => (e instanceof Error ? e.message : String(e))).join("; ");
  return new Error(`${where} threw and ${w.boundary} caught it (${hint} if the test means it): ${what}`);
}

/** Throws when a tab failed in this test without `expectTabFailure()`; resets for the next one. */
export function assertNoUnexpectedTabFailure(): void {
  const error = unexpected(tab, "A tab's content", "expectTabFailure()");
  if (error) throw error;
}

/** Throws when the window's content failed in this test without `expectRootFailure()`; resets. */
export function assertNoUnexpectedRootFailure(): void {
  const error = unexpected(root, "The window's content", "expectRootFailure()");
  if (error) throw error;
}
