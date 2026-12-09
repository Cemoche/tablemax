import { hiddenParts } from "../../lib/hiddenChars";
import { strings } from "../../lib/strings";

/** Hidden characters drawn as marked spans in one text; the ones after are escaped in plain text. */
export const MAX_MARKED_CHARS = 200;

/**
 * A SQL statement (or any text shown to be approved) as text nodes: every character as it
 * is, spaces and line breaks included, except the hidden and reordering ones, each drawn as
 * a marked escape (a dashed box in bold, named "hidden character U+…" for a screen reader),
 * so that an escape is never mistaken for the same characters typed in the SQL. Display
 * only: what runs, and what Copy copies, is the statement itself.
 */
export function InertSql({ sql }: { sql: string }) {
  let marked = 0;
  return (
    <>
      {hiddenParts(sql).map((part, i) =>
        typeof part === "string" ? (
          part
        ) : marked++ < MAX_MARKED_CHARS ? (
          <span
            key={i}
            role="img"
            aria-label={strings.safety.hiddenChar(part.codePoint)}
            data-hidden-char={part.codePoint}
            className="rounded-sm border border-dashed border-border bg-surface-2 px-0.5 font-semibold"
          >
            {part.escape}
          </span>
        ) : (
          part.escape
        ),
      )}
    </>
  );
}
