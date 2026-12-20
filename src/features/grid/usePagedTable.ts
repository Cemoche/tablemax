import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, Filter, FilterCombine, ObjectRef, ResultSet, RowCount, SortDir } from "../../lib/types";
import { useGridViews } from "../../stores/gridViews";
import { guardPending, usePendingChanges } from "../../stores/pendingChanges";
import { SETTINGS_BOUNDS } from "../settings/bounds";

export const DEFAULT_PAGE_SIZE = 300;
/** Bounds of the page popover's limit (the page size setting's maximum: a page stays light). */
export const LIMIT_MIN = 1;
export const LIMIT_MAX = SETTINGS_BOUNDS.pageSize.max;

/** A count still running after this long offers a Stop (a quick one never flashes it). */
export const COUNT_STOP_DELAY_MS = 500;

/**
 * The row count's progress: `slow` = still running after COUNT_STOP_DELAY_MS (it can be
 * stopped), `cancelled` = stopped (the page then gives an at-least count).
 */
export type CountState = "counting" | "slow" | "done" | "cancelled" | "failed";

/** A page still loading after this long offers a Stop (#946): e.g. one waiting on a lock. */
export const PAGE_STOP_DELAY_MS = 500;

/** Count ids are unique in the app: the backend finds a count to stop by its id. */
let countIds = 0;
/** Page ids too (`tablePageCancel`). */
let pageIds = 0;

/**
 * Stops a count. A count nobody waits for any more passes no `onError` (fire and forget:
 * it may have ended meanwhile); the footer's Stop does, to say the count may still run.
 */
function stopCount(workspaceId: string, countId: string, onError?: (e: AppError) => void) {
  Promise.resolve(ipc.tableCountCancel(workspaceId, countId)).catch((e) => onError?.(toAppError(e)));
}

/** Stops a page (fire and forget unless `onError`: it may have ended meanwhile). */
function stopPage(workspaceId: string, pageId: string, onError?: (e: AppError) => void) {
  Promise.resolve(ipc.tablePageCancel(workspaceId, pageId)).catch((e) => onError?.(toAppError(e)));
}

const nf = new Intl.NumberFormat("en-US");

/**
 * The page to load next while looking for the last page with rows: page `lo` has rows (or
 * is page 0), page `hi` loaded empty. `guess` (from a count, exact or estimated) is tried
 * first when it falls below `hi`; else the gap is halved, so a search takes a few requests.
 */
export function pastEndProbe(lo: number, hi: number, guess: number | null): number {
  if (hi - lo <= 1) return lo;
  if (guess !== null && guess < hi) return Math.max(lo, guess);
  return Math.floor((lo + hi) / 2);
}

/** With filters an estimate is the capped count (at least that many rows): "<threshold>+" (the exact count threshold setting). */
export function formatRowCount(c: RowCount | null, filtered = false): string {
  if (!c) return strings.grid.countUnknown;
  if (c.t === "exact") return nf.format(c.v);
  return filtered ? strings.grid.countAtLeast(c.v) : strings.grid.estimatePrefix + nf.format(c.v);
}

/** Which rows a page of `object` holds, all but their place: the table, filters and how they join. */
export const pageFiltersKey = (object: ObjectRef, filters: Filter[], combine: FilterCombine = "and") =>
  JSON.stringify([object.schema, object.name, filters, combine]);

export function usePagedTable(
  workspaceId: string,
  object: ObjectRef,
  tabId: string,
  wantedPageSize = DEFAULT_PAGE_SIZE,
) {
  // The tab latches its page size in its view (it survives tab switches, like the pending
  // changes): a new setting is adopted only while no row change is pending (paging is refused
  // then, and the offsets stay consistent; structure changes leave paging free), and always
  // restarts at page 0. A limit chosen in the page popover replaces the setting for the tab.
  const view = useGridViews((s) => s.views[tabId]) ?? useGridViews.getState().getView(tabId);
  const pageSize = view.limit ?? view.pageSize ?? wantedPageSize;
  const pendingCount = usePendingChanges((s) => s.rowCount(tabId));
  const ownLimit = view.limit !== undefined;
  useEffect(() => {
    if (ownLimit) return;
    const set = useGridViews.getState().setView;
    if (view.pageSize === undefined) set(tabId, { pageSize: wantedPageSize });
    else if (view.pageSize !== wantedPageSize && pendingCount === 0) {
      set(tabId, { pageSize: wantedPageSize, page: 0, startOffset: undefined });
    }
  }, [wantedPageSize, view.pageSize, pendingCount, tabId, ownLimit]);
  const { page, sort, filters } = view;
  const combine: FilterCombine = view.combine ?? "and";
  const startOffset = view.startOffset ?? 0;
  const offset = startOffset + page * pageSize;
  const [result, setResult] = useState<ResultSet | null>(null);
  /** `pageFiltersKey` of the request `result` answers (the view may already ask for another). */
  const [resultKey, setResultKey] = useState<string | null>(null);
  const [counted, setCounted] = useState<RowCount | null>(null);
  const [countState, setCountState] = useState<CountState>("counting");
  /** Why the last Stop of the running count failed (it may still run on the server). */
  const [countStopError, setCountStopError] = useState<AppError | null>(null);
  /** The id of the count running now, if any. */
  const countId = useRef<string | null>(null);
  const [loading, setLoading] = useState(true);
  /** The page has been loading for PAGE_STOP_DELAY_MS: it can be stopped. */
  const [pageSlow, setPageSlow] = useState(false);
  /** The id of the page loading now, if any. */
  const pageId = useRef<string | null>(null);
  /** Gives up the page loading now with this error (a Stop the server did not carry out). */
  const abandonPage = useRef<((e: AppError) => void) | null>(null);
  const [error, setError] = useState<AppError | null>(null);
  const [elapsedMs, setElapsedMs] = useState<number | null>(null);
  const [tick, setTick] = useState(0);
  const seq = useRef(0);
  const countSeq = useRef(0);
  /** The last count shown, for a page that loads past the end. */
  const lastCount = useRef<RowCount | null>(null);

  const sortCol = sort?.[0] ?? null;
  const sortDir = sort?.[1] ?? null;
  // Effects depend on the filters' content (and how they are joined), not on the array's identity.
  const filterKey = JSON.stringify([filters, combine]);
  /** The rows a page number refers to (all but the number; a reload starts afresh). */
  const viewKey = JSON.stringify([workspaceId, object.schema, object.name, sort, filterKey, pageSize, startOffset, tick]);
  /**
   * A page past the end (its rows deleted, here or elsewhere) loaded empty: the last page
   * with rows is looked for between `lo` (has rows, or is page 0) and `hi` (empty). The
   * pages probed meanwhile are not shown, and do not unlock a tab waiting for its reload.
   */
  const search = useRef<{ key: string; lo: number; hi: number } | null>(null);
  /** The last page shown with rows: Next from it to an empty page comes straight back. */
  const lastShown = useRef<{ key: string; page: number } | null>(null);
  /** A page known to be empty after the one shown: Next stops there (an estimate cannot tell). */
  const [emptyAfter, setEmptyAfter] = useState<{ key: string; page: number } | null>(null);

  useEffect(() => {
    const mine = ++seq.current;
    const started = performance.now();
    const requestKey = pageFiltersKey(object, filters, combine);
    // A page requested after a commit ended unlocks the tab once it settles.
    const pending = usePendingChanges.getState();
    const epoch = pending.epochOf(tabId);
    // Every page gets an id: a slow one (a lock, a long scan) can be stopped, and one left
    // behind (another page, sort or filter, the tab closed) is stopped so it no longer holds
    // the browse connection the next page needs.
    const id = `page-${++pageIds}`;
    pageId.current = id;
    let running = true;
    setLoading(true);
    setPageSlow(false);
    const slow = setTimeout(() => {
      if (mine === seq.current) setPageSlow(true);
    }, PAGE_STOP_DELAY_MS);
    const ended = () => {
      running = false;
      clearTimeout(slow);
      if (pageId.current === id) pageId.current = null;
    };
    const failed = (e: AppError) => {
      search.current = null;
      pending.pageSettled(tabId, epoch, false);
      setError(e);
      setLoading(false);
      setPageSlow(false);
    };
    abandonPage.current = (e) => {
      if (mine !== seq.current) return;
      seq.current++;
      ended();
      failed(e);
    };
    ipc
      .tablePage(
        workspaceId,
        {
          object,
          limit: pageSize,
          offset,
          sort: sortCol && sortDir ? [sortCol, sortDir] : null,
          filters,
          combine,
        },
        id,
      )
      .then((r) => {
        ended();
        if (mine !== seq.current) return;
        setPageSlow(false);
        const views = useGridViews.getState();
        const v = views.getView(tabId);
        const at = (v.startOffset ?? 0) + v.page * pageSize === offset ? v.page : null;
        const probing = search.current?.key === viewKey ? search.current : null;
        // Past the end: probe for the last page with rows instead of showing this one. Not
        // while row changes are pending (they belong to the rows shown).
        if (at !== null && at > 0 && usePendingChanges.getState().rowCount(tabId) === 0) {
          let next: number | null = null;
          if (r.rows.length === 0) {
            const shown = lastShown.current?.key === viewKey ? lastShown.current.page : null;
            const from = probing?.lo ?? shown;
            const lo = from !== null && from < at ? from : 0;
            // The count guides the first step only (it may predate a commit).
            const c = probing ? null : lastCount.current;
            search.current = { key: viewKey, lo, hi: at };
            next = pastEndProbe(lo, at, c ? Math.ceil((c.v - startOffset) / pageSize) - 1 : null);
          } else if (probing && r.rows.length === pageSize && probing.hi - at > 1) {
            // A full page below the empty one: the last page is further on.
            search.current = { key: viewKey, lo: at, hi: probing.hi };
            next = pastEndProbe(at, probing.hi, null);
          }
          if (next !== null) {
            views.setView(tabId, { page: next });
            return;
          }
        }
        search.current = null;
        if (probing) setEmptyAfter({ key: viewKey, page: probing.hi });
        if (at !== null && r.rows.length > 0) lastShown.current = { key: viewKey, page: at };
        pending.pageSettled(tabId, epoch, true);
        setResult(r);
        setResultKey(requestKey);
        setError(null);
        setElapsedMs(Math.round(performance.now() - started));
        setLoading(false);
      })
      .catch((e) => {
        ended();
        if (mine !== seq.current) return;
        failed(toAppError(e));
      });
    return () => {
      seq.current++;
      const stale = running;
      ended();
      if (stale) stopPage(workspaceId, id);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [workspaceId, object.schema, object.name, offset, sortCol, sortDir, filterKey, pageSize, tick, tabId]);

  // Count is independent of paging/sorting: once per mount, on reload and per filters.
  // A filtered count (the one that can scan a lot) gets an id and can be stopped; one left
  // running by a newer count or an unmount is stopped: it would hold the browse connection
  // for a result nobody shows. An unfiltered count is the engine's estimate or a capped
  // exact count: no id, no Stop.
  const countedFilters = useRef(filterKey);
  useEffect(() => {
    const mine = ++countSeq.current;
    const id = filters.length > 0 ? `count-${++countIds}` : undefined;
    countId.current = id ?? null;
    let running = true;
    // A reload keeps the count on screen until the new one arrives; other filters do not.
    if (countedFilters.current !== filterKey) {
      countedFilters.current = filterKey;
      setCounted(null);
    }
    setCountState("counting");
    setCountStopError(null);
    const slow =
      id === undefined
        ? undefined
        : setTimeout(() => {
            if (mine === countSeq.current) setCountState("slow");
          }, COUNT_STOP_DELAY_MS);
    const settle = (count: RowCount | null, state: CountState) => {
      running = false;
      clearTimeout(slow);
      if (countId.current === id) countId.current = null;
      if (mine !== countSeq.current) return;
      setCounted(count);
      setCountState(state);
      setCountStopError(null);
    };
    ipc
      .tableCount(workspaceId, object, filters, combine, id)
      .then((c) => settle(c, "done"))
      .catch((e) => settle(null, toAppError(e).kind === "cancelled" ? "cancelled" : "failed"));
    return () => {
      countSeq.current++;
      clearTimeout(slow);
      if (countId.current === id) countId.current = null;
      if (running && id !== undefined) stopCount(workspaceId, id);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [workspaceId, object.schema, object.name, filterKey, tick]);
  /** The Stop of a slow count: it ends as `cancelled`. */
  const cancelCount = useCallback(() => {
    const id = countId.current;
    if (id === null) return;
    const mine = countSeq.current;
    setCountStopError(null);
    // A failure counts only while this count is still the one shown (a late answer of a
    // count the user moved on from, or that ended meanwhile, is dropped).
    stopCount(workspaceId, id, (e) => {
      if (mine === countSeq.current && countId.current === id) setCountStopError(e);
    });
  }, [workspaceId]);

  /**
   * The Stop of a slow page: it ends as an error of kind `cancelled`. A Stop the server did
   * not carry out in time gives the page up with that error (the backend rebuilds the browse
   * connection for the next page).
   */
  const cancelPage = useCallback(() => {
    const id = pageId.current;
    if (id === null) return;
    stopPage(workspaceId, id, (e) => {
      if (pageId.current === id) abandonPage.current?.(e);
    });
  }, [workspaceId]);

  const fullPage = (result?.rows.length ?? 0) === pageSize;
  // After a stopped count, the page proves at least the rows up to its last one, and a
  // page that is not full is the last one: then the count is exact.
  const rowCount: RowCount | null =
    counted ??
    (countState === "cancelled" && result
      ? { t: fullPage ? "estimate" : "exact", v: offset + result.rows.length }
      : null);
  const pageCount = rowCount ? Math.max(1, Math.ceil((rowCount.v - startOffset) / pageSize)) : page + 1;
  // An estimate (or a capped filtered count) may be off either way: only a full page
  // offers the next one.
  // A page found empty after this one (a search past the end) stops Next there.
  const endKnown = emptyAfter?.key === viewKey && page + 1 >= emptyAfter.page;
  const hasNext =
    !endKnown && (!rowCount || rowCount.t === "estimate" ? fullPage : offset + pageSize < rowCount.v);
  useEffect(() => {
    lastCount.current = rowCount;
  }, [rowCount]);

  // Page, sort and filter changes are refused while changes are pending (they would apply to
  // rows the user no longer sees); guardPending flags the tab with the reason.
  const setView = useGridViews.getState().setView;
  const setSort = useCallback(
    (col: string) => {
      if (!guardPending(tabId)) return;
      const cur = useGridViews.getState().getView(tabId).sort;
      let next: typeof cur;
      if (!cur || cur[0] !== col) next = [col, "asc"];
      else if (cur[1] === "asc") next = [col, "desc"];
      else next = null;
      setView(tabId, { sort: next, page: 0, startOffset: undefined });
    },
    [tabId, setView],
  );
  /** The header menu's sort: `col` one way, or no sort (null). */
  const setSortTo = useCallback(
    (col: string, dir: SortDir | null) => {
      if (!guardPending(tabId)) return;
      setView(tabId, { sort: dir === null ? null : [col, dir], page: 0, startOffset: undefined });
    },
    [tabId, setView],
  );
  /** `next` joined by `how` (AND by default), from the first row. False (nothing changes) while changes are pending. */
  const setFilters = useCallback(
    (next: Filter[], how: FilterCombine = "and") => {
      if (!guardPending(tabId)) return false;
      setView(tabId, { filters: next, combine: how === "or" ? "or" : undefined, page: 0, startOffset: undefined });
      return true;
    },
    [tabId, setView],
  );
  const nextPage = useCallback(() => {
    const v = useGridViews.getState().getView(tabId);
    if (hasNext && guardPending(tabId)) setView(tabId, { page: v.page + 1 });
  }, [tabId, hasNext, setView]);
  // Back from page 0 of a popover offset: one page earlier, the first row at most.
  const prevPage = useCallback(() => {
    const v = useGridViews.getState().getView(tabId);
    const start = v.startOffset ?? 0;
    if (v.page === 0 && start === 0) return;
    if (!guardPending(tabId)) return;
    if (v.page > 0) setView(tabId, { page: v.page - 1 });
    else setView(tabId, { startOffset: Math.max(0, start - pageSize) || undefined });
  }, [tabId, setView, pageSize]);
  /**
   * The page popover's Go: `limit` rows from row `offset` (0-based). False when a number is
   * out of bounds (not a whole number, offset < 0, limit outside LIMIT_MIN…LIMIT_MAX) or
   * changes are pending.
   */
  const goTo = useCallback(
    (at: number, limit: number) => {
      if (!Number.isSafeInteger(at) || at < 0) return false;
      if (!Number.isSafeInteger(limit) || limit < LIMIT_MIN || limit > LIMIT_MAX) return false;
      if (!guardPending(tabId)) return false;
      setView(tabId, { limit, startOffset: at === 0 ? undefined : at, page: 0 });
      return true;
    },
    [tabId, setView],
  );
  /**
   * The page popover's Reset limit: the page size setting again (followed when it changes),
   * from row `at`. False when `at` is out of bounds or changes are pending.
   */
  const resetLimit = useCallback(
    (at: number) => {
      if (!Number.isSafeInteger(at) || at < 0) return false;
      if (!guardPending(tabId)) return false;
      setView(tabId, { limit: undefined, pageSize: wantedPageSize, startOffset: at === 0 ? undefined : at, page: 0 });
      return true;
    },
    [tabId, setView, wantedPageSize],
  );
  // Refused like paging while changes are pending (after a commit nothing is pending),
  // except after a commit whose outcome is unknown: the user must reload to check.
  const reload = useCallback(() => {
    if (usePendingChanges.getState().guardReload(tabId)) setTick((t) => t + 1);
  }, [tabId]);
  // The Retry of a failed load: the same page again, also while changes are pending (it
  // replaces no page the changes were made on, as when the tab is shown again).
  const retry = useCallback(() => setTick((t) => t + 1), []);

  return {
    result,
    /** Which request `result` answers (`pageFiltersKey`). */
    resultKey,
    page,
    pageCount,
    hasNext,
    hasPrev: offset > 0,
    pageSize,
    offset,
    goTo,
    /** A limit chosen in the page popover replaces the page size setting for the tab. */
    ownLimit,
    resetLimit,
    rowCount,
    countState,
    countStopError,
    cancelCount,
    sort,
    setSort,
    setSortTo,
    filters,
    combine,
    setFilters,
    nextPage,
    prevPage,
    reload,
    retry,
    loading,
    /** The page has been loading for a while: `cancelPage` stops it. */
    pageSlow,
    cancelPage,
    error,
    elapsedMs,
  };
}
