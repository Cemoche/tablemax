import { strings } from "../../lib/strings";
import { useRestoreFocus } from "../../lib/useRestoreFocus";
import { type PendingTotals, answerQuit, useQuitRequest } from "../../stores/session";
import { ConfirmDialog } from "./ConfirmDialog";

/**
 * "Quit with pending changes?" when the window is closed while table tabs hold pending
 * grid changes (they are not part of the session), worded differently while a commit of
 * them runs or lost its connection. Mounted once at the app root; the backend holds the
 * close until the answer.
 */
export function QuitConfirm() {
  const req = useQuitRequest((s) => s.request);
  if (!req) return null;
  return <QuitConfirmDialog totals={req} />;
}

function QuitConfirmDialog({ totals: { count, tabs, unsure } }: { totals: PendingTotals }) {
  // Cancel: the focus goes back to what had it.
  useRestoreFocus();
  return (
    <ConfirmDialog
      title={strings.session.quitTitle}
      // A running commit (or one that lost its connection) may be written: not "discards".
      message={unsure ? strings.session.quitMessageUnsure(count, tabs) : strings.session.quitMessage(count, tabs)}
      confirmLabel={unsure ? strings.session.quitOkUnsure : strings.session.quitOk}
      cancelLabel={strings.session.quitCancel}
      onConfirm={() => answerQuit(true)}
      onCancel={() => answerQuit(false)}
    />
  );
}
