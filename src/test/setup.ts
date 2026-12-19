import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import { afterEach } from "vitest";
import { __setNonLatinLayoutForTests } from "../lib/shortcuts";
import { watchSecretLeaks } from "./secretLeaks";
import { assertNoUnexpectedRootFailure, assertNoUnexpectedTabFailure, watchTabFailures } from "./tabFailures";

// A password field or a SecretInput that gets a `value` attribute (the typed secret in the
// markup) fails the test it happens in (#372).
const secretLeaks = typeof document === "undefined" ? null : watchSecretLeaks(document);
// A tab's content that throws is caught by TabErrorBoundary, the rest of the window by
// RootErrorBoundary, and only logged: it fails the test it happens in, unless the test expects
// it (tabFailures.ts).
watchTabFailures();

afterEach(() => {
  const leaks = secretLeaks?.take() ?? [];
  cleanup();
  // The layout tracker's state is module-wide: each test starts on a Latin layout (#131).
  __setNonLatinLayoutForTests(false);
  if (leaks.length > 0) throw new Error(`A secret field put its value in the markup (#372): ${leaks.join("; ")}`);
  // Each watch is checked (and reset) whatever the other one says.
  const failures = [assertNoUnexpectedTabFailure, assertNoUnexpectedRootFailure].flatMap((check) => {
    try {
      check();
      return [];
    } catch (e) {
      return [e];
    }
  });
  if (failures.length > 0) throw failures[0];
});

// cmdk measures its list with ResizeObserver and scrolls the selected item into view;
// jsdom has neither.
class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}
if (typeof globalThis.ResizeObserver === "undefined") {
  globalThis.ResizeObserver = ResizeObserverStub as unknown as typeof ResizeObserver;
}
if (typeof Element !== "undefined" && !Element.prototype.scrollIntoView) {
  Element.prototype.scrollIntoView = () => {};
}
