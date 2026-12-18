import { useEffect, useRef, useState } from "react";
import { useEffectiveShortcut } from "../../lib/keymap";
import { isMac } from "../../lib/platform";
import { isModalOpen, matchCombination } from "../../lib/shortcuts";
import { strings } from "../../lib/strings";
import { notifyModalOpen } from "../../lib/useModalFocus";
import { canRestoreTo, resolveOpener } from "../../lib/useRestoreFocus";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { guardFocusRestore } from "./focusActiveTab";
import { tabKindLabel, tabTitle, tabsByMru } from "./tabInfo";
import { useSyncRef } from "../../lib/useSyncRef";

/**
 * The keys (`KeyboardEvent.key`) of the modifiers a spec holds down while its key is
 * pressed again: Ctrl, Cmd (Meta) or Alt — Shift only selects the direction. `Mod` is Cmd
 * on macOS and Ctrl elsewhere.
 */
export function heldModifiers(spec: string, mac: boolean = isMac()): string[] {
  const held = new Set<string>();
  for (const m of spec.split("+").slice(0, -1)) {
    if (m === "Ctrl" || (m === "Mod" && !mac)) held.add("Control");
    else if (m === "Meta" || (m === "Mod" && mac)) held.add("Meta");
    else if (m === "Alt") held.add("Alt");
  }
  return [...held];
}

/**
 * `tab.next` (Ctrl+Tab by default) held opens the tabs in MRU order, selection on the 2nd
 * entry; each extra press advances, `tab.previous` (Ctrl+Shift+Tab) goes back; releasing
 * the held modifier activates; Escape cancels. Literally Ctrl on every platform (not
 * `Mod`), as in the plan's defaults. A combination with no modifier to hold (F6) switches
 * once per press, to the tab the list would have selected. Not while a modal is open: one
 * opening mid-hold cancels the switch, like the window losing the focus.
 */
export function TabSwitcher({ workspace }: { workspace: Workspace }) {
  const activateTab = useWorkspaces((s) => s.activateTab);
  const nextSpec = useEffectiveShortcut("tab.next");
  const prevSpec = useEffectiveShortcut("tab.previous");
  const [index, setIndex] = useState<number | null>(null);
  const indexRef = useRef<number | null>(null);
  const wsRef = useRef(workspace);
  useSyncRef(wsRef, workspace);
  const { id } = workspace;
  /** The modifier keys whose release activates the selection (those of the opening spec). */
  const heldRef = useRef<string[]>([]);
  /**
   * Where the focus was when the list opened, by the same handoff as the dialogs (#802): the
   * trigger of a popover the list closed, not that popover's own item.
   */
  const openerRef = useRef<Element | null>(null);

  useEffect(() => {
    const set = (i: number | null) => {
      indexRef.current = i;
      setIndex(i);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      // Repeats of a held combination are prevented (Tab would move the focus), never acted on.
      const fwd = matchCombination(e, nextSpec);
      const back = !fwd && matchCombination(e, prevSpec);
      const cur = indexRef.current;
      if (cur !== null && isModalOpen()) {
        set(null); // a modal opened mid-hold: the switch is off, its keys are the modal's
        return;
      }
      if (cur !== null) {
        if (fwd || back) {
          e.preventDefault();
          if (e.repeat) return;
          const n = tabsByMru(wsRef.current).length;
          set((cur + (fwd ? 1 : -1) + n) % n);
        } else if (e.code === "Escape") {
          e.preventDefault();
          set(null);
          // Cancelled: the focus a closed popover lost goes back to where it came from.
          const opener = openerRef.current;
          openerRef.current = null;
          const now = document.activeElement;
          if ((!now || now === document.body) && canRestoreTo(opener)) guardFocusRestore(() => opener.focus());
        }
        return;
      }
      if (!fwd && !back) return;
      if (isModalOpen()) return;
      e.preventDefault();
      if (e.repeat) return;
      const tabs = tabsByMru(wsRef.current);
      const n = tabs.length;
      if (n < 2) return;
      const target = fwd ? 1 : n - 1;
      heldRef.current = heldModifiers(fwd ? nextSpec : prevSpec);
      // Nothing held to release: no list to cycle (index and heldRef stay unused), switch now.
      if (heldRef.current.length === 0) activateTab(id, tabs[target].id);
      else {
        // Its list is drawn over the page: no menu or popover stays open beside it.
        openerRef.current = resolveOpener();
        notifyModalOpen();
        set(target);
      }
    };
    const onKeyUp = (e: KeyboardEvent) => {
      const cur = indexRef.current;
      if (cur === null || !heldRef.current.includes(e.key)) return;
      const tab = tabsByMru(wsRef.current)[cur];
      set(null);
      // Not behind a modal opened mid-hold.
      if (tab && !isModalOpen()) activateTab(id, tab.id);
    };
    const cancel = () => set(null);
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", cancel);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", cancel);
    };
  }, [id, activateTab, nextSpec, prevSpec]);

  if (index === null) return null;
  const tabs = tabsByMru(workspace);
  return (
    <div className="pointer-events-none fixed inset-0 z-modal flex items-center justify-center">
      <ul
        role="listbox"
        aria-label={strings.workspace.tabSwitcherLabel}
        className="pointer-events-auto max-h-96 w-80 overflow-y-auto rounded-md border border-border bg-surface py-1 shadow-lg"
      >
        {tabs.map((t, i) => (
          <li
            key={t.id}
            role="option"
            aria-selected={i === index}
            className={`flex items-center justify-between gap-2 px-3 py-1 ${
              i === index ? "bg-surface-2 text-fg" : "text-muted"
            }`}
          >
            <span className={`truncate ${t.kind === "table" && t.preview ? "italic" : ""}`}>
              {tabTitle(t, workspace)}
            </span>
            <span className="shrink-0 text-xs">{tabKindLabel(t)}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
