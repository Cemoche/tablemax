import { create } from "zustand";

/**
 * What closing this window (or quitting) would lose or interrupt, as the question lists it.
 * Built from this page's own stores only: every window has its own, so it holds this window's
 * workspaces and nothing of another one.
 */
export interface WindowCloseRequest {
  /** The whole app is quitting (the flush event's payload), not just this window closing. */
  quitting: boolean;
  /**
   * The quit is a log out, restart or shut down of the system, which this question stopped
   * (macOS does not resume it): the question says so.
   */
  systemRequest?: boolean;
  /** Pending row and structure changes, in how many tabs (both panes of a split). */
  count: number;
  tabs: number;
  /** A commit of some of them runs or lost its connection: they may be written or not. */
  unsure: boolean;
  /** The tables holding them, in tab order (a table open in both panes appears once per tab). */
  tables: string[];
  /** Queries still running (closing cancels them). */
  queries: number;
  /** Imports and exports in flight (closing cancels them). */
  transfers: number;
  /** What is pending could not be computed: the question says it does not know. */
  unchecked?: boolean;
  /** The session could not be written: this window's tabs may not come back. */
  saveFailed: boolean;
}

interface WindowCloseState {
  /** The open question (shown by `CloseConfirm`), if any. */
  request: WindowCloseRequest | null;
  /** Shows `req` and resolves with the answer: true discards and closes, false cancels. */
  ask: (req: WindowCloseRequest) => Promise<boolean>;
  /** "Discard and Close" (or "Quit"): the page then saves its session and confirms the close. */
  discard: () => void;
  /** "Cancel" and Escape: the window stays. */
  cancel: () => void;
}

let answer: ((discard: boolean) => void) | null = null;

export const useWindowClose = create<WindowCloseState>((set, get) => {
  const settle = (discard: boolean) => {
    const resolve = answer;
    answer = null;
    set({ request: null });
    resolve?.(discard);
  };
  return {
    request: null,
    ask: (req) =>
      new Promise<boolean>((resolve) => {
        // One question at a time: a new one answers the previous one with Cancel.
        if (get().request) settle(false);
        answer = resolve;
        set({ request: req });
      }),
    discard: () => settle(true),
    cancel: () => settle(false),
  };
});
