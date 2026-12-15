import { useCallback, useLayoutEffect, useMemo } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, DocumentQuery, ObjectRef } from "../../lib/types";
import {
  type DocumentDetail,
  type DocumentTabState,
  type HeaderSort,
  type PageRequest,
  type QueryDraft,
  type QueryField,
  EMPTY_QUERY,
  QUERY_FIELDS,
  cancelReads,
  initialTabState,
  pendingCancels,
  readsInFlight,
  sameObject,
  useDocumentTabs,
} from "../../stores/documentTabs";
import { useSettings } from "../../stores/settings";
import { useWorkspaces } from "../../stores/workspaces";
import { isKeyName } from "./fieldNames";

/** The most documents a page reads (the settings' largest page size, the backend's cap too). */
export const DOCUMENTS_PAGE_MAX = 5000;
/** At most this many sampled field names are kept for completion (the backend sends 1000 at most). */
export const FIELDS_MAX = 1000;

/** Request ids, unique in the app: an answer whose id is no longer the tab's is dropped. */
let lastId = 0;
const nextId = () => ++lastId;
const store = () => useDocumentTabs.getState();
const tabState = (tabId: string): DocumentTabState | undefined => store().tabs[tabId];

/**
 * The input of the bar a backend error is about: an `invalid` error that starts with
 * `"<field>: "`, `<field>` one of the bar's (filter, project, sort, collation, hint, skip,
 * limit, maxTimeMS). Any other error (another name, another kind) is about the whole query.
 */
export function errorField(e: AppError): QueryField | null {
  if (e.kind !== "invalid") return null;
  const m = /^([A-Za-z]+): /.exec(e.message);
  return m && (QUERY_FIELDS as readonly string[]).includes(m[1]) ? (m[1] as QueryField) : null;
}

const sameQuery = (a: DocumentQuery, b: DocumentQuery) => JSON.stringify(a) === JSON.stringify(b);

/** Fire and forget: a cancel that fails leaves the read to its time limit (maxTimeMS). */
function cancelQuietly(s: DocumentTabState) {
  cancelReads(s.workspaceId, s.object).catch(() => {});
}

/** A read no longer wanted once the cancels before it were answered: never sent. */
const STALE = Symbol("stale");

/**
 * Sends a read of the tab's collection once every cancel of that collection asked before it
 * is answered (`documentsCancel` stops whatever runs when the backend handles it: a read sent
 * earlier could be stopped too). `current` says, at that moment, whether it is still wanted.
 */
function sendAfterCancels<T>(s: DocumentTabState, current: () => boolean, send: () => Promise<T>): Promise<T> {
  const wait = pendingCancels(s.workspaceId, s.object);
  if (!wait) return Promise.resolve().then(send);
  return wait.then(() => {
    if (!current()) throw STALE;
    return send();
  });
}

/** Asks for one page; the tab's previous request, if any, is no longer answered. */
function startPage(tabId: string, req: PageRequest, pageSize: number) {
  const s = tabState(tabId);
  if (!s) return;
  const id = nextId();
  store().update(tabId, () => ({ pending: req, requestId: id, interrupted: false, cancelled: false }));
  sendAfterCancels(
    s,
    () => tabState(tabId)?.requestId === id,
    () => ipc.documentsPage(s.workspaceId, s.object, req.query, req.offset, pageSize, req.known),
  ).then(
    (page) => {
      const cur = tabState(tabId);
      if (!cur || cur.requestId !== id) return;
      // A reload keeps the count shown until the new one arrives; another query does not.
      const keepCount = cur.ran && sameQuery(cur.applied, req.query);
      store().update(tabId, () => ({
        page,
        columns: page.columns,
        applied: req.query,
        ran: true,
        offset: req.offset,
        back: req.back,
        pending: null,
        requestId: 0,
        failed: null,
        error: null,
        fieldErrors: {},
        ...(req.recount && !keepCount ? { count: null, countState: "idle" as const } : {}),
      }));
      store().setQuery(tabId, req.query);
      if (req.recount) startCount(tabId, req.query);
    },
    (e) => {
      const cur = tabState(tabId);
      if (!cur || cur.requestId !== id) return;
      const err = toAppError(e);
      if (err.kind === "cancelled") {
        store().update(tabId, () => ({ pending: null, requestId: 0, cancelled: true }));
        return;
      }
      const field = errorField(err);
      store().update(tabId, (c) => ({
        pending: null,
        requestId: 0,
        // Retry asks for this very request again (its query, its page), not the bar's text.
        failed: req,
        error: field ? null : err,
        fieldErrors: field ? { [field]: err.message } : {},
        // An error under a folded option shows it.
        optionsOpen: c.optionsOpen || (field !== null && field !== "filter"),
      }));
    },
  );
}

/** Asks for the count of `query`, apart from its pages (it may take longer). */
function startCount(tabId: string, query: DocumentQuery) {
  const s = tabState(tabId);
  if (!s) return;
  const id = nextId();
  store().update(tabId, () => ({ countId: id, countState: "counting", countInterrupted: false, countError: null }));
  sendAfterCancels(
    s,
    () => tabState(tabId)?.countId === id,
    () => ipc.documentsCount(s.workspaceId, s.object, query),
  ).then(
    (count) => {
      if (tabState(tabId)?.countId !== id) return;
      store().update(tabId, () => ({ count, countState: "done", countId: 0 }));
    },
    (e) => {
      if (tabState(tabId)?.countId !== id) return;
      const err = toAppError(e);
      const cancelled = err.kind === "cancelled";
      store().update(tabId, () => ({
        countId: 0,
        countState: cancelled ? "cancelled" : "failed",
        countError: cancelled ? null : err.message,
      }));
    },
  );
}

/** The sampled field names, for completion: fetched once per tab, cancelled with its other reads. */
export function loadFields(tabId: string) {
  const s = tabState(tabId);
  if (!s || s.fields !== null || s.fieldsId !== 0) return;
  const id = nextId();
  store().update(tabId, () => ({ fieldsId: id }));
  sendAfterCancels(
    s,
    () => tabState(tabId)?.fieldsId === id,
    () => ipc.documentsFields(s.workspaceId, s.object),
  ).then(
    (names) => {
      if (tabState(tabId)?.fieldsId !== id) return;
      const fields = [...new Set(Array.isArray(names) ? names.filter((n) => typeof n === "string") : [])].slice(
        0,
        FIELDS_MAX,
      );
      store().update(tabId, () => ({ fields, fieldsId: 0 }));
    },
    (e) => {
      if (tabState(tabId)?.fieldsId !== id) return;
      // Cancelled: asked again later. Refused (rights, a view…): the columns seen will do.
      const cancelled = toAppError(e).kind === "cancelled";
      store().update(tabId, () => ({ fieldsId: 0, ...(cancelled ? {} : { fields: [] }) }));
    },
  );
}

// ---- The detail panel's document: one `documentGet` at a time, the last one asked wins. ----

function startDetail(tabId: string, id: string) {
  const s = tabState(tabId);
  if (!s) return;
  const rid = nextId();
  store().update(tabId, () => ({ detailId: rid, detailWanted: id, detail: { id, s: "loading" } }));
  sendAfterCancels(
    s,
    () => tabState(tabId)?.detailId === rid,
    () => ipc.documentGet(s.workspaceId, s.object, id, "relaxedJson"),
  ).then(
    (text) => settleDetail(tabId, rid, { id, s: "ready", text: String(text) }),
    (e) => settleDetail(tabId, rid, { id, s: "failed", message: toAppError(e).message }),
  );
}

function settleDetail(tabId: string, rid: number, detail: DocumentDetail) {
  const cur = tabState(tabId);
  // Dropped (tab closed), or no longer the read in flight (a Find, a cancel): not shown.
  if (!cur || cur.detailId !== rid) return;
  store().update(tabId, () => ({ detailId: 0, detail }));
  // Another document was selected meanwhile: its turn.
  if (cur.detailWanted !== null && cur.detailWanted !== detail.id) startDetail(tabId, cur.detailWanted);
}

/**
 * The detail panel wants document `id` (a page's `ids[i]`). One `documentGet` per tab at a
 * time: while one runs for another document, the stale one is cancelled when nothing else
 * reads the collection (`documentsCancel` stops every read of it, the page's too), else the
 * new one waits for it; either way only the last document asked for is loaded next, so
 * moving through rows never leaves a read per row running. `retry`: ask again after a failure.
 */
export function wantDocument(tabId: string, id: string, retry = false) {
  const s = tabState(tabId);
  if (!s) return;
  const d = s.detail;
  const have =
    d?.id === id && (d.s === "ready" || (d.s === "loading" && s.detailId !== 0) || (d.s === "failed" && !retry));
  if (have) {
    if (s.detailWanted !== id) store().update(tabId, () => ({ detailWanted: id }));
    return;
  }
  if (s.detailId === 0) {
    startDetail(tabId, id);
    return;
  }
  store().update(tabId, () => ({ detailWanted: id }));
  if (s.requestId === 0 && s.countId === 0 && s.fieldsId === 0) {
    cancelQuietly(s);
    startDetail(tabId, id);
  }
}

/** The fields of the tab state that forget a detail read in flight (its answer is dropped). */
const NO_DETAIL_READ = { detailId: 0, detail: null, detailWanted: null } as const;

/** Runs `query` from its first document: what Find, Reset and a header click do. */
function find(tabId: string, query: DocumentQuery, pageSize: number) {
  const s = tabState(tabId);
  if (!s) return;
  // One read at a time: whatever this tab still waits for stops now.
  if (readsInFlight(s)) cancelQuietly(s);
  store().update(tabId, (c) => ({
    countId: 0,
    countState: c.countId !== 0 ? "idle" : c.countState,
    countInterrupted: false,
    fieldsId: 0,
    ...(c.detailId !== 0 ? NO_DETAIL_READ : {}),
    error: null,
    failed: null,
    fieldErrors: {},
  }));
  // Another projection decides other columns: the ones seen so far do not carry over.
  const known = query.project === s.applied.project ? s.columns : [];
  startPage(tabId, { query, offset: 0, back: [], known, recount: true }, pageSize);
}

/** The Cancel of a running query: its reads stop and the page shown stays. */
async function cancel(tabId: string) {
  const s = tabState(tabId);
  if (!s || !readsInFlight(s)) return;
  store().update(tabId, (c) => ({
    pending: null,
    requestId: 0,
    cancelled: c.requestId !== 0 || c.cancelled,
    countId: 0,
    countState: c.countId !== 0 ? "cancelled" : c.countState,
    fieldsId: 0,
    // The document loading says it was stopped (Retry asks again), rather than loading forever.
    ...(c.detailId !== 0 && c.detail
      ? { detailId: 0, detailWanted: null, detail: { id: c.detail.id, s: "failed" as const, message: strings.documents.cancelled } }
      : {}),
  }));
  try {
    await cancelReads(s.workspaceId, s.object);
  } catch (e) {
    const err = toAppError(e);
    store().update(tabId, () => ({ error: { kind: err.kind, message: strings.documents.cancelFailed(err.message) } }));
  }
}

/**
 * Retry of the error shown: the request that failed, again, exactly (same query, offset,
 * pages before it, columns, count or not), whatever the bar holds now (#555). Without one
 * (the error was a failed Cancel), the page shown is read again.
 */
function retry(tabId: string, pageSize: number) {
  const s = tabState(tabId);
  if (!s) return;
  const req: PageRequest = s.failed ?? {
    query: s.applied,
    offset: s.offset,
    back: s.back,
    known: s.columns,
    recount: true,
  };
  if (readsInFlight(s)) cancelQuietly(s);
  store().update(tabId, (c) => ({
    countId: 0,
    countState: c.countId !== 0 ? "idle" : c.countState,
    fieldsId: 0,
    ...(c.detailId !== 0 ? NO_DETAIL_READ : {}),
    error: null,
    failed: null,
    fieldErrors: {},
  }));
  startPage(tabId, req, pageSize);
}

/**
 * The tab leaves the screen (another tab, its workspace reconnecting or closing): its reads
 * stop, and what they were is kept to ask again when it comes back.
 */
function interrupt(tabId: string) {
  const s = tabState(tabId);
  if (!s || !readsInFlight(s)) return;
  cancelQuietly(s);
  store().update(tabId, (c) => ({
    requestId: 0,
    interrupted: c.requestId !== 0,
    countId: 0,
    countInterrupted: c.countId !== 0,
    countState: c.countId !== 0 ? "idle" : c.countState,
    fieldsId: 0,
    // The panel asks for its document again when it is shown.
    ...(c.detailId !== 0 ? NO_DETAIL_READ : {}),
  }));
}

/** The tab is shown: a read its unmount cut off runs again; a tab that never ran runs its query. */
function resume(tabId: string, pageSize: number) {
  const s = tabState(tabId);
  if (!s || s.requestId !== 0) return;
  if (s.interrupted && s.pending) {
    startPage(tabId, s.pending, pageSize);
    // A page that counts again asks for its count itself once it is in.
    if (s.countInterrupted && !s.pending.recount) startCount(tabId, s.applied);
    return;
  }
  const untouched =
    !s.ran && s.pending === null && s.error === null && !s.cancelled && Object.keys(s.fieldErrors).length === 0;
  if (untouched) {
    startPage(tabId, { query: s.applied, offset: 0, back: [], known: [], recount: true }, pageSize);
    return;
  }
  if (s.countInterrupted) startCount(tabId, s.applied);
}

// ---- Header sort: the sort input rewritten with a document the user can read. ----

/**
 * The sort input a header click writes for `column`: `{ "<name>": 1 }` (or -1), the name
 * quoted as a JSON string whatever it holds (quotes, backslashes, line breaks, its length).
 * Null for a name no key can stand for (`isKeyName`: empty, with a dot, starting with `$`):
 * MongoDB would sort by a path or refuse an operator, so the arrow would lie; that header
 * does not sort.
 */
export function sortDocument(column: string, dir: "asc" | "desc"): string | null {
  if (!isKeyName(column)) return null;
  return `{ ${JSON.stringify(column)}: ${dir === "asc" ? 1 : -1} }`;
}

/**
 * What a click on `column`'s header makes of the sort input `current`: ascending, then
 * descending, then no sort (empty). Null when the header does not sort.
 */
export function nextHeaderSort(column: string, current: string): { text: string; sort: HeaderSort | null } | null {
  const asc = sortDocument(column, "asc");
  const desc = sortDocument(column, "desc");
  if (asc === null || desc === null) return null;
  if (current === asc) return { text: desc, sort: { column, dir: "desc", text: desc } };
  if (current === desc) return { text: "", sort: null };
  return { text: asc, sort: { column, dir: "asc", text: asc } };
}

/** `header` when the query shown is still sorted by the text it wrote (else no arrow). */
export function shownHeaderSort(header: HeaderSort | null, appliedSort: string): [string, "asc" | "desc"] | null {
  return header && header.text === appliedSort ? [header.column, header.dir] : null;
}

/**
 * The page, columns and count of a collection tab (`DocumentTab`), kept per tab in
 * `useDocumentTabs` so they survive a tab switch. One page request at a time: a new Find
 * cancels what still runs (`documentsCancel`), and an answer that comes after another
 * request started is dropped by its id. The count is asked once the first page of a query
 * is in. Leaving the screen (unmount) cancels the reads in flight; they run again when the
 * tab is shown. The query itself is never read here: its texts go to the backend as typed.
 */
export function useDocumentPage(workspaceId: string, tabId: string, object: ObjectRef) {
  const pageSize = Math.min(DOCUMENTS_PAGE_MAX, Math.max(1, useSettings((s) => s.settings.pageSize)));
  const stored = useDocumentTabs((s) => s.tabs[tabId]);
  // A state of another collection (the tab's object changed under the same id) is never shown,
  // not even for the render before `ensure` starts the tab over (#555).
  const current = stored && sameObject(stored.object, object) ? stored : undefined;
  // Before the first effect: what `ensure` is about to create (no store write in render).
  const fallback = useMemo(
    () => {
      const before = store().tabs[tabId];
      const query = before && !sameObject(before.object, object) ? EMPTY_QUERY : store().queries[tabId] ?? EMPTY_QUERY;
      return initialTabState(workspaceId, object, query);
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [tabId, object.schema, object.name],
  );
  const state = current ?? fallback;

  useLayoutEffect(() => {
    store().ensure(tabId, workspaceId, object);
    resume(tabId, pageSize);
    return () => interrupt(tabId);
    // The page size is read when a page is asked for; a change of it waits for the next one.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tabId, workspaceId, object.schema, object.name]);

  // A preview tab is pinned by the first change the user makes in it (Plan 4, ruling R1), as
  // a table tab by its first sort, filter or page: a single click in the sidebar must not
  // replace a query being read. Never by the run a restored or new tab makes by itself.
  const pin = useCallback(() => useWorkspaces.getState().pinTab(workspaceId, tabId), [workspaceId, tabId]);
  const run = useCallback(
    (query: DocumentQuery) => {
      pin();
      find(tabId, query, pageSize);
    },
    [tabId, pageSize, pin],
  );
  const next = useCallback(() => {
    const s = tabState(tabId);
    if (!s?.page || s.requestId !== 0 || s.page.rows.length === 0) return;
    pin();
    startPage(
      tabId,
      {
        query: s.applied,
        offset: s.offset + s.page.rows.length,
        back: [...s.back, s.offset],
        known: s.columns,
        recount: false,
      },
      pageSize,
    );
  }, [tabId, pageSize, pin]);
  const prev = useCallback(() => {
    const s = tabState(tabId);
    if (!s || s.requestId !== 0 || s.back.length === 0) return;
    pin();
    startPage(
      tabId,
      { query: s.applied, offset: s.back[s.back.length - 1], back: s.back.slice(0, -1), known: s.columns, recount: false },
      pageSize,
    );
  }, [tabId, pageSize, pin]);
  /** The page shown, read again (and counted again), from the same place. */
  const reload = useCallback(() => {
    const s = tabState(tabId);
    if (!s) return;
    if (readsInFlight(s)) cancelQuietly(s);
    store().update(tabId, (c) => ({
      countId: 0,
      fieldsId: 0,
      ...(c.detailId !== 0 ? NO_DETAIL_READ : {}),
      error: null,
      failed: null,
      fieldErrors: {},
    }));
    startPage(tabId, { query: s.applied, offset: s.offset, back: s.back, known: s.columns, recount: true }, pageSize);
  }, [tabId, pageSize]);
  const setDraft = useCallback(
    (patch: Partial<QueryDraft>) => store().update(tabId, (s) => ({ draft: { ...s.draft, ...patch } })),
    [tabId],
  );
  const setOptionsOpen = useCallback(
    (open: boolean) => store().update(tabId, () => ({ optionsOpen: open })),
    [tabId],
  );
  /** Errors of the bar's own (a number that is not one): nothing was sent. */
  const setFieldErrors = useCallback(
    (fieldErrors: Partial<Record<QueryField, string>>) =>
      store().update(tabId, (s) => ({
        fieldErrors,
        error: null,
        optionsOpen: s.optionsOpen || Object.keys(fieldErrors).some((f) => f !== "filter"),
      })),
    [tabId],
  );
  const setHeaderSort = useCallback(
    (headerSort: HeaderSort | null) => store().update(tabId, () => ({ headerSort })),
    [tabId],
  );

  const rows = state.page?.rows.length ?? 0;
  const loading = state.requestId !== 0;
  const exactEnd = state.count?.t === "exact" && state.offset + rows >= state.count.v;
  const hasNext = !!state.page && rows > 0 && (state.page.truncated || rows >= pageSize) && !exactEnd;

  return {
    ...state,
    pageSize,
    loading,
    hasNext,
    hasPrev: state.back.length > 0,
    run,
    next,
    prev,
    reload,
    retry: useCallback(() => retry(tabId, pageSize), [tabId, pageSize]),
    cancel: useCallback(() => void cancel(tabId), [tabId]),
    loadFields: useCallback(() => loadFields(tabId), [tabId]),
    wantDocument: useCallback((id: string, retry?: boolean) => wantDocument(tabId, id, retry), [tabId]),
    setDraft,
    setOptionsOpen,
    setFieldErrors,
    setHeaderSort,
  };
}
