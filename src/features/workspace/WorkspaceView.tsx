import { type CSSProperties, useEffect, useRef, useState } from "react";
import { type KeymapActionId, alternateShortcuts, useAction, useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { useShortcut } from "../../lib/shortcuts";
import { strings } from "../../lib/strings";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { usePendingChanges } from "../../stores/pendingChanges";
import { useSettings } from "../../stores/settings";
import {
  type PaneIndex,
  type Tab,
  type Workspace,
  canCommitChanges,
  capabilitiesOf,
  paneActiveTabId,
  sqlDialect,
  useQueryTabKind,
  useWorkspaces,
} from "../../stores/workspaces";
import { BoardTab } from "../boards/BoardTab";
import { RedisConsoleTab } from "../console/RedisConsoleTab";
import { DiagramTab } from "../diagram/DiagramTab";
import { DocumentTab } from "../documents/DocumentTab";
import { QueryTab } from "../editor/QueryTab";
import { TableDataTab } from "../grid/TableDataTab";
import { KeyTab } from "../keys/KeyTab";
import { ProcessListDialog } from "../processes/ProcessListDialog";
import { Sidebar, useSidebarShortcuts } from "../sidebar/Sidebar";
import { UsersDialog } from "../users/UsersDialog";
import { BackupDialog } from "../backup/BackupDialog";
import { focusActiveTab, inUnfocusedPane } from "./focusActiveTab";
import { KeepViewOnReorder, usePaneSlots } from "./paneSlots";
import { PaneView } from "./PaneView";
import { SplitSeparator } from "./SplitSeparator";
import { TabErrorBoundary } from "./TabErrorBoundary";
import { paneDomId } from "./tabDom";
import { TabSwitcher } from "./TabSwitcher";
import { useNavigationShortcuts } from "./navigation";
import { StatusText } from "../chrome/StatusText";

/**
 * The tab keys of a workspace that move in tab bar order (spec §5.3): the alternates of
 * `tab.next` / `tab.previous` (Mod+] / Mod+[, Mod+PageDown / Mod+PageUp; their main
 * combinations, Ctrl+Tab, keep the most-recent order in TabSwitcher), and `tab.goto1`…`9`.
 * They also act in the SQL editor, whose own Mod+[ / Mod+] are dropped (SqlEditor).
 */
function useTabShortcuts(wsId: string) {
  const cycleTab = useWorkspaces((s) => s.cycleTab);
  const nextAlt = useSettings((s) => alternateShortcuts("tab.next", s.settings.keymap).join("\n"));
  const prevAlt = useSettings((s) => alternateShortcuts("tab.previous", s.settings.keymap).join("\n"));
  useShortcut(nextAlt.split("\n"), () => cycleTab(wsId, 1), { enabled: nextAlt !== "" });
  useShortcut(prevAlt.split("\n"), () => cycleTab(wsId, -1), { enabled: prevAlt !== "" });
  useGotoTab(wsId, 1);
  useGotoTab(wsId, 2);
  useGotoTab(wsId, 3);
  useGotoTab(wsId, 4);
  useGotoTab(wsId, 5);
  useGotoTab(wsId, 6);
  useGotoTab(wsId, 7);
  useGotoTab(wsId, 8);
  useGotoTab(wsId, 9);
}

/** `tab.goto<n>` (Mod+n) activates the n-th tab; nothing when there are fewer tabs. */
function useGotoTab(wsId: string, n: number) {
  const activateTabAt = useWorkspaces((s) => s.activateTabAt);
  useAction(`tab.goto${n}` as KeymapActionId, () => activateTabAt(wsId, n - 1));
}

export function TabContent({ workspace, tab }: { workspace: Workspace; tab: Tab }) {
  const queryKind = useQueryTabKind(workspace);
  // A document workspace (MongoDB): a table tab is a collection's tab (plan MongoDB step 1,
  // Task 7), never the SQL grid on a connection without SQL. Keyed by the collection: another
  // one starts afresh.
  if (tab.kind === "table" && capabilitiesOf(workspace).documents) {
    return (
      <DocumentTab
        key={JSON.stringify([tab.object.schema, tab.object.name])}
        workspaceId={workspace.id}
        tabId={tab.id}
        object={tab.object}
      />
    );
  }
  // A key-value workspace (Redis): a table tab is a key's tab (spec R3), whatever the dialect.
  if (tab.kind === "table" && capabilitiesOf(workspace).keyValue) {
    return <KeyTab workspaceId={workspace.id} tabId={tab.id} object={tab.object} />;
  }
  if (tab.kind === "table") {
    return (
      <TableDataTab
        workspaceId={workspace.id}
        tabId={tab.id}
        object={tab.object}
        dialect={sqlDialect(workspace)}
      />
    );
  }
  if (tab.kind === "board") return <BoardTab workspace={workspace} tab={tab} />;
  if (tab.kind === "diagram") return <DiagramTab workspace={workspace} tab={tab} />;
  // A key-value workspace (Redis): its query tab is the command console (Redis spec R20),
  // behind the experimental flag (`queryTabKind`). Without it nothing stands in: never the
  // SQL editor on a connection without SQL.
  if (queryKind === "console") return <RedisConsoleTab workspace={workspace} tab={tab} />;
  if (queryKind === null && capabilitiesOf(workspace).keyValue) return null;
  return <QueryTab workspace={workspace} tab={tab} />;
}

/**
 * In place of the tab content while the workspace has no backend connection. A restored
 * workspace whose connection was deleted since can never connect: it says so and offers to
 * close it instead of a Reconnect that would do nothing.
 */
function Disconnected({ workspace, error }: { workspace: Workspace; error: string | null }) {
  const requestConnect = useWorkspaces((s) => s.requestConnect);
  const closeWorkspace = useWorkspaces((s) => s.closeWorkspace);
  const deleted = useConnections((s) => !s.items.some((c) => c.id === workspace.connectionId));
  if (workspace.status === "connecting") {
    return <StatusText text={strings.session.connecting} className="p-5 text-muted" />;
  }
  return (
    <div className="flex flex-col items-start gap-2 p-5">
      <p className="font-semibold">{strings.session.disconnected}</p>
      <p className="text-muted">{deleted ? strings.session.connectionDeleted : strings.session.disconnectedHint}</p>
      {error && !deleted && <p className="text-danger-text">{error}</p>}
      <button
        type="button"
        onClick={() => (deleted ? void closeWorkspace(workspace.id) : requestConnect(workspace.id))}
        className="rounded-sm border border-border px-3 py-1 hover:bg-surface-2 outline-none focus-visible:focus-ring"
      >
        {deleted ? strings.session.closeWorkspace : strings.session.reconnect}
      </button>
    </div>
  );
}

interface Props {
  workspace: Workspace;
  /** Why the last connect of this (disconnected) workspace failed. */
  connectError?: string | null;
}

/**
 * The minimum size of a pane of a split workspace, beside the other (width) or stacked
 * (height); never more than half the split box, so that on a narrow window (a wide sidebar
 * at the 960 px minimum) both panes stay on screen, their contents clipped or scrolled
 * inside them, rather than the second pane pushed out of view.
 */
const PANE_MIN_WIDTH = "min(280px, calc(50% - 1px))";
const PANE_MIN_HEIGHT = "min(160px, calc(50% - 1px))";

export function WorkspaceView({ workspace, connectError = null }: Props) {
  const requestQueryTab = useWorkspaces((s) => s.requestQueryTab);
  const closeTab = useWorkspaces((s) => s.closeTab);
  const sidebarVisible = useWorkspaces((s) => s.sidebarVisible);
  const dismissNotice = useWorkspaces((s) => s.dismissNotice);
  const toggleSplit = useWorkspaces((s) => s.toggleSplit);
  const focusOtherPane = useWorkspaces((s) => s.focusOtherPane);
  const setSplitRatio = useWorkspaces((s) => s.setSplitRatio);
  const { id, activeTabId, split } = workspace;
  const active = workspace.tabs.find((t) => t.id === activeTabId) ?? null;
  const newTabShortcut = useEffectiveShortcut("query.new");
  const { processes } = capabilitiesOf(workspace);
  // A query tab is a SQL editor, or the command console of a key-value workspace.
  const queryKind = useQueryTabKind(workspace);
  const queryTabs = queryKind !== null;

  // A restored workspace has a placeholder id until it connects: nothing below may
  // reach the backend with it.
  const connected = workspace.status === "connected";

  useSidebarShortcuts(id, connected);
  useTabShortcuts(id);
  useNavigationShortcuts(id, true);
  useAction("query.new", () => {
    if (queryTabs) requestQueryTab(id);
  });
  // Ctrl+E (TablePlus ⌘E): the SQL editor, in a new SQL tab like the toolbar's SQL button.
  useAction("editor.open", () => {
    if (queryTabs) requestQueryTab(id);
  });
  useAction("tab.close", () => {
    if (activeTabId) closeTab(id, activeTabId);
  });
  // Mod+S commits the active table tab (a SQL tab binds Mod+S to save the query), unless
  // a modal (useAction) or the grid's cell editor is open: the edit being typed is not
  // pending yet. A restored workspace's placeholder id must not reach the backend. A
  // document workspace (MongoDB, read only) has nothing to commit: the key does nothing.
  useAction("grid.commit", () => {
    if (!connected || active?.kind !== "table" || capabilitiesOf(workspace).documents) return;
    // A connection that edits neither rows nor tables (ClickHouse today) commits nothing.
    if (!canCommitChanges(workspace)) return;
    if (usePendingChanges.getState().editorOpen[active.id]) return;
    void usePendingChanges.getState().commit(active.id, id, active.object);
  });
  // Split view: Mod+Shift+D splits (a new SQL tab on the right) or ends the split; F6 /
  // Shift+F6 go to the other pane (two panes: both are "the other one") and into its content.
  // Without a split F6 is left alone.
  useAction("pane.split", () => toggleSplit(id));
  const otherPane = () => {
    focusOtherPane(id);
    focusActiveTab();
  };
  useAction("pane.focusNext", otherPane, { enabled: !!split });
  useAction("pane.focusPrevious", otherPane, { enabled: !!split });
  // The store's focused pane and the DOM focus always agree (PaneView makes the focus in a
  // pane focus it). When the store focuses the other pane itself (a tab shown there from the
  // sidebar, the palette, back / forward), a focus left in the pane it leaves, or nowhere,
  // follows into it: no key may act in one pane while the caret is in the other. A focus
  // outside the panes (sidebar, toolbar, a dialog) stays where it is.
  // When the split ends and the focus went with the pane that closed (the split button of
  // the other pane, pressed without taking the focus), the pane left takes it: never nowhere.
  const focused = split ? split.focused : null;
  const wasSplit = useRef(focused !== null);
  useEffect(() => {
    const ended = wasSplit.current && focused === null;
    wasSplit.current = focused !== null;
    const el = document.activeElement;
    const nowhere = !el || el === document.body;
    if (focused === null ? ended && nowhere : nowhere || inUnfocusedPane(el)) focusActiveTab();
  }, [focused]);
  // The Process List of this workspace's server (server admin spec §A.2): one dialog for the
  // workspace, whatever its panes show, opened by Mod+. or by the palette's action. Only on a
  // connected workspace whose connection lists its processes: otherwise the key is not bound
  // (it is left to the system) and a request does nothing. Under a modal the key does nothing
  // (useAction), its own dialog included.
  const canListProcesses = connected && processes;
  const [processListOpen, setProcessListOpen] = useState(false);
  // The palette lists its action only while this view would answer it.
  useEffect(() => {
    if (!canListProcesses) return;
    useChrome.getState().setProcessListHost(id, true);
    return () => useChrome.getState().setProcessListHost(id, false);
  }, [canListProcesses, id]);
  // Closing gives the focus back to what had it at the press (the dialog's useModalFocus):
  // the pane the keys were going to.
  useAction("processes.open", () => setProcessListOpen(true), { enabled: canListProcesses });
  const processListRequest = useChrome((s) => s.processListRequest);
  useOnRequest(processListRequest, () => {
    if (!canListProcesses) return;
    // The palette that asked has closed, its field gone, and the focus is nowhere: the focused
    // pane's content (the pane that had the focus when the palette opened) takes it first, so
    // the dialog has an opener to give the focus back to, as for the shortcut.
    const el = document.activeElement;
    if (!el || el === document.body) focusActiveTab();
    setProcessListOpen(true);
  });
  const slots = usePaneSlots(workspace);
  const splitBox = useRef<HTMLDivElement>(null);
  // The layout said to a screen reader when it changes (the split button, the palette's
  // Split Pane Right / Down, Mod+Shift+D), not on the first paint of a restored split.
  const layout = split ? split.direction : "closed";
  const [heard, setHeard] = useState({ layout, text: "" });
  if (heard.layout !== layout) setHeard({ layout, text: strings.workspace.splitAnnounce[layout] });
  // Users and Privileges of this workspace's server (user management plan, Task 5): one dialog
  // for the workspace, whatever its panes show, opened by the palette's action through the
  // chrome store. Only on a connected workspace whose connection reads users: the palette
  // lists the action only while this view offers it (`usersHost`), a request for another
  // workspace or made before this view mounted does nothing, and the dialog goes with the
  // connection. Closing gives the focus back to what had it (the dialog's `useModalFocus`).
  const canShowUsers = connected && capabilitiesOf(workspace).users === true;
  const [usersOpen, setUsersOpen] = useState(false);
  useEffect(() => {
    if (!canShowUsers) {
      setUsersOpen(false);
      return;
    }
    useChrome.getState().setUsersHost(id, true);
    return () => useChrome.getState().setUsersHost(id, false);
  }, [canShowUsers, id]);
  const usersRequest = useChrome((s) => s.usersRequest);
  useOnRequest(usersRequest?.seq ?? 0, () => {
    if (!canShowUsers || usersRequest?.workspaceId !== id) return;
    // The palette that asked has closed, its field gone, and the focus is nowhere: the focused
    // pane's content (the pane that had the focus when the palette opened) takes it first, so
    // the dialog has an opener to give the focus back to.
    const el = document.activeElement;
    if (!el || el === document.body) focusActiveTab();
    setUsersOpen(true);
  });

  // The backup window of this workspace (backup plan, Task 11), opened by a request through the
  // chrome store (the palette's and sidebar's entries come with Task 12). Only on a connected
  // workspace whose connection can back up (`capabilities.backup`, off everywhere until Task
  // 12); a request for another workspace does nothing, and the window goes with the connection.
  const canBackUp = connected && capabilitiesOf(workspace).backup === true;
  const [backupOpen, setBackupOpen] = useState(false);
  useEffect(() => {
    if (!canBackUp) setBackupOpen(false);
  }, [canBackUp]);
  const backupRequest = useChrome((s) => s.backupRequest);
  useOnRequest(backupRequest?.seq ?? 0, () => {
    if (!canBackUp || backupRequest?.workspaceId !== id) return;
    const el = document.activeElement;
    if (!el || el === document.body) focusActiveTab();
    setBackupOpen(true);
  });

  /** What a pane shows: its active tab's content, or what stands in for it (one Reconnect, in the first pane). */
  const body = (pane: PaneIndex) => {
    const tab = workspace.tabs.find((t) => t.id === paneActiveTabId(workspace, pane)) ?? null;
    if (!connected) return pane === 0 ? <Disconnected workspace={workspace} error={connectError} /> : null;
    // A tab whose content throws shows an error panel in its place, not a blank window.
    if (tab)
      return (
        <TabErrorBoundary key={tab.id} workspaceId={workspace.id} tabId={tab.id}>
          <TabContent workspace={workspace} tab={tab} />
        </TabErrorBoundary>
      );
    return (
      <div className="p-5">
        <p>{strings.workspace.noTabs}</p>
        {queryTabs && (
          <p className="text-muted">
            {(queryKind === "console" ? strings.console.noTabsHint : strings.workspace.noTabsHint)(formatShortcut(newTabShortcut))}
          </p>
        )}
      </div>
    );
  };
  // The status region stays mounted whether or not there is a notice and its text is put in
  // after it mounted: a region that appears together with its text is not announced (#796).
  const notice = (
    <div
      className={
        workspace.notice ? "flex items-center gap-2 border-b border-border bg-surface px-3 py-1 text-sm" : "contents"
      }
    >
      <StatusText text={workspace.notice} label={strings.workspace.noticeLabel} className="min-w-0 flex-1 text-warning" />
      {workspace.notice && (
        <button
          type="button"
          onClick={() => dismissNotice(id)}
          className="shrink-0 rounded-sm border border-border px-2 py-0.5 hover:bg-surface-2 outline-none focus-visible:focus-ring"
        >
          {strings.workspace.dismissNotice}
        </button>
      )}
    </div>
  );
  /** A pane's place (CSS order, the same as its DOM place) and share of the split box, never under its minimum size. */
  const paneStyle = (pane: PaneIndex): CSSProperties | undefined => {
    if (!split) return undefined;
    const share = pane === 0 ? split.ratio : Math.round((1 - split.ratio) * 100) / 100;
    const min = split.direction === "down" ? { minHeight: PANE_MIN_HEIGHT } : { minWidth: PANE_MIN_WIDTH };
    return { order: pane * 2, flexGrow: share, flexBasis: 0, ...min };
  };
  // Each pane renders in a slot that keeps its tab mounted when the tab changes pane (one
  // keyed list, so a slot never remounts for its place), in screen order: the first pane
  // before the second in the DOM, also after a tab moved to the other pane (KeepViewOnReorder).
  const panes = slots.map((slot, index) => {
    const pane = index as PaneIndex;
    return (
      <PaneView key={slot} workspace={workspace} pane={pane} banner={pane === 0 ? notice : null} style={paneStyle(pane)}>
        {body(pane)}
      </PaneView>
    );
  });
  const separator = split && (
    <SplitSeparator
      key="separator"
      direction={split.direction}
      ratio={split.ratio}
      controls={paneDomId(id, 0)}
      onRatio={(r) => setSplitRatio(id, r)}
    />
  );

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex min-h-0 flex-1">
        {connected && sidebarVisible && <Sidebar workspace={workspace} />}
        <div
          ref={splitBox}
          className={`flex min-h-0 min-w-0 flex-1 ${split?.direction === "down" ? "flex-col" : "flex-row"}`}
        >
          {[panes[0], separator, panes[1]].filter(Boolean)}
        </div>
        <KeepViewOnReorder order={slots.join("")} root={splitBox} />
        <TabSwitcher workspace={workspace} />
        {usersOpen && canShowUsers && <UsersDialog workspace={workspace} onClose={() => setUsersOpen(false)} />}
        {/* aria-live, not a second role="status": the workspace's notice is its status region. */}
        <span aria-live="polite" aria-atomic="true" data-split-announce="" className="sr-only">
          {heard.text}
        </span>
      </div>
      {backupOpen && canBackUp && <BackupDialog workspace={workspace} onClose={() => setBackupOpen(false)} />}
      {processListOpen && <ProcessListDialog workspace={workspace} onClose={() => setProcessListOpen(false)} />}
    </div>
  );
}
