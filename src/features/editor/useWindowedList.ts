import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";

/** Rows kept rendered above and below the visible ones. */
export const WINDOW_OVERSCAN = 6;
/** Before the list is measured (and in tests, where nothing is laid out). */
export const WINDOW_FALLBACK_VIEWPORT = 600;
/** Height assumed for a row that has not been drawn yet; replaced by its measure once it is. */
export const WINDOW_ESTIMATE = 40;
/**
 * How many scroll corrections in a row a pinned row gets to settle (rows mount, measure
 * taller, push it, it is scrolled to again…) before the pin gives up.
 */
export const PIN_MAX_PASSES = 32;

export type RowKey = string | number;

/** Keys that scroll a focused scroller natively. */
const SCROLL_KEYS = new Set(["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "]);

/** The row that contains offset `y` (binary search over the row tops). */
function rowAt(offsets: readonly number[], count: number, y: number) {
  let lo = 0;
  let hi = count - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (offsets[mid] <= y) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

/**
 * Windowing for a list of rows of different heights (the Message view of a long script):
 * only the rows near the viewport are rendered, absolutely placed at the offset the measured
 * (else estimated) heights of the rows before them give, plus `gap` after each row. Heights
 * come from the rows themselves (`getBoundingClientRect` when a row mounts, a ResizeObserver
 * afterwards) and are kept by row KEY, so an entry replaced by another one at the same place
 * (a statement's partial result replaced by its error) never inherits its height.
 *
 * - `scroller` goes on the scrolling element (the list right inside its top padding),
 *   `measure(key)` is the ref callback of each row (stable per key). The rows can be measured
 *   while the list is drawn plainly (`indices` is then unused): switching to the window later
 *   starts from real heights, not estimates.
 * - Scroll anchoring: when rows ABOVE the first visible one change height (measured for the
 *   first time while scrolling up, rewrapped by a width change), `scrollTop` moves by the same
 *   amount in the same commit, so what is under the user's eyes does not move.
 * - `enabled` false: the rows are measured but drawn by the page's own flow (a short list),
 *   neither anchored nor pinned by the hook.
 * - `pin(index)` brings a row into view and keeps it there through every later measure, until
 *   the user scrolls (a scroll the hook made itself does not release it; the handlers it
 *   returns release it on the intent: wheel, touch, scrolling key, press on the scroller).
 *   After `PIN_MAX_PASSES` corrections in a row that do not bring the row into view, the pin
 *   gives up and is released: the row may then be out of view.
 */
export function useWindowedList(
  keys: readonly RowKey[],
  { gap = 0, enabled = true }: { gap?: number; enabled?: boolean } = {},
) {
  const scroller = useRef<HTMLDivElement>(null);
  const count = keys.length;
  const [scrollTop, setScrollTop] = useState(0);
  const [viewport, setViewport] = useState(WINDOW_FALLBACK_VIEWPORT);
  const heights = useRef(new Map<RowKey, number>());
  const [version, setVersion] = useState(0);

  /** `offsets[i]` is the top of row i, `offsets[count]` the whole height; `at` finds a key. */
  // `version` stands for the heights map (a ref): it changes whenever a measure does.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const { offsets, at } = useMemo(() => {
    const out = new Array<number>(count + 1);
    const index = new Map<RowKey, number>();
    out[0] = 0;
    // Heights of rows that are gone (an earlier run) are dropped once they pile up.
    if (heights.current.size > 2 * count + 256) {
      const keep = new Set(keys);
      for (const k of heights.current.keys()) if (!keep.has(k)) heights.current.delete(k);
    }
    for (let i = 0; i < count; i++) {
      index.set(keys[i], i);
      out[i + 1] = out[i] + (heights.current.get(keys[i]) ?? WINDOW_ESTIMATE) + gap;
    }
    return { offsets: out, at: index };
  }, [keys, count, gap, version]);

  /** The row kept in view (an index), until the user scrolls. */
  const pinned = useRef<number | null>(null);
  const passes = useRef(0);
  /** The `scrollTop` the hook itself set last: a scroll event that lands there is not the user's. */
  const expected = useRef<number | null>(null);
  /** The row that was first on screen at the last commit, and its top then (anchoring). */
  const anchor = useRef<{ key: RowKey; top: number } | null>(null);
  /** The last `scrollTop` seen while the scroller was shown (it reads 0 while `display: none`). */
  const shownTop = useRef(0);
  /** Where the list starts in the scroller's content (its top padding). */
  const listTopRef = useRef(0);

  const setTop = (el: HTMLElement, top: number) => {
    el.scrollTop = Math.max(0, top);
    expected.current = el.scrollTop;
  };

  // Measures: one ResizeObserver for every mounted row, one ref callback per key.
  const observer = useRef<ResizeObserver | null>(null);
  const keyOf = useRef(new WeakMap<Element, RowKey>());
  const record = useCallback((key: RowKey, height: number) => {
    // A row of a hidden list (`display: none`) reads 0: its last real height stays.
    if (!(height > 0) || heights.current.get(key) === height) return false;
    heights.current.set(key, height);
    return true;
  }, []);
  const callbacks = useRef(new Map<RowKey, (el: HTMLElement | null) => (() => void) | undefined>());
  useEffect(
    () => () => {
      observer.current?.disconnect();
      observer.current = null;
    },
    [],
  );
  const measure = useCallback(
    (key: RowKey) => {
      let cb = callbacks.current.get(key);
      if (!cb) {
        cb = (el: HTMLElement | null) => {
          if (!el) return undefined;
          observer.current ??= new ResizeObserver((entries) => {
            let changed = false;
            for (const e of entries) {
              const k = keyOf.current.get(e.target);
              if (k !== undefined && record(k, e.target.getBoundingClientRect().height)) changed = true;
            }
            // Before the next paint: the rows below move in the same frame as the anchor.
            if (changed) flushSync(() => setVersion((v) => v + 1));
          });
          const ro = observer.current;
          keyOf.current.set(el, key);
          ro.observe(el);
          if (record(key, el.getBoundingClientRect().height)) setVersion((v) => v + 1);
          return () => {
            ro.unobserve(el);
            callbacks.current.delete(key);
          };
        };
        callbacks.current.set(key, cb);
      }
      return cb;
    },
    [record],
  );

  // The viewport's height; and back from `display: none`, the position it had.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    let hidden = false;
    const read = () => {
      // The list starts below the scroller's top padding; row offsets count from there.
      listTopRef.current = Number.parseFloat(getComputedStyle(el).paddingTop) || 0;
      if (el.clientHeight === 0 && el.getClientRects().length === 0) {
        hidden = true;
        return;
      }
      setViewport(el.clientHeight || WINDOW_FALLBACK_VIEWPORT);
      if (hidden) {
        hidden = false;
        if (Math.abs(el.scrollTop - shownTop.current) >= 1) setTop(el, shownTop.current);
        setScrollTop(el.scrollTop);
      }
    };
    read();
    const ro = new ResizeObserver(read);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // After every commit: the anchor, then the pin, then the window follows the real scrollTop.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || count === 0) {
      anchor.current = null;
      return;
    }
    const listTop = listTopRef.current;
    const a = anchor.current;
    // Drawn plainly (`enabled` false), the browser places the rows and anchors them itself.
    if (enabled && pinned.current === null && a) {
      const i = at.get(a.key);
      if (i !== undefined && offsets[i] !== a.top) setTop(el, el.scrollTop + offsets[i] - a.top);
    }
    const p = pinned.current;
    if (p !== null && enabled) {
      const i = Math.min(p, count - 1);
      const top = listTop + offsets[i];
      const bottom = listTop + offsets[i + 1] - gap;
      const view = el.clientHeight || viewport;
      // The whole row when it fits, else its end (an error is the last line of its entry).
      const shown = bottom - top <= view ? top >= el.scrollTop - 1 && bottom <= el.scrollTop + view + 1 : Math.abs(el.scrollTop - (bottom - view)) <= 1;
      if (shown) passes.current = 0;
      else if (++passes.current > PIN_MAX_PASSES) pinned.current = null;
      else setTop(el, bottom - view > el.scrollTop || bottom - top > view ? bottom - view : top);
    }
    const first = rowAt(offsets, count, el.scrollTop - listTop);
    anchor.current = { key: keys[first], top: offsets[first] };
    if (el.clientHeight > 0 || el.getClientRects().length > 0) shownTop.current = el.scrollTop;
    if (el.scrollTop !== scrollTop) setScrollTop(el.scrollTop);
  });

  const first = count === 0 ? 0 : Math.max(0, rowAt(offsets, count, scrollTop) - WINDOW_OVERSCAN);
  const last = count === 0 ? 0 : Math.min(count, rowAt(offsets, count, scrollTop + viewport) + 1 + WINDOW_OVERSCAN);
  const indices: number[] = [];
  for (let i = first; i < last; i++) indices.push(i);

  /** Brings row `index` into view and keeps it there until the user scrolls. */
  const pin = useCallback((index: number) => {
    pinned.current = index;
    passes.current = 0;
    setVersion((v) => v + 1);
  }, []);

  const onScroll = () => {
    const el = scroller.current;
    if (!el) return;
    // Hidden: the 0 it reads is not a position.
    if (el.clientHeight === 0 && el.getClientRects().length === 0) return;
    const top = el.scrollTop;
    if (expected.current === null || Math.abs(top - expected.current) > 1) pinned.current = null;
    expected.current = null;
    shownTop.current = top;
    setScrollTop(top);
  };

  /**
   * The user's intent to scroll releases the pin at once, before its scroll event: a wheel,
   * a touch, a scrolling key, a press on the scroller (its scrollbar included). Otherwise a
   * move that lands between two of the pin's own corrections would be overwritten by the next.
   */
  const release = () => {
    pinned.current = null;
  };
  const onKeyDown = (e: { key: string }) => {
    if (SCROLL_KEYS.has(e.key)) release();
  };

  return {
    scroller,
    indices,
    offsets,
    total: offsets[count],
    measure,
    pin,
    onScroll,
    onWheel: release,
    onTouchStart: release,
    onPointerDown: release,
    onKeyDown,
  };
}
