import { type KeymapActionId, alternateShortcuts, useAction, useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { useShortcut } from "../../lib/shortcuts";
import { strings } from "../../lib/strings";
import { usePendingChanges } from "../../stores/pendingChanges";
import { useSettings } from "../../stores/settings";
import {
  type PaneIndex,
  type Tab,
  type Workspace,
  capabilitiesOf,
  paneActiveTabId,
  sqlDialect,
  useWorkspaces,
} from "../../stores/workspaces";
import { QueryTab } from "../editor/QueryTab";
import { TableDataTab } from "../grid/TableDataTab";
import { Sidebar, useSidebarShortcuts } from "../sidebar/Sidebar";
import { focusActiveTab } from "./focusActiveTab";
import { PaneView } from "./PaneView";
import { SplitSeparator } from "./SplitSeparator";
import { TabSwitcher } from "./TabSwitcher";
import { useNavigationShortcuts } from "./navigation";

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
  return <QueryTab workspace={workspace} tab={tab} />;
}

/** In place of the tab content while the workspace has no backend connection. */
function Disconnected({ workspace, error }: { workspace: Workspace; error: string | null }) {
  const requestConnect = useWorkspaces((s) => s.requestConnect);
  if (workspace.status === "connecting") {
    return <p className="p-5 text-muted">{strings.session.connecting}</p>;
  }
  return (
    <div className="flex flex-col items-start gap-2 p-5">
      <p className="font-semibold">{strings.session.disconnected}</p>
      <p className="text-muted">{strings.session.disconnectedHint}</p>
      {error && <p className="text-danger-text">{error}</p>}
      <button
        type="button"
        onClick={() => requestConnect(workspace.id)}
        className="rounded-sm border border-border px-3 py-1 hover:bg-surface-2 outline-none focus-visible:focus-ring"
      >
        {strings.session.reconnect}
      </button>
    </div>
  );
}

interface Props {
  workspace: Workspace;
  /** Why the last connect of this (disconnected) workspace failed. */
  connectError?: string | null;
}

/** The minimum size of a pane of a split workspace, beside the other (width) or stacked (height). */
const PANE_MIN_WIDTH = 280;
const PANE_MIN_HEIGHT = 160;

export function WorkspaceView({ workspace, connectError = null }: Props) {
  const openQueryTab = useWorkspaces((s) => s.openQueryTab);
  const closeTab = useWorkspaces((s) => s.closeTab);
  const sidebarVisible = useWorkspaces((s) => s.sidebarVisible);
  const dismissNotice = useWorkspaces((s) => s.dismissNotice);
  const toggleSplit = useWorkspaces((s) => s.toggleSplit);
  const focusOtherPane = useWorkspaces((s) => s.focusOtherPane);
  const setSplitRatio = useWorkspaces((s) => s.setSplitRatio);
  const { id, activeTabId, split } = workspace;
  const active = workspace.tabs.find((t) => t.id === activeTabId) ?? null;
  const newTabShortcut = useEffectiveShortcut("query.new");
  const { sqlEditor } = capabilitiesOf(workspace);

  // A restored workspace has a placeholder id until it connects: nothing below may
  // reach the backend with it.
  const connected = workspace.status === "connected";

  useSidebarShortcuts(id, connected);
  useTabShortcuts(id);
  useNavigationShortcuts(id, true);
  useAction("query.new", () => {
    if (sqlEditor) openQueryTab(id);
  });
  // Ctrl+E (TablePlus ⌘E): the SQL editor, in a new SQL tab like the toolbar's SQL button.
  useAction("editor.open", () => {
    if (sqlEditor) openQueryTab(id);
  });
  useAction("tab.close", () => {
    if (activeTabId) closeTab(id, activeTabId);
  });
  // Mod+S commits the active table tab (a SQL tab binds Mod+S to save the query), unless
  // a modal (useAction) or the grid's cell editor is open: the edit being typed is not
  // pending yet. A restored workspace's placeholder id must not reach the backend.
  useAction("grid.commit", () => {
    if (!connected || active?.kind !== "table") return;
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

  /** What a pane shows: its active tab's content, or what stands in for it. */
  const body = (pane: PaneIndex) => {
    const tab = workspace.tabs.find((t) => t.id === paneActiveTabId(workspace, pane)) ?? null;
    if (!connected) return <Disconnected workspace={workspace} error={connectError} />;
    if (tab) return <TabContent key={tab.id} workspace={workspace} tab={tab} />;
    return (
      <div className="p-5">
        <p>{strings.workspace.noTabs}</p>
        {sqlEditor && <p className="text-muted">{strings.workspace.noTabsHint(formatShortcut(newTabShortcut))}</p>}
      </div>
    );
  };
  const notice = workspace.notice && (
    <div className="flex items-center gap-2 border-b border-border bg-surface px-3 py-1 text-sm">
      <span role="status" className="min-w-0 flex-1 text-warning">
        {workspace.notice}
      </span>
      <button
        type="button"
        onClick={() => dismissNotice(id)}
        className="shrink-0 rounded-sm border border-border px-2 py-0.5 hover:bg-surface-2 outline-none focus-visible:focus-ring"
      >
        {strings.workspace.dismissNotice}
      </button>
    </div>
  );
  /** A pane's share of the split box, never under its minimum size. */
  const paneStyle = (share: number) =>
    split?.direction === "down"
      ? { flexGrow: share, flexBasis: 0, minHeight: PANE_MIN_HEIGHT }
      : { flexGrow: share, flexBasis: 0, minWidth: PANE_MIN_WIDTH };

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex min-h-0 flex-1">
        {connected && sidebarVisible && <Sidebar workspace={workspace} />}
        {/* The first pane keeps its place (its tab stays mounted) when the split starts or ends. */}
        <div className={`flex min-h-0 min-w-0 flex-1 ${split?.direction === "down" ? "flex-col" : "flex-row"}`}>
          <PaneView workspace={workspace} pane={0} banner={notice} style={split ? paneStyle(split.ratio) : undefined}>
            {body(0)}
          </PaneView>
          {split && (
            <>
              <SplitSeparator direction={split.direction} ratio={split.ratio} onRatio={(r) => setSplitRatio(id, r)} />
              <PaneView workspace={workspace} pane={1} style={paneStyle(Math.round((1 - split.ratio) * 100) / 100)}>
                {body(1)}
              </PaneView>
            </>
          )}
        </div>
        <TabSwitcher workspace={workspace} />
      </div>
    </div>
  );
}
