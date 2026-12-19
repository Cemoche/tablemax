import { useInsertionEffect, type RefObject } from "react";

/**
 * Keeps `ref.current` equal to the latest `value` ("latest value" ref), without writing the
 * ref while rendering: a render React discards (StrictMode, a concurrent render that is
 * thrown away) would leave the ref ahead of what is on screen. The write happens at commit,
 * in an insertion effect: it runs for the whole tree before any layout or passive effect and
 * before the browser can deliver an event, so every handler and effect sees the committed
 * value, exactly as when the ref was written during render. One exception: the layout CLEANUPS
 * (and deletions) of a descendant run before an ancestor's insertion effect and still see the old
 * value, so never read a synced ref in a layout cleanup. Declare the ref with
 * `useRef(value)` so a read during the first render sees the initial value.
 */
export function useSyncRef<T>(ref: RefObject<T>, value: T): void {
  useInsertionEffect(() => {
    ref.current = value;
  });
}
