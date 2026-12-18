import { type KeyboardEvent, type MouseEvent, memo, useCallback, useEffect, useId, useRef } from "react";
import { isModKey } from "../../lib/platform";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { ProcessInfo } from "../../lib/types";
import { type ProcessColumn, type ProcessSort, oneLine, processCell } from "./processRows";
import { useSyncRef } from "../../lib/useSyncRef";

const S = strings.processes;

/** Characters of a cell, and of its tooltip: the whole statement is read in the dialog's pane. */
const CELL_CHARS = 200;
const TIP_CHARS = 600;
/** Rows moved by Page Up / Page Down. */
const PAGE_ROWS = 10;

/**
 * The selected processes, by id (never by row index: rows move with each refresh, sort and
 * filter). `active` is the row the keyboard is on, `anchor` where a Shift range starts.
 */
export interface ProcessSelection {
  ids: ReadonlySet<number>;
  active: number | null;
  anchor: number | null;
}

export const NO_SELECTION: ProcessSelection = { ids: new Set(), active: null, anchor: null };

const only = (id: number): ProcessSelection => ({ ids: new Set([id]), active: id, anchor: id });

function toggled(sel: ProcessSelection, id: number): ProcessSelection {
  const ids = new Set(sel.ids);
  if (!ids.delete(id)) ids.add(id);
  return { ids, active: id, anchor: id };
}

/** The rows from the anchor to `id`, in the order shown. */
function rangeTo(sel: ProcessSelection, order: number[], id: number): ProcessSelection {
  const from = sel.anchor === null ? -1 : order.indexOf(sel.anchor);
  const to = order.indexOf(id);
  if (from < 0) return only(id);
  return { ids: new Set(order.slice(Math.min(from, to), Math.max(from, to) + 1)), active: id, anchor: sel.anchor };
}

/** `sel` without the processes that are not in `present` any more (ended, or filtered out). */
export function keepSelected(sel: ProcessSelection, present: ReadonlySet<number>): ProcessSelection {
  const ids = new Set([...sel.ids].filter((id) => present.has(id)));
  const active = sel.active !== null && present.has(sel.active) ? sel.active : null;
  const anchor = sel.anchor !== null && present.has(sel.anchor) ? sel.anchor : null;
  if (ids.size === sel.ids.size && active === sel.active && anchor === sel.anchor) return sel;
  return { ids, active, anchor };
}

const headCell =
  "sticky top-0 h-7 border-r border-b border-grid-sep bg-grid-head p-0 text-left font-medium whitespace-nowrap text-head-text";
const sortButton =
  "flex h-full w-full items-center gap-1 px-2 text-left outline-none hover:bg-seg-sel focus-visible:focus-ring-inset";
const cell = "h-[26px] truncate border-r border-grid-sep px-2 whitespace-nowrap";

interface RowProps {
  process: ProcessInfo;
  index: number;
  domId: string;
  columns: ProcessColumn[];
  selected: boolean;
  active: boolean;
  onPress: (e: MouseEvent, id: number) => void;
  onPick: (e: MouseEvent, id: number) => void;
}

/** One process. Memoized: moving the selection redraws two rows, not the whole list. */
const ProcessRow = memo(function ProcessRow(r: RowProps) {
  const p = r.process;
  const fill = r.selected
    ? "bg-row-selected text-row-selected-text"
    : `${r.index % 2 === 0 ? "bg-row-a" : "bg-row-b"} text-cell-text`;
  return (
    <tr
      id={r.domId}
      role="row"
      aria-rowindex={r.index + 2}
      aria-selected={r.selected}
      onMouseDown={(e) => r.onPress(e, p.id)}
      onClick={(e) => r.onPick(e, p.id)}
      className={`scroll-mt-7 ${fill}`}
    >
      {r.columns.map((c, n) => {
        const whole = processCell(p, c);
        const shown = oneLine(whole, CELL_CHARS);
        const hint = shown.cut ? tip(oneLine(whole, TIP_CHARS).text) : tipIfCut(shown.text);
        // The active row's first cell carries the grid's focus mark.
        const mark = n === 0 && r.active ? "group-focus-visible:focus-ring-inset" : "";
        const kind = c.numeric
          ? "max-w-[10rem] text-right tabular-nums"
          : c.key === "query"
            ? "max-w-[44rem] font-mono"
            : "max-w-[16rem]";
        return (
          <td key={c.key} role="gridcell" className={`${cell} ${kind} ${mark}`} {...hint}>
            {shown.text}
          </td>
        );
      })}
    </tr>
  );
});

interface Props {
  /** The rows to draw, filtered, sorted and capped by the dialog. */
  rows: ProcessInfo[];
  /** How many match the filters (`rows` may be capped below it). */
  matching: number;
  columns: ProcessColumn[];
  sort: ProcessSort;
  onSort: (key: keyof ProcessInfo) => void;
  selection: ProcessSelection;
  onSelection: (next: ProcessSelection) => void;
}

/**
 * The process grid: a read-only ARIA grid drawn with table elements. The cells show text
 * written by other sessions (statements, application names): it is rendered as text nodes
 * only, on one line, cut at {@link CELL_CHARS} characters.
 *
 * The grid itself holds the focus and names its active row (`aria-activedescendant`), so a
 * refresh that moves, adds or removes rows never takes the focus away, and rows are keyed by
 * process id, so the scroll position and the selection stay too.
 *
 * Keys: ↑ ↓ Home End Page Up / Down select one row; with Shift they extend the selection,
 * with Ctrl (⌘) they move without selecting; Space selects or unselects the active row;
 * Ctrl+A selects every row shown. A press selects, Ctrl+press toggles, Shift+press extends.
 */
export function ProcessTable({ rows, matching, columns, sort, onSort, selection, onSelection }: Props) {
  const gridRef = useRef<HTMLDivElement>(null);
  const domId = useId();
  const rowId = (id: number) => `${domId}-p${id}`;
  const order = rows.map((p) => p.id);
  const active = selection.active !== null && order.includes(selection.active) ? selection.active : null;

  // Only a key press scrolls (to the row it moved to): a refresh never does.
  const reveal = useRef<number | null>(null);
  useEffect(() => {
    if (reveal.current === null) return;
    document.getElementById(`${domId}-p${reveal.current}`)?.scrollIntoView({ block: "nearest" });
    reveal.current = null;
  });

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    // Keys of the grid itself, not of a header button inside it.
    if (e.target !== e.currentTarget || e.altKey || order.length === 0) return;
    const last = order.length - 1;
    const at = active === null ? -1 : order.indexOf(active);
    const mod = isModKey(e);
    let next: number;
    switch (e.key) {
      case "ArrowDown":
        next = Math.min(at + 1, last);
        break;
      case "ArrowUp":
        next = Math.max(at - 1, 0);
        break;
      case "PageDown":
        next = Math.min(Math.max(at, 0) + PAGE_ROWS, last);
        break;
      case "PageUp":
        next = Math.max(at - PAGE_ROWS, 0);
        break;
      case "Home":
        next = 0;
        break;
      case "End":
        next = last;
        break;
      case " ":
        e.preventDefault();
        if (active !== null) onSelection(toggled(selection, active));
        return;
      case "a":
      case "A":
        if (!mod || e.shiftKey) return;
        e.preventDefault();
        onSelection({ ids: new Set(order), active: active ?? order[0], anchor: order[0] });
        return;
      default:
        return;
    }
    e.preventDefault();
    const id = order[next];
    reveal.current = id;
    if (e.shiftKey) onSelection(rangeTo(selection, order, id));
    else if (mod) onSelection({ ...selection, active: id });
    else onSelection(only(id));
  };

  const onPress = useCallback((e: MouseEvent) => {
    if (!e.shiftKey) return;
    // Shift+press extends the row selection, not a text selection across the rows.
    e.preventDefault();
    gridRef.current?.focus({ preventScroll: true });
  }, []);

  // The rows keep one handler (they are memoized); it reads the selection of the last render.
  const pick = (e: MouseEvent, id: number) => {
    if (e.shiftKey) onSelection(rangeTo(selection, order, id));
    else if (isModKey(e)) onSelection(toggled(selection, id));
    else onSelection(only(id));
  };
  const pickRef = useRef(pick);
  useSyncRef(pickRef, pick);
  const onPick = useCallback((e: MouseEvent, id: number) => pickRef.current(e, id), []);

  return (
    <div
      ref={gridRef}
      role="grid"
      aria-label={S.gridLabel}
      aria-multiselectable="true"
      aria-readonly="true"
      aria-rowcount={matching + 1}
      aria-colcount={columns.length}
      aria-activedescendant={active === null ? undefined : rowId(active)}
      tabIndex={0}
      onKeyDown={onKeyDown}
      className="group min-h-0 flex-1 overflow-auto bg-row-a text-sm outline-none focus-visible:focus-ring-inset"
    >
      <table role="presentation" className="w-max min-w-full border-separate border-spacing-0">
        <thead role="rowgroup">
          <tr role="row" aria-rowindex={1}>
            {columns.map((c) => {
              const dir = sort[0] === c.key ? sort[1] : null;
              return (
                <th
                  key={c.key}
                  role="columnheader"
                  aria-sort={dir === null ? "none" : dir === "asc" ? "ascending" : "descending"}
                  className={headCell}
                >
                  <button type="button" className={sortButton} onClick={() => onSort(c.key)}>
                    {c.label}
                    {dir !== null && <span aria-hidden="true">{dir === "asc" ? S.sortAsc : S.sortDesc}</span>}
                  </button>
                </th>
              );
            })}
          </tr>
        </thead>
        <tbody role="rowgroup">
          {rows.map((p, i) => (
            <ProcessRow
              key={p.id}
              process={p}
              index={i}
              domId={rowId(p.id)}
              columns={columns}
              selected={selection.ids.has(p.id)}
              active={p.id === active}
              onPress={onPress}
              onPick={onPick}
            />
          ))}
        </tbody>
      </table>
    </div>
  );
}
