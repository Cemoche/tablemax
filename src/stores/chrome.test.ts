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

test("users requests name their workspace and count up; the host offer is dropped only by its own workspace", async () => {
  const chrome = await freshStore();
  expect(chrome.getState().usersRequest).toBeNull();
  expect(chrome.getState().usersHost).toBeNull();
  chrome.getState().requestUsers("w1");
  expect(chrome.getState().usersRequest).toEqual({ workspaceId: "w1", seq: 1 });
  // The same workspace twice is two requests.
  chrome.getState().requestUsers("w1");
  chrome.getState().requestUsers("w2");
  expect(chrome.getState().usersRequest).toEqual({ workspaceId: "w2", seq: 3 });

  chrome.getState().setUsersHost("w1", true);
  expect(chrome.getState().usersHost).toBe("w1");
  // Offering again changes nothing (no new state, no re-render).
  const before = chrome.getState();
  chrome.getState().setUsersHost("w1", true);
  expect(chrome.getState()).toBe(before);
  // Another view takes over; the first one withdrawing later keeps the new offer.
  chrome.getState().setUsersHost("w2", true);
  chrome.getState().setUsersHost("w1", false);
  expect(chrome.getState().usersHost).toBe("w2");
  chrome.getState().setUsersHost("w2", false);
  expect(chrome.getState().usersHost).toBeNull();
});
