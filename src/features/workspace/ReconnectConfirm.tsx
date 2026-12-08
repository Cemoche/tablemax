import { strings } from "../../lib/strings";
import { useRestoreFocus } from "../../lib/useRestoreFocus";
import { useWorkspaces } from "../../stores/workspaces";
import { ConfirmDialog } from "./ConfirmDialog";

/**
 * "Reconnect?" before a live reconnect cancels the queries running in the workspace (#123).
 * Mounted once at the app root, like CloseConfirm.
 */
export function ReconnectConfirm() {
  const ask = useWorkspaces((s) => s.reconnectAsk);
  const name = useWorkspaces((s) => s.workspaces.find((w) => w.id === ask?.wsId)?.name ?? "");
  if (!ask) return null;
  return <ReconnectConfirmDialog name={name} running={ask.running} />;
}

function ReconnectConfirmDialog({ name, running }: { name: string; running: number }) {
  // Cancel: the focus goes back to what had it (the editor, the grid, the popover's trigger).
  useRestoreFocus();
  const confirm = useWorkspaces((s) => s.confirmReconnect);
  const cancel = useWorkspaces((s) => s.cancelReconnect);
  return (
    <ConfirmDialog
      title={strings.workspace.reconnectTitle}
      message={strings.workspace.reconnectRunning(name, running)}
      confirmLabel={strings.workspace.reconnectOk}
      cancelLabel={strings.workspace.reconnectCancel}
      onConfirm={confirm}
      onCancel={cancel}
    />
  );
}
