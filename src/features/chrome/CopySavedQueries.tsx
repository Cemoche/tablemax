import { useState } from "react";
import { ERROR_PANEL_BUTTON } from "../../lib/errorPanel";
import * as ipc from "../../lib/ipc";
import { extractSavedQueries, savedQueriesText } from "../../lib/savedQueries";
import { strings } from "../../lib/strings";

const S = strings.sessionQueriesCopy;

/**
 * "Copy the saved queries" (#810): reads the stored session as text (`sessionLoad`), keeps only
 * the name and SQL of its query tabs and puts them on the clipboard. It restores nothing and
 * writes nothing (no `sessionSave`): the session stays on disk as it is. Depends only on the
 * IPC calls and strings, so the root error panel can show it.
 */
export function CopySavedQueries() {
  const [status, setStatus] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const copy = async () => {
    if (busy) return;
    setBusy(true);
    try {
      const found = extractSavedQueries(await ipc.sessionLoad());
      if (found.queries.length === 0) {
        setStatus(S.none);
      } else {
        await navigator.clipboard.writeText(savedQueriesText(found));
        setStatus(S.copied(found.queries.length, found.partial));
      }
    } catch {
      setStatus(S.failed);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex flex-col items-start gap-1">
      <button type="button" title={S.hint} onClick={copy} className={ERROR_PANEL_BUTTON}>
        {S.copy}
      </button>
      <p role="status" className="text-sm text-muted">
        {status}
      </p>
    </div>
  );
}
