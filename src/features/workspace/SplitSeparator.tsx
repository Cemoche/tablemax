import { type KeyboardEvent, type PointerEvent, useRef } from "react";
import { strings } from "../../lib/strings";
import {
  SPLIT_RATIO_DEFAULT,
  SPLIT_RATIO_MAX,
  SPLIT_RATIO_MIN,
  SPLIT_RATIO_STEP,
  type SplitDirection,
} from "../../stores/workspaces";

interface Props {
  direction: SplitDirection;
  /** The first pane's share of the split box (0 to 1). */
  ratio: number;
  /** The DOM id of the first pane, whose size the separator sets (`aria-controls`). */
  controls?: string;
  /** A new share for the first pane: the store clamps and rounds it. */
  onRatio: (ratio: number) => void;
}

const percent = (r: number) => Math.round(r * 100);
/** `r` within the split bounds, to the hundredth (no 0.55000001 from a key step). */
const bounded = (r: number) => Math.round(Math.min(SPLIT_RATIO_MAX, Math.max(SPLIT_RATIO_MIN, r)) * 100) / 100;

/**
 * The line between the two panes of a split workspace (spec §A.2, window splitter pattern):
 * drag it, or focus it and use the arrow keys (←/→ beside each other, ↑/↓ stacked) by
 * `SPLIT_RATIO_STEP`, Home / End for the bounds; a double click goes back to an even split.
 * `aria-valuenow` is the first pane's share in percent. Its box is the parent element: a drag
 * moves the share by the pointer's travel over the parent's width (or height).
 */
export function SplitSeparator({ direction, ratio, controls, onRatio }: Props) {
  const drag = useRef<{ from: number; ratio: number; size: number } | null>(null);
  const across = direction === "right";
  const [less, more] = across ? ["ArrowLeft", "ArrowRight"] : ["ArrowUp", "ArrowDown"];

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    const box = e.currentTarget.parentElement?.getBoundingClientRect();
    const size = box ? (across ? box.width : box.height) : 0;
    if (size <= 0) return;
    e.preventDefault();
    drag.current = { from: across ? e.clientX : e.clientY, ratio, size };
    const move = (ev: globalThis.PointerEvent) => {
      const d = drag.current;
      if (d) onRatio(d.ratio + ((across ? ev.clientX : ev.clientY) - d.from) / d.size);
    };
    const up = () => {
      drag.current = null;
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      document.body.style.removeProperty("cursor");
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
    document.body.style.cursor = across ? "col-resize" : "row-resize";
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    let to: number;
    if (e.key === less) to = ratio - SPLIT_RATIO_STEP;
    else if (e.key === more) to = ratio + SPLIT_RATIO_STEP;
    else if (e.key === "Home") to = SPLIT_RATIO_MIN;
    else if (e.key === "End") to = SPLIT_RATIO_MAX;
    else return;
    e.preventDefault();
    onRatio(bounded(to));
  };

  return (
    <div
      role="separator"
      aria-label={strings.workspace.resizePanes}
      aria-orientation={across ? "vertical" : "horizontal"}
      aria-controls={controls}
      aria-valuenow={percent(ratio)}
      aria-valuemin={percent(SPLIT_RATIO_MIN)}
      aria-valuemax={percent(SPLIT_RATIO_MAX)}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
      onDoubleClick={() => onRatio(SPLIT_RATIO_DEFAULT)}
      // A 1 px line with a wider grip on both sides; above the panes so its ring shows; placed
      // between them by CSS order (WorkspaceView orders the panes 0 and 2).
      className={`relative z-10 order-1 shrink-0 bg-sep outline-none focus-visible:focus-ring before:absolute hover:before:bg-accent/30 ${
        across
          ? "w-px cursor-col-resize before:inset-y-0 before:-left-1 before:-right-1"
          : "h-px cursor-row-resize before:inset-x-0 before:-top-1 before:-bottom-1"
      }`}
    />
  );
}
