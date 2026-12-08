/**
 * The backend holds this window's close back and asks its page to flush its session first
 * (event `session-flush-requested`, sent to this window only). The page listens on its own
 * window: the global `listen` of `@tauri-apps/api/event` receives every event whatever its
 * target, so a window would flush and confirm on the close request of another one. This
 * wrapper exists so tests can mock the event API; outside Tauri (`pnpm web`, tests) it does
 * nothing.
 */
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";

const FLUSH_EVENT = "session-flush-requested";

/** What a close request says (the event's payload). `quitting`: the whole app is quitting. */
export interface FlushRequest {
  quitting: boolean;
}

/** The request of a payload; a missing or malformed one is a plain window close. */
export function flushRequestFrom(payload: unknown): FlushRequest {
  const quitting =
    typeof payload === "object" && payload !== null && (payload as { quitting?: unknown }).quitting === true;
  return { quitting };
}

/** Calls `handler` on each close request of this window; resolves to the unlisten function. */
export async function onFlushRequested(handler: (request: FlushRequest) => void): Promise<() => void> {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) return () => {};
  try {
    return await getCurrentWebviewWindow().listen<unknown>(FLUSH_EVENT, (event) =>
      handler(flushRequestFrom(event.payload)),
    );
  } catch {
    return () => {};
  }
}
