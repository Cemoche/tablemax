import { create } from "zustand";
import { matchesOriginal } from "../features/grid/editing";
import {
  EMPTY_DRAFT,
  type StructureDraft,
  type StructureEntry,
  draftCount,
  draftEntries,
  isStructureEntryId,
  revertEntry,
} from "../features/structure/draft";
import { shownName } from "../features/structure/shownText";
import {
  isConfirmationRequired,
  isDatabaseStructureChanged,
  isServerChanged,
  isServerRestarted,
  isStructureChanged,
  isTableNotIdentified,
  isTableReplaced,
  parseConfirmationIndices,
  toAppError,
} from "../lib/errors";
import * as ipc from "../lib/ipc";
import { dict, hasKey } from "../lib/records";
import { strings } from "../lib/strings";
import type {
  AlterOp,
  AppError,
  CellValue,
  EditValue,
  ObjectRef,
  RowChange,
  RowKey,
  StructurePreview,
} from "../lib/types";

export interface PendingEdit {
  key: RowKey;
  /** Columns changed, in the order they were first changed (null prototype). */
  set: Record<string, EditValue>;
  /** The row as loaded. */
  original: CellValue[];
}

export interface PendingInsert {
  tempId: string;
  /**
   * Columns given a value; the others get their default (omitted from the INSERT).
   * Null prototype: a column may be named `__proto__` or `constructor`.
   */
  values: Record<string, EditValue>;
}

export interface PendingTab {
  edits: Record<string, PendingEdit>;
  inserts: PendingInsert[];
  deletes: Record<string, RowKey>;
  /** Apply failure per change id (see changeList), until that change is touched. */
  errors: Record<string, string>;
  /** Apply failure not tied to one change (the commit itself, a cancel). */
  error: string | null;
  /** A commit refused before anything was attempted (another tab commits, another table). */
  refusal: string | null;
  /**
   * The last commit lost its connection: some or all changes may have been written. The
   * changes stay, but no commit is sent until a page loaded after it (a reload) settles.
   */
  outcomeUnknown: boolean;
  /**
   * The `error` of a structure commit that was applied in part (some statements stayed, the
   * draft was discarded): while `error` is still that message, nobody may say that nothing
   * was written. Read it through `partlyApplied`.
   */
  partialError?: string;
  /**
   * The table the changes belong to: set by the first change, null when nothing is
   * pending. Changes and commits for another table are refused (a table tab can show
   * another table after a foreign key jump).
   */
  object: ObjectRef | null;
  /**
   * The identity of `object` read with the page the first change was made on
   * (`noteTableIdentity`), sent with the commit: the backend writes nothing when the table is
   * no longer that one (#791). Absent or null: none known.
   */
  identity?: string | null;
  /**
   * The last commit was refused because the table is not the one the tab read (#791): the
   * table's metadata is read again at once, and discarding the changes reloads the page.
   */
  replaced?: boolean;
  /**
   * Pending structure changes of `object` (absent: none). A tab holds row changes or
   * structure changes, never both (spec D3); the errors, refusal and outcome above serve
   * both. Read it through `structureDraft`.
   */
  structure?: StructureDraft;
}

export interface ChangeEntry {
  /** `update:<rowKeyId>`, `insert:<tempId>` or `delete:<rowKeyId>`. */
  id: string;
  change: RowChange;
}

/**
 * A commit a protected connection refused until confirmed (nothing was written). Run
 * resends exactly `list` (Ruling R10: the confirmation is not bound to the content).
 */
export interface RowsConfirm {
  /** Absent for row changes. */
  kind?: "rows";
  workspaceId: string;
  object: ObjectRef;
  /** The changes as they were sent and previewed. */
  list: ChangeEntry[];
  /** One SQL text per change of `list` (a fresh changes_preview of it). */
  statements: string[];
  /** Indices (into `list`) the backend wants confirmed. */
  flagged: number[];
}

/**
 * A structure commit waiting for its confirmation: Run resends exactly `entries`, with the
 * preview kept here (the object `structure_preview` answered, never rebuilt) as what was
 * approved: the backend runs nothing when the preview of the table as it is then differs in
 * any field. The confirmation shows the notes with the statements: a warning is part of
 * what is approved.
 */
export interface StructureConfirm {
  kind: "structure";
  workspaceId: string;
  object: ObjectRef;
  entries: StructureEntry[];
  /**
   * The plan of the whole commit (a fresh structure_preview of `entries`, as received): the
   * question shows its statements and its notes, and Run passes it back whole.
   */
  preview: StructurePreview;
  /** `preview.statements` (the same array). */
  statements: string[];
  /** Every statement: each one is a write. */
  flagged: number[];
}

export type CommitConfirm = RowsConfirm | StructureConfirm;

/** A structure commit that was applied, for what follows it (retarget a rename, reload). */
export interface StructureCommit {
  /** Grows with every structure commit (of any tab). */
  seq: number;
  workspaceId: string;
  object: ObjectRef;
  ops: AlterOp[];
}

/** The key of `revisions`: a table of a workspace. */
export const tableKey = (wsId: string, o: ObjectRef) => JSON.stringify([wsId, o.schema, o.name]);

/**
 * The backend's plan (`structure_preview`) of a tab's structure draft, as the changes panel
 * shows it: the SQL the user reads before a commit. A commit goes out only with the review
 * of the draft as it is now, and sends it back whole (statements, notes, transactional) so
 * that the backend refuses to run anything else (spec §5: no statement runs that was not
 * shown; nor one whose notes changed since).
 */
export interface StructureReview {
  /** `tableKey` of the table it was planned for. */
  table: string;
  /** `structureSignature` of the changes it was planned from. */
  signature: string;
  /**
   * The `structure_preview` answer itself, as received (frozen, never copied or rebuilt):
   * what is shown, and what a commit passes back as `approved`.
   */
  preview: StructurePreview;
}

/** What tells two lists of structure changes apart: their ids and operations, in order. */
export const structureSignature = (entries: StructureEntry[]) => JSON.stringify(entries.map((e) => [e.id, e.op]));

/** Where a tab is, as the workspaces store knows it. */
export interface TabPlace {
  workspaceId: string;
  /** The tab's title, to name it in a message. */
  title: string;
  /** Its pane in a split workspace (0 without a split). */
  pane: number;
  /** The database a table tab was opened on (null: none known), sent with its commits (#725). */
  database: string | null;
  /** The target (`WorkspaceInfo.target`) a table tab was opened on (null: none known), sent with its commits (#768). */
  target: string | null;
  /**
   * Why the tab takes no edit and no commit now (its workspace switches database, or it shows
   * another database or server than the workspace: `tabDatabaseLock`), else null.
   */
  lock: string | null;
}

/**
 * The identity of the table each table tab shows, read with the page on screen
 * (`ResultSet.tableIdentity`, `noteTableIdentity`, #791): the first change of the tab binds it.
 */
const shownTables = new Map<string, { object: ObjectRef; identity: string | null }>();

/**
 * Records which table (`identity`, read with the page) the rows `tabId` shows for `object`
 * belong to; null: none known. The first change made in the tab binds it, and its commit
 * sends it (#791).
 */
export function noteTableIdentity(tabId: string, object: ObjectRef, identity: string | null): void {
  shownTables.set(tabId, { object, identity });
}

/**
 * The identity noted for `tabId` when it is for `object`, else null: what the first change
 * made in the tab now would bind.
 */
export function shownTableIdentity(tabId: string, object: ObjectRef | null): string | null {
  const shown = shownTables.get(tabId);
  return object && shown && sameObject(shown.object, object) ? shown.identity : null;
}

/**
 * Where a tab is, asked of the workspaces store (which imports this one and registers itself
 * here). Unknown (`undefined`, also before it registered): read as "the same workspace", the
 * strict side of every check that uses it; null: a tab of no workspace (closed).
 */
let placeOfTab: (tabId: string) => TabPlace | null | undefined = () => undefined;
export function setTabLookup(lookup: (tabId: string) => TabPlace | null | undefined): void {
  placeOfTab = lookup;
}
/**
 * The database a table tab's commits and previews name (#725): the one it was opened on; null
 * for a tab the workspaces store does not know (the backend then refuses it on a connection
 * that switches database).
 */
export const tabDatabase = (tabId: string): string | null => placeOfTab(tabId)?.database ?? null;
/** The target a table tab's commits and previews name (#768): the one it was opened on. */
export const tabTarget = (tabId: string): string | null => placeOfTab(tabId)?.target ?? null;
/** Why the tab takes no edit and no commit now (see `TabPlace.lock`), else null. */
const tabLock = (tabId: string): string | null => placeOfTab(tabId)?.lock ?? null;
const inWorkspace = (tabId: string, workspaceId: string) => {
  const place = placeOfTab(tabId);
  return place === undefined || (place !== null && place.workspaceId === workspaceId);
};

/**
 * `preview` when it has the shape of a `structure_preview` answer (nothing is repaired: an
 * answer of another shape is no plan), frozen so that what is sent back is what was received.
 */
function receivedPreview(preview: StructurePreview): StructurePreview | null {
  const p = preview as Partial<StructurePreview> | null | undefined;
  if (typeof p !== "object" || p === null) return null;
  if (!Array.isArray(p.statements) || !p.statements.every((x) => typeof x === "string")) return null;
  if (typeof p.transactional !== "boolean" || !Array.isArray(p.notes)) return null;
  for (const note of p.notes as unknown[]) {
    if (typeof note !== "object" || note === null || typeof (note as { kind?: unknown }).kind !== "string") return null;
    for (const value of Object.values(note)) if (Array.isArray(value)) Object.freeze(value);
    Object.freeze(note);
  }
  Object.freeze(p.statements);
  Object.freeze(p.notes);
  return Object.freeze(p) as StructurePreview;
}

/** A `structure_preview` answer of the right shape, as a review of `entries`; else null. */
function reviewOf(table: string, entries: StructureEntry[], preview: StructurePreview): StructureReview | null {
  const received = receivedPreview(preview);
  return received ? { table, signature: structureSignature(entries), preview: received } : null;
}

export const rowKeyId = (key: RowKey) => JSON.stringify(key);

const EMPTY: PendingTab = {
  edits: {},
  inserts: [],
  deletes: {},
  errors: {},
  error: null,
  refusal: null,
  outcomeUnknown: false,
  object: null,
};

/** Commit errors after which the outcome is unknown (COMMIT may have been sent). */
const UNKNOWN_OUTCOME = new Set(["connectionLost", "connection", "io"]);

const sameObject = (a: ObjectRef, b: ObjectRef) => a.schema === b.schema && a.name === b.name;

interface PendingState {
  tabs: Record<string, PendingTab>;
  /** A page/sort/filter change was refused while changes were pending (cleared with them). */
  blocked: Record<string, boolean>;
  /** A commit is running: the grid is locked and every mutation below is refused. */
  committing: Record<string, boolean>;
  /** The tab committing in each workspace (by workspace id): one at a time per workspace. */
  committingIn: Record<string, string>;
  /** A commit waiting for the user's confirmation: locked like `committing` meanwhile. */
  confirming: Record<string, CommitConfirm>;
  /**
   * A commit succeeded and the page shown predates it: locked like `committing` until a
   * page requested after the commit settles (pageSettled).
   */
  awaitingReload: Record<string, boolean>;
  /** Bumped when a commit ends with a page to reload (success, unknown outcome). */
  epoch: Record<string, number>;
  /**
   * Bumped by every successful commit, and by a Discard after an unknown outcome: the tab
   * reloads its page and count.
   */
  applied: Record<string, number>;
  /** The grid's cell editor is open (Mod+S waits until it is closed). */
  editorOpen: Record<string, boolean>;
  /**
   * A cancel of the tab's running commit that did not stop it (refused, or the commit still
   * ran at the backend's cancel deadline): what to tell the user, until that commit ends (#437).
   */
  cancelFailures: Record<string, string>;
  setEditorOpen: (tabId: string, open: boolean) => void;
  // The mutations return false (addInsert: null) while a commit runs, and those taking an
  // `object` also when the tab's changes belong to another table: nothing changes then.
  /** `original`/`columns` = the loaded row, to drop the edit when the value comes back. */
  setCell: (
    tabId: string,
    object: ObjectRef,
    key: RowKey,
    column: string,
    value: EditValue,
    original: CellValue[],
    columns: string[],
  ) => boolean;
  revertCell: (tabId: string, key: RowKey, column: string) => boolean;
  /** A new row (all defaults), or a duplicate when `values` is given; returns its temp id. */
  addInsert: (tabId: string, object: ObjectRef, values?: Readonly<Record<string, EditValue>>) => string | null;
  /** `default` removes the column from the insert. */
  setInsertCell: (tabId: string, tempId: string, column: string, value: EditValue) => boolean;
  removeInsert: (tabId: string, tempId: string) => boolean;
  /** Deleting drops the row's edits; deleting again restores the row (without them). */
  toggleDelete: (tabId: string, object: ObjectRef, key: RowKey) => boolean;
  revertChange: (tabId: string, changeId: string) => boolean;
  /**
   * Drops every change. After a commit with an unknown outcome the tab stays blocked
   * (`outcomeUnknown` and its message are kept) and its page is reloaded.
   */
  discard: (tabId: string) => boolean;
  /** The tab is gone: forget everything about it (allowed during a commit). */
  drop: (tabId: string) => void;
  /** Updates, then inserts, then deletes (the order the backend applies them). */
  changeList: (tabId: string) => ChangeEntry[];
  toChanges: (tabId: string) => RowChange[];
  /** Row and structure changes: what the close gates, the quit question and Commit count. */
  count: (tabId: string) => number;
  /**
   * True when no row change is pending; else flags the tab (strings.grid.commitOrDiscardFirst).
   * Structure changes leave paging, sorting and filtering free.
   */
  guardPending: (tabId: string) => boolean;
  /** guardPending, but a reload is also allowed after a commit with an unknown outcome. */
  guardReload: (tabId: string) => boolean;
  /** The tab's commit epoch: read when a page request starts, passed to pageSettled. */
  epochOf: (tabId: string) => number;
  /**
   * A page request started at `epoch` settled (`ok`: loaded). If it started after the last
   * commit ended it unlocks the tab, and a loaded page clears `outcomeUnknown`.
   */
  pageSettled: (tabId: string, epoch: number, ok: boolean) => void;
  /**
   * Asks the backend to cancel the tab's running commit (no-op when none runs). Never
   * rejects: a cancel that did not stop that commit goes to `cancelFailures`.
   */
  cancelCommit: (tabId: string, workspaceId: string) => Promise<void>;
  /**
   * Applies every change in one transaction (never two at once for a tab); refused (false,
   * tab error) when the changes belong to another table than `object`, or while the last
   * commit's outcome is unknown. Success: discard + `applied` bump + locked until the
   * reload lands, true. Failure: nothing is removed, the failing change (or the tab) gets
   * the message, false; a lost connection sets `outcomeUnknown` instead of claiming that
   * nothing was written. Refused too while another tab of the workspace commits. A
   * protected connection asking for confirmation fills `confirming` (false, no error).
   */
  commit: (tabId: string, workspaceId: string, object: ObjectRef) => Promise<boolean>;
  /**
   * Run in the confirmation: resends exactly the confirmed list, confirmed. Refused (the
   * confirmation closes, tab error) while another tab of the workspace commits.
   */
  confirmCommit: (tabId: string) => Promise<boolean>;
  /** Cancel in the confirmation: nothing is applied, the changes stay pending. */
  cancelConfirm: (tabId: string) => void;

  // ---- Structure drafts (plan 2026-12-08). `count` counts them; `discard`, `drop`,
  // `revertChange`, `commit`, `confirmCommit` and `cancelCommit` handle them too.
  /**
   * Bumped (by `tableKey`) when a table's structure may have changed: a structure commit
   * applied, partly applied or lost its connection. Its views reload their metadata.
   */
  revisions: Record<string, number>;
  /**
   * The last applied structure commit of each open tab. One that ends after its tab closed
   * is set then removed at once: subscribers see it, nothing stays.
   */
  structureCommits: Record<string, StructureCommit>;
  /**
   * The plan shown for each tab's structure draft (see `StructureReview`). Read it through
   * `structureReview`: an entry may be older than the draft.
   */
  structureReviews: Record<string, StructureReview>;
  /**
   * The plan the user is shown for the tab's draft as it is now, in the workspace
   * `workspaceId`, else null (not planned yet; the draft or the table changed since; planned
   * through another workspace id, before a reconnect). Stable: fine in a selector.
   */
  structureReview: (tabId: string, workspaceId: string) => StructureReview | null;
  /**
   * Records `preview`, the backend's plan of `entries` for `object`, as what the user is
   * shown. False (nothing kept) when `entries` are no longer the tab's draft, when the
   * draft belongs to another table, or when the answer has not the shape of a preview.
   */
  reviewStructure: (
    tabId: string,
    workspaceId: string,
    object: ObjectRef,
    entries: StructureEntry[],
    preview: StructurePreview,
  ) => boolean;
  /**
   * The table `from` was renamed `to` (a structure commit): the pending changes of the
   * tabs `tabIds`, which showed it, now belong to `to`. Their reviews are dropped.
   */
  retargetObject: (tabIds: string[], from: ObjectRef, to: ObjectRef) => void;
  /**
   * The tab's `error` is that of a structure commit applied in part: something was written,
   * and the draft is gone.
   */
  partlyApplied: (tabId: string) => boolean;
  /** Pending row changes only (`count` adds the structure changes). */
  rowCount: (tabId: string) => number;
  /** The tab's structure draft (EMPTY_DRAFT when none: stable, fine in a selector). */
  structureDraft: (tabId: string) => StructureDraft;
  /** The draft's changes in the order they are sent (a new array: not for a selector). */
  structureList: (tabId: string) => StructureEntry[];
  /**
   * Applies `fn` to the draft of `object`'s structure, clearing the errors of the `touched`
   * entry ids and the tab's error. Refused (false) while a commit runs, waits for its
   * confirmation or its reload, when the tab's changes belong to another table, or (with
   * `strings.structureEdit.store.rowChangesFirst`) while row changes are pending. Row
   * changes are refused the same way while a draft is pending (`structureChangesFirst`).
   */
  editStructure: (
    tabId: string,
    object: ObjectRef,
    touched: string[],
    fn: (d: StructureDraft) => StructureDraft,
  ) => boolean;
  /**
   * Before the tab shows another table (foreign key navigation): true when nothing at all
   * is pending, else flags the tab like `guardPending` (which only counts rows: paging,
   * sorting and filtering stay free with structure changes pending).
   */
  guardTableSwitch: (tabId: string) => boolean;
}

let insertSeq = 0;
let structureCommitSeq = 0;

/** `change 3: reason` (changes_apply / changes_preview refusing a change before running). */
const REFUSED = /^change (\d+): ([\s\S]*)$/;

/**
 * The change an `invalid` "change <i>: <reason>" refusal names (0-based index in the
 * list sent), else null.
 */
export function refusedChange(err: AppError): { index: number; reason: string } | null {
  const m = err.kind === "invalid" ? REFUSED.exec(err.message) : null;
  if (!m) return null;
  // An index no list can have (too many digits to be exact) names no change.
  const index = Number(m[1]);
  return Number.isSafeInteger(index) ? { index, reason: m[2] } : null;
}

/**
 * The entry of `list` a refusal names: null for an index outside the list, so the caller
 * never reads the list with an index it did not check.
 */
export function refusedEntry<T>(list: readonly T[], err: AppError): { entry: T; reason: string } | null {
  const refused = refusedChange(err);
  if (!refused || refused.index < 0 || refused.index >= list.length) return null;
  return { entry: list[refused.index], reason: refused.reason };
}

export const usePendingChanges = create<PendingState>((set, get) => {
  /** Commits started per tab: tells a commit from the next one of the same tab. */
  const commitRuns = new Map<string, number>();
  const tab = (tabId: string) => get().tabs[tabId] ?? EMPTY;
  const locked = (tabId: string) =>
    get().committing[tabId] === true ||
    get().awaitingReload[tabId] === true ||
    get().confirming[tabId] !== undefined;
  /** The tab's changes belong to `object` (or nothing is pending). */
  const sameTable = (tabId: string, object: ObjectRef) => {
    const bound = tab(tabId).object;
    return bound === null || sameObject(bound, object);
  };
  /**
   * Applies `fn` to the tab, clearing the error of `touched` changes and the tab error.
   * Refused (false) while a commit runs, or when `object` is given and the tab's changes
   * belong to another table; else `object` becomes the tab's table. An empty tab has none.
   */
  const update = (
    tabId: string,
    touched: string[],
    fn: (t: PendingTab) => PendingTab,
    object?: ObjectRef,
  ) => {
    if (locked(tabId) || (object && !sameTable(tabId, object))) return false;
    const lock = tabLock(tabId);
    if (lock !== null) return refuseEdit(tabId, lock);
    if (structureCount(tab(tabId)) > 0) return refuseEdit(tabId, strings.structureEdit.store.structureChangesFirst);
    // No row change is taken for a table whose structure is being committed in another tab:
    // it would be written for columns that may be renamed or gone once that commit ends.
    if (object && structureCommitElsewhere(tabId, object)) {
      return refuseEdit(tabId, strings.structureEdit.changes.structureCommitRunning);
    }
    set((s) => {
      const next = fn(s.tabs[tabId] ?? EMPTY);
      const errors = { ...next.errors };
      for (const id of touched) delete errors[id];
      const empty = changeCount(next) === 0;
      const bound = empty ? null : (next.object ?? object ?? null);
      // The first change binds the table as the page on screen showed it (#791).
      const identity = empty ? null : next.object ? (next.identity ?? null) : shownTableIdentity(tabId, bound);
      const tabs = { ...s.tabs, [tabId]: { ...next, errors, error: null, refusal: null, object: bound, identity } };
      return { tabs, blocked: empty ? { ...s.blocked, [tabId]: false } : s.blocked };
    });
    return true;
  };
  /** Another tab of the tab's workspace is committing structure changes of `object`. */
  const structureCommitElsewhere = (tabId: string, object: ObjectRef) =>
    Object.entries(get().committingIn).some(([workspaceId, other]) => {
      if (other === tabId || !inWorkspace(tabId, workspaceId)) return false;
      const t = tab(other);
      return structureCount(t) > 0 && t.object !== null && sameObject(t.object, object);
    });
  /**
   * Why a structure commit of `object` by `tabId` must wait: another tab of `workspaceId`
   * holds pending row changes of that table (the message names it); else null.
   */
  const rowChangesElsewhere = (tabId: string, workspaceId: string, object: ObjectRef): string | null => {
    const holder = Object.entries(get().tabs).find(
      ([id, t]) =>
        id !== tabId &&
        changeCount(t) > 0 &&
        t.object !== null &&
        sameObject(t.object, object) &&
        inWorkspace(id, workspaceId),
    );
    if (!holder) return null;
    const there = placeOfTab(holder[0]);
    const here = placeOfTab(tabId);
    return strings.structureEdit.changes.rowChangesElsewhere(
      there ? shownName(there.title) : null,
      !!there && !!here && there.pane !== here.pane,
    );
  };
  /** Forgets the plan shown for the tab's draft: Commit waits for a new one. */
  const dropReview = (tabId: string) =>
    set((s) => (hasKey(s.structureReviews, tabId) ? { structureReviews: omitKey(s.structureReviews, tabId) } : s));
  /** A change refused with `refusal` (shown on the tab until the next change): false. */
  const refuseEdit = (tabId: string, refusal: string) => {
    set((s) => ({ tabs: { ...s.tabs, [tabId]: { ...(s.tabs[tabId] ?? EMPTY), refusal } } }));
    return false;
  };
  /** `update` for the structure draft (see `editStructure`). */
  const updateStructure = (
    tabId: string,
    touched: string[],
    fn: (d: StructureDraft) => StructureDraft,
    object?: ObjectRef,
  ) => {
    if (locked(tabId) || (object && !sameTable(tabId, object))) return false;
    const lock = tabLock(tabId);
    if (lock !== null) return refuseEdit(tabId, lock);
    if (changeCount(tab(tabId)) > 0) return refuseEdit(tabId, strings.structureEdit.store.rowChangesFirst);
    set((s) => {
      const t = s.tabs[tabId] ?? EMPTY;
      const draft = fn(t.structure ?? EMPTY_DRAFT);
      const errors = { ...t.errors };
      for (const id of touched) delete errors[id];
      const empty = draftCount(draft) === 0;
      const next: PendingTab = { ...t, errors, error: null, refusal: null, object: empty ? null : (t.object ?? object ?? null) };
      if (empty) delete next.structure;
      else next.structure = draft;
      return { tabs: { ...s.tabs, [tabId]: next }, blocked: empty ? { ...s.blocked, [tabId]: false } : s.blocked };
    });
    return true;
  };
  /**
   * Takes (`on`) or gives back the workspace's commit slot for the tab. A tab closed
   * (dropped) meanwhile is left alone: `drop` forgot its slot.
   */
  const holdCommitSlot = (tabId: string, workspaceId: string, on: boolean) =>
    set((s) => {
      if (s.tabs[tabId] === undefined) return s;
      const committingIn = { ...s.committingIn };
      let tabs = s.tabs;
      // A cancel answered later belongs to the commit it was sent for (`cancelCommit`).
      if (on) commitRuns.set(tabId, (commitRuns.get(tabId) ?? 0) + 1);
      const cancelFailures = { ...s.cancelFailures };
      delete cancelFailures[tabId];
      if (on) committingIn[workspaceId] = tabId;
      else if (committingIn[workspaceId] === tabId) {
        delete committingIn[workspaceId];
        // The other tabs' "another tab is committing" refusals no longer hold.
        tabs = Object.fromEntries(
          Object.entries(tabs).map(([id, t]) => [
            id,
            t.refusal === strings.grid.otherTabCommitting ? { ...t, refusal: null } : t,
          ]),
        );
      }
      return { tabs, committing: { ...s.committing, [tabId]: on }, committingIn, cancelFailures };
    });
  /** A commit failed: `message` on the change `changeId`, or on the tab when null. */
  const failCommit = (tabId: string, changeId: string | null, message: string) =>
    set((s) => {
      const t = s.tabs[tabId];
      if (!t) return s;
      return {
        tabs: {
          ...s.tabs,
          [tabId]: changeId
            ? { ...t, errors: { [changeId]: message }, error: null, refusal: null }
            : { ...t, errors: {}, error: message, refusal: null },
        },
      };
    });
  /** Nothing pending; an unknown outcome (and its message) stays until a reload settles. */
  const clear = (tabId: string) =>
    set((s) => {
      const t = s.tabs[tabId];
      const next = t?.outcomeUnknown ? { ...EMPTY, outcomeUnknown: true, error: t.error } : EMPTY;
      return {
        tabs: { ...s.tabs, [tabId]: next },
        blocked: { ...s.blocked, [tabId]: false },
        structureReviews: hasKey(s.structureReviews, tabId) ? omitKey(s.structureReviews, tabId) : s.structureReviews,
      };
    });
  const omitConfirm = (tabId: string) =>
    set((s) => {
      if (s.confirming[tabId] === undefined) return s;
      const confirming = { ...s.confirming };
      delete confirming[tabId];
      return { confirming };
    });

  /**
   * Sends `list` (the tab's changes, checked by the caller) in one transaction and handles
   * the outcome; see `commit`.
   */
  const apply = async (
    tabId: string,
    workspaceId: string,
    object: ObjectRef,
    list: ChangeEntry[],
    confirmed: boolean,
  ): Promise<boolean> => {
    const changes = list.map((c) => c.change);
    // The tab may be closed (dropped) while the commit runs: then nothing is written back.
    const gone = () => get().tabs[tabId] === undefined;
    const setCommitting = (on: boolean) => holdCommitSlot(tabId, workspaceId, on);
    const fail = (changeId: string | null, message: string) => failCommit(tabId, changeId, message);
    /** An `invalid` "change <i>: …" marks that change, anything else the tab. */
    const failWith = (err: AppError, message: string) => {
      const refused = refusedChange(err);
      const entry = refused ? list[refused.index] : undefined;
      if (refused && entry) fail(entry.id, refused.reason);
      else fail(null, message);
    };
    // The database and server the tab was opened on: the backend refuses the commit elsewhere.
    const database = tabDatabase(tabId);
    const target = tabTarget(tabId);
    // The table the changes were made on: the backend refuses the commit into another one.
    const identity = tab(tabId).identity ?? null;
    setCommitting(true);
    try {
      const outcome = await ipc.changesApply(workspaceId, database, target, object, changes, identity, confirmed);
      if (outcome.applied) {
        if (gone()) return true;
        clear(tabId);
        // Locked until the reload of the committed page lands (no edit on the old page).
        set((s) => ({
          applied: { ...s.applied, [tabId]: (s.applied[tabId] ?? 0) + 1 },
          awaitingReload: { ...s.awaitingReload, [tabId]: true },
          epoch: { ...s.epoch, [tabId]: (s.epoch[tabId] ?? 0) + 1 },
        }));
        return true;
      }
      const failed = outcome.failedIndex === null ? null : (list[outcome.failedIndex]?.id ?? null);
      fail(failed, outcome.error?.message ?? strings.unknownError);
      return false;
    } catch (e) {
      const err = toAppError(e);
      // Checked first: nothing was built or written, so this is no failure. The statements
      // shown come from a fresh preview of the very list sent (the panel's may be stale).
      if (!confirmed && isConfirmationRequired(err)) {
        if (gone()) return false;
        let statements: string[];
        try {
          statements = await ipc.changesPreview(workspaceId, database, target, object, changes);
        } catch (pe) {
          const perr = toAppError(pe);
          failWith(perr, strings.grid.confirmPreviewFailed(perr.message));
          return false;
        }
        if (gone()) return false;
        // One SQL per change, or the flags and the SQL shown would not match the changes sent.
        if (statements.length !== list.length) {
          fail(null, strings.grid.confirmPreviewFailed(strings.grid.previewCountMismatch(statements.length, list.length)));
          return false;
        }
        const flagged = parseConfirmationIndices(err.message, list.length);
        set((s) => ({
          confirming: { ...s.confirming, [tabId]: { workspaceId, object, list, statements, flagged } },
        }));
        return false;
      }
      if (err.kind === "cancelled") {
        fail(null, strings.grid.commitCancelled);
        return false;
      }
      const notTheTable = isServerChanged(err)
        ? strings.grid.serverChanged
        : isServerRestarted(err)
        ? strings.grid.serverRestarted
        : isTableReplaced(err)
        ? strings.grid.tableReplaced
        : isDatabaseStructureChanged(err)
          ? strings.grid.databaseStructureChanged
          : isTableNotIdentified(err)
            ? strings.grid.tableNotIdentified
            : null;
      if (notTheTable !== null) {
        // Nothing was written; the changes stay (like a commit for another database). The
        // table's metadata is read again, and discarding reloads the page (`discard`).
        fail(null, notTheTable);
        set((s) => {
          const t = s.tabs[tabId];
          const key = tableKey(workspaceId, object);
          return {
            tabs: t ? { ...s.tabs, [tabId]: { ...t, replaced: true } } : s.tabs,
            revisions: { ...s.revisions, [key]: (s.revisions[key] ?? 0) + 1 },
          };
        });
        return false;
      }
      if (UNKNOWN_OUTCOME.has(err.kind)) {
        set((s) => {
          const t = s.tabs[tabId];
          if (!t) return s;
          return {
            tabs: { ...s.tabs, [tabId]: { ...t, errors: {}, error: err.message, refusal: null, outcomeUnknown: true } },
            epoch: { ...s.epoch, [tabId]: (s.epoch[tabId] ?? 0) + 1 },
          };
        });
        return false;
      }
      failWith(err, err.message);
      return false;
    } finally {
      setCommitting(false);
    }
  };

  /**
   * Sends the structure `entries` (checked by the caller) as one structure commit and
   * handles the outcome like `apply` does for rows. `approved` is the plan the user was
   * shown for them (the panel's review, or the confirmation's), as it was received: the
   * backend plans again and refuses to run anything else. The backend plans the statements; a failing one is
   * named on the tab ("Statement <n> failed"), a refused operation on its entry. Applied,
   * or partly (`committed` > 0, the draft is then discarded): the table's revision is
   * bumped, even when the tab was closed meanwhile. Whatever did not apply drops the
   * review: the table is planned again before the next commit.
   */
  const applyStructure = async (
    tabId: string,
    workspaceId: string,
    object: ObjectRef,
    entries: StructureEntry[],
    confirmed: boolean,
    approved: StructurePreview,
  ): Promise<boolean> => {
    const ops = entries.map((e) => e.op);
    const gone = () => get().tabs[tabId] === undefined;
    const key = tableKey(workspaceId, object);
    // The structure may have changed: every plan shown for this table is out of date.
    // A renamed table is read afresh under its new name too (never from a cache).
    const renamed = ops.flatMap((op) => (op.kind === "renameTable" ? [tableKey(workspaceId, { ...object, name: op.name })] : []));
    const bumpRevision = () =>
      set((s) => {
        const revisions = { ...s.revisions };
        for (const k of [key, ...renamed]) revisions[k] = (revisions[k] ?? 0) + 1;
        return {
          revisions,
          structureReviews: Object.fromEntries(Object.entries(s.structureReviews).filter(([, r]) => r.table !== key)),
        };
      });
    /** An `invalid` "change <i>: …" marks that entry, anything else the tab. */
    const failWith = (err: AppError, message: string) => {
      const refused = refusedEntry(entries, err);
      if (refused) failCommit(tabId, refused.entry.id, refused.reason);
      else failCommit(tabId, null, message);
    };
    const database = tabDatabase(tabId);
    const target = tabTarget(tabId);
    holdCommitSlot(tabId, workspaceId, true);
    try {
      const outcome = await ipc.structureApply(workspaceId, database, target, object, ops, confirmed, approved);
      if (outcome.applied || outcome.committed > 0) {
        bumpRevision();
        if (outcome.applied) {
          const commit: StructureCommit = { seq: ++structureCommitSeq, workspaceId, object, ops };
          set((s) => ({ structureCommits: { ...s.structureCommits, [tabId]: commit } }));
          // A tab closed meanwhile keeps no entry: its subscribers saw the commit (the other
          // tabs of the table still follow a rename), then it is forgotten like the tab.
          if (gone()) set((s) => ({ structureCommits: omitKey(s.structureCommits, tabId) }));
        }
        if (gone()) return outcome.applied;
        clear(tabId);
        // Locked until the reload of the page lands (as after a row commit).
        set((s) => ({
          applied: { ...s.applied, [tabId]: (s.applied[tabId] ?? 0) + 1 },
          awaitingReload: { ...s.awaitingReload, [tabId]: true },
          epoch: { ...s.epoch, [tabId]: (s.epoch[tabId] ?? 0) + 1 },
        }));
        if (!outcome.applied) {
          // Part of it stayed: not a failure that wrote nothing, and said as such.
          const message = strings.structureEdit.store.partiallyApplied(outcome.committed);
          failCommit(tabId, null, message);
          set((s) => {
            const t = s.tabs[tabId];
            return t ? { tabs: { ...s.tabs, [tabId]: { ...t, partialError: message } } } : s;
          });
        }
        return outcome.applied;
      }
      dropReview(tabId);
      const message = outcome.error?.message ?? strings.unknownError;
      const n = outcome.failedIndex;
      failCommit(tabId, null, n === null ? message : strings.structureEdit.store.statementFailed(n + 1, message));
      return false;
    } catch (e) {
      const err = toAppError(e);
      // Nothing was read or written: show every statement of the commit to confirm.
      if (!confirmed && isConfirmationRequired(err)) {
        if (gone()) return false;
        let preview: StructurePreview;
        try {
          preview = await ipc.structurePreview(workspaceId, database, target, object, ops);
        } catch (pe) {
          const perr = toAppError(pe);
          dropReview(tabId);
          failWith(perr, strings.grid.confirmPreviewFailed(perr.message));
          return false;
        }
        if (gone()) return false;
        // The plan of the question is the one Run sends back, and the panel's from now on.
        const review = reviewOf(key, entries, preview);
        if (!review) {
          dropReview(tabId);
          failCommit(tabId, null, strings.grid.confirmPreviewFailed(strings.unknownError));
          return false;
        }
        const { statements } = review.preview;
        const flagged = statements.map((_, i) => i);
        set((s) => ({
          structureReviews: { ...s.structureReviews, [tabId]: review },
          confirming: {
            ...s.confirming,
            [tabId]: { kind: "structure", workspaceId, object, entries, preview: review.preview, statements, flagged },
          },
        }));
        return false;
      }
      dropReview(tabId);
      // The plan is no longer the one shown: nothing ran, and that is no failure.
      if (isStructureChanged(err)) {
        set((s) => {
          const t = s.tabs[tabId];
          if (!t) return s;
          return {
            tabs: {
              ...s.tabs,
              [tabId]: { ...t, errors: {}, error: null, refusal: strings.structureEdit.changes.tableChanged },
            },
          };
        });
        return false;
      }
      if (err.kind === "cancelled") {
        failCommit(tabId, null, strings.grid.commitCancelled);
        return false;
      }
      if (UNKNOWN_OUTCOME.has(err.kind)) {
        // The DDL may have run: the structure is read again, the commit waits for a reload.
        bumpRevision();
        set((s) => {
          const t = s.tabs[tabId];
          if (!t) return s;
          return {
            tabs: { ...s.tabs, [tabId]: { ...t, errors: {}, error: err.message, refusal: null, outcomeUnknown: true } },
            epoch: { ...s.epoch, [tabId]: (s.epoch[tabId] ?? 0) + 1 },
          };
        });
        return false;
      }
      failWith(err, err.message);
      return false;
    } finally {
      holdCommitSlot(tabId, workspaceId, false);
    }
  };

  return {
    tabs: {},
    blocked: {},
    committing: {},
    committingIn: {},
    confirming: {},
    awaitingReload: {},
    epoch: {},
    applied: {},
    editorOpen: {},
    cancelFailures: {},

    // Closed: no entry (an editor unmounting after its tab was dropped leaves nothing behind).
    setEditorOpen: (tabId, open) =>
      set((s) => {
        if (open ? s.editorOpen[tabId] === true : !hasKey(s.editorOpen, tabId)) return s;
        const editorOpen = { ...s.editorOpen };
        if (open) editorOpen[tabId] = true;
        else delete editorOpen[tabId];
        return { editorOpen };
      }),

    setCell: (tabId, object, key, column, value, original, columns) => {
      const id = rowKeyId(key);
      if (tab(tabId).deletes[id]) return false;
      return update(tabId, [`update:${id}`], (t) => {
        const prev = t.edits[id];
        const setCols = dict(prev?.set);
        const orig = prev?.original ?? original;
        const at = columns.indexOf(column);
        if (at >= 0 && orig[at] && matchesOriginal(value, orig[at])) delete setCols[column];
        else setCols[column] = value;
        const edits = { ...t.edits };
        if (Object.keys(setCols).length === 0) delete edits[id];
        else edits[id] = { key, set: setCols, original: orig };
        return { ...t, edits };
      }, object);
    },

    revertCell: (tabId, key, column) => {
      const id = rowKeyId(key);
      return update(tabId, [`update:${id}`], (t) => {
        const prev = t.edits[id];
        if (!prev || !hasKey(prev.set, column)) return t;
        const setCols = dict(prev.set);
        delete setCols[column];
        const edits = { ...t.edits };
        if (Object.keys(setCols).length === 0) delete edits[id];
        else edits[id] = { ...prev, set: setCols };
        return { ...t, edits };
      });
    },

    addInsert: (tabId, object, values) => {
      const tempId = `new-${++insertSeq}`;
      const ok = update(
        tabId,
        [],
        (t) => ({ ...t, inserts: [...t.inserts, { tempId, values: dict(values) }] }),
        object,
      );
      return ok ? tempId : null;
    },

    setInsertCell: (tabId, tempId, column, value) =>
      update(tabId, [`insert:${tempId}`], (t) => ({
        ...t,
        inserts: t.inserts.map((i) => {
          if (i.tempId !== tempId) return i;
          const values = dict(i.values);
          if (value.t === "default") delete values[column];
          else values[column] = value;
          return { ...i, values };
        }),
      })),

    removeInsert: (tabId, tempId) =>
      update(tabId, [`insert:${tempId}`], (t) => ({
        ...t,
        inserts: t.inserts.filter((i) => i.tempId !== tempId),
      })),

    toggleDelete: (tabId, object, key) => {
      const id = rowKeyId(key);
      return update(tabId, [`delete:${id}`, `update:${id}`], (t) => {
        const deletes = { ...t.deletes };
        const edits = { ...t.edits };
        if (deletes[id]) delete deletes[id];
        else {
          deletes[id] = key;
          delete edits[id];
        }
        return { ...t, deletes, edits };
      }, object);
    },

    revertChange: (tabId, changeId) => {
      if (isStructureEntryId(changeId)) return updateStructure(tabId, [changeId], (d) => revertEntry(d, changeId));
      const sep = changeId.indexOf(":");
      const kind = changeId.slice(0, sep);
      const ref = changeId.slice(sep + 1);
      return update(tabId, [changeId], (t) => {
        if (kind === "update") {
          const edits = { ...t.edits };
          delete edits[ref];
          return { ...t, edits };
        }
        if (kind === "delete") {
          const deletes = { ...t.deletes };
          delete deletes[ref];
          return { ...t, deletes };
        }
        return { ...t, inserts: t.inserts.filter((i) => i.tempId !== ref) };
      });
    },

    discard: (tabId) => {
      if (locked(tabId)) return false;
      const unknown = tab(tabId).outcomeUnknown;
      const replaced = tab(tabId).replaced === true;
      clear(tabId);
      // The page shown may predate what the lost commit wrote: reload it to check. Or its rows
      // are those of a table that is gone (#791): reload them from the one there now.
      if (unknown || replaced) set((s) => ({ applied: { ...s.applied, [tabId]: (s.applied[tabId] ?? 0) + 1 } }));
      return true;
    },

    drop: (tabId) => {
      shownTables.delete(tabId);
      set((s) => {
        const omit = <T,>(r: Record<string, T>) => {
          const c = { ...r };
          delete c[tabId];
          return c;
        };
        const committingIn = Object.fromEntries(
          Object.entries(s.committingIn).filter(([, t]) => t !== tabId),
        );
        return {
          tabs: omit(s.tabs),
          blocked: omit(s.blocked),
          committing: omit(s.committing),
          committingIn,
          confirming: omit(s.confirming),
          awaitingReload: omit(s.awaitingReload),
          epoch: omit(s.epoch),
          applied: omit(s.applied),
          editorOpen: omit(s.editorOpen),
          cancelFailures: omit(s.cancelFailures),
          structureCommits: omit(s.structureCommits),
          structureReviews: omit(s.structureReviews),
        };
      });
    },

    changeList: (tabId) => {
      const t = tab(tabId);
      return [
        ...Object.entries(t.edits).map(([id, e]) => ({
          id: `update:${id}`,
          change: { kind: "update", key: e.key, set: Object.entries(e.set) } as RowChange,
        })),
        ...t.inserts.map((i) => ({
          id: `insert:${i.tempId}`,
          change: { kind: "insert", values: Object.entries(i.values) } as RowChange,
        })),
        ...Object.entries(t.deletes).map(([id, key]) => ({
          id: `delete:${id}`,
          change: { kind: "delete", key } as RowChange,
        })),
      ];
    },

    toChanges: (tabId) => get().changeList(tabId).map((c) => c.change),

    count: (tabId) => changeCount(tab(tabId)) + structureCount(tab(tabId)),

    guardPending: (tabId) => {
      if (get().rowCount(tabId) === 0) return true;
      set((s) => ({ blocked: { ...s.blocked, [tabId]: true } }));
      return false;
    },

    guardReload: (tabId) => tab(tabId).outcomeUnknown || get().guardPending(tabId),

    epochOf: (tabId) => get().epoch[tabId] ?? 0,

    pageSettled: (tabId, epoch, ok) => {
      if (epoch !== get().epochOf(tabId)) return;
      set((s) => {
        const t = s.tabs[tabId];
        const tabs =
          ok && t?.outcomeUnknown ? { ...s.tabs, [tabId]: { ...t, outcomeUnknown: false, error: null } } : s.tabs;
        return { tabs, awaitingReload: { ...s.awaitingReload, [tabId]: false } };
      });
    },

    cancelCommit: async (tabId, workspaceId) => {
      if (get().committing[tabId] !== true) return;
      const run = commitRuns.get(tabId);
      try {
        await ipc.changesCancel(workspaceId);
      } catch (e) {
        // Answered after that commit ended: nothing left to stop.
        if (get().committing[tabId] !== true || commitRuns.get(tabId) !== run) return;
        const message = strings.grid.cancelCommitFailed(toAppError(e).message);
        set((s) => ({ cancelFailures: { ...s.cancelFailures, [tabId]: message } }));
      }
    },

    commit: async (tabId, workspaceId, object) => {
      if (locked(tabId) || tab(tabId).outcomeUnknown) return false;
      const list = get().changeList(tabId);
      const entries = get().structureList(tabId);
      if (list.length === 0 && entries.length === 0) return true;
      const bound = tab(tabId).object;
      const refuse = (refusal: string) => {
        set((s) => ({ tabs: { ...s.tabs, [tabId]: { ...tab(tabId), errors: {}, error: null, refusal } } }));
        return false;
      };
      if (bound && !sameObject(bound, object)) return refuse(strings.grid.otherTableChanges(bound.name));
      // A switch runs, or the tab shows another database than the workspace (#725).
      const lock = tabLock(tabId);
      if (lock !== null) return refuse(lock);
      const other = get().committingIn[workspaceId];
      if (other !== undefined && other !== tabId) return refuse(strings.grid.otherTabCommitting);
      if (entries.length > 0) {
        // Row changes of this table in another tab were made for its columns as they are.
        const held = rowChangesElsewhere(tabId, workspaceId, object);
        if (held !== null) return refuseEdit(tabId, held);
        // Only what the user is shown goes out: the plan of the draft as it is now.
        const review = get().structureReview(tabId, workspaceId);
        if (!review) return refuseEdit(tabId, strings.structureEdit.changes.previewFirst);
        return applyStructure(tabId, workspaceId, object, entries, false, review.preview);
      }
      return apply(tabId, workspaceId, object, list, false);
    },

    confirmCommit: async (tabId) => {
      const c = get().confirming[tabId];
      if (!c || get().committing[tabId] === true) return false;
      omitConfirm(tabId);
      const lock = tabLock(tabId);
      if (lock !== null) {
        set((s) => ({ tabs: { ...s.tabs, [tabId]: { ...tab(tabId), errors: {}, error: null, refusal: lock } } }));
        return false;
      }
      // Another tab of the workspace started committing meanwhile: close and say why.
      const other = get().committingIn[c.workspaceId];
      if (other !== undefined && other !== tabId) {
        set((s) => ({ tabs: { ...s.tabs, [tabId]: { ...tab(tabId), errors: {}, error: null, refusal: strings.grid.otherTabCommitting } } }));
        return false;
      }
      if (c.kind === "structure") {
        const held = rowChangesElsewhere(tabId, c.workspaceId, c.object);
        if (held !== null) return refuseEdit(tabId, held);
        // Confirmed: exactly the plan of the question, and nothing else may run.
        return applyStructure(tabId, c.workspaceId, c.object, c.entries, true, c.preview);
      }
      return apply(tabId, c.workspaceId, c.object, c.list, true);
    },

    cancelConfirm: (tabId) => omitConfirm(tabId),

    // ---- Structure drafts
    revisions: {},
    structureCommits: {},
    structureReviews: {},

    structureReview: (tabId, workspaceId) => {
      const review = get().structureReviews[tabId];
      const { structure: draft, object } = tab(tabId);
      if (!review || !draft || !object || review.table !== tableKey(workspaceId, object)) return null;
      return review.signature === structureSignature(draftEntries(draft)) ? review : null;
    },

    reviewStructure: (tabId, workspaceId, object, entries, preview) => {
      const t = tab(tabId);
      if (!t.structure || !sameTable(tabId, object)) return false;
      const review = reviewOf(tableKey(workspaceId, object), entries, preview);
      if (!review || review.signature !== structureSignature(draftEntries(t.structure))) return false;
      set((s) => {
        const cur = s.tabs[tabId];
        // "Commit waits for the SQL" no longer holds.
        const waiting = cur?.refusal === strings.structureEdit.changes.previewFirst;
        return {
          structureReviews: { ...s.structureReviews, [tabId]: review },
          tabs: cur && waiting ? { ...s.tabs, [tabId]: { ...cur, refusal: null } } : s.tabs,
        };
      });
      return true;
    },

    retargetObject: (tabIds, from, to) =>
      set((s) => {
        const tabs = { ...s.tabs };
        let structureReviews = s.structureReviews;
        let changed = false;
        for (const id of tabIds) {
          const t = tabs[id];
          if (!t?.object || !sameObject(t.object, from)) continue;
          tabs[id] = { ...t, object: to };
          if (hasKey(structureReviews, id)) structureReviews = omitKey(structureReviews, id);
          changed = true;
        }
        return changed ? { tabs, structureReviews } : s;
      }),

    partlyApplied: (tabId) => {
      const t = tab(tabId);
      return t.partialError !== undefined && t.error === t.partialError;
    },

    rowCount: (tabId) => changeCount(tab(tabId)),

    structureDraft: (tabId) => tab(tabId).structure ?? EMPTY_DRAFT,

    structureList: (tabId) => draftEntries(get().structureDraft(tabId)),

    editStructure: (tabId, object, touched, fn) => updateStructure(tabId, touched, fn, object),

    guardTableSwitch: (tabId) => {
      if (get().count(tabId) === 0) return true;
      set((s) => ({ blocked: { ...s.blocked, [tabId]: true } }));
      return false;
    },
  };
});

function changeCount(t: PendingTab): number {
  return Object.keys(t.edits).length + t.inserts.length + Object.keys(t.deletes).length;
}

function omitKey<T>(r: Record<string, T>, key: string): Record<string, T> {
  const c = { ...r };
  delete c[key];
  return c;
}

function structureCount(t: PendingTab): number {
  return t.structure ? draftCount(t.structure) : 0;
}

/**
 * Page, sort and filter changes call this first: true when the tab has no row change
 * pending, else it refuses and the tab shows strings.grid.commitOrDiscardFirst.
 */
export const guardPending = (tabId: string) => usePendingChanges.getState().guardPending(tabId);

/**
 * Foreign key navigation calls this first: true when nothing at all (rows or structure)
 * is pending, else it refuses and the tab shows strings.grid.commitOrDiscardFirst.
 */
export const guardTableSwitch = (tabId: string) => usePendingChanges.getState().guardTableSwitch(tabId);

/** The table's structure revision (see `revisions`): metadata views reload when it changes. */
export function useTableRevision(wsId: string, o: ObjectRef): number {
  return usePendingChanges((s) => s.revisions[tableKey(wsId, o)] ?? 0);
}
