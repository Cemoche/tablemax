import { type KeyboardEvent, type MouseEvent, useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { useAction } from "../../lib/keymap";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import { hasKey } from "../../lib/records";
import type { AppError, Dialect, ObjectRef, TableInfo } from "../../lib/types";
import {
  EMPTY_DRAFT,
  type AddedIndex,
  type StructureDraft,
  columnNamesAfter,
  removeAddedIndex,
  toggleDropIndex,
  updateAddedIndex,
} from "./draft";
import { usePendingChanges, useTableRevision } from "../../stores/pendingChanges";
import { capabilitiesOf, useWorkspaces } from "../../stores/workspaces";
import { ContextMenu, type MenuAnchor, keyboardMenuAnchor, restoreFocusOnClose } from "../sidebar/ContextMenu";
import { indexDetails } from "./indexDetails";
import { shownMessage, shownName } from "./shownText";
import { Empty, badge, td, th } from "./tableStyles";

const s = strings.structure;
const t = strings.structureEdit.indexes;
const HEADERS = ["name", "columns", "unique", "type", "condition"] as const;
/** Column names listed before "and N more" (as the changes panel does). */
const MAX_LISTED = 20;

// ---------------------------------------------------------------------------------------
// The Columns field: a pure parser and writer of its text.
// ---------------------------------------------------------------------------------------

export type ColumnListError = "emptyItem" | "openQuote" | "afterQuote" | "strayQuote";

/**
 * Reads what the Columns field holds: names separated by commas, spaces around a name
 * ignored. A name with a comma, a double quote, or spaces at its ends is written in double
 * quotes, a double quote inside it twice (`"a,b"`, `"say ""hi"""`); nothing else is an
 * escape. Names are never guessed: text this cannot read exactly gives an `error` (and the
 * names read before it), and the caller keeps no column from it. A trailing comma is
 * ignored (a name is about to be typed); an empty name anywhere else is an error. The
 * names are not looked up in the table here.
 */
export function parseColumnList(text: string): { names: string[]; error: ColumnListError | null } {
  const names: string[] = [];
  const blank = (c: string) => c.trim() === "";
  const n = text.length;
  let i = 0;
  while (i < n) {
    while (i < n && blank(text[i])) i++;
    if (i >= n) break;
    if (text[i] === ",") return { names, error: "emptyItem" };
    let end: number;
    if (text[i] === '"') {
      let name = "";
      let j = i + 1;
      for (;;) {
        if (j >= n) return { names, error: "openQuote" };
        if (text[j] === '"') {
          if (text[j + 1] === '"') {
            name += '"';
            j += 2;
            continue;
          }
          j++;
          break;
        }
        name += text[j++];
      }
      while (j < n && blank(text[j])) j++;
      if (j < n && text[j] !== ",") return { names, error: "afterQuote" };
      if (name === "") return { names, error: "emptyItem" };
      names.push(name);
      end = j;
    } else {
      const comma = text.indexOf(",", i);
      end = comma < 0 ? n : comma;
      const name = text.slice(i, end).trim();
      if (name.includes('"')) return { names, error: "strayQuote" };
      names.push(name);
    }
    i = end + 1;
  }
  return { names, error: null };
}

/** The text `parseColumnList` reads back as `names`: quotes only where a name needs them. */
export function formatColumnList(names: readonly string[]): string {
  return names
    .map((name) =>
      name === "" || /[,"]/.test(name) || name.trim() !== name ? `"${name.replace(/"/g, '""')}"` : name,
    )
    .join(", ");
}

// ---------------------------------------------------------------------------------------
// What is wrong with an added index (names as the dialect compares them).
// ---------------------------------------------------------------------------------------

/**
 * A name as the engine compares it: exact on PostgreSQL (the generators always quote),
 * case-insensitive on MySQL and MariaDB, ASCII case-insensitive on SQLite (the backend's
 * `same_name`).
 */
export function foldName(dialect: Dialect, name: string): string {
  if (dialect === "postgres") return name;
  if (dialect === "sqlite") return name.replace(/[A-Z]/g, (c) => c.toLowerCase());
  return name.toLowerCase();
}

// Control (NUL included) and format characters, which the backend refuses in a name.
const HIDDEN_IN_NAME = /[\p{Cc}\p{Cf}]/u;

function nameProblem(info: TableInfo, draft: StructureDraft, dialect: Dialect, added: AddedIndex): string | null {
  const name = added.index.name;
  if (name.trim() === "") return t.nameEmpty;
  if (HIDDEN_IN_NAME.test(name)) return t.nameHidden;
  if (name.trim() !== name) return t.nameEdges;
  const same = foldName(dialect, name);
  const existing = info.indexes.find((x) => foldName(dialect, x.name) === same);
  if (existing) {
    // The generators run the drops first, but the backend still refuses a reused name.
    return hasKey(draft.droppedIndexes, existing.name) ? t.nameDropped(shownName(existing.name)) : t.nameTaken(shownName(name));
  }
  const at = draft.addedIndexes.findIndex((x) => x.tempId === added.tempId);
  const earlier = draft.addedIndexes.slice(0, at).some((x) => foldName(dialect, x.index.name) === same);
  return earlier ? t.nameAddedTwice(shownName(name)) : null;
}

function columnProblems(info: TableInfo, draft: StructureDraft, dialect: Dialect, added: AddedIndex): string[] {
  const columns = added.index.columns;
  if (columns.length === 0) return [t.columnsEmpty];
  const after = new Set(columnNamesAfter(info, draft).map((c) => foldName(dialect, c)));
  const out: string[] = [];
  columns.forEach((name, k) => {
    const same = foldName(dialect, name);
    if (columns.slice(0, k).some((c) => foldName(dialect, c) === same)) out.push(t.columnTwice(shownName(name)));
    if (after.has(same)) return;
    const loaded = info.columns.find((c) => foldName(dialect, c.name) === same);
    if (loaded && hasKey(draft.droppedColumns, loaded.name)) out.push(t.columnDropped(shownName(name)));
    else if (loaded && hasKey(draft.columns, loaded.name) && draft.columns[loaded.name].name !== undefined)
      out.push(t.columnRenamed(shownName(name), shownName(draft.columns[loaded.name].name as string)));
    else out.push(t.columnUnknown(shownName(name)));
  });
  return out;
}

const SYNTAX: Record<ColumnListError, string> = {
  emptyItem: t.syntaxEmptyItem,
  openQuote: t.syntaxOpenQuote,
  afterQuote: t.syntaxAfterQuote,
  strayQuote: t.syntaxStrayQuote,
};

/** Why an existing index cannot be dropped here, else null. */
function undroppable(dialect: Dialect, index: TableInfo["indexes"][number]): string | null {
  if (index.primary) return t.primaryKeyCannotBeDropped;
  if (dialect === "sqlite" && index.name.toLowerCase().startsWith("sqlite_autoindex_")) return t.constraintCannotBeDropped;
  return null;
}

// ---------------------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------------------

const input =
  "w-full min-w-24 rounded-sm border border-border bg-bg px-1 py-0.5 outline-none focus-visible:focus-ring-inset aria-[invalid=true]:border-danger";
const rowButton =
  "shrink-0 rounded-sm border border-border px-2 py-0.5 hover:bg-surface-2 outline-none focus-visible:focus-ring-inset aria-disabled:opacity-40 aria-disabled:hover:bg-transparent";
const pendingBadge = "rounded-sm px-1 font-mono text-xs font-semibold";

/** The columns of an index as a list of names, cut after `MAX_LISTED`. */
function columnsText(columns: readonly string[]): string {
  const shown = columns.slice(0, MAX_LISTED).map((c) => {
    const name = shownName(c);
    return /[,"]/.test(c) ? `"${name.replace(/"/g, '""')}"` : name;
  });
  if (columns.length > MAX_LISTED) shown.push(strings.structureEdit.changes.moreColumns(columns.length - MAX_LISTED));
  return shown.join(", ");
}

/**
 * The Index view of a table tab: one row per index with its name (and a primary badge),
 * columns, uniqueness, access method and partial condition. It reads the table info from the
 * backend (Refresh, and every change of the table's structure revision, reads it again from
 * the database).
 *
 * With a `tabId`, on a table of a connection whose `structureEditing` is on, it also edits
 * the tab's structure draft in the pending changes store (and only there: every state of a
 * row, a field's text apart, is read from the draft): an existing index is dropped or
 * restored, an index added with `+ Index` is a row with its Name, Columns and Unique. Nothing
 * is sent from here and no SQL is written: the changes panel shows the SQL and commits.
 */
export function IndexView({
  workspaceId,
  tabId,
  object,
}: {
  workspaceId: string;
  /** The table tab this view belongs to; without it the view is read-only. */
  tabId?: string;
  object: ObjectRef;
}) {
  const [state, setState] = useState<{ info: TableInfo | null; error: AppError | null }>({ info: null, error: null });
  const [pending, setPending] = useState(true);
  const run = useRef(0);
  const revision = useTableRevision(workspaceId, object);
  /** The table and revision of the last load (a revision not read yet is read from the database). */
  const loaded = useRef<{ key: string; revision: number } | null>(null);

  const load = useCallback(
    (refresh: boolean) => {
      // The newest load wins: an older answer arriving late is dropped.
      const id = ++run.current;
      setPending(true);
      ipc.tableInfo(workspaceId, object, refresh).then(
        (info) => id === run.current && (setState({ info, error: null }), setPending(false)),
        (e) => id === run.current && (setState({ info: null, error: toAppError(e) }), setPending(false)),
      );
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [workspaceId, object.schema, object.name],
  );

  useEffect(() => {
    const key = JSON.stringify([workspaceId, object.schema, object.name]);
    const same = loaded.current?.key === key;
    const fresh = revision !== (same ? loaded.current?.revision : 0);
    loaded.current = { key, revision };
    // Stale metadata and what was typed against it go: the new structure is read first.
    setState({ info: null, error: null });
    setTyped({});
    setMenu(null);
    load(fresh);
    return () => {
      run.current++;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [load, revision]);

  // ---- the draft and what may be edited ----
  const workspace = useWorkspaces((st) => st.workspaces.find((w) => w.id === workspaceId));
  // Only read once `editable` (a SQL dialect) holds.
  const dialect: Dialect = workspace?.dialect ?? "postgres";
  const hasDialect = workspace?.dialect != null;
  const structureEditing = workspace ? capabilitiesOf(workspace).structureEditing : false;
  const draft = usePendingChanges((st) => (tabId ? st.tabs[tabId]?.structure : undefined)) ?? EMPTY_DRAFT;
  const errors = usePendingChanges((st) => (tabId ? st.tabs[tabId]?.errors : undefined));
  const busy = usePendingChanges(
    (st) => !!tabId && ((st.committing[tabId] ?? false) || (st.awaitingReload[tabId] ?? false) || st.confirming[tabId] !== undefined),
  );
  const rowChanges = usePendingChanges((st) => (tabId ? st.rowCount(tabId) > 0 : false));
  const info = state.info;
  const editable = !!tabId && structureEditing && hasDialect && info?.kind === "table";
  /** Why every control is off right now, else null. */
  const offReason = pending ? t.loading : busy ? t.locked : rowChanges ? strings.structureEdit.store.rowChangesFirst : null;

  const edit = (touched: string[], fn: (d: StructureDraft) => StructureDraft) =>
    !!tabId && usePendingChanges.getState().editStructure(tabId, object, touched, fn);

  // What the Columns fields hold while typed: a text that still reads as the draft's list.
  const [typed, setTyped] = useState<Record<string, string>>({});
  const [menu, setMenu] = useState<{ anchor: MenuAnchor; row: string } | null>(null);
  const root = useRef<HTMLDivElement>(null);

  type Row = { id: string; existing: TableInfo["indexes"][number] } | { id: string; added: AddedIndex; position: number };
  const rows = useMemo<Row[]>(() => {
    if (!info) return [];
    return [
      ...info.indexes.map((existing, n) => ({ id: `i:${n}`, existing })),
      ...(editable ? draft.addedIndexes.map((added, k) => ({ id: `a:${added.tempId}`, added, position: k + 1 })) : []),
    ];
  }, [info, draft.addedIndexes, editable]);

  /** Focus goes to the neighbour of a row that leaves, so it never falls to the page. */
  const focusNeighbour = (rowId: string) => {
    const els = [...(root.current?.querySelectorAll<HTMLElement>("tr[data-index-row]") ?? [])];
    const at = els.findIndex((e) => e.dataset.indexRow === rowId);
    const next = els[at + 1] ?? els[at - 1];
    (next?.querySelector<HTMLElement>("[data-row-focus]") ?? root.current)?.focus();
  };

  const toggleRow = (row: Row) => {
    if (!editable || offReason) return;
    if ("existing" in row) {
      if (undroppable(dialect, row.existing)) return;
      const name = row.existing.name;
      edit([`dropIndex:${name}`], (d) => toggleDropIndex(d, name));
    } else {
      const tempId = row.added.tempId;
      focusNeighbour(row.id);
      edit([`addIndex:${tempId}`], (d) => removeAddedIndex(d, tempId));
    }
  };

  // The action bound to the delete shortcut acts on the row holding the focus (never from a field).
  useAction(
    "grid.deleteRows",
    () => {
      const at = document.activeElement;
      if (!root.current || !at || !root.current.contains(at)) return;
      const id = at.closest<HTMLElement>("tr[data-index-row]")?.dataset.indexRow;
      const row = rows.find((r) => r.id === id);
      if (row) toggleRow(row);
    },
    { enabled: editable, skipInEditable: true },
  );

  // A row added with `+ Index` takes the focus in its name field (not one restored with the draft).
  const seenAdded = useRef<Set<string> | null>(null);
  useEffect(() => {
    if (!editable || !info) {
      seenAdded.current = null;
      return;
    }
    const ids = new Set(draft.addedIndexes.map((a) => a.tempId));
    const before = seenAdded.current;
    seenAdded.current = ids;
    if (!before) return;
    const fresh = draft.addedIndexes.find((a) => !before.has(a.tempId));
    if (fresh)
      root.current?.querySelector<HTMLElement>(`tr[data-index-row="a:${fresh.tempId}"] [data-name-field]`)?.focus();
  }, [editable, info, draft.addedIndexes]);

  const openMenu = (row: Row, anchor: MenuAnchor | null) => {
    if (!editable || !anchor) return;
    if ("existing" in row && undroppable(dialect, row.existing)) return;
    setMenu({ anchor, row: row.id });
  };
  const onRowKeyDown = (row: Row) => (e: KeyboardEvent<HTMLElement>) => openMenu(row, keyboardMenuAnchor(e));
  const onRowContextMenu = (row: Row) => (e: MouseEvent<HTMLElement>) => {
    if (!editable) return;
    e.preventDefault();
    openMenu(row, { x: e.clientX, y: e.clientY });
  };

  const hasAdded = editable && draft.addedIndexes.length > 0;
  const hintId = `${useId()}-hint`;

  const body = () => {
    if (state.error) return <p role="alert" className="p-3 text-danger-text">{s.loadFailed(state.error.message)}</p>;
    if (!info) return <Empty text={s.loading} />;
    if (rows.length === 0) return <Empty text={s.noIndexes} />;
    return (
      <>
        <table aria-label={s.indexView.label} aria-busy={pending} className="w-full border-collapse">
          <thead>
            <tr>
              {HEADERS.map((k) => (
                <th key={k} scope="col" className={th}>
                  {s.indexView.headers[k]}
                </th>
              ))}
              {editable && (
                <th scope="col" className={th}>
                  {t.actionsHeader}
                </th>
              )}
            </tr>
          </thead>
          <tbody>
            {rows.map((row) =>
              "existing" in row ? (
                <ExistingRow
                  key={row.id}
                  row={row}
                  editable={editable}
                  dropped={editable && hasKey(draft.droppedIndexes, row.existing.name)}
                  reason={editable ? (undroppable(dialect, row.existing) ?? offReason) : null}
                  refused={errors?.[`dropIndex:${row.existing.name}`]}
                  onToggle={() => toggleRow(row)}
                  onKeyDown={onRowKeyDown(row)}
                  onContextMenu={onRowContextMenu(row)}
                />
              ) : (
                <AddedRow
                  key={row.id}
                  row={row}
                  hintId={hintId}
                  nameError={nameProblem(info, draft, dialect, row.added)}
                  columnErrors={columnProblems(info, draft, dialect, row.added)}
                  typed={typed[row.added.tempId]}
                  refused={errors?.[`addIndex:${row.added.tempId}`]}
                  off={offReason}
                  onName={(name) =>
                    edit([`addIndex:${row.added.tempId}`], (d) => updateAddedIndex(d, row.added.tempId, { name }, object.name))
                  }
                  onColumns={(text) => {
                    const { names, error } = parseColumnList(text);
                    setTyped((p) => ({ ...p, [row.added.tempId]: text }));
                    // Text that cannot be read keeps no column: the commit would be refused, never guess.
                    edit([`addIndex:${row.added.tempId}`], (d) =>
                      updateAddedIndex(d, row.added.tempId, { columns: error ? [] : names }, object.name),
                    );
                  }}
                  onUnique={(unique) =>
                    edit([`addIndex:${row.added.tempId}`], (d) => updateAddedIndex(d, row.added.tempId, { unique }, object.name))
                  }
                  onRemove={() => toggleRow(row)}
                  onKeyDown={onRowKeyDown(row)}
                  onContextMenu={onRowContextMenu(row)}
                />
              ),
            )}
          </tbody>
        </table>
        {hasAdded && (
          <p id={hintId} className="px-2 py-1 text-xs text-muted">
            {t.columnsSyntax}
          </p>
        )}
      </>
    );
  };

  const menuRow = menu ? rows.find((r) => r.id === menu.row) : undefined;
  return (
    <div ref={root} tabIndex={-1} className="flex h-full flex-col bg-bg text-fg outline-none">
      <div className="flex items-center justify-end border-b border-border px-2 py-1">
        <button
          type="button"
          aria-busy={pending}
          onClick={() => load(true)}
          className="rounded-sm border border-border px-2 py-1 outline-none focus-visible:focus-ring"
        >
          {s.refresh}
        </button>
      </div>
      <div className="min-h-0 flex-1 overflow-auto">{body()}</div>
      {menu && menuRow && (
        <ContextMenu
          label={t.menuLabel}
          anchor={menu.anchor}
          items={[
            "added" in menuRow
              ? { label: t.removeItem, run: () => toggleRow(menuRow) }
              : {
                  label: hasKey(draft.droppedIndexes, menuRow.existing.name) ? t.restoreItem : t.dropItem,
                  run: () => toggleRow(menuRow),
                },
          ]}
          onClose={(reason, pressed) => {
            const id = menu.row;
            setMenu(null);
            restoreFocusOnClose(
              reason,
              () => root.current?.querySelector<HTMLElement>(`tr[data-index-row="${id}"] [data-row-focus]`)?.focus(),
              pressed,
            );
          }}
        />
      )}
    </div>
  );
}

function ExistingRow({
  row,
  editable,
  dropped,
  reason,
  refused,
  onToggle,
  onKeyDown,
  onContextMenu,
}: {
  row: { id: string; existing: TableInfo["indexes"][number] };
  editable: boolean;
  dropped: boolean;
  /** Why the button is off (null: on). */
  reason: string | null;
  refused: string | undefined;
  onToggle: () => void;
  onKeyDown: (e: KeyboardEvent<HTMLElement>) => void;
  onContextMenu: (e: MouseEvent<HTMLElement>) => void;
}) {
  const i = row.existing;
  const d = indexDetails(i.definition);
  const name = shownName(i.name);
  const type = shownName(d.type);
  const condition = shownName(d.condition);
  return (
    <tr
      data-index-row={row.id}
      data-dropped={dropped || undefined}
      onKeyDown={editable ? onKeyDown : undefined}
      onContextMenu={editable ? onContextMenu : undefined}
      className={dropped ? "bg-pending-delete text-deleted-text" : undefined}
    >
      <td className={`${td} max-w-[24rem]`}>
        <span className="flex items-center gap-1">
          <span className={`min-w-0 truncate ${dropped ? "line-through" : ""}`} {...tipIfCut(name)}>
            {name}
          </span>
          {i.primary && <span className={badge}>{s.primary}</span>}
          {dropped && <span className={`${pendingBadge} bg-pending-delete`}>{t.badgeDropped}</span>}
        </span>
        {refused && <p className="text-danger-text">{t.refused(shownMessage(refused))}</p>}
      </td>
      <td className={`${td} max-w-[24rem]`}>
        <span className={`block min-w-0 truncate ${dropped ? "line-through" : ""}`} {...tipIfCut(columnsText(i.columns))}>
          {columnsText(i.columns)}
        </span>
      </td>
      <td className={td}>{i.unique ? s.yes : s.no}</td>
      <td className={`${td} max-w-[24rem] font-mono`}>
        <span className="block min-w-0 truncate" {...tipIfCut(type)}>
          {type}
        </span>
      </td>
      <td className={`${td} max-w-[24rem] font-mono`}>
        <span className="block min-w-0 truncate" {...tipIfCut(condition)}>
          {condition}
        </span>
      </td>
      {editable && (
        <td className={td}>
          <button
            type="button"
            data-row-focus=""
            aria-label={dropped ? t.restoreLabel(name) : t.dropLabel(name)}
            className={rowButton}
            {...tip(reason)}
            {...softDisabled(reason !== null, onToggle)}
          >
            {dropped ? t.restore : t.drop}
          </button>
        </td>
      )}
    </tr>
  );
}

function AddedRow({
  row,
  hintId,
  nameError,
  columnErrors,
  typed,
  refused,
  off,
  onName,
  onColumns,
  onUnique,
  onRemove,
  onKeyDown,
  onContextMenu,
}: {
  row: { id: string; added: AddedIndex; position: number };
  hintId: string;
  nameError: string | null;
  columnErrors: string[];
  /** What the Columns field holds as typed, while it still reads as the draft's list. */
  typed: string | undefined;
  refused: string | undefined;
  off: string | null;
  onName: (name: string) => void;
  onColumns: (text: string) => void;
  onUnique: (unique: boolean) => void;
  onRemove: () => void;
  onKeyDown: (e: KeyboardEvent<HTMLElement>) => void;
  onContextMenu: (e: MouseEvent<HTMLElement>) => void;
}) {
  const { added, position } = row;
  const base = useId();
  const nameErr = `${base}-name-err`;
  const colsErr = `${base}-cols-err`;
  // The typed text counts only while it still reads as the draft's columns (else: the draft's).
  const parsed = typed === undefined ? null : parseColumnList(typed);
  const consistent =
    parsed !== null &&
    (parsed.error
      ? added.index.columns.length === 0
      : parsed.names.length === added.index.columns.length && parsed.names.every((n, k) => n === added.index.columns[k]));
  const columnsValue = consistent ? (typed as string) : formatColumnList(added.index.columns);
  const syntax = consistent && parsed?.error ? SYNTAX[parsed.error] : null;
  const problems = syntax ? [syntax] : columnErrors;
  const shownProblems = problems.slice(0, MAX_LISTED);
  const readOnly = off !== null;
  return (
    <tr
      data-index-row={row.id}
      onKeyDown={onKeyDown}
      onContextMenu={onContextMenu}
      className="bg-pending-insert"
    >
      <td className={td}>
        <span className="flex items-center gap-1">
          <span className={`${pendingBadge} shrink-0 bg-pending-insert`}>{t.badgeNew}</span>
          <input
            type="text"
            data-name-field=""
            data-row-focus=""
            aria-label={t.nameField(position)}
            aria-invalid={nameError !== null}
            aria-describedby={nameError ? nameErr : undefined}
            placeholder={t.namePlaceholder}
            value={added.index.name}
            readOnly={readOnly}
            onChange={(e) => onName(e.target.value)}
            className={input}
            {...tip(off)}
          />
        </span>
        {nameError && (
          <p id={nameErr} className="text-danger-text">
            {nameError}
          </p>
        )}
        {refused && <p className="text-danger-text">{t.refused(shownMessage(refused))}</p>}
      </td>
      <td className={td}>
        <input
          type="text"
          aria-label={t.columnsField(position)}
          aria-invalid={problems.length > 0}
          aria-describedby={`${hintId}${problems.length > 0 ? ` ${colsErr}` : ""}`}
          placeholder={t.columnsPlaceholder}
          value={columnsValue}
          readOnly={readOnly}
          onChange={(e) => onColumns(e.target.value)}
          className={input}
          {...tip(off)}
        />
        {problems.length > 0 && (
          <ul id={colsErr} className="text-danger-text">
            {shownProblems.map((p) => (
              <li key={p}>{p}</li>
            ))}
            {problems.length > shownProblems.length && (
              <li>{strings.structureEdit.changes.moreColumns(problems.length - shownProblems.length)}</li>
            )}
          </ul>
        )}
      </td>
      <td className={td}>
        <input
          type="checkbox"
          aria-label={t.uniqueField(position)}
          checked={added.index.unique}
          // Off, but not gone from the tab order (a native `disabled` would drop its tooltip).
          onChange={(e) => !readOnly && onUnique(e.target.checked)}
          aria-disabled={readOnly || undefined}
          className="accent-accent-control outline-none focus-visible:focus-ring"
          {...tip(off)}
        />
      </td>
      <td className={`${td} text-muted`}>—</td>
      <td className={`${td} text-muted`}>—</td>
      <td className={td}>
        <button
          type="button"
          aria-label={t.removeLabel(position)}
          className={rowButton}
          {...tip(off)}
          {...softDisabled(off !== null, onRemove)}
        >
          {t.remove}
        </button>
      </td>
    </tr>
  );
}
