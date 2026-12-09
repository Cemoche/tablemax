import { beforeEach, expect, test, vi } from "vitest";
import { isPlainLabel, MAX_LABEL_CHARS, safeLabel } from "./draw";
import { createMeasure } from "./measureText";
import { nodeSize } from "./model";
import { recordingContext } from "./recordingContext";
import type { DiagramNode } from "./types";

// The real `safeLabel`, watched: the slow path (a regex per character) must be the rare one.
vi.mock("./draw", async (importOriginal) => {
  const m = await importOriginal<typeof import("./draw")>();
  return { ...m, safeLabel: vi.fn(m.safeLabel) };
});

const FONTS = { name: "600 13px system-ui", row: "12px system-ui" };

beforeEach(() => {
  vi.mocked(safeLabel).mockClear();
});
const MIB = 1024 * 1024;

test("a_megabyte_long_name_costs_a_bounded_number_of_measures", () => {
  const ctx = recordingContext();
  const measure = createMeasure(ctx);
  const huge = "n".repeat(MIB);
  const w = measure(huge, FONTS.name);
  // One measure, of what the drawing shows of the name: never the name itself.
  expect(ctx.recording.measured()).toHaveLength(1);
  const [text] = ctx.recording.measured();
  expect(Array.from(text).length).toBeLessThanOrEqual(MAX_LABEL_CHARS + 1);
  expect(text).toBe(safeLabel(huge));
  expect(w).toBe(text.length * 7);
  // Measured once: the next frame, the next table, the same name cost nothing.
  measure(huge, FONTS.name);
  measure("n".repeat(MIB), FONTS.name);
  expect(ctx.recording.measured()).toHaveLength(1);

  // A table whose name, columns and types are each a megabyte long: one measure per text
  // `nodeSize` asks for (its header and each row), each bounded.
  ctx.recording.clear();
  const node: DiagramNode = {
    id: huge,
    kind: "table",
    schema: "public",
    name: huge,
    rows: Array.from({ length: 40 }, (_, i) => ({
      name: `${i}${"c".repeat(MIB)}`,
      type: "t".repeat(MIB),
      pk: i === 0,
      fk: i === 1,
      nullable: true,
    })),
    moreRows: 0,
  };
  const size = nodeSize(node, measure, FONTS);
  expect(size.w).toBeGreaterThan(0);
  const measured = ctx.recording.measured();
  // The header is the name already measured in that font.
  expect(measured.length).toBeLessThanOrEqual(40);
  for (const m of measured) expect(Array.from(m).length).toBeLessThanOrEqual(MAX_LABEL_CHARS + 1);
});

test("names_are_measured_as_they_are_drawn", () => {
  const ctx = recordingContext();
  const measure = createMeasure(ctx);
  // A right-to-left override and a zero-width space are drawn (and measured) as U+FFFD.
  measure("ab‮cd​", FONTS.row);
  expect(ctx.recording.measured()).toEqual([safeLabel("ab‮cd​")]);
  expect(ctx.recording.measured()[0]).not.toContain("‮");
  // The context's font follows the font asked, and is set only when it changes.
  expect(ctx.font).toBe(FONTS.row);
  measure("other", FONTS.row);
  measure("third", FONTS.name);
  expect(ctx.font).toBe(FONTS.name);
  expect(measure("", FONTS.name)).toBe(0);
});

test("estimate_without_a_canvas", () => {
  const measure = createMeasure(null);
  expect(measure("abcd", "600 13px system-ui")).toBeCloseTo(0.6 * 13 * 4);
  expect(measure("abcd", "12px system-ui")).toBeCloseTo(0.6 * 12 * 4);
  // A font without a size: 13 px.
  expect(measure("ab", "system-ui")).toBeCloseTo(0.6 * 13 * 2);
  // Bounded the same way: a megabyte is 129 characters wide at most.
  expect(measure("x".repeat(MIB), "10px a")).toBeLessThanOrEqual(0.6 * 10 * (MAX_LABEL_CHARS + 1));
});

test("a_context_that_answers_nonsense_counts_as_zero_width", () => {
  const measure = createMeasure({ font: "", measureText: () => ({ width: Number.NaN }) });
  expect(measure("abc", FONTS.row)).toBe(0);
});

test("plain_rows_never_take_the_slow_path", () => {
  const ctx = recordingContext();
  const measure = createMeasure(ctx);
  // The texts `nodeSize` asks for, as a schema has them: short, printable.
  for (let i = 0; i < 2000; i++) {
    measure(`table_${i}`, FONTS.name);
    measure(`col_${i}  character varying(255)  PK  FK`, FONTS.row);
    measure(`naïve_${i}  日本語  timestamp with time zone`, FONTS.row);
  }
  expect(safeLabel).not.toHaveBeenCalled();
  expect(ctx.recording.measured()).toHaveLength(6000);
  // Each measured once.
  measure("table_7", FONTS.name);
  expect(ctx.recording.measured()).toHaveLength(6000);
});

test("unsafe_or_long_names_are_still_cut_before_they_are_measured", () => {
  const ctx = recordingContext();
  const measure = createMeasure(ctx);
  const cases = [
    "evil\u202Ename",
    "zero\u200Bwidth",
    "tab\tin",
    "lone \uD800 surrogate",
    "x".repeat(MAX_LABEL_CHARS + 1),
    "y".repeat(1024 * 1024),
  ];
  for (const text of cases) {
    expect(isPlainLabel(text), JSON.stringify(text.slice(0, 20))).toBe(false);
    measure(text, FONTS.row);
  }
  expect(safeLabel).toHaveBeenCalledTimes(cases.length);
  // What was measured is what the drawing shows: cleaned, and cut to 128 code points.
  expect(ctx.recording.measured()).toEqual(cases.map((t) => safeLabel(t)));
  for (const m of ctx.recording.measured()) {
    expect(Array.from(m).length).toBeLessThanOrEqual(MAX_LABEL_CHARS + 1);
    expect(m).not.toMatch(/[\u202E\u200B\t\uD800]/);
  }
  // At the limit, a plain name is its own label.
  expect(isPlainLabel("z".repeat(MAX_LABEL_CHARS))).toBe(true);
});
