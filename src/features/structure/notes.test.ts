import { describe, expect, it } from "vitest";
import fixture from "../../../src-tauri/tests/fixtures/structure/ddl-notes.json";
import { strings } from "../../lib/strings";
import type { DdlNote } from "../../lib/types";
import { noteText } from "./notes";

const c = strings.structureEdit.changes;

// One note of every kind the backend sends (`DdlNote`), shared with the Rust test
// `ddl::tests::every_note_kind_is_in_the_shared_fixture` (#560 gate 7).
const notes = fixture as DdlNote[];

describe("noteText", () => {
  it("covers every backend note kind", () => {
    expect(notes.length).toBe(17);
    expect(new Set(notes.map((n) => n.kind)).size).toBe(notes.length);
  });

  it.each(notes.map((n) => [n.kind, n] as const))("has its own words for %s", (kind, note) => {
    const text = noteText(note);
    expect(text).not.toBe(c.notes.unknown(kind));
    expect(text.trim().length).toBeGreaterThan(0);
  });

  it("names what a table-action note lists", () => {
    expect(noteText({ kind: "referencedBy", tables: ["child", "other"] })).toContain("child, other");
    expect(noteText({ kind: "viewsBroken", names: ["v1"] })).toContain("v1");
  });

  it("names the children a column change reaches and counts the rest", () => {
    const text = noteText({ kind: "childrenAffected", tables: ["public.c1", "public.c2"], count: 5 });
    expect(text).toContain("all 5 tables that inherit");
    expect(text).toContain("public.c1, public.c2");
    expect(text).toContain(c.notes.moreNames(3));
  });
});
