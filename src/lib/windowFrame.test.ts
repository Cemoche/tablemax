import { afterEach, expect, test } from "vitest";
import { SYSTEM_TITLE_BAR_GLOBAL, hasSystemTitleBar } from "./windowFrame";

const set = (value: unknown) => {
  (window as unknown as Record<string, unknown>)[SYSTEM_TITLE_BAR_GLOBAL] = value;
};

afterEach(() => {
  delete (window as unknown as Record<string, unknown>)[SYSTEM_TITLE_BAR_GLOBAL];
});

test("title_bar_from_the_window (#153): what Rust built the window with, our own title bar when unknown", () => {
  set(true);
  expect(hasSystemTitleBar()).toBe(true);
  set(false);
  expect(hasSystemTitleBar()).toBe(false);
  // No script (a browser preview) or a value of the wrong type: unknown, so not the system
  // title bar — two title bars beat none.
  delete (window as unknown as Record<string, unknown>)[SYSTEM_TITLE_BAR_GLOBAL];
  expect(hasSystemTitleBar()).toBe(false);
  set("true");
  expect(hasSystemTitleBar()).toBe(false);
});
