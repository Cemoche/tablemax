import { type CSSProperties, type ReactNode, useMemo } from "react";
import { strings } from "../../lib/strings";
import { type PaneIndex, type Workspace, focusedPane, paneActiveTabId, useWorkspaces } from "../../stores/workspaces";
import { PaneContext } from "./paneContext";
import { TabBar } from "./TabBar";
import { tabDomId, tabPanelDomId } from "./tabDom";

interface Props {
  workspace: Workspace;
  pane: PaneIndex;
  /** What the pane shows: its active tab's content, or what stands in for it. */
  children: ReactNode;
  /** Between the tab bar and the content (the workspace's notice, in the first pane). */
  banner?: ReactNode;
  /** The pane's share of a split (flex sizes, minimums); none without a split. */
  style?: CSSProperties;
}

/**
 * One pane of a workspace (split view, spec §A.2): its tab bar and its active tab's panel.
 * Without a split it is the workspace's only pane, rendered as before (no group, no name).
 * Split, it is a group named after its place ("Left pane"…); a press or the keyboard focus
 * inside it makes it the focused pane, and its `PaneContext` silences every action bound
 * under it (`useAction`) while it is not the focused one.
 */
export function PaneView({ workspace, pane, children, banner, style }: Props) {
  const focusPane = useWorkspaces((s) => s.focusPane);
  const { id, split } = workspace;
  const focused = !split || focusedPane(workspace) === pane;
  const context = useMemo(() => ({ focused }), [focused]);
  const activeId = paneActiveTabId(workspace, pane);
  const active = workspace.tabs.some((t) => t.id === activeId) ? activeId : null;
  // The store ignores a pane that is already focused, or a workspace without a split.
  const take = () => focusPane(id, pane);

  return (
    <PaneContext.Provider value={context}>
      <div
        role={split ? "group" : undefined}
        aria-label={split ? strings.workspace.paneNames[split.direction][pane] : undefined}
        onPointerDownCapture={take}
        onFocusCapture={take}
        style={style}
        className="flex min-w-0 flex-1 flex-col"
      >
        <TabBar workspace={workspace} pane={pane} />
        {banner}
        {/* The active tab's panel, named by the tab (aria-labelledby wins over aria-label). */}
        <div
          data-tab-content=""
          tabIndex={-1}
          id={tabPanelDomId(id, pane)}
          role={active ? "tabpanel" : undefined}
          aria-labelledby={active ? tabDomId(id, active) : undefined}
          aria-label={strings.workspace.tabContentLabel}
          className="min-h-0 flex-1 overflow-auto outline-none"
        >
          {children}
        </div>
      </div>
    </PaneContext.Provider>
  );
}
