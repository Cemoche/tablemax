import { Move } from "lucide-react";
import {
  type CSSProperties,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  useEffect,
  useId,
  useRef,
  useState,
} from "react";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { cellFromPoint, COLUMNS, MIN_H, MIN_W, moveBy, place, type Rect, resizeBy } from "./layout";

const S = strings.boardLayout;

/** Height of a grid row at 100 % (spec §4 "Disposition"). */
export const ROW_PX = 80;
/** Spread on a widget's header: a press there drags the widget. */
export const DRAG_HANDLE_PROPS = { "data-drag-handle": "" } as const;
/** Pixels the pointer travels before a press on a header becomes a drag (a click stays a click). */
const DRAG_THRESHOLD = 4;
const ARROWS: Record<string, [number, number]> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};
/** Controls inside a drag handle keep their own press (the widget's menu, a link…). */
const INTERACTIVE = "button, a[href], input, select, textarea, [role='button'], [role='menuitem'], [contenteditable='true']";

/** The Move and Resize buttons: small chips over the widget's corners. */
const layoutButton =
  "absolute z-10 flex items-center justify-center rounded-md border border-sep bg-pill text-icon outline-none focus-visible:focus-ring";
/** Move: only for the keyboard (the mouse drags the header), shown while it has the keyboard focus. */
const moveButton = `${layoutButton} top-1 left-1 h-6 w-6 pointer-events-none opacity-0 focus-visible:pointer-events-auto focus-visible:opacity-100`;
/** Resize: the bottom-right corner, shown on hover and focus; drag it or use the arrow keys. */
const resizeButton = `${layoutButton} right-1 bottom-1 h-5 w-5 cursor-nwse-resize`;

type Kind = "move" | "resize";

/** A pointer gesture in progress. */
interface Drag {
  kind: Kind;
  id: string;
  /** Where the press started (client pixels). */
  x0: number;
  y0: number;
  /** The grid's width at the start. */
  width: number;
  origin: Rect;
  /** The layout at the start: every preview is computed from it, the drop too. */
  snapshot: Rect[];
  /** Past the drag threshold. */
  active: boolean;
  /** The last target cell, and the layout it gives. */
  target: string;
  preview: Rect[];
}

/** What the grid draws during a gesture. */
interface Shown {
  kind: Kind;
  id: string;
  dx: number;
  dy: number;
  width: number;
  origin: Rect;
  preview: Rect[];
}

interface Props {
  items: Rect[];
  /** The board's Lock: no buttons, no gestures. */
  locked: boolean;
  /** Row height in pixels (default `ROW_PX`). */
  rowPx?: number;
  /** A widget's title, for the buttons' names and the announcements. */
  titleOf: (id: string) => string;
  /**
   * A widget's content, filling its box. A press on an element marked `data-drag-handle`
   * (its header) drags the widget, except on a control inside it.
   */
  renderItem: (id: string) => ReactNode;
  /** The new layout: once at the end of a drag, at each arrow-key step. Keeps the order of `items`. */
  onChange: (items: Rect[]) => void;
}

const layoutKey = (rects: Rect[]) => rects.map((r) => `${r.id}:${r.x},${r.y},${r.w},${r.h}`).join(";");

/** A rectangle's box on the grid: fluid columns, fixed rows. */
function cellBox(r: Rect, rowPx: number): CSSProperties {
  return { left: `${(r.x / COLUMNS) * 100}%`, width: `${(r.w / COLUMNS) * 100}%`, top: r.y * rowPx, height: r.h * rowPx };
}

/** The dragged widget's box: it follows the pointer, the drop preview shows where it lands. */
function dragBox(s: Shown, rowPx: number): CSSProperties {
  const col = s.width / COLUMNS;
  const o = s.origin;
  const left = o.x * col;
  const top = o.y * rowPx;
  if (s.kind === "move") return { left, top, width: o.w * col, height: o.h * rowPx, transform: `translate(${s.dx}px, ${s.dy}px)` };
  return {
    left,
    top,
    width: Math.min(Math.max(o.w * col + s.dx, MIN_W * col), s.width - left),
    height: Math.max(o.h * rowPx + s.dy, MIN_H * rowPx),
  };
}

/**
 * A metrics board's layout (spec §4 "Disposition", M10): twelve fluid columns and fixed rows.
 * Drag a widget by its header, or its bottom-right corner to resize it; the cell it will land
 * on is drawn during the gesture and the layout changes once, at the drop. From the keyboard,
 * like the sidebar's edge: focus a widget's Move or Resize button, then the arrow keys move
 * it or change its size by one cell, each step said by a live region.
 */
export function BoardGrid({ items, locked, rowPx = ROW_PX, titleOf, renderItem, onChange }: Props) {
  const grid = useRef<HTMLDivElement>(null);
  const drag = useRef<Drag | null>(null);
  /** Ends the gesture in progress without a drop (unmount, lock, new items). */
  const abort = useRef<(() => void) | null>(null);
  const latest = useRef({ onChange, titleOf, rowPx });
  useEffect(() => {
    latest.current = { onChange, titleOf, rowPx };
  });
  const [shown, setShown] = useState<Shown | null>(null);
  const [said, setSaid] = useState<{ seq: number; text: string } | null>(null);
  const moveHint = useId();
  const resizeHint = useId();

  // A new layout from outside (another widget, a reload) or the Lock ends a gesture.
  const key = layoutKey(items);
  useEffect(() => () => abort.current?.(), [key, locked]);

  /** Says `text` in the live region; a new node each time, so a repeat is said again. */
  const say = (text: string) => setSaid((s) => ({ seq: (s?.seq ?? 0) + 1, text }));
  const announce = (kind: Kind, r: Rect, title: (id: string) => string) =>
    say(kind === "move" ? S.position(title(r.id), r.x + 1, r.y + 1) : S.size(title(r.id), r.w, r.h));

  const begin = (e: ReactPointerEvent, kind: Kind, r: Rect) => {
    if (locked || e.button !== 0 || drag.current || !grid.current) return;
    e.preventDefault();
    drag.current = {
      kind,
      id: r.id,
      x0: e.clientX,
      y0: e.clientY,
      width: grid.current.getBoundingClientRect().width,
      origin: r,
      snapshot: items,
      active: false,
      target: "",
      preview: items,
    };

    const move = (ev: PointerEvent) => {
      const d = drag.current;
      if (!d) return;
      const dx = ev.clientX - d.x0;
      const dy = ev.clientY - d.y0;
      if (!d.active) {
        if (Math.abs(dx) + Math.abs(dy) < DRAG_THRESHOLD) return;
        d.active = true;
        document.body.style.cursor = d.kind === "move" ? "grabbing" : "nwse-resize";
      }
      const row = latest.current.rowPx;
      const col = d.width / COLUMNS;
      const o = d.origin;
      let target: Omit<Rect, "id">;
      if (d.kind === "move") {
        // The cell nearest to the widget's top-left corner.
        const c = cellFromPoint(o.x * col + dx + col / 2, o.y * row + dy + row / 2, d.width, row);
        target = { x: c.x, y: c.y, w: o.w, h: o.h };
      } else {
        // The cell nearest to its bottom-right corner is its last one.
        const c = cellFromPoint((o.x + o.w) * col + dx - col / 2, (o.y + o.h) * row + dy - row / 2, d.width, row);
        target = { x: o.x, y: o.y, w: c.x - o.x + 1, h: c.y - o.y + 1 };
      }
      const t = `${target.x},${target.y},${target.w},${target.h}`;
      if (t !== d.target) {
        d.target = t;
        d.preview = place(d.snapshot, d.id, target);
      }
      setShown({ kind: d.kind, id: d.id, dx, dy, width: d.width, origin: o, preview: d.preview });
    };

    const stop = () => {
      drag.current = null;
      abort.current = null;
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", drop);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("keydown", escape, true);
      document.body.style.removeProperty("cursor");
    };
    const end = (commit: boolean) => {
      const d = drag.current;
      stop();
      setShown(null);
      if (!commit || !d?.active || layoutKey(d.preview) === layoutKey(d.snapshot)) return;
      latest.current.onChange(d.preview);
      const landed = d.preview.find((p) => p.id === d.id);
      if (landed) announce(d.kind, landed, latest.current.titleOf);
    };
    const drop = () => end(true);
    const cancel = () => end(false);
    const escape = (ev: KeyboardEvent) => {
      if (ev.key !== "Escape") return;
      ev.preventDefault();
      ev.stopPropagation();
      end(false);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", drop);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("keydown", escape, true);
    abort.current = cancel;
  };

  /** A press inside a widget: a drag when it starts on its header, not on a control there. */
  const pressItem = (e: ReactPointerEvent<HTMLDivElement>, r: Rect) => {
    if (!(e.target instanceof Element)) return;
    const handle = e.target.closest("[data-drag-handle]");
    if (!handle || handle.closest("[data-board-item]") !== e.currentTarget) return;
    const control = e.target.closest(INTERACTIVE);
    if (control && handle.contains(control)) return;
    begin(e, "move", r);
  };

  const step = (e: ReactKeyboardEvent, kind: Kind, r: Rect) => {
    const arrow = ARROWS[e.key];
    if (!arrow || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey || drag.current) return;
    e.preventDefault();
    const [dx, dy] = arrow;
    const next = kind === "move" ? moveBy(items, r.id, dx, dy) : resizeBy(items, r.id, dx, dy);
    if (next !== items) onChange(next);
    announce(kind, next.find((n) => n.id === r.id) ?? r, titleOf);
  };

  const layout = shown ? shown.preview : items;
  const landing = shown ? layout.find((r) => r.id === shown.id) : undefined;
  const rows = Math.max(0, ...layout.map((r) => r.y + r.h));
  const draggedBottom = shown ? (shown.origin.y + shown.origin.h) * rowPx + Math.max(shown.dy, 0) : 0;

  return (
    <div ref={grid} className="relative w-full" style={{ height: Math.max(rows * rowPx, draggedBottom) }}>
      {landing && (
        <div data-drop-preview="" aria-hidden="true" className="pointer-events-none absolute" style={cellBox(landing, rowPx)}>
          <div className="absolute inset-1.5 rounded-md bg-accent/30" />
        </div>
      )}
      {layout.map((r) => {
        const title = titleOf(r.id);
        const dragged = shown?.id === r.id;
        const handleCursor = dragged ? "[&_[data-drag-handle]]:cursor-grabbing" : "[&_[data-drag-handle]]:cursor-grab";
        return (
          <div
            key={r.id}
            data-board-item={r.id}
            className={`group absolute ${dragged ? "z-20" : "motion-safe:transition-[left,top,width,height] motion-safe:duration-150"} ${locked ? "" : handleCursor}`}
            style={dragged && shown ? dragBox(shown, rowPx) : cellBox(r, rowPx)}
            onPointerDown={(e) => pressItem(e, r)}
          >
            <div className="absolute inset-1.5">
              {!locked && (
                <button
                  type="button"
                  aria-label={S.move(title)}
                  aria-describedby={moveHint}
                  className={moveButton}
                  {...tip(S.move(title))}
                  onPointerDown={(e) => {
                    e.stopPropagation();
                    begin(e, "move", r);
                  }}
                  onKeyDown={(e) => step(e, "move", r)}
                >
                  <Move size={14} aria-hidden="true" />
                </button>
              )}
              <div className="h-full w-full">{renderItem(r.id)}</div>
              {!locked && (
                <button
                  type="button"
                  aria-label={S.resize(title)}
                  aria-describedby={resizeHint}
                  className={`${resizeButton} ${dragged ? "opacity-100" : "opacity-0 group-hover:opacity-100 focus-visible:opacity-100"}`}
                  {...tip(S.resize(title))}
                  onPointerDown={(e) => {
                    e.stopPropagation();
                    begin(e, "resize", r);
                  }}
                  onKeyDown={(e) => step(e, "resize", r)}
                >
                  <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
                    <path d="M9 3 3 9M9 6.5 6.5 9" strokeLinecap="round" />
                  </svg>
                </button>
              )}
            </div>
          </div>
        );
      })}
      <div role="status" aria-live="polite" aria-atomic="true" className="sr-only">
        {said && <span key={said.seq}>{said.text}</span>}
      </div>
      {!locked && (
        <>
          <span id={moveHint} hidden>
            {S.moveHint}
          </span>
          <span id={resizeHint} hidden>
            {S.resizeHint}
          </span>
        </>
      )}
    </div>
  );
}
