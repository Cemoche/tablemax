// The backend's notes on a structure commit (`DdlNote`), in words. The changes panel and the
// commit confirmation both show them: a note is part of what the user approves.
import { strings } from "../../lib/strings";
import type { DdlNote, StructurePreview } from "../../lib/types";
import { shownName } from "./shownText";

/** Names listed by an "indexes affected" or "constraints affected" note; the rest is counted. */
export const MAX_NOTE_NAMES = 20;

const c = strings.structureEdit.changes;
const t = strings.tableActions.notes;

/** The names of a note, shown, the first `MAX_NOTE_NAMES` listed and the rest counted. */
function listedNames(names: unknown): string {
  const all = Array.isArray(names) ? names.filter((n): n is string => typeof n === "string") : [];
  const listed = all.slice(0, MAX_NOTE_NAMES).map((n) => shownName(n));
  if (all.length > listed.length) listed.push(c.notes.moreNames(all.length - listed.length));
  return listed.join(c.notes.nameSeparator);
}

/** A note in words. A kind this version does not know is said as such, never left out. */
export function noteText(note: DdlNote): string {
  switch (note.kind) {
    case "tableRebuild":
      return c.notes.tableRebuild;
    case "nonTransactional":
      return c.notes.nonTransactional;
    case "notStrictSqlMode":
      return c.notes.notStrictSqlMode;
    case "indexesAffected":
      return c.notes.indexesAffected(listedNames(note.names));
    case "valuesConverted":
      return c.notes.valuesConverted(listedNames(note.columns));
    case "constraintsAffected":
      return c.notes.constraintsAffected(listedNames(note.names));
    case "sequenceTypeKept":
      return c.notes.sequenceTypeKept(
        shownName(String(note.column)),
        shownName(String(note.sequence)),
        shownName(String(note.typeName)),
      );
    case "constraintDropped":
      return c.notes.constraintDropped(
        shownName(String(note.index)),
        shownName(String(note.constraint)),
        note.exclusion === true,
        typeof note.partitions === "number" ? note.partitions : 0,
      );
    case "childrenAffected": {
      const listed = Array.isArray(note.tables) ? note.tables.filter((n): n is string => typeof n === "string") : [];
      const count = typeof note.count === "number" && note.count >= listed.length ? note.count : listed.length;
      const shown = listed.slice(0, MAX_NOTE_NAMES).map((n) => shownName(n));
      if (count > shown.length) shown.push(c.notes.moreNames(count - shown.length));
      return c.notes.childrenAffected(shown.join(c.notes.nameSeparator), count);
    }
    case "tableLocked":
      return c.notes.tableLocked(String(note.waits));
    case "tableRewrite":
      return c.notes.tableRewrite(String(note.reason), listedNames(note.names));
    // Table actions (Task 11 / Task 16). `cascade` alone does not say which action: the dialog
    // words it with `tableActionNoteText`; here it reads as the drop's, the wider one.
    case "cascade":
      return t.cascadeDrop;
    case "autoIncrementReset":
      return t.autoIncrementReset;
    case "deleteTriggersSkipped":
      return t.deleteTriggersSkipped;
    case "deleteTriggersFire":
      return t.deleteTriggersFire;
    case "referencedBy":
      return t.referencedBy(listedNames(note.tables));
    case "viewsBroken":
      return t.viewsBroken(listedNames(note.names));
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

/** A note of a truncate or drop preview in words: `cascade` says what it does for that action. */
export function tableActionNoteText(note: DdlNote, action: "truncate" | "drop"): string {
  if (note.kind === "cascade") return action === "truncate" ? t.cascadeTruncate : t.cascadeDrop;
  return noteText(note);
}
