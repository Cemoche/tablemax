import * as ipc from "./ipc";

/** How long a workspace open waits at most for this page load's `windowReady`. */
export const PAGE_READY_WAIT_MS = 2000;

let ready: Promise<void> | null = null;
let settled = false;

/**
 * This page load's `windowReady` (#695), sent once whatever the number of callers: the backend
 * closes what it still holds for this window, opened by the page before this one (a reload, a
 * crashed webview). `main.tsx` starts it before the first render, and every workspace open
 * waits for it (`whenPageReady`), so it never closes a workspace of this page. The backend
 * already releases the window when a new page starts (`lib.rs`, `on_page_load`); this call
 * also closes what the gone page's last requests opened after that.
 *
 * Never rejects, and waits at most `PAGE_READY_WAIT_MS`: by then the backend has taken the
 * window's workspaces (the first thing the command does) and closes them by itself.
 */
export function pageReady(): Promise<void> {
  if (!ready) {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let sent: Promise<unknown>;
    try {
      // Sent now, not in a later task: before anything else of this page reaches the backend.
      sent = Promise.resolve(ipc.windowReady());
    } catch (e) {
      sent = Promise.reject(e);
    }
    ready = Promise.race([
      sent.then(
        () => {},
        () => {},
      ),
      new Promise<void>((resolve) => {
        timer = setTimeout(resolve, PAGE_READY_WAIT_MS);
      }),
    ]).finally(() => {
      clearTimeout(timer);
      settled = true;
    });
  }
  return ready;
}

/** What a workspace open awaits first: `pageReady()`, or nothing once it settled. */
export function whenPageReady(): Promise<void> | undefined {
  return settled ? undefined : pageReady();
}
