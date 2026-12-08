import { strings } from "../../lib/strings";
import { useRestoreFocus } from "../../lib/useRestoreFocus";
import { answerQuit, useQuitRequest } from "../../stores/session";
import { ConfirmDialog } from "./ConfirmDialog";

/**
 * "Quit with pending changes?" when the window is closed while table tabs hold pending
 * grid changes (they are not part of the session). Mounted once at the app root; the
 * backend holds the close until the answer.
 */
export function QuitConfirm() {
  const req = useQuitRequest((s) => s.request);
  if (!req) return null;
  return <QuitConfirmDialog count={req.count} tabs={req.tabs} />;
}

function QuitConfirmDialog({ count, tabs }: { count: number; tabs: number }) {
  // Cancel: the focus goes back to what had it.
  useRestoreFocus();
  return (
    <ConfirmDialog
      title={strings.session.quitTitle}
      message={strings.session.quitMessage(count, tabs)}
      confirmLabel={strings.session.quitOk}
      cancelLabel={strings.session.quitCancel}
      onConfirm={() => answerQuit(true)}
      onCancel={() => answerQuit(false)}
    />
  );
}
