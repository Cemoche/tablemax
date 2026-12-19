import { ChevronDown, SlidersHorizontal } from "lucide-react";
import { type FocusEvent, type KeyboardEvent, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import { type KeymapActionId, effectiveShortcut, effectiveShortcuts } from "../../lib/keymap";
import { ariaShortcut, formatShortcut } from "../../lib/platform";
import { readRawCondition } from "../../lib/quickFilter";
import { matchCombination } from "../../lib/shortcuts";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { Dialect, Filter, FilterCombine, FilterOp, WherePreview } from "../../lib/types";
import { useSettings } from "../../stores/settings";
import {
  ANY_COLUMN,
  arityOf,
  type DraftColumn,
  draftsFromFilters,
  type FilterDraft,
  filtersFromDrafts,
  newDraft,
  opsFor,
  RAW_SQL,
  withColumn,
  withOp,
} from "./filterDrafts";
import { FilterSqlPreview, type SqlPreviewState } from "./FilterSqlPreview";
import { type MenuEntry, MenuButton } from "./MenuButton";
import { useSyncRef } from "../../lib/useSyncRef";

interface Props {
  /** The bar's element id (the Filters button controls it). */
  id: string;
  dialect: Dialect;
  columns: string[];
  /** The applied filters (the view's) and how they are joined: the rows follow them. */
  filters: Filter[];
  combine: FilterCombine;
  /** False when the filters were not applied (changes pending): the rows stay as typed. */
  onApply: (filters: Filter[], combine: FilterCombine) => boolean;
  /** Escape, Hide in the ⚙ menu, or the Filters key (Ctrl+F) inside the bar. */
  onClose: () => void;
  /** False while the bar is hidden (it stays mounted): its SQL preview and menus close. */
  open?: boolean;
  /** The WHERE clause these filters give, with placeholders (the SQL button); absent: no SQL button. */
  previewSql?: (filters: Filter[], combine: FilterCombine) => Promise<WherePreview>;
  /** Each new value above 0 puts the focus on the first row (the bar was opened from the keyboard or its button). */
  focusSeq: number;
  /** "Filter with column" (grid header menu): each new `seq` starts a row on `column` and focuses its value. */
  start?: { column: string; seq: number } | null;
  /**
   * Why no filter can be applied now (changes are pending), else null: Apply, Apply All and
   * Clear are off, with this as their tooltip.
   */
  blocked?: string | null;
  /**
   * Export opens the export window on the rows the applied filters give (import / export
   * plan, Task 9). Absent (a connection that cannot export): Export stays off, with a tooltip.
   */
  onExport?: () => void;
}

const f = strings.filters;
const field =
  "h-6 min-w-0 rounded-md border border-pill-border bg-search px-1.5 text-sm text-text outline-none placeholder:text-text-2 focus-visible:focus-ring-inset";
const button =
  "flex h-6 min-w-6 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-expanded:bg-seg-sel aria-disabled:text-icon-dim aria-disabled:hover:bg-btn";
/** Which control of a row has the focus: Up / Down keep it on the same one. */
type Field = "enabled" | "column" | "op" | "value" | "apply" | "remove" | "add";

// <select> values: column names are free text, so the two special choices cannot collide.
const columnValue = (c: DraftColumn) => (c === ANY_COLUMN ? "any" : c === RAW_SQL ? "raw" : `c:${c}`);
const columnFromValue = (v: string): DraftColumn =>
  v === "any" ? ANY_COLUMN : v === "raw" ? RAW_SQL : v.slice(2);

const keyOf = (filters: Filter[], combine: FilterCombine) => JSON.stringify([filters, combine]);

interface Rows {
  rows: FilterDraft[];
  /** Rows added blank and never touched: Apply All leaves them out (no `col = ''` by accident). */
  blank: Set<string>;
  /** Rows turned off (their checkbox, Ctrl+B): Apply All leaves them out. */
  off: Set<string>;
  /** The filters each applied row gave when it was applied. */
  applied: Record<string, Filter[]>;
  /** Applied rows changed since: no longer tinted (what is applied is still their old filters). */
  dirty: Set<string>;
}

/** The applied filters as rows (checked, applied), else one blank row. */
function rowsFrom(filters: Filter[], columns: string[]): Rows {
  if (filters.length === 0) {
    const d = newDraft(columns);
    return { rows: [d], blank: new Set([d.id]), off: new Set(), applied: {}, dirty: new Set() };
  }
  const rows = draftsFromFilters(filters);
  const applied = Object.fromEntries(rows.map((r, i) => [r.id, [filters[i]]]));
  return { rows, blank: new Set(), off: new Set(), applied, dirty: new Set() };
}

const without = <T,>(s: Set<T>, v: T) => {
  if (!s.has(v)) return s;
  const n = new Set(s);
  n.delete(v);
  return n;
};

/**
 * The filter bar above the grid (spec §2.3, #103). One row per condition:
 * `[✓] [column] [operator] [value…] [Apply] [−] [+]` (checkbox Ctrl+B, Apply Enter: this
 * condition alone, − Ctrl+Shift+I, + Ctrl+I). Under the rows one footer line:
 * `[⚙] [Export] [SQL]`, the shortcut hints (from the
 * live keymap), `[Clear] [Apply All ⌄]`;
 * the ⌄ menu applies with AND (Ctrl+Enter) or OR (Ctrl+Shift+Enter). Ctrl+↑ / Ctrl+↓ move
 * between rows, the jump keys to the row's column and operator; Escape hides the bar.
 * Applied rows are tinted, with a bar on their left edge. Its keys act only while the
 * focus is in the bar, and never reach the table tab (where Ctrl+I adds a row).
 */
export function FilterBar({
  id,
  dialect,
  columns,
  filters,
  combine,
  onApply,
  onClose,
  open = true,
  previewSql,
  focusSeq,
  start = null,
  blocked = null,
  onExport,
}: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const uid = useId();
  const keymap = useSettings((s) => s.settings.keymap);
  const [state, setState] = useState(() => rowsFrom(filters, columns));
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [mode, setMode] = useState<FilterCombine>(combine);
  // Applied filters changed elsewhere (a quick filter, a foreign key, a reload of the tab)
  // rebuild the rows; the bar's own apply does not (what was typed and unchecked stays).
  const propsKey = keyOf(filters, combine);
  const [seen, setSeen] = useState(propsKey);
  const own = useRef<string | null>(null);
  if (seen !== propsKey) {
    setSeen(propsKey);
    if (propsKey !== own.current) {
      setState(rowsFrom(filters, columns));
      setErrors({});
      setMode(combine);
    }
  }
  // Once the rebuild is committed, the bar's own apply no longer stands for the props. A layout
  // effect: a passive one could run after an Apply click already set a fresh `own` key and null it.
  useLayoutEffect(() => {
    if (seen !== own.current) own.current = null;
  }, [seen]);
  const { rows, blank, off, applied, dirty } = state;

  /** Where the focus goes after the next render (a row added, removed or started). */
  const [focusTo, setFocusTo] = useState<{ row: string; field: "column" | "value" } | null>(null);
  useLayoutEffect(() => {
    if (!focusTo) return;
    setFocusTo(null);
    const rowEl = ref.current?.querySelector(`[data-row-id="${focusTo.row}"]`);
    const target =
      (focusTo.field === "value" && rowEl?.querySelector<HTMLElement>('[data-field="value"]')) ||
      rowEl?.querySelector<HTMLElement>('[data-field="column"]');
    target?.focus();
  }, [focusTo]);

  useEffect(() => {
    if (focusSeq <= 0) return;
    ref.current?.querySelector<HTMLElement>('[data-field="column"]')?.focus();
  }, [focusSeq]);

  const stateRef = useRef(state);
  useSyncRef(stateRef, state);
  const startSeq = start?.seq;
  useEffect(() => {
    if (!start) return;
    const s = stateRef.current;
    const last = s.rows[s.rows.length - 1];
    if (last && s.blank.has(last.id)) {
      // The blank row is reused (as typed by the user, it is no longer blank).
      setState({
        ...s,
        rows: s.rows.map((r) => (r === last ? withColumn(r, start.column) : r)),
        blank: without(s.blank, last.id),
      });
      setFocusTo({ row: last.id, field: "value" });
    } else {
      const d = withColumn(newDraft(columns), start.column);
      setState({ ...s, rows: [...s.rows, d] });
      setFocusTo({ row: d.id, field: "value" });
    }
    // Only a new request starts a row.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [startSeq]);

  const update = (rowId: string, fn: (d: FilterDraft) => FilterDraft) => {
    setState((s) => ({
      ...s,
      rows: s.rows.map((d) => (d.id === rowId ? fn(d) : d)),
      blank: without(s.blank, rowId),
      dirty: rowId in s.applied ? new Set(s.dirty).add(rowId) : s.dirty,
    }));
    setErrors((es) => {
      if (!(rowId in es)) return es;
      const next = { ...es };
      delete next[rowId];
      return next;
    });
  };

  /** Applies `chosen` rows joined by `how`; false (and messages) when a row is invalid or the apply is refused. */
  const applyRows = (chosen: FilterDraft[], how: FilterCombine): boolean => {
    const r = filtersFromDrafts(chosen, { columns, combine: how, dialect });
    setErrors(r.errors);
    if (Object.keys(r.errors).length > 0) return false;
    own.current = keyOf(r.filters, how);
    if (!onApply(r.filters, how)) {
      own.current = null;
      return false;
    }
    setState((s) => ({ ...s, applied: r.byRow, dirty: new Set() }));
    return true;
  };
  /** One row alone, with AND: the join control follows (it shows how the filters are applied). */
  const applyRow = (rowId: string) => {
    const row = rows.find((r) => r.id === rowId);
    if (!row) return;
    if (applyRows([row], "and")) setMode("and");
  };
  /** The join changes only when the apply went through: a refused one leaves what is applied. */
  const applyAll = (how: FilterCombine) => {
    if (applyRows(rows.filter((r) => !blank.has(r.id) && !off.has(r.id)), how)) setMode(how);
  };
  const toggle = (rowId: string) => setState((s) => ({ ...s, off: s.off.has(rowId) ? without(s.off, rowId) : new Set(s.off).add(rowId) }));
  const addAfter = (rowId: string) => {
    const d = newDraft(columns);
    setState((s) => {
      const at = s.rows.findIndex((r) => r.id === rowId);
      const next = [...s.rows];
      next.splice(at < 0 ? next.length : at + 1, 0, d);
      return { ...s, rows: next, blank: new Set(s.blank).add(d.id) };
    });
    setFocusTo({ row: d.id, field: "column" });
  };
  const remove = (rowId: string) => {
    const at = rows.findIndex((r) => r.id === rowId);
    if (at < 0) return;
    // An applied row goes with its filters: the other applied rows are applied again.
    if (rowId in applied) {
      const rest = rows.filter((r) => r.id !== rowId && r.id in applied).flatMap((r) => applied[r.id]);
      own.current = keyOf(rest, combine);
      if (!onApply(rest, combine)) {
        own.current = null;
        return;
      }
    }
    const left = rows.filter((r) => r.id !== rowId);
    const fresh = left.length === 0 ? newDraft(columns) : null;
    const nextRows = fresh ? [fresh] : left;
    const restApplied = { ...applied };
    delete restApplied[rowId];
    setState({
      rows: nextRows,
      blank: fresh ? new Set(without(blank, rowId)).add(fresh.id) : without(blank, rowId),
      off: without(off, rowId),
      applied: restApplied,
      dirty: without(dirty, rowId),
    });
    setErrors((es) => {
      const next = { ...es };
      delete next[rowId];
      return next;
    });
    setFocusTo({ row: nextRows[Math.min(at, nextRows.length - 1)].id, field: "column" });
  };

  /** Clear: no condition left, every row shown (refused while changes are pending). */
  const clearAll = () => {
    own.current = keyOf([], mode);
    if (!onApply([], mode)) {
      own.current = null;
      return;
    }
    const d = newDraft(columns);
    setState({ rows: [d], blank: new Set([d.id]), off: new Set(), applied: {}, dirty: new Set() });
    setErrors({});
    setFocusTo({ row: d.id, field: "column" });
  };

  const isKey = (action: KeymapActionId, e: KeyboardEvent) =>
    effectiveShortcuts(action, keymap).some((spec) => matchCombination(e.nativeEvent, spec));

  /** The row that last had the focus (WebKitGTK focuses a clicked button: Apply All, the footer). */
  const lastRow = useRef<string | null>(null);
  const rowOf = (target: EventTarget) =>
    target instanceof Element ? target.closest<HTMLElement>("[data-row-id]")?.dataset.rowId : undefined;
  const onFocus = (e: FocusEvent<HTMLDivElement>) => {
    const id = rowOf(e.target);
    if (id) lastRow.current = id;
  };
  /** The row the footer's actions use: the one focused last, else the last row. */
  const currentRow = () => (rows.some((r) => r.id === lastRow.current) ? lastRow.current! : rows[rows.length - 1].id);

  /** Focuses `field` of row `rowId` (a Raw SQL row's operator is its SQL field; else its column). */
  const focusField = (rowId: string, field: Field) => {
    const rowEl = ref.current?.querySelector(`[data-row-id="${rowId}"]`);
    const at = (f: Field) => rowEl?.querySelector<HTMLElement>(`[data-field="${f}"]`);
    (at(field) ?? (field === "op" ? at("value") : null) ?? at("column"))?.focus();
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const ownRow = rowOf(e.target);
    // Toggle and add act on the focused row; from the bar's other controls, on the row focused
    // last (else the only row): Ctrl+B after a click on Apply All toggles a row (#102).
    const remembered = rows.some((r) => r.id === lastRow.current) ? lastRow.current! : undefined;
    const rowId = ownRow ?? remembered ?? (rows.length === 1 ? rows[0].id : undefined);
    const act = (fn: () => void) => {
      e.preventDefault();
      e.stopPropagation();
      // A held combination acts once (Up / Down repeat: they only move the focus).
      if (!e.repeat) fn();
    };
    if (isKey("filters.toggle", e)) return act(() => rowId && toggle(rowId));
    if (isKey("filters.add", e)) return act(() => addAfter(rowId ?? rows[rows.length - 1].id));
    // Removing needs the focus in its row: it may re-run the query (an applied row).
    if (isKey("filters.remove", e)) return act(() => ownRow && remove(ownRow));
    if (isKey("filters.applyAll", e)) return act(() => applyAll("and"));
    if (isKey("filters.applyAllOr", e)) return act(() => applyAll("or"));
    const move = (step: number) => {
      e.preventDefault();
      e.stopPropagation();
      if (!ownRow) return;
      const at = rows.findIndex((r) => r.id === ownRow);
      const to = rows[at + step];
      const field = (e.target as HTMLElement).dataset.field as Field | undefined;
      if (to) focusField(to.id, field ?? "column");
    };
    if (isKey("filters.up", e)) return move(-1);
    if (isKey("filters.down", e)) return move(1);
    if (isKey("filters.column", e)) return act(() => rowId && focusField(rowId, "column"));
    if (isKey("filters.operator", e)) return act(() => rowId && focusField(rowId, "op"));
    // The table tab's Filters key closes the bar from inside it.
    if (isKey("grid.filters", e)) return act(onClose);
    const plain = !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
    // Escape hides the bar (#103); a menu or the SQL preview stops its own Escape first.
    if (e.key === "Escape" && plain) return act(onClose);
    if (
      e.key === "Enter" &&
      plain &&
      ownRow &&
      e.target instanceof HTMLInputElement &&
      e.target.type === "text"
    ) {
      e.preventDefault();
      applyRow(ownRow);
    }
  };

  const shortcut = (action: KeymapActionId) => effectiveShortcut(action, keymap);
  const hint = (label: string, action: KeymapActionId) => tip(label, formatShortcut(shortcut(action)));
  const h = f.hints;
  const hintItems = [
    f.hint(h.show, formatShortcut(shortcut("grid.filters"))),
    f.hint(h.hide, formatShortcut("Escape")),
    f.hint(h.insert, formatShortcut(shortcut("filters.add"))),
    f.hint(h.remove, formatShortcut(shortcut("filters.remove"))),
    f.hint(h.toggle, formatShortcut(shortcut("filters.toggle"))),
    f.hint(h.applyAll, formatShortcut(shortcut("filters.applyAll"))),
    f.hint(h.up, formatShortcut(shortcut("filters.up"))),
    f.hint(h.down, formatShortcut(shortcut("filters.down"))),
    f.hint(h.column, formatShortcut(shortcut("filters.column"))),
    f.hint(h.operator, formatShortcut(shortcut("filters.operator"))),
  ];
  const hints = hintItems.join(f.hintSeparator);

  // The SQL preview: what Apply All would apply (checked, touched rows, the current join).
  const sqlButton = useRef<HTMLButtonElement>(null);
  const [sql, setSql] = useState<SqlPreviewState | null>(null);
  const sqlRun = useRef(0);
  const showSql = () => {
    const run = ++sqlRun.current;
    const chosen = rows.filter((r) => !blank.has(r.id) && !off.has(r.id));
    const r = filtersFromDrafts(chosen, { columns, combine: mode, dialect });
    setErrors(r.errors);
    if (Object.keys(r.errors).length > 0) return setSql({ status: "error", message: f.sqlRowErrors });
    setSql({ status: "loading" });
    previewSql?.(r.filters, mode).then(
      (w) => run === sqlRun.current && setSql({ status: "ready", sql: w.display }),
      (err) => run === sqlRun.current && setSql({ status: "error", message: f.sqlFailed(toAppError(err).message) }),
    );
  };
  const closeSql = (refocus: boolean) => {
    sqlRun.current++;
    setSql(null);
    if (refocus) sqlButton.current?.focus();
  };
  // Hidden (Ctrl+F, Escape, Filters): the preview goes, so it does not come back on reopen.
  if (!open && sql !== null) setSql(null);
  // A layout effect: a preview still on its way must be ignored before it can resolve.
  useLayoutEffect(() => {
    if (!open) sqlRun.current++;
  }, [open]);

  const rowNumber = (rowId: string) => rows.findIndex((r) => r.id === rowId) + 1;
  const optionItems = (): MenuEntry[] => {
    const target = currentRow();
    const n = rowNumber(target);
    return [
      { label: f.addAfter(n), shortcut: shortcut("filters.add"), onSelect: () => addAfter(target) },
      { label: f.removeRow(n), shortcut: shortcut("filters.remove"), onSelect: () => remove(target) },
      { label: f.toggleRow(n), shortcut: shortcut("filters.toggle"), onSelect: () => toggle(target) },
      { label: f.clearAll, onSelect: clearAll },
      { label: f.hide, shortcut: "Escape", onSelect: onClose },
    ];
  };
  const joinText = mode === "or" ? f.combineOr : f.combineAnd;

  return (
    <div
      id={id}
      ref={ref}
      role="region"
      aria-label={f.barLabel}
      // Its keys win over the table tab's and global ones while the focus is in it (#90).
      data-shortcut-scope="filterBar"
      className="flex flex-col border-b border-sep bg-side px-3 py-1 text-sm text-text"
      onKeyDown={onKeyDown}
      onFocus={onFocus}
    >
      {rows.map((d, i) => {
        const row = i + 1;
        const isApplied = d.id in applied && !dirty.has(d.id);
        const ops = opsFor(dialect, d.column);
        // An operator the dialect does not offer (from a filter applied elsewhere) stays selectable.
        const opChoices = ops.includes(d.op) ? ops : [...ops, d.op];
        const columnChoices =
          typeof d.column === "string" && !columns.includes(d.column) ? [...columns, d.column] : columns;
        const arity = arityOf(d.op);
        // How a Raw SQL row reads, with the join Apply All would use (shown next to it).
        const rawText = d.column === RAW_SQL ? (d.values[0] ?? "") : "";
        const reading = rawText.trim() === "" ? null : readRawCondition(rawText, columns, mode, dialect);
        const readingId = `${uid}-reading-${d.id}`;
        const setValue = (k: number, v: string) =>
          update(d.id, (x) => ({ ...x, values: x.values.map((old, j) => (j === k ? v : old)) }));
        return (
          <div key={d.id} className="flex flex-col">
            <div
              role="group"
              aria-label={f.rowLabel(row, isApplied)}
              data-row-id={d.id}
              data-applied={isApplied ? "true" : undefined}
              className={`relative -mx-1.5 flex min-h-[38px] flex-wrap items-center gap-x-1.5 gap-y-1 rounded-md px-1.5 py-1 ${isApplied ? "bg-filter-applied" : ""}`}
            >
              {/* Applied: a bar on the left edge too, the tint alone being ≈ 1.2:1 on the bar (#155). */}
              {isApplied && (
                <span
                  data-testid="applied-mark"
                  aria-hidden="true"
                  className="pointer-events-none absolute inset-y-1.5 left-0 w-[3px] rounded-full bg-accent-control"
                />
              )}
              {/* The label gives the 14 px box a 24 px target (#622). */}
              <label className="flex size-6 shrink-0 items-center justify-center">
                <input
                  type="checkbox"
                  data-field="enabled"
                  aria-label={f.enabledLabel(row)}
                  {...hint(f.enabledLabel(row), "filters.toggle")}
                  aria-keyshortcuts={ariaShortcut(shortcut("filters.toggle"))}
                  checked={!off.has(d.id)}
                  onChange={() => toggle(d.id)}
                  className="size-3.5 shrink-0 accent-accent-control outline-none focus-visible:focus-ring"
                />
              </label>
              <select
                data-field="column"
                aria-label={f.columnLabel(row)}
                aria-keyshortcuts={ariaShortcut(shortcut("filters.column"))}
                className={`${field} w-44 max-w-full`}
                value={columnValue(d.column)}
                onChange={(e) => update(d.id, (x) => withColumn(x, columnFromValue(e.target.value)))}
              >
                <option value="any">{f.anyColumn}</option>
                <option value="raw">{f.rawSql}</option>
                {columnChoices.map((c) => (
                  <option key={c} value={columnValue(c)}>
                    {c}
                  </option>
                ))}
              </select>
              {d.column !== RAW_SQL && (
                <select
                  data-field="op"
                  aria-label={f.opLabel(row)}
                  aria-keyshortcuts={ariaShortcut(shortcut("filters.operator"))}
                  className={`${field} w-32 max-w-full`}
                  value={d.op}
                  onChange={(e) => update(d.id, (x) => withOp(x, e.target.value as FilterOp))}
                >
                  {opChoices.map((o) => (
                    <option key={o} value={o}>
                      {f.ops[o]}
                    </option>
                  ))}
                </select>
              )}
              {d.column === RAW_SQL ? (
                <input
                  type="text"
                  data-field="value"
                  aria-label={f.rawLabel(row)}
                  aria-describedby={reading ? readingId : undefined}
                  placeholder={f.rawPlaceholder}
                  spellCheck={false}
                  autoComplete="off"
                  className={`${field} min-w-40 flex-1 font-mono`}
                  value={d.values[0] ?? ""}
                  onChange={(e) => setValue(0, e.target.value)}
                />
              ) : arity === "list" ? (
                <input
                  type="text"
                  data-field="value"
                  aria-label={f.listLabel(row)}
                  placeholder={f.listPlaceholder}
                  spellCheck={false}
                  autoComplete="off"
                  className={`${field} min-w-40 flex-1`}
                  value={d.list}
                  onChange={(e) => update(d.id, (x) => ({ ...x, list: e.target.value }))}
                />
              ) : arity === 0 ? (
                <span className="flex-1" />
              ) : (
                <>
                  <input
                    type="text"
                    data-field="value"
                    aria-label={f.valueLabel(row)}
                    placeholder={f.valuePlaceholder}
                    spellCheck={false}
                    autoComplete="off"
                    className={`${field} min-w-40 flex-1`}
                    value={d.values[0] ?? ""}
                    onChange={(e) => setValue(0, e.target.value)}
                  />
                  {arity === 2 && (
                    <>
                      <span className="text-text">{f.and}</span>
                      <input
                        type="text"
                        aria-label={f.secondValueLabel(row)}
                        spellCheck={false}
                        autoComplete="off"
                        className={`${field} min-w-40 flex-1`}
                        value={d.values[1] ?? ""}
                        onChange={(e) => setValue(1, e.target.value)}
                      />
                    </>
                  )}
                </>
              )}
              {reading && (
                <span
                  data-testid="raw-reading"
                  {...tip(
                    `${
                      reading.kind === "bound" ? f.rawRead.boundHint : reading.kind === "sql" ? f.rawRead.sqlHint : reading.message
                    } ${f.rawRead.applyNote}`,
                  )}
                  className={`shrink-0 text-xs ${reading.kind === "error" ? "text-danger-text" : "text-text"}`}
                >
                  <span aria-hidden="true">
                    {reading.kind === "bound"
                      ? f.rawRead.bound
                      : reading.kind === "sql"
                        ? f.rawRead.sql
                        : (reading.label ?? f.rawRead.error)}
                  </span>
                  <span id={readingId} hidden>
                    {`${reading.kind === "bound" ? f.rawRead.boundHint : reading.kind === "sql" ? f.rawRead.sqlHint : reading.message} ${f.rawRead.applyNote}`}
                  </span>
                </span>
              )}
              <button
                type="button"
                data-field="apply"
                className={button}
                aria-label={f.applyRow(row)}
                {...(blocked ? tip(blocked) : tip(f.applyRow(row), formatShortcut("Enter")))}
                {...softDisabled(blocked !== null, () => applyRow(d.id))}
              >
                {f.applyRowText}
              </button>
              <button
                type="button"
                data-field="remove"
                className={button}
                aria-label={f.removeRow(row)}
                {...hint(f.removeRow(row), "filters.remove")}
                aria-keyshortcuts={ariaShortcut(shortcut("filters.remove"))}
                onClick={() => remove(d.id)}
              >
                {f.removeRowText}
              </button>
              <button
                type="button"
                data-field="add"
                className={button}
                aria-label={f.addAfter(row)}
                {...hint(f.addAfter(row), "filters.add")}
                aria-keyshortcuts={ariaShortcut(shortcut("filters.add"))}
                onClick={() => addAfter(d.id)}
              >
                {f.addAfterText}
              </button>
            </div>
            {errors[d.id] && (
              <p role="alert" className="pb-1 pl-6 text-danger-text">
                {errors[d.id]}
              </p>
            )}
          </div>
        );
      })}
      {/* In a narrow pane the footer's controls wrap onto a second line (#636). */}
      <div role="group" aria-label={f.footer} className="flex min-h-[30px] min-w-0 flex-wrap items-center gap-x-1.5 gap-y-1">
        <MenuButton
          label={f.options}
          title={f.options}
          closed={!open}
          menuLabel={f.optionsMenu}
          className={`${button} w-7 px-0`}
          items={optionItems}
        >
          <SlidersHorizontal aria-hidden size={14} strokeWidth={1.6} />
        </MenuButton>
        {/* Off (focusable, its tooltip says why) where the connection cannot export. */}
        <button
          type="button"
          className={button}
          {...softDisabled(!onExport, () => onExport?.())}
          {...tip(onExport ? f.exportTitle : f.exportUnavailable)}
          aria-describedby={onExport ? undefined : `${uid}-export`}
        >
          {f.export}
        </button>
        {!onExport && (
          <span id={`${uid}-export`} hidden>
            {f.exportUnavailable}
          </span>
        )}
        {previewSql && (
          <div className="relative">
            <button
              ref={sqlButton}
              type="button"
              className={button}
              {...tip(f.sqlTitle)}
              aria-haspopup="dialog"
              aria-expanded={sql !== null}
              onClick={() => (sql ? closeSql(false) : showSql())}
            >
              {f.sql}
            </button>
            {sql && <FilterSqlPreview state={sql} onClose={closeSql} />}
          </div>
        )}
        {/* One line of whole hints (#636): what does not fit wraps onto a second line, which
            the 16 px box hides; a hint is never cut. The tooltip lists them all. The line
            starts with an empty item (its gap taken back), so even the first hint wraps away
            when it does not fit: a flex line always keeps its first item, however wide. */}
        <p
          data-testid="filter-hints"
          {...tip(hints)}
          className="flex h-4 min-w-0 flex-1 basis-0 flex-wrap gap-x-3 overflow-hidden px-1 text-xs leading-4 text-text-2"
        >
          <span aria-hidden data-hint-spacer="" className="-mr-3 h-4 w-0 shrink-0" />
          {hintItems.map((text) => (
            <span key={text} data-whole="or-none" className="shrink-0 whitespace-pre">
              {text}
            </span>
          ))}
        </p>
        <button
          type="button"
          className={button}
          {...tip(blocked ?? f.clearTitle)}
          {...softDisabled(blocked !== null, clearAll)}
        >
          {f.clear}
        </button>
        <div className="flex">
          <button
            type="button"
            className={`${button} rounded-r-none`}
            {...(blocked
              ? tip(blocked)
              : hint(f.applyAll, mode === "or" ? "filters.applyAllOr" : "filters.applyAll"))}
            aria-keyshortcuts={ariaShortcut(shortcut(mode === "or" ? "filters.applyAllOr" : "filters.applyAll"))}
            {...softDisabled(blocked !== null, () => applyAll(mode))}
          >
            {f.applyAll}
          </button>
          <MenuButton
            label={f.combineButton(joinText)}
            title={f.combineButton(joinText)}
            closed={!open}
            menuLabel={f.combineMenu}
            align="end"
            className={`${button} -ml-px rounded-l-none px-1.5`}
            items={[
              {
                label: f.applyAllWith(f.combineAnd),
                shortcut: shortcut("filters.applyAll"),
                checked: mode === "and",
                onSelect: () => applyAll("and"),
              },
              {
                label: f.applyAllWith(f.combineOr),
                shortcut: shortcut("filters.applyAllOr"),
                checked: mode === "or",
                onSelect: () => applyAll("or"),
              },
            ]}
          >
            <span className="text-xs">{joinText}</span>
            <ChevronDown aria-hidden size={13} strokeWidth={1.8} />
          </MenuButton>
        </div>
      </div>
    </div>
  );
}
