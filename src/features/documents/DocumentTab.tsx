import { ChevronLeft, ChevronRight, Lock } from "lucide-react";
import { type KeyboardEvent, type Ref, useCallback, useId, useImperativeHandle, useMemo, useRef, useState } from "react";
import { StatusText } from "../chrome/StatusText";
import { useAction, useEffectiveShortcut } from "../../lib/keymap";
import { ariaShortcut, formatShortcut } from "../../lib/platform";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { DocumentQuery, ObjectRef, ResultSet, RowCount, SortDir } from "../../lib/types";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { useSettings } from "../../stores/settings";
import { draftOf, EMPTY_DRAFT, EMPTY_QUERY, QUERY_FIELDS, type QueryDraft } from "../../stores/documentTabs";
import { DOC_VIEWS, type DocView, useDocumentTabs } from "../../stores/documentTabs";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { useWorkspaces } from "../../stores/workspaces";
import { ColumnsPopover } from "../grid/ColumnsPopover";
import { DataGrid } from "../grid/DataGrid";
import { DocumentDetailPanel } from "../grid/RowDetailPanel";
import { useTableView } from "../grid/TableBottomBar";
import { useRowDetail } from "../grid/useRowDetail";
import { usePaneFocused } from "../workspace/paneContext";
import { CollectionStructure } from "./CollectionStructure";
import { ExplainPanel } from "./ExplainPanel";
import { ExportDialog } from "./ExportDialog";
import { cutText, isKeyName, visibleName } from "./fieldNames";
import { QueryBar, toQuery, useHandOffFocus } from "./QueryBar";
import { QueryHistory } from "./QueryHistory";
import { errorField, nextHeaderSort, shownHeaderSort, sortDocument, useDocumentPage } from "./useDocumentPage";
import { DocumentJsonView } from "./DocumentJsonView";
import { DocumentTreeView } from "./DocumentTreeView";
import { useLoadedDocs } from "./useLoadedDocs";
import { cellTarget, type MenuRequest, ValueMenu } from "./ValueMenu";
import { useSyncRef } from "../../lib/useSyncRef";

const S = strings.documents;
const nf = new Intl.NumberFormat("en-US");

interface Props {
  workspaceId: string;
  tabId: string;
  object: ObjectRef;
}

/**
 * The bottom bar's total, as the backend says it: exact, an estimate (`≈ N`: a collection's
 * metadata count), or "more than N" when the estimate is the exact count threshold, the cap
 * the backend counts up to (a filter, a view, a time series) — whatever the filter's text
 * looks like (`{}` is no filter to the backend). "…" while it counts, "?" without a count.
 */
export function documentTotal(count: RowCount | null, threshold: number, settled: boolean): string {
  if (!count) return settled ? S.countNone : strings.grid.countUnknown;
  if (count.t === "exact") return nf.format(count.v);
  return count.v === threshold ? S.countMoreThan(count.v) : strings.grid.estimatePrefix + nf.format(count.v);
}

/** A count error is shown at most this long (in its tooltip). */
const COUNT_ERROR_MAX = 300;

/** The error of the last request, at the top of the tab, with Retry. */
function ErrorBox({ message, lost, edited, onRetry, onFocusAway }: { message: string; lost: boolean; edited: boolean; onRetry: () => void; onFocusAway: () => void }) {
  const retryRef = useHandOffFocus<HTMLButtonElement>(onFocusAway);
  return (
    <div role="alert" className="flex items-center gap-3 border-b border-border p-3 text-danger-text">
      <div className="min-w-0 flex-1">
        <p className="font-semibold">{S.loadFailed}</p>
        <p className="break-words whitespace-pre-wrap">{message}</p>
        {lost && <p className="text-muted">{S.reopenHint}</p>}
        {edited && <p className="text-muted">{S.retryOldQuery}</p>}
      </div>
      <button
        ref={retryRef}
        type="button"
        className="rounded-sm border border-border px-2 py-0.5 text-sm text-fg hover:bg-surface-2 outline-none focus-visible:focus-ring"
        onClick={onRetry}
      >
        {strings.grid.retry}
      </button>
    </div>
  );
}

/** A 26 px control of the bottom bar, the toolbar's look (spec §5.2). */
const control =
  "flex h-6.5 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm text-text outline-none hover:bg-seg-sel focus-visible:focus-ring disabled:text-icon-dim disabled:hover:bg-btn aria-disabled:text-icon-dim aria-disabled:hover:bg-btn aria-expanded:bg-seg-sel";
const ICON = { size: 15, strokeWidth: 1.6, "aria-hidden": true } as const;

/** The views of a collection tab: its documents, or its structure (indexes, validation...). */
type DocumentView = "data" | "structure";
const VIEWS: DocumentView[] = ["data", "structure"];
const VIEW_TEXT: Record<DocumentView, { label: string; hint: string }> = {
  data: { label: strings.grid.view.data, hint: strings.grid.view.dataHint },
  structure: { label: strings.grid.view.structure, hint: strings.grid.view.structureHint },
};

/**
 * A table tab of a document connection (MongoDB, read only): the query bar over the
 * existing grid, read only (no editing hooks: no cell editor, no pending change, no copy as
 * INSERT, no foreign key link), the selected document's detail in the right panel, and a
 * bottom bar with the count and the pages. What the tab shows lives in `useDocumentTabs`
 * (`useDocumentPage`): it survives a tab switch. Server data is drawn as text only: names
 * and values are the grid's canvas text or React text nodes.
 */
export function DocumentTab({ workspaceId, tabId, object }: Props) {
  const d = useDocumentPage(workspaceId, tabId, object);
  const paneFocused = usePaneFocused();
  // Data (Alt+1) or Structure (Alt+2; the sidebar's "Open structure" too), kept per tab in
  // the chrome store. Alt+3 (a table's Index view) shows the Structure: the indexes are there.
  const { view, setView } = useTableView(tabId);
  const shown: DocumentView = view === "data" ? "data" : "structure";
  const structure = shown === "structure";
  // The toolbar's Reload (and its key) read this tab's page again, or its structure.
  const reloads = useChrome((s) => s.reloads[tabId] ?? 0);
  useOnRequest(reloads, () => {
    if (!structure) d.reload();
  });
  const detail = useRowDetail(true);
  // Mod+I: the selected document's detail (the plan's Ctrl+I). It is the table tab's + Row
  // key: nothing can be added here, so the key shows the document instead. Not in a field.
  useAction("grid.addRow", () => !structure && detail.toggle(), { skipInEditable: true });
  // Mod+F: the filter input, as it opens the filter bar of a table tab (from the Structure:
  // back to the documents first).
  const [focusFilter, setFocusFilter] = useState(0);
  useAction(
    "grid.filters",
    () => {
      if (structure) setView("data");
      setFocusFilter((n) => n + 1);
    },
    { skipInEditable: true },
  );
  const [columnsOpen, setColumnsOpen] = useState(false);
  useAction("grid.columns", () => !structure && setColumnsOpen((o) => !o), {
    skipInEditable: true,
    capture: true,
    stopPropagation: true,
  });
  // #738: Alt+V cycles Table / JSON / Tree of the Data side (not in the Structure, whose switch
  // is not on screen). Capture + stop, like the other view keys: the grid would take the letter
  // as the start of a cell edit. The focus goes to the new view's segment, as an arrow key of
  // the switch does (the grid or the list it was in is gone), and the new view is announced.
  const docView = useDocumentTabs((s) => s.docViews[tabId] ?? "table");
  const switchRef = useRef<DocViewSwitchHandle>(null);
  const [viewNotice, setViewNotice] = useState("");
  useAction(
    "documents.cycleView",
    () => {
      if (structure) return;
      const next = DOC_VIEWS[(DOC_VIEWS.indexOf(docView) + 1) % DOC_VIEWS.length];
      useDocumentTabs.getState().setDocView(tabId, next);
      switchRef.current?.focusView(next);
      setViewNotice(S.viewMode.shown(DOC_VIEW_TEXT[next].label));
    },
    { skipInEditable: true, capture: true, stopPropagation: true },
  );
  const [gridFocus, setGridFocus] = useState(0);
  // Explain of the page shown (a panel under the query bar) and export of the query (a dialog).
  const [explainOpen, setExplainOpen] = useState(false);
  const [exportOpen, setExportOpen] = useState(false);
  // The selected document, of the page it was selected on (a new page selects nothing).
  const pageRef = useRef(d.page);
  useSyncRef(pageRef, d.page);
  const [selected, setSelected] = useState<{ page: unknown; row: number | null }>({ page: null, row: null });
  const row = selected.page === d.page ? selected.row : null;
  const onSelectRow = useCallback((r: number | null) => setSelected({ page: pageRef.current, row: r }), []);

  const connectionId = useWorkspaces((st) => st.workspaces.find((w) => w.id === workspaceId)?.connectionId);
  const database = useWorkspaces((st) => st.workspaces.find((w) => w.id === workspaceId)?.database ?? null);
  // The column layout of this collection, kept across sessions like a table's (gridViews).
  const layoutKey = JSON.stringify([connectionId ?? workspaceId, database, object.schema, object.name]);

  const data: ResultSet | null = useMemo(
    () =>
      d.page && {
        columns: d.page.columns.map((name) => ({ name, typeName: "" })),
        rows: d.page.rows,
        truncated: false,
      },
    [d.page],
  );

  /** Find on `draft`: its numbers read, its texts sent as typed; bad numbers stay in the bar. */
  const runDraft = (draft: QueryDraft) => {
    const r = toQuery(draft);
    if ("errors" in r) d.setFieldErrors(r.errors);
    else d.run(r.query);
  };
  /** A header click on a field no key can name: said, nothing sorted. */
  const [sortNotice, setSortNotice] = useState<string | null>(null);
  const onSort = (column: string) => {
    const next = nextHeaderSort(column, d.draft.sort);
    if (!next) {
      setSortNotice(S.notSortable(cutText(visibleName(column), 80)));
      return;
    }
    setSortNotice(null);
    d.setDraft({ sort: next.text });
    d.setHeaderSort(next.sort);
    runDraft({ ...d.draft, sort: next.text });
  };
  const onSortTo = (column: string, dir: SortDir | null) => {
    const text = dir === null ? "" : sortDocument(column, dir);
    if (text === null) return;
    setSortNotice(null);
    d.setDraft({ sort: text });
    d.setHeaderSort(dir === null || text === "" ? null : { column, dir, text });
    runDraft({ ...d.draft, sort: text });
  };
  const onReset = () => {
    d.setDraft(EMPTY_DRAFT);
    d.setHeaderSort(null);
    d.run(EMPTY_QUERY);
  };
  /**
   * A query of the History popover: back in the bar exactly as typed, then run as a Find of
   * those texts is (`runDraft`: the bar's own number checks first, a stored number that is
   * not a safe integer shows under its input and nothing is sent).
   */
  const onRecall = (q: DocumentQuery) => {
    const draft = draftOf(q);
    setSortNotice(null);
    d.setDraft(draft);
    d.setHeaderSort(null);
    runDraft(draft);
  };
  // Table, JSON or Tree (Task 8), kept per tab and in the session; the value menu of all three.
  const loaded = useLoadedDocs(workspaceId, object, d.page);
  const [menu, setMenu] = useState<MenuRequest | null>(null);
  const [valueNotice, setValueNotice] = useState<string | null>(null);
  // A note of the value menu (copied, a refusal) belongs to the page it was made on.
  const [noticePage, setNoticePage] = useState(d.page);
  if (noticePage !== d.page) {
    setNoticePage(d.page);
    if (valueNotice !== null) setValueNotice(null);
  }
  /**
   * "Filter by this value": the backend adds the condition to the bar's filter
   * (`documentsFilterWith`: `$getField` for an odd name, `$and` when the field is already
   * there), then it runs as a typed filter does (`runDraft`).
   */
  const onFilterValue = (path: string[], value: string) => {
    const draft = d.draft;
    Promise.resolve(ipc.documentsFilterWith(draft.filter, path, value)).then(
      (filter) => {
        setSortNotice(null);
        setValueNotice(null);
        d.setDraft({ filter });
        runDraft({ ...draft, filter });
      },
      (e) => {
        const err = toAppError(e);
        if (errorField(err) === "filter") d.setFieldErrors({ filter: err.message });
        else setValueNotice(S.valueMenu.filterFailed(err.message));
      },
    );
  };
  const fieldsRef = useRef<readonly string[]>([]);
  useSyncRef(fieldsRef, useMemo(() => [...(d.fields ?? []), ...d.columns], [d.fields, d.columns]));

  const rows = d.page?.rows.length ?? 0;
  const threshold = useSettings((st) => st.settings.exactCountThreshold);
  const settled = d.countState === "failed" || d.countState === "cancelled";
  const total = documentTotal(d.count, threshold, settled);
  const range = S.footerRange(d.offset + 1, d.offset + rows, total);
  const counter =
    rows === 0
      ? d.loading && !d.page
        ? S.loading
        : S.noDocuments
      : d.countState === "failed" && !d.count
        ? S.countFailedNote(range)
        : d.countState === "cancelled" && !d.count
          ? S.countCancelledNote(range)
          : range;
  const countReason =
    rows > 0 && d.countState === "failed" && !d.count && d.countError
      ? S.countFailedHint(cutText(d.countError, COUNT_ERROR_MAX))
      : null;
  const countReasonId = `${tabId}-count-reason`;
  const shortcut = {
    prev: useEffectiveShortcut("grid.previousPage"),
    next: useEffectiveShortcut("grid.nextPage"),
    columns: useEffectiveShortcut("grid.columns"),
    data: useEffectiveShortcut("grid.viewData"),
    structure: useEffectiveShortcut("grid.viewStructure"),
  };
  const panelId = useId();
  const panelIds: Record<DocumentView, string> = { data: `${panelId}-data`, structure: `${panelId}-structure` };
  // Arrows move the selection (and the focus) along the switch; one Tab stop.
  const tabRefs = useRef<Partial<Record<DocumentView, HTMLButtonElement | null>>>({});
  const onTabKey = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const next =
      e.key === "ArrowRight" || e.key === "ArrowLeft" ? (structure ? "data" : "structure")
      : e.key === "Home" ? "data"
      : e.key === "End" ? "structure"
      : null;
    if (next === null) return;
    e.preventDefault();
    setView(next);
    tabRefs.current[next]?.focus();
  };
  const columnsRef = useRef<HTMLButtonElement>(null);
  const pageButton = (label: string, spec: string, enabled: boolean, onClick: () => void, next: boolean) => (
    <button
      type="button"
      aria-label={label}
      {...tip(label, formatShortcut(spec))}
      aria-keyshortcuts={ariaShortcut(spec)}
      className={`${control} w-7 px-0`}
      {...softDisabled(!enabled || d.loading, onClick)}
    >
      {next ? <ChevronRight {...ICON} /> : <ChevronLeft {...ICON} />}
    </button>
  );

  return (
    <div className="flex h-full min-h-0 flex-col">
      {structure ? (
        <div id={panelIds.structure} role="tabpanel" aria-label={VIEW_TEXT.structure.label} className="min-h-0 flex-1">
          <CollectionStructure workspaceId={workspaceId} object={object} version={reloads} />
        </div>
      ) : (
      <div id={panelIds.data} role="tabpanel" aria-label={VIEW_TEXT.data.label} className="flex min-h-0 flex-1 flex-col">
      <QueryBar
        draft={d.draft}
        onDraft={d.setDraft}
        onRun={(q: DocumentQuery) => {
          setSortNotice(null);
          d.run(q);
        }}
        onInvalid={d.setFieldErrors}
        onReset={onReset}
        onCancel={d.cancel}
        running={d.loading}
        errors={d.fieldErrors}
        optionsOpen={d.optionsOpen}
        onOptionsOpen={d.setOptionsOpen}
        fields={() => fieldsRef.current}
        onNeedFields={d.loadFields}
        focusFilter={focusFilter}
        history={
          connectionId ? (
            <QueryHistory workspaceId={workspaceId} connectionId={connectionId} object={object} onRecall={onRecall} />
          ) : null
        }
      />
      {explainOpen && (
        <ExplainPanel
          workspaceId={workspaceId}
          object={object}
          query={d.applied}
          offset={d.offset}
          limit={d.pageSize}
          onClose={() => setExplainOpen(false)}
        />
      )}
      {d.error && (
        <ErrorBox
          message={d.error.message}
          lost={d.error.kind === "connectionLost"}
          edited={d.failed ? QUERY_FIELDS.some((f) => draftOf(d.failed?.query ?? EMPTY_QUERY)[f] !== d.draft[f]) : false}
          onRetry={d.retry}
          onFocusAway={() => setFocusFilter((n) => n + 1)}
        />
      )}
      {sortNotice && (
        <div role="status" className="border-b border-border bg-surface px-3 py-1 text-sm break-words text-muted">
          {sortNotice}
        </div>
      )}
      {d.cancelled && !d.loading && (
        <div role="status" className="border-b border-border bg-surface px-3 py-1 text-sm text-muted">
          {S.cancelled}
        </div>
      )}
      {d.page?.truncated && (
        <div role="status" className="border-b border-border bg-surface px-3 py-1 text-sm text-muted">
          {S.truncated(rows)}
        </div>
      )}
      {valueNotice && (
        <div role="status" className="border-b border-border bg-surface px-3 py-1 text-sm break-words text-muted">
          {valueNotice}
        </div>
      )}
      {d.page?.columnsCapped && (
        <div role="status" className="border-b border-border bg-surface px-3 py-1 text-sm text-warning">
          {S.columnsCapped}
        </div>
      )}
      <div className="flex min-h-0 flex-1">
        {docView === "json" ? (
          <DocumentJsonView docs={loaded.docs} offset={d.offset} onLoad={loaded.load} onMenu={setMenu} />
        ) : docView === "tree" ? (
          <DocumentTreeView docs={loaded.docs} resetKey={d.page} offset={d.offset} onLoad={loaded.load} onMenu={setMenu} />
        ) : (
        <div className="min-h-0 min-w-0 flex-1">
          {data && (
            <DataGrid
              data={data}
              sort={shownHeaderSort(d.headerSort, d.applied.sort)}
              onSort={onSort}
              onSortTo={onSortTo}
              sortBlocked={(name) => (isKeyName(name) ? null : S.notSortableMenu)}
              headerText={visibleName}
              layoutKey={layoutKey}
              onToggleDetails={detail.toggle}
              onSelectRow={onSelectRow}
              onPageKey={(dir) => {
                if (d.loading) return;
                if (dir === "previous") d.prev();
                else d.next();
              }}
              focusRequest={gridFocus}
              onContextMenu={(r, col, x, y) => {
                const doc = loaded.docs[r];
                const name = col === null ? undefined : d.page?.columns[col];
                if (!doc) return;
                const target = name === undefined ? null : cellTarget(doc.text, name);
                setMenu({ x, y, doc: { id: doc.id, text: doc.text }, target });
              }}
            />
          )}
        </div>
        )}
        {menu && (
          <ValueMenu
            {...menu}
            workspaceId={workspaceId}
            object={object}
            onFilter={onFilterValue}
            onNotice={setValueNotice}
            onClose={() => setMenu(null)}
          />
        )}
        {detail.open && paneFocused && docView === "table" && (
          <DocumentDetailPanel
            page={d.page}
            row={row}
            detail={d.detail}
            onWant={d.wantDocument}
            onClose={detail.close}
            onEscape={() => setGridFocus((n) => n + 1)}
          />
        )}
      </div>
      </div>
      )}
      <div
        role="group"
        aria-label={S.bottomBar}
        className="grid h-10.5 shrink-0 grid-cols-[1fr_auto_1fr] items-center gap-2 border-t border-sep bg-bottom px-2 text-sm text-text"
      >
        <div className="flex min-w-0 items-center gap-2 text-text-2">
          <div role="tablist" aria-label={strings.grid.view.label} className="flex h-6.5 shrink-0 rounded-md border border-pill-border bg-btn p-px">
            {VIEWS.map((k) => (
              <button
                key={k}
                ref={(el) => {
                  tabRefs.current[k] = el;
                }}
                type="button"
                role="tab"
                aria-selected={shown === k}
                aria-controls={panelIds[k]}
                tabIndex={shown === k ? 0 : -1}
                {...tip(VIEW_TEXT[k].hint, formatShortcut(shortcut[k]))}
                aria-keyshortcuts={ariaShortcut(shortcut[k])}
                onClick={() => setView(k)}
                onKeyDown={onTabKey}
                // The ring sits inside the segment, as on a table tab's switch (#135).
                className="rounded-[5px] px-2.5 text-text outline-none aria-selected:bg-accent-strong aria-selected:text-accent-contrast focus-visible:focus-ring-inset"
              >
                {VIEW_TEXT[k].label}
              </button>
            ))}
          </div>
          <span className="flex items-center gap-1" {...tip(S.readOnlyHint)}>
            <Lock aria-hidden size={13} strokeWidth={1.6} />
            <span>{S.readOnly}</span>
          </span>
        </div>
        {structure ? (
          <span />
        ) : (
        <div className="flex min-w-0 justify-center">
          <span
            data-testid="footer-range"
            aria-live="polite"
            aria-busy={d.loading}
            aria-describedby={countReason ? countReasonId : undefined}
            {...(countReason ? tip(countReason) : {})}
            className={`truncate text-center tabular-nums ${d.loading ? "text-text-2" : ""}`}
          >
            {counter}
          </span>
          {countReason && (
            <span id={countReasonId} className="sr-only">
              {countReason}
            </span>
          )}
        </div>
        )}
        {!structure && (
        <div className="flex min-w-0 items-center justify-end gap-2">
          <button
            type="button"
            className={control}
            aria-expanded={explainOpen}
            {...tip(S.explain.buttonHint)}
            onClick={() => setExplainOpen((o) => !o)}
          >
            {S.explain.button}
          </button>
          <button type="button" className={control} aria-haspopup="dialog" {...tip(S.export.buttonHint)} onClick={() => setExportOpen(true)}>
            {S.export.button}
          </button>
          <DocViewSwitch ref={switchRef} view={docView} onView={(v) => useDocumentTabs.getState().setDocView(tabId, v)} />
          {docView === "table" && (
          <div className="relative">
            <button
              ref={columnsRef}
              type="button"
              className={control}
              aria-haspopup="dialog"
              aria-expanded={columnsOpen}
              {...tip(strings.grid.columnsHint, formatShortcut(shortcut.columns))}
              aria-keyshortcuts={ariaShortcut(shortcut.columns)}
              onClick={() => setColumnsOpen((o) => !o)}
            >
              <span>{strings.grid.columns}</span>
            </button>
            {columnsOpen && (
              <ColumnsPopover
                columns={d.page?.columns ?? []}
                layoutKey={layoutKey}
                label={visibleName}
                onClose={(refocus) => {
                  setColumnsOpen(false);
                  if (refocus) columnsRef.current?.focus();
                }}
              />
            )}
          </div>
          )}
          <div className="flex items-center gap-px">
            {pageButton(strings.grid.prev, shortcut.prev, d.hasPrev, d.prev, false)}
            {pageButton(strings.grid.next, shortcut.next, d.hasNext, d.next, true)}
          </div>
        </div>
        )}
      </div>
      <StatusText srOnly text={viewNotice} />
      {exportOpen && (
        <ExportDialog
          workspaceId={workspaceId}
          object={object}
          query={d.applied}
          offset={d.offset}
          pageRows={rows}
          columns={d.page?.columns ?? []}
          onClose={() => setExportOpen(false)}
        />
      )}
    </div>
  );
}

const DOC_VIEW_TEXT: Record<DocView, { label: string; hint: string }> = {
  table: { label: S.viewMode.table, hint: S.viewMode.tableHint },
  json: { label: S.viewMode.json, hint: S.viewMode.jsonHint },
  tree: { label: S.viewMode.tree, hint: S.viewMode.treeHint },
};

/**
 * Table / JSON / Tree of the Data side (Task 8): a radio group in the bottom bar, one Tab
 * stop, arrows (wrapping), Home / End. Alt+1 / Alt+2 stay the Data / Structure switch: the
 * Data side comes back in the view it was left in.
 */
interface DocViewSwitchHandle {
  focusView: (view: DocView) => void;
}

function DocViewSwitch({
  view,
  onView,
  ref,
}: {
  view: DocView;
  onView: (v: DocView) => void;
  ref?: Ref<DocViewSwitchHandle>;
}) {
  const refs = useRef<Partial<Record<DocView, HTMLButtonElement | null>>>({});
  useImperativeHandle(ref, () => ({ focusView: (v) => refs.current[v]?.focus() }), []);
  const cycle = useEffectiveShortcut("documents.cycleView");
  const onKey = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const at = DOC_VIEWS.indexOf(view);
    const n = DOC_VIEWS.length;
    const next =
      e.key === "ArrowRight" || e.key === "ArrowDown" ? DOC_VIEWS[(at + 1) % n]
      : e.key === "ArrowLeft" || e.key === "ArrowUp" ? DOC_VIEWS[(at + n - 1) % n]
      : e.key === "Home" ? DOC_VIEWS[0]
      : e.key === "End" ? DOC_VIEWS[n - 1]
      : null;
    if (next === null) return;
    e.preventDefault();
    onView(next);
    refs.current[next]?.focus();
  };
  return (
    <div role="radiogroup" aria-label={S.viewMode.label} className="flex h-6.5 shrink-0 rounded-md border border-pill-border bg-btn p-px">
      {DOC_VIEWS.map((k) => (
        <button
          key={k}
          ref={(el) => {
            refs.current[k] = el;
          }}
          type="button"
          role="radio"
          aria-checked={view === k}
          tabIndex={view === k ? 0 : -1}
          {...tip(DOC_VIEW_TEXT[k].hint, formatShortcut(cycle))}
          aria-keyshortcuts={ariaShortcut(cycle)}
          onClick={() => onView(k)}
          onKeyDown={onKey}
          className="rounded-[5px] px-2.5 text-text outline-none aria-checked:bg-accent-strong aria-checked:text-accent-contrast focus-visible:focus-ring-inset"
        >
          {DOC_VIEW_TEXT[k].label}
        </button>
      ))}
    </div>
  );
}
