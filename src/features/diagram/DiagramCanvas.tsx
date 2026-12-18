import {
  type FocusEvent,
  type KeyboardEvent,
  type MouseEvent,
  type PointerEvent,
  type Ref,
  useEffect,
  useId,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from "react";
import { isEditableTarget } from "../../lib/shortcuts";
import { strings } from "../../lib/strings";
import { attachCanvasSurface, type CanvasSurface } from "./canvasSurface";
import type { DiagramTheme } from "./diagramTheme";
import { type DrawState, drawScene, safeLabel } from "./draw";
import { nodesById, relationsOf } from "./find";
import { hitTest, moveNode, type Scene, type SceneNode, visibleNodes } from "./scene";
import { byName, type Dir, nameOf, nextInDirection } from "./spatialNav";
import type { DiagramModel, DiagramNode, Point, Viewport } from "./types";
import {
  centerOn as centerView,
  clampPan,
  fit as fitBounds,
  intersects,
  panBy,
  saneViewport,
  toWorld,
  visibleRect,
  wheelPixels,
  wheelZoomFactor,
  zoomAt,
  zoomTo as zoomViewTo,
} from "./viewport";
import { useSyncRef } from "../../lib/useSyncRef";

const K = strings.diagram.keyboard;

/** The factor of the toolbar's zoom buttons and of the + and - keys. */
export const ZOOM_STEP = 1.25;
/** World units a table moves per Shift + arrow key. */
export const KEY_MOVE = 16;
/** A move by the keys is said this long after the last one (not once per key repeat). */
export const MOVED_MS = 500;
/** Names a spoken list of relationships gives at most. */
const MAX_NAMES = 3;

/** One printable character (a letter, digit, punctuation or symbol of any script), not a space or a control. */
const isPrintable = (key: string): boolean => [...key].length === 1 && /^[^\p{C}\p{Z}]$/u.test(key);

const ARROWS: Record<string, Dir> = { ArrowLeft: "left", ArrowRight: "right", ArrowUp: "up", ArrowDown: "down" };

/** A node's name as a screen reader hears it: bounded and cleaned like the drawing's. */
function spoken(n: DiagramNode): string {
  return safeLabel(nameOf(n));
}

/** At most `MAX_NAMES` names, sorted, without repeats, and how many more. */
function spokenList(model: DiagramModel, ids: Iterable<string>): string {
  const byId = nodesById(model);
  const names = new Set<string>();
  for (const id of ids) {
    const n = byId.get(id);
    if (n) names.add(spoken(n));
  }
  const sorted = [...names].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
  return K.names(sorted.slice(0, MAX_NAMES), Math.max(0, sorted.length - MAX_NAMES));
}

/**
 * What a table reached with the keyboard is called: its name (with its schema for a table of
 * another schema), its columns, the tables it references and those that reference it, three
 * names each at most. O(its links): the model's links are indexed once (`relationsOf`).
 */
export function describeTable(model: DiagramModel, id: string): string {
  const n = nodesById(model).get(id);
  if (!n) return "";
  const name = spoken(n);
  if (n.kind === "missing") return K.notFound(name);
  const r = relationsOf(model, id);
  return K.table(
    n.kind === "external" ? K.otherSchema(name) : name,
    n.rows.length + n.moreRows,
    spokenList(model, r.references.map((e) => e.to)),
    spokenList(model, r.referencedBy.map((e) => e.from)),
  );
}

/** Screen pixels a press must travel before it is a drag (a click otherwise). */
const DRAG_SLOP = 3;
/** The view is reported (`onViewport`) this long after the last wheel event. */
const SETTLE_MS = 150;
/** How long an animated centring takes (Task 11). */
export const CENTER_MS = 200;

function prefersReducedMotion(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/** What the tab's toolbar (and Tasks 11–12) ask of the canvas. */
export interface DiagramCanvasHandle {
  /** The whole diagram in the view. */
  fit(): void;
  /** Zooms by `factor` around the middle of the view. */
  zoomBy(factor: number): void;
  /** Sets the zoom (1 = 100 %) around the middle of the view. */
  zoomTo(zoom: number): void;
  /**
   * Puts a table in the middle of the view: at once, or with `animate` over about
   * `CENTER_MS` (a jump under `prefers-reduced-motion: reduce`).
   */
  centerOn(id: string, opts?: { animate?: boolean }): void;
}

export interface DiagramCanvasProps {
  scene: Scene;
  theme: DiagramTheme;
  /** Selection and search marks; the hovered table is the canvas's own. */
  state: DrawState;
  /** The canvas area's accessible name (`strings.diagram.keyboard.area`). */
  label: string;
  /** Where the view was (a tab shown again); absent or null: fit on the first frame. */
  initialViewport?: Viewport | null;
  onSelect: (id: string | null) => void;
  /** A table to open (double-click, Enter): the canvas has the focus, so its pane is the focused one. */
  onOpen: (id: string) => void;
  /** A table dragged to `p` (top left corner, world units); an Escape sends it back to where it was. */
  onMove: (id: string, p: Point) => void;
  /** The drag of a table ended where it is (not after an Escape). */
  onMoveEnd: (id: string) => void;
  /** The view after a change, once it settles (the end of a drag, a pause of the wheel, a button). */
  onViewport: (v: Viewport) => void;
  /** A letter or a digit typed on the area: the tab's find field takes it (`requestFind`). */
  onFind?: (text: string) => void;
  ref?: Ref<DiagramCanvasHandle>;
}

/** A press in progress: a pan of the view, or the drag of a table. */
type Gesture =
  | { kind: "pan"; pointerId: number; start: Point; from: Viewport; moved: boolean; clears: boolean }
  | { kind: "move"; pointerId: number; start: Point; id: string; origin: Point; p: Point; moved: boolean };

/** How a gesture ends: a release, an interruption (it stays where it is), or Escape (it goes back). */
type Ending = "release" | "interrupt" | "cancel";

/** The canvas's live state: read by the frame and the handlers, never a React state. */
interface Live {
  scene: Scene;
  theme: DiagramTheme;
  state: DrawState;
  /** A viewport that was given (restored), to check against the first size. */
  restored: boolean;
  /** Null until the first frame fits the diagram. */
  viewport: Viewport | null;
  /** The last view reported to `onViewport`. */
  reported: Viewport | null;
  hovered: string | null;
  gesture: Gesture | null;
  /** Space is held: a press pans, even on a table. */
  space: boolean;
  /** A dragged table, shown moved over `base` until the scene that has it moved arrives. */
  overlay: { base: Scene; id: string; p: Point; scene: Scene | null } | null;
  /** The tables in view, in drawing order, for hit tests (rebuilt when the view or scene changes). */
  visible: { scene: Scene; viewport: Viewport; w: number; h: number; nodes: SceneNode[] } | null;
  settleTimer: ReturnType<typeof setTimeout> | null;
  /** The last scale of a WebKit pinch (`gesturechange`). */
  pinch: number;
  /** The frame of an animated centring in progress. */
  centring: number | null;
  /** The table with the keyboard focus (kept when the area loses the focus: roving memory). */
  focused: string | null;
  /** The area has the DOM focus. */
  hasFocus: boolean;
  /** The focus came from the keyboard: the focused table's ring is drawn. */
  focusVisible: boolean;
  /** A press is giving the area the focus (no ring, no view change). */
  pointerFocus: boolean;
  /** A press happened while Space was held (a pan): its release selects nothing. */
  spaceUsed: boolean;
  /** Says "moved" once the Shift + arrow keys rest. */
  movedTimer: ReturnType<typeof setTimeout> | null;
  /** The table moved by the keys and not saved yet: saved once the keys rest. */
  saveId: string | null;
  saveTimer: ReturnType<typeof setTimeout> | null;
}

/** The live region's message; `n` counts the times the same one was said in a row. */
interface Said {
  text: string;
  n: number;
}

/**
 * The ER diagram's canvas (plan Task 9): `canvasSurface` gives it its backing store (device
 * pixels, capped), coalesces redraws to one per animation frame and redraws when the device
 * pixel ratio changes; nothing here causes a React update per frame or per pointer move.
 *
 * - Wheel: scrolls (Shift: horizontally); Ctrl / ⌘ + wheel and a trackpad pinch zoom around the
 *   pointer. The wheel listener is the only non-passive one, on the canvas's own element: the
 *   page never scrolls or zooms under it.
 * - A press on the background, with the middle button, or with Space held pans (pointer capture).
 * - A press on a table drags it (`onMove` as it goes, `onMoveEnd` at the end); the drag ends on
 *   release, on `pointercancel`, on a lost capture, when the window loses the focus or when
 *   the buttons are found up; Escape ends it where it began. A click selects; a double-click
 *   (or Enter on the selected table) opens.
 * - Hover hit tests only the tables in view (`visibleNodes`, kept until the view changes).
 * Keyboard and screen readers (Task 12): the area is one tab stop, a list box of the tables
 * (`aria-activedescendant` on the one option rendered: the focused table, its name, columns
 * and relationships) with the canvas hidden from assistive technology. Arrows move the focus
 * to the nearest table that way (`spatialNav`), the view following it; Home / End; Enter opens;
 * Space selects; Shift + arrows move the table; + = - zoom, 0 fits; Escape clears the
 * selection; any other printable character goes to the find field. Never with Ctrl, Alt or Meta, which
 * stay the app's shortcuts; Tab and Shift+Tab leave.
 */
export function DiagramCanvas(props: DiagramCanvasProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const surfaceRef = useRef<CanvasSurface | null>(null);
  // The latest props, for handlers attached once.
  const cb = useRef(props);
  useSyncRef(cb, props);
  const live = useRef<Live>({
    scene: props.scene,
    theme: props.theme,
    state: props.state,
    restored: props.initialViewport != null,
    viewport: props.initialViewport ? saneViewport(props.initialViewport) : null,
    reported: props.initialViewport ?? null,
    hovered: null,
    gesture: null,
    space: false,
    overlay: null,
    visible: null,
    settleTimer: null,
    pinch: 1,
    centring: null,
    focused: null,
    hasFocus: false,
    focusVisible: false,
    pointerFocus: false,
    spaceUsed: false,
    movedTimer: null,
    saveId: null,
    saveTimer: null,
  }).current;
  const uid = useId();
  /** The focused table, rendered as the list box's one option (the live copy is `live.focused`). */
  const [focused, setFocusedState] = useState<string | null>(null);
  /** The polite live region's text: what moving the focus does not say by itself. */
  const [said, setSaidState] = useState<Said>({ text: "", n: 0 });
  /** An identical message right after another changes the DOM (a trailing no-break space on every other one). */
  const setSaid = (text: string) =>
    setSaidState((prev) => (text === "" ? (prev.text === "" ? prev : { text: "", n: 0 }) : { text, n: prev.text === text ? prev.n + 1 : 0 }));

  // ---- What is shown ----

  /** The scene as drawn: with the dragged table where the pointer put it. */
  const shownScene = (): Scene => {
    const o = live.overlay;
    if (!o || o.base !== live.scene) return live.scene;
    o.scene ??= moveNode(o.base, o.id, o.p);
    return o.scene;
  };

  const size = () => surfaceRef.current?.size() ?? { w: 0, h: 0 };
  const middle = (): Point => {
    const s = size();
    return { x: s.w / 2, y: s.h / 2 };
  };

  /** The view: before the first frame, the fit it will have. */
  const current = (): Viewport => live.viewport ?? fitBounds(live.scene.bounds, size());

  const report = () => {
    if (live.settleTimer !== null) clearTimeout(live.settleTimer);
    live.settleTimer = null;
    const v = live.viewport;
    if (v && v !== live.reported) {
      live.reported = v;
      cb.current.onViewport(v);
    }
  };

  /**
   * Shows `v` (kept so that some of the diagram stays in view), redrawn at the next frame;
   * reported now, after the wheel settles, or at the end of the gesture.
   */
  const setViewport = (v: Viewport, when: "now" | "settled" | "gesture") => {
    const next = clampPan(v, shownScene().bounds, size());
    if (next !== live.viewport) {
      live.viewport = next;
      surfaceRef.current?.invalidate();
    }
    if (when === "now") report();
    else if (when === "settled") {
      if (live.settleTimer !== null) clearTimeout(live.settleTimer);
      live.settleTimer = setTimeout(report, SETTLE_MS);
    }
  };

  const point = (e: { clientX: number; clientY: number }): Point => {
    const box = hostRef.current?.getBoundingClientRect();
    return { x: e.clientX - (box?.left ?? 0), y: e.clientY - (box?.top ?? 0) };
  };

  /** The table under a screen point: only the tables in view are looked at. */
  const hitAt = (at: Point) => {
    const s = size();
    if (s.w === 0 || s.h === 0) return null;
    const scene = shownScene();
    const v = current();
    let vis = live.visible;
    if (!vis || vis.scene !== scene || vis.viewport !== v || vis.w !== s.w || vis.h !== s.h) {
      vis = { scene, viewport: v, w: s.w, h: s.h, nodes: visibleNodes(scene, visibleRect(v, s)) };
      live.visible = vis;
    }
    return hitTest({ ...scene, nodes: vis.nodes }, toWorld(v, at));
  };

  const setCursor = () => {
    const host = hostRef.current;
    if (!host) return;
    const g = live.gesture;
    host.style.cursor = g?.kind === "pan" && g.moved ? "grabbing" : live.space ? "grab" : "";
  };

  const setHovered = (id: string | null) => {
    if (id === live.hovered) return;
    live.hovered = id;
    surfaceRef.current?.invalidate();
  };

  // ---- The keyboard focus among the tables ----

  /**
   * Moves the keyboard focus to table `id`; with `follow`, a table not wholly in view is
   * brought to the middle of it (animated unless `animate` is false or motion is reduced).
   */
  const setFocus = (id: string | null, follow?: { animate: boolean }) => {
    if (id !== live.focused) {
      live.focused = id;
      setFocusedState(id);
      // What was said about the table the focus leaves (no table that way...) is stale.
      setSaid("");
      surfaceRef.current?.invalidate();
    }
    if (id === null || !follow) return;
    const node = shownScene().byId.get(id);
    const s = size();
    if (!node || s.w === 0 || s.h === 0) return;
    const seen = visibleRect(current(), s);
    const r = node.rect;
    const inside = r.x >= seen.x && r.y >= seen.y && r.x + r.w <= seen.x + seen.w && r.y + r.h <= seen.y + seen.h;
    if (!inside) centre(id, follow.animate);
  };

  /** The table the focus enters on: the one it left, else the selected one, else the first by name. */
  const entryTable = (): string | null => {
    const scene = shownScene();
    if (live.focused !== null && scene.byId.has(live.focused)) return live.focused;
    const selected = live.state.selected;
    if (selected !== null && scene.byId.has(selected)) return selected;
    return byName(scene).ids[0] ?? null;
  };

  /** Shows the keyboard focus ring (on the canvas) from now on. */
  const keyboardUsed = () => {
    if (live.focusVisible) return;
    live.focusVisible = true;
    surfaceRef.current?.invalidate();
  };

  const say = (text: string) => {
    if (live.movedTimer !== null) clearTimeout(live.movedTimer);
    live.movedTimer = null;
    setSaid(text);
  };

  /** Saves the table the keys moved (once they rest, before another table is pressed, on unmount). */
  const flushSave = () => {
    if (live.saveTimer !== null) clearTimeout(live.saveTimer);
    live.saveTimer = null;
    const id = live.saveId;
    live.saveId = null;
    if (id !== null) cb.current.onMoveEnd(id);
  };

  // ---- Gestures ----

  const capture = (pointerId: number, on: boolean) => {
    const host = hostRef.current;
    try {
      if (on) host?.setPointerCapture?.(pointerId);
      else if (host?.hasPointerCapture?.(pointerId)) host.releasePointerCapture(pointerId);
    } catch {
      // A pointer that is already gone: nothing to hold or release.
    }
  };

  const endGesture = (how: Ending) => {
    const g = live.gesture;
    if (!g) return;
    live.gesture = null;
    capture(g.pointerId, false);
    if (g.kind === "pan") {
      if (how === "cancel" && g.moved) setViewport(g.from, "now");
      else if (g.moved) report();
      else if (how === "release" && g.clears) cb.current.onSelect(null);
    } else if (g.moved) {
      if (how === "cancel") {
        live.overlay = null;
        cb.current.onMove(g.id, g.origin);
      } else {
        // Kept drawn where it was dropped until the scene that has it there comes back.
        cb.current.onMoveEnd(g.id);
      }
    } else if (how === "release") {
      cb.current.onSelect(g.id);
      // The keyboard goes on from the table clicked.
      setFocus(g.id);
    }
    setCursor();
    surfaceRef.current?.invalidate();
  };

  /** Stops an animated centring where it is (a press, the wheel, another centring, unmount). */
  const stopCentring = () => {
    if (live.centring === null) return;
    cancelAnimationFrame(live.centring);
    live.centring = null;
    report();
  };

  /**
   * Puts a table in the middle of the view: at once, or eased over `CENTER_MS` (a jump under
   * `prefers-reduced-motion: reduce`, or before the first frame).
   */
  const centre = (id: string, animate: boolean) => {
    const node = shownScene().byId.get(id);
    if (!node) return;
    stopCentring();
    const from = current();
    const to = centerView(from, node.rect, size());
    if (!animate || live.viewport === null || prefersReducedMotion()) {
      setViewport(to, "now");
      return;
    }
    // Eased over CENTER_MS, one view per frame; reported once, at the end.
    let start: number | null = null;
    const step = (t: number) => {
      start ??= t;
      const k = Math.min(1, (t - start) / CENTER_MS);
      if (k >= 1) {
        live.centring = null;
        setViewport(to, "now");
        return;
      }
      const e = 1 - (1 - k) ** 3;
      setViewport(
        { x: from.x + (to.x - from.x) * e, y: from.y + (to.y - from.y) * e, zoom: from.zoom + (to.zoom - from.zoom) * e },
        "gesture",
      );
      live.centring = requestAnimationFrame(step);
    };
    live.centring = requestAnimationFrame(step);
  };

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    stopCentring();
    flushSave();
    if (live.gesture) return;
    const at = point(e);
    if (live.space) live.spaceUsed = true;
    const pan = e.button === 1 || (e.button === 0 && live.space);
    if (pan) {
      // No autoscroll, no paste: the middle button pans here.
      e.preventDefault();
      live.gesture = { kind: "pan", pointerId: e.pointerId, start: at, from: current(), moved: false, clears: false };
    } else if (e.button === 0) {
      const hit = hitAt(at);
      const node = hit ? shownScene().byId.get(hit.id) : undefined;
      live.gesture = node
        ? {
            kind: "move",
            pointerId: e.pointerId,
            start: at,
            id: node.node.id,
            origin: { x: node.rect.x, y: node.rect.y },
            p: { x: node.rect.x, y: node.rect.y },
            moved: false,
          }
        : { kind: "pan", pointerId: e.pointerId, start: at, from: current(), moved: false, clears: true };
    } else {
      return;
    }
    // Every press that starts a pan or a drag focuses the area (the middle button's too, whose
    // default is prevented), so Escape can undo it and the area's pane is the focused one.
    // A press hides the keyboard focus ring until a key is used again.
    if (live.focusVisible) {
      live.focusVisible = false;
      surfaceRef.current?.invalidate();
    }
    live.pointerFocus = true;
    hostRef.current?.focus({ preventScroll: true });
    live.pointerFocus = false;
    capture(e.pointerId, true);
  };

  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const g = live.gesture;
    if (!g) {
      setHovered(hitAt(point(e))?.id ?? null);
      return;
    }
    if (e.pointerId !== g.pointerId) return;
    // The release happened where nobody heard it: the drag is over, not stuck.
    if (e.buttons === 0) {
      endGesture("interrupt");
      return;
    }
    const at = point(e);
    const dx = at.x - g.start.x;
    const dy = at.y - g.start.y;
    if (!g.moved && Math.hypot(dx, dy) < DRAG_SLOP) return;
    if (!g.moved) {
      g.moved = true;
      setCursor();
    }
    if (g.kind === "pan") {
      setViewport(panBy(g.from, { x: -dx, y: -dy }), "gesture");
      return;
    }
    const v = current();
    const from = toWorld(v, g.start);
    const to = toWorld(v, at);
    const p = { x: Math.round(g.origin.x + to.x - from.x), y: Math.round(g.origin.y + to.y - from.y) };
    if (p.x === g.p.x && p.y === g.p.y) return;
    g.p = p;
    live.overlay = { base: live.scene, id: g.id, p, scene: null };
    surfaceRef.current?.invalidate();
    cb.current.onMove(g.id, p);
  };

  const onPointerUp = (e: PointerEvent<HTMLDivElement>) => {
    if (live.gesture?.pointerId === e.pointerId) endGesture("release");
  };

  const onPointerCancel = (e: PointerEvent<HTMLDivElement>) => {
    if (live.gesture?.pointerId === e.pointerId) endGesture("interrupt");
  };

  const onDoubleClick = (e: MouseEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    const hit = hitAt(point(e));
    if (!hit) return;
    // The focus first: the pane that holds the diagram becomes the focused one (PaneView),
    // so the table opens there.
    live.pointerFocus = true;
    hostRef.current?.focus({ preventScroll: true });
    live.pointerFocus = false;
    cb.current.onOpen(hit.id);
  };

  /** Shift + arrow: the focused table moves by `KEY_MOVE`, saved like the end of a drag. */
  const moveFocused = (dir: Dir) => {
    const id = live.focused;
    const node = id !== null ? shownScene().byId.get(id) : undefined;
    // Not while a mouse drag or pan is in progress: two movers on one table.
    if (!node || id === null || live.gesture) return;
    const d = { left: [-1, 0], right: [1, 0], up: [0, -1], down: [0, 1] }[dir];
    const p = { x: Math.round(node.rect.x + d[0] * KEY_MOVE), y: Math.round(node.rect.y + d[1] * KEY_MOVE) };
    // Shown moved at once, until the scene that has it there comes back.
    live.overlay = { base: live.scene, id, p, scene: null };
    surfaceRef.current?.invalidate();
    // Another table than the one pending: that one is saved first.
    if (live.saveId !== null && live.saveId !== id) flushSave();
    cb.current.onMove(id, p);
    setFocus(id, { animate: false });
    // Saved and said once the keys rest, not once per repeat.
    live.saveId = id;
    if (live.saveTimer !== null) clearTimeout(live.saveTimer);
    live.saveTimer = setTimeout(flushSave, MOVED_MS);
    if (live.movedTimer !== null) clearTimeout(live.movedTimer);
    const name = spoken(node.node);
    live.movedTimer = setTimeout(() => {
      live.movedTimer = null;
      setSaid(K.moved(name));
    }, MOVED_MS);
  };

  /**
   * The area's keys (plan Task 12): fixed widget keys, never with Ctrl, Alt or Meta (those
   * are the app's shortcuts, which the keymap registry cannot bind without one of them,
   * function keys aside: none of them is used here), never from a field.
   */
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.ctrlKey || e.altKey || e.metaKey) return;
    if (e.target !== e.currentTarget || isEditableTarget(e.target)) return;
    const scene = shownScene();
    const handled = () => {
      e.preventDefault();
      keyboardUsed();
    };
    const dir = ARROWS[e.key];
    if (e.key === "Escape") {
      if (live.gesture) {
        e.preventDefault();
        e.stopPropagation();
        endGesture("cancel");
      } else if (live.state.selected !== null) {
        // As the find field's Escape: it clears what there is to clear, else it is the app's.
        e.preventDefault();
        e.stopPropagation();
        cb.current.onSelect(null);
        say(K.selectionCleared);
      }
    } else if (e.key === " " || e.key === "Spacebar") {
      // Space held: the next press pans (and the page does not scroll); released without a
      // press, it selects the focused table.
      e.preventDefault();
      if (!e.repeat && !live.space) live.spaceUsed = false;
      live.space = true;
      setCursor();
    } else if (e.key === "Enter" && !e.shiftKey) {
      const id = live.focused !== null && scene.byId.has(live.focused) ? live.focused : live.state.selected;
      if (id === null || !scene.byId.has(id)) return;
      handled();
      cb.current.onOpen(id);
    } else if (dir) {
      handled();
      if (live.focused === null || !scene.byId.has(live.focused)) {
        setFocus(entryTable(), { animate: !e.repeat });
      } else if (e.shiftKey) {
        moveFocused(dir);
      } else {
        const next = nextInDirection(scene, live.focused, dir);
        if (next === null) say(K.noTable(dir));
        else setFocus(next, { animate: !e.repeat });
      }
    } else if (e.key === "Home" || e.key === "End") {
      handled();
      const ids = byName(scene).ids;
      setFocus((e.key === "Home" ? ids[0] : ids[ids.length - 1]) ?? null, { animate: !e.repeat });
    } else if (e.key === "+" || e.key === "=") {
      handled();
      stopCentring();
      setViewport(zoomAt(current(), middle(), ZOOM_STEP), "now");
    } else if (e.key === "-") {
      handled();
      stopCentring();
      setViewport(zoomAt(current(), middle(), 1 / ZOOM_STEP), "now");
    } else if (e.key === "0") {
      // Always "fit": a name starting with 0 is typed in the Find field itself.
      handled();
      stopCentring();
      setViewport(fitBounds(scene.bounds, size()), "now");
    } else if (isPrintable(e.key) && cb.current.onFind) {
      // The character goes to the find field (which takes the focus), not twice.
      e.preventDefault();
      cb.current.onFind(e.key);
    }
  };

  const onKeyUp = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === " " || e.key === "Spacebar") {
      const select = live.space && !live.spaceUsed && !e.ctrlKey && !e.altKey && !e.metaKey;
      live.space = false;
      live.spaceUsed = false;
      setCursor();
      const id = live.focused;
      const node = id !== null ? shownScene().byId.get(id) : undefined;
      if (select && node && id !== null) {
        keyboardUsed();
        cb.current.onSelect(id);
        say(K.selected(spoken(node.node)));
      }
    }
  };

  const onFocus = (e: FocusEvent<HTMLDivElement>) => {
    if (e.target !== e.currentTarget) return;
    live.hasFocus = true;
    // A press on the canvas gives the focus without a ring; any other way in (Tab, the focus
    // coming back to the tab) shows it, as the area's own CSS ring does for the keyboard.
    const fromKeyboard = !live.pointerFocus;
    live.focusVisible = fromKeyboard;
    // Entering with the keyboard: the table it enters on, brought into view. A press set its
    // own (the table clicked, after this).
    setFocus(entryTable(), fromKeyboard ? { animate: true } : undefined);
    surfaceRef.current?.invalidate();
  };

  // ---- Mount: the surface, the wheel, the window ----

  useEffect(() => {
    const host = hostRef.current;
    const canvas = canvasRef.current;
    if (!host || !canvas) return;
    const surface = attachCanvasSurface(canvas, host, (ctx, s, pixelRatio) => {
      if (live.restored && live.viewport) {
        // A view given by the caller (saved in another window size, or for other boxes): when
        // no box is in it, it is an empty canvas: the whole diagram instead.
        live.restored = false;
        const seen = visibleRect(live.viewport, s);
        if (!live.scene.nodes.some((n) => intersects(seen, n.rect))) live.viewport = null;
      }
      if (!live.viewport) {
        // The first frame with a size: the whole diagram.
        live.viewport = fitBounds(live.scene.bounds, s);
        report();
      }
      const state: DrawState = {
        ...live.state,
        hovered: live.hovered,
        // The ring of the focused table: only while the area has the focus, from the keyboard.
        focused: live.focused,
        focusVisible: live.hasFocus && live.focusVisible,
      };
      drawScene(ctx, shownScene(), live.viewport, s, live.theme, state, {
        cull: true,
        pixelRatio,
      });
    });
    surfaceRef.current = surface;
    // Hidden from assistive technology: the area (a list box of the tables) describes it.
    surface.describe(null);

    const onWheel = (e: WheelEvent) => {
      stopCentring();
      e.preventDefault();
      const s = size();
      const at = point(e);
      const v = current();
      if (e.ctrlKey || e.metaKey) {
        setViewport(zoomAt(v, at, wheelZoomFactor(wheelPixels(e.deltaY, e.deltaMode, s.h))), "settled");
        return;
      }
      let dx = wheelPixels(e.deltaX, e.deltaMode, s.w);
      let dy = wheelPixels(e.deltaY, e.deltaMode, s.h);
      if (e.shiftKey && dx === 0) {
        dx = dy;
        dy = 0;
      }
      setViewport(panBy(v, { x: dx, y: dy }), "settled");
    };
    // WebKit (macOS) reports a pinch as gesture events with a scale, not as a Ctrl wheel.
    type Pinch = Event & { scale?: number; clientX?: number; clientY?: number };
    const onGestureStart = (e: Event) => {
      e.preventDefault();
      live.pinch = 1;
    };
    const onGestureChange = (e: Pinch) => {
      e.preventDefault();
      const scale = typeof e.scale === "number" && Number.isFinite(e.scale) && e.scale > 0 ? e.scale : live.pinch;
      const at = point({ clientX: e.clientX ?? 0, clientY: e.clientY ?? 0 });
      setViewport(zoomAt(current(), at, scale / live.pinch), "settled");
      live.pinch = scale;
    };
    const onGestureEnd = (e: Event) => {
      e.preventDefault();
      report();
    };
    const onWindowBlur = () => {
      live.space = false;
      endGesture("interrupt");
    };
    // Non-passive on this element only (preventDefault keeps the page from scrolling or
    // zooming); never on the document or the window.
    const active = { passive: false } as const;
    host.addEventListener("wheel", onWheel, active);
    host.addEventListener("gesturestart", onGestureStart, active);
    host.addEventListener("gesturechange", onGestureChange, active);
    host.addEventListener("gestureend", onGestureEnd, active);
    window.addEventListener("blur", onWindowBlur);
    return () => {
      host.removeEventListener("wheel", onWheel);
      host.removeEventListener("gesturestart", onGestureStart);
      host.removeEventListener("gesturechange", onGestureChange);
      host.removeEventListener("gestureend", onGestureEnd);
      window.removeEventListener("blur", onWindowBlur);
      // Leaving (a tab switch): the view the wheel was settling on is kept.
      report();
      live.gesture = null;
      stopCentring();
      if (live.movedTimer !== null) clearTimeout(live.movedTimer);
      live.movedTimer = null;
      flushSave();
      surface.dispose();
      surfaceRef.current = null;
    };
    // Attached once: the handlers read `live` and `cb`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // A new scene, theme or state: one redraw (nothing when the parent renders the same ones).
  const { scene, theme, state } = props;
  useEffect(() => {
    if (live.scene !== scene) {
      const g = live.gesture;
      // A table being dragged stays under the pointer; a dropped one is in the new scene.
      live.overlay = g?.kind === "move" && g.moved ? { base: scene, id: g.id, p: g.p, scene: null } : null;
      live.scene = scene;
      // A focused table the new scene does not have (a refresh, another view): none.
      if (live.focused !== null && !scene.byId.has(live.focused)) setFocus(null);
    }
    live.theme = theme;
    live.state = state;
    surfaceRef.current?.invalidate();
  }, [live, scene, theme, state]);

  useImperativeHandle(
    props.ref,
    () => ({
      fit: () => setViewport(fitBounds(shownScene().bounds, size()), "now"),
      zoomBy: (factor) => setViewport(zoomAt(current(), middle(), factor), "now"),
      zoomTo: (zoom) => setViewport(zoomViewTo(current(), middle(), zoom), "now"),
      centerOn: (id, opts) => centre(id, opts?.animate ?? false),
    }),
    // The handle reads `live`: one per mount.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [],
  );

  // The focused table as the list box's one option: one DOM node whatever the diagram's size,
  // its text made only when the focus or the model changes (never per frame or per pan).
  const optionText = useMemo(
    () => (focused !== null && scene.byId.has(focused) ? describeTable(scene.model, focused) : null),
    [scene, focused],
  );
  const order = optionText !== null ? byName(scene) : null;
  // One id per table, stable for it (its place by name): the active descendant's value changes
  // with every table reached, which is what a screen reader reacts to. Never the table's name.
  const optionId = `${uid}-t${focused !== null ? (order?.index.get(focused) ?? 0) : 0}`;
  const helpId = `${uid}-help`;

  return (
    <>
      {/*
        One tab stop for the canvas area (plan Task 12): a list box of the tables whose active
        option (aria-activedescendant) is the focused table, so a screen reader enters its focus
        mode there, hands the arrow keys to the area and reads each table reached; the focus
        ring is drawn over the canvas (the overlay below: a canvas would hide the ring's inner
        band) and around the focused table on the canvas.
      */}
      <div
        ref={hostRef}
        tabIndex={0}
        role="listbox"
        aria-roledescription={K.roleDescription}
        aria-label={props.label}
        aria-describedby={helpId}
        aria-activedescendant={optionText !== null ? optionId : undefined}
        data-focus-key="canvas"
        data-focus-primary=""
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerCancel}
        onLostPointerCapture={(e) => {
          if (live.gesture?.pointerId === e.pointerId) endGesture("interrupt");
        }}
        onPointerLeave={() => {
          if (!live.gesture) setHovered(null);
        }}
        onDoubleClick={onDoubleClick}
        onKeyDown={onKeyDown}
        onKeyUp={onKeyUp}
        onFocus={onFocus}
        onBlur={(e) => {
          if (e.target !== e.currentTarget) return;
          live.space = false;
          live.hasFocus = false;
          setCursor();
          surfaceRef.current?.invalidate();
        }}
        className="group relative h-full w-full touch-none select-none overflow-hidden outline-none focus-visible:focus-ring-inset"
      >
        <canvas ref={canvasRef} aria-hidden="true" className="absolute top-0 left-0 block" />
        <div aria-hidden className="pointer-events-none absolute inset-0 group-focus-visible:focus-ring-inset" />
        {optionText !== null && order !== null && focused !== null && (
          <div
            // A new element per table, so the reader hears a new active option.
            key={focused}
            id={optionId}
            role="option"
            aria-selected={props.state.selected === focused}
            aria-setsize={order.ids.length}
            aria-posinset={(order.index.get(focused) ?? 0) + 1}
            className="sr-only"
          >
            {optionText}
          </div>
        )}
      </div>
      <p id={helpId} hidden>
        {K.help}
      </p>
      {/*
        Mounted empty, filled after: what moving the focus does not say by itself. A polite
        region, not a second role="status" beside the tab's status line.
      */}
      <span aria-live="polite" aria-atomic="true" data-keyboard-status="" className="sr-only">
        {said.text + (said.n % 2 === 1 ? "\u00A0" : "")}
      </span>
    </>
  );
}
