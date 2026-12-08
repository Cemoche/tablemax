import { create } from "zustand";
import { applyAutoLimit } from "../features/editor/autoLimit";
import type { Dialect } from "../lib/types";
import { useSettings } from "./settings";
import { useWorkspaces } from "./workspaces";

/**
 * The row limit of each SQL tab ("No limit ⌄" menu): the LIMIT its Run adds to SELECTs, or
 * none. A tab follows the settings (`autoLimitDefault` on: `autoLimitValue` rows; off: no
 * limit) until a limit is picked in its menu: that choice (rows, or null for No limit) is an
 * override, kept in the session snapshot (#37) and forgotten when the tab closes.
 */
interface AutoLimitState {
  /** Tabs whose limit was picked by hand: rows, or null for No limit. */
  override: Record<string, number | null>;
  setAutoLimit: (tabId: string, rows: number | null) => void;
}

export const useAutoLimit = create<AutoLimitState>((set) => ({
  override: {},
  setAutoLimit: (tabId, rows) => set((s) => ({ override: { ...s.override, [tabId]: rows } })),
}));

/** The limit the settings give a tab nobody picked one for. */
const defaultLimit = (autoLimitDefault: boolean, autoLimitValue: number): number | null =>
  autoLimitDefault ? autoLimitValue : null;

/** Effective row limit of a tab (null: none): its override, else the default from the settings. */
export function autoLimitOf(tabId: string): number | null {
  const picked = useAutoLimit.getState().override[tabId];
  if (picked !== undefined) return picked;
  const { autoLimitDefault, autoLimitValue } = useSettings.getState().settings;
  return defaultLimit(autoLimitDefault, autoLimitValue);
}

/** React hook form of `autoLimitOf`. */
export function useAutoLimitOf(tabId: string): number | null {
  const picked = useAutoLimit((s) => s.override[tabId]);
  const byDefault = useSettings((s) => defaultLimit(s.settings.autoLimitDefault, s.settings.autoLimitValue));
  return picked !== undefined ? picked : byDefault;
}

/** The fixed choices of the limit menu, besides No limit and the settings' value (#156). */
export const LIMIT_PRESETS: readonly number[] = [100, 500, 1000];

/**
 * The row counts the limit menu offers, ascending, once each: the presets, the settings'
 * value, and the tab's current limit (a value picked before the settings changed stays
 * listed, so the checked item is always there).
 */
export function limitMenuValues(settingValue: number, current: number | null): number[] {
  const all = new Set([...LIMIT_PRESETS, settingValue, ...(current === null ? [] : [current])]);
  return [...all].sort((a, b) => a - b);
}

/**
 * The texts a run of `stmts` sends: with `LIMIT <rows>` appended to the SELECTs when the tab
 * has a row limit (`autoLimitOf`); SQL Server gets `TOP (<rows>)`. Computed once per run
 * attempt; a confirmation shows and resends this exact array (Ruling R10: what is shown is
 * what runs).
 */
export function autoLimitTexts(tabId: string, stmts: { text: string }[], dialect: Dialect): string[] {
  const rows = autoLimitOf(tabId);
  if (rows === null) return stmts.map((s) => s.text);
  // `GO 1000` gives the same batch a thousand times in a row: it is read once.
  let last: { stmt: { text: string }; sent: string } | null = null;
  return stmts.map((stmt) => {
    if (last?.stmt !== stmt) last = { stmt, sent: applyAutoLimit(stmt.text, dialect, rows) };
    return last.sent;
  });
}

// Forget closed tabs.
useWorkspaces.subscribe((state) => {
  const override = useAutoLimit.getState().override;
  const ids = Object.keys(override);
  if (ids.length === 0) return;
  const open = new Set(state.workspaces.flatMap((w) => w.tabs.map((t) => t.id)));
  if (ids.some((id) => !open.has(id))) {
    useAutoLimit.setState({ override: Object.fromEntries(Object.entries(override).filter(([id]) => open.has(id))) });
  }
});
