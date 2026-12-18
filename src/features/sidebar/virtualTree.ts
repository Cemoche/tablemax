import {
  type RefObject,
  type UIEvent,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useSyncRef } from "../../lib/useSyncRef";

/** Rows kept rendered above and below the visible ones. */
export const OVERSCAN = 12;
/** Before the tree is measured (and in tests, where nothing is laid out). */
export const FALLBACK_VIEWPORT = 800;

/** Spec §5.2: 24 px rows at the default 13 px; taller only for big data fonts. */
export const treeRowHeight = (fontSize: number) => Math.max(24, Math.ceil(fontSize * 1.6));

/** What a sidebar tab asks of its tree. */
export interface TreeApi {
  /**
   * Focuses the row with key `key`, else row `fallback` (clamped), scrolled into view
   * (rendered first if needed).
   */
  focusKey: (key: string, fallback: number) => void;
}

interface VirtualTreeOptions {
  apiRef: RefObject<TreeApi | null>;
  /** Rows of the flattened tree. */
  count: number;
  rowHeight: number;
  /** The stable key of row `index` (it survives a search, a collapse, a refresh). */
  keyAt: (index: number) => string;
  /** The row with that key, -1 when it is gone. Keep it stable when the rows are many. */
  indexOfKey: (key: string) => number;
  selectedKey: string | null;
}

/**
 * The windowing and the focus of a sidebar tree (ARIA tree pattern), shared by the object
 * tree and the key tree: fixed-height rows, only those in view (plus some) rendered, a single
 * Tab stop (roving tabindex) that stays on the same row by key and is always in the DOM.
 * The caller renders the rows `indices` with `rowProps`, and handles the keys of its rows
 * after `moveFocus` (Up / Down, Home / End).
 */
export function useVirtualTree({ apiRef, count, rowHeight, keyAt, indexOfKey, selectedKey }: VirtualTreeOptions) {
  const scroller = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewport, setViewport] = useState(FALLBACK_VIEWPORT);
  /**
   * The row that last had the focus (the Tab stop), by key so a search, a collapse or a
   * refresh keeps it on the same row; its index then, for when the key is gone.
   */
  const [focused, setFocused] = useState<{ key: string; index: number } | null>(null);
  /** A row to focus once it is rendered (keys past the rendered ones). */
  const pendingFocus = useRef<number | null>(null);

  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const measure = () => setViewport(el.clientHeight || FALLBACK_VIEWPORT);
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const clampRow = (n: number) => Math.max(0, Math.min(count - 1, n));
  const selectedIndex = useMemo(
    () => (selectedKey === null ? -1 : indexOfKey(selectedKey)),
    [indexOfKey, selectedKey],
  );
  const focusedIndex = useMemo(() => (focused ? indexOfKey(focused.key) : -1), [indexOfKey, focused]);
  const tabStop =
    count === 0
      ? -1
      : focusedIndex >= 0
        ? focusedIndex
        : focused
          ? clampRow(focused.index)
          : selectedIndex >= 0
            ? selectedIndex
            : 0;

  const first = Math.max(0, Math.floor(scrollTop / rowHeight) - OVERSCAN);
  const last = Math.min(count, Math.ceil((scrollTop + viewport) / rowHeight) + OVERSCAN);
  const indices: number[] = [];
  // The Tab stop is always in the DOM, even scrolled away, so Tab can reach the tree.
  if (tabStop >= 0 && tabStop < first) indices.push(tabStop);
  for (let i = first; i < last; i++) indices.push(i);
  if (tabStop >= last) indices.push(tabStop);

  useEffect(() => {
    const n = pendingFocus.current;
    if (n === null) return;
    const el = scroller.current?.querySelector<HTMLElement>(`[data-row-index="${n}"]`);
    if (el) {
      pendingFocus.current = null;
      el.focus();
    }
  });

  const focusRow = (wanted: number) => {
    const el = scroller.current;
    if (!el || count === 0) return;
    const n = clampRow(wanted);
    setFocused({ key: keyAt(n), index: n });
    const top = n * rowHeight;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (top + rowHeight > el.scrollTop + viewport) el.scrollTop = top + rowHeight - viewport;
    const target = el.querySelector<HTMLElement>(`[data-row-index="${n}"]`);
    if (target) target.focus();
    else {
      pendingFocus.current = n;
      setScrollTop(el.scrollTop);
    }
  };
  const focusRef = useRef(focusRow);
  useSyncRef(focusRef, focusRow);
  const keyIndexRef = useRef(indexOfKey);
  useSyncRef(keyIndexRef, indexOfKey);
  useImperativeHandle(
    apiRef,
    () => ({
      focusKey: (key, fallback) => {
        const n = keyIndexRef.current(key);
        focusRef.current(n >= 0 ? n : fallback);
      },
    }),
    [],
  );

  /** Up / Down, Home / End from row `at`. True when the key was one of them. */
  const moveFocus = (key: string, at: number): boolean => {
    if (key === "ArrowDown") focusRow(at + 1);
    else if (key === "ArrowUp") focusRow(at - 1);
    else if (key === "Home") focusRow(0);
    else if (key === "End") focusRow(count - 1);
    else return false;
    return true;
  };

  /** What every rendered row carries: its index, the roving Tab stop, its place. */
  const rowProps = (index: number) =>
    ({
      "data-row-index": index,
      tabIndex: index === tabStop ? 0 : -1,
      onFocus: () => setFocused({ key: keyAt(index), index }),
      style: { top: index * rowHeight, height: rowHeight },
    }) as const;

  return {
    scroller,
    /** The rows to render, in order. */
    indices,
    focusRow,
    moveFocus,
    rowProps,
    onScroll: (e: UIEvent<HTMLDivElement>) => setScrollTop(e.currentTarget.scrollTop),
    /** The height of the element that holds the (absolutely placed) rows. */
    height: count * rowHeight,
  };
}

/** A typed prefix is forgotten after this long without a key. */
export const TYPEAHEAD_RESET_MS = 600;

/**
 * Type-ahead of a tree (ARIA tree pattern): typed characters move the focus to the next row
 * whose name starts with them; the same character typed again goes to the next such row.
 * `startsWith(index, prefix)` gets the prefix in lower case. Returns the row to focus, or
 * -1; at most one pass over the rows.
 */
export function useTypeahead(count: number, startsWith: (index: number, prefix: string) => boolean) {
  const typed = useRef({ text: "", at: 0 });
  return {
    /** Is a prefix being typed? (Space then belongs to it.) */
    active: () => typed.current.text !== "" && Date.now() - typed.current.at <= TYPEAHEAD_RESET_MS,
    /** Another key was pressed (an arrow, Enter…): the prefix is over. */
    reset: () => {
      typed.current.text = "";
    },
    next: (char: string, from: number): number => {
      const now = Date.now();
      const t = typed.current;
      t.text = now - t.at > TYPEAHEAD_RESET_MS ? char : t.text + char;
      t.at = now;
      const lower = t.text.toLowerCase();
      const repeated = [...lower].every((c) => c === lower[0]);
      const prefix = repeated ? lower[0] : lower;
      // One character (or the same one again) looks after the current row; a longer prefix
      // may still be the current row's.
      const start = repeated ? from + 1 : from;
      for (let n = 0; n < count; n++) {
        const i = (start + n) % count;
        if (startsWith(i, prefix)) return i;
      }
      return -1;
    },
  };
}
