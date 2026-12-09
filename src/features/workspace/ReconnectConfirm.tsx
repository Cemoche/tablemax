import { strings } from "../../lib/strings";
import { useRestoreFocus } from "../../lib/useRestoreFocus";
import { useWorkspaces } from "../../stores/workspaces";
import { ConfirmDialog } from "./ConfirmDialog";

/**
 * "Reconnect?" before a live reconnect closes the SQL sessions of the workspace's SQL tabs
 * (#123): their transactions, temporary tables and settings, and the queries they run.
 * Mounted once at the app root, like CloseConfirm.
 */
export function ReconnectConfirm() {
  const ask = useWorkspaces((s) => s.reconnectAsk);
  const name = useWorkspaces((s) => s.workspaces.find((w) => w.id === ask?.wsId)?.name ?? "");
  if (!ask) return null;
  return <ReconnectConfirmDialog name={name} running={ask.running} sessions={ask.sessions} />;
}

function ReconnectConfirmDialog({ name, running, sessions }: { name: string; running: number; sessions: number }) {
  // Cancel: the focus goes back to what had it (the editor, the grid, the popover's trigger).
  useRestoreFocus();
  const confirm = useWorkspaces((s) => s.confirmReconnect);
  const cancel = useWorkspaces((s) => s.cancelReconnect);
  return (
    <ConfirmDialog
      title={strings.workspace.reconnectTitle}
      message={strings.workspace.reconnectMessage(name, running, sessions)}
      confirmLabel={strings.workspace.reconnectOk}
      cancelLabel={strings.workspace.reconnectCancel}
      onConfirm={confirm}
      onCancel={cancel}
    />
  );
}
