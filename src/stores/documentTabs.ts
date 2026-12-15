import { create } from "zustand";
import * as ipc from "../lib/ipc";
import type { AppError, DocumentPage, DocumentQuery, ObjectRef, RowCount } from "../lib/types";

/**
 * The inputs of a collection tab's query bar, by the names the backend gives them in its
 * errors (`"<field>: <detail>"`, driver/mongo/query.rs).
 */
export const QUERY_FIELDS = ["filter", "project", "sort", "collation", "hint", "skip", "limit", "maxTimeMS"] as const;
export type QueryField = (typeof QUERY_FIELDS)[number];

/** The query bar as typed: each input's text (the numbers too, until Find reads them). */
export type QueryDraft = Record<QueryField, string>;

export const EMPTY_DRAFT: QueryDraft = {
  filter: "",
  project: "",
  sort: "",
  collation: "",
  hint: "",
  skip: "",
  limit: "",
  maxTimeMS: "",
};

export const EMPTY_QUERY: DocumentQuery = {
  filter: "",
  project: "",
  sort: "",
  collation: "",
  hint: "",
  skip: null,
  limit: null,
  maxTimeMs: null,
};

/** The bar showing `q` (each text as it was sent, the numbers written out). */
export function draftOf(q: DocumentQuery): QueryDraft {
  const n = (v: number | null) => (v === null ? "" : String(v));
  return {
    filter: q.filter,
    project: q.project,
    sort: q.sort,
    collation: q.collation,
    hint: q.hint,
    skip: n(q.skip),
    limit: n(q.limit),
    maxTimeMS: n(q.maxTimeMs),
  };
}

/** A page asked for and not answered yet (or cut off by the tab going off screen). */
export interface PageRequest {
  query: DocumentQuery;
  offset: number;
  /** The offsets of the pages before it (Previous goes back through them). */
  back: number[];
  /** The columns already shown, kept first (`documentsPage`'s knownColumns). */
  known: string[];
  /** A new query or a reload: its count is asked once the page is in. */
  recount: boolean;
}

export type DocumentCountState = "idle" | "counting" | "done" | "failed" | "cancelled";

/** The detail panel's document (`documentGet`, relaxed JSON), by its `_id` as the page gave it. */
export type DocumentDetail =
  | { id: string; s: "loading" }
  | { id: string; s: "ready"; text: string }
  | { id: string; s: "failed"; message: string };

/** A header click wrote this sort text: the grid shows its arrow while the query's sort is that text. */
export interface HeaderSort {
  column: string;
  dir: "asc" | "desc";
  text: string;
}

/** One collection tab's query and results. Memory only: never part of the session but `queries`. */
export interface DocumentTabState {
  /** Where the last request went: a tab dropped with a read in flight cancels it there. */
  workspaceId: string;
  object: ObjectRef;
  draft: QueryDraft;
  optionsOpen: boolean;
  /** The query of the page shown (EMPTY_QUERY until a Find, or the restored one). */
  applied: DocumentQuery;
  /** The page shown answered `applied` at least once (else showing the tab runs it). */
  ran: boolean;
  offset: number;
  back: number[];
  page: DocumentPage | null;
  /** The columns of the pages of `applied` seen so far (the backend keeps them first). */
  columns: string[];
  /** The request in flight (`requestId` its id), or the one the tab's unmount cut off (`interrupted`). */
  pending: PageRequest | null;
  requestId: number;
  interrupted: boolean;
  /** The request whose failure `error` (or `fieldErrors`) tells: what Retry asks for again. */
  failed: PageRequest | null;
  /** The user's Cancel stopped the last request: the page shown is the one before it. */
  cancelled: boolean;
  /** Why the last request failed, when the backend names no input of the bar. */
  error: AppError | null;
  /** The backend's `"<field>: …"` error, under that input. */
  fieldErrors: Partial<Record<QueryField, string>>;
  count: RowCount | null;
  countState: DocumentCountState;
  countId: number;
  /** The count the tab's unmount cut off: asked again when it is shown. */
  countInterrupted: boolean;
  /** Why the last count failed (the backend's message). */
  countError: string | null;
  /** The sampled field names (completion); null until fetched. */
  fields: string[] | null;
  fieldsId: number;
  headerSort: HeaderSort | null;
  /**
   * The detail panel's document: the last one asked for (`detailWanted`), the one loading
   * (`detailId` its request, 0: none) and the last answer. One `documentGet` at a time.
   */
  detail: DocumentDetail | null;
  detailWanted: string | null;
  detailId: number;
}

export function initialTabState(workspaceId: string, object: ObjectRef, applied: DocumentQuery): DocumentTabState {
  return {
    workspaceId,
    object,
    draft: draftOf(applied),
    optionsOpen: false,
    applied,
    ran: false,
    offset: 0,
    back: [],
    page: null,
    columns: [],
    pending: null,
    requestId: 0,
    interrupted: false,
    failed: null,
    cancelled: false,
    error: null,
    fieldErrors: {},
    count: null,
    countState: "idle",
    countId: 0,
    countInterrupted: false,
    countError: null,
    fields: null,
    fieldsId: 0,
    headerSort: null,
    detail: null,
    detailWanted: null,
    detailId: 0,
  };
}

/** How the Data side of a collection tab shows its page (Task 8): the grid, JSON or a tree. */
export type DocView = "table" | "json" | "tree";
export const DOC_VIEWS: readonly DocView[] = ["table", "json", "tree"];

/** A read of the tab is in flight (page, count, sampled fields or the detail's document). */
export const readsInFlight = (s: DocumentTabState) =>
  s.requestId !== 0 || s.countId !== 0 || s.fieldsId !== 0 || s.detailId !== 0;

interface DocumentTabsState {
  /** By tab id (ids the frontend makes, never a server name). */
  tabs: Record<string, DocumentTabState>;
  /**
   * The query each tab ran last (or was restored with), by tab id: what the session keeps of
   * a collection tab. Changes only with a Find, a restore and a drop, so the session's
   * autosave does not wake up for every page.
   */
  queries: Record<string, DocumentQuery>;
  /** The view each tab shows its documents in, by tab id; absent: the table. Kept in the session. */
  docViews: Record<string, DocView>;
  /** Sets (or restores) a tab's view. */
  setDocView: (tabId: string, view: DocView) => void;
  /** The tab's state, created from its restored query (else EMPTY_QUERY) the first time. */
  ensure: (tabId: string, workspaceId: string, object: ObjectRef) => DocumentTabState;
  update: (tabId: string, fn: (s: DocumentTabState) => Partial<DocumentTabState>) => void;
  /** A restored tab's query (before the tab is shown). */
  restore: (tabId: string, query: DocumentQuery) => void;
  /** Records the query a tab ran. */
  setQuery: (tabId: string, query: DocumentQuery) => void;
  /**
   * Forgets a tab (closed, replaced, its workspace closed): a read still in flight is
   * cancelled first, its answer dropped. The workspaces store calls it on every path a tab
   * leaves by.
   */
  drop: (tabId: string) => void;
}

export const sameObject = (a: ObjectRef, b: ObjectRef) => a.schema === b.schema && a.name === b.name;

// ---- Cancel ordering: `documentsCancel` stops EVERY read of a collection in flight when the ----
// ---- backend handles it, so a read sent before it is answered could be stopped too. ----

/** The cancels not answered yet, by collection (a key the frontend makes; Map: never a prototype). */
const cancels = new Map<string, Promise<void>>();
/**
 * How long a cancel may stay unanswered before it stops holding back the reads after it. The
 * backend bounds its own wait with `CANCEL_TIMEOUT` (5 s, src-tauri/src/manager.rs); this is
 * 2 s longer so a cancel that answers "still running" at the backend's bound is heard first,
 * and only a cancel that never answers (a command that panicked leaves its promise pending)
 * is given up on here.
 */
export const CANCEL_WAIT_MS = 7_000;

/** Tests only: forgets the cancels not answered yet, so one test does not hold back the next. */
export function __resetCancelsForTests(): void {
  cancels.clear();
}

const collectionKey = (workspaceId: string, object: ObjectRef) => JSON.stringify([workspaceId, object.schema, object.name]);

/**
 * Cancels the reads of `object` in flight (`documentsCancel`, which resolves once they
 * returned) and records it: `pendingCancels` gives it to wait for before a new read of that collection
 * is sent, so the cancel can never stop a read asked for after it. Returns the call itself
 * (it rejects when a read still runs after 5 s). A call unanswered after `CANCEL_WAIT_MS`
 * stops holding back the next reads; its late answer changes nothing.
 */
export function cancelReads(workspaceId: string, object: ObjectRef): Promise<void> {
  const key = collectionKey(workspaceId, object);
  // Asked at once (not on a later tick): the backend stops what runs now.
  let call: Promise<void>;
  try {
    call = Promise.resolve(ipc.documentsCancel(workspaceId, object));
  } catch (e) {
    call = Promise.reject(e);
  }
  // Settled either way, or unanswered after CANCEL_WAIT_MS: a cancel that fails or stays silent
  // leaves the old read to its time limit, and its late answer is dropped by its request id; the
  // next read must not wait for ever. The timer is cleared when the call settles first.
  const bounded = new Promise<void>((resolve) => {
    const timer = setTimeout(resolve, CANCEL_WAIT_MS);
    const settle = () => {
      clearTimeout(timer);
      resolve();
    };
    call.then(settle, settle);
  });
  const done = Promise.all([cancels.get(key), bounded]).then(() => {
    if (cancels.get(key) === done) cancels.delete(key);
  });
  cancels.set(key, done);
  return call;
}

/**
 * What a new read of `object` must wait for: the cancels of it not answered yet (one promise
 * settled once they all are), or null when there is none (the read is sent at once).
 */
export const pendingCancels = (workspaceId: string, object: ObjectRef): Promise<void> | null =>
  cancels.get(collectionKey(workspaceId, object)) ?? null;

const without = <T>(rec: Record<string, T>, key: string): Record<string, T> => {
  if (!(key in rec)) return rec;
  const copy = { ...rec };
  delete copy[key];
  return copy;
};

export const useDocumentTabs = create<DocumentTabsState>((set, get) => ({
  tabs: {},
  queries: {},
  docViews: {},
  setDocView: (tabId, view) =>
    set((s) => {
      if ((s.docViews[tabId] ?? "table") === view) return s;
      if (view === "table") return { docViews: without(s.docViews, tabId) };
      return { docViews: { ...s.docViews, [tabId]: view } };
    }),
  ensure: (tabId, workspaceId, object) => {
    const cur = get().tabs[tabId];
    if (cur && !sameObject(cur.object, object)) {
      // Another collection under the same tab (#555): nothing of the previous one carries over
      // (its query, its page, its bar's text); its reads stop there.
      if (readsInFlight(cur)) cancelReads(cur.workspaceId, cur.object).catch(() => {});
      const fresh = initialTabState(workspaceId, object, EMPTY_QUERY);
      set((s) => ({ tabs: { ...s.tabs, [tabId]: fresh }, queries: without(s.queries, tabId) }));
      return fresh;
    }
    if (cur) {
      // A workspace connected since (a restored one) has a new id: reads go there now.
      if (cur.workspaceId !== workspaceId) {
        const next = { ...cur, workspaceId };
        set((s) => ({ tabs: { ...s.tabs, [tabId]: next } }));
        return next;
      }
      return cur;
    }
    const fresh = initialTabState(workspaceId, object, get().queries[tabId] ?? EMPTY_QUERY);
    set((s) => ({ tabs: { ...s.tabs, [tabId]: fresh } }));
    return fresh;
  },
  update: (tabId, fn) =>
    set((s) => {
      const cur = s.tabs[tabId];
      if (!cur) return s;
      return { tabs: { ...s.tabs, [tabId]: { ...cur, ...fn(cur) } } };
    }),
  restore: (tabId, query) => set((s) => ({ queries: { ...s.queries, [tabId]: query } })),
  setQuery: (tabId, query) =>
    set((s) => (s.queries[tabId] === query ? s : { queries: { ...s.queries, [tabId]: query } })),
  drop: (tabId) => {
    const cur = get().tabs[tabId];
    if (cur && readsInFlight(cur)) cancelReads(cur.workspaceId, cur.object).catch(() => {});
    set((s) =>
      tabId in s.tabs || tabId in s.queries || tabId in s.docViews
        ? { tabs: without(s.tabs, tabId), queries: without(s.queries, tabId), docViews: without(s.docViews, tabId) }
        : s,
    );
  },
}));
