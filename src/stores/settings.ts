import { create } from "zustand";
import { SETTINGS_BOUNDS, cleanKeymap } from "../features/settings/bounds";
import { toAppError } from "../lib/errors";
import * as ipc from "../lib/ipc";
import { applyInterfaceScale, applyTheme } from "../lib/theme";
import type { Settings } from "../lib/types";

/** Mirrors `Settings::default()` in src-tauri/src/settings.rs. */
export const DEFAULT_SETTINGS: Settings = {
  version: 1,
  theme: "system",
  editorFontFamily: "",
  editorFontSize: 13,
  pageSize: 300,
  exactCountThreshold: 500_000,
  autoLimitDefault: false,
  autoLimitValue: 1000,
  keymap: {},
  interfaceScale: 1,
  dataFontSize: 13,
  useSystemTitleBar: false,
  updateCheck: "ask",
};

interface SettingsState {
  settings: Settings;
  loaded: boolean;
  /**
   * Message of the last failed load/update, an older update's included; cleared by the next
   * successful load or latest update (which stored every change shown).
   */
  error: string | null;
  /** Last value stored by the backend; what a failed update reverts to. */
  confirmed: Settings;
  /** Reads the saved settings, after the updates already asked. */
  load: () => Promise<void>;
  /**
   * Optimistic: applies `patch` at once, then the (clamped) value the backend stored. Sent
   * after the load and the updates asked before it.
   */
  update: (patch: Partial<Settings>) => Promise<void>;
  /** Font shortcuts: `delta` on the data and the editor font sizes, each within its bounds. */
  stepFontSizes: (delta: number) => Promise<void>;
}

/** The UI never trusts a keymap entry the backend or a caller did not validate. */
const cleaned = (s: Settings): Settings => ({ ...s, keymap: cleanKeymap(s.keymap) });

const clampTo = (key: "dataFontSize" | "editorFontSize", n: number) =>
  Math.min(SETTINGS_BOUNDS[key].max, Math.max(SETTINGS_BOUNDS[key].min, n));

// The load and the updates reach the backend one at a time, in order (#53): a load never
// reads the file under a save in flight, and an update asked before the load finishes (a
// font shortcut at startup) waits for it and lands on the loaded settings, never saving the
// defaults over the user's file. `latest` numbers the updates so a superseded one never
// overwrites the optimistic state of a newer one; `pending` holds the changes not stored
// yet, which the load puts back on top of what it read; `confirmed` is the last value the
// backend stored (a store field, so tests can reset it), which a failed latest update
// reverts to. After a failed load the settings shown are the defaults, not the user's:
// `loadFailed` makes the next update read the file again before it saves anything.
let latest = 0;
let pending: { seq: number; patch: Partial<Settings> }[] = [];
let queue: Promise<void> = Promise.resolve();
let loadFailed = false;

const enqueue = (run: () => Promise<void>): Promise<void> => {
  const done = queue.then(run);
  // A job that throws fails its own caller, never the jobs after it.
  queue = done.catch(() => {});
  return done;
};

/**
 * Tests only: forgets the queue, the pending changes and a failed load, so a test that
 * leaves a load hanging or failed does not change the next one.
 */
export function __resetSettingsQueueForTests(): void {
  queue = Promise.resolve();
  pending = [];
  loadFailed = false;
}

/** `stored` with the changes not stored yet on top: what to show once it is read. */
const withPending = (stored: Settings): Settings =>
  cleaned(pending.reduce<Settings>((s, p) => ({ ...s, ...p.patch }), stored));

export const useSettings = create<SettingsState>((set, get) => ({
  settings: DEFAULT_SETTINGS,
  loaded: false,
  error: null,
  confirmed: DEFAULT_SETTINGS,
  load: () =>
    enqueue(async () => {
      try {
        const stored = cleaned(await ipc.settingsGet());
        loadFailed = false;
        // Changes asked meanwhile stay on screen, on top of what was read; their updates send them next.
        const settings = withPending(stored);
        applyTheme(settings.theme);
        applyInterfaceScale(settings.interfaceScale);
        set({ settings, confirmed: stored, loaded: true, error: null });
      } catch (e) {
        loadFailed = true;
        set({ loaded: true, error: toAppError(e).message });
      }
    }),
  update: (patch) => {
    const seq = ++latest;
    pending.push({ seq, patch });
    const next = cleaned({ ...get().settings, ...patch });
    // Applies what `s` changes against the settings shown now (the zoom only when it moves).
    const show = (s: Settings) => {
      applyTheme(s.theme);
      if (s.interfaceScale !== get().settings.interfaceScale) applyInterfaceScale(s.interfaceScale);
    };
    show(next);
    set({ settings: next });
    return enqueue(async () => {
      try {
        if (loadFailed) {
          // The file was never read: read it now, or fail, rather than save over it what
          // is shown (the defaults with this change).
          const read = cleaned(await ipc.settingsGet());
          loadFailed = false;
          const shown = withPending(read);
          show(shown);
          set({ settings: shown, confirmed: read });
        }
        // What is shown when this update's turn comes: the loaded settings with every change
        // asked so far, an older failed one included (sent again).
        const stored = cleaned(await ipc.settingsSet(get().settings));
        pending = pending.filter((p) => p.seq > seq);
        set({ confirmed: stored });
        if (seq === latest) {
          show(stored);
          set({ settings: stored, error: null });
        }
      } catch (e) {
        const error = toAppError(e).message;
        if (seq === latest) {
          pending = [];
          const { confirmed } = get();
          show(confirmed);
          set({ settings: confirmed });
        }
        // An older update's failure shows too, until the newer update re-sending its change is stored.
        set({ error });
      }
    });
  },
  stepFontSizes: async (delta) => {
    // Before the load, or after a failed one, the sizes shown are the defaults: step from
    // the saved ones.
    if (!get().loaded) await queue;
    if (loadFailed) await get().load();
    const { dataFontSize, editorFontSize } = get().settings;
    const patch = {
      dataFontSize: clampTo("dataFontSize", dataFontSize + delta),
      editorFontSize: clampTo("editorFontSize", editorFontSize + delta),
    };
    if (patch.dataFontSize === dataFontSize && patch.editorFontSize === editorFontSize) return;
    await get().update(patch);
  },
}));
