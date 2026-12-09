import { TriangleAlert } from "lucide-react";
import { type KeyboardEvent, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import type { ColumnDefault, DdlNote, ObjectRef } from "../../lib/types";
import { canRestoreTo } from "../../lib/useRestoreFocus";
import { useChrome, useOnRequest } from "../../stores/chrome";
import { refusedEntry, structureSignature, usePendingChanges } from "../../stores/pendingChanges";
import { focusActiveTab, guardFocusRestore } from "../workspace/focusActiveTab";
import { usePaneFocused } from "../workspace/paneContext";
import { EMPTY_DRAFT, type StructureEntry, draftEntries } from "./draft";
import { inertSql, shownMessage, shownName } from "./shownText";

interface Props {
  workspaceId: string;
  tabId: string;
  object: ObjectRef;
}

/** Delay between the last change and the request for the commit's SQL (as for row changes). */
export const STRUCTURE_PREVIEW_DELAY_MS = 200;
/** Index names listed by an "indexes affected" note; the rest is counted. */
export const MAX_NOTE_NAMES = 20;

const c = strings.structureEdit.changes;

const btn =
  "shrink-0 rounded-sm border border-border px-2 py-0.5 hover:bg-surface-2 outline-none focus-visible:focus-ring-inset disabled:opacity-40 disabled:hover:bg-transparent aria-disabled:opacity-40 aria-disabled:hover:bg-transparent";

const BADGE: Record<StructureEntry["op"]["kind"], string> = {
  addColumn: "bg-pending-insert",
  addIndex: "bg-pending-insert",
  alterColumn: "bg-pending-edit",
  renameTable: "bg-pending-edit",
  dropColumn: "bg-pending-delete",
  dropIndex: "bg-pending-delete",
};

const defaultText = (d: ColumnDefault) =>
  d.t === "none" ? c.noDefault : d.t === "null" ? c.defaultNull : c.defaultTo(shownName(d.v));

/** What a change targets and what it sets, in words (every name cut and inert). */
function describe(entry: StructureEntry, object: ObjectRef): { target: string; details: string[] } {
  const op = entry.op;
  switch (op.kind) {
    case "addColumn": {
      const col = op.column;
      return {
        target: shownName(col.name),
        details: [
          c.typeTo(shownName(col.typeName)),
          col.nullable ? c.nullable : c.notNull,
          ...(col.default.t === "none" ? [] : [defaultText(col.default)]),
        ],
      };
    }
    case "alterColumn": {
      const p = op.patch;
      return {
        target: shownName(op.name),
        details: [
          ...(p.name !== undefined ? [c.renamedTo(shownName(p.name))] : []),
          ...(p.typeName !== undefined ? [c.typeTo(shownName(p.typeName))] : []),
          ...(p.nullable !== undefined ? [p.nullable ? c.nullable : c.notNull] : []),
          ...(p.default !== undefined ? [defaultText(p.default)] : []),
          ...(p.comment !== undefined ? [p.comment === "" ? c.commentCleared : c.commentSet] : []),
        ],
      };
    }
    case "dropColumn":
    case "dropIndex":
      return { target: shownName(op.name), details: [] };
    case "addIndex":
      return {
        target: shownName(op.index.name),
        details: [
          c.indexOn(op.index.columns.slice(0, MAX_NOTE_NAMES).map((n) => shownName(n)).join(c.detailSeparator)),
          ...(op.index.unique ? [c.unique] : []),
        ],
      };
    case "renameTable":
      return { target: c.tableTo(shownName(object.name), shownName(op.name)), details: [] };
  }
}

/** A backend note in words; null for a kind this version does not know. */
function noteText(note: DdlNote): string | null {
  switch (note.kind) {
    case "tableRebuild":
      return c.notes.tableRebuild;
    case "nonTransactional":
      return c.notes.nonTransactional;
    case "notStrictSqlMode":
      return c.notes.notStrictSqlMode;
    case "indexesAffected": {
      const names = Array.isArray(note.names) ? note.names.filter((n) => typeof n === "string") : [];
      const listed = names.slice(0, MAX_NOTE_NAMES).map((n) => shownName(n));
      if (names.length > listed.length) listed.push(c.notes.moreNames(names.length - listed.length));
      return c.notes.indexesAffected(listed.join(c.notes.nameSeparator));
    }
    default:
      return null;
  }
}

/** A preview that failed for the changes of `signature`: on one change, or as a whole. */
interface PreviewFailure {
  signature: string;
  refused: { id: string; reason: string } | null;
  error: string | null;
}

/** The statements as one text to paste: each ends with a semicolon. */
const copyText = (statements: string[]) =>
  statements.map((sql) => (/;\s*$/.test(sql) ? sql : `${sql};`)).join("\n");

/**
 * The bottom panel of a table tab while structure changes are pending (in every view): one
 * line per change with its Undo, then the SQL of the whole commit as the backend plans it on
 * the table read now, and the backend's notes. Nothing while the draft is empty.
 *
 * The SQL is never written here: it is the text `structure_preview` returned, asked
 * STRUCTURE_PREVIEW_DELAY_MS after the last change and kept in the store as the tab's review
 * (`reviewStructure`), which is what a commit sends back. Until the plan of the changes as
 * they are now is on screen, Commit is off. Always open: what will run stays readable.
 */
export function StructureChangesPanel({ workspaceId, tabId, object }: Props) {
  const tab = usePendingChanges((st) => st.tabs[tabId]);
  const draft = tab?.structure ?? EMPTY_DRAFT;
  const entries = useMemo(() => draftEntries(draft), [draft]);
  const signature = useMemo(() => structureSignature(entries), [entries]);
  // A commit runs or waits for its confirmation: nothing can be undone, nothing is planned.
  const busy = usePendingChanges(
    (st) => (st.committing[tabId] ?? false) || st.confirming[tabId] !== undefined,
  );
  const locked = usePendingChanges((st) => st.awaitingReload[tabId] ?? false) || busy;
  // The plan of the draft as it is now, or null: never the SQL of an older draft.
  const review = usePendingChanges((st) => st.structureReview(tabId, workspaceId));
  const reviewed = review !== null;
  const [failure, setFailure] = useState<PreviewFailure | null>(null);
  const [retry, setRetry] = useState(0);
  const seq = useRef(0);
  const { schema, name } = object;
  useEffect(() => {
    const mine = ++seq.current;
    if (entries.length === 0 || reviewed || busy) return;
    const timer = setTimeout(() => {
      const target = { schema, name };
      // Through a promise chain: whatever the call does, the failure is shown, not thrown.
      Promise.resolve()
        .then(() => ipc.structurePreview(workspaceId, target, entries.map((e) => e.op)))
        .then(
        (preview) => {
          if (mine !== seq.current) return;
          const kept = usePendingChanges.getState().reviewStructure(tabId, workspaceId, target, entries, preview);
          setFailure(kept ? null : { signature, refused: null, error: strings.unknownError });
        },
        (e) => {
          if (mine !== seq.current) return;
          const err = toAppError(e);
          const refused = refusedEntry(entries, err);
          setFailure(
            refused
              ? { signature, refused: { id: refused.entry.id, reason: refused.reason }, error: null }
              : { signature, refused: null, error: err.message },
          );
        },
      );
    }, STRUCTURE_PREVIEW_DELAY_MS);
    return () => {
      clearTimeout(timer);
      // Unmounted, or a newer request supersedes this one.
      if (seq.current === mine) seq.current++;
    };
    // `entries` follows `signature`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [workspaceId, tabId, schema, name, signature, reviewed, busy, retry]);
  // Only a failure of the changes as they are now is shown.
  const failed = failure && failure.signature === signature && !reviewed ? failure : null;

  const [copyState, setCopyState] = useState<"idle" | "copied" | "failed">("idle");
  const [copiedFor, setCopiedFor] = useState(review);
  if (copiedFor !== review) {
    setCopiedFor(review);
    setCopyState("idle");
  }
  const copy = async () => {
    if (!review) return;
    try {
      await navigator.clipboard.writeText(copyText(review.statements));
      setCopyState("copied");
    } catch {
      setCopyState("failed");
    }
  };

  // ---- Focus. The panel takes it on a Preview request (in the focused pane only), keeps it
  // on a neighbour when the change under it is undone, and gives it back when it empties.
  const paneFocused = usePaneFocused();
  const section = useRef<HTMLElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  /** What had the focus before it came into the panel. */
  const opener = useRef<Element | null>(null);
  /** The focus was last seen in the panel, on the change of this index (-1: elsewhere in it). */
  const inside = useRef<{ index: number } | null>(null);
  useEffect(() => {
    const onFocusIn = (e: FocusEvent) => {
      const root = section.current;
      const at = e.target instanceof Element ? e.target : null;
      if (!root || !at || !root.contains(at)) {
        inside.current = null;
        return;
      }
      if (!inside.current && e.relatedTarget instanceof Element && !root.contains(e.relatedTarget)) {
        opener.current = e.relatedTarget;
      }
      const line = at.closest("[data-change-index]");
      inside.current = { index: line ? Number(line.getAttribute("data-change-index")) : -1 };
    };
    document.addEventListener("focusin", onFocusIn);
    return () => document.removeEventListener("focusin", onFocusIn);
  }, []);
  const ids = entries.map((e) => e.id).join("\n");
  useLayoutEffect(() => {
    const was = inside.current;
    const now = document.activeElement;
    // Only a focus that fell to the page with the line (or the panel) it was on.
    if (!was || (now && now !== document.body)) return;
    if (entries.length > 0) {
      const lines = section.current?.querySelectorAll<HTMLElement>("[data-change-index] button");
      const next = lines && lines.length > 0 ? lines[Math.min(Math.max(was.index, 0), lines.length - 1)] : null;
      (next ?? heading.current)?.focus();
      return;
    }
    inside.current = null;
    const back = opener.current;
    opener.current = null;
    guardFocusRestore(() => {
      if (canRestoreTo(back)) back.focus();
    });
    const at = document.activeElement;
    if (!at || at === document.body) focusActiveTab();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ids]);
  // The toolbar's Preview (Mod+Shift+P): show the panel and, in the focused pane, focus it.
  useOnRequest(
    useChrome((st) => st.previews[tabId] ?? 0),
    () => {
      if (entries.length === 0) return;
      section.current?.scrollIntoView({ block: "nearest" });
      if (!paneFocused) return;
      const at = document.activeElement;
      if (at && !section.current?.contains(at)) opener.current = at;
      heading.current?.focus();
    },
  );
  /** Escape in the panel gives the focus back to where it came from. */
  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.key !== "Escape" || e.defaultPrevented || e.repeat) return;
    e.stopPropagation();
    const back = opener.current;
    guardFocusRestore(() => {
      if (canRestoreTo(back) && !section.current?.contains(back)) back.focus();
      else focusActiveTab();
    });
  };

  const titleId = useId();
  if (entries.length === 0) return null;
  const errors = tab?.errors ?? {};
  const notStrict = review?.notes.some((n) => n.kind === "notStrictSqlMode") ?? false;
  const notes = (review?.notes ?? []).map(noteText).filter((t): t is string => t !== null);

  return (
    <section
      ref={section}
      aria-labelledby={titleId}
      onKeyDown={onKeyDown}
      className="flex max-h-[40%] min-h-0 shrink-0 flex-col overflow-auto border-t border-border bg-surface text-sm"
    >
      <h3
        ref={heading}
        id={titleId}
        tabIndex={-1}
        className="px-3 py-1 font-semibold outline-none focus-visible:focus-ring-inset"
      >
        {c.title(entries.length)}
      </h3>
      {tab?.outcomeUnknown ? (
        // Unknown is neither failed nor done: say so, and what to do. The error's own text
        // is left out: a driver's wording ("write failed") would say more than is known.
        <p role="alert" className="break-words border-t border-border px-3 py-1 text-warning">
          {c.outcomeUnknown}
        </p>
      ) : tab?.refusal ? (
        <p role="status" className="break-words border-t border-border px-3 py-1 text-warning">
          {tab.refusal}
        </p>
      ) : tab?.error ? (
        <div role="alert" className="border-t border-border px-3 py-1 text-danger-text">
          <p className="break-words">{strings.grid.commitFailed(shownMessage(tab.error))}</p>
          <p className="text-muted">{c.nothingApplied}</p>
        </div>
      ) : null}
      <ol aria-label={c.listLabel}>
        {entries.map((entry, i) => {
          const { target, details } = describe(entry, object);
          const kind = entry.op.kind;
          const label = c.badge[kind];
          const danger =
            kind === "dropColumn"
              ? c.dropsData
              : kind === "alterColumn" && entry.op.patch.typeName !== undefined && notStrict
                ? c.mayLoseData
                : null;
          const reasons = [errors[entry.id], failed?.refused?.id === entry.id ? failed.refused.reason : undefined].filter(
            (r, at, all): r is string => r !== undefined && all.indexOf(r) === at,
          );
          return (
            <li key={entry.id} data-change-index={i} className="border-t border-border px-3 py-1">
              <div className="flex min-w-0 items-center gap-2">
                <span className={`shrink-0 rounded-sm px-1 font-mono text-xs font-semibold ${BADGE[kind]}`}>{label}</span>
                <span className="min-w-0 truncate">{target}</span>
                {details.length > 0 && (
                  <span className="min-w-0 truncate text-muted">{details.join(c.detailSeparator)}</span>
                )}
                <button
                  type="button"
                  className={`${btn} ml-auto`}
                  aria-label={c.undoLabel(label, target)}
                  disabled={locked}
                  onClick={() => usePendingChanges.getState().revertChange(tabId, entry.id)}
                >
                  {c.undo}
                </button>
              </div>
              {danger && (
                <p data-destructive className="flex items-start gap-1 text-warning">
                  <TriangleAlert aria-hidden size={14} className="mt-0.5 shrink-0" />
                  <span className="break-words">{danger}</span>
                </p>
              )}
              {reasons.map((reason) => (
                <p key={reason} data-refused className="flex items-start gap-1 text-danger-text">
                  <TriangleAlert aria-hidden size={14} className="mt-0.5 shrink-0" />
                  <span className="break-words">{c.refused(shownMessage(reason))}</span>
                </p>
              ))}
            </li>
          );
        })}
      </ol>
      <div className="border-t border-border px-3 py-1">
        <div className="flex items-center gap-2">
          <h4 className="font-semibold">
            {c.sqlTitle}
          </h4>
          <button type="button" className={btn} {...softDisabled(!review, () => void copy())}>
            {c.copy}
          </button>
          {/* One short sentence per plan that arrives; nothing while typing. */}
          <span role="status" className="min-w-0 truncate text-muted">
            {copyState === "copied"
              ? c.copied
              : copyState === "failed"
                ? c.copyFailed
                : review
                  ? c.sqlReady(review.statements.length)
                  : ""}
          </span>
        </div>
        {review ? (
          <>
            <ol aria-label={c.sqlLabel} className="flex flex-col gap-1 py-1">
              {review.statements.map((sql, i) => (
                <li key={i} aria-label={c.statementLabel(i + 1)}>
                  <pre className="whitespace-pre-wrap break-all rounded-sm bg-bg px-2 py-1 font-mono text-xs">
                    {inertSql(sql)}
                  </pre>
                </li>
              ))}
            </ol>
            {review.transactional && <p className="text-muted">{c.allOrNothing}</p>}
            {notes.length > 0 && (
              <ul aria-label={c.notesLabel} className="flex flex-col gap-0.5 py-1">
                {notes.map((text, i) => (
                  <li key={i} className="flex items-start gap-1">
                    <TriangleAlert aria-hidden size={14} className="mt-0.5 shrink-0 text-warning" />
                    <span className="break-words">{text}</span>
                  </li>
                ))}
              </ul>
            )}
          </>
        ) : failed?.error ? (
          <div role="alert" className="flex items-start gap-2 py-1 text-danger-text">
            <p className="min-w-0 break-words">{c.previewFailed(shownMessage(failed.error))}</p>
            <button type="button" className={btn} onClick={() => setRetry((n) => n + 1)}>
              {c.retry}
            </button>
          </div>
        ) : failed?.refused ? null : (
          <p className="py-1 text-muted">{c.sqlPending}</p>
        )}
      </div>
    </section>
  );
}
