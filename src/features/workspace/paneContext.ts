import { createContext, useContext } from "react";

/**
 * The pane a component is rendered in (split view, spec §A.2): `focused` is false under the
 * pane that is not focused, whose actions (`useAction`) then stay silent so a shortcut acts
 * once, in the focused pane. Outside any pane (toolbar, workspace view, app) the default
 * counts as focused, so nothing changes there.
 */
export const PaneContext = createContext<{ focused: boolean }>({ focused: true });

/** Is the pane this component is in the focused one (true outside any pane)? */
export function usePaneFocused(): boolean {
  return useContext(PaneContext).focused;
}
