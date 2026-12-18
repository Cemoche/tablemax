// The editable columns of the Structure view (plan 2026-12-08 structure editing, Task 14).
// Every change goes to the tab's structure draft in the pending changes store (Task 12), and
// only there: what this view shows is read from the store, so another mount of the tab, a
// tab switch or a reload of the metadata shows the same draft. Nothing is sent from here:
// the changes panel (Task 13) asks the backend for the SQL, and the commit (Mod+S, the
// toolbar) goes through the store. Names, types, defaults and comments are text: the SQL is
// written by the backend alone, which quotes the names and checks the typed fragments; this
// view only tells early what it will refuse (`columnChecks.ts`).
import { Pencil, Square, SquareCheck, TriangleAlert } from "lucide-react";
import {
  type KeyboardEvent,
  type ReactNode,
  memo,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useAction, useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { ColumnDefault, ColumnPatch, Dialect, NewColumn, ObjectRef, TableInfo } from "../../lib/types";
import { usePendingChanges } from "../../stores/pendingChanges";
import { GridContextMenu, type MenuItem } from "../grid/GridContextMenu";
import { type EditorRow, columnProblems, editorRows } from "./columnChecks";
import { dataTypes } from "./dataTypes";
import {
  type StructureDraft,
  addColumn,
  columnNamesAfter,
  patchColumn,
  removeAddedColumn,
  revertEntry,
  toggleDropColumn,
  updateAddedColumn,
} from "./draft";
import { shownMessage, shownName } from "./shownText";
import { badge, pendingDelete, pendingEdit, pendingInsert, td, th } from "./tableStyles";
import { useSyncRef } from "../../lib/useSyncRef";

const s = strings.structure;
const c = strings.structureEdit.columns;
const r = c.reasons;

/** The columns of the grid; Comment is absent on SQLite (no column comments). */
type Col = "name" | "type" | "nullable" | "default" | "extra" | "comment" | "change";
type TextCol = "name" | "type" | "default" | "comment";
const isTextCol = (col: Col): col is TextCol => col === "name" || col === "type" || col === "default" || col === "comment";
const COLS: Col[] = ["name", "type", "nullable", "default", "extra", "comment", "change"];
const SQLITE_COLS: Col[] = COLS.filter((col) => col !== "comment");

/** Inside the cell: the focus ring is drawn inset (rows, scrolling parent). */
const cell = "outline-none focus-visible:focus-ring-inset";
const editorInput =
  "w-full min-w-24 rounded-sm border border-border bg-search px-1 font-mono text-fg outline-none focus-visible:focus-ring-inset";
const lineButton =
  "shrink-0 rounded-sm border border-border px-1.5 text-xs hover:bg-surface-2 outline-none focus-visible:focus-ring-inset aria-disabled:opacity-60 aria-disabled:hover:bg-transparent";

/** Rows a page key (Page Up / Page Down) moves. */
const PAGE_ROWS = 10;

export interface OpenRequest {
  /** The added column whose name opens for editing. */
  tempId: string;
  /** Grows with each request (the same column may be asked again). */
  seq: number;
}

interface Props {
  workspaceId: string;
  tabId: string;
  object: ObjectRef;
  /** The table as read for this view (refreshed after a commit). */
  info: TableInfo;
  dialect: Dialect;
  /** False while the view reads the table again: the metadata shown may be stale. */
  editable: boolean;
  /** A column was just added: its name opens for editing (StructureTab asks, see there). */
  openRequest?: OpenRequest | null;
}

type Values = { name: string; typeName: string | null; nullable: boolean | null; default: ColumnDefault | null; comment: string | null };
type Changed = Record<"name" | "type" | "nullable" | "default" | "comment", boolean>;
const NOTHING_CHANGED: Changed = { name: false, type: false, nullable: false, default: false, comment: false };

const loadedDefault = (d: string | null): ColumnDefault => (d === null ? { t: "none" } : { t: "expression", v: d });

/** What a line shows now (draft over the loaded column), and which cells changed. */
function lineOf(row: EditorRow): { v: Values; changed: Changed } {
  if (row.kind === "added") {
    const col = row.column;
    return {
      v: { name: col.name, typeName: col.typeName, nullable: col.nullable, default: col.default, comment: col.comment ?? "" },
      changed: NOTHING_CHANGED,
    };
  }
  const patch: ColumnPatch = row.patch ?? {};
  const changed: Changed = {
    name: patch.name !== undefined,
    type: patch.typeName !== undefined,
    nullable: patch.nullable !== undefined,
    default: patch.default !== undefined,
    comment: patch.comment !== undefined,
  };
  if (row.kind === "missing") {
    return {
      v: {
        name: patch.name ?? row.name,
        typeName: patch.typeName ?? null,
        nullable: patch.nullable ?? null,
        default: patch.default ?? null,
        comment: patch.comment ?? null,
      },
      changed,
    };
  }
  const o = row.original;
  return {
    v: {
      name: patch.name ?? o.name,
      typeName: patch.typeName ?? o.typeName,
      nullable: patch.nullable ?? o.nullable,
      default: patch.default ?? loadedDefault(o.default),
      comment: patch.comment ?? o.comment ?? "",
    },
    changed,
  };
}

/** A default as the cell shows it (and as its editor starts): typed text, NULL, or nothing. */
const defaultText = (d: ColumnDefault | null) => (d === null || d.t === "none" ? "" : d.t === "null" ? c.defaultNull : d.v);

/** The text a cell editor starts with: the value as it is now. */
function editText(v: Values, col: TextCol): string {
  switch (col) {
    case "name":
      return v.name;
    case "type":
      return v.typeName ?? "";
    case "default":
      return defaultText(v.default);
    case "comment":
      return v.comment ?? "";
  }
}

/** The draft with the text of `col` set on `row`, as typed (an empty default: no default). */
function editOf(row: EditorRow, col: TextCol, text: string): ((d: StructureDraft) => StructureDraft) | null {
  const def: ColumnDefault = text === "" ? { t: "none" } : { t: "expression", v: text };
  if (row.kind === "existing") {
    const patch: ColumnPatch =
      col === "name" ? { name: text } : col === "type" ? { typeName: text } : col === "default" ? { default: def } : { comment: text };
    return (d) => patchColumn(d, row.original, patch);
  }
  if (row.kind === "added") {
    const patch: Partial<NewColumn> =
      col === "name" ? { name: text } : col === "type" ? { typeName: text } : col === "default" ? { default: def } : { comment: text };
    return (d) => updateAddedColumn(d, row.tempId, patch);
  }
  return null;
}

/** The draft entries a line's changes live in (their errors clear when the line is touched). */
function entryIds(row: EditorRow): string[] {
  if (row.kind === "added") return [`addColumn:${row.tempId}`];
  const name = row.kind === "existing" ? row.original.name : row.name;
  return [`alterColumn:${name}`, `dropColumn:${name}`];
}

/** Why `col` of `row` cannot change (whatever the lock), or null. */
function cellReason(row: EditorRow, col: Col, dialect: Dialect, isPk: boolean): string | null {
  if (!isTextCol(col) && col !== "nullable") return null;
  if (row.kind === "missing") return r.missing;
  if (row.kind === "added") return null;
  if (row.dropped) return r.dropped;
  const o = row.original;
  if (o.generated && dialect === "mySql" && col !== "name") return r.generatedMySql;
  if (o.generated && (col === "type" || col === "default")) return r.generated;
  if (col === "nullable" && isPk) return r.primaryKeyNull;
  return null;
}

/** Why `row` cannot be dropped, or null. */
const dropReason = (row: EditorRow, primaryKey: ReadonlySet<string>) =>
  row.kind === "existing" && !row.dropped && primaryKey.has(row.original.name) ? r.primaryKeyDrop : null;
const isPkRow = (row: EditorRow, primaryKey: ReadonlySet<string>) => row.kind === "existing" && primaryKey.has(row.original.name);

/** The state of a line in words (never the fill alone), or null when nothing is pending. */
function stateOf(row: EditorRow): keyof typeof c.state | null {
  if (row.kind === "added") return "added";
  if (row.dropped) return "dropped";
  return row.patch ? "changed" : null;
}

/**
 * Why nothing can change in the tab now, or null: the view reads the table again, a commit
 * runs or waits for its confirmation or its reload, or row changes are pending (a tab holds
 * one kind of changes, spec D3).
 */
export function useStructureLock(tabId: string, editable: boolean): string | null {
  const lock = usePendingChanges((st) =>
    st.committing[tabId] === true
      ? "committing"
      : st.confirming[tabId] !== undefined
        ? "confirming"
        : st.awaitingReload[tabId] === true
          ? "reloading"
          : null,
  );
  const rowChanges = usePendingChanges((st) => st.rowCount(tabId) > 0);
  if (!editable) return r.loading;
  if (lock) return r[lock];
  return rowChanges ? strings.structureEdit.store.rowChangesFirst : null;
}

/** Focuses and selects a cell editor once, when it opens. */
const focusInput = (el: HTMLInputElement | null) => {
  if (!el) return;
  el.focus();
  el.select();
};

interface Handlers {
  activate: (index: number, col: Col) => void;
  startEdit: (id: string, col: TextCol) => void;
  setText: (text: string) => void;
  inputKey: (e: KeyboardEvent<HTMLInputElement>) => void;
  inputBlur: () => void;
  toggleNull: (id: string) => void;
  undo: (id: string) => void;
  rowMenu: (id: string, index: number, x: number, y: number) => void;
}

type RowProps = EditorRow & {
  index: number;
  cols: Col[];
  dialect: Dialect;
  isPk: boolean;
  isFk: boolean;
  pName?: string;
  pType?: string;
  pDefault?: string;
  pComment?: string;
  pRow?: string;
  refused?: string;
  /** The roving cell of the grid, on its line only. */
  activeCol: Col | null;
  /** The cell being edited on this line, and its text. */
  editing: TextCol | null;
  text: string;
  lockReason: string | null;
  idBase: string;
  h: Handlers;
};

/**
 * One column of the table. Memoized: a change re-renders its own line only (the draft
 * keeps the objects of the lines it does not touch).
 */
const ColumnRow = memo(function ColumnRow(props: RowProps) {
  const { index, cols, dialect, isPk, isFk, activeCol, editing, text, lockReason, idBase, h } = props;
  const row = props as EditorRow;
  const { v, changed } = lineOf(row);
  const state = stateOf(row);
  const dropped = row.kind !== "added" && row.dropped;
  const rowFill = row.kind === "added" ? pendingInsert : dropped ? pendingDelete : "";
  const fill = (col: keyof Changed | "extra" | "change") =>
    rowFill || (col === "change" ? (state ? pendingEdit : "") : col !== "extra" && changed[col] ? pendingEdit : "");
  const struck = dropped ? "line-through" : "";
  const shown = shownName(v.name);
  const problems: Partial<Record<TextCol, string>> = { name: props.pName, type: props.pType, default: props.pDefault, comment: props.pComment };
  const errId = (col: string) => `${idBase}-${index}-${col}`;
  const changedMark = (on: boolean) =>
    on && (
      <>
        <Pencil aria-hidden size={11} className="shrink-0" />
        <span className="sr-only">{c.cellChanged}</span>
      </>
    );
  const problemLine = (id: string, message: string) => (
    <span id={id} className="mt-0.5 flex items-start gap-1 whitespace-normal">
      <TriangleAlert aria-hidden size={12} className="mt-0.5 shrink-0" />
      <span className="break-words">{message}</span>
    </span>
  );

  const textCell = (col: TextCol, value: string, extra?: ReactNode) => {
    const off = lockReason ?? cellReason(row, col, dialect, isPk);
    const problem = problems[col];
    const describedBy = problem ? errId(col) : undefined;
    const isEditing = editing === col;
    // NULL as a default is a word, not a typed text: shown as is.
    const shownValue = col === "default" && v.default?.t === "null" ? value : shownName(value);
    return (
      <td
        key={col}
        role="gridcell"
        data-cell={isEditing ? undefined : `${index}:${col}`}
        tabIndex={!isEditing && activeCol === col ? 0 : -1}
        aria-readonly={off ? true : undefined}
        aria-invalid={problem ? true : undefined}
        aria-describedby={describedBy}
        {...tip(isEditing ? null : off)}
        onMouseDown={() => h.activate(index, col)}
        onDoubleClick={() => h.startEdit(row.id, col)}
        className={`${td} ${cell} ${fill(col)} max-w-80 ${col === "name" || col === "comment" ? "" : "font-mono"}`}
      >
        {isEditing ? (
          <input
            ref={focusInput}
            type="text"
            data-cell={`${index}:${col}`}
            value={text}
            aria-label={c.editLabel[col](shown)}
            aria-invalid={problem ? true : undefined}
            aria-describedby={describedBy}
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => h.setText(e.target.value)}
            onKeyDown={h.inputKey}
            onBlur={h.inputBlur}
            className={editorInput}
          />
        ) : (
          <span className="flex min-w-0 items-center gap-1">
            <span className={`min-w-0 truncate ${struck}`} {...tipIfCut(shownValue)}>
              {shownValue}
            </span>
            {changedMark(changed[col])}
            {extra}
          </span>
        )}
        {problem && problemLine(errId(col), problem)}
      </td>
    );
  };

  const nullableCell = () => {
    const off = lockReason ?? cellReason(row, "nullable", dialect, isPk);
    return (
      <td key="nullable" role="gridcell" className={`${td} ${fill("nullable")}`}>
        {v.nullable === null ? (
          // A line whose column is gone: nothing known to show.
          <span
            data-cell={`${index}:nullable`}
            tabIndex={activeCol === "nullable" ? 0 : -1}
            onMouseDown={() => h.activate(index, "nullable")}
            className={`block min-h-4 ${cell}`}
          />
        ) : (
          <span
            role="checkbox"
            data-cell={`${index}:nullable`}
            tabIndex={activeCol === "nullable" ? 0 : -1}
            aria-checked={v.nullable}
            aria-label={c.nullableLabel(shown)}
            aria-disabled={off ? true : undefined}
            {...tip(off)}
            onMouseDown={() => h.activate(index, "nullable")}
            onClick={() => h.toggleNull(row.id)}
            className={`inline-flex items-center gap-1 rounded-sm px-0.5 ${cell}`}
          >
            {v.nullable ? <SquareCheck aria-hidden size={14} /> : <Square aria-hidden size={14} />}
            <span className={struck}>{v.nullable ? s.yes : s.no}</span>
            {changedMark(changed.nullable)}
          </span>
        )}
      </td>
    );
  };

  const extraCell = () => (
    <td
      key="extra"
      role="gridcell"
      data-cell={`${index}:extra`}
      tabIndex={activeCol === "extra" ? 0 : -1}
      aria-readonly
      onMouseDown={() => h.activate(index, "extra")}
      className={`${td} ${cell} ${fill("extra")}`}
    >
      {row.kind === "existing" && (
        <span className="flex gap-1">
          {row.original.autoIncrement && <span className={badge}>{s.autoIncrement}</span>}
          {row.original.generated && <span className={badge}>{s.generated}</span>}
        </span>
      )}
    </td>
  );

  const changeCell = () => {
    const notes = props.pRow || props.refused;
    const undoLabel = row.kind === "added" ? c.removeLabel(shown) : dropped ? c.restoreLabel(shown) : c.undoLabel(shown);
    return (
      <td
        key="change"
        role="gridcell"
        data-cell={state ? undefined : `${index}:change`}
        tabIndex={state ? undefined : activeCol === "change" ? 0 : -1}
        aria-describedby={notes ? errId("row") : undefined}
        onMouseDown={() => h.activate(index, "change")}
        className={`${td} ${cell} ${fill("change")} whitespace-nowrap`}
      >
        {state && (
          <span className="flex items-center gap-2">
            <span>{c.state[state]}</span>
            <button
              type="button"
              data-cell={`${index}:change`}
              tabIndex={activeCol === "change" ? 0 : -1}
              aria-label={undoLabel}
              aria-describedby={notes ? errId("row") : undefined}
              {...tip(lockReason)}
              {...softDisabled(lockReason !== null, () => h.undo(row.id))}
              className={lineButton}
            >
              {dropped ? c.restore : c.undo}
            </button>
          </span>
        )}
        {notes && (
          <span id={errId("row")} className="flex flex-col">
            {props.pRow && problemLine(`${errId("row")}-problem`, props.pRow)}
            {props.refused &&
              problemLine(`${errId("row")}-refused`, strings.structureEdit.changes.refused(shownMessage(props.refused)))}
          </span>
        )}
      </td>
    );
  };

  const nameBadges = (
    <>
      {isPk && (
        <span role="img" aria-label={s.primaryKeyLabel} className={badge}>
          {s.primaryKey}
        </span>
      )}
      {isFk && (
        <span role="img" aria-label={s.foreignKeyLabel} className={badge}>
          {s.foreignKey}
        </span>
      )}
    </>
  );
  const cellOf: Record<Col, () => ReactNode> = {
    name: () => textCell("name", v.name, nameBadges),
    type: () => textCell("type", v.typeName ?? ""),
    nullable: nullableCell,
    default: () => textCell("default", defaultText(v.default)),
    extra: extraCell,
    comment: () => textCell("comment", v.comment ?? ""),
    change: changeCell,
  };

  return (
    <tr
      role="row"
      onContextMenu={(e) => {
        e.preventDefault();
        h.rowMenu(row.id, index, e.clientX, e.clientY);
      }}
    >
      {cols.map((col) => cellOf[col]())}
    </tr>
  );
});

/**
 * The columns of a table as a grid that edits the tab's structure draft: one tab stop (the
 * roving cell), arrows between the cells, Enter / F2 / a double click edit a name, type,
 * default or comment in place (Enter keeps it, Escape cancels, leaving the field keeps
 * it), Space switches NULL allowed, `grid.setValue` (Alt+Enter) opens the cell's values
 * (types; No default, NULL, Empty string, CURRENT_TIMESTAMP), Delete or `grid.deleteRows`
 * drops a column or brings it back, the context menu (or its key) offers New column,
 * Delete / Restore and Copy name.
 */
export function ColumnsEditor({ tabId, object, info, dialect, editable, openRequest = null }: Props) {
  const draft = usePendingChanges((st) => st.structureDraft(tabId));
  const errors = usePendingChanges((st) => st.tabs[tabId]?.errors);
  const lockReason = useStructureLock(tabId, editable);
  const cols = dialect === "sqlite" ? SQLITE_COLS : COLS;
  const primaryKey = useMemo(() => new Set(info.primaryKey), [info]);
  const foreignKeyCols = useMemo(() => new Set(info.foreignKeys.flatMap((f) => f.columns)), [info]);
  const rows = useMemo(() => editorRows(info, draft), [info, draft]);

  const [active, setActive] = useState<{ id: string; col: Col } | null>(null);
  const [editing, setEditing] = useState<{ id: string; col: TextCol; text: string; initial: string } | null>(null);
  const [menu, setMenu] = useState<{ kind: "row" | "cell"; id: string; col: Col; x: number; y: number } | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [focusInside, setFocusInside] = useState(false);

  // Fresh metadata (a commit, a refresh): what was being edited against the old one goes.
  const [seenInfo, setSeenInfo] = useState(info);
  if (seenInfo !== info) {
    setSeenInfo(info);
    setEditing(null);
    setMenu(null);
  }
  // Locked (a commit started, row changes came), or its line gone (the panel's Undo of an
  // added column): an open editor is dropped, not kept.
  if (editing !== null && (lockReason !== null || !rows.some((x) => x.id === editing.id))) setEditing(null);

  const lastIndex = useRef(0);
  let activeIndex = active ? rows.findIndex((x) => x.id === active.id) : -1;
  if (activeIndex < 0) activeIndex = Math.min(lastIndex.current, rows.length - 1);
  const activeRow = activeIndex >= 0 ? rows[activeIndex] : undefined;
  const activeCol: Col = active && cols.includes(active.col) ? active.col : "name";
  useLayoutEffect(() => {
    lastIndex.current = Math.max(activeIndex, 0);
  });

  // What the user is told in place: the draft's problems, with the text being typed in.
  const editingRow = editing ? rows.find((x) => x.id === editing.id) : undefined;
  const problems = useMemo(() => {
    const typed = editing && editingRow ? editOf(editingRow, editing.col, editing.text) : null;
    return columnProblems(info, typed ? typed(draft) : draft, dialect);
  }, [info, draft, dialect, editing, editingRow]);

  const tableRef = useRef<HTMLTableElement>(null);
  /** The element of the grid that had the focus (to put it back when it goes away). */
  const focused = useRef<HTMLElement | null>(null);
  /** The roving cell takes the focus after the next render. */
  const focusAfter = useRef(false);
  const targetOf = (index: number, col: Col) =>
    tableRef.current?.querySelector<HTMLElement>(`[data-cell="${index}:${col}"]`) ?? null;
  useLayoutEffect(() => {
    const lost = focused.current !== null && !focused.current.isConnected;
    const at = document.activeElement;
    if (!focusAfter.current && !(lost && (!at || at === document.body))) return;
    focusAfter.current = false;
    if (activeIndex >= 0) targetOf(activeIndex, activeCol)?.focus();
  });

  const store = usePendingChanges.getState;
  /** Applies `fn` to the draft through the store (refused while locked: nothing changes). */
  const edit = (touched: string[], fn: (d: StructureDraft) => StructureDraft) => {
    if (lockReason !== null) {
      setNotice(lockReason);
      return false;
    }
    const ok = store().editStructure(tabId, object, touched, fn);
    setNotice(ok ? null : (store().tabs[tabId]?.refusal ?? null));
    return ok;
  };
  const rowById = (id: string) => rows.find((x) => x.id === id);
  const moveTo = (index: number, col: Col) => {
    const row = rows[Math.max(0, Math.min(index, rows.length - 1))];
    if (!row) return;
    setActive({ id: row.id, col });
    focusAfter.current = true;
  };

  const startEdit = (id: string, col: TextCol) => {
    const row = rowById(id);
    if (!row) return;
    setActive({ id, col });
    const off = lockReason ?? cellReason(row, col, dialect, isPkRow(row, primaryKey));
    if (off) {
      setNotice(off);
      return;
    }
    const initial = editText(lineOf(row).v, col);
    closing.current = false;
    setEditing({ id, col, text: initial, initial });
  };
  /** The editor closes by Enter or Escape (its blur, if any, then keeps nothing more). */
  const closing = useRef(false);
  const finishEdit = (keep: boolean, refocus: boolean) => {
    const e = editing;
    if (!e) return;
    closing.current = true;
    setEditing(null);
    if (refocus) focusAfter.current = true;
    if (!keep || e.text === e.initial) return;
    const row = rowById(e.id);
    const fn = row && editOf(row, e.col, e.text);
    if (row && fn) edit(entryIds(row), fn);
  };
  const toggleNull = (id: string) => {
    const row = rowById(id);
    if (!row || row.kind === "missing") return;
    const off = lockReason ?? cellReason(row, "nullable", dialect, isPkRow(row, primaryKey));
    if (off) {
      setNotice(off);
      return;
    }
    const now = lineOf(row).v.nullable ?? true;
    if (row.kind === "existing") edit(entryIds(row), (d) => patchColumn(d, row.original, { nullable: !now }));
    else edit(entryIds(row), (d) => updateAddedColumn(d, row.tempId, { nullable: !now }));
  };
  const setDefault = (row: EditorRow, def: ColumnDefault) => {
    if (row.kind === "existing") edit(entryIds(row), (d) => patchColumn(d, row.original, { default: def }));
    else if (row.kind === "added") edit(entryIds(row), (d) => updateAddedColumn(d, row.tempId, { default: def }));
  };
  const setType = (row: EditorRow, typeName: string) => {
    const fn = editOf(row, "type", typeName);
    if (fn) edit(entryIds(row), fn);
  };
  /** Drops the column, brings it back, or removes an added one. */
  const toggleDrop = (row: EditorRow) => {
    const off = lockReason ?? dropReason(row, primaryKey);
    if (off) {
      setNotice(off === lockReason ? off : c.menu.off(c.menu.dropColumn, off));
      return;
    }
    if (row.kind === "added") edit(entryIds(row), (d) => removeAddedColumn(d, row.tempId));
    else if (row.kind === "existing") edit(entryIds(row), (d) => toggleDropColumn(d, row.original.name));
    else edit(entryIds(row), (d) => entryIds(row).reduce(revertEntry, d));
  };
  /** Takes back everything pending on the line. */
  const undo = (id: string) => {
    const row = rowById(id);
    if (!row) return;
    if (row.kind === "existing" && row.dropped) toggleDrop(row);
    else if (row.kind === "added") toggleDrop(row);
    else edit(entryIds(row), (d) => entryIds(row).reduce(revertEntry, d));
  };
  const addNew = () => {
    // The new line's name opens through StructureTab's request (whatever added it).
    edit([], (d) => addColumn(d, dialect, columnNamesAfter(info, d)).draft);
  };
  const copyName = (row: EditorRow) => {
    const name = lineOf(row).v.name;
    navigator.clipboard.writeText(name).then(
      () => setNotice(c.copied(shownName(name))),
      () => setNotice(c.copyFailed),
    );
  };

  const latest = useRef({ startEdit, finishEdit, toggleNull, undo, editing, moveTo, rows });
  useSyncRef(latest, { startEdit, finishEdit, toggleNull, undo, editing, moveTo, rows });
  const h = useMemo<Handlers>(
    () => ({
      activate: (index, col) => {
        const row = latest.current.rows[index];
        if (row) setActive({ id: row.id, col });
      },
      startEdit: (id, col) => latest.current.startEdit(id, col),
      setText: (text) => setEditing((e) => (e ? { ...e, text } : e)),
      inputKey: (e) => {
        if (e.key === "Enter" && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
          e.preventDefault();
          e.stopPropagation();
          latest.current.finishEdit(true, true);
        } else if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          latest.current.finishEdit(false, true);
        }
      },
      inputBlur: () => {
        if (!closing.current) latest.current.finishEdit(true, false);
      },
      toggleNull: (id) => latest.current.toggleNull(id),
      undo: (id) => latest.current.undo(id),
      rowMenu: (id, index, x, y) => {
        const row = latest.current.rows[index];
        if (row) setActive((a) => ({ id: row.id, col: a?.id === row.id ? a.col : "name" }));
        setMenu({ kind: "row", id, col: "name", x, y });
      },
    }),
    [],
  );

  // A column just added (+ Column, Ctrl+I, New column): its name opens, focused.
  const handled = useRef<number | null>(null);
  useEffect(() => {
    if (!openRequest || handled.current === openRequest.seq) return;
    const row = rows.find((x) => x.kind === "added" && x.tempId === openRequest.tempId);
    if (!row) return;
    handled.current = openRequest.seq;
    latest.current.startEdit(row.id, "name");
  }, [openRequest, rows]);

  // An open cell editor holds an edit that is not in the draft yet: Mod+S and the toolbar's
  // Commit wait for it (as for the grid's cell editor).
  const isEditing = editing !== null;
  useEffect(() => {
    if (!isEditing) return;
    usePendingChanges.getState().setEditorOpen(tabId, true);
    return () => usePendingChanges.getState().setEditorOpen(tabId, false);
  }, [isEditing, tabId]);

  /** The cell menu of `grid.setValue`: the values of Type and Default; edits the others. */
  const openCellMenu = () => {
    const row = activeRow;
    if (!row) return;
    if (isTextCol(activeCol) && activeCol !== "type" && activeCol !== "default") {
      if (!editing) startEdit(row.id, activeCol);
      return;
    }
    if (activeCol === "nullable") {
      toggleNull(row.id);
      return;
    }
    if (activeCol !== "type" && activeCol !== "default") return;
    const off = lockReason ?? cellReason(row, activeCol, dialect, isPkRow(row, primaryKey));
    if (off) {
      setNotice(off);
      return;
    }
    const at = (editing ? tableRef.current?.querySelector("input") : targetOf(activeIndex, activeCol))?.getBoundingClientRect();
    setMenu({ kind: "cell", id: row.id, col: activeCol, x: at?.left ?? 0, y: at?.bottom ?? 0 });
  };
  useAction("grid.setValue", openCellMenu, { enabled: focusInside });
  useAction(
    "grid.deleteRows",
    () => {
      if (activeRow) toggleDrop(activeRow);
    },
    { enabled: focusInside && !isEditing, skipInEditable: true },
  );

  const onKeyDown = (e: KeyboardEvent<HTMLTableElement>) => {
    const target = e.target as HTMLElement;
    if (e.defaultPrevented || target.tagName === "INPUT") return;
    const at = target.closest<HTMLElement>("[data-cell]");
    if (!at) return;
    const [ri, colName] = (at.getAttribute("data-cell") ?? "").split(":");
    const index = Number(ri);
    const col = colName as Col;
    const ci = cols.indexOf(col);
    const row = rows[index];
    const plain = !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
    const mod = (e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey;
    let next: [number, number] | null = null;
    if (plain && e.key === "ArrowDown") next = [index + 1, ci];
    else if (plain && e.key === "ArrowUp") next = [index - 1, ci];
    else if (plain && e.key === "ArrowRight") next = [index, ci + 1];
    else if (plain && e.key === "ArrowLeft") next = [index, ci - 1];
    else if (plain && e.key === "PageDown") next = [index + PAGE_ROWS, ci];
    else if (plain && e.key === "PageUp") next = [index - PAGE_ROWS, ci];
    else if (e.key === "Home" && (plain || mod)) next = [mod ? 0 : index, 0];
    else if (e.key === "End" && (plain || mod)) next = [mod ? rows.length - 1 : index, cols.length - 1];
    if (next) {
      e.preventDefault();
      moveTo(next[0], cols[Math.max(0, Math.min(next[1], cols.length - 1))]);
      return;
    }
    // Enter and Space of the Undo button are its own (they reach none of the keys below).
    if (!row) return;
    if (plain && (e.key === "Enter" || e.key === "F2") && isTextCol(col)) {
      e.preventDefault();
      startEdit(row.id, col);
    } else if (plain && e.key === " " && col === "nullable") {
      e.preventDefault();
      toggleNull(row.id);
    } else if (plain && e.key === "Delete") {
      e.preventDefault();
      toggleDrop(row);
    } else if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey)) {
      e.preventDefault();
      const rect = at.getBoundingClientRect();
      setMenu({ kind: "row", id: row.id, col, x: rect.left, y: rect.bottom });
    }
  };

  const menuItems = (): { label: string; items: MenuItem[] } | null => {
    const row = menu ? rowById(menu.id) : undefined;
    if (!menu || !row) return null;
    const name = shownName(lineOf(row).v.name);
    if (menu.kind === "row") {
      const dropOff = lockReason ?? dropReason(row, primaryKey);
      const dropLabel =
        row.kind === "added" ? c.menu.removeColumn : row.dropped ? c.menu.restoreColumn : c.menu.dropColumn;
      return {
        label: c.rowMenuLabel(name),
        items: [
          { label: c.menu.newColumn, onSelect: addNew, disabled: lockReason !== null, reachable: true },
          {
            label: dropOff ? c.menu.off(dropLabel, dropOff) : dropLabel,
            onSelect: () => toggleDrop(row),
            disabled: dropOff !== null,
            reachable: true,
          },
          "separator",
          { label: c.menu.copyName, onSelect: () => copyName(row) },
        ],
      };
    }
    const v = lineOf(row).v;
    if (menu.col === "type") {
      return {
        label: c.cellMenuLabel(name),
        items: [
          { heading: c.menu.types },
          ...dataTypes(dialect).map((t) => ({
            label: t,
            indent: true,
            checked: v.typeName === t,
            onSelect: () => {
              setEditing(null);
              setType(row, t);
            },
          })),
        ],
      };
    }
    const d = v.default;
    const choice = (label: string, def: ColumnDefault, checked: boolean): MenuItem => ({
      label,
      checked,
      onSelect: () => {
        setEditing(null);
        setDefault(row, def);
      },
    });
    return {
      label: c.cellMenuLabel(name),
      items: [
        choice(c.menu.noDefault, { t: "none" }, d === null || d.t === "none"),
        choice(c.menu.null, { t: "null" }, d?.t === "null"),
        choice(c.menu.emptyString, { t: "expression", v: "''" }, d?.t === "expression" && d.v === "''"),
        choice(c.menu.currentTimestamp, { t: "expression", v: "CURRENT_TIMESTAMP" }, d?.t === "expression" && d.v === "CURRENT_TIMESTAMP"),
      ],
    };
  };
  const shownMenu = menuItems();

  const idBase = useId();
  const helpId = `${idBase}-help`;
  const menuKeys = formatShortcut(useEffectiveShortcut("grid.setValue"));
  const dropKeys = formatShortcut(useEffectiveShortcut("grid.deleteRows"));
  const errorOf = (row: EditorRow) => {
    if (!errors) return undefined;
    for (const id of entryIds(row)) if (errors[id] !== undefined) return errors[id];
    return undefined;
  };

  return (
    <div className="flex flex-col">
      {(lockReason || notice) && (
        <p role="status" className="border-b border-border px-3 py-1 text-sm text-muted">
          {lockReason ?? notice}
        </p>
      )}
      <table
        ref={tableRef}
        role="grid"
        aria-label={s.tabs.columns}
        aria-describedby={helpId}
        aria-readonly={lockReason !== null ? true : undefined}
        onKeyDown={onKeyDown}
        onFocus={(e) => {
          focused.current = e.target instanceof HTMLElement ? e.target : null;
          setFocusInside(true);
          // The roving cell follows the focus, however it came (Tab, a click, a menu closing).
          const [ri, col] = (e.target.closest("[data-cell]")?.getAttribute("data-cell") ?? "").split(":");
          const row = rows[Number(ri)];
          if (row && col && (active?.id !== row.id || active.col !== col)) setActive({ id: row.id, col: col as Col });
        }}
        onBlur={(e) => {
          if (e.relatedTarget instanceof Node && e.currentTarget.contains(e.relatedTarget)) return;
          // The focus left the grid (the element is still there): nothing to put back. An
          // element removed with the focus on it (some engines send a blur then) is kept.
          const left = e.target;
          queueMicrotask(() => {
            if (focused.current === left && left.isConnected) focused.current = null;
          });
          setFocusInside(false);
        }}
        className="w-full border-collapse"
      >
        <thead>
          <tr role="row">
            {cols.map((col) => (
              <th key={col} role="columnheader" scope="col" className={th}>
                {col === "change" ? c.changeHeader : s.columnHeaders[col]}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, index) => {
            const pr = problems.get(row.id);
            return (
              <ColumnRow
                key={row.id}
                {...row}
                index={index}
                cols={cols}
                dialect={dialect}
                isPk={isPkRow(row, primaryKey)}
                isFk={row.kind === "existing" && foreignKeyCols.has(row.original.name)}
                pName={pr?.name}
                pType={pr?.type}
                pDefault={pr?.default}
                pComment={pr?.comment}
                pRow={pr?.row}
                refused={errorOf(row)}
                activeCol={index === activeIndex ? activeCol : null}
                editing={editing?.id === row.id ? editing.col : null}
                text={editing?.id === row.id ? editing.text : ""}
                lockReason={lockReason}
                idBase={idBase}
                h={h}
              />
            );
          })}
        </tbody>
      </table>
      <p id={helpId} className="px-3 py-1 text-xs text-muted">
        {c.keysHelp(menuKeys, dropKeys)}
      </p>
      {shownMenu && menu && (
        <GridContextMenu
          x={menu.x}
          y={menu.y}
          label={shownMenu.label}
          items={shownMenu.items}
          onClose={() => setMenu(null)}
        />
      )}
    </div>
  );
}
