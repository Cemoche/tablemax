/**
 * "Reload without the session" (RootErrorBoundary, #700): a one-shot flag that survives the
 * page reload (session storage: per window, gone with it) and is read once by the next start.
 * Set, `restoreSession` opens nothing and the page writes no session while it lives
 * (`useSessionSkipped`, #735): the saved one stays on disk as it is and comes back at the next
 * start. A storage that is unavailable means the flag is simply not set.
 */
const KEY = "tablemax.skipSessionOnce";

/** Asks the next start to skip the saved session. */
export function requestSessionSkip(): void {
  try {
    window.sessionStorage.setItem(KEY, "1");
  } catch {
    // No storage: the reload restores the session as usual.
  }
}

/** Whether the next start was asked to skip the session; clears the flag (one shot). */
export function takeSessionSkip(): boolean {
  try {
    const set = window.sessionStorage.getItem(KEY) === "1";
    if (set) window.sessionStorage.removeItem(KEY);
    return set;
  } catch {
    return false;
  }
}
