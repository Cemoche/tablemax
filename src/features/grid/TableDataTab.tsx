import { type ReactNode, type RefObject, useEffect, useId, useMemo, useRef, useState } from "react";
import * as ipc from "../../lib/ipc";
import { useAction } from "../../lib/keymap";
import { isDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import type { Dialect, Filter, FilterCombine, ObjectRef, SortDir } from "../../lib/types";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { useGridViews } from "../../stores/gridViews";
import { usePendingChanges, useTableRevision } from "../../stores/pendingChanges";
import { useSettings } from "../../stores/settings";
import { useTransfers } from "../../stores/transfers";
import { capabilitiesOf, gridEditingOf, useWorkspaces } from "../../stores/workspaces";
import { ConfirmRunDialog } from "../safety/ConfirmRunDialog";
import { readOnlyReason } from "../structure/columnChecks";
import { addColumn, addIndex, columnNamesAfter } from "../structure/draft";
import { IndexView } from "../structure/IndexView";
import { planRemarks } from "../structure/notes";
import { StructureChangesPanel } from "../structure/StructureChangesPanel";
import { StructureTab } from "../structure/StructureTab";
import { exportSupported, importSupported } from "../transfer/exportSupport";
import { usePaneFocused } from "../workspace/paneContext";
import { type LiveEnvSource, useLiveEnv } from "../workspace/useLiveEnv";
import { Breadcrumb } from "./Breadcrumb";
import { cellContent } from "./cellContent";
import { CopyNotice } from "./CopyNotice";
import { reconcileLayout } from "./columnLayout";
import { DataGrid, type GridEditing } from "./DataGrid";
import { isTruncated } from "./editing";
import { exportTarget, pageExport, selectedRowsExport, tableExport } from "./exportSources";
import { FilterBar } from "./FilterBar";
import { GridContextMenu, type MenuItem, joinMenuGroups } from "./GridContextMenu";
import { PendingChangesPanel } from "./PendingChangesPanel";
import { QuickLook } from "./QuickLook";
import { RowDetailPanel } from "./RowDetailPanel";
import { type TableView, TableBottomBar, useTableView } from "./TableBottomBar";
import { takeJumpSelection } from "./tableNavigation";
import { formatRowCount, usePagedTable } from "./usePagedTable";
import { useFkLinks } from "./useFkLinks";
import { useRowDetail } from "./useRowDetail";
import { useSelectionCopy } from "./useSelectionCopy";
import { useTableEditing } from "./useTableEditing";

interface Props {
  workspaceId: string;
  tabId: string;
  object: ObjectRef;
  dialect: Dialect;
}

const btn =
  "rounded-sm border border-border px-2 py-0.5 text-sm hover:bg-surface-2 outline-none focus-visible:focus-ring disabled:opacity-40 disabled:hover:bg-transparent";

/**
 * Types without an `=` operator, by base type name: the "= value" quick filter would fail on
 * them. PostgreSQL `json` (jsonb has one); SQL Server `text`, `ntext`, `image` and `xml`.
 */
const NO_EQUALS: Record<Dialect, readonly string[]> = {
  postgres: ["json"],
  mySql: [],
  sqlite: [],
  sqlServer: ["text", "ntext", "image", "xml"],
  clickHouse: [],
};

/** Only while the workspace is gone (a table tab always lives in one): the strictest look. */
const NO_WORKSPACE: LiveEnvSource = { connectionId: "", envTag: "prod", safeMode: null };

/**
 * The commit a protected connection refused until confirmed, as QueryTab asks for a batch.
 * Rendered at the tab's root: Mod+S also commits while the structure view is shown.
 */
function CommitConfirmDialog({
  workspaceId,
  tabId,
  onClose,
}: {
  workspaceId: string;
  tabId: string;
  /** Run or Cancel was chosen (the dialog is gone); `opener` had the focus when it opened. */
  onClose: (opener: Element | null) => void;
}) {
  const confirm = usePendingChanges((s) => s.confirming[tabId]);
  const workspace = useWorkspaces((s) => s.workspaces.find((w) => w.id === workspaceId));
  const env = useLiveEnv(workspace ?? NO_WORKSPACE);
  // What had the focus when the confirmation appeared (the toolbar's Commit, the grid…),
  // read before the dialog's own autofocus moves it (as useRestoreFocus does).
  const opener = useRef<Element | null>(null);
  // Forgotten once the dialog is gone (committed), so the next one captures its own.
  useEffect(() => {
    if (!confirm) opener.current = null;
  }, [confirm]);
  if (!confirm) return null;
  // Set once per opening (the lazy-initialisation pattern React allows for a ref).
  opener.current ??= document.activeElement;
  const store = usePendingChanges.getState;
  return (
    <ConfirmRunDialog
      connectionName={workspace?.name ?? ""}
      envTag={env.envTag}
      safeMode={env.mode}
      statements={confirm.statements}
      flagged={confirm.flagged}
      // A structure commit: its plan's notes are part of what Run approves.
      notes={
        confirm.kind === "structure"
          ? { label: strings.structureEdit.changes.notesLabel, items: planRemarks(confirm.preview) }
          : undefined
      }
      onRun={() => {
        onClose(opener.current);
        void store().confirmCommit(tabId);
      }}
      onCancel={() => {
        onClose(opener.current);
        store().cancelConfirm(tabId);
      }}
    />
  );
}

export function TableDataTab(props: Props) {
  // Kept across foreign key navigation (the panel shows the referenced row once selected).
  const { view, setView } = useTableView(props.tabId);
  // Shortcuts of the data view (Ctrl+Space, Alt+←) only act while it is shown.
  const detail = useRowDetail(view === "data");
  // The structure and the indexes load when first asked for; then every view seen stays
  // mounted (hidden) so switching keeps the page, the pending changes and the structure's section.
  const [seen, setSeen] = useState({ structure: false, index: false });
  if (view !== "data" && !seen[view]) setSeen((s) => ({ ...s, [view]: true }));
  /**
   * The commit confirmation closed: once the tab is unlocked the focus goes back to what
   * opened it (the toolbar's Commit, the grid), else to + Row or the selected view tab.
   */
  const refocusCommit = useRef<{ opener: Element | null } | null>(null);
  const toggleRef = useRef<HTMLDivElement>(null);
  const id = useId();
  const allIds: Record<TableView, string> = { data: `${id}-data`, structure: `${id}-structure`, index: `${id}-index` };
  const panelIds: Partial<Record<TableView, string>> = {
    data: allIds.data,
    ...(seen.structure ? { structure: allIds.structure } : {}),
    ...(seen.index ? { index: allIds.index } : {}),
  };
  const otherViews = (
    <>
      {seen.structure && (
        <div
          id={allIds.structure}
          role="tabpanel"
          aria-label={strings.grid.view.structure}
          hidden={view !== "structure"}
          className="min-h-0 flex-1"
        >
          <StructureTab workspaceId={props.workspaceId} tabId={props.tabId} object={props.object} dialect={props.dialect} />
        </div>
      )}
      {seen.index && (
        <div
          id={allIds.index}
          role="tabpanel"
          aria-label={strings.grid.view.index}
          hidden={view !== "index"}
          className="min-h-0 flex-1"
        >
          <IndexView workspaceId={props.workspaceId} tabId={props.tabId} object={props.object} />
        </div>
      )}
    </>
  );
  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Another table (foreign key navigation) starts afresh: page, grid, selection, menus. */}
      <TableDataView
        key={JSON.stringify([props.object.schema, props.object.name])}
        {...props}
        detail={detail}
        view={view}
        onView={setView}
        panelIds={panelIds}
        otherViews={otherViews}
        refocusCommit={refocusCommit}
        toggleRef={toggleRef}
      />
      <CommitConfirmDialog
        workspaceId={props.workspaceId}
        tabId={props.tabId}
        onClose={(opener) => {
          refocusCommit.current = { opener };
        }}
      />
    </div>
  );
}

function TableDataView({
  workspaceId,
  tabId,
  object,
  dialect,
  detail,
  view,
  onView,
  panelIds,
  otherViews,
  refocusCommit,
  toggleRef,
}: Props & {
  detail: ReturnType<typeof useRowDetail>;
  view: TableView;
  onView: (v: TableView) => void;
  panelIds: Partial<Record<TableView, string>>;
  /** The structure and index views (each mounted once seen), shown above the bottom bar in place of the rows. */
  otherViews: ReactNode;
  refocusCommit: RefObject<{ opener: Element | null } | null>;
  toggleRef: RefObject<HTMLDivElement | null>;
}) {
  const active = view === "data";
  // Split view: the window's one row details panel shows in the focused pane only.
  const paneFocused = usePaneFocused();
  const pageSizeSetting = useSettings((s) => s.settings.pageSize);
  const t = usePagedTable(workspaceId, object, tabId, pageSizeSetting);
  // The toolbar's Reload (and Mod+R) reload this tab's page like its own Reload button.
  useOnRequest(useChrome((s) => s.reloads[tabId] ?? 0), t.reload);
  // Rows are editable only when the workspace's connection reported `gridEditing` (never the
  // dialect alone; unknown: off). A boolean selector, so the object below is stable.
  const gridEditing = useWorkspaces((st) => gridEditingOf(st.workspaces.find((w) => w.id === workspaceId)));
  const sqlEditor = useWorkspaces((st) => st.workspaces.find((w) => w.id === workspaceId)?.capabilities?.sqlEditor);
  // SQL Server generates identity values and refuses to update them: those cells stay read-only.
  const identityReadOnly = dialect === "sqlServer";
  const caps = useMemo(
    () => ({ gridEditing, sqlEditor, identityReadOnly }),
    [gridEditing, sqlEditor, identityReadOnly],
  );
  const e = useTableEditing({ workspaceId, tabId, object, result: t.result, reload: t.reload, caps });
  const cancelFailure = usePendingChanges((st) => st.cancelFailures[tabId]);
  // The table's structure changed (a structure commit in this tab, or in another tab or pane
  // showing the table): the page shown has the old columns, so it is loaded again. Not over
  // pending row changes (they belong to the rows shown), nor after a commit whose outcome is
  // unknown: there the user reloads to check, which is what clears that state.
  const revision = useTableRevision(workspaceId, object);
  const seenRevision = useRef(revision);
  const reloadPage = t.reload;
  useEffect(() => {
    if (revision === seenRevision.current) return;
    seenRevision.current = revision;
    const pending = usePendingChanges.getState();
    if (pending.rowCount(tabId) === 0 && !pending.tabs[tabId]?.outcomeUnknown) reloadPage();
  }, [revision, reloadPage, tabId]);
  const links = useFkLinks({ workspaceId, tabId, object, dialect, info: e.info, data: t.result, model: e.model });
  // A foreign key jump selects the referenced row once the page it asked for is in, when
  // it is the only one (#44): an open row details panel shows it.
  const onSelectRow = e.editing?.onSelect;
  useEffect(() => {
    if (!onSelectRow || !t.result || !takeJumpSelection(tabId, t.resultKey)) return;
    if (t.result.rows.length === 1) onSelectRow(0);
  }, [onSelectRow, t.result, t.resultKey, tabId]);
  // A truncated cell of a copy is loaded whole by its row key (#436); a row without one cannot be.
  const copy = useSelectionCopy(e.model, dialect, object, (row, col) => {
    const key = e.model?.rowKeyAt(row);
    const name = e.model?.columns[col];
    return key && name !== undefined ? () => ipc.cellValue(workspaceId, object, key, name) : null;
  });
  const rows = t.result?.rows.length ?? 0;
  const from = t.offset + 1;
  const columns = (e.info?.columns ?? t.result?.columns ?? []).map((c) => c.name);
  const editing: GridEditing | undefined = e.editing && {
    ...e.editing,
    linkAt: (row, col) => links.linksAt(row, col).length > 0,
    onOpenLink: (row, col) => {
      const first = links.linksAt(row, col)[0];
      if (first) links.open(first);
    },
  };
  const target = e.menuTarget;
  // Column layout of this table, kept across sessions (gridViews, see DataGrid); the menu's whole-row
  // copies follow the columns as shown.
  const connectionId = useWorkspaces((st) => st.workspaces.find((w) => w.id === workspaceId)?.connectionId);
  const database = useWorkspaces((st) => st.workspaces.find((w) => w.id === workspaceId)?.database ?? null);
  const layoutKey = JSON.stringify([connectionId ?? workspaceId, database, object.schema, object.name]);
  const storedLayout = useGridViews((st) => st.layouts[layoutKey]);
  const [quickLook, setQuickLook] = useState<{ row: number; col: number } | null>(null);
  /** Bumped to put the focus back in the grid (Escape in the row details). */
  const [gridFocus, setGridFocus] = useState(0);
  // Back to the rows from another view (Alt+1): a focus left in the view just hidden, or
  // lost to the page, goes to the grid. A click on the Data tab keeps it on the tab.
  const wasActive = useRef(active);
  useEffect(() => {
    const back = active && !wasActive.current;
    wasActive.current = active;
    if (!back) return;
    const at = document.activeElement;
    if (!at || at === document.body || at.closest("[hidden]")) setGridFocus((n) => n + 1);
  }, [active]);
  /** Rows selected in the grid: the bottom bar's centre says "1 of 415 rows selected". */
  const [selectedRows, setSelectedRows] = useState(0);
  const [filterStart, setFilterStart] = useState<{ column: string; seq: number } | null>(null);
  const modelCols = e.model?.columns ?? [];
  const shownCols = (() => {
    const l = reconcileLayout(storedLayout, modelCols);
    return l.order.filter((n) => !l.hidden.includes(n)).map((n) => modelCols.indexOf(n));
  })();
  /**
   * Narrows the rows with one more filter, ANDed (the same one twice is kept once). Under
   * OR one more filter would widen them instead: the filter then replaces the others.
   */
  const addFilter = (f: Filter) => {
    if (t.combine === "or" && t.filters.length > 1) {
      t.setFilters([f]);
      return;
    }
    const key = JSON.stringify(f);
    t.setFilters([...t.filters.filter((x) => JSON.stringify(x) !== key), f]);
  };

  // The filter bar (Filters, Ctrl+F). It opens by itself when filters get applied from
  // elsewhere (a quick filter, a foreign key, Filter with column) so they always show.
  const filterBarId = useId();
  const filtersButtonRef = useRef<HTMLButtonElement>(null);
  const filterBarRef = useRef<HTMLDivElement>(null);
  const [filtersOpen, setFiltersOpen] = useState(() => t.filters.length > 0);
  const [barMounted, setBarMounted] = useState(filtersOpen);
  if (filtersOpen && !barMounted) setBarMounted(true);
  /** Each new value puts the focus in the bar (opened from the keyboard or its button). */
  const [filterFocus, setFilterFocus] = useState(0);
  /** What had the focus when the bar was opened from the keyboard: it gets it back on close. */
  const filterOpener = useRef<Element | null>(null);
  const appliedKey = JSON.stringify([t.filters, t.combine]);
  const [seenApplied, setSeenApplied] = useState(appliedKey);
  if (seenApplied !== appliedKey) {
    setSeenApplied(appliedKey);
    if (t.filters.length > 0 && !filtersOpen) setFiltersOpen(true);
  }
  const openFilters = () => {
    filterOpener.current = document.activeElement;
    setFiltersOpen(true);
    setFilterFocus((n) => n + 1);
  };
  const closeFilters = () => {
    const bar = filterBarRef.current;
    if (bar?.contains(document.activeElement)) {
      const back = filterOpener.current;
      const target =
        back instanceof HTMLElement && back.isConnected && !bar.contains(back) && back !== document.body
          ? back
          : filtersButtonRef.current;
      target?.focus();
    }
    filterOpener.current = null;
    setFiltersOpen(false);
    setFilterFocus(0);
    setFilterStart(null);
  };
  // Ctrl+F: opens the bar with the focus in it; from outside an open bar, moves the focus
  // into it (inside the bar the bar closes itself). Not in a text field: it is the field's.
  useAction(
    "grid.filters",
    () => {
      if (!filtersOpen) openFilters();
      else {
        filterOpener.current = document.activeElement;
        setFilterFocus((n) => n + 1);
      }
    },
    { enabled: active, skipInEditable: true },
  );
  const [columnsOpen, setColumnsOpen] = useState(false);
  // Capture + stop, like the view keys: the grid would take Alt+F's letter as the start of a
  // cell edit.
  useAction("grid.columns", () => setColumnsOpen((o) => !o), {
    enabled: active,
    skipInEditable: true,
    capture: true,
    stopPropagation: true,
  });
  const quickFilterItems = (row: number, col: number): MenuItem[] => {
    const name = e.model?.columns[col];
    const cell = e.model?.cell(row, col);
    if (name === undefined || !cell) return [];
    const items: MenuItem[] = [
      { heading: strings.grid.menu.quickFilter },
      {
        label: strings.grid.menu.filterIsNullText,
        ariaLabel: strings.grid.menu.filterIsNull(name),
        indent: true,
        onSelect: () => addFilter({ column: name, op: "isNull", values: [] }),
      },
    ];
    const v = cell.value;
    const baseType = e.info?.columns.find((c) => c.name === name)?.baseType.trim().toLowerCase();
    const noEquals = baseType !== undefined && NO_EQUALS[dialect].includes(baseType);
    // "= value" for a whole, loaded value (not NULL, DEFAULT, binary or a truncated preview).
    if (v !== "default" && v.t !== "null" && v.t !== "bytes" && !isTruncated(v) && !cell.edited && !noEquals) {
      const text = cellContent(v).copyText;
      const shown = text.length > 40 ? text.slice(0, 40) + strings.grid.menuValueEllipsis : text;
      items.push({
        label: strings.grid.menu.filterEqualsText(shown),
        ariaLabel: strings.grid.menu.filterEquals(name, shown),
        indent: true,
        onSelect: () => addFilter({ column: name, op: "eq", values: [text] }),
      });
    }
    return items;
  };
  /** Sorts by the cell's column (the header's sort, which the keyboard cannot reach). */
  const sortItems = (col: number): MenuItem[] => {
    const name = e.model?.columns[col];
    if (name === undefined) return [];
    const m = strings.grid.menu;
    // Radio items: the direction the rows are sorted by this column now is checked.
    const dir = t.sort?.[0] === name ? t.sort[1] : null;
    return [
      { heading: m.sort },
      {
        label: m.sortAscText,
        ariaLabel: m.sortAsc(name),
        indent: true,
        checked: dir === "asc",
        onSelect: () => t.setSortTo(name, "asc"),
      },
      {
        label: m.sortDescText,
        ariaLabel: m.sortDesc(name),
        indent: true,
        checked: dir === "desc",
        onSelect: () => t.setSortTo(name, "desc"),
      },
      ...(dir !== null
        ? [{ label: m.sortNone, indent: true, onSelect: () => t.setSortTo(name, null) }]
        : []),
    ];
  };
  // Import / export, Task 9: the export window on every row through the filters and order,
  // the page shown, or the selected rows (by row key), where the connection exports
  // (`exportSupported`, as the sidebar's Export…; never documents).
  const documents = useWorkspaces((st) => {
    const w = st.workspaces.find((x) => x.id === workspaceId);
    return w ? capabilitiesOf(w).documents : true;
  });
  const exportable = exportSupported(dialect) && !documents;
  // Import / export, Task 12: a CSV file into this table (not a view), where the connection
  // imports (as the sidebar's Import from CSV…).
  const importsCsv = useWorkspaces((st) => {
    const w = st.workspaces.find((x) => x.id === workspaceId);
    return w ? importSupported(w.dialect, capabilitiesOf(w)) : false;
  });
  const importItems: MenuItem[] =
    importsCsv && e.info?.kind === "table"
      ? [
          { heading: strings.grid.menu.import },
          {
            label: strings.grid.menu.importCsv,
            ariaLabel: strings.grid.menu.importCsvLabel,
            indent: true,
            onSelect: () => useTransfers.getState().openImport({ workspaceId, object }),
          },
        ]
      : [];
  // Read from the database: the window says the tab's pending changes are not in the file.
  const pendingRows = usePendingChanges((st) => st.rowCount(tabId));
  const exportFrom = exportTarget(workspaceId, object, e.info, columns, dialect, pendingRows);
  const shownNames = shownCols.map((i) => modelCols[i]).filter((n): n is string => n !== undefined);
  const openExport = useTransfers.getState().openExport;
  const exportAll = () =>
    openExport(tableExport(exportFrom, { filters: t.filters, combine: t.combine, sort: t.sort }, shownNames));
  useOnRequest(useChrome((s) => s.exports[tabId] ?? 0), () => {
    if (exportable) exportAll();
  });
  const exportItems = (rows: number[]): MenuItem[] => {
    if (!exportable) return [];
    const m = strings.grid.menu;
    // The page as shown: not while another one loads or after a failed load.
    const loaded = !t.loading && !t.error ? t.result : null;
    const selected =
      e.model && t.result
        ? selectedRowsExport(
            exportFrom,
            { rows: e.model.rows, columns: t.result.columns.map((c) => c.name), data: t.result.rows },
            rows,
            shownNames,
          )
        : null;
    return [
      { heading: m.export },
      { label: m.exportAll, ariaLabel: m.exportAllLabel, indent: true, onSelect: exportAll },
      ...(loaded
        ? [
            {
              label: m.exportPage,
              ariaLabel: m.exportPageLabel,
              indent: true,
              onSelect: () =>
                openExport(
                  pageExport(
                    exportFrom,
                    { object, limit: t.pageSize, offset: t.offset, sort: t.sort, filters: t.filters, combine: t.combine },
                    shownNames,
                    loaded.rows.length,
                  ),
                ),
            },
          ]
        : []),
      selected && !("reason" in selected)
        ? { label: m.exportSelected, ariaLabel: m.exportSelectedLabel, indent: true, onSelect: () => openExport(selected) }
        : {
            label: m.exportSelectedOff(selected?.reason ?? strings.grid.exportReason.noKey),
            indent: true,
            disabled: true,
            reachable: true,
            onSelect: () => {},
          },
    ];
  };
  const quickLookItems = (row: number, col: number): MenuItem[] => [
    { label: strings.grid.menu.quickLook, shortcut: "Enter", onSelect: () => setQuickLook({ row, col }) },
  ];
  /** The record and column of the open Quick Look, read now (it may have moved or gone). */
  const quickCell = quickLook && e.model ? e.model.cell(quickLook.row, quickLook.col) : null;
  const quickKey = quickLook ? e.model?.rowKeyAt(quickLook.row) : null;
  // Once the commit confirmation closed (Cancel, or Run and its commit settled) and the tab
  // is unlocked, the focus goes back to what opened it when it can still take it (the
  // toolbar's Commit is disabled after a successful commit); else to + Row, or the selected
  // view tab while another view is shown.
  const addRowRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const back = refocusCommit.current;
    if (!back || e.confirm || e.locked) return;
    refocusCommit.current = null;
    const opener = back.opener;
    if (
      opener instanceof HTMLElement &&
      opener !== document.body &&
      opener.isConnected &&
      !opener.closest("[hidden]") &&
      // Off, natively or by aria-disabled (the toolbar's Commit, #110): not a place to land.
      !isDisabled(opener)
    ) {
      opener.focus();
      return;
    }
    const tab = toggleRef.current?.querySelector<HTMLElement>('[aria-selected="true"]');
    if (!active) tab?.focus();
    else (addRowRef.current ?? tab)?.focus();
  }, [active, e.confirm, e.locked, refocusCommit, toggleRef]);
  // + Row (Ctrl+I) as its button; not in a field (the filter bar takes Ctrl+I itself).
  useAction(
    "grid.addRow",
    () => {
      if (!e.locked) e.addRow();
    },
    { enabled: active && e.editable, skipInEditable: true },
  );
  // + Column (Structure view) and + Index (Index view): a table of a connection that can
  // alter tables (spec §3). Both go through the store's structure draft; Ctrl+I is theirs
  // while their view is shown.
  const structureEditing = useWorkspaces((st) => {
    const w = st.workspaces.find((x) => x.id === workspaceId);
    return w ? capabilitiesOf(w).structureEditing : false;
  });
  /** Structure changes are pending: their panel (below, in every view) shows the tab's errors. */
  const structurePending = structureEditing && e.count > e.rowCount;
  const addStructureRef = useRef<HTMLButtonElement>(null);
  const tableInfo = e.info?.kind === "table" ? e.info : null;
  const addText = view === "structure" ? strings.structureEdit.columns : strings.structureEdit.indexes;
  const addStructure = () =>
    usePendingChanges
      .getState()
      .editStructure(tabId, object, [], (d) =>
        view === "structure" && tableInfo ? addColumn(d, dialect, columnNamesAfter(tableInfo, d)).draft : addIndex(d).draft,
      );
  // The Structure view keeps views and system tables read-only (`readOnlyReason`): no
  // + Column there either. A table without a key is altered like any other.
  const columnsReadOnly = view === "structure" && tableInfo !== null && readOnlyReason(tableInfo, dialect) !== null;
  const structureAdd =
    structureEditing && tableInfo && !active && !columnsReadOnly
      ? {
          label: addText.add,
          // Off while row changes are pending: the tooltip says why.
          hint: e.rowCount > 0 ? strings.structureEdit.store.rowChangesFirst : addText.addHint,
          onClick: addStructure,
          disabled: e.locked || e.rowCount > 0,
          ref: addStructureRef,
        }
      : undefined;
  useAction(
    "grid.addRow",
    () => {
      if (!e.locked) addStructure();
    },
    { enabled: structureAdd !== undefined, skipInEditable: true },
  );
  const menuItems = target
    ? joinMenuGroups(
        target.col === null
          ? [
              links.menuItems(target.row, target.col),
              copy.menuItems(target.block, shownCols),
              e.rowItems,
              exportItems(target.block.rows),
              importItems,
            ]
          : [
              [...e.reasonItems, ...quickLookItems(target.row, target.col)],
              links.menuItems(target.row, target.col),
              e.setValueItems,
              copy.menuItems(target.block, shownCols),
              quickFilterItems(target.row, target.col),
              sortItems(target.col),
              e.rowItems,
              exportItems(target.block.rows),
              importItems,
            ],
      )
    : [];

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div
        id={panelIds.data}
        role="tabpanel"
        aria-label={strings.grid.view.data}
        hidden={!active}
        className="min-h-0 flex-1"
      >
        <div className="flex h-full min-h-0 flex-col">
          <Breadcrumb workspaceId={workspaceId} tabId={tabId} object={object} filters={t.filters} combine={t.combine} />
          {/* Kept once opened, hidden while closed: rows typed but not applied come back (#103). */}
          {/* In a pane too low for the bar and the bottom bar (a narrow split pane, where both
              wrap onto several rows), the bar gives way and scrolls on its own instead of
              spilling under the bottom bar (#636). */}
          {(filtersOpen || barMounted) && (
            <div ref={filterBarRef} hidden={!filtersOpen} className="min-h-0 shrink overflow-y-auto">
              <FilterBar
                id={filterBarId}
                dialect={dialect}
                columns={columns}
                filters={t.filters}
                combine={t.combine}
                onApply={(filters: Filter[], combine: FilterCombine) => t.setFilters(filters, combine)}
                onClose={closeFilters}
                open={filtersOpen}
                previewSql={(filters: Filter[], combine: FilterCombine) =>
                  ipc.filtersPreviewSql(workspaceId, object, filters, combine)
                }
                focusSeq={filterFocus}
                start={filterStart}
                blocked={e.rowCount > 0 ? strings.grid.commitOrDiscardFirst : null}
                onExport={exportable ? exportAll : undefined}
              />
            </div>
          )}
          {t.error && (
            <div role="alert" className="flex items-center gap-3 border-b border-border p-3 text-danger-text">
              <div className="min-w-0 flex-1">
                <p className="font-semibold">
                  {t.error.kind === "cancelled" ? strings.grid.pageStopped : strings.grid.loadFailed}
                </p>
                {t.error.kind !== "cancelled" && <p className="break-words">{t.error.message}</p>}
                {t.error.kind === "connectionLost" && (
                  <p className="text-muted">{strings.grid.reopenHint}</p>
                )}
              </div>
              <button type="button" className={btn} onClick={t.retry}>
                {strings.grid.retry}
              </button>
            </div>
          )}
          {e.readOnly && (
            <div role="status" className="border-b border-border bg-surface px-3 py-1 text-sm text-muted">
              {e.readOnly}
            </div>
          )}
          {/* Commit / Discard / Cancel and the pending count are the toolbar's (#103). */}
          {e.hint && (
            <div role="status" className="truncate border-b border-border bg-surface px-3 py-1 text-sm text-muted">
              {e.hint}
            </div>
          )}
          {/* With structure changes pending their panel says it, in every view (once). */}
          {e.failure && !structurePending && !e.partlyApplied && (
            <div role="alert" className="border-b border-border px-3 py-1 text-sm text-danger-text">
              <p className="break-words">{e.failure}</p>
              {/* Only a rolled-back commit wrote nothing; an unknown outcome says so itself. */}
              {!e.outcomeUnknown && <p className="text-muted">{strings.grid.nothingWritten}</p>}
            </div>
          )}
          {copy.notice && <CopyNotice notice={copy.notice} onDismiss={copy.dismiss} />}
          {e.blocked && e.count > 0 && (
            <div role="status" className="border-b border-border px-3 py-1 text-sm text-warning">
              {strings.grid.commitOrDiscardFirst}
            </div>
          )}
          <div className="flex min-h-0 flex-1">
            <div className="flex min-w-0 flex-1 flex-col">
              <div className="min-h-0 flex-1">
                {t.result && (
                  <DataGrid
                    data={t.result}
                    sort={t.sort}
                    onSort={t.setSort}
                    editing={editing}
                    layoutKey={layoutKey}
                    onSortTo={(column: string, dir: SortDir | null) => t.setSortTo(column, dir)}
                    onFilterColumn={(column) => {
                      setFiltersOpen(true);
                      setFilterStart((f) => ({ column, seq: (f?.seq ?? 0) + 1 }));
                    }}
                    onPageKey={(dir) => {
                      if (t.loading) return;
                      if (dir === "previous") t.prevPage();
                      else t.nextPage();
                    }}
                    onToggleDetails={detail.toggle}
                    onQuickLook={(row, col) => setQuickLook({ row, col })}
                    onRowsAction={e.rowsAction}
                    onCopyCells={copy.copyCells}
                    onSelectionChange={copy.selectionChanged}
                    onSelectedRows={setSelectedRows}
                    focusRequest={gridFocus}
                  />
                )}
              </div>
              {e.editable && <PendingChangesPanel workspaceId={workspaceId} tabId={tabId} object={object} />}
            </div>
            {/* Shown as soon as the switch is on: empty while the page loads or failed to. */}
            {detail.open && paneFocused && (
              <RowDetailPanel
                workspaceId={workspaceId}
                object={object}
                data={t.result ?? null}
                info={e.info}
                model={e.model ?? null}
                row={e.selectedRow}
                onChange={e.setValue}
                onAction={e.runAction}
                linksAt={links.linksAt}
                onOpenLink={links.open}
                onClose={detail.close}
                onEscape={() => setGridFocus((n) => n + 1)}
              />
            )}
          </div>
          {target && menuItems.length > 0 && (
            <GridContextMenu
              x={target.x}
              y={target.y}
              label={strings.grid.menuLabel}
              items={menuItems}
              onClose={e.closeMenu}
            />
          )}
          {quickLook && quickCell && (
            <QuickLook
              column={e.model?.columns[quickLook.col] ?? ""}
              value={quickCell.value}
              load={
                quickCell.truncated && quickKey
                  ? () => ipc.cellValue(workspaceId, object, quickKey, e.model!.columns[quickLook.col])
                  : undefined
              }
              onClose={() => setQuickLook(null)}
            />
          )}
        </div>
      </div>
      {otherViews}
      {/* The structure changes and the SQL of their commit, whatever the view shown. */}
      {structureEditing && <StructureChangesPanel workspaceId={workspaceId} tabId={tabId} object={object} />}
      {/* A commit applied in part discarded its draft, so its panel is gone: said here, in
          every view, and never as "nothing was written". */}
      {e.partlyApplied && e.failure && (
        <div role="alert" className="shrink-0 break-words border-t border-border px-3 py-1 text-sm text-danger-text">
          {e.failure}
        </div>
      )}
      {/* A cancel that did not stop the running commit (#437), in every view, until it ends. */}
      {cancelFailure && (
        <div role="alert" className="shrink-0 break-words border-t border-border px-3 py-1 text-sm text-danger-text">
          {cancelFailure}
        </div>
      )}
      <TableBottomBar
        view={view}
        onView={onView}
        tabsRef={toggleRef}
        panelIds={panelIds}
        add={structureAdd}
        data={
          active
            ? {
                addRow: e.editable ? { onClick: e.addRow, disabled: e.locked, ref: addRowRef } : undefined,
                counter: e.committing
                  ? strings.grid.committing
                  : rows === 0
                    ? t.loading && !t.result
                      ? strings.grid.loading
                      : strings.grid.footerEmpty
                    : selectedRows > 0
                      ? strings.grid.rowsSelected(selectedRows, e.model?.rows.length ?? rows)
                      : t.offset === 0 && !t.hasNext && t.rowCount?.t === "exact"
                        ? strings.grid.rowCount(rows)
                        : t.countStopError && t.countState === "slow"
                          ? strings.grid.countStillRunning(
                              strings.grid.footerRange(from, from + rows - 1, formatRowCount(t.rowCount, true)),
                              t.countStopError.message,
                            )
                        : t.countState === "cancelled" && t.rowCount?.t !== "exact"
                          ? strings.grid.countCancelled(
                              strings.grid.footerRange(from, from + rows - 1, formatRowCount(t.rowCount, true)),
                            )
                          : strings.grid.footerRange(from, from + rows - 1, formatRowCount(t.rowCount, t.filters.length > 0)),
                busy: t.loading || e.committing,
                stopCount: t.countState === "slow" ? t.cancelCount : undefined,
                stopPage: t.loading && t.pageSlow ? t.cancelPage : undefined,
                filters: {
                  open: filtersOpen,
                  count: t.filters.length,
                  controls: filterBarId,
                  onToggle: () => (filtersOpen ? closeFilters() : openFilters()),
                  ref: filtersButtonRef,
                },
                columns: { names: modelCols, layoutKey, open: columnsOpen, onOpenChange: setColumnsOpen },
                paging: {
                  hasPrev: t.hasPrev,
                  hasNext: t.hasNext,
                  disabled: t.loading,
                  onPrev: t.prevPage,
                  onNext: t.nextPage,
                  offset: t.offset,
                  limit: t.pageSize,
                  onGo: t.goTo,
                  setting: pageSizeSetting,
                  onReset: t.ownLimit ? t.resetLimit : undefined,
                },
              }
            : null
        }
      />
    </div>
  );
}
