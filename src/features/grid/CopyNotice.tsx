import { strings } from "../../lib/strings";

/** What a copy has to say; `action`: an explicit choice offered with it (#436: Copy anyway). */
export interface CopyNoticeState {
  error: boolean;
  text: string;
  /** "Loading…" of a copy in progress (no time limit). */
  loading?: boolean;
  action?: { label: string; run: () => void };
}

/** What the last copy of a grid's menu has to say (useSelectionCopy), above the grid, dismissable. */
export function CopyNotice({ notice, onDismiss }: { notice: CopyNoticeState; onDismiss: () => void }) {
  const action = notice.action;
  return (
    <div
      role={notice.error ? "alert" : "status"}
      className={`flex items-center gap-2 border-b border-border px-3 py-1 text-sm ${notice.error ? "text-danger-text" : "text-muted"}`}
    >
      <span className="min-w-0 flex-1 break-words">{notice.text}</span>
      {action && (
        <button
          type="button"
          onClick={action.run}
          className="shrink-0 rounded-sm px-1.5 text-fg underline hover:bg-surface-2 outline-none focus-visible:focus-ring"
        >
          {action.label}
        </button>
      )}
      <button
        type="button"
        aria-label={strings.grid.dismiss}
        onClick={onDismiss}
        className="shrink-0 rounded-sm px-1.5 text-fg hover:bg-surface-2 outline-none focus-visible:focus-ring"
      >
        {strings.grid.dismissText}
      </button>
    </div>
  );
}
