import { ArrowDownAZ, ChevronLeft, ChevronRight, CircleStop, type LucideIcon, Rows3, Search, Settings2, TableProperties } from "lucide-react";
import { type KeyboardEvent, type RefObject, useEffect, useRef, useState } from "react";
import { type KeymapActionId, useAction, useEffectiveShortcut } from "../../lib/keymap";
import { ariaShortcut, formatShortcut } from "../../lib/platform";
import type { ShortcutOptions } from "../../lib/shortcuts";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { useChrome } from "../../stores/chrome";
import { ColumnsPopover } from "./ColumnsPopover";
import { PagePopover } from "./PagePopover";

export type TableView = "data" | "structure" | "index";

const VIEWS: TableView[] = ["data", "structure", "index"];

// Capture + stop: the grid would take the digit as the start of a cell edit.
const VIEW_KEYS: ShortcutOptions = { capture: true, stopPropagation: true, skipInEditable: true };

/**
 * Which view of a table tab is shown. `grid.viewData` (Alt+1; also ⌘⌥[ on macOS) shows the
 * rows, `grid.viewStructure` (Alt+2; also ⌘⌥]) the structure, `grid.viewIndex` (Alt+3) the
 * indexes (Option on macOS, matched by physical key since Option+digit types a character
 * there); not while typing in a field or with a modal open. Only the active tab is mounted, so the shortcut acts on it. The view
 * lives in the chrome store, per tab: it survives the unmount of a tab or workspace switch,
 * and the sidebar's "Open structure" sets it.
 */
export function useTableView(tabId: string) {
  const view: TableView = useChrome((s) => s.tableViews[tabId]) ?? "data";
  const setView = (v: TableView) => useChrome.getState().setTableView(tabId, v);
  useAction("grid.viewData", () => setView("data"), VIEW_KEYS);
  useAction("grid.viewStructure", () => setView("structure"), VIEW_KEYS);
  useAction("grid.viewIndex", () => setView("index"), VIEW_KEYS);
  return { view, setView };
}

/** What the bar shows next to the view switch while the rows are shown. */
export interface BottomBarData {
  /** + Row; absent for a read-only table. */
  addRow?: { onClick: () => void; disabled: boolean; ref: RefObject<HTMLButtonElement | null> };
  /** "1–300 of 1,250 rows". */
  counter: string;
  /** A page is loading. */
  busy: boolean;
  /** Stops the row count: only while a count runs long (it holds the connection). */
  stopCount?: () => void;
  /** Stops the page loading: only while it loads long (#946). Shown instead of `stopCount`. */
  stopPage?: () => void;
  filters: {
    open: boolean;
    /** Applied filters. */
    count: number;
    /** The filter bar's id. */
    controls: string;
    onToggle: () => void;
    ref: RefObject<HTMLButtonElement | null>;
  };
  columns: {
    /** The table's columns. */
    names: string[];
    layoutKey: string;
    open: boolean;
    onOpenChange: (open: boolean) => void;
  };
  paging: {
    hasPrev: boolean;
    hasNext: boolean;
    /** Loading: no page change. */
    disabled: boolean;
    onPrev: () => void;
    onNext: () => void;
    offset: number;
    limit: number;
    /** False when refused (changes pending). */
    onGo: (offset: number, limit: number) => boolean;
    /** The page size setting. */
    setting: number;
    /** Only while the tab has a limit of its own: back to `setting` from `offset`; false when refused. */
    onReset?: (offset: number) => boolean;
  };
}

interface Props {
  view: TableView;
  onView: (v: TableView) => void;
  /** The view switch (the commit confirmation gives the focus back to its selected tab). */
  tabsRef?: RefObject<HTMLDivElement | null>;
  /** The ids of the views' panels (one the tab has not shown yet is not there). */
  panelIds: Partial<Record<TableView, string>>;
  /** Null while the structure is shown: only the view switch then. */
  data: BottomBarData | null;
  /**
   * + Column / + Index while the structure or the indexes are shown (`data` null), where
   * + Row sits and with its shortcut (grid.addRow); absent when the table cannot be altered.
   */
  add?: { label: string; hint: string; onClick: () => void; disabled: boolean; ref: RefObject<HTMLButtonElement | null> };
}

/** 26 px controls of the 42 px bar (spec §5.2), the toolbar's look. */
const control =
  "flex h-6.5 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm text-text outline-none hover:bg-seg-sel focus-visible:focus-ring disabled:text-icon-dim disabled:hover:bg-btn aria-disabled:text-icon-dim aria-disabled:hover:bg-btn aria-expanded:bg-seg-sel";
const ICON = { size: 15, strokeWidth: 1.6, "aria-hidden": true } as const;
/**
 * Filters: filled with the deeper accent while its bar is open (white reads 4.5:1 on
 * --accent-strong, not on --accent, #103).
 */
const filtersControl =
  "flex h-6.5 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-expanded:border-accent-strong aria-expanded:bg-accent-strong aria-expanded:text-accent-contrast aria-expanded:hover:bg-accent-strong";
const VIEW_TEXT: Record<TableView, { label: string; hint: string; icon: LucideIcon }> = {
  data: { label: strings.grid.view.data, hint: strings.grid.view.dataHint, icon: Rows3 },
  structure: { label: strings.grid.view.structure, hint: strings.grid.view.structureHint, icon: TableProperties },
  index: { label: strings.grid.view.index, hint: strings.grid.view.indexHint, icon: ArrowDownAZ },
};

/**
 * The narrow form of the bar (#636), decided by its own width (a container query on the
 * bar, `@container/bottom-bar`), not the window's: a split pane can be 136 px wide in a wide
 * window. Under 14rem the text of the view switch (176 px) no longer fits: each view shows
 * its icon, its name stays as its accessible name (visually hidden) and in its tooltip.
 */
const NARROW_LABEL = "@max-[14rem]/bottom-bar:sr-only";
const NARROW_ICON = "hidden shrink-0 @max-[14rem]/bottom-bar:block";

/**
 * The bar under the grid (spec §2.3): [Data | Structure | Index] · + Row · centred, the
 * selected rows' count or the row count · Filters · Columns · [‹ | offset and limit | ›].
 */
export function TableBottomBar({ view, onView, tabsRef, panelIds, data, add }: Props) {
  const v = strings.grid.view;
  const g = strings.grid;
  const shortcut = {
    data: useEffectiveShortcut("grid.viewData"),
    structure: useEffectiveShortcut("grid.viewStructure"),
    index: useEffectiveShortcut("grid.viewIndex"),
    addRow: useEffectiveShortcut("grid.addRow"),
    filters: useEffectiveShortcut("grid.filters"),
    columns: useEffectiveShortcut("grid.columns"),
    prev: useEffectiveShortcut("grid.previousPage"),
    next: useEffectiveShortcut("grid.nextPage"),
  } satisfies Record<string, string>;
  const keys = (spec: string) => ariaShortcut(spec);

  // The Stop of a slow page or count goes once it ends: its focus moves on to Filters, the
  // next control, instead of falling back to the page.
  const stopFocused = useRef(false);
  const stop = data?.stopPage
    ? { onClick: data.stopPage, label: g.pageStop, hint: g.pageStopHint }
    : data?.stopCount
      ? { onClick: data.stopCount, label: g.countStop, hint: g.countStopHint }
      : null;
  const hasStop = stop !== null;
  const filtersRef = data?.filters.ref;
  useEffect(() => {
    if (hasStop || !stopFocused.current) return;
    stopFocused.current = false;
    filtersRef?.current?.focus();
  }, [hasStop, filtersRef]);

  // Arrows move the selection (and the focus) along the switch; one Tab stop.
  const focusTab = useRef(false);
  const tabRefs = useRef<Partial<Record<TableView, HTMLButtonElement | null>>>({});
  useEffect(() => {
    if (!focusTab.current) return;
    focusTab.current = false;
    tabRefs.current[view]?.focus();
  }, [view]);
  const onTabKey = (e: KeyboardEvent<HTMLButtonElement>) => {
    const at = VIEWS.indexOf(view);
    const next =
      e.key === "ArrowRight" ? VIEWS[(at + 1) % VIEWS.length]
      : e.key === "ArrowLeft" ? VIEWS[(at + VIEWS.length - 1) % VIEWS.length]
      : e.key === "Home" ? VIEWS[0]
      : e.key === "End" ? VIEWS[VIEWS.length - 1]
      : null;
    if (next === null || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    e.preventDefault();
    if (next === view) return;
    focusTab.current = true;
    onView(next);
  };

  return (
    <div
      role="group"
      aria-label={g.bottomBar}
      // One 42 px row while the three groups fit side by side (the two outer ones take the
      // same width, so the counter stays centred); in a narrow pane they wrap onto rows of
      // their own instead of lying over each other.
      // A pane narrower still (#636): the switch turns to icons and each group wraps its own
      // controls, so nothing ever sticks out of the pane.
      className="@container/bottom-bar flex min-h-10.5 shrink-0 flex-wrap items-center gap-x-2 gap-y-1 border-t border-sep bg-bottom px-2 py-2 text-sm text-text"
    >
      <div className="flex min-w-0 grow basis-64 flex-wrap items-center gap-x-2 gap-y-1">
        <div ref={tabsRef} role="tablist" aria-label={v.label} className="flex h-6.5 shrink-0 rounded-md border border-pill-border bg-btn p-px">
          {VIEWS.map((k) => (
            <button
              key={k}
              ref={(el) => {
                tabRefs.current[k] = el;
              }}
              type="button"
              role="tab"
              aria-selected={view === k}
              aria-controls={panelIds[k]}
              tabIndex={view === k ? 0 : -1}
              {...tip(VIEW_TEXT[k].hint, formatShortcut(shortcut[k]))}
              aria-keyshortcuts={keys(shortcut[k])}
              onClick={() => onView(k)}
              onKeyDown={onTabKey}
              // The ring sits inside the segment; on the selected fill its inner band reads 3:1
              // (black 3.62 / white 5.40 on --accent-strong, #135) where the accent barely shows.
              className="flex items-center rounded-[5px] px-2.5 text-text outline-none aria-selected:bg-accent-strong aria-selected:text-accent-contrast focus-visible:focus-ring-inset @max-[14rem]/bottom-bar:px-1.5"
            >
              <ViewIcon view={k} />
              <span className={NARROW_LABEL}>{VIEW_TEXT[k].label}</span>
            </button>
          ))}
        </div>
        {!data && add && (
          <button
            ref={add.ref}
            type="button"
            className={control}
            {...tip(add.hint, formatShortcut(shortcut.addRow))}
            aria-keyshortcuts={keys(shortcut.addRow)}
            {...softDisabled(add.disabled, add.onClick)}
          >
            {add.label}
          </button>
        )}
        {data?.addRow && (
          <button
            ref={data.addRow.ref}
            type="button"
            className={control}
            {...tip(g.addRowHint, formatShortcut(shortcut.addRow))}
            aria-keyshortcuts={keys(shortcut.addRow)}
            onClick={data.addRow.onClick}
            disabled={data.addRow.disabled}
          >
            {g.addRow}
          </button>
        )}
      </div>
      {data ? (
        // The Stop sits outside the counter's box (absolute): the counter does not move.
        <div className="relative mx-auto flex max-w-full min-w-0 items-center justify-center">
          <span
            data-testid="footer-range"
            aria-live="polite"
            aria-busy={data.busy}
            className={`truncate text-center tabular-nums ${data.busy ? "text-text-2" : ""}`}
          >
            {data.counter}
          </span>
          {stop && (
            <button
              type="button"
              aria-label={stop.label}
              {...tip(stop.hint)}
              className={`${control} absolute top-1/2 left-full ml-1.5 w-7 -translate-y-1/2 px-0`}
              onClick={stop.onClick}
              onFocus={() => (stopFocused.current = true)}
              onBlur={() => (stopFocused.current = false)}
            >
              <CircleStop {...ICON} />
            </button>
          )}
        </div>
      ) : null}
      {data && <DataControls data={data} shortcut={shortcut} />}
    </div>
  );
}

function ViewIcon({ view }: { view: TableView }) {
  const Icon = VIEW_TEXT[view].icon;
  return <Icon data-view-icon={view} className={NARROW_ICON} {...ICON} />;
}

function DataControls({
  data,
  shortcut,
}: {
  data: BottomBarData;
  shortcut: Record<"filters" | "columns" | "prev" | "next", string>;
}) {
  const g = strings.grid;
  const keys = (spec: string) => ariaShortcut(spec);
  const columnsRef = useRef<HTMLButtonElement>(null);
  const pageRef = useRef<HTMLButtonElement>(null);
  const [pageOpen, setPageOpen] = useState(false);
  const { filters, columns, paging } = data;
  // Off at the first / last page or while loading, but still hovered and focused for their
  // tooltip (#110): WebKitGTK may give a native disabled button no hover event.
  const pageButton = (label: string, action: KeymapActionId, spec: string, enabled: boolean, onClick: () => void) => (
    <button
      type="button"
      aria-label={label}
      {...tip(label, formatShortcut(spec))}
      aria-keyshortcuts={keys(spec)}
      className={`${control} w-7 px-0`}
      {...softDisabled(!enabled || paging.disabled, onClick)}
    >
      {action === "grid.previousPage" ? <ChevronLeft {...ICON} /> : <ChevronRight {...ICON} />}
    </button>
  );
  return (
    <div className="flex min-w-0 grow basis-64 flex-wrap items-center justify-end gap-x-2 gap-y-1">
      <button
        ref={filters.ref}
        type="button"
        className={filtersControl}
        aria-expanded={filters.open}
        aria-controls={filters.open ? filters.controls : undefined}
        {...tip(g.filtersHint, formatShortcut(shortcut.filters))}
        aria-keyshortcuts={keys(shortcut.filters)}
        onClick={filters.onToggle}
      >
        <Search {...ICON} />
        <span>{strings.filters.button(filters.count)}</span>
      </button>
      <div className="relative">
        <button
          ref={columnsRef}
          type="button"
          className={control}
          aria-haspopup="dialog"
          aria-expanded={columns.open}
          {...tip(g.columnsHint, formatShortcut(shortcut.columns))}
          aria-keyshortcuts={keys(shortcut.columns)}
          onClick={() => columns.onOpenChange(!columns.open)}
        >
          <span>{g.columns}</span>
        </button>
        {columns.open && (
          <ColumnsPopover
            columns={columns.names}
            layoutKey={columns.layoutKey}
            onClose={(refocus) => {
              columns.onOpenChange(false);
              if (refocus) columnsRef.current?.focus();
            }}
          />
        )}
      </div>
      <div className="relative flex items-center gap-px">
        {pageButton(g.prev, "grid.previousPage", shortcut.prev, paging.hasPrev, paging.onPrev)}
        <button
          ref={pageRef}
          type="button"
          aria-label={g.pageSettings}
          {...tip(g.pageSettings)}
          aria-haspopup="dialog"
          aria-expanded={pageOpen}
          className={`${control} w-7 px-0`}
          onClick={() => setPageOpen((o) => !o)}
        >
          <Settings2 {...ICON} />
        </button>
        {pageButton(g.next, "grid.nextPage", shortcut.next, paging.hasNext, paging.onNext)}
        {pageOpen && (
          <PagePopover
            offset={paging.offset}
            limit={paging.limit}
            setting={paging.setting}
            onGo={paging.onGo}
            onReset={paging.onReset}
            onClose={(refocus) => {
              setPageOpen(false);
              if (refocus) pageRef.current?.focus();
            }}
          />
        )}
      </div>
    </div>
  );
}
