import { strings } from "../../lib/strings";
import { CopySavedQueries } from "./CopySavedQueries";
import { saveThisWindowSession, useSessionSkipped } from "../../stores/session";

/**
 * Shown while the window runs after "Reload without session" (#735): it saves no session, so
 * the saved one is kept for the next start. The button is the user's knowing choice to save this
 * window's tabs in its place.
 */
export function SessionSkippedNotice() {
  const skipped = useSessionSkipped((s) => s.skipped);
  if (!skipped) return null;
  const t = strings.sessionSkipped;
  return (
    <div className="flex shrink-0 items-start gap-2 border-b border-border bg-surface px-4 py-2 text-sm">
      <p className="min-w-0 flex-1 text-warning">{t.notice}</p>
      <CopySavedQueries />
      <button
        type="button"
        onClick={saveThisWindowSession}
        className="shrink-0 rounded-sm border border-border px-2 py-0.5 hover:bg-surface-2 outline-none focus-visible:focus-ring"
      >
        {t.saveThisWindow}
      </button>
    </div>
  );
}
