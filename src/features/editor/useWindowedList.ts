import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";

/** Rows kept rendered above and below the visible ones. */
export const WINDOW_OVERSCAN = 6;
/** Before the list is measured (and in tests, where nothing is laid out). */
export const WINDOW_FALLBACK_VIEWPORT = 600;
/** Height assumed for a row that has not been drawn yet; replaced by its measure once it is. */
export const WINDOW_ESTIMATE = 48;

/**
 * Windowing for a list of rows of different heights (the Message view of a long script):
 * only the rows near the viewport are rendered, absolutely placed at the offset the measured
 * (else estimated) heights of the rows before them give. Heights come from the rows themselves
 * (`getBoundingClientRect` when a row mounts, a ResizeObserver afterwards), so a wrapped
 * statement or a multi-line error never overlaps its neighbours.
 *
 * `scroller` goes on the scrolling element, `measure(index)` is the ref callback of each row.
 */
export function useWindowedList(count: number) {
  const scroller = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewport, setViewport] = useState(WINDOW_FALLBACK_VIEWPORT);
  const heights = useRef(new Map<number, number>());
  const [version, setVersion] = useState(0);
  const observer = useRef<ResizeObserver | null>(null);
  const indexOf = useRef(new WeakMap<Element, number>());

  const record = useCallback((index: number, height: number) => {
    if (height > 0 && heights.current.get(index) !== height) {
      heights.current.set(index, height);
      setVersion((v) => v + 1);
    }
  }, []);

  useEffect(
    () => () => {
      observer.current?.disconnect();
      observer.current = null;
    },
    [],
  );

  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const read = () => setViewport(el.clientHeight || WINDOW_FALLBACK_VIEWPORT);
    read();
    const ro = new ResizeObserver(read);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  /** `offsets[i]` is the top of row i, `offsets[count]` the whole height. */
  // `version` stands for the heights map (a ref): it changes whenever a measure does.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const offsets = useMemo(() => {
    const out = new Array<number>(count + 1);
    out[0] = 0;
    for (let i = 0; i < count; i++) out[i + 1] = out[i] + (heights.current.get(i) ?? WINDOW_ESTIMATE);
    return out;
  }, [count, version]);

  /** The row that contains offset `y` (binary search). */
  const rowAt = (y: number) => {
    let lo = 0;
    let hi = count - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (offsets[mid] <= y) lo = mid;
      else hi = mid - 1;
    }
    return lo;
  };

  const first = count === 0 ? 0 : Math.max(0, rowAt(scrollTop) - WINDOW_OVERSCAN);
  const last = count === 0 ? 0 : Math.min(count, rowAt(scrollTop + viewport) + 1 + WINDOW_OVERSCAN);
  const indices: number[] = [];
  for (let i = first; i < last; i++) indices.push(i);

  /** The ref callback of row `index`: measured on mount, observed while mounted. */
  const measure = (index: number) => (el: HTMLElement | null) => {
    if (!el) return;
    observer.current ??= new ResizeObserver((entries) => {
      for (const e of entries) {
        const at = indexOf.current.get(e.target);
        if (at !== undefined) record(at, e.target.getBoundingClientRect().height);
      }
    });
    const ro = observer.current;
    indexOf.current.set(el, index);
    ro.observe(el);
    record(index, el.getBoundingClientRect().height);
    return () => ro.unobserve(el);
  };

  /** Brings row `index` into view (scrolls to its offset, rendering it). */
  const scrollToRow = (index: number) => {
    const el = scroller.current;
    if (!el || count === 0) return;
    const n = Math.max(0, Math.min(count - 1, index));
    el.scrollTop = offsets[n];
    setScrollTop(el.scrollTop);
  };

  return {
    scroller,
    indices,
    offsets,
    total: offsets[count],
    measure,
    scrollToRow,
    onScroll: () => setScrollTop(scroller.current?.scrollTop ?? 0),
  };
}
