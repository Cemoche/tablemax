import { History, Pencil, Star, StarOff } from "lucide-react";
import { type KeyboardEvent, useCallback, useEffect, useId, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { DocumentQuery, ObjectRef, SavedMongoQuery } from "../../lib/types";
import { popoverButton, useDismiss } from "../grid/PagePopover";
import { visibleName } from "./fieldNames";

const H = strings.queryHistory;

/** Characters of a summary drawn in the list (the whole query is recalled). */
const SUMMARY_MAX = 300;
/** Favorites kept per collection (mongo_queries.rs MAX_FAVORITES): the star is off beyond. */
export const MAX_FAVORITES = 100;
const TEXT_PARTS = ["project", "sort", "collation", "hint"] as const;
const NUMBER_PARTS = ["skip", "limit", "maxTimeMs"] as const;

/**
 * One line that tells a stored query: its filter (`{}` when empty), then the other inputs it
 * sets, as typed. Display only, cut past `SUMMARY_MAX` characters (code points, so a cut
 * never splits one).
 */
export function querySummary(q: DocumentQuery): string {
  const parts = [q.filter.trim() === "" ? H.emptyFilter : q.filter];
  for (const f of TEXT_PARTS) if (q[f].trim() !== "") parts.push(H.part(H.parts[f], q[f]));
  for (const f of NUMBER_PARTS) {
    const v = q[f];
    if (v !== null) parts.push(H.part(H.parts[f], String(v)));
  }
  const text = parts.join(H.partSeparator);
  if (text.length <= SUMMARY_MAX) return text;
  const points = Array.from(text);
  return points.length <= SUMMARY_MAX ? text : points.slice(0, SUMMARY_MAX).join("") + H.cut;
}

/** A 26 px control of the query bar, the toolbar's look (spec §5.2). */
const button =
  "flex h-6.5 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-expanded:bg-seg-sel";
/** Under its trigger (the query bar is at the top of the tab), the bottom bar popovers' look. */
const box =
  "absolute top-full right-0 z-popover mt-1.5 flex w-96 max-w-[80vw] flex-col gap-2 rounded-lg border border-pill-border bg-pill p-2 text-sm text-text shadow-lg outline-none";
const itemButton =
  "flex min-w-0 flex-1 flex-col items-start rounded-md px-1.5 py-0.5 text-left text-text outline-none hover:bg-seg-sel focus-visible:focus-ring-inset";
const iconButton =
  "flex size-6 shrink-0 items-center justify-center rounded-md text-icon outline-none hover:bg-seg-sel focus-visible:focus-ring-inset aria-disabled:text-icon-dim aria-disabled:hover:bg-transparent";
const nameField =
  "h-6 min-w-0 flex-1 rounded-md border border-pill-border bg-search px-1.5 text-sm text-text outline-none focus-visible:focus-ring-inset aria-invalid:border-danger";
const dangerButton =
  "flex h-6 items-center justify-center rounded-md border border-danger-strong bg-danger-strong px-3 text-sm text-danger-contrast outline-none focus-visible:focus-ring";
/** Clear history: off (aria-disabled, it keeps its tooltip) while there is no recent query. */
const clearButton = `${popoverButton} aria-disabled:text-icon-dim aria-disabled:hover:bg-btn`;
const ICON = { size: 14, strokeWidth: 1.6, "aria-hidden": true } as const;

interface Props {
  workspaceId: string;
  /** The workspace's connection: the backend refuses another one's. */
  connectionId: string;
  /** The collection; `schema` is its database (no button without one: nothing is recorded). */
  object: ObjectRef;
  /** Puts `query` back in the bar exactly as it was typed, and runs it. */
  onRecall: (query: DocumentQuery) => void;
}

/**
 * The History button of a collection's query bar and its popover (MongoDB plan, Task 9): the
 * collection's recent queries (the backend records a query when its first page succeeds),
 * then its favorites; a click puts one back in the bar and runs it. Save as favorite, rename,
 * remove from favorites, Clear history (the recent ones; favorites stay). Not modal: Escape
 * or a press outside closes it, the focus goes back to the button. Queries and names are
 * user data: text nodes only.
 */
export function QueryHistory({ workspaceId, connectionId, object, onRecall }: Props) {
  const [open, setOpen] = useState(false);
  const buttonRef = useRef<HTMLButtonElement>(null);
  if (object.schema === null) return null;
  return (
    <div className="relative">
      <button
        ref={buttonRef}
        type="button"
        className={button}
        aria-haspopup="dialog"
        aria-expanded={open}
        {...tip(H.buttonHint)}
        onClick={() => setOpen((o) => !o)}
      >
        <History {...ICON} />
        <span>{H.button}</span>
      </button>
      {open && (
        <HistoryPopover
          workspaceId={workspaceId}
          connectionId={connectionId}
          database={object.schema}
          collection={object.name}
          onRecall={onRecall}
          onClose={(refocus) => {
            setOpen(false);
            if (refocus) buttonRef.current?.focus();
          }}
        />
      )}
    </div>
  );
}

interface PopoverProps {
  workspaceId: string;
  connectionId: string;
  database: string;
  collection: string;
  onRecall: (query: DocumentQuery) => void;
  onClose: (refocus: boolean) => void;
}

function HistoryPopover({ workspaceId, connectionId, database, collection, onRecall, onClose }: PopoverProps) {
  const ref = useRef<HTMLDivElement>(null);
  const labelId = useId();
  const errorId = useId();
  const [entries, setEntries] = useState<SavedMongoQuery[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [editing, setEditing] = useState<{ id: number; name: string; error: string | null } | null>(null);
  const [confirmClear, setConfirmClear] = useState(false);
  /** Where the focus goes once the next render is in (a selector inside the popover). */
  const [focusNext, setFocusNext] = useState<string | null>("[data-recall]");
  useDismiss(ref, onClose);

  const live = useRef(true);
  useEffect(
    () => () => {
      live.current = false;
    },
    [],
  );
  const load = useCallback(async () => {
    try {
      const list = await ipc.mongoQueriesList(workspaceId, connectionId, database, collection);
      if (!live.current) return;
      setEntries(list);
      setLoadError(null);
    } catch (e) {
      if (live.current) setLoadError(toAppError(e).message);
    }
  }, [workspaceId, connectionId, database, collection]);
  useEffect(() => {
    void load();
  }, [load]);

  // The popover takes the focus at once (Escape works while it loads), then gives it to the
  // first entry, or to the control an action asked for.
  useEffect(() => {
    if (!ref.current?.contains(document.activeElement)) ref.current?.focus();
  }, []);
  useEffect(() => {
    if (!focusNext || entries === null) return;
    const target = ref.current?.querySelector<HTMLElement>(focusNext);
    if (target) {
      target.focus();
      setFocusNext(null);
    } else if (focusNext !== "[data-recall]") {
      ref.current?.focus();
      setFocusNext(null);
    }
  }, [focusNext, entries, editing, confirmClear]);

  const recent = (entries ?? []).filter((e) => e.favoriteName === null);
  const favorites = (entries ?? [])
    .filter((e) => e.favoriteName !== null)
    .sort((a, b) => (a.favoriteName ?? "").localeCompare(b.favoriteName ?? ""));

  const recall = (entry: SavedMongoQuery) => {
    onClose(true);
    onRecall(entry.query);
  };
  const saveName = async () => {
    if (!editing) return;
    const { id, name } = editing;
    try {
      await ipc.mongoQueryFavorite(workspaceId, connectionId, id, name);
      await load();
      setEditing(null);
      setFocusNext(`[data-entry="${id}"] [data-recall]`);
    } catch (e) {
      setEditing((ed) => ed && { ...ed, error: toAppError(e).message });
      setFocusNext("[data-name-field]");
    }
  };
  const cancelEdit = (id: number) => {
    setEditing(null);
    setFocusNext(`[data-entry="${id}"] [data-recall]`);
  };
  const unfavorite = async (id: number) => {
    try {
      await ipc.mongoQueryFavorite(workspaceId, connectionId, id, null);
      setActionError(null);
      await load();
      setFocusNext("[data-recall]");
    } catch (e) {
      setActionError(H.actionFailed(toAppError(e).message));
    }
  };
  const clear = async () => {
    setConfirmClear(false);
    try {
      await ipc.mongoQueriesClear(workspaceId, connectionId, database, collection);
      setActionError(null);
      await load();
      setFocusNext("[data-clear]");
    } catch {
      setActionError(H.clearFailed);
    }
  };
  // Enter in the field saves (without submitting the query bar's form around it); Escape
  // anywhere in the name editor leaves it without closing the popover.
  const onNameKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== "Enter") return;
    e.preventDefault();
    void saveName();
  };
  const onEditorKey = (e: KeyboardEvent<HTMLDivElement>, id: number) => {
    if (e.key !== "Escape") return;
    e.preventDefault();
    cancelEdit(id);
  };

  const nameEditor = (id: number) =>
    editing?.id === id && (
      <div className="flex flex-col gap-1 px-1.5 pb-1" onKeyDown={(e) => onEditorKey(e, id)}>
        <div className="flex items-center gap-1.5">
          <input
            type="text"
            aria-label={H.nameLabel}
            autoComplete="off"
            spellCheck={false}
            value={editing.name}
            aria-invalid={editing.error ? true : undefined}
            aria-describedby={editing.error ? errorId : undefined}
            onChange={(e) => setEditing({ ...editing, name: e.target.value, error: null })}
            onKeyDown={onNameKey}
            className={nameField}
            data-name-field=""
          />
          <button type="button" className={popoverButton} onClick={() => void saveName()}>
            {H.save}
          </button>
          <button type="button" className={popoverButton} onClick={() => cancelEdit(id)}>
            {H.cancel}
          </button>
        </div>
        {editing.error && (
          <p id={errorId} role="alert" className="text-xs break-words text-danger-text">
            {editing.error}
          </p>
        )}
      </div>
    );

  const startEdit = (id: number, name: string) => {
    setEditing({ id, name, error: null });
    setFocusNext("[data-name-field]");
  };

  const full = favorites.length >= MAX_FAVORITES;
  const entryRow = (entry: SavedMongoQuery) => {
    // Hidden and bidi characters drawn as escapes: what is read is what runs (the raw query
    // is what is recalled).
    const summary = visibleName(querySummary(entry.query));
    const name = entry.favoriteName;
    const shownName = name === null ? null : visibleName(name);
    return (
      <li key={entry.id} data-entry={entry.id} className="flex flex-col">
        <div className="flex items-center gap-0.5">
          <button
            type="button"
            className={itemButton}
            data-recall=""
            {...tip(H.recallHint)}
            onClick={() => recall(entry)}
          >
            {shownName !== null && (
              <span className="w-full truncate" {...tipIfCut(shownName)}>
                {shownName}
              </span>
            )}
            <span className={`w-full truncate font-mono ${name !== null ? "text-xs" : ""}`} {...tipIfCut(summary)}>
              {summary}
            </span>
          </button>
          {name === null ? (
            <button
              type="button"
              className={iconButton}
              aria-label={H.saveFavorite}
              {...tip(full ? H.favoritesFull : H.saveFavorite)}
              {...softDisabled(full, () => startEdit(entry.id, ""))}
            >
              <Star {...ICON} />
            </button>
          ) : (
            <>
              <button
                type="button"
                className={iconButton}
                aria-label={H.rename}
                {...tip(H.rename)}
                onClick={() => startEdit(entry.id, name)}
              >
                <Pencil {...ICON} />
              </button>
              <button
                type="button"
                className={iconButton}
                aria-label={H.unfavorite}
                {...tip(H.unfavorite)}
                onClick={() => void unfavorite(entry.id)}
              >
                <StarOff {...ICON} />
              </button>
            </>
          )}
        </div>
        {nameEditor(entry.id)}
      </li>
    );
  };

  const section = (title: string, list: SavedMongoQuery[], empty: string | null) => {
    if (list.length === 0 && empty === null) return null;
    const headingId = `${labelId}-${title}`;
    return (
      <section aria-labelledby={headingId} className="flex flex-col gap-0.5">
        <h3 id={headingId} className="px-1.5 text-xs font-semibold text-text-2">
          {title}
        </h3>
        {list.length === 0 ? (
          <p className="px-1.5 text-text-2">{empty}</p>
        ) : (
          <ul className="flex max-h-60 flex-col overflow-y-auto">{list.map(entryRow)}</ul>
        )}
      </section>
    );
  };

  return (
    <div ref={ref} role="dialog" aria-label={H.label} tabIndex={-1} className={box}>
      {entries === null && !loadError && <p className="px-1.5 text-text-2">{H.loading}</p>}
      {loadError && (
        <div role="alert" className="px-1.5 text-danger-text">
          <p className="font-semibold">{H.loadFailed}</p>
          <p className="break-words">{loadError}</p>
        </div>
      )}
      {entries !== null && entries.length === 0 && <p className="px-1.5 text-text-2">{H.empty}</p>}
      {entries !== null && entries.length > 0 && (
        <>
          {section(H.recent, recent, H.noRecent)}
          {section(H.favorites, favorites, null)}
        </>
      )}
      {actionError && (
        <p role="alert" className="px-1.5 text-xs break-words text-danger-text">
          {actionError}
        </p>
      )}
      {entries !== null &&
        (confirmClear ? (
          <div className="flex flex-col gap-1.5 border-t border-sep px-1.5 pt-2">
            <p>{H.clearQuestion}</p>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                className={popoverButton}
                data-clear-cancel=""
                onClick={() => {
                  setConfirmClear(false);
                  setFocusNext("[data-clear]");
                }}
              >
                {H.cancel}
              </button>
              <button type="button" className={dangerButton} onClick={() => void clear()}>
                {H.clearConfirm}
              </button>
            </div>
          </div>
        ) : (
          <div className="flex justify-end border-t border-sep pt-2">
            <button
              type="button"
              className={clearButton}
              data-clear=""
              {...tip(H.clearHint)}
              {...softDisabled(recent.length === 0, () => {
                setConfirmClear(true);
                setFocusNext("[data-clear-cancel]");
              })}
            >
              {H.clear}
            </button>
          </div>
        ))}
    </div>
  );
}
