import { strings } from "../lib/strings";

// TabErrorBoundary catches what a tab's content throws and only logs it (console.error with
// `strings.workspace.tabFailedLog` first): without this watch, a test whose tab throws by
// mistake would pass with an error panel on screen. setup.ts installs it and fails such a test,
// unless the test replaced console.error itself (`vi.spyOn(console, "error").mockImplementation`)
// or called `expectTabFailure()`.

const ORIGINAL = Symbol.for("tablemax.test.consoleError");
let failures: unknown[] = [];
let expected = false;

/** Wraps console.error (once per test file, over the real one) to record caught tab failures. */
export function watchTabFailures(): void {
  const g = globalThis as unknown as Record<symbol, typeof console.error | undefined>;
  const forward = g[ORIGINAL] ?? console.error;
  g[ORIGINAL] = forward;
  console.error = (...args: unknown[]) => {
    if (args[0] === strings.workspace.tabFailedLog) failures.push(args[1]);
    forward.apply(console, args);
  };
}

/** The current test shows a tab's error panel on purpose. */
export function expectTabFailure(): void {
  expected = true;
}

/** Throws when a tab failed in this test without `expectTabFailure()`; resets for the next one. */
export function assertNoUnexpectedTabFailure(): void {
  const caught = failures;
  const allowed = expected;
  failures = [];
  expected = false;
  if (caught.length === 0 || allowed) return;
  const what = caught.map((e) => (e instanceof Error ? e.message : String(e))).join("; ");
  throw new Error(`A tab's content threw and TabErrorBoundary caught it (expectTabFailure() if the test means it): ${what}`);
}
