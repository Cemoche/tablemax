import { useEffect, useState } from "react";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { DataFolderNotice as Notice } from "../../lib/types";

/**
 * The notice of a data folder that could not be written at start (#593): the app runs with
 * what it could read and saves nothing this session; the folder is named. The backend
 * answers it every time it is asked (a StrictMode double effect, a reload and a second
 * window all get it); Dismiss hides it in this window until it is loaded again.
 */
export function DataFolderNotice() {
  const [notice, setNotice] = useState<Notice | null>(null);
  useEffect(() => {
    let live = true;
    Promise.resolve()
      .then(() => ipc.dataFolderNotice())
      .then(
        (n) => {
          if (live && n) setNotice(n);
        },
        () => {},
      );
    return () => {
      live = false;
    };
  }, []);
  if (!notice) return null;
  const t = strings.dataFolder;
  const text = t[notice.problem] ?? t.readOnly;
  return (
    <div className="flex items-start gap-2 border-b border-border bg-surface px-4 py-2 text-sm">
      <p role="status" className="min-w-0 flex-1 break-words text-warning">
        {text(notice.folder)}
      </p>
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
