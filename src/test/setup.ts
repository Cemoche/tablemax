import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import { afterEach } from "vitest";
import { __setNonLatinLayoutForTests } from "../lib/shortcuts";
import { watchSecretLeaks } from "./secretLeaks";

// A password field or a SecretInput that gets a `value` attribute (the typed secret in the
// markup) fails the test it happens in (#372).
const secretLeaks = typeof document === "undefined" ? null : watchSecretLeaks(document);

afterEach(() => {
  const leaks = secretLeaks?.take() ?? [];
  cleanup();
  // The layout tracker's state is module-wide: each test starts on a Latin layout (#131).
  __setNonLatinLayoutForTests(false);
  if (leaks.length > 0) throw new Error(`A secret field put its value in the markup (#372): ${leaks.join("; ")}`);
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
