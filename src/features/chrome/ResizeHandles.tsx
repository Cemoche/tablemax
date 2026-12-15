import type { MouseEvent } from "react";
import * as ipc from "../../lib/ipc";
import { isLinux } from "../../lib/platform";
import { hasSystemTitleBar, hasTrafficLights } from "../../lib/windowFrame";
import type { ResizeDirection } from "../../lib/types";
import { useChrome } from "../../stores/chrome";

/** Edges 4 px thick, corners 10 px square, above everything (dialogs included). */
const HANDLES: { dir: ResizeDirection; className: string }[] = [
  { dir: "North", className: "top-0 left-2.5 right-2.5 h-1 cursor-n-resize" },
  { dir: "South", className: "bottom-0 left-2.5 right-2.5 h-1 cursor-s-resize" },
  { dir: "West", className: "left-0 top-2.5 bottom-2.5 w-1 cursor-w-resize" },
  { dir: "East", className: "right-0 top-2.5 bottom-2.5 w-1 cursor-e-resize" },
  { dir: "NorthWest", className: "top-0 left-0 size-2.5 cursor-nw-resize" },
  { dir: "NorthEast", className: "top-0 right-0 size-2.5 cursor-ne-resize" },
  { dir: "SouthWest", className: "bottom-0 left-0 size-2.5 cursor-sw-resize" },
  { dir: "SouthEast", className: "bottom-0 right-0 size-2.5 cursor-se-resize" },
];

/**
 * Invisible grips along the edges and corners of the frameless window: a press starts a
 * native resize from that side (Rust `window_start_resize`). Not rendered:
 * - with the system title bar (native borders then: `hasSystemTitleBar`), or under the
 *   macOS traffic lights (the window keeps its decorations, so its borders: `hasTrafficLights`);
 * - while maximized (a maximized window has nothing to resize; the grips would take the
 *   presses along the screen edges);
 * - on Linux, where the Tauri runtime already gives undecorated windows a native 5 px
 *   resize border (tauri-runtime-wry `undecorated_resizing`, off while maximized).
 */
export function ResizeHandles() {
  const maximized = useChrome((s) => s.maximized);
  if (maximized) return null;
  return <ResizeGrips />;
}

/**
 * The grips themselves, with no store (the root error panel uses them too, #700): the caller
 * says whether the window is maximized. Same conditions as `ResizeHandles` otherwise.
 */
export function ResizeGrips() {
  if (hasSystemTitleBar() || hasTrafficLights() || isLinux()) return null;
  const start = (dir: ResizeDirection) => (e: MouseEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    void ipc.windowStartResize(dir)?.catch(() => {});
  };
  return (
    <>
      {HANDLES.map((h) => (
        <div key={h.dir} aria-hidden data-resize={h.dir} className={`fixed z-window-edge ${h.className}`} onMouseDown={start(h.dir)} />
      ))}
    </>
  );
}
