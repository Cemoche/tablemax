// The backend's notes on a structure commit (`DdlNote`), in words. The changes panel and the
// commit confirmation both show them: a note is part of what the user approves.
import { strings } from "../../lib/strings";
import type { DdlNote, StructurePreview } from "../../lib/types";
import { shownName } from "./shownText";

/** Index names listed by an "indexes affected" note; the rest is counted. */
export const MAX_NOTE_NAMES = 20;

const c = strings.structureEdit.changes;

/** A note in words. A kind this version does not know is said as such, never left out. */
export function noteText(note: DdlNote): string {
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
      return c.notes.unknown(shownName(String((note as { kind: unknown }).kind)));
  }
}

/**
 * Everything a plan says besides its statements, in the order shown: whether it is all or
 * nothing, then each note.
 */
export function planRemarks(preview: StructurePreview): string[] {
  return [...(preview.transactional ? [c.allOrNothing] : []), ...preview.notes.map(noteText)];
}
