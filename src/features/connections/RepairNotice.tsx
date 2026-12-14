import { useEffect, useState } from "react";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { RepairNotice as Notice } from "../../lib/types";

/**
 * The one-time notice of the start-up repair of saved connections that held a password in
 * their settings (#483): which connections, never a value, and that the password must be
 * changed. The backend gives it once, to the first window that asks; Dismiss hides it.
 */
export function RepairNotice() {
  const [notice, setNotice] = useState<Notice | null>(null);
  useEffect(() => {
    let live = true;
    Promise.resolve()
      .then(() => ipc.connectionsRepairNotice())
      .then(
        (n) => {
          if (live && n && (n.repaired.length > 0 || n.check.length > 0 || (n.rebuilt ?? []).length > 0)) setNotice(n);
        },
        () => {},
      );
    return () => {
      live = false;
    };
  }, []);
  if (!notice) return null;
  const t = strings.secretRepair;
  return (
    <div className="flex items-start gap-2 border-b border-border bg-surface px-4 py-2 text-sm">
      <div role="status" className="min-w-0 flex-1 text-warning">
        {(notice.rebuilt ?? []).length > 0 && <p>{t.rebuilt(notice.rebuilt)}</p>}
        {notice.repaired.length > 0 && <p>{t.repaired(notice.repaired)}</p>}
        {notice.check.length > 0 && <p>{t.check(notice.check)}</p>}
      </div>
      <button
        type="button"
        onClick={() => setNotice(null)}
        className="shrink-0 rounded-sm border border-border px-2 py-0.5 hover:bg-surface-2 outline-none focus-visible:focus-ring"
      >
        {t.dismiss}
      </button>
    </div>
  );
}
