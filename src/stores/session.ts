/**
 * Session restore: the open workspaces and their tabs survive a restart, a table tab with
 * its grid view (page, sort, filters) and foreign key trail (Back and Forward steps), a SQL
 * tab with the row limit picked in its limit menu. Column layouts are not part of it.
 *
 * The snapshot holds no secret, no page of rows, no pending grid change, no SQL session,
 * no transaction and no connection (filter values may hold cell values: following a
 * foreign key and Quick filter copy them, and a raw filter is free SQL text): a restored
 * workspace comes back `disconnected` and connects when the user activates it (the
 * connect flow asks for the secrets as usual). A session file that cannot be read (invalid JSON, unknown version,
 * bad shape) is ignored, and is not overwritten before the user changes something.
 * Quitting with pending grid changes asks first (they would be lost).
 */
import { create } from "zustand";
import { isBoardId } from "../features/boards/useBoardDocument";
import { LIMIT_MAX, LIMIT_MIN } from "../features/grid/usePagedTable";
import { SETTINGS_BOUNDS } from "../features/settings/bounds";
import { tableLabel } from "../features/workspace/tabInfo";
import { toAppError } from "../lib/errors";
import * as ipc from "../lib/ipc";
import { flushPending } from "../lib/pendingFlush";
import { takeSessionSkip } from "../lib/skipSession";
import { strings } from "../lib/strings";
import { type FlushRequest, onFlushRequested } from "../lib/windowClose";
import type { Dialect, DocumentQuery, DriverKind, Filter, FilterOp, ObjectRef, SortDir } from "../lib/types";
import { useAutoLimit } from "./autoLimit";
import { useConnections } from "./connections";
import { useConsoleRuns } from "./consoleRuns";
import { type DocView, EMPTY_QUERY, useDocumentTabs } from "./documentTabs";
import { type GridView, type TrailEntry, useGridViews } from "./gridViews";
import { usePendingChanges } from "./pendingChanges";
import { useQueryRuns } from "./queryRuns";
import { useTransfers } from "./transfers";
import { type WindowCloseRequest, useWindowClose } from "./windowClose";
import {
  type PaneIndex,
  type SplitDirection,
  type Tab,
  type Workspace,
  capabilitiesOf,
  normalizeSplit,
  paneOf,
  useWorkspaces,
} from "./workspaces";

/**
 * A table tab's grid view (#37): what the user chose (page, sort, applied filters and how
 * they are joined, the page popover's limit and offset) and the page size the tab latched,
 * so the same rows come back. Filter values are stored as they are: typed by the user (a
 * raw filter is free SQL text, like a SQL tab's) or copied from a cell (following a
 * foreign key, Quick filter).
 */
export interface SessionGridView {
  page: number;
  sort: [string, SortDir] | null;
  filters: Filter[];
  /** Absent: AND. */
  combine?: "or";
  pageSize?: number;
  limit?: number;
  startOffset?: number;
}

/** A table on a tab's foreign key trail (or ahead of it, for Forward), with its view. */
export interface SessionTrailEntry {
  object: ObjectRef;
  view: SessionGridView;
}

/** `pane` (optional, split view): 1 for a tab of the second pane of a split workspace. */
export type SessionTab = (
  /**
   * `title` (optional, Task 4): the name the user gave the tab, when not the table's.
   * `view` / `trail` / `ahead` (optional, #37): its grid view when not the default one,
   * the tables left by following foreign keys (oldest first) and those Back left, for
   * Forward (the next one last).
   * `documentQuery` (optional, MongoDB plan Task 7): a collection tab's query (the last one
   * it ran), kept like a table tab's filters: its texts as typed (they may hold values the
   * user typed, as a SQL tab's text and a table's filters do, #373). Never its results.
   * `documentView` (optional, MongoDB plan Task 8): the view of its documents, when not the
   * table.
   */
  | {
      kind: "table";
      object: ObjectRef;
      preview: boolean;
      title?: string;
      view?: SessionGridView;
      trail?: SessionTrailEntry[];
      ahead?: SessionTrailEntry[];
      documentQuery?: DocumentQuery;
      documentView?: "json" | "tree";
    }
  /**
   * `savedName` (optional, Plan 4 Task 8): the saved query the tab is linked to.
   * `database` (optional, Plan 4 review): the database its SQL session was opened on.
   * `autoLimit` (optional, #37): the row limit picked in its limit menu (rows, or null for
   * No limit); absent, it follows the settings.
   * The SQL text is kept as typed: it is the user's own unsaved document, like a file.
   */
  | {
      kind: "query";
      title: string;
      sql: string;
      savedName?: string;
      database?: string;
      autoLimit?: number | null;
    }
  /**
   * The workspace's Metrics Board tab (metrics boards, spec M2): the board it shows, by id
   * (null: none). Nothing of the board itself: it lives in `app.db`, and may be gone, or
   * another connection's, when the tab comes back (the tab then shows another one). No run
   * state either: a restored board never runs its queries by itself.
   */
  | { kind: "board"; boardId: string | null }
  /**
   * An ER diagram tab: the schema it draws, and `title` (optional) when the user renamed it.
   * Nothing of the graph is stored: the tab reads the schema again once its workspace is
   * connected.
   */
  | { kind: "diagram"; schema: string; title?: string }
) & { pane?: 1 };

/**
 * The two panes of a split workspace (split view, optional): `focusedPane` is the pane the
 * user works in, whose active tab is the workspace's `activeTabIndex`; `otherActiveTabIndex`
 * is the active tab of the other pane.
 */
export interface SessionSplit {
  direction: SplitDirection;
  ratio: number;
  focusedPane: PaneIndex;
  otherActiveTabIndex: number | null;
}

export interface SessionWorkspace {
  connectionId: string;
  currentSchema: string | null;
  database: string | null;
  /**
   * The active tab of the focused pane. A version without the split view ignores `split`
   * and `pane` and restores every tab in one pane, with this one active.
   */
  activeTabIndex: number | null;
  tabs: SessionTab[];
  split?: SessionSplit;
}

export interface SessionSnapshot {
  version: 1;
  activeWorkspaceIndex: number | null;
  workspaces: SessionWorkspace[];
}

/** Debounce between the last store change and the write. */
export const SESSION_SAVE_DELAY_MS = 1000;

/**
 * After "Discard and quit" the backend holds the close with no fallback: the session write
 * gets this long, then the window closes anyway.
 */
export const QUIT_SAVE_TIMEOUT_MS = 2000;

/** Prefix of the frontend ids of restored workspaces, replaced by the backend id on connect. */
export const RESTORED_ID_PREFIX = "restored:";

/**
 * `sw` with the panes of `w` (the workspace it was written from, tabs in the same order):
 * `pane` on the second pane's tabs and the `split`. A workspace that is not split (or whose
 * split has an empty pane, dropped at restore anyway) is written as before the split view.
 */
function withSplit(w: Workspace, sw: SessionWorkspace): SessionWorkspace {
  const split = w.split;
  if (!split) return sw;
  const index = w.tabs.findIndex((t) => t.id === split.otherActiveTabId);
  return {
    ...sw,
    tabs: sw.tabs.map((t, i) => (paneOf(w.tabs[i]) === 1 ? { ...t, pane: 1 } : t)),
    split: {
      direction: split.direction,
      ratio: split.ratio,
      focusedPane: split.focused,
      otherActiveTabIndex: index < 0 ? null : index,
    },
  };
}

/**
 * A key tab (key-value workspace) whose key name is longer than this many UTF-16 units is
 * not written to the session: a Redis key may be megabytes long, and the file is rewritten
 * at every save. It is simply not reopened at the next start.
 */
export const SESSION_KEY_NAME_MAX = 4096;

/** `w` without the key tabs too long to store (the panes and active tabs made consistent). */
function storable(w: Workspace): Workspace {
  const tooLong = (t: Tab) => t.kind === "table" && t.object.name.length > SESSION_KEY_NAME_MAX;
  if (!capabilitiesOf(w).keyValue || !w.tabs.some(tooLong)) return w;
  const tabs = w.tabs.filter((t) => !tooLong(t));
  return normalizeSplit({ ...w, tabs, mru: w.mru.filter((id) => tabs.some((t) => t.id === id)) });
}

/** A split workspace as it would come back from the session (an empty pane ends it). */
const saved = (w0: Workspace) => {
  const w = storable(w0);
  return w.split ? normalizeSplit(w) : w;
};

/**
 * The text of a query tab as it is saved. A console (the query tab of a key-value workspace)
 * saves none: one of its lines may hold a password (`ACL SETUSER`, `CONFIG SET requirepass`,
 * `MIGRATE … AUTH`) and only the backend can tell which one does (Redis spec R12), so the
 * tab comes back empty. A SQL tab's text is kept as typed (#373).
 */
const savedText = (w: Workspace, sql: string) => (capabilitiesOf(w).keyValue ? "" : sql);

/** What the snapshot reads besides the workspaces store (absent: nothing of it). */
export interface SnapshotSources {
  /** Grid views, foreign key trails and steps ahead per tab id (gridViews). */
  views?: Record<string, GridView>;
  trails?: Record<string, TrailEntry[]>;
  ahead?: Record<string, TrailEntry[]>;
  /** Row limits picked per tab id (autoLimit: rows, or null for No limit). */
  autoLimit?: Record<string, number | null>;
  /** The queries collection tabs ran, per tab id (documentTabs). */
  documentQueries?: Record<string, DocumentQuery>;
  /** The view of each collection tab, per tab id (documentTabs); absent: the table. */
  documentViews?: Record<string, DocView>;
  /** The saved connections: a workspace of one deleted since is left out. */
  connectionIds?: ReadonlySet<string>;
}

const objectRef = (o: ObjectRef): ObjectRef => ({ schema: o.schema, name: o.name });

/** The stored form of a grid view. Fields are picked one by one: nothing else leaks in. */
function sessionView(v: GridView): SessionGridView {
  return {
    page: v.page,
    sort: v.sort ? [v.sort[0], v.sort[1]] : null,
    filters: v.filters.map((f) => ({ column: f.column, op: f.op, values: [...f.values] })),
    ...(v.combine === "or" ? { combine: "or" as const } : {}),
    ...(v.pageSize !== undefined ? { pageSize: v.pageSize } : {}),
    ...(v.limit !== undefined ? { limit: v.limit } : {}),
    ...(v.startOffset ? { startOffset: v.startOffset } : {}),
  };
}

/**
 * A collection tab's query whose texts are longer than this in all (UTF-16 units) is not
 * written to the session: the file is rewritten at every save, and the backend reads 1 MiB
 * per input. The tab then comes back with an empty query.
 */
export const SESSION_DOCUMENT_QUERY_MAX = 64 * 1024;

const DOCUMENT_TEXTS = ["filter", "project", "sort", "collation", "hint"] as const;
const DOCUMENT_NUMBERS = ["skip", "limit", "maxTimeMs"] as const;

/** The stored form of a collection tab's query: fields picked one by one, none when empty or too long. */
function storableQuery(q: DocumentQuery | undefined): DocumentQuery | null {
  if (!q) return null;
  const out: DocumentQuery = { ...EMPTY_QUERY };
  let size = 0;
  for (const k of DOCUMENT_TEXTS) {
    if (typeof q[k] !== "string") return null;
    out[k] = q[k];
    size += q[k].length;
  }
  for (const k of DOCUMENT_NUMBERS) {
    const v = q[k];
    if (v !== null && !(Number.isSafeInteger(v) && v >= 0)) return null;
    out[k] = v;
  }
  if (size > SESSION_DOCUMENT_QUERY_MAX) return null;
  return JSON.stringify(out) === JSON.stringify(EMPTY_QUERY) ? null : out;
}

/** Nothing the user chose: the page size the grid latched alone is not stored. */
const isDefaultView = (v: GridView) =>
  v.page === 0 && v.sort === null && v.filters.length === 0 && v.limit === undefined && !v.startOffset;

/** The persisted view of the stores. Fields are picked one by one: nothing else leaks in. */
export function snapshot(
  state: {
    workspaces: Workspace[];
    activeWorkspaceId: string | null;
  },
  sources: SnapshotSources = {},
): SessionSnapshot {
  const index = (i: number) => (i < 0 ? null : i);
  const known = sources.connectionIds;
  const workspaces = known ? state.workspaces.filter((w) => known.has(w.connectionId)) : state.workspaces;
  const steps = (list: TrailEntry[] | undefined) =>
    (list ?? []).map((e): SessionTrailEntry => ({ object: objectRef(e.object), view: sessionView(e.view) }));
  const tableTab = (t: Extract<Tab, { kind: "table" }>): SessionTab => {
    const view = sources.views?.[t.id];
    const trail = steps(sources.trails?.[t.id]);
    const ahead = steps(sources.ahead?.[t.id]);
    const documentQuery = storableQuery(sources.documentQueries?.[t.id]);
    const documentView = sources.documentViews?.[t.id];
    return {
      kind: "table",
      object: objectRef(t.object),
      preview: t.preview,
      ...(t.title !== t.object.name ? { title: t.title } : {}),
      ...(view && !isDefaultView(view) ? { view: sessionView(view) } : {}),
      ...(trail.length > 0 ? { trail } : {}),
      ...(ahead.length > 0 ? { ahead } : {}),
      ...(documentQuery ? { documentQuery } : {}),
      ...(documentView === "json" || documentView === "tree" ? { documentView } : {}),
    };
  };
  const diagramTab = (t: Extract<Tab, { kind: "diagram" }>): SessionTab => ({
    kind: "diagram",
    schema: t.schema,
    ...(t.title !== strings.diagram.tab.title(t.schema) ? { title: t.title } : {}),
  });
  return {
    version: 1,
    activeWorkspaceIndex: index(workspaces.findIndex((w) => w.id === state.activeWorkspaceId)),
    // The panes go on the filtered list: `withSplit` pairs each stored tab with its tab.
    workspaces: workspaces.map(saved).map((w) => withSplit(w, {
      connectionId: w.connectionId,
      currentSchema: w.currentSchema,
      database: w.database,
      activeTabIndex: index(w.tabs.findIndex((t) => t.id === w.activeTabId)),
      tabs: w.tabs.map((t): SessionTab => {
        if (t.kind === "table") return tableTab(t);
        if (t.kind === "board") return { kind: "board", boardId: t.boardId };
        if (t.kind === "diagram") return diagramTab(t);
        const autoLimit = sources.autoLimit?.[t.id];
        return {
          kind: "query",
          title: t.title,
          sql: savedText(w, t.sql),
          ...(t.savedName ? { savedName: t.savedName } : {}),
          ...(t.database ? { database: t.database } : {}),
          ...(autoLimit !== undefined ? { autoLimit } : {}),
        };
      }),
    })),
  };
}

// ---- Validation: required fields must be there with the right type; extra ones are
// ignored (forward compatible within version 1) and dropped from the result. A tab of a
// kind this version does not know (added later) is skipped, not fatal. An out-of-range
// active index is clamped. The grid view, trail, steps ahead and Auto LIMIT of a tab (#37) are
// optional extras: one this version cannot read is dropped, the tab still comes back. ----

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);
const isStrOrNull = (v: unknown): v is string | null => v === null || typeof v === "string";
const isInt = (v: unknown, min: number, max = Number.MAX_SAFE_INTEGER): v is number =>
  Number.isSafeInteger(v) && (v as number) >= min && (v as number) <= max;
/** Null, or a whole number brought within `0…len - 1` (null when `len` is 0); undefined if neither. */
const clampIndex = (v: unknown, len: number): number | null | undefined => {
  if (v === null) return null;
  if (!Number.isSafeInteger(v)) return undefined;
  return len === 0 ? null : Math.min(Math.max(v as number, 0), len - 1);
};

/** A picked row limit: rows within the settings' bounds, or null for No limit. */
const isRowLimit = (v: unknown): v is number | null =>
  v === null || isInt(v, SETTINGS_BOUNDS.autoLimitValue.min, SETTINGS_BOUNDS.autoLimitValue.max);

/** Tab kinds this version restores; another string kind is skipped. */
const KNOWN_TAB_KINDS = [
  "table",
  "query",
  "board",
  // ER diagrams, Task 8
  "diagram",
];

/** Every filter operator this version can send (the type makes the list complete). */
const FILTER_OPS = new Set<string>(
  Object.keys({
    eq: 0, neq: 0, lt: 0, gt: 0, lte: 0, gte: 0, in: 0, notIn: 0, between: 0, notBetween: 0,
    like: 0, notLike: 0, ilike: 0, contains: 0, notContains: 0, isNull: 0, isNotNull: 0, raw: 0,
  } satisfies Record<FilterOp, 0>),
);

const parseObject = (v: unknown): ObjectRef | null =>
  isObj(v) && isStrOrNull(v.schema) && typeof v.name === "string" ? { schema: v.schema, name: v.name } : null;

function parseFilter(v: unknown): Filter | null {
  if (!isObj(v) || !isStrOrNull(v.column) || typeof v.op !== "string" || !FILTER_OPS.has(v.op)) return null;
  if (!Array.isArray(v.values) || !v.values.every((x) => typeof x === "string")) return null;
  return { column: v.column, op: v.op as FilterOp, values: [...(v.values as string[])] };
}

/** A stored grid view, or null when any part of it is not one this version can show. */
function parseView(v: unknown): SessionGridView | null {
  if (!isObj(v) || !isInt(v.page, 0) || !Array.isArray(v.filters)) return null;
  let sort: [string, SortDir] | null = null;
  if (v.sort !== null) {
    const s = v.sort;
    if (!Array.isArray(s) || s.length !== 2 || typeof s[0] !== "string" || (s[1] !== "asc" && s[1] !== "desc")) {
      return null;
    }
    sort = [s[0], s[1]];
  }
  const filters: Filter[] = [];
  for (const f of v.filters) {
    const filter = parseFilter(f);
    if (!filter) return null;
    filters.push(filter);
  }
  if (v.combine !== undefined && v.combine !== "and" && v.combine !== "or") return null;
  const { min, max } = SETTINGS_BOUNDS.pageSize;
  if (v.pageSize !== undefined && !isInt(v.pageSize, min, max)) return null;
  if (v.limit !== undefined && !isInt(v.limit, LIMIT_MIN, LIMIT_MAX)) return null;
  if (v.startOffset !== undefined && !isInt(v.startOffset, 0)) return null;
  return {
    page: v.page,
    sort,
    filters,
    ...(v.combine === "or" ? { combine: "or" as const } : {}),
    ...(v.pageSize !== undefined ? { pageSize: v.pageSize as number } : {}),
    ...(v.limit !== undefined ? { limit: v.limit as number } : {}),
    ...(v.startOffset ? { startOffset: v.startOffset as number } : {}),
  };
}

/** A stored foreign key trail (or steps ahead), or null when one of its steps cannot be read. */
function parseTrail(v: unknown): SessionTrailEntry[] | null {
  if (!Array.isArray(v)) return null;
  const trail: SessionTrailEntry[] = [];
  for (const e of v) {
    const object = isObj(e) ? parseObject(e.object) : null;
    const view = isObj(e) ? parseView(e.view) : null;
    if (!object || !view) return null;
    trail.push({ object, view });
  }
  return trail;
}

/** A stored collection query, or null when it is not one this version can send (the tab comes back without it). */
function parseDocumentQuery(v: unknown): DocumentQuery | null {
  if (!isObj(v)) return null;
  const q: Record<string, unknown> = {};
  for (const k of DOCUMENT_TEXTS) q[k] = v[k] ?? "";
  for (const k of DOCUMENT_NUMBERS) q[k] = v[k] ?? null;
  return storableQuery(q as unknown as DocumentQuery);
}

function parseTab(v: unknown): SessionTab | null {
  if (!isObj(v)) return null;
  if (v.kind === "table") {
    const object = parseObject(v.object);
    if (!object) return null;
    if (typeof v.preview !== "boolean") return null;
    if (v.title !== undefined && typeof v.title !== "string") return null;
    const view = v.view === undefined ? null : parseView(v.view);
    const trail = v.trail === undefined ? null : parseTrail(v.trail);
    const ahead = v.ahead === undefined ? null : parseTrail(v.ahead);
    const documentQuery = v.documentQuery === undefined ? null : parseDocumentQuery(v.documentQuery);
    const documentView = v.documentView === "json" || v.documentView === "tree" ? v.documentView : null;
    return {
      kind: "table",
      object,
      preview: v.preview,
      ...(typeof v.title === "string" ? { title: v.title } : {}),
      ...(view ? { view } : {}),
      ...(trail && trail.length > 0 ? { trail } : {}),
      ...(ahead && ahead.length > 0 ? { ahead } : {}),
      ...(documentQuery ? { documentQuery } : {}),
      ...(documentView ? { documentView } : {}),
    };
  }
  if (v.kind === "query") {
    if (typeof v.title !== "string" || typeof v.sql !== "string") return null;
    const optional = (x: unknown) => x === undefined || typeof x === "string";
    if (!optional(v.savedName) || !optional(v.database)) return null;
    return {
      kind: "query",
      title: v.title,
      sql: v.sql,
      ...(typeof v.savedName === "string" ? { savedName: v.savedName } : {}),
      ...(typeof v.database === "string" ? { database: v.database } : {}),
      ...(isRowLimit(v.autoLimit) ? { autoLimit: v.autoLimit } : {}),
    };
  }
  if (v.kind === "board") {
    // Required, a string or null. A string that cannot be an id (empty, too long) names no
    // board: the tab comes back and shows another one.
    if (!isStrOrNull(v.boardId)) return null;
    return { kind: "board", boardId: isBoardId(v.boardId) ? v.boardId : null };
  }
  if (v.kind === "diagram") {
    if (typeof v.schema !== "string" || v.schema === "") return null;
    if (v.title !== undefined && typeof v.title !== "string") return null;
    // A blank title is no title: the tab is named after its schema again.
    const title = typeof v.title === "string" && v.title.trim() !== "" ? v.title : null;
    return { kind: "diagram", schema: v.schema, ...(title !== null ? { title } : {}) };
  }
  return null;
}

/**
 * A stored split (its indices into the stored tabs), or null when absent or not one this
 * version can show: the workspace then comes back in one pane, the document stays valid.
 * An out-of-range index of the other pane's active tab is clamped, like the active one
 * (`normalizeSplit` repairs a tab of the wrong pane at restore).
 */
function parseSplit(v: unknown, tabCount: number): SessionSplit | null {
  if (!isObj(v)) return null;
  const { direction, ratio, focusedPane } = v;
  if (direction !== "right" && direction !== "down") return null;
  if (typeof ratio !== "number" || !(ratio >= 0 && ratio <= 1)) return null;
  if (focusedPane !== 0 && focusedPane !== 1) return null;
  const other = clampIndex(v.otherActiveTabIndex, tabCount);
  if (other === undefined) return null;
  return { direction, ratio, focusedPane, otherActiveTabIndex: other };
}

function parseWorkspace(v: unknown): SessionWorkspace | null {
  if (!isObj(v) || typeof v.connectionId !== "string") return null;
  if (!isStrOrNull(v.currentSchema) || !isStrOrNull(v.database) || !Array.isArray(v.tabs)) return null;
  const active = clampIndex(v.activeTabIndex, v.tabs.length);
  if (active === undefined) return null;
  const split = parseSplit(v.split, v.tabs.length);
  const tabs: SessionTab[] = [];
  let activeTabIndex: number | null = null;
  let otherActiveTabIndex: number | null = null;
  let board = false;
  /** ER diagrams: the place in `tabs` of each schema's diagram tab (one per schema). */
  const diagrams = new Map<string, number>();
  for (const [i, t] of v.tabs.entries()) {
    if (isObj(t) && typeof t.kind === "string" && !KNOWN_TAB_KINDS.includes(t.kind)) continue;
    const tab = parseTab(t);
    if (!tab) return null;
    // One Metrics Board tab per workspace (one board session): a second one is skipped.
    if (tab.kind === "board") {
      if (board) continue;
      board = true;
    }
    // ER diagrams: a second tab of a schema (a hand-edited document) is skipped, and stands
    // for the first where it was the active one.
    const first = tab.kind === "diagram" ? diagrams.get(tab.schema) : undefined;
    if (first !== undefined) {
      if (i === active) activeTabIndex = first;
      if (i === split?.otherActiveTabIndex) otherActiveTabIndex = first;
      continue;
    }
    if (tab.kind === "diagram") diagrams.set(tab.schema, tabs.length);
    if (i === active) activeTabIndex = tabs.length;
    if (i === split?.otherActiveTabIndex) otherActiveTabIndex = tabs.length;
    // Any other `pane`, or one without a split, is dropped: the tab is in the first pane.
    tabs.push(split && isObj(t) && t.pane === 1 ? { ...tab, pane: 1 } : tab);
  }
  return {
    connectionId: v.connectionId,
    currentSchema: v.currentSchema,
    database: v.database,
    activeTabIndex,
    tabs,
    ...(split ? { split: { ...split, otherActiveTabIndex } } : {}),
  };
}

/** The snapshot in `json`, or null for invalid JSON, an unknown version or a bad shape. */
export function parseSnapshot(json: string): SessionSnapshot | null {
  let v: unknown;
  try {
    v = JSON.parse(json);
  } catch {
    return null;
  }
  if (!isObj(v) || v.version !== 1 || !Array.isArray(v.workspaces)) return null;
  const workspaces: SessionWorkspace[] = [];
  for (const w of v.workspaces) {
    const ws = parseWorkspace(w);
    if (!ws) return null;
    workspaces.push(ws);
  }
  const active = clampIndex(v.activeWorkspaceIndex, workspaces.length);
  if (active === undefined) return null;
  return { version: 1, activeWorkspaceIndex: active, workspaces };
}

/** No dialect for a document (MongoDB) or key-value (Redis) connection. */
const dialectOf = (kind: DriverKind): Dialect | null =>
  kind === "mongoDb" || kind === "redis" ? null : kind === "mariaDb" ? "mySql" : kind;

/** The grid view a stored one stands for (a fresh copy). */
const gridView = (v: SessionGridView): GridView => ({
  page: v.page,
  sort: v.sort,
  filters: v.filters,
  ...(v.combine ? { combine: v.combine } : {}),
  ...(v.pageSize !== undefined ? { pageSize: v.pageSize } : {}),
  ...(v.limit !== undefined ? { limit: v.limit } : {}),
  ...(v.startOffset !== undefined ? { startOffset: v.startOffset } : {}),
});

/** What restored tabs keep in other stores, by their new tab id. */
interface RestoredTabState {
  grids: Map<string, { view: GridView; trail: TrailEntry[]; ahead: TrailEntry[] }>;
  autoLimit: Map<string, number | null>;
  documentQueries: Map<string, DocumentQuery>;
  documentViews: Map<string, DocView>;
}

/** Disconnected workspaces for `snap`; connections deleted since are dropped. */
function restoredWorkspaces(
  snap: SessionSnapshot,
): { workspaces: Workspace[]; activeId: string | null } & RestoredTabState {
  const items = useConnections.getState().items;
  let activeId: string | null = null;
  const workspaces: Workspace[] = [];
  const grids: RestoredTabState["grids"] = new Map();
  const autoLimit: RestoredTabState["autoLimit"] = new Map();
  const documentQueries: RestoredTabState["documentQueries"] = new Map();
  const documentViews: RestoredTabState["documentViews"] = new Map();
  snap.workspaces.forEach((sw, i) => {
    const cfg = items.find((c) => c.id === sw.connectionId);
    if (!cfg) return;
    const built = sw.tabs.map((t): Tab => {
      const id = crypto.randomUUID();
      if (t.kind === "table") {
        if (t.view || t.trail || t.ahead) {
          const steps = (list: SessionTrailEntry[] | undefined) =>
            (list ?? []).map((e): TrailEntry => ({ object: e.object, view: gridView(e.view) }));
          grids.set(id, {
            view: t.view ? gridView(t.view) : { page: 0, sort: null, filters: [] },
            trail: steps(t.trail),
            ahead: steps(t.ahead),
          });
        }
        if (t.documentQuery) documentQueries.set(id, t.documentQuery);
        if (t.documentView) documentViews.set(id, t.documentView);
        return {
          id,
          kind: "table",
          object: t.object,
          title: t.title?.trim() ? t.title : t.object.name,
          preview: t.preview,
        };
      }
      // A new id, like every restored tab: no run state of an earlier tab is ever its own.
      if (t.kind === "board") return { id, kind: "board", title: strings.boards.tabTitle, boardId: t.boardId };
      if (t.kind === "diagram") {
        return { id, kind: "diagram", title: t.title ?? strings.diagram.tab.title(t.schema), schema: t.schema };
      }
      if (t.autoLimit !== undefined) autoLimit.set(id, t.autoLimit);
      return {
        id,
        kind: "query",
        title: t.title,
        sql: t.sql,
        sqlSessionId: null,
        ...(t.savedName
          ? {
              savedName: t.savedName,
              // Unknown until the file is read (`hydrateSavedLinks`): no "modified" dot yet.
              savedSql: undefined,
            }
          : {}),
        ...(t.database ? { database: t.database } : {}),
      };
    });
    const split = sw.split;
    // Same tab ids: what other stores keep for them (RestoredTabState) still applies.
    const tabs = split ? built.map((t, i): Tab => (sw.tabs[i].pane === 1 ? { ...t, pane: 1 } : t)) : built;
    const active = sw.activeTabIndex === null ? null : tabs[sw.activeTabIndex];
    const other = split && split.otherActiveTabIndex !== null ? tabs[split.otherActiveTabIndex] : null;
    /** Each pane's active tab leads its mru (once, even when a corrupt document names it twice). */
    const first = [...new Set([active, other])].filter((t): t is Tab => !!t);
    const ws: Workspace = {
      id: `${RESTORED_ID_PREFIX}${crypto.randomUUID()}`,
      connectionId: cfg.id,
      name: cfg.name,
      color: cfg.color,
      envTag: cfg.envTag,
      dialect: dialectOf(cfg.kind),
      kind: cfg.kind,
      status: "disconnected",
      database: sw.database,
      // Until it connects, only the saved schema is known (the sidebar is not shown).
      schemas: sw.currentSchema === null ? [] : [sw.currentSchema],
      currentSchema: sw.currentSchema,
      tabs,
      activeTabId: active?.id ?? null,
      mru: [...first, ...tabs.filter((t) => !first.includes(t))].map((t) => t.id),
      ...(split
        ? {
            split: {
              direction: split.direction,
              ratio: split.ratio,
              focused: split.focusedPane,
              otherActiveTabId: other?.id ?? null,
            },
          }
        : {}),
    };
    if (i === snap.activeWorkspaceIndex) activeId = ws.id;
    // A split with an empty pane, or active tabs outside their pane, is repaired here.
    workspaces.push(normalizeSplit(ws));
  });
  return { workspaces, activeId, grids, autoLimit, documentQueries, documentViews };
}

/**
 * Adds the restored workspaces with what their tabs keep in other stores. The grid views go
 * in first: a view set on a tab already shown would count as the user's first change and
 * pin a preview tab (Plan 4, ruling R1). Tabs of a workspace that was not added (its
 * connection was opened meanwhile) leave nothing behind.
 */
function applyRestored(r: ReturnType<typeof restoredWorkspaces>) {
  const grid = useGridViews.getState();
  for (const [id, g] of r.grids) grid.setNavigation(id, g.view, g.trail, g.ahead);
  useWorkspaces.getState().restoreWorkspaces(r.workspaces, r.activeId);
  const open = new Set(useWorkspaces.getState().workspaces.flatMap((w) => w.tabs.map((t) => t.id)));
  for (const id of r.grids.keys()) if (!open.has(id)) useGridViews.getState().dropView(id);
  const overrides = [...r.autoLimit].filter(([id]) => open.has(id));
  if (overrides.length > 0) {
    useAutoLimit.setState((s) => ({ override: { ...s.override, ...Object.fromEntries(overrides) } }));
  }
  // Collection tabs (MongoDB): the query each one shows and runs once connected.
  for (const [id, query] of r.documentQueries) if (open.has(id)) useDocumentTabs.getState().restore(id, query);
  for (const [id, view] of r.documentViews) if (open.has(id)) useDocumentTabs.getState().setDocView(id, view);
}

/**
 * Restored tabs linked to a saved query: reads each file (no connection needed) so the
 * "modified" dot compares with what is on disk. A file deleted meanwhile unlinks the
 * tab (its text stays); another failure leaves the state unknown (no dot).
 */
async function hydrateSavedLinks(): Promise<void> {
  const jobs: Promise<void>[] = [];
  for (const w of useWorkspaces.getState().workspaces) {
    for (const t of w.tabs) {
      if (t.kind !== "query" || !t.savedName || t.savedSql !== undefined) continue;
      const { id: tabId, savedName: name } = t;
      const connectionId = w.connectionId;
      const apply = (patch: { savedName?: string | null; savedSql: string | null }) => {
        // The workspace id changes when it connects: find the tab by its own id.
        const st = useWorkspaces.getState();
        const ws = st.workspaces.find((x) => x.tabs.some((y) => y.id === tabId));
        const cur = ws?.tabs.find((y) => y.id === tabId);
        if (ws && cur?.kind === "query" && cur.savedName === name) st.updateTab(ws.id, tabId, patch);
      };
      jobs.push(
        (async () => {
          try {
            const sql = await ipc.savedQueryRead(connectionId, name);
            if (typeof sql === "string") apply({ savedSql: sql });
          } catch (e) {
            if (toAppError(e).kind === "notFound") apply({ savedName: null, savedSql: null });
          }
        })(),
      );
    }
  }
  await Promise.all(jobs);
}

/** False until the initial restore is over: nothing is saved before. */
let ready = false;
/** JSON of the last snapshot saved, or read at restore: an equal one is not rewritten. */
let lastJson: string | null = null;
/** Schedules a save (the running autosave's debounce); null while none runs. */
let scheduleSave: (() => void) | null = null;

/**
 * "Reload without session" (#700, #735): this window started without the saved session, so it
 * writes no session at all (no autosave, no close flush, no write on unmount or unload): the
 * skipped one stays on disk as it is, for the other windows and the next start, which restore it.
 * The one stored session is shared by every window, so writing this window's tabs would replace
 * it. `saveThisWindowSession` is the user's knowing choice to replace it after all.
 */
export const useSessionSkipped = create<{ skipped: boolean }>(() => ({ skipped: false }));

/** Writes the session now (the running autosave's flush); null while none runs. */
let flushNow: (() => Promise<boolean>) | null = null;

/**
 * Pushes the pending editor text into the store and writes the session now, waiting for the
 * write: what a window close does before it confirms, and what the update install does before
 * the app restarts. False when the write failed (true when there was nothing to write, or in a
 * window started without the session, which writes none).
 */
export async function flushSession(): Promise<boolean> {
  if (flushNow) return flushNow();
  flushPending();
  return true;
}

/** The user chose to save this window's tabs in place of the skipped session. */
export function saveThisWindowSession(): void {
  if (!useSessionSkipped.getState().skipped) return;
  useSessionSkipped.setState({ skipped: false });
  lastJson = null;
  scheduleSave?.();
}

/** The live sources of the snapshot. */
function liveSources(): SnapshotSources {
  const grid = useGridViews.getState();
  return {
    views: grid.views,
    trails: grid.trails,
    ahead: grid.ahead,
    autoLimit: useAutoLimit.getState().override,
    documentQueries: useDocumentTabs.getState().queries,
    documentViews: useDocumentTabs.getState().docViews,
    connectionIds: new Set(useConnections.getState().items.map((c) => c.id)),
  };
}

const currentJson = () => JSON.stringify(snapshot(useWorkspaces.getState(), liveSources()));

/**
 * At startup, after the connections are loaded: reads the stored session and recreates
 * its workspaces, disconnected, with their tabs. Never connects anything. An unreadable
 * session starts empty and is left on disk as is until the user changes something. A
 * change the user made while it loaded (a connection opened) is saved once it is over.
 */
export async function restoreSession(): Promise<void> {
  ready = false;
  const before = currentJson();
  let changed = false;
  try {
    let text: string | null = null;
    // "Reload without the session": start empty, and write nothing while this page lives, so
    // the saved session stays on disk untouched (`useSessionSkipped`).
    const skip = takeSessionSkip();
    useSessionSkipped.setState({ skipped: skip });
    try {
      if (!skip) text = await ipc.sessionLoad();
    } catch {
      // Unreadable: start empty.
    }
    changed = currentJson() !== before;
    const snap = text === null ? null : parseSnapshot(text);
    if (snap) applyRestored(restoredWorkspaces(snap));
  } finally {
    // The restored state is the baseline: only a later change is written, or one made
    // during the load (it is the user's, not part of what was restored).
    lastJson = changed ? null : currentJson();
    ready = true;
    if (changed) scheduleSave?.();
  }
  void hydrateSavedLinks();
}

/**
 * What closing this window would lose or interrupt (`WindowCloseRequest` without the flags the
 * close flow adds): every tab of every workspace of this page (both panes of a split: the tabs
 * are one list), whose pending row and structure changes are counted, a running or lost commit
 * even when nothing else is pending (a commit is never cancelled silently), the query tabs
 * whose query (or console batch, on a key-value workspace) is still running, and the imports
 * and exports in flight of those workspaces.
 */
export function windowCloseTotals(): Omit<WindowCloseRequest, "quitting" | "systemRequest" | "saveFailed"> {
  const pending = usePendingChanges.getState();
  const runs = useQueryRuns.getState().runs;
  // A console (key-value workspace) is a query tab too: its running batch is interrupted alike.
  const consoles = useConsoleRuns.getState().tabs;
  const workspaces = useWorkspaces.getState().workspaces;
  let count = 0;
  let tabs = 0;
  let unsure = false;
  let queries = 0;
  const tables: string[] = [];
  for (const w of workspaces) {
    for (const t of w.tabs) {
      if (t.kind === "query") {
        if (runs[t.id]?.running === true || consoles[t.id]?.running === true) queries += 1;
        continue;
      }
      // Only table tabs hold changes; a tab of another kind (board, diagram, keys...) has no `object`.
      if (t.kind !== "table") continue;
      const n = pending.count(t.id);
      const uncertain = pending.committing[t.id] === true || pending.tabs[t.id]?.outcomeUnknown === true;
      if (n === 0 && !uncertain) continue;
      count += n;
      if (n > 0) {
        tabs += 1;
        tables.push(tableLabel(t.object));
      }
      if (uncertain) unsure = true;
    }
  }
  // Transfers live in this page's store: they are this window's.
  const transfers = useTransfers.getState().transfers.filter((t) => t.status === "running").length;
  return { count, tabs, unsure, tables, queries, transfers };
}

/**
 * Saves the session 1 s after the last change of the stores it holds (workspaces, grid
 * views and trails, Auto LIMIT overrides, the saved connections), and at once when the
 * window is about to close: the backend holds the close back and sends an event
 * (`beforeunload` does not reliably run in the webview). With pending grid changes the
 * user is asked first (`useWindowClose`, shown by `CloseConfirm`; the backend holds the close
 * meanwhile): Cancel keeps the window, Discard goes on. Then the pending editor text is pushed into the
 * store, the session is written and awaited, and the close is confirmed, whatever the
 * outcome of the write. `beforeunload` stays as a harmless extra (browser mode), and also
 * retries a failed write. Nothing is saved before `restoreSession` finished, nor when the
 * snapshot equals the last one saved or restored (a status or id change alone).
 * Returns the function that stops it.
 */
export function startSessionAutosave(): () => void {
  let timer: ReturnType<typeof setTimeout> | null = null;
  /** The write in flight, so a close waits for it too. */
  let inflight: Promise<void> | null = null;
  /** The last write failed (cleared by the next one that works). */
  let writeFailed = false;

  const save = (): Promise<void> => {
    if (timer) clearTimeout(timer);
    timer = null;
    // Not before the restore, nor in a window started without the session (#735).
    if (!ready || useSessionSkipped.getState().skipped) return Promise.resolve();
    const json = currentJson();
    if (json === lastJson) return Promise.resolve();
    lastJson = json;
    const write = ipc
      .sessionSave(json)
      .then(() => {
        writeFailed = false;
      })
      .catch(() => {
        // Too large or not writable: try again on the next change (or beforeunload).
        writeFailed = true;
        if (lastJson === json) lastJson = null;
      })
      .finally(() => {
        if (inflight === write) inflight = null;
      });
    inflight = write;
    return write;
  };

  const schedule = () => {
    if (timer) clearTimeout(timer);
    timer = setTimeout(save, SESSION_SAVE_DELAY_MS);
  };
  scheduleSave = schedule;

  /** `flushSession`: the editor text into the store, then the write, awaited; false if it failed. */
  const flushAll = async (): Promise<boolean> => {
    flushPending();
    await save();
    if (inflight) await inflight;
    return !writeFailed;
  };
  flushNow = flushAll;

  const unsubscribers = [
    useWorkspaces.subscribe((s, prev) => {
      if (!ready) return;
      if (s.workspaces === prev.workspaces && s.activeWorkspaceId === prev.activeWorkspaceId) return;
      schedule();
    }),
    // Not the column layouts kept in the same store: they are not part of the session.
    useGridViews.subscribe((s, prev) => {
      if (ready && (s.views !== prev.views || s.trails !== prev.trails || s.ahead !== prev.ahead)) schedule();
    }),
    useAutoLimit.subscribe((s, prev) => {
      if (ready && s.override !== prev.override) schedule();
    }),
    // The queries collection tabs ran (not their pages: they are never stored).
    useDocumentTabs.subscribe((s, prev) => {
      if (ready && (s.queries !== prev.queries || s.docViews !== prev.docViews)) schedule();
    }),
    // A deleted connection's workspace leaves the session (its tab text with it).
    useConnections.subscribe((s, prev) => {
      if (ready && s.items !== prev.items) schedule();
    }),
  ];

  const onUnload = () => {
    void save();
  };
  window.addEventListener("beforeunload", onUnload);

  /** The user chose "Discard": a later close request does not ask again. */
  let discarded = false;
  /**
   * Holds the close and asks when the window has something at stake (`windowCloseTotals`).
   * The hold is the first asynchronous thing done, so the backend's fallback never closes
   * under the question. `close` goes on as usual, `quit` goes on after the user agreed (the
   * backend's fallback no longer runs), `unheld` saves what it can without confirming (no
   * close is pending, or the backend is closing on its own), `stay` keeps the window. A close
   * request while the question shows only holds the close again.
   */
  const mayClose = async (request: FlushRequest): Promise<"close" | "quit" | "unheld" | "stay"> => {
    const store = useWindowClose.getState();
    if (store.request) {
      // A question is open: hold again, open nothing and confirm nothing. A quit that arrives
      // meanwhile turns the question into the quit one.
      if (request.quitting && (!store.request.quitting || (request.systemRequest && !store.request.systemRequest))) {
        useWindowClose.setState({
          request: { ...store.request, quitting: true, systemRequest: request.systemRequest === true },
        });
      }
      try {
        await ipc.windowCloseHold();
      } catch {
        // Nothing to do: the answer decides.
      }
      return "stay";
    }
    let totals: ReturnType<typeof windowCloseTotals> | null = null;
    try {
      totals = windowCloseTotals();
    } catch {
      // What is pending cannot be read: ask anyway, saying so (never close without a word).
    }
    const atStake = totals === null || totals.count > 0 || totals.unsure || totals.queries > 0 || totals.transfers > 0;
    if (discarded || !atStake) return "close";
    let held = false;
    try {
      held = await ipc.windowCloseHold();
    } catch {
      // Not held: the backend closes after its fallback delay, save what can be saved.
    }
    if (!held) return "unheld";
    const asked = totals ?? { count: 0, tabs: 0, unsure: true, tables: [], queries: 0, transfers: 0, unchecked: true };
    const discard = await useWindowClose.getState().ask({
      ...asked,
      quitting: request.quitting,
      systemRequest: request.systemRequest === true,
      saveFailed: false,
    });
    if (discard) {
      discarded = true;
      return "quit";
    }
    try {
      await ipc.windowCloseCancelled();
    } catch {
      // The window stays either way; the next close asks again.
    }
    return "stay";
  };

  let stopped = false;
  const onFlush = async (request: FlushRequest) => {
    let decision: Awaited<ReturnType<typeof mayClose>>;
    try {
      decision = await mayClose(request);
    } catch {
      // Never close by accident of an error: the close stays as the backend has it.
      return;
    }
    if (decision === "stay") return;
    let failed = false;
    const flush = (async () => {
      failed = !(await flushAll());
    })().catch(() => {
      // Closing matters more than the save.
      failed = true;
    });
    // The close is held: no fallback closes the window if the write hangs, so stop waiting.
    if (decision === "quit") await Promise.race([flush, new Promise((r) => setTimeout(r, QUIT_SAVE_TIMEOUT_MS))]);
    else await flush;
    if (decision === "unheld") return;
    if (decision === "quit" && failed) {
      // The user chose with a question open, so tell them the session did not get written and
      // let them still choose: Cancel keeps the window (the next change saves it again).
      let totals: ReturnType<typeof windowCloseTotals> | null = null;
      try {
        totals = windowCloseTotals();
      } catch {
        // Told as unchecked below.
      }
      const again = await useWindowClose.getState().ask({
        ...(totals ?? { count: 0, tabs: 0, unsure: true, tables: [], queries: 0, transfers: 0, unchecked: true }),
        quitting: request.quitting,
        systemRequest: request.systemRequest === true,
        saveFailed: true,
      });
      if (!again) {
        discarded = false;
        try {
          await ipc.windowCloseCancelled();
        } catch {
          // The window stays either way.
        }
        return;
      }
    }
    try {
      await ipc.windowCloseConfirmed();
    } catch {
      // The backend closes on its own after its fallback delay; if the window is still here,
      // its next close asks again.
      discarded = false;
    }
  };
  let unlisten: (() => void) | null = null;
  void onFlushRequested((request) => void onFlush(request)).then((fn) => {
    if (stopped) fn();
    else unlisten = fn;
  });

  return () => {
    stopped = true;
    unlisten?.();
    for (const unsubscribe of unsubscribers) unsubscribe();
    if (scheduleSave === schedule) scheduleSave = null;
    if (flushNow === flushAll) flushNow = null;
    window.removeEventListener("beforeunload", onUnload);
    // A change planned for the next second is written now, not dropped: the tree may be
    // unmounting because the window crashed (RootErrorBoundary), and nothing else saves it.
    if (timer) void save();
    timer = null;
  };
}
