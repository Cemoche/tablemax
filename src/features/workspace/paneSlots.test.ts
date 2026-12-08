import { afterEach, expect, test } from "vitest";
import { INITIAL_SLOTS, type SlotState, assignSlots, captureViewState, restoreViewState } from "./paneSlots";

/** Both panes on screen: slot a shows `first`, slot b shows `second`. */
const shown = (first: string, second: string): SlotState => ({
  slots: ["a", "b"],
  dom: ["a", "b"],
  shown: { a: first, b: second },
});

afterEach(() => {
  document.body.replaceChildren();
});

test("the slots come back in screen order: first pane, second pane", () => {
  expect(assignSlots(INITIAL_SLOTS, ["t1"])).toEqual(["a"]);
  // A split opens: the pane that keeps its tab keeps its slot, the new one mounts after it.
  expect(assignSlots({ slots: ["a"], dom: ["a"], shown: { a: "t1" } }, ["t1", "q1"])).toEqual(["a", "b"]);
  // Nothing moved: nothing changes.
  expect(assignSlots(shown("t1", "t2"), ["t1", "t2"])).toEqual(["a", "b"]);
  expect(assignSlots(shown("t1", "t2"), ["q1", "t2"])).toEqual(["a", "b"]);
});

test("a tab that moves to the other pane keeps its slot, and the slots swap places with their panes (#267)", () => {
  // t1, shown on the left (slot a), moves right: slot a is the second pane's now, after b.
  expect(assignSlots(shown("t1", "t2"), ["q1", "t1"])).toEqual(["b", "a"]);
  // t2, shown on the right (slot b), moves left: slot b comes first.
  expect(assignSlots(shown("t1", "t2"), ["t2", "q1"])).toEqual(["b", "a"]);
  // Once swapped, the order is stable.
  const swapped: SlotState = { slots: ["b", "a"], dom: ["b", "a"], shown: { b: "q1", a: "t1" } };
  expect(assignSlots(swapped, ["q1", "t1"])).toEqual(["b", "a"]);
  // Without a split the tab alone opens the right pane: its slot is the second, a new one the first.
  expect(assignSlots({ slots: ["a"], dom: ["a"], shown: { a: "t1" } }, ["q1", "t1"])).toEqual(["b", "a"]);
  // The split ends from the second pane: its slot stays.
  expect(assignSlots(shown("t1", "t2"), ["t2"])).toEqual(["b"]);
});

function tree() {
  const root = document.createElement("div");
  const scroller = document.createElement("div");
  const button = document.createElement("button");
  scroller.append(button);
  root.append(scroller);
  const fallback = document.createElement("div");
  fallback.setAttribute("data-tab-content", "");
  fallback.tabIndex = -1;
  document.body.append(root, fallback);
  return { root, scroller, button, fallback };
}

test("captureViewState and restoreViewState put back the focus and the scroll offsets a DOM move drops", () => {
  const { root, scroller, button } = tree();
  scroller.scrollTop = 40;
  scroller.scrollLeft = 7;
  button.focus();
  const saved = captureViewState(root);
  expect(saved.focus).toBe(button);
  expect(saved.scrolls).toEqual([{ el: scroller, top: 40, left: 7 }]);
  // What a browser does to a moved subtree.
  button.blur();
  scroller.scrollTop = 0;
  scroller.scrollLeft = 0;
  restoreViewState(saved);
  expect(button).toHaveFocus();
  expect(scroller.scrollTop).toBe(40);
  expect(scroller.scrollLeft).toBe(7);
});

test("the focus is given back only when the move dropped it, and never to an element that is gone", () => {
  const { root, button, fallback } = tree();
  const elsewhere = document.createElement("button");
  document.body.append(elsewhere);
  // A focus outside the panes is not the panes' to keep.
  elsewhere.focus();
  expect(captureViewState(root).focus).toBeNull();
  expect(captureViewState(null)).toEqual({ focus: null, scrolls: [] });
  // Something else took the focus meanwhile: it keeps it.
  button.focus();
  const saved = captureViewState(root);
  elsewhere.focus();
  restoreViewState(saved);
  expect(elsewhere).toHaveFocus();
  // The element went away with the move: the tab content takes the focus, not the body.
  button.focus();
  const gone = captureViewState(root);
  button.remove();
  restoreViewState(gone);
  expect(fallback).toHaveFocus();
});
