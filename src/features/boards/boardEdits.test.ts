import { afterEach, expect, test, vi } from "vitest";
import shared from "../../lib/board-limits.json";
import { strings } from "../../lib/strings";
import type { Board, Widget, WidgetKind } from "../../lib/types";
import { testBoard, testWidget } from "../../test/boards";
import {
  DEFAULT_SIZE,
  addWidget,
  canAddWidget,
  copyTitleOf,
  duplicateWidget,
  hasWidget,
  newWidget,
  removeWidget,
  replaceWidget,
} from "./boardEdits";

const E = strings.boards.edit;
const at = (id: string, x: number, y: number, w = 3, h = 2, over: Partial<Widget> = {}): Widget =>
  testWidget(id, { layout: { x, y, w, h }, ...over });
const board = (...widgets: Widget[]): Board => testBoard("b1", "Sales", { widgets });
const layouts = (b: Board) => Object.fromEntries(b.widgets.map((w) => [w.id, w.layout]));
/** Ids handed out in order, as `crypto.randomUUID` would (but predictable). */
const ids = (...list: string[]) => {
  const queue = [...list];
  return () => queue.shift() ?? "spare";
};
const chars = (s: string) => [...s].length;

/**
 * The backend's rules for a board's layout and titles (`boards.rs`, `validate`), with the
 * numbers of the shared file: what every edit must leave behind. `[]`: valid.
 */
function problems(b: Board): string[] {
  const out: string[] = [];
  if (b.widgets.length > shared.maxWidgets) out.push(`more than ${shared.maxWidgets} widgets`);
  const seen = new Set<string>();
  for (const w of b.widgets) {
    const { x, y, w: width, h } = w.layout;
    const name = `${w.id} ${JSON.stringify(w.layout)}`;
    if (seen.has(w.id)) out.push(`${w.id}: id repeated`);
    seen.add(w.id);
    if (w.id === "") out.push("empty id");
    if (![x, y, width, h].every(Number.isInteger)) out.push(`${name}: not whole cells`);
    if (width < shared.minW || width > shared.gridColumns) out.push(`${name}: width`);
    if (h < shared.minH || h > shared.maxH) out.push(`${name}: height`);
    if (x < 0 || x + width > shared.gridColumns) out.push(`${name}: past the right edge`);
    if (y < 0 || y > shared.maxY) out.push(`${name}: past the last row`);
    if (w.title.trim() === "") out.push(`${w.id}: empty title`);
    if (chars(w.title) > shared.maxNameChars) out.push(`${w.id}: title over ${shared.maxNameChars}`);
    if (/\p{Cc}/u.test(w.title)) out.push(`${w.id}: control character in the title`);
  }
  for (let i = 0; i < b.widgets.length; i++)
    for (let j = i + 1; j < b.widgets.length; j++) {
      const a = b.widgets[i].layout;
      const c = b.widgets[j].layout;
      if (a.x < c.x + c.w && c.x < a.x + a.w && a.y < c.y + c.h && c.y < a.y + a.h)
        out.push(`${b.widgets[i].id} and ${b.widgets[j].id} overlap`);
    }
  return out;
}

/** No widget can float up: each rests on the top edge or on another one (the grid's rule). */
function holes(b: Board): string[] {
  const touches = (p: Widget["layout"], q: Widget["layout"]) =>
    p.x < q.x + q.w && q.x < p.x + p.w && p.y + p.h === q.y;
  return b.widgets
    .filter((w) => w.layout.y > 0 && !b.widgets.some((o) => o !== w && touches(o.layout, w.layout)))
    .map((w) => w.id);
}

afterEach(() => {
  vi.restoreAllMocks();
});

test("new_widget_takes_the_first_free_spot", () => {
  // Row 0 holds a (0–2) and b (6–8): a Value fits at column 3, a Table only below.
  const b = board(at("a", 0, 0), at("b", 6, 0));
  const value = newWidget(b, "value", ids("v"));
  expect(value.layout).toEqual({ x: 3, y: 0, w: 3, h: 2 });
  const table = newWidget(b, "table", ids("t"));
  expect(table.layout).toEqual({ x: 0, y: 2, w: 6, h: 4 });
  // A draft: no query yet, refresh Off, default options, a title of its own.
  expect(value).toEqual({
    id: "v",
    title: E.defaultTitle(1),
    kind: "value",
    sql: "",
    refreshSecs: null,
    layout: { x: 3, y: 0, w: 3, h: 2 },
    options: { labelColumn: null, valueColumns: [], xAxis: "column" },
  });
  // Nothing on the board changed: a new widget is a draft until it is added.
  expect(b.widgets.map((w) => w.id)).toEqual(["a", "b"]);
});

test("new_widget_ids_come_from_crypto_random_uuid_by_default", () => {
  const uuid = vi.spyOn(crypto, "randomUUID").mockReturnValue("00000000-0000-4000-8000-000000000001");
  expect(newWidget(board(), "line").id).toBe("00000000-0000-4000-8000-000000000001");
  expect(duplicateWidget(board(at("a", 0, 0)), "a").widgets[1].id).toBe("00000000-0000-4000-8000-000000000001");
  expect(uuid).toHaveBeenCalledTimes(2);
});

test("default_sizes_per_kind", () => {
  expect(DEFAULT_SIZE).toEqual({ value: { w: 3, h: 2 }, table: { w: 6, h: 4 }, bar: { w: 6, h: 4 }, line: { w: 6, h: 4 } });
  for (const kind of ["value", "table", "bar", "line"] as WidgetKind[]) {
    const { w, h } = newWidget(board(), kind, ids("x")).layout;
    expect({ w, h }).toEqual(DEFAULT_SIZE[kind]);
    expect(newWidget(board(), kind, ids("x")).kind).toBe(kind);
  }
});

test("a new widget's title is the first 'Widget n' no widget has, whoever named it", () => {
  expect(newWidget(board(), "value", ids("x")).title).toBe("Widget 1");
  // The user named two widgets "Widget 1" and " Widget 2 " (the backend trims a title).
  const named = board(at("a", 0, 0, 3, 2, { title: "Widget 1" }), at("b", 3, 0, 3, 2, { title: " Widget 2 " }), at("c", 6, 0));
  expect(newWidget(named, "value", ids("x")).title).toBe("Widget 3");
  // Gaps are taken first; another case is another title.
  const gap = board(at("a", 0, 0, 3, 2, { title: "Widget 2" }), at("b", 3, 0, 3, 2, { title: "widget 1" }));
  expect(newWidget(gap, "value", ids("x")).title).toBe("Widget 1");
  // Next to titles of 1,000 characters (a hand-edited store) it is still short and unique.
  const long = board(at("a", 0, 0, 3, 2, { title: "W".repeat(1000) }), at("b", 3, 0, 3, 2, { title: "Widget 1" }));
  expect(newWidget(long, "value", ids("x")).title).toBe("Widget 2");
});

test("add puts the widget where it asked when free, elsewhere when taken, and refuses at the cap", () => {
  const b = board(at("a", 0, 0), at("b", 3, 0));
  const free = addWidget(b, at("n", 6, 0));
  expect(layouts(free).n).toEqual({ x: 6, y: 0, w: 3, h: 2 });
  // Its spot was taken meanwhile (another tab added a widget there): the first free one.
  const taken = addWidget(b, at("n", 3, 0, 6, 4));
  expect(layouts(taken).n).toEqual({ x: 6, y: 0, w: 6, h: 4 });
  // Past the right edge, too big, at a fractional or absurd place: inside the grid.
  const odd = addWidget(b, testWidget("n", { layout: { x: 11.4, y: -3, w: 40, h: 99 } }));
  expect(problems(odd)).toEqual([]);
  // The widgets it did not move are the same objects (the frames are memoized on them).
  expect(free.widgets[0]).toBe(b.widgets[0]);
  expect(free.widgets[1]).toBe(b.widgets[1]);
  expect(b.widgets).toHaveLength(2);

  // At the cap: the board itself, unchanged.
  const full = board(...Array.from({ length: shared.maxWidgets }, (_, i) => at(`w${i}`, (i % 6) * 2, Math.floor(i / 6) * 2, 2, 2)));
  expect(canAddWidget(full)).toBe(false);
  expect(addWidget(full, at("n", 0, 0))).toBe(full);
  expect(canAddWidget(b)).toBe(true);
});

test("an add whose widget is already on the board (an earlier save landed late) replaces it: the newest text wins", () => {
  const b = board(at("a", 0, 0), at("n", 3, 0, 3, 2, { sql: "select d" }));
  const again = addWidget(b, at("n", 9, 9, 6, 4, { sql: "select d2" }));
  expect(again.widgets).toHaveLength(2);
  // Its text is the new one, its place the board's.
  expect(again.widgets[1]).toEqual(at("n", 3, 0, 3, 2, { sql: "select d2" }));
  expect(again.widgets[0]).toBe(b.widgets[0]);
  // At the cap too: nothing is added, the widget there is replaced.
  const full = board(...Array.from({ length: shared.maxWidgets }, (_, i) => at(`w${i}`, (i % 6) * 2, Math.floor(i / 6) * 2, 2, 2)));
  const replaced = addWidget(full, { ...full.widgets[7], title: "Orders" });
  expect(replaced.widgets).toHaveLength(shared.maxWidgets);
  expect(replaced.widgets[7].title).toBe("Orders");
});

test("replace keeps the widget's place and size, and changes nothing else", () => {
  const b = board(at("a", 0, 0), at("b", 3, 0, 6, 4));
  const edited = replaceWidget(b, { ...b.widgets[1], title: "Orders", sql: "select 2", kind: "bar", layout: { x: 0, y: 9, w: 2, h: 2 } });
  expect(edited.widgets[1]).toEqual({ ...b.widgets[1], title: "Orders", sql: "select 2", kind: "bar" });
  expect(edited.widgets[0]).toBe(b.widgets[0]);
  // Not on the board (deleted elsewhere): the board itself.
  expect(replaceWidget(b, at("gone", 0, 0))).toBe(b);
  expect(hasWidget(b, "gone")).toBe(false);
});

test("duplicate_goes_below_without_overlap", () => {
  // a (0,0 3×2) and b beside it; c under a. The copy of a goes right under a, c moves down.
  const b = board(at("a", 0, 0, 3, 2, { title: "Sales", sql: "select s", refreshSecs: 5 }), at("b", 3, 0), at("c", 0, 2));
  const copy = duplicateWidget(b, "a", ids("a2"));
  expect(copy.widgets.map((w) => w.id)).toEqual(["a", "b", "c", "a2"]);
  const made = copy.widgets[3];
  expect(made).toEqual({ ...b.widgets[0], id: "a2", title: "Sales copy", layout: { x: 0, y: 2, w: 3, h: 2 } });
  // Its options are its own (nothing shared with the source).
  expect(made.options).not.toBe(b.widgets[0].options);
  expect(layouts(copy).c).toEqual({ x: 0, y: 4, w: 3, h: 2 });
  expect(problems(copy)).toEqual([]);
  expect(holes(copy)).toEqual([]);
  // Untouched widgets keep their identity.
  expect(copy.widgets[0]).toBe(b.widgets[0]);
  expect(copy.widgets[1]).toBe(b.widgets[1]);
  // A copy of a copy, and another copy: unique titles.
  const again = duplicateWidget(copy, "a", ids("a3"));
  expect(again.widgets.map((w) => w.title)).toContain("Sales copy 2");
  // An id the board has is never reused: another one is asked for.
  expect(duplicateWidget(b, "a", ids("b", "c", "a9")).widgets.map((w) => w.id)).toEqual(["a", "b", "c", "a9"]);
  // Missing source, full board, no free id given: the board itself.
  expect(duplicateWidget(b, "gone", ids("x"))).toBe(b);
  expect(duplicateWidget(b, "a", () => "b")).toBe(b);
  const full = board(...Array.from({ length: shared.maxWidgets }, (_, i) => at(`w${i}`, (i % 6) * 2, Math.floor(i / 6) * 2, 2, 2)));
  expect(duplicateWidget(full, "w0", ids("x"))).toBe(full);
});

test("a duplicate's title fits the title limit: the base is cut, ' copy' is kept", () => {
  const max = shared.maxNameChars;
  const exact = "a".repeat(max);
  expect(copyTitleOf(exact, new Set())).toBe(`${"a".repeat(max - " copy".length)} copy`);
  expect(chars(copyTitleOf(exact, new Set()))).toBe(max);
  // Taken: " copy 2", the base cut one more character.
  const taken = new Set([`${"a".repeat(max - 5)} copy`]);
  expect(copyTitleOf(exact, taken)).toBe(`${"a".repeat(max - 7)} copy 2`);
  // Counted in code points (as the backend does), never cut inside a surrogate pair.
  const emoji = "😀".repeat(max);
  const cut = copyTitleOf(emoji, new Set());
  expect(chars(cut)).toBe(max);
  expect(cut.endsWith(" copy")).toBe(true);
  expect(cut).toBe(`${"😀".repeat(max - 5)} copy`);
  // 1,000 characters (a hand-edited store) and a title that ends in spaces once cut.
  expect(chars(copyTitleOf("x".repeat(1000), new Set()))).toBe(max);
  expect(copyTitleOf(`${"b".repeat(max - 6)}  rest`, new Set())).toBe(`${"b".repeat(max - 6)} copy`);
  // Nothing usable in the title: the frame's name for an untitled widget.
  expect(copyTitleOf("  ", new Set())).toBe(E.copyTitle(strings.boards.frame.untitled, 1));
  // A control character the backend would refuse is not copied.
  expect(copyTitleOf("Sa\u0007les", new Set())).toBe("Sales copy");
});

test("remove_compacts", () => {
  // a over b over c in one column, d beside: removing b floats c up, d stays.
  const b = board(at("a", 0, 0), at("b", 0, 2), at("c", 0, 4), at("d", 3, 0));
  const left = removeWidget(b, "b");
  expect(left.widgets.map((w) => w.id)).toEqual(["a", "c", "d"]);
  expect(layouts(left).c).toEqual({ x: 0, y: 2, w: 3, h: 2 });
  expect(left.widgets[0]).toBe(b.widgets[0]);
  expect(left.widgets[2]).toBe(b.widgets[3]);
  expect(holes(left)).toEqual([]);
  // A widget that is not there (deleted elsewhere): the board itself, nothing to save.
  expect(removeWidget(b, "gone")).toBe(b);
});

/** mulberry32: a small seeded generator, so a failure can be replayed from its seed. */
function seeded(seed: number) {
  let s = seed >>> 0;
  const next = () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const int = (n: number) => Math.floor(next() * n);
  const pick = <T,>(list: readonly T[]): T => list[int(list.length)];
  return { next, int, pick };
}

const KINDS: readonly WidgetKind[] = ["value", "table", "bar", "line"];
const TITLES = ["Widget 1", "Widget 2", "Sales", "Sales copy", "😀".repeat(120), "t".repeat(120), " pad "];

test("after any sequence of add, duplicate, remove and replace the board is one the backend accepts", () => {
  let capped = 0;
  for (let seed = 1; seed <= 40; seed++) {
    const rnd = seeded(seed);
    let made = 0;
    const makeId = () => `id${seed}-${++made}`;
    let b = board();
    const steps: string[] = [];
    for (let step = 0; step < 160; step++) {
      const present = b.widgets.map((w) => w.id);
      const roll = rnd.next();
      const before = b;
      if (roll < 0.4) {
        // Add: a fresh draft, sometimes moved or resized by hand to anywhere at all.
        const draft = { ...newWidget(b, rnd.pick(KINDS), makeId), title: rnd.pick(TITLES), sql: "select 1" };
        if (rnd.next() < 0.3) draft.layout = { x: rnd.int(16) - 2, y: rnd.int(30) - 2, w: rnd.int(16), h: rnd.int(16) };
        b = addWidget(b, draft);
        steps.push(`add ${draft.id} ${JSON.stringify(draft.layout)}`);
        if (before.widgets.length >= shared.maxWidgets) expect(b).toBe(before);
      } else if (roll < 0.65) {
        const id = rnd.next() < 0.9 && present.length ? rnd.pick(present) : "missing";
        b = duplicateWidget(b, id, makeId);
        steps.push(`duplicate ${id}`);
        if (id === "missing" || before.widgets.length >= shared.maxWidgets) expect(b).toBe(before);
      } else if (roll < 0.85) {
        const id = rnd.next() < 0.9 && present.length ? rnd.pick(present) : "missing";
        b = removeWidget(b, id);
        steps.push(`remove ${id}`);
        if (id === "missing") expect(b).toBe(before);
      } else {
        const id = rnd.next() < 0.9 && present.length ? rnd.pick(present) : "missing";
        const old = b.widgets.find((w) => w.id === id);
        // The editor hands back a widget whose layout is whatever it was given: ignored.
        const edited = { ...(old ?? testWidget(id)), title: rnd.pick(TITLES), layout: { x: 9, y: 9, w: 9, h: 9 } };
        b = replaceWidget(b, edited);
        steps.push(`replace ${id}`);
        if (old) expect(b.widgets.find((w) => w.id === id)?.layout).toEqual(old.layout);
        else expect(b).toBe(before);
      }
      const found = problems(b);
      if (found.length) throw new Error(`seed ${seed}, after ${steps.join(" · ")}: ${found.join("; ")}`);
      expect(b.widgets.length).toBeLessThanOrEqual(shared.maxWidgets);
      if (b.widgets.length === shared.maxWidgets) capped += 1;
    }
  }
  // The cap was reached: the refusals at the cap above were exercised.
  expect(capped).toBeGreaterThan(0);
});

test("edits leave a hand-edited board's widgets inside the grid and apart", () => {
  // Stored with gaps and one widget far down (valid for the backend): an add lands where
  // the user sees room, and nothing overlaps once saved.
  const sparse = board(at("a", 0, 5), at("b", 6, 40), at("c", 3, 900, 6, 4));
  for (const kind of KINDS) {
    const next = addWidget(sparse, newWidget(sparse, kind, ids("n")));
    expect(problems(next)).toEqual([]);
  }
  expect(problems(duplicateWidget(sparse, "c", ids("c2")))).toEqual([]);
  expect(problems(removeWidget(sparse, "a"))).toEqual([]);
});
