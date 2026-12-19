import { useEffect, useRef } from "react";
import { type MenuActionId, onMenuAction } from "./macosMenu";
import { isModalOpen } from "./shortcuts";
import { useSyncRef } from "./useSyncRef";

/**
 * Runs the handler of each action the macOS menu asks for (`onMenuAction`), as the action's
 * shortcut would: not over a modal dialog (the shortcut does nothing there either). One
 * handler per action of the menu, so an action added to the menu does not compile without
 * its handler.
 */
export function useMenuActions(handlers: Record<MenuActionId, () => void>): void {
  const latest = useRef(handlers);
  useSyncRef(latest, handlers);
  useEffect(() => {
    let live = true;
    let stop: (() => void) | undefined;
    void onMenuAction((id) => {
      if (!isModalOpen()) latest.current[id]();
    }).then((unlisten) => {
      if (live) stop = unlisten;
      else unlisten();
    });
    return () => {
      live = false;
      stop?.();
    };
  }, []);
}
