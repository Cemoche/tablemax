import { useEffect } from "react";
import * as ipc from "../../lib/ipc";
import { hasTrafficLights } from "../../lib/windowFrame";
import { onWindowResized } from "../../lib/windowResize";
import { useChrome } from "../../stores/chrome";

/** Asks Rust whether the window is maximized and stores it (a failure keeps the last value). */
function refreshMaximized() {
  void ipc
    .windowIsMaximized()
    ?.then((m) => useChrome.getState().setMaximized(m === true))
    .catch(() => {});
}

/** Asks Rust whether the window is in full screen and stores it (a failure keeps the last value). */
function refreshFullscreen() {
  void ipc
    .windowIsFullscreen()
    ?.then((f) => useChrome.getState().setFullscreen(f === true))
    .catch(() => {});
}

/** Maximizes or restores the window and stores the new state. */
export function toggleMaximize() {
  void ipc
    .windowToggleMaximize()
    ?.then((m) => useChrome.getState().setMaximized(m === true))
    .catch(() => {});
}

/**
 * Keeps `useChrome().maximized` in step with the window: at mount, then after each resize
 * (maximize or restore from the desktop: snapping, keyboard, the system title bar). Under
 * the macOS traffic lights, `useChrome().fullscreen` too: entering and leaving full screen
 * resize the window, and the last resize event comes once the state has changed.
 */
export function useTrackMaximized() {
  useEffect(() => {
    const lights = hasTrafficLights();
    const refresh = () => {
      refreshMaximized();
      if (lights) refreshFullscreen();
    };
    refresh();
    let unlisten: (() => void) | null = null;
    let live = true;
    void onWindowResized(refresh).then((u) => {
      if (live) unlisten = u;
      else u();
    });
    return () => {
      live = false;
      unlisten?.();
    };
  }, []);
}
