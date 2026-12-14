import { strings } from "../../lib/strings";
import { useRestoreFocus } from "../../lib/useRestoreFocus";
import { useWorkspaces } from "../../stores/workspaces";
import { ConfirmDialog } from "./ConfirmDialog";

/**
 * "Connect?" when a new SQL tab is asked for on a disconnected workspace (#371): no dead tab
 * opens; Connect runs the workspace's normal connect (its prompts and confirmations), and the
 * tab opens once connected. Mounted once at the app root, like ReconnectConfirm.
 */
export function QueryTabConnectConfirm() {
  const ask = useWorkspaces((s) => s.queryTabAsk);
  const name = useWorkspaces((s) => s.workspaces.find((w) => w.id === ask?.wsId)?.name ?? "");
  if (!ask) return null;
  return <QueryTabConnectDialog name={name} />;
}

function QueryTabConnectDialog({ name }: { name: string }) {
  // Cancel: the focus goes back to what had it (the toolbar button, the editor, the sidebar).
  useRestoreFocus();
  const confirm = useWorkspaces((s) => s.confirmQueryTab);
  const cancel = useWorkspaces((s) => s.cancelQueryTab);
  return (
    <ConfirmDialog
      title={strings.workspace.connectForTabTitle}
      message={strings.workspace.connectForTabMessage(name)}
      confirmLabel={strings.workspace.connectForTabOk}
      cancelLabel={strings.workspace.connectForTabCancel}
      onConfirm={confirm}
      onCancel={cancel}
    />
  );
}
