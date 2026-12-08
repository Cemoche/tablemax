import { useLayoutEffect, useRef } from "react";
import { type PaneIndex, type Workspace, paneActiveTabId } from "../../stores/workspaces";

/** The two places a pane renders in (React keys), whatever pane they show. */
export type Slot = "a" | "b";
const other = (s: Slot): Slot => (s === "a" ? "b" : "a");

/** What the last render put on screen: each pane's slot, the slots in DOM order, the tab each slot shows. */
export interface SlotState {
  slots: Slot[];
  dom: Slot[];
  shown: Partial<Record<Slot, string | null>>;
}

export const INITIAL_SLOTS: SlotState = { slots: ["a"], dom: [], shown: {} };

/**
 * Each pane's slot (index = pane) and the slots' DOM order for this render. A slot keeps its
 * content mounted while it shows the same tab, so the panes take the slots that already show
 * their active tabs: a tab that changes pane (the split ends, its pane's last tab closes, a
 * tab moves) keeps its editor, its unsaved text, its grid and its scroll. Two slots mounted
 * before and after keep their DOM places (CSS `order` puts the panes in place, no DOM move
 * that would drop the focus); a slot mounted anew goes to its pane's place, so the DOM order
 * (Tab key, screen readers) follows the screen whenever no mounted content has to move.
 */
export function assignSlots(prev: SlotState, actives: (string | null)[]): { slots: Slot[]; dom: Slot[] } {
  const first = prev.slots[0];
  const kept = (slots: Slot[]) =>
    slots.filter((s, p) => actives[p] !== null && prev.dom.includes(s) && prev.shown[s] === actives[p]).length;
  const same = [first, other(first)].slice(0, actives.length);
  const swapped = [other(first), first].slice(0, actives.length);
  const slots = kept(swapped) > kept(same) ? swapped : same;
  const dom = slots.every((s) => prev.dom.includes(s)) ? prev.dom.filter((s) => slots.includes(s)) : slots;
  return { slots, dom };
}

/** `assignSlots` for the workspace's panes, from what the last committed render showed. */
export function usePaneSlots(w: Workspace): { slots: Slot[]; dom: Slot[] } {
  const prev = useRef<SlotState>(INITIAL_SLOTS);
  const panes: PaneIndex[] = w.split ? [0, 1] : [0];
  const actives = panes.map((p) => paneActiveTabId(w, p));
  const { slots, dom } = assignSlots(prev.current, actives);
  useLayoutEffect(() => {
    prev.current = { slots, dom, shown: Object.fromEntries(slots.map((s, p) => [s, actives[p]])) };
  });
  return { slots, dom };
}
