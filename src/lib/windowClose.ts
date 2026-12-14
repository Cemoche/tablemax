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

/** What a close request says (the event's payload, `close_gate::FlushPayload` in Rust). */
export interface FlushRequest {
  /** The whole app is quitting, not only this window. */
  quitting: boolean;
  /**
   * The quit is a log out, restart or shut down of the system (macOS). If the page asks, that
   * log out is cancelled and does not resume by itself: the question says so (#585).
   */
  systemRequest: boolean;
}

/** The request of a payload; a missing or malformed one is a plain window close. */
export function flushRequestFrom(payload: unknown): FlushRequest {
  const fields = typeof payload === "object" && payload !== null ? (payload as Record<string, unknown>) : {};
  const quitting = fields.quitting === true;
  return { quitting, systemRequest: quitting && fields.systemRequest === true };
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
