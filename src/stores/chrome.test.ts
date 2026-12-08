import { afterEach, expect, test, vi } from "vitest";
import { ROW_DETAILS_OPEN_KEY } from "./chrome";

/** The store as a new start of the app loads it. */
const freshStore = async () => {
  vi.resetModules();
  return (await import("./chrome")).useChrome;
};

afterEach(() => {
  vi.restoreAllMocks();
  localStorage.removeItem(ROW_DETAILS_OPEN_KEY);
});

test("the row details panel is closed on a first start", async () => {
  expect((await freshStore()).getState().rowDetailsOpen).toBe(false);
});

test("the row details open state is kept for the next start, like its width (#156)", async () => {
  let chrome = await freshStore();
  chrome.getState().toggleRowDetails();
  chrome = await freshStore();
  expect(chrome.getState().rowDetailsOpen).toBe(true);
  chrome.getState().setRowDetails(false);
  chrome = await freshStore();
  expect(chrome.getState().rowDetailsOpen).toBe(false);
  chrome.getState().setRowDetails(true);
  chrome = await freshStore();
  expect(chrome.getState().rowDetailsOpen).toBe(true);
});

test("an unreadable saved value starts closed; storage failures never throw", async () => {
  localStorage.setItem(ROW_DETAILS_OPEN_KEY, "maybe");
  expect((await freshStore()).getState().rowDetailsOpen).toBe(false);
  vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
    throw new Error("denied");
  });
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new Error("denied");
  });
  const chrome = await freshStore();
  expect(chrome.getState().rowDetailsOpen).toBe(false);
  expect(() => chrome.getState().toggleRowDetails()).not.toThrow();
  expect(chrome.getState().rowDetailsOpen).toBe(true);
});
