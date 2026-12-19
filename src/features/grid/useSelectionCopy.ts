import { useEffect, useRef, useState } from "react";
import { isValueTooLarge, toAppError } from "../../lib/errors";
import { toCsv, toInsert, toJson, toMarkdown, toTsv } from "../../lib/copyFormats";
import { effectiveShortcut } from "../../lib/keymap";
import { strings } from "../../lib/strings";
import { useSettings } from "../../stores/settings";
import type { CellValue, Dialect, ObjectRef } from "../../lib/types";
import type { GridModel } from "./editModel";
import { isTruncated } from "./editing";
import type { MenuItem } from "./GridContextMenu";
import type { CopyNoticeState } from "./CopyNotice";
import { type CutCell, PREVIEW_CHARS, SUPERSEDED, copyRefusal, loadWhole, writeWhenReady } from "./fullCopy";
import type { CellBlock } from "./gridSelection";
import { useSyncRef } from "../../lib/useSyncRef";

/** How to load the whole value of the cell at (row, col) of the model; null: it cannot be. */
export type WholeLoader = (row: number, col: number) => (() => Promise<CellValue>) | null;

/** The "Copy rows as" formats (Copy rows is TSV without a header, like Copy selected cells). */
export type CopyFormat = "tsv" | "csv" | "csvHeader" | "json" | "markdown" | "insert";
const FORMATS: readonly CopyFormat[] = ["tsv", "csv", "csvHeader", "json", "markdown", "insert"];
/** How long a copy notice stays (it can also be dismissed). */
export const NOTICE_MS = 6000;

/**
 * What a block shows: its columns and the values of its loaded rows, pending edits
 * applied. New rows (not committed yet) are left out and counted in `skipped`. `cut`: the
 * truncated values (a preview, #436), with their place in `rows` and in the model.
 */
export function blockValues(
  model: GridModel,
  block: CellBlock,
): {
  columns: string[];
  rows: CellValue[][];
  skipped: number;
  cut: { at: [number, number]; row: number; col: number; value: CellValue }[];
} {
  const cols = block.cols.filter((c) => c < model.columns.length);
  const rows: CellValue[][] = [];
  const cut: { at: [number, number]; row: number; col: number; value: CellValue }[] = [];
  let skipped = 0;
  for (const r of block.rows) {
    const row = model.rows[r];
    if (!row) continue;
    if (row.kind === "insert") {
      skipped++;
      continue;
    }
    rows.push(
      cols.map((c, i) => {
        const v = model.cell(r, c).value;
        if (v !== "default" && isTruncated(v)) cut.push({ at: [rows.length, i], row: r, col: c, value: v });
        return v === "default" ? { t: "null" } : v;
      }),
    );
  }
  return { columns: cols.map((c) => model.columns[c]), rows, skipped, cut };
}

/** Text of `rows` in `format` (rows as the grid shows them; INSERT for `object` in `dialect`). */
function formatRows(
  format: CopyFormat,
  dialect: Dialect | null,
  object: ObjectRef,
  columns: string[],
  rows: CellValue[][],
): string {
  switch (format) {
    case "tsv":
      return toTsv(columns, rows, { header: false });
    case "csv":
      return toCsv(columns, rows, { header: false });
    case "csvHeader":
      return toCsv(columns, rows);
    case "json":
      return toJson(columns, rows);
    case "markdown":
      return toMarkdown(columns, rows);
    case "insert":
      return dialect ? toInsert(dialect, object, columns, rows) : "";
  }
}

/**
 * The grid menu's copy entries (Copy rows, Copy rows as …, Copy selected cells), Copy
 * selected cells for its key (and the grid's Ctrl+C on truncated cells), and what the last
 * copy has to say (inline, for NOTICE_MS). Without a dialect (a query result whose
 * connection has none) there is no SQL INSERT copy.
 *
 * A truncated value is never copied as its preview (#436): the copy loads it whole first
 * (`loadWhole`, the table grid's cell_value), saying so while it loads, or is refused with
 * the reason (no loader, binary, over the caps of fullCopy.ts, a failed load) and writes
 * nothing. A newer copy, a clipboard event anywhere, Dismiss or unmount cancel a pending
 * load: its late value never overwrites the clipboard.
 */
export function useSelectionCopy(
  model: GridModel | null,
  dialect: Dialect | null,
  object: ObjectRef,
  wholeLoader?: WholeLoader,
  /** A SQL tab's results: a refusal says the table's grid can copy the whole values. */
  { openTableHint = false }: { openTableHint?: boolean } = {},
) {
  const [notice, setNotice] = useState<CopyNoticeState | null>(null);
  const copyCellsKey = useSettings((s) => effectiveShortcut("grid.copyCells", s.settings.keymap));
  /** The current copy; a pending load writes only while it is still the current one. */
  const seq = useRef(0);
  const loading = useRef<number | null>(null);

  useEffect(() => {
    // "Loading…" stays until the copy ends; a notice with an action stays until it is used
    // or dismissed (no time limit on a choice).
    if (!notice || notice.loading || notice.action) return;
    const timer = setTimeout(() => setNotice(null), NOTICE_MS);
    return () => clearTimeout(timer);
  }, [notice]);

  const cancel = () => {
    if (loading.current === null) return false;
    loading.current = null;
    seq.current++;
    return true;
  };
  useEffect(() => {
    // Any other copy or cut (the editor, a field, Glide's own copy) makes a pending load stale.
    // The grid's own Ctrl+C on truncated cells stops the event before it gets here, or starts
    // its copy after this listener cancelled the older one.
    const onClip = () => {
      if (cancel()) setNotice(null);
    };
    window.addEventListener("copy", onClip, true);
    window.addEventListener("cut", onClip, true);
    return () => {
      window.removeEventListener("copy", onClip, true);
      window.removeEventListener("cut", onClip, true);
      cancel();
    };
  }, []);

  const fail = (e: unknown) =>
    strings.grid.copyFailed(e instanceof Error || e instanceof DOMException ? e.message : String(e));

  /** Writes `text` now (inside the gesture), then shows the notes of the copy. */
  const write = (text: string, notes: string[]) => {
    seq.current++;
    loading.current = null;
    setNotice(null);
    // Inside then(): a missing clipboard API rejects too.
    Promise.resolve()
      .then(() => navigator.clipboard.writeText(text))
      .then(
        () => setNotice(notes.length > 0 ? { error: false, text: notes.join(" ") } : null),
        (e: unknown) => setNotice({ error: true, text: fail(e) }),
      );
  };

  /** Why a load failed, for a copy (the backend's size refusal is worded for editing). */
  const loadFailed = (e: unknown) => {
    const err = toAppError(e);
    return isValueTooLarge(err) ? strings.grid.copyRefused.valueTooLarge : strings.grid.copyRefused.failed(err.message);
  };

  // The grid's state now: a Copy anyway click reads it again, never the rows of its refusal.
  const modelRef = useRef(model);
  useSyncRef(modelRef, model);
  /** Drops a Copy anyway offer (its rows are no longer what the user sees or selected). */
  const dropOffer = () => setNotice((n) => (n?.action ? null : n));
  useEffect(dropOffer, [model]);

  /**
   * Copies the cells `block` of the grid as it is now, in `format` ("cells": Copy selected
   * cells, TSV without a header), loading its truncated values whole first. `anyway`: the
   * user chose Copy anyway on a refusal; it re-checks the current cells: previews are written
   * only if they still cannot be loaded, otherwise the copy is the ordinary one.
   */
  const start = (block: CellBlock, format: CopyFormat | "cells", anyway = false) => {
    const m = modelRef.current;
    if (!m) return;
    const v = blockValues(m, block);
    const toText = (rows: CellValue[][]) =>
      format === "cells" ? toTsv(v.columns, rows, { header: false }) : formatRows(format, dialect, object, v.columns, rows);
    const notes = v.skipped > 0 ? [strings.grid.copySkippedInserts(v.skipped)] : [];
    if (v.cut.length === 0) {
      write(toText(v.rows), notes);
      return;
    }
    const cells: CutCell[] = v.cut.map((c) => ({ at: c.at, value: c.value, load: wholeLoader?.(c.row, c.col) ?? null }));
    const my = ++seq.current;
    loading.current = null;
    const why = copyRefusal(cells, openTableHint);
    if (why) {
      const n = cells.length;
      if (anyway && why.anyway) {
        // The explicit choice: the previews, and the notice says they are cut.
        const cutRows = new Set(v.cut.map((c) => c.at[0])).size;
        write(toText(v.rows), [
          format === "insert" ? strings.grid.copiedInsertWithoutCut(cutRows) : strings.grid.copiedWithCut(n, PREVIEW_CHARS),
          ...notes,
        ]);
        return;
      }
      setNotice({
        error: true,
        text: why.text,
        ...(why.anyway &&
          !anyway && { action: { label: strings.grid.copyAnyway(n, PREVIEW_CHARS), run: () => start(block, format, true) } }),
      });
      return;
    }
    loading.current = my;
    setNotice({ error: false, text: strings.grid.copyLoading(cells.length), loading: true });
    const alive = () => seq.current === my;
    /** Every end of this copy: the loading state goes, a final message replaces "Loading…". */
    const end = (final: CopyNoticeState) => {
      if (!alive()) return; // a newer copy or a cancel owns the notice
      loading.current = null;
      setNotice(final);
    };
    let loadError: unknown = null;
    const text = loadWhole(v.rows, cells, alive).then(toText, (e: unknown) => {
      if (e !== SUPERSEDED) loadError = e;
      throw e;
    });
    // Called now, inside the user's gesture (see writeWhenReady, which never throws).
    writeWhenReady(text).then(
      () => end({ error: false, text: [strings.grid.copyLoaded(cells.length), ...notes].join(" ") }),
      (e: unknown) => end({ error: true, text: loadError !== null ? loadFailed(loadError) : fail(e) }),
    );
  };

  const copy = (format: CopyFormat, block: CellBlock) => start(block, format);

  /** Copy selected cells (grid.copyCells, and the grid's Ctrl+C on truncated cells): tab-separated, no header. */
  const copyCells = (block: CellBlock) => start(block, "cells");

  /** `block`: the selected cells; `shownCols`: the columns the grid shows, in order (whole rows). */
  const menuItems = (block: CellBlock, shownCols: number[]): MenuItem[] => {
    if (!model) return [];
    const rowsBlock: CellBlock = { rows: block.rows, cols: shownCols };
    const none = blockValues(model, rowsBlock).rows.length === 0;
    // A copy is what the grid shows, pending edits applied: say so when there are some (#44).
    const pending = rowsBlock.rows.some((r) => shownCols.some((c) => model.cell(r, c).edited));
    return [
      ...(pending ? [{ heading: strings.grid.copyIncludesPending }] : []),
      { label: strings.grid.menu.copyRows, disabled: none, onSelect: () => copy("tsv", rowsBlock) },
      { heading: strings.grid.menu.copyRowsAs },
      ...FORMATS.filter((f) => f !== "insert" || dialect !== null).map(
        (f): MenuItem => ({
          label: strings.grid.copyAsText[f],
          ariaLabel: strings.grid.copyAs[f],
          indent: true,
          disabled: none,
          onSelect: () => copy(f, rowsBlock),
        }),
      ),
      {
        label: strings.grid.menu.copyCells,
        disabled: blockValues(model, block).rows.length === 0,
        shortcut: copyCellsKey,
        onSelect: () => copyCells(block),
      },
    ];
  };

  const dismiss = () => {
    cancel();
    setNotice(null);
  };
  /** For the grid's onSelectionChange: a new selection drops a Copy anyway offer. */
  return { notice, menuItems, copyCells, dismiss, selectionChanged: dropOffer };
}
