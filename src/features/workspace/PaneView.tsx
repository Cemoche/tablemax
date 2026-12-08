import { type CSSProperties, type MouseEvent, type ReactNode, useMemo } from "react";
import { strings } from "../../lib/strings";
import { type PaneIndex, type Workspace, focusedPane, paneActiveTabId, useWorkspaces } from "../../stores/workspaces";
import { focusPaneContent, restoringFocus } from "./focusActiveTab";
import { PaneContext } from "./paneContext";
import { TabBar } from "./TabBar";
import { paneDomId, tabDomId, tabPanelDomId } from "./tabDom";

interface Props {
  workspace: Workspace;
  pane: PaneIndex;
  /** What the pane shows: its active tab's content, or what stands in for it. */
  children: ReactNode;
  /** Between the tab bar and the content (the workspace's notice, in the first pane). */
  banner?: ReactNode;
  /** The pane's place and share in a split (order, flex sizes, minimums); none without a split. */
  style?: CSSProperties;
}

/** What takes the focus on a press: a press elsewhere in a pane focuses its content. */
const FOCUSABLE = 'button, input, select, textarea, a[href], [tabindex], [contenteditable="true"]';

/**
 * One pane of a workspace (split view, spec §A.2): its tab bar and its active tab's panel.
 * Without a split it is the workspace's only pane, rendered as before (no group, no name).
 * Split, it is a group named after its place ("Left pane"…), and its `PaneContext` silences
 * every action bound under it (`useAction`) while it is not the focused one.
 *
 * The store's focused pane and the DOM focus always agree: the focus arriving in a pane
 * (a click, Tab, a dialog of its tab) makes it the focused pane, and nothing else does from
 * here (a closing dialog or menu giving it back excepted: `guardFocusRestore` sends that to
 * the focused pane). A primary press in the other pane focuses its content first, even on a
 * button that takes no focus (WebKit on macOS) or a spot that takes none (the tab bar's gaps);
 * a middle click (closing a tab) leaves the focus, and so the focused pane, where they were,
 * so the keys keep going where the caret is. The other way round (the store focusing a pane)
 * is WorkspaceView's.
 */
export function PaneView({ workspace, pane, children, banner, style }: Props) {
  const focusPane = useWorkspaces((s) => s.focusPane);
  const { id, split } = workspace;
  const focused = !split || focusedPane(workspace) === pane;
  const context = useMemo(() => ({ focused }), [focused]);
  const activeId = paneActiveTabId(workspace, pane);
  const active = workspace.tabs.some((t) => t.id === activeId) ? activeId : null;
  // Before the press's own handlers and default action (capture phase).
  const onMouseDownCapture = (e: MouseEvent<HTMLDivElement>) => {
    if (!split || e.button !== 0) return;
    if (!(e.target instanceof Element && e.target.closest(FOCUSABLE))) {
      // A spot that takes no focus (the tab bar's gaps): the content takes it, not the body.
      e.preventDefault();
      focusPaneContent(pane);
    } else if (!focused) {
      // In the other pane, the pane first: a pressed button takes no focus on macOS, and it
      // must act with its own pane focused (the press may then move the focus on within the
      // pane: a field, the grid, the editor).
      focusPaneContent(pane);
    }
  };

  return (
    <PaneContext.Provider value={context}>
      <div
        id={paneDomId(id, pane)}
        data-pane={pane}
        role={split ? "group" : undefined}
        aria-label={split ? strings.workspace.paneNames[split.direction][pane] : undefined}
        // The store ignores a pane that is already focused, or a workspace without a split. A
        // closing dialog or menu giving the focus back here switches nothing (guardFocusRestore).
        onFocusCapture={() => {
          if (!restoringFocus()) focusPane(id, pane);
        }}
        onMouseDownCapture={onMouseDownCapture}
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
