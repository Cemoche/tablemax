import { strings } from "../../lib/strings";
import { type WindowCloseRequest, useWindowClose } from "../../stores/windowClose";
import { useWorkspaces } from "../../stores/workspaces";
import { ConfirmDialog } from "./ConfirmDialog";
import { focusActiveTab } from "./focusActiveTab";
import { tableLabel } from "./tabInfo";

/**
 * "Discard N pending changes?" before a tab or a workspace with pending changes closes, and
 * the window's own question (`WindowCloseConfirm`) before the window closes or the app quits
 * with something at stake. Mounted once at the app root: a workspace can be closed from the
 * switcher while another view is shown.
 */
export function CloseConfirm() {
  const req = useWorkspaces((s) => s.closeRequest);
  const windowReq = useWindowClose((s) => s.request);
  return (
    <>
      {req && <CloseConfirmDialog req={req} />}
      {/* After the other question in the document: it stacks above it. */}
      {windowReq && <WindowCloseConfirm req={windowReq} />}
    </>
  );
}

/** The sentences of the window question: what the close would discard or interrupt. */
export function windowCloseMessage(req: WindowCloseRequest): string {
  const w = strings.session.windowClose;
  const parts: string[] = [];
  if (req.unchecked) parts.push(w.unchecked);
  if (req.count > 0 || req.unsure) {
    parts.push(req.unsure ? w.changesUnsure(req.count, req.tabs, req.tables) : w.changes(req.count, req.tabs, req.tables));
  }
  if (req.queries > 0) parts.push(w.queries(req.queries));
  if (req.transfers > 0) parts.push(w.transfers(req.transfers));
  if (req.saveFailed) parts.push(w.saveFailed);
  // Last: what to do once answered, whatever the answer.
  if (req.quitting && req.systemRequest) parts.push(w.systemStopped);
  return parts.join(" ");
}

/**
 * The question asked when this window closes (or the app quits) with pending changes, a
 * running query or commit, or an import or export in flight. Cancel (focused first), Escape
 * keep the window; the other button discards. It can arrive over any open dialog (Settings,
 * Quick Look...), so it is drawn above them; the focus goes back to what had it, the focused
 * pane's content in a split view (`ConfirmDialog` → `useModalFocus` → `guardFocusRestore`).
 */
function WindowCloseConfirm({ req }: { req: WindowCloseRequest }) {
  const w = strings.session.windowClose;
  const discard = useWindowClose((s) => s.discard);
  const cancel = useWindowClose((s) => s.cancel);
  // A running commit (or one that lost its connection) may be written, and a session that
  // could not be saved is not discarded either: "anyway", not "discard".
  const unsure = req.unsure || req.saveFailed || req.unchecked === true;
  return (
    <ConfirmDialog
      title={req.quitting ? w.quitTitle : w.closeTitle}
      message={windowCloseMessage(req)}
      confirmLabel={req.quitting ? (unsure ? w.quitOkUnsure : w.quitOk) : unsure ? w.closeOkUnsure : w.closeOk}
      cancelLabel={w.cancel}
      aboveDialogs
      onConfirm={discard}
      onCancel={() => {
        cancel();
        // An open palette closed for this question and took its field with it: the focused
        // pane's content takes the focus (checked once the question has unmounted).
        refocusAfterClose();
      }}
    />
  );
}

type CloseRequest = NonNullable<ReturnType<typeof useWorkspaces.getState>["closeRequest"]>;

function CloseConfirmDialog({ req }: { req: CloseRequest }) {
  // Cancel: ConfirmDialog gives the focus back to what had it (the tab, the grid, the editor).
  const confirmClose = useWorkspaces((s) => s.confirmClose);
  const cancelClose = useWorkspaces((s) => s.cancelClose);
  // The closing tab's table, named in the question (split view: two may have pending changes).
  const table = useWorkspaces((s) => {
    const tab = s.workspaces.find((w) => w.id === req.wsId)?.tabs.find((t) => t.id === req.tabId);
    return tab?.kind === "table" ? tableLabel(tab.object) : null;
  });
  return (
    <ConfirmDialog
      title={strings.grid.discardTitle}
      message={
        req.tabId === null
          ? strings.grid.discardConfirmWorkspace(req.count, req.tabs)
          : strings.grid.discardConfirm(req.count, table)
      }
      confirmLabel={strings.grid.discardOk}
      cancelLabel={strings.grid.discardCancel}
      onConfirm={() =>
        void confirmClose()
          .catch(() => {})
          .finally(refocusAfterClose)
      }
      onCancel={cancelClose}
    />
  );
}

/**
 * Discard: the closed tab often took the element that had the focus along with it (Ctrl+W
 * from its grid or its tab), so the focus would fall to <body>; the tab now shown gets it.
 * Checked once the close has rendered.
 */
function refocusAfterClose() {
  setTimeout(() => {
    const active = document.activeElement;
    if (!active || active === document.body) focusActiveTab();
  }, 0);
}
