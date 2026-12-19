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
  // Its workspace closed meanwhile: no offer (closing it also drops the ask).
  const name = useWorkspaces((s) => s.workspaces.find((w) => w.id === ask?.wsId)?.name);
  if (!ask || name === undefined) return null;
  return <QueryTabConnectDialog name={name} run={ask.request.run === true} />;
}

function QueryTabConnectDialog({ name, run }: { name: string; run: boolean }) {
  // Cancel: the focus goes back to what had it (the toolbar button, the editor, the sidebar).
  useRestoreFocus();
  const confirm = useWorkspaces((s) => s.confirmQueryTab);
  const cancel = useWorkspaces((s) => s.cancelQueryTab);
  return (
    <ConfirmDialog
      title={strings.workspace.connectForTabTitle}
      message={(run ? strings.workspace.connectForTabRunMessage : strings.workspace.connectForTabMessage)(name)}
      confirmLabel={strings.workspace.connectForTabOk}
      cancelLabel={strings.workspace.connectForTabCancel}
      onConfirm={confirm}
      onCancel={cancel}
    />
  );
}
