import * as ipc from "./ipc";
import { requestSessionSkip } from "./skipSession";

/** How long Reload window waits for the backend to close the window's connections. */
export const RELOAD_CLOSE_WAIT_MS = 2000;

/**
 * Reload window (RootErrorBoundary, #581): first asks the backend to close what it holds for
 * this window (`windowReady`: workspaces, SQL sessions and their transactions, transfers,
 * tunnels; the page that loads next knows none of them), then reloads the page, which restores
 * the saved session. The reload does not wait past `RELOAD_CLOSE_WAIT_MS` nor on a failure: the
 * backend's closes are bounded and go on by themselves once asked. Uses nothing but the IPC
 * module, so it works when the app's stores are what failed.
 */
export async function reloadWindow(reload: () => void = () => window.location.reload()): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    await Promise.race([
      Promise.resolve()
        .then(() => ipc.windowReady())
        .catch(() => {}),
      new Promise<void>((resolve) => {
        timer = setTimeout(resolve, RELOAD_CLOSE_WAIT_MS);
      }),
    ]);
  } finally {
    clearTimeout(timer);
    reload();
  }
}

/** Reload window without restoring the saved session (a crash that comes from the session itself). */
export function reloadWindowWithoutSession(reload?: () => void): Promise<void> {
  requestSessionSkip();
  return reloadWindow(reload);
}
