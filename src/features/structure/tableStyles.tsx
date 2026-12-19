/** The read-only tables of the Structure and Index views. */
export const th = "border-b border-border px-2 py-1 text-left font-medium text-muted";
export const td = "border-b border-border px-2 py-1 align-top";
export const badge = "rounded-sm border border-border bg-surface-2 px-1 text-xs text-muted";

/**
 * Pending structure changes, on the grid's change fills (spec §3: changed cell, added line,
 * dropped line). Only `--text` (or a dropped line's `--deleted-text`, struck through on its
 * values) is drawn on them: the pairs `tokens.test.ts` checks. Never the only cue: each
 * line also says New / Changed / Dropped in words, and a changed cell shows an icon.
 */
export const pendingEdit = "bg-pending-edit text-fg";
export const pendingInsert = "bg-pending-insert text-fg";
export const pendingDelete = "bg-pending-delete text-deleted-text";

export function Empty({ text }: { text: string }) {
  return <p className="p-3 text-muted">{text}</p>;
}
