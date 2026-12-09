import { MoreHorizontal } from "lucide-react";
import { memo, useId, useSyncExternalStore } from "react";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { Widget } from "../../lib/types";
import type { WidgetRun } from "../../stores/boardRuns";
import { type MenuEntry, MenuButton } from "../grid/MenuButton";
import { WidgetBody } from "./widgets/WidgetBody";

const F = strings.boards.frame;
const E = strings.boards.edit;

/** An error message is database text of any length: this much of it is shown. */
export const MAX_MESSAGE_CHARS = 300;

/** `text` cut to `MAX_MESSAGE_CHARS` characters (never in the middle of one), with an ellipsis. */
export function boundedMessage(text: string): string {
  if (text.length <= MAX_MESSAGE_CHARS) return text;
  const chars = [...text];
  return chars.length <= MAX_MESSAGE_CHARS ? text : chars.slice(0, MAX_MESSAGE_CHARS).join("") + F.ellipsis;
}

/** How old a value is, in words: seconds under a minute, then minutes, hours, days. */
export function updatedLabel(ageMs: number): string {
  const seconds = Math.max(0, Math.floor(ageMs / 1000));
  if (seconds < 5) return F.updatedNow;
  if (seconds < 60) return F.updatedSeconds(seconds);
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return F.updatedMinutes(minutes);
  const hours = Math.floor(minutes / 60);
  return hours < 24 ? F.updatedHours(hours) : F.updatedDays(Math.floor(hours / 24));
}

// One clock for every frame on screen (not a timer per widget): it ticks only while a frame
// shows an age, and a frame draws again only when its own words change.
let clock = Date.now();
let ticking: ReturnType<typeof setInterval> | null = null;
const watchers = new Set<() => void>();

function watchClock(onTick: () => void): () => void {
  if (watchers.size === 0) {
    clock = Date.now();
    ticking = setInterval(() => {
      clock = Date.now();
      for (const watcher of [...watchers]) watcher();
    }, 1000);
  }
  watchers.add(onTick);
  return () => {
    watchers.delete(onTick);
    if (watchers.size === 0 && ticking !== null) {
      clearInterval(ticking);
      ticking = null;
    }
  };
}

/** "Updated 12 s ago", kept current. Plain text: an age that changes is not announced. */
function UpdatedAgo({ at }: { at: number }) {
  return useSyncExternalStore(watchClock, () => updatedLabel((ticking === null ? Date.now() : clock) - at));
}

const menuButton =
  "flex size-6 shrink-0 items-center justify-center rounded-md text-icon outline-none hover:bg-seg-sel focus-visible:focus-ring-inset";
const retryButton =
  "shrink-0 rounded-sm border border-sep px-2 py-0.5 text-text outline-none hover:bg-seg-sel focus-visible:focus-ring-inset aria-disabled:text-text-2 aria-disabled:hover:bg-transparent";
const centred = "flex min-h-0 flex-1 items-center justify-center px-3 text-center text-sm text-text-2";

export interface WidgetFrameProps {
  widget: Widget;
  /** The widget's run (`BoardRunner.runs`). */
  run: WidgetRun;
  /** Runs the widget's query once, as soon as possible. */
  onRefresh: (widgetId: string) => void;
  /** Spread on the header: a press there drags the widget (`DRAG_HANDLE_PROPS`). */
  dragHandleProps?: Record<string, string>;
  /** Why Refresh cannot act now (the board is paused, not started…); none: it can. */
  refreshOff?: string | null;
  /** Outside the viewport: the frame and its title only, nothing of the result is drawn. */
  offscreen?: boolean;
  /** Opens the widget editor on this widget ("Edit" in the menu; none: no such entry). */
  onEdit?: (widgetId: string) => void;
  /** Adds a copy of this widget below it ("Duplicate"; none: no such entry). */
  onDuplicate?: (widgetId: string) => void;
  /** Asks to delete this widget ("Delete"; none: no such entry). */
  onDelete?: (widgetId: string) => void;
  /** Why Duplicate cannot act now (the board is full, its layout locked); none: it can. */
  duplicateOff?: string | null;
  /** Why Delete cannot act now (the layout is locked); none: it can. */
  deleteOff?: string | null;
}

/**
 * One widget of a live board: its title (the grid's drag handle), its menu, its result
 * (`WidgetBody`) and under it how old that result is. Every state is said in words, never
 * by a colour alone:
 * - no result yet: "Loading…" while its first query runs, "No data yet" before;
 * - a result: shown, with "Updated … ago"; while it is refreshed the result stays and the
 *   header says "Refreshing…" (the frame is never emptied between two results);
 * - the query failed: "Query failed:" and the message (database text: a text node, cut to a
 *   bounded length) with Retry; the last result stays, marked "Stale";
 * - the query was refused (not a read): "Query refused:" and the backend's reason, and no
 *   Retry: it runs again once it is edited;
 * - waiting for a confirmation (safe mode "confirm all queries").
 * The frame is a region named by its title and described by its failure, if any. Nothing
 * here is a live region: a board of fifty failing widgets is not fifty alerts. The board
 * says once how many of its widgets failed (`strings.boards.problems`, BoardTab).
 */
export const WidgetFrame = memo(function WidgetFrame({
  widget,
  run,
  onRefresh,
  dragHandleProps,
  refreshOff = null,
  offscreen = false,
  onEdit,
  onDuplicate,
  onDelete,
  duplicateOff = null,
  deleteOff = null,
}: WidgetFrameProps) {
  const titleId = useId();
  const errorId = useId();
  const title = widget.title || F.untitled;
  const refused = run.status === "stopped";
  const waiting = run.status === "needsConfirm";
  const running = run.status === "running";
  // Kept while a retry runs: the alert does not leave and come back at each try.
  const error = run.error;
  const hasData = run.outcome !== null || run.samples.length > 0;
  const stale = hasData && (error !== null || waiting);
  const off = refused ? strings.boards.off.refused : refreshOff;
  const refresh = () => onRefresh(widget.id);
  const message = error ? boundedMessage(error.message) : "";
  // Refresh first, as it always was; the destructive entry last. Off entries stay in the
  // menu with their reason (they would look dead otherwise).
  const items: MenuEntry[] = [{ label: F.refresh, off, onSelect: refresh }];
  if (onEdit) items.push({ label: E.edit, onSelect: () => onEdit(widget.id) });
  if (onDuplicate) items.push({ label: E.duplicate, off: duplicateOff, onSelect: () => onDuplicate(widget.id) });
  if (onDelete) items.push({ label: E.delete, off: deleteOff, onSelect: () => onDelete(widget.id) });

  return (
    <section
      aria-labelledby={titleId}
      aria-describedby={error !== null ? errorId : undefined}
      data-widget-frame={widget.id}
      // Not clipped: the menu opens over the body, and past the frame when it is narrow.
      className="flex h-full min-h-0 min-w-0 flex-col rounded-md border border-sep bg-content text-text"
    >
      <header {...dragHandleProps} className="flex h-7 shrink-0 items-center gap-1.5 border-b border-sep pr-0.5 pl-2">
        <h3 id={titleId} {...tipIfCut(title)} className="min-w-0 flex-1 truncate text-sm font-semibold">
          {title}
        </h3>
        {running && (hasData || error !== null) && <span className="shrink-0 text-xs text-text-2">{F.refreshing}</span>}
        <MenuButton
          label={F.actions}
          title={F.actions}
          menuLabel={F.actions}
          align="end"
          className={menuButton}
          items={items}
        >
          <MoreHorizontal size={14} aria-hidden="true" />
        </MenuButton>
      </header>
      {error !== null && (
        <div className="flex shrink-0 items-start gap-2 border-b border-sep px-2 py-1 text-xs">
          <div id={errorId} data-widget-error="" className="min-w-0 flex-1">
            <p className="line-clamp-3 text-danger-text [overflow-wrap:anywhere]" {...tipIfCut(message)}>
              <span className="font-semibold">{refused ? F.refused : F.failed}</span> {message}
            </p>
            {refused && <p className="text-text-2">{F.refusedHint}</p>}
          </div>
          {!refused && (
            <button
              type="button"
              aria-label={F.retryWidget(title)}
              {...tip(off)}
              {...softDisabled(off !== null, refresh)}
              className={retryButton}
            >
              {F.retry}
            </button>
          )}
        </div>
      )}
      {waiting && hasData && <p className="shrink-0 border-b border-sep px-2 py-1 text-xs text-text-2">{F.needsConfirm}</p>}
      {offscreen ? (
        <div className="min-h-0 flex-1" />
      ) : waiting && !hasData ? (
        <p className={centred}>{F.needsConfirm}</p>
      ) : !hasData && error !== null ? (
        // The message above says why there is nothing.
        <div className="min-h-0 flex-1" />
      ) : !hasData && running ? (
        <p className={centred}>{F.loading}</p>
      ) : (
        <div className="min-h-0 min-w-0 flex-1 overflow-hidden">
          <WidgetBody widget={widget} outcome={run.outcome} samples={run.samples} />
        </div>
      )}
      {!offscreen && run.updatedAt !== null && (
        <p
          data-widget-age=""
          className="shrink-0 truncate border-t border-sep px-2 py-0.5 text-xs text-text-2"
          {...tip(run.outcome ? F.took(run.outcome.elapsedMs) : null)}
        >
          {stale && F.stale + F.staleSeparator}
          <UpdatedAgo at={run.updatedAt} />
        </p>
      )}
    </section>
  );
});
