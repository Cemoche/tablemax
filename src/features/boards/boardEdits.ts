// The edits of a board's widgets (spec §4 "Widgets" and "Disposition", plan Task 12): a new
// widget, add, replace, duplicate, remove. Pure and total: whatever the board holds (a
// hand-edited store, titles of 1,000 characters, a board at the cap), each edit gives back
// a board whose layout the backend accepts (`boards.rs`, `validate`: inside the grid, no two
// widgets on one cell, `MAX_WIDGETS` at most) and whose ids are unique, or the board itself,
// untouched, when the edit cannot be made (the board is full, the widget is not there). The
// titles it makes ("Widget n", "<title> copy") are within `MAX_NAME_CHARS` and free of
// control characters; a title it is given (the editor's) is kept as it is. A widget an edit
// does not move keeps its object identity (the frames are memoized on it). Nothing here
// decides what a query may do: the backend does.
//
// The layout is the one the board shows (`compact`, as `BoardTab` draws it): a new widget
// takes the first room the user sees, and the board is saved as it is shown.
import { strings } from "../../lib/strings";
import type { Board, Widget, WidgetKind, WidgetLayout } from "../../lib/types";
import { type Rect, clamp, collides, compact, firstFree, place } from "./layout";
import { MAX_NAME_CHARS, MAX_WIDGETS } from "./limits";

const E = strings.boards.edit;

/** A new widget's size, by kind (spec §4 "Disposition"): Value 3 × 2, Table, Bar and Line 6 × 4. */
export const DEFAULT_SIZE: Readonly<Record<WidgetKind, { w: number; h: number }>> = {
  value: { w: 3, h: 2 },
  table: { w: 6, h: 4 },
  bar: { w: 6, h: 4 },
  line: { w: 6, h: 4 },
};

/** Can one more widget go on the board? */
export const canAddWidget = (board: Board): boolean => board.widgets.length < MAX_WIDGETS;

export const hasWidget = (board: Board, id: string): boolean => board.widgets.some((w) => w.id === id);

const randomId = (): string => crypto.randomUUID();

const rectOf = (w: Widget): Rect => ({ id: w.id, ...w.layout });

/** The board's widgets as shown: inside the grid (`clamp`), none on another, no hole (`compact`). */
const shownRects = (widgets: readonly Widget[]): Rect[] => compact(widgets.map((w) => clamp(rectOf(w))));

/** `widgets` with the places of `rects` (same order); a widget whose place did not change is kept as it is. */
function withPlaces(widgets: readonly Widget[], rects: readonly Rect[]): Widget[] {
  return widgets.map((w, i) => {
    const r = rects[i];
    const l = w.layout;
    if (r.x === l.x && r.y === l.y && r.w === l.w && r.h === l.h) return w;
    const layout: WidgetLayout = { x: r.x, y: r.y, w: r.w, h: r.h };
    return { ...w, layout };
  });
}

/** The titles the board's widgets show (the backend trims a title in what it says). */
const titlesOf = (board: Board): Set<string> => new Set(board.widgets.map((w) => w.title.trim()));

/** The first of `candidate(1)`, `candidate(2)`… that is not in `taken` (`candidate` gives a new text for each n). */
function freeTitle(taken: ReadonlySet<string>, candidate: (n: number) => string): string {
  for (let n = 1; ; n++) {
    const title = candidate(n);
    if (!taken.has(title)) return title;
  }
}

/** A control character (general category Cc): the backend refuses it in a title. */
const CONTROL = /\p{Cc}/gu;

/**
 * The title of a copy of a widget titled `title`: "<title> copy", "<title> copy 2"…, the
 * first one `taken` does not hold. At most `MAX_NAME_CHARS` code points (as the backend
 * counts): the title is cut, never " copy". Control characters are left out (the backend
 * would refuse them), and an empty title is the frame's "Untitled widget".
 */
export function copyTitleOf(title: string, taken: ReadonlySet<string>): string {
  const base = title.replace(CONTROL, "").trim() || strings.boards.frame.untitled;
  const points = [...base];
  return freeTitle(taken, (n) => {
    const room = Math.max(1, MAX_NAME_CHARS - [...E.copyTitle("", n)].length);
    return E.copyTitle(points.slice(0, room).join("").trimEnd(), n);
  });
}

/**
 * A new widget for `board`, not on it yet (the editor's draft): `kind`'s default size at
 * the first free place of the board as shown, the first "Widget n" title no widget has, no
 * query, refresh Off, default options. `makeId` gives its id (`crypto.randomUUID`).
 */
export function newWidget(board: Board, kind: WidgetKind, makeId: () => string = randomId): Widget {
  const { w, h } = DEFAULT_SIZE[kind];
  const { x, y } = firstFree(shownRects(board.widgets), w, h);
  return {
    id: makeId(),
    title: freeTitle(titlesOf(board), E.defaultTitle),
    kind,
    sql: "",
    refreshSecs: null,
    layout: { x, y, w, h },
    options: { labelColumn: null, valueColumns: [], xAxis: "column" },
  };
}

/**
 * `board` with `widget` added at the end: at its own place when that is free on the board
 * as shown, else at the first free place of its size. A widget with that id already there
 * (an earlier save of this add landed late) is replaced instead (`replaceWidget`): the
 * newest text wins, never dropped. The board itself when it is full (`MAX_WIDGETS`).
 */
export function addWidget(board: Board, widget: Widget): Board {
  if (hasWidget(board, widget.id)) return replaceWidget(board, widget);
  if (!canAddWidget(board)) return board;
  const rects = shownRects(board.widgets);
  let spot = clamp(rectOf(widget));
  if (rects.some((r) => collides(r, spot))) spot = { ...spot, ...firstFree(rects, spot.w, spot.h) };
  const all = compact([...rects, spot]);
  return { ...board, widgets: withPlaces([...board.widgets, widget], all) };
}

/**
 * `board` with the widget of `widget.id` replaced by `widget`, at the place and size it has
 * on the board (the editor's copy of the layout may be older). The board itself when no
 * widget has that id (deleted meanwhile).
 */
export function replaceWidget(board: Board, widget: Widget): Board {
  const at = board.widgets.findIndex((w) => w.id === widget.id);
  if (at < 0) return board;
  const widgets = [...board.widgets];
  widgets[at] = { ...widget, layout: board.widgets[at].layout };
  return { ...board, widgets };
}

/** Ids asked of `makeId` for a copy before giving up on one the board does not have. */
const ID_TRIES = 8;

/**
 * `board` with a copy of the widget `id` (a new id from `makeId`, "<title> copy", the same
 * query, rate and options) right below it, the widgets in the way pushed down (`place`).
 * An id the board already has is never reused: `makeId` is asked again (`ID_TRIES` times).
 * The board itself when the widget is not there, the board is full, or no free id came.
 */
export function duplicateWidget(board: Board, id: string, makeId: () => string = randomId): Board {
  const at = board.widgets.findIndex((w) => w.id === id);
  if (at < 0 || !canAddWidget(board)) return board;
  let copyId = makeId();
  for (let tries = 1; hasWidget(board, copyId); tries++) {
    if (tries >= ID_TRIES) return board;
    copyId = makeId();
  }
  const source = board.widgets[at];
  const rects = shownRects(board.widgets);
  const from = rects[at];
  const below = { x: from.x, y: from.y + from.h, w: from.w, h: from.h };
  const copy: Widget = {
    ...source,
    id: copyId,
    title: copyTitleOf(source.title, titlesOf(board)),
    layout: below,
    options: { ...source.options, valueColumns: [...source.options.valueColumns] },
  };
  const all = place([...rects, { id: copyId, ...below }], copyId, below);
  return { ...board, widgets: withPlaces([...board.widgets, copy], all) };
}

/** `board` without the widget `id`, the others moved up into the room (`compact`). The board itself when it is not there. */
export function removeWidget(board: Board, id: string): Board {
  if (!hasWidget(board, id)) return board;
  const rest = board.widgets.filter((w) => w.id !== id);
  return { ...board, widgets: withPlaces(rest, shownRects(rest)) };
}
