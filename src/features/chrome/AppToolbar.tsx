import { CircleX, Command, Database, Eye, ListChecks, PanelLeft, PanelRight, Plug, RotateCw, Settings, SquareTerminal } from "lucide-react";
import { type MouseEvent, type ReactNode, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";
import * as ipc from "../../lib/ipc";
import { type KeymapActionId, useAction, useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { hasSystemTitleBar, hasTrafficLights } from "../../lib/windowFrame";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { type TipProps, tip } from "../../lib/tooltip";
import type { ConnectionConfig } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { usePendingChanges } from "../../stores/pendingChanges";
import { runHasResults, useQueryRuns } from "../../stores/queryRuns";
import { engineReason } from "../grid/editing";
import {
  type Workspace,
  canCommitChanges,
  capabilitiesOf,
  useQueryTabKind,
  useTabDatabaseLock,
  useWorkspaces,
} from "../../stores/workspaces";
import { focusActiveTab } from "../workspace/focusActiveTab";
import { ConfirmDialog } from "../workspace/ConfirmDialog";
import { tableLabel } from "../workspace/tabInfo";
import { ConnectionPopover } from "./ConnectionPopover";
import { SafeModeMenu } from "./SafeModeMenu";
import { StatusPill } from "./StatusPill";
import { ICON, TOOLBAR_COMPACT, TRAFFIC_LIGHTS_INSET, iconButton, iconButtonFrame, pillGroup } from "./toolbarStyles";
import { TransferCenter } from "../transfer/TransferCenter";
import { WindowControls } from "./WindowControls";
import { toggleMaximize, useTrackMaximized } from "./windowState";

const t = strings.toolbar;

/** Presses on these never move the window (an alert: the safe mode save error). */
const INTERACTIVE = "button, a, input, select, textarea, [role='menu'], [role='dialog'], [role='alert']";

function Group({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div role="group" aria-label={label} className={pillGroup}>
      {children}
    </div>
  );
}

/** Tooltip with the action's effective shortcut. */
function useHint(label: string, id: KeymapActionId): TipProps {
  return tip(label, formatShortcut(useEffectiveShortcut(id)));
}

/**
 * Reloads what the workspace shows: its sidebar, its catalog and the active tab's content (a
 * table tab's page, a diagram tab's schema).
 */
function reloadWorkspace(ws: Workspace | null) {
  if (!ws || ws.status !== "connected") return;
  const chrome = useChrome.getState();
  chrome.requestReload(ws.id);
  if (ws.currentSchema !== null) void useCatalog.getState().refreshCatalog(ws.id, ws.currentSchema);
  const tab = ws.tabs.find((x) => x.id === ws.activeTabId);
  if (tab?.kind === "table") chrome.requestReload(tab.id);
  // ER diagrams: the active diagram tab reads its schema again.
  if (tab?.kind === "diagram") chrome.requestReload(tab.id);
}

interface Props {
  /** The workspace on screen; null on the connections screen. */
  workspace: Workspace | null;
  /** Why the last connect of the shown (disconnected) workspace failed. */
  connectError?: string | null;
  /** Shows the form of a saved connection (the popover's Edit). */
  onEditConnection: (cfg: ConnectionConfig) => void;
}

/**
 * The unified toolbar (spec §2.3), which is also the title bar of the frameless window:
 * [sidebar · connection] [Discard · Preview · Commit] [safe mode · database · SQL]
 * status pill [reload · command palette (Open anything)] [row details] and the window
 * buttons. TableMax has no metrics view and no console panel yet, so their buttons are not
 * shown (#104). A press on its empty space moves the window; a double press maximizes or
 * restores it. On macOS the window buttons are the native traffic lights, over the left of
 * the toolbar, which keeps that side free for them (#158); in full screen macOS hides them
 * and the toolbar takes the room back.
 */
export function AppToolbar({ workspace, connectError = null, onEditConnection }: Props) {
  // Our title bar (window buttons, drag, double-press maximize) only on a frameless window.
  const ownBar = !hasSystemTitleBar();
  // The native traffic lights sit over our bar's left side, except in full screen.
  const fullscreen = useChrome((s) => s.fullscreen) && hasTrafficLights();
  const lights = ownBar && hasTrafficLights() && !fullscreen;
  useTrackMaximized();
  useAction("workspace.reload", () => reloadWorkspace(workspace));
  const settingsHint = useHint(strings.settings.open, "settings.open");
  // With a workspace open, the connections column shows and holds the settings (#104).
  const columnShown = useWorkspaces((s) => s.workspaces.length > 0);

  const onMouseDown = (e: MouseEvent<HTMLElement>) => {
    // Only presses 1 and 2 count, as in Tauri's own drag regions: a third one (detail 3+)
    // would move the window the second press just maximized, a drag to restore it (#153).
    if (!ownBar || e.button !== 0 || e.detail > 2) return;
    // A full screen window has no title bar: nothing to move or zoom.
    if (fullscreen) return;
    // React events bubble along the React tree, portals included: a press in a portalled
    // dialog or popover (its overlay too) is not on the toolbar.
    if (!e.currentTarget.contains(e.target as Node)) return;
    if ((e.target as Element).closest(INTERACTIVE)) return;
    // Like a native title bar: the second press of a double click maximizes or restores
    // (the move started by the first press swallows the dblclick event itself).
    if (e.detail === 2) toggleMaximize();
    else void ipc.windowStartDrag()?.catch(() => {});
  };

  return (
    <header
      onMouseDown={onMouseDown}
      className={`flex h-13 shrink-0 items-center gap-2 ${TOOLBAR_COMPACT} border-b border-sep bg-win ${lights ? TRAFFIC_LIGHTS_INSET : "px-2.5"} select-none`}
    >
      {workspace ? (
        <WorkspaceTools workspace={workspace} connectError={connectError} onEditConnection={onEditConnection} />
      ) : (
        <>
          {!columnShown && (
            <button
              type="button"
              aria-label={strings.settings.open}
              {...settingsHint}
              onClick={() => useChrome.getState().requestSettings()}
              className={`${iconButton} shrink-0`}
            >
              <Settings aria-hidden {...ICON} />
            </button>
          )}
          <span className="flex-1 text-center font-semibold text-text-2">{strings.appName}</span>
        </>
      )}
      {/* Per application: also on the connections screen, while a transfer exists. */}
      <TransferCenter />
      {ownBar && <WindowControls />}
    </header>
  );
}

function WorkspaceTools({
  workspace,
  connectError,
  onEditConnection,
}: {
  workspace: Workspace;
  connectError: string | null;
  onEditConnection: (cfg: ConnectionConfig) => void;
}) {
  const cfg = useConnections((s) => s.items.find((c) => c.id === workspace.connectionId));
  const toggleSidebar = useWorkspaces((s) => s.toggleSidebar);
  const sidebarVisible = useWorkspaces((s) => s.sidebarVisible);
  const requestQueryTab = useWorkspaces((s) => s.requestQueryTab);
  const connected = workspace.status === "connected";
  const caps = capabilitiesOf(workspace);
  const tab = workspace.tabs.find((x) => x.id === workspace.activeTabId) ?? null;
  const table = connected && tab?.kind === "table" ? tab : null;

  // The commit group acts on the active table tab's pending changes (as Mod+S does).
  const count = usePendingChanges((s) => (table ? s.count(table.id) : 0));
  const busy = usePendingChanges(
    (s) =>
      table !== null &&
      (s.committing[table.id] === true || s.confirming[table.id] !== undefined || s.awaitingReload[table.id] === true),
  );
  const outcomeUnknown = usePendingChanges((s) => (table ? s.tabs[table.id]?.outcomeUnknown === true : false));
  // The tab's own commit runs (Discard's place holds Cancel), or another table tab of the
  // workspace commits (Commit waits): what the edit strip above the grid showed (#103).
  const committing = usePendingChanges((s) => (table ? s.committing[table.id] === true : false));
  const otherCommitting = usePendingChanges((s) => {
    const owner = s.committingIn[workspace.id];
    return table !== null && owner !== undefined && owner !== table.id;
  });
  const countId = useId();
  const reasonId = useId();
  const editorOpen = usePendingChanges((s) => (table ? s.editorOpen[table.id] === true : false));
  // One panel for the window (#79), shown by table tabs and by SQL tabs whose run has rows
  // (#115, `runHasResults`, as QueryTab shows it): off elsewhere.
  // A disconnected workspace shows no tab content, so no panel either.
  const queryRows = useQueryRuns((s) => connected && tab?.kind === "query" && runHasResults(s.runs[tab.id]));
  const detailsOn = table !== null || queryRows;
  const rowDetails = useChrome((s) => s.rowDetailsOpen) && detailsOn;

  const [connectionOpen, setConnectionOpen] = useState(false);
  const connectionButton = useRef<HTMLButtonElement>(null);

  const sidebarHint = useHint(t.sidebar, "sidebar.toggle");
  const commitHint = useHint(t.commit, "grid.commit");
  const databaseHint = useHint(t.database, "database.open");
  const sqlHint = useHint(t.sql, "editor.open");
  const consoleHint = useHint(strings.console.openConsole, "editor.open");
  // The SQL editor, or the command console of a key-value workspace (never both).
  const queryKind = useQueryTabKind(workspace);
  const reloadHint = useHint(t.reload, "workspace.reload");
  const discardHint = useHint(t.discard, "grid.discard");
  const previewHint = useHint(t.preview, "grid.preview");

  // Spec §5.3 (#90): Discard / Preview of the table tab (Ctrl+Shift+Backspace is a text key
  // in a field: not there), Reload the table tab only, Reconnect the workspace (#123: a
  // connected one is reconnected in place, a disconnected one connects).
  // Discard's shortcut asks first (one Shift away from Ctrl+Backspace, and no undo); its
  // button, a deliberate press, discards at once. Enter discards, Escape / Cancel keep.
  const [discardAsk, setDiscardAsk] = useState<{
    tabId: string;
    count: number;
    back: Element | null;
    /** The table, named in the question (split view: two tables may have pending changes). */
    name: string;
  } | null>(null);
  const askDiscard = (back: Element | null) => {
    if (table && count > 0 && !busy && !committing) {
      setDiscardAsk({ tabId: table.id, count, back, name: tableLabel(table.object) });
    }
  };
  useAction("grid.discard", () => askDiscard(document.activeElement), {
    enabled: table !== null,
    skipInEditable: true,
  });
  // The palette's Discard changes asks the same (#154). The palette has closed: the focus
  // goes back to what it restored, else to the active tab.
  const discardRequest = useChrome((s) => s.discardRequest);
  useOnRequest(discardRequest?.seq ?? 0, () => {
    if (!table || discardRequest?.tabId !== table.id) return;
    const el = document.activeElement;
    askDiscard(el && el !== document.body ? el : null);
  });
  const answerDiscard = (discard: boolean) => {
    const ask = discardAsk;
    setDiscardAsk(null);
    if (!ask) return;
    if (discard) usePendingChanges.getState().discard(ask.tabId);
    // The opener may be gone (its tab replaced): then the active tab takes the focus.
    if (ask.back instanceof HTMLElement && ask.back.isConnected) ask.back.focus();
    else focusActiveTab();
  };
  useAction(
    "grid.preview",
    () => {
      if (table && count > 0) useChrome.getState().requestPreview(table.id);
    },
    { enabled: table !== null },
  );
  // Capture + stop, like Alt+F: the grid would take the letter as the start of a cell edit.
  useAction(
    "tab.reload",
    () => {
      if (table) useChrome.getState().requestReload(table.id);
    },
    { enabled: table !== null, skipInEditable: true, capture: true, stopPropagation: true },
  );
  useAction("workspace.reconnect", () => useWorkspaces.getState().reconnect(workspace.id));
  const anythingHint = useHint(t.openAnything, "palette.all");
  const detailsHint = useHint(t.rowDetails, "grid.rowDetails");

  const canPickDatabase = connected && (caps.databaseSwitch || workspace.schemas.length > 0);
  // Off buttons stay hovered and focused for their tooltip (aria-disabled, #110): WebKitGTK
  // may give a native disabled button no hover event. Their shortcuts guard themselves.
  // Structure changes commit only once their SQL, planned for the changes as they are now,
  // is on screen (the changes panel): until then Commit is off and says why.
  const awaitingSql = usePendingChanges(
    (s) => table !== null && s.tabs[table.id]?.structure !== undefined && s.structureReview(table.id, workspace.id) === null,
  );
  // The connection edits neither rows nor tables (ClickHouse): Commit and Preview stay off and
  // their tooltip says why; Discard is never gated (changes held must always be droppable) (strings.grid.readOnlyEngine, as the grid's banner does).
  const editsOff = table !== null && !canCommitChanges(workspace);
  const reason = engineReason(caps);
  // The workspace switches database, or the tab shows another one (#725): Commit is off and says why.
  const databaseLock = useTabDatabaseLock(workspace.id, table?.id ?? "");
  const commitOff =
    editsOff || otherCommitting || databaseLock !== null || count === 0 || busy || outcomeUnknown || editorOpen || awaitingSql;

  return (
    <>
      <Group label={t.groups.navigation}>
        <button
          type="button"
          aria-label={t.sidebar}
          {...sidebarHint}
          aria-pressed={connected && sidebarVisible}
          {...softDisabled(!connected, toggleSidebar)}
          className={iconButton}
        >
          <PanelLeft aria-hidden {...ICON} />
        </button>
        <div className="relative">
          <button
            ref={connectionButton}
            type="button"
            aria-label={t.connection}
            {...tip(t.connection)}
            aria-haspopup="dialog"
            aria-expanded={connectionOpen}
            onClick={() => setConnectionOpen((o) => !o)}
            className={iconButton}
          >
            <Plug aria-hidden {...ICON} />
          </button>
          {connectionOpen && (
            <ConnectionPopover
              workspace={workspace}
              cfg={cfg}
              align="start"
              onEditConnection={onEditConnection}
              onClose={(refocus) => {
                setConnectionOpen(false);
                if (refocus) connectionButton.current?.focus();
              }}
            />
          )}
        </div>
      </Group>

      <Group label={t.groups.changes}>
        {committing ? (
          <button
            type="button"
            aria-label={strings.grid.cancelCommitLabel}
            {...tip(strings.grid.cancelCommitLabel)}
            onClick={() => table && void usePendingChanges.getState().cancelCommit(table.id, workspace.id).catch(() => {})}
            className={iconButton}
          >
            <CircleX aria-hidden {...ICON} />
          </button>
        ) : (
          <button
            type="button"
            aria-label={t.discard}
            {...discardHint}
            {...softDisabled(count === 0 || busy, () => table && usePendingChanges.getState().discard(table.id))}
            className={iconButton}
          >
            <CircleX aria-hidden {...ICON} />
          </button>
        )}
        <button
          type="button"
          aria-label={t.preview}
          {...(editsOff ? tip(reason) : previewHint)}
          {...softDisabled(editsOff || count === 0, () => table && useChrome.getState().requestPreview(table.id))}
          className={iconButton}
        >
          <Eye aria-hidden {...ICON} />
        </button>
        <button
          type="button"
          aria-label={t.commit}
          aria-describedby={
            [count > 0 ? countId : "", editsOff || otherCommitting || databaseLock !== null ? reasonId : ""]
              .filter(Boolean)
              .join(" ") || undefined
          }
          {...(editsOff
            ? tip(reason)
            : databaseLock !== null
            ? tip(databaseLock)
            : otherCommitting
            ? tip(strings.grid.otherTabCommitting)
            : awaitingSql
              ? tip(strings.structureEdit.changes.previewFirst)
              : commitHint)}
          // Waiting on another tab is a reason to read (review #109): its tooltip says it.
          {...softDisabled(commitOff, () => {
            if (table) void usePendingChanges.getState().commit(table.id, workspace.id, table.object);
          })}
          // With changes, the button widens for their count: a capsule beside the icon, inside
          // the pill (#155), not a dot over its corner.
          className={count > 0 ? `${iconButton} w-auto gap-1 pr-1.5 pl-2` : iconButton}
        >
          <ListChecks aria-hidden {...ICON} />
          {count > 0 && (
            <span
              data-testid="pending-count"
              aria-hidden="true"
              className="min-w-4.5 rounded-full bg-accent-strong px-1 text-center text-[11px] leading-4.5 font-semibold text-accent-contrast tabular-nums"
            >
              {count > 99 ? t.pendingCountMax : count}
            </span>
          )}
        </button>
        {count > 0 && (
          <span id={countId} hidden>
            {strings.grid.pendingCount(count)}
          </span>
        )}
        {(editsOff || otherCommitting || databaseLock !== null) && (
          <span id={reasonId} hidden>
            {editsOff ? reason : (databaseLock ?? strings.grid.otherTabCommitting)}
          </span>
        )}
      </Group>

      <Group label={t.groups.database}>
        <SafeModeMenu workspace={workspace} />
        <button
          type="button"
          aria-label={t.database}
          {...databaseHint}
          {...softDisabled(!canPickDatabase, () => useChrome.getState().requestPalette("database"))}
          className={iconButton}
        >
          <Database aria-hidden {...ICON} />
        </button>
        {queryKind === "sql" && (
          <button
            type="button"
            aria-label={t.sql}
            {...sqlHint}
            onClick={() => requestQueryTab(workspace.id)}
            className={`${iconButtonFrame} w-auto px-2.5 font-sans text-xs font-bold tracking-wide text-icon @max-[45rem]/toolbar:px-1.5`}
          >
            <span aria-hidden>{t.sqlText}</span>
          </button>
        )}
        {/* A key-value workspace (Redis): the same place opens its command console. */}
        {queryKind === "console" && (
          <button
            type="button"
            aria-label={strings.console.openConsole}
            {...consoleHint}
            onClick={() => requestQueryTab(workspace.id)}
            className={iconButton}
          >
            <SquareTerminal aria-hidden {...ICON} />
          </button>
        )}
      </Group>

      <StatusPill workspace={workspace} connectError={connectError} onEditConnection={onEditConnection} />

      <Group label={t.groups.search}>
        <button
          type="button"
          aria-label={t.reload}
          {...reloadHint}
          {...softDisabled(!connected, () => reloadWorkspace(workspace))}
          className={iconButton}
        >
          <RotateCw aria-hidden {...ICON} />
        </button>
        <button
          type="button"
          aria-label={t.openAnything}
          {...anythingHint}
          onClick={() => useChrome.getState().requestPalette("all")}
          className={iconButton}
        >
          <Command aria-hidden {...ICON} />
        </button>
      </Group>

      <Group label={t.groups.panels}>
        <button
          type="button"
          aria-label={t.rowDetails}
          {...detailsHint}
          aria-pressed={rowDetails}
          {...softDisabled(!detailsOn, () => useChrome.getState().toggleRowDetails())}
          className={iconButton}
        >
          <PanelRight aria-hidden {...ICON} />
        </button>
      </Group>
      {discardAsk &&
        // On the body, out of the toolbar's layout; a press on it never moves the window
        // (the header's mousedown ignores targets outside its DOM).
        createPortal(
          <ConfirmDialog
            title={strings.grid.discardTitle}
            message={strings.grid.discardConfirm(discardAsk.count, discardAsk.name)}
            confirmLabel={strings.grid.discardOk}
            cancelLabel={strings.grid.discardCancel}
            initialFocus="confirm"
            onConfirm={() => answerDiscard(true)}
            onCancel={() => answerDiscard(false)}
          />,
          document.body,
        )}
    </>
  );
}
