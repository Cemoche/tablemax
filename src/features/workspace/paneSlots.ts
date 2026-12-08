import { Component, type RefObject, useLayoutEffect, useRef } from "react";
import { type PaneIndex, type Workspace, paneActiveTabId } from "../../stores/workspaces";
import { restoreFocus } from "./focusActiveTab";

/** The two places a pane renders in (React keys), whatever pane they show. */
export type Slot = "a" | "b";
const other = (s: Slot): Slot => (s === "a" ? "b" : "a");

/** What the last render put on screen: each pane's slot, the slots mounted, the tab each slot shows. */
export interface SlotState {
  slots: Slot[];
  dom: Slot[];
  shown: Partial<Record<Slot, string | null>>;
}

export const INITIAL_SLOTS: SlotState = { slots: ["a"], dom: [], shown: {} };

/**
 * Each pane's slot (index = pane) for this render. A slot keeps its content mounted while it
 * shows the same tab, so the panes take the slots that already show their active tabs: a tab
 * that changes pane (the split ends, its pane's last tab closes, a tab moves) keeps its
 * editor, its unsaved text, its grid and its scroll.
 *
 * The slots render in this order, so the DOM order (Tab key, screen readers) is always the
 * screen's: the first pane before the second (WCAG 2.4.3). When a tab moves to the other pane
 * while both stay mounted, the two slots swap panes and React moves their nodes, without
 * remounting them; `KeepViewOnReorder` puts back what a DOM move drops (#267).
 */
export function assignSlots(prev: SlotState, actives: (string | null)[]): Slot[] {
  const first = prev.slots[0];
  const kept = (slots: Slot[]) =>
    slots.filter((s, p) => actives[p] !== null && prev.dom.includes(s) && prev.shown[s] === actives[p]).length;
  const same = [first, other(first)].slice(0, actives.length);
  const swapped = [other(first), first].slice(0, actives.length);
  return kept(swapped) > kept(same) ? swapped : same;
}

/** `assignSlots` for the workspace's panes, from what the last committed render showed. */
export function usePaneSlots(w: Workspace): Slot[] {
  const prev = useRef<SlotState>(INITIAL_SLOTS);
  const panes: PaneIndex[] = w.split ? [0, 1] : [0];
  const actives = panes.map((p) => paneActiveTabId(w, p));
  const slots = assignSlots(prev.current, actives);
  useLayoutEffect(() => {
    prev.current = { slots, dom: slots, shown: Object.fromEntries(slots.map((s, p) => [s, actives[p]])) };
  });
  return slots;
}

/** What a browser drops from a subtree it moves in the DOM: the focus and the scroll offsets. */
export interface ViewState {
  focus: Element | null;
  scrolls: { el: Element; top: number; left: number }[];
}

/** The focused element inside `root` and every scrolled element of it, before a DOM move. */
export function captureViewState(root: Element | null): ViewState {
  if (!root) return { focus: null, scrolls: [] };
  const active = document.activeElement;
  const scrolls: ViewState["scrolls"] = [];
  for (const el of [root, ...root.querySelectorAll("*")]) {
    if (el.scrollTop !== 0 || el.scrollLeft !== 0) scrolls.push({ el, top: el.scrollTop, left: el.scrollLeft });
  }
  return { focus: active && active !== root && root.contains(active) ? active : null, scrolls };
}

/**
 * Puts back what `captureViewState` saved, after the move: the scroll offsets of what is still
 * there, and the focus if the move dropped it (then it is nowhere). The focus goes back to its
 * element, or, when that is gone or now in the pane that is not the focused one, to the
 * focused pane's content (`restoreFocus`): never into the other pane.
 */
export function restoreViewState(saved: ViewState): void {
  for (const { el, top, left } of saved.scrolls) {
    if (!el.isConnected) continue;
    if (el.scrollTop !== top) el.scrollTop = top;
    if (el.scrollLeft !== left) el.scrollLeft = left;
  }
  const now = document.activeElement;
  if (saved.focus && (!now || now === document.body)) restoreFocus(saved.focus);
}

interface KeepProps {
  /** The slots in DOM order, joined ("ab", "ba", "a"). */
  order: string;
  /** The element whose children are the panes. */
  root: RefObject<HTMLElement | null>;
}

/**
 * Keeps the focus and the scroll offsets of the panes when their two slots swap places in the
 * DOM (a tab moved to the other pane, see `assignSlots`). A class for `getSnapshotBeforeUpdate`:
 * it reads the DOM before React moves the nodes, and `componentDidUpdate` puts the state back
 * before the browser paints. It renders nothing.
 */
export class KeepViewOnReorder extends Component<KeepProps> {
  getSnapshotBeforeUpdate(prev: KeepProps): ViewState | null {
    const { order, root } = this.props;
    return prev.order !== order && prev.order.length === order.length ? captureViewState(root.current) : null;
  }

  componentDidUpdate(_props: KeepProps, _state: unknown, saved: ViewState | null) {
    if (saved) restoreViewState(saved);
  }

  render() {
    return null;
  }
}
