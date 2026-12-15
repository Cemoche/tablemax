import { ChevronLeft, ChevronRight, Columns2, Funnel, Rows2, X } from "lucide-react";
import { type KeyboardEvent, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { formatQuickFilter } from "../../lib/quickFilter";
import { tip, tipIfCut } from "../../lib/tooltip";
import { useGridViews } from "../../stores/gridViews";
import { usePendingChanges } from "../../stores/pendingChanges";
import {
  type PaneIndex,
  type Tab,
  type Workspace,
  focusedPane,
  isQueryModified,
  paneActiveTabId,
  paneTabs,
  useQueryTabKind,
  useWorkspaces,
} from "../../stores/workspaces";
import {
  ContextMenu,
  type MenuAnchor,
  type MenuItem,
  keyboardMenuAnchor,
  restoreFocusOnClose,
} from "../sidebar/ContextMenu";
import { TabList } from "./TabList";
import { tabDomId, tabPanelDomId } from "./tabDom";
import { tabTitle } from "./tabInfo";
import { goBack, goForward, useCanNavigate } from "./navigation";

const S = strings.workspace;
const focusRing = "outline-none focus-visible:focus-ring";
/** Tab capsules and the rename field fill the bar's height: the ring goes inside them. */
const focusRingInset = "outline-none focus-visible:focus-ring-inset";
// A pane too narrow for the whole bar squeezes these buttons a little (never under 24 px, #623).
const iconButton = `flex size-7 min-w-6 shrink items-center justify-center rounded-md text-icon hover:bg-tab aria-disabled:text-icon-dim aria-disabled:hover:bg-transparent ${focusRing}`;
/**
 * The split button while the workspace is split (`aria-pressed`): filled and outlined, so the
 * pressed state is a shape and not only a colour. A border, always there (transparent when
 * off, so nothing moves): a ring is a box-shadow, and would replace the focus ring's inner band.
 */
const pressedButton = "border border-transparent aria-pressed:border-text-2 aria-pressed:bg-tab-sel";

/**
 * The tab bar (spec §2.3, 38 px): back / forward through the workspace's history, the tabs as
 * capsules sharing the width (at least 120 px each, then the bar scrolls sideways; a lone tab
 * spans it, its label centred), the split button and the list of all tabs. No + here (#104):
 * new SQL tabs come from the toolbar's SQL button, the sidebar's + and Mod+T.
 *
 * Keyboard (tablist pattern): one Tab stop on the active tab; ←/→, Home/End move the focus;
 * Enter or Space activates; Delete closes; F2 renames; Shift+F10 or the menu key opens the
 * tab menu (New tab / Close / Close others / Split Right or Move to Other Pane / Rename…).
 *
 * Split view: one bar per pane, with that pane's tabs and active tab. The active capsule is
 * filled in the focused pane and outlined (an inset ring) in the other: a shape, not only a colour.
 * The split button (#267) is a toggle (`aria-pressed`): it opens a pane on the right with a new
 * SQL tab, or ends the split, closing no tab (Mod+Shift+D does the same). It works in a
 * workspace that is not connected too: the split is layout, nothing is asked of the backend.
 * The tab menu sends a tab to the other pane (a new one on the right without a split), except
 * the only tab of its pane; a tab with pending changes or a running commit moves with them.
 */
export function TabBar({ workspace, pane = 0 }: { workspace: Workspace; pane?: PaneIndex }) {
  const focusPane = useWorkspaces((s) => s.focusPane);
  const activateTab = useWorkspaces((s) => s.activateTab);
  const closeTab = useWorkspaces((s) => s.closeTab);
  const closeOtherTabs = useWorkspaces((s) => s.closeOtherTabs);
  const pinTab = useWorkspaces((s) => s.pinTab);
  const requestQueryTab = useWorkspaces((s) => s.requestQueryTab);
  const toggleSplit = useWorkspaces((s) => s.toggleSplit);
  const moveTabToOtherPane = useWorkspaces((s) => s.moveTabToOtherPane);
  const committing = usePendingChanges((s) => s.committing);
  const backShortcut = formatShortcut(useEffectiveShortcut("nav.back"));
  const forwardShortcut = formatShortcut(useEffectiveShortcut("nav.forward"));
  const splitShortcut = formatShortcut(useEffectiveShortcut("pane.split"));
  const can = useCanNavigate(workspace);
  const { id, split } = workspace;
  const tabs = paneTabs(workspace, pane);
  const activeTabId = paneActiveTabId(workspace, pane);
  const paneFocused = !workspace.split || focusedPane(workspace) === pane;
  const queryTabs = useQueryTabKind(workspace) !== null;
  const listRef = useRef<HTMLDivElement>(null);
  const [menu, setMenu] = useState<{ tabId: string; anchor: MenuAnchor } | null>(null);
  const [renaming, setRenaming] = useState<string | null>(null);
  /**
   * Where the focus goes after the next render: the active tab after a close from the
   * keyboard or the menu ("active"), a tab after its rename by Enter or Escape.
   */
  const refocus = useRef<string | null>(null);
  /**
   * The bar's own actions (back, forward, the split button, the tab menu's New tab and its
   * move to the other pane) act from this bar's pane, never from whichever pane was focused:
   * it takes the focus first (a click that moved no focus, as on macOS, included).
   */
  const own = (act: () => void) => {
    focusPane(id, pane);
    act();
  };
  const tabButton = (tabId: string | null) =>
    tabId ? (document.getElementById(tabDomId(id, tabId)) as HTMLElement | null) : null;

  // The active tab scrolls into view (a shortcut or the tab list may pick a hidden one).
  useLayoutEffect(() => {
    if (!activeTabId) return;
    const el = listRef.current?.querySelector(`[data-tab-id="${CSS.escape(activeTabId)}"]`);
    el?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [activeTabId]);

  useEffect(() => {
    const to = refocus.current;
    if (!to) return;
    refocus.current = null;
    tabButton(to === "active" ? activeTabId : to)?.focus();
  });

  // A vertical wheel (a mouse without a horizontal wheel) scrolls the tabs sideways.
  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      if (e.deltaX !== 0 || e.deltaY === 0) return;
      e.preventDefault();
      el.scrollLeft += e.deltaY;
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, []);

  /**
   * Asks the focus to go to the new active tab, only when the tabs really closed: a close
   * waiting for "Discard pending changes?" (or refused while committing) leaves the focus to
   * the dialog, and nothing is left pending to take it later.
   */
  const focusActiveIfClosed = (closed: () => boolean) => {
    refocus.current = closed() && !useWorkspaces.getState().closeRequest ? "active" : null;
  };
  const tabIds = () => useWorkspaces.getState().workspaces.find((w) => w.id === id)?.tabs.map((t) => t.id) ?? [];
  const close = (tabId: string) => {
    closeTab(id, tabId);
    focusActiveIfClosed(() => !tabIds().includes(tabId));
  };

  /** A board tab is named after its board (renamed in the board list), not by the tab bar. */
  const renamable = (tabId: string) => tabs.find((x) => x.id === tabId)?.kind !== "board";

  const onTabKeyDown = (e: KeyboardEvent<HTMLButtonElement>, t: Tab) => {
    const anchor = keyboardMenuAnchor(e);
    if (anchor) {
      setMenu({ tabId: t.id, anchor });
      return;
    }
    const i = tabs.findIndex((x) => x.id === t.id);
    let to: number | null = null;
    if (e.key === "ArrowRight") to = (i + 1) % tabs.length;
    else if (e.key === "ArrowLeft") to = (i - 1 + tabs.length) % tabs.length;
    else if (e.key === "Home") to = 0;
    else if (e.key === "End") to = tabs.length - 1;
    else if (e.key === "Delete") {
      e.preventDefault();
      if (committing[t.id] !== true) close(t.id);
      return;
    } else if (e.key === "F2") {
      e.preventDefault();
      if (renamable(t.id)) setRenaming(t.id);
      return;
    } else return;
    e.preventDefault();
    tabButton(tabs[to].id)?.focus();
  };

  const menuItems = (tabId: string): MenuItem[] => [
    ...(queryTabs ? [{ label: S.tabMenu.newTab, run: () => own(() => requestQueryTab(id)) }] : []),
    ...(committing[tabId] === true ? [] : [{ label: S.tabMenu.close, run: () => close(tabId) }]),
    ...(tabs.length > 1
      ? [
          {
            label: S.tabMenu.closeOthers,
            run: () => {
              const before = tabIds().length;
              closeOtherTabs(id, tabId);
              focusActiveIfClosed(() => tabIds().length < before);
            },
          },
        ]
      : []),
    // Not for the only tab of its pane: the pane would empty (the store refuses it too). The
    // tab keeps its pending changes, its running query or commit: nothing is asked.
    ...(tabs.length > 1
      ? [
          {
            label: split ? S.tabMenu.moveToOtherPane : S.tabMenu.splitRight,
            run: () => {
              own(() => moveTabToOtherPane(id, tabId));
              // The focus follows the tab into its new bar (the old capsule is gone).
              refocus.current = tabId;
            },
          },
        ]
      : []),
    ...(renamable(tabId) ? [{ label: S.tabMenu.rename, run: () => setRenaming(tabId) }] : []),
  ];

  return (
    <div className="flex h-[38px] shrink-0 items-center gap-1 border-b border-sep bg-win px-1.5">
      {/* Off at the ends of the history, but still hovered and focused for their tooltip
          (#110): WebKitGTK may give a native disabled button no hover event. */}
      <button
        type="button"
        aria-label={S.back}
        {...tip(S.back, backShortcut)}
        {...softDisabled(!can.back, () => own(() => goBack(id)))}
        className={iconButton}
      >
        <ChevronLeft aria-hidden="true" size={16} />
      </button>
      <button
        type="button"
        aria-label={S.forward}
        {...tip(S.forward, forwardShortcut)}
        {...softDisabled(!can.forward, () => own(() => goForward(id)))}
        className={iconButton}
      >
        <ChevronRight aria-hidden="true" size={16} />
      </button>
      <div
        ref={listRef}
        role="tablist"
        aria-label={S.tabsLabel}
        className="flex h-full min-w-0 flex-1 items-center gap-1 overflow-x-auto px-0.5 [scrollbar-width:none]"
      >
        {tabs.map((t) => {
          const active = t.id === activeTabId;
          // A running commit must finish before its tab can close.
          const busy = committing[t.id] === true;
          return (
            <div
              key={t.id}
              role="presentation"
              data-tab-id={t.id}
              style={{ flexGrow: 1, flexShrink: 0, flexBasis: 0, minWidth: 120 }}
              className={`group relative flex h-7 min-w-0 items-center rounded-full ${
                active
                  ? paneFocused
                    ? "bg-tab-sel text-text"
                    : // An inset ring, not a border: the label stays put when the focus swaps panes.
                      "ring-1 ring-inset ring-text-2 text-text"
                  : "bg-tab text-tab-text hover:text-text"
              }`}
              onMouseDown={(e) => {
                if (e.button === 1) e.preventDefault(); // suppress autoscroll
              }}
              onAuxClick={(e) => {
                if (e.button === 1) {
                  e.preventDefault();
                  if (!busy) closeTab(id, t.id);
                }
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                setMenu({ tabId: t.id, anchor: { x: e.clientX, y: e.clientY } });
              }}
            >
              {renaming === t.id ? (
                <RenameField
                  initial={tabTitle(t, workspace)}
                  onDone={(name, byKey) => {
                    setRenaming(null);
                    if (name !== null) useWorkspaces.getState().renameTab(id, t.id, name);
                    // Leaving the field by a press elsewhere lets the focus go there.
                    if (byKey) refocus.current = t.id;
                  }}
                />
              ) : (
                <>
                  {/* Mouse only (hidden from assistive tech: a tablist owns tabs only); the
                      keyboard closes with Delete or the tab menu. */}
                  <button
                    type="button"
                    tabIndex={-1}
                    aria-hidden="true"
                    aria-label={S.closeTab(tabTitle(t, workspace))}
                    {...tip(busy ? strings.grid.closeWhileCommitting : S.closeTab(tabTitle(t, workspace)))}
                    // Still hovered for its reason while a commit runs; does nothing (review #109).
                    {...softDisabled(busy, () => closeTab(id, t.id))}
                    className={`absolute left-1 z-10 flex size-6 items-center justify-center rounded-full text-icon aria-disabled:opacity-40 ${
                      active
                        ? // A lone tab spans the bar, its × on hover or focus only (#103, #104).
                          `${tabs.length > 1 ? "opacity-100" : "opacity-0 group-hover:opacity-100 group-has-[:focus-visible]:opacity-100"} hover:bg-tab`
                        : "opacity-0 hover:bg-tab-sel group-hover:opacity-100 group-has-[:focus-visible]:opacity-100"
                    }`}
                  >
                    <X aria-hidden="true" size={12} />
                  </button>
                  <button
                    type="button"
                    role="tab"
                    id={tabDomId(id, t.id)}
                    aria-selected={active}
                    aria-controls={active ? tabPanelDomId(id, pane) : undefined}
                    tabIndex={active ? 0 : -1}
                    aria-keyshortcuts="Delete F2 Shift+F10"
                    {...tipIfCut(tabTitle(t, workspace))}
                    onClick={() => activateTab(id, t.id)}
                    onDoubleClick={() => pinTab(id, t.id)}
                    onKeyDown={(e) => onTabKeyDown(e, t)}
                    className={`flex h-full w-full min-w-0 items-center justify-center gap-1 rounded-full px-7 ${focusRingInset}`}
                  >
                    <span
                      className={`min-w-0 truncate ${active ? "font-medium" : ""} ${
                        t.kind === "table" && t.preview ? "italic" : ""
                      }`}
                    >
                      {tabTitle(t, workspace)}
                    </span>
                    {t.kind === "table" && <TabFilterMark tabId={t.id} />}
                    {t.kind === "query" && t.database && workspace.database && t.database !== workspace.database && (
                      <span
                        {...tip(S.tabDatabase(t.database))}
                        className="shrink-0 rounded-sm border border-border px-1 text-xs font-normal not-italic"
                      >
                        {t.database}
                      </span>
                    )}
                    {isQueryModified(t) && (
                      <span aria-hidden="true" {...tip(strings.savedQueries.modified)} className="shrink-0 text-warning">
                        {strings.savedQueries.modifiedDot}
                      </span>
                    )}
                  </button>
                </>
              )}
            </div>
          );
        })}
      </div>
      {/* A toggle: the name stays, aria-pressed tells the state, the tooltip the next press. */}
      <button
        type="button"
        aria-label={S.split}
        aria-pressed={!!split}
        {...tip(split ? S.closeSplit : S.splitRight, splitShortcut)}
        onClick={() => own(() => toggleSplit(id))}
        className={`${iconButton} ${pressedButton}`}
      >
        {split?.direction === "down" ? (
          <Rows2 aria-hidden="true" size={16} data-split-icon="down" />
        ) : (
          <Columns2 aria-hidden="true" size={16} data-split-icon="right" />
        )}
      </button>
      <TabList workspace={workspace} pane={pane} />
      {menu && (
        <ContextMenu
          label={S.tabMenu.label}
          anchor={menu.anchor}
          items={menuItems(menu.tabId)}
          onClose={(reason, pressed) => {
            const tabId = menu.tabId;
            setMenu(null);
            restoreFocusOnClose(reason, () => tabButton(tabId)?.focus(), pressed);
          }}
        />
      )}
    </div>
  );
}

/**
 * The capsule's name while it is renamed: Enter keeps a non-empty name (an empty one is
 * refused and marked), Escape cancels, leaving the field keeps it (or cancels when empty).
 */
function RenameField({
  initial,
  onDone,
}: {
  /** The title as shown (`tabTitle`): a key's label, never megabytes of key name in a field. */
  initial: string;
  onDone: (name: string | null, byKey: boolean) => void;
}) {
  const [value, setValue] = useState(initial);
  const [invalid, setInvalid] = useState(false);
  const done = useRef(false);
  const errorId = useId();
  const finish = (name: string | null, byKey: boolean) => {
    if (done.current) return;
    done.current = true;
    onDone(name, byKey);
  };
  return (
    <>
      <input
        aria-label={S.tabMenu.renameLabel}
        aria-invalid={invalid}
        aria-describedby={invalid ? errorId : undefined}
        value={value}
        autoFocus
        onFocus={(e) => e.currentTarget.select()}
        onChange={(e) => {
          setValue(e.target.value);
          setInvalid(false);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            if (value.trim()) finish(value, true);
            else setInvalid(true);
          } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            finish(null, true);
          }
        }}
        onBlur={() => finish(value.trim() ? value : null, false)}
        className={`h-full w-full min-w-0 rounded-full bg-search px-3 text-center text-text ${focusRingInset} aria-invalid:outline-danger`}
      />
      {invalid && (
        <span id={errorId} role="alert" className="sr-only">
          {S.tabMenu.renameEmpty}
        </span>
      )}
    </>
  );
}

/** The longest filter summary a tab's filter mark shows (tooltip and name). */
export const FILTER_HINT_MAX = 200;

/**
 * A table tab whose rows are filtered (a foreign key jump, the filter bar): a funnel beside
 * its title, the filters in its tooltip and in the tab's name (#44).
 */
function TabFilterMark({ tabId }: { tabId: string }) {
  const view = useGridViews((s) => s.views[tabId]);
  if (!view || view.filters.length === 0) return null;
  const summary = formatQuickFilter(view.filters, view.combine);
  // Long filter lists (an IN of many values, raw SQL) are cut: the filter bar shows them whole.
  const short = summary.length > FILTER_HINT_MAX ? `${summary.slice(0, FILTER_HINT_MAX - 1)}…` : summary;
  const label = strings.workspace.tabFiltered(short);
  return (
    <span role="img" aria-label={label} {...tip(label)} className="flex shrink-0 items-center text-icon">
      <Funnel aria-hidden="true" size={11} strokeWidth={1.8} />
    </span>
  );
}
