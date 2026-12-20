import { type KeyboardEvent as ReactKeyboardEvent, type ReactNode, useEffect, useId, useRef, useState } from "react";
import * as ipc from "../../lib/ipc";
import {
  KEYMAP_ACTIONS,
  type KeymapActionId,
  type ShortcutScope,
  type BuiltinKeyOwner,
  builtinKeyAnywhere,
  builtinKeyFor,
  conflictAnywhere,
  conflictFor,
  defaultShortcuts,
  effectiveShortcuts,
  isActionListed,
  isValidShortcut,
  sameCombination,
  sameCombinations,
  textFieldKeyFor,
  useEffectiveShortcut,
  withCombination,
  withoutCombination,
} from "../../lib/keymap";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { useModalFocus } from "../../lib/useModalFocus";
import type { Settings, ThemeSetting } from "../../lib/types";
import { useFlags } from "../../stores/flags";
import { useSettings } from "../../stores/settings";
import { type CheckOutcome, useUpdates } from "../../stores/updates";
import { StatusText } from "../chrome/StatusText";
import { engineOffers, useWorkspaces } from "../../stores/workspaces";
import {
  INTERFACE_SCALE_PERCENTS,
  type NumericSettingKey,
  SETTINGS_BOUNDS,
  isValidFontFamily,
  parseBounded,
  scalePercent,
} from "./bounds";
import { formatShortcut, isMac } from "../../lib/platform";
import { installLayoutTracker, keyPressOf } from "../../lib/shortcuts";
import { useSyncRef } from "../../lib/useSyncRef";
import { BackupToolsSection } from "./BackupToolsSection";

const S = strings.settings;
const focusRing = "outline-none focus-visible:focus-ring";
/** Fields and the section list: the ring inside them, over the field's border. */
const focusRingInset = "outline-none focus-visible:focus-ring-inset";
const input = `h-7 rounded-md border border-pill-border bg-search px-2 text-text placeholder:text-text-2 aria-invalid:border-danger ${focusRingInset}`;
const button = `h-7 shrink-0 rounded-md border border-pill-border bg-btn px-3 text-text hover:bg-seg-sel ${focusRing}`;
const smallButton = `h-6 shrink-0 rounded-md border border-pill-border bg-btn px-2 text-sm text-text hover:bg-seg-sel ${focusRing}`;
const hint = "text-sm text-text-2";

const THEMES: { value: ThemeSetting; label: string }[] = [
  { value: "system", label: S.themeSystem },
  { value: "light", label: S.themeLight },
  { value: "dark", label: S.themeDark },
];

type SectionId = keyof typeof S.sections;
const SECTIONS: SectionId[] = ["general", "table", "editor", "fonts", "backupTools", "keymap"];

/** The Keymap groups, in this order: where a shortcut acts. */
const SCOPES: ShortcutScope[] = ["global", "tableTab", "filterBar", "queryTab", "editor", "connectionList"];

/**
 * One line of a section: the label column (right-aligned; empty for a note under the line
 * above), then the control and its notes.
 */
function Row({
  label,
  labelFor,
  labelId,
  children,
}: {
  label?: string;
  labelFor?: string;
  labelId?: string;
  children: ReactNode;
}) {
  return (
    <div className="grid grid-cols-[11rem_minmax(0,1fr)] items-start gap-x-4">
      {label === undefined ? (
        <span aria-hidden="true" />
      ) : labelFor ? (
        <label htmlFor={labelFor} className="pt-1 text-right text-text-2">
          {label}
        </label>
      ) : (
        <span id={labelId} className="pt-1 text-right text-text-2">
          {label}
        </span>
      )}
      <div className="flex min-w-0 flex-col items-start gap-1">{children}</div>
    </div>
  );
}

/** A titled group of rows inside a section. */
function Group({ title, children }: { title?: string; children: ReactNode }) {
  const id = useId();
  return (
    <section aria-labelledby={title ? id : undefined} className="flex flex-col gap-3">
      {title && (
        <h3 id={id} className="font-semibold">
          {title}
        </h3>
      )}
      {children}
    </section>
  );
}

/**
 * Integer field: typing only edits a draft; Enter or blur saves it when it is a whole number
 * within the bounds. An invalid draft shows an inline error, saves nothing and is kept on blur
 * so it can be fixed. Escape reverts the draft (and does not close the dialog).
 */
function NumberField({ field, label, describedBy }: { field: NumericSettingKey; label: string; describedBy?: string }) {
  const value = useSettings((s) => s.settings[field]);
  const update = useSettings((s) => s.update);
  const [draft, setDraft] = useState<string | null>(null);
  const id = useId();
  const { min, max } = SETTINGS_BOUNDS[field];
  const text = draft ?? String(value);
  const invalid = draft !== null && parseBounded(field, draft) === null;
  const commit = () => {
    if (draft === null) return;
    const n = parseBounded(field, draft);
    if (n === null) return;
    setDraft(null);
    if (n !== value) void update({ [field]: n } as Partial<Settings>);
  };
  const described = [invalid ? `${id}-error` : null, describedBy ?? null].filter(Boolean).join(" ");
  return (
    <Row label={label} labelFor={id}>
      <input
        id={id}
        type="text"
        inputMode="numeric"
        className={`${input} w-36`}
        value={text}
        aria-invalid={invalid}
        aria-describedby={described || undefined}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
          else if (e.key === "Escape" && draft !== null) {
            // Reverts the draft only; the dialog's own Escape (on the document) must not fire.
            e.stopPropagation();
            setDraft(null);
          }
        }}
        onBlur={commit}
      />
      {invalid && (
        <p id={`${id}-error`} className="text-danger-text">
          {S.range(min, max)}
        </p>
      )}
    </Row>
  );
}

/**
 * Font family: edited as a draft and saved on Enter or blur, only when it matches the safe
 * font grammar; invalid or half-typed text (`"Fira`) shows an inline error and is never sent.
 */
function FontFamilyField() {
  const value = useSettings((s) => s.settings.editorFontFamily);
  const update = useSettings((s) => s.update);
  const [draft, setDraft] = useState<string | null>(null);
  const id = useId();
  const text = draft ?? value;
  const invalid = draft !== null && !isValidFontFamily(draft.trim());
  const commit = () => {
    if (draft === null) return;
    const next = draft.trim();
    if (!isValidFontFamily(next)) return;
    setDraft(null);
    if (next !== value) void update({ editorFontFamily: next });
  };
  return (
    <Row label={S.fontFamily} labelFor={id}>
      <input
        id={id}
        type="text"
        className={`${input} w-full`}
        value={text}
        placeholder={S.fontFamilyPlaceholder}
        aria-invalid={invalid}
        aria-describedby={invalid ? `${id}-error` : undefined}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
        }}
        onBlur={commit}
      />
      {invalid && (
        <p id={`${id}-error`} className="text-danger-text">
          {S.fontFamilyInvalid}
        </p>
      )}
    </Row>
  );
}

const MODIFIER_CODES = /^(Control|Shift|Alt|Meta|OS)(Left|Right)$/;

/**
 * The canonical spec of a keydown ("Mod+Shift+K"), its key named as the shortcuts match it
 * (`keyPressOf`: the character the layout types when it names a shortcut, else the
 * position, and US positions on a non-Latin layout; Shift that typed a punctuation
 * character is that character's, not a modifier);
 * Mod is Ctrl on Linux/Windows and Meta on macOS (Ctrl stays Ctrl there). A key with no
 * name in the grammar yields a spec without a key (the caller reports it as invalid).
 */
function specFromEvent(e: KeyboardEvent, mac: boolean): string {
  const { key, shift } = keyPressOf(e);
  const mods: string[] = [];
  if (mac ? e.metaKey : e.ctrlKey) mods.push("Mod");
  if (mac ? e.ctrlKey : false) mods.push("Ctrl");
  if (!mac && e.metaKey) mods.push("Meta");
  if (e.altKey) mods.push("Alt");
  if (shift) mods.push("Shift");
  return [...mods, key].join("+");
}

/** Who keeps a built-in key, as `shortcutConflict` / `shortcutCollision` name it. */
const BUILTIN_OWNERS: Record<BuiltinKeyOwner, string> = {
  clipboard: S.clipboardKeysOwner,
  grid: S.gridKeysOwner,
  editor: S.editorKeysOwner,
};

/**
 * One action of the Keymap section: each of its combinations (the main one, then its
 * alternates) is a button that records a new one in its place, the others kept (#156); Reset
 * brings every default back.
 */
function KeyboardRow({
  id,
  label,
  ownerName,
}: {
  id: KeymapActionId;
  label: string;
  /** How a refusal names the action that holds a combination (`KeymapSection`). */
  ownerName: (other: KeymapActionId) => string;
}) {
  const keymap = useSettings((s) => s.settings.keymap);
  const update = useSettings((s) => s.update);
  /** The combination being recorded (its index in the row), or null. */
  const [recording, setRecording] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const keymapRef = useRef(keymap);
  useSyncRef(keymapRef, keymap);
  /** The change buttons, to give the focus back after a combination is removed (#432). */
  const changeButtons = useRef<(HTMLButtonElement | null)[]>([]);
  // The recording listener lives across renders: it reads the latest naming.
  const ownerNameRef = useRef(ownerName);
  useSyncRef(ownerNameRef, ownerName);
  const combos = effectiveShortcuts(id, keymap);
  const overridden = Object.prototype.hasOwnProperty.call(keymap, id) && !sameCombinations(combos, defaultShortcuts(id));
  // A saved binding another action now uses as well (a default added later, #90), else a
  // built-in key (#149, #41: the grid's, the editor's, copy and paste), on any of the
  // action's combinations (#156): flagged on its button, never rewritten behind the user's back.
  const owners: ((spec: string) => string | null)[] = [
    (spec) => {
      const other = conflictFor(id, spec, keymap);
      return other !== null ? ownerName(other) : null;
    },
    (spec) => {
      const builtin = builtinKeyFor(id, spec);
      return builtin !== null ? BUILTIN_OWNERS[builtin] : null;
    },
  ];
  let collision: string | null = null;
  let collidingAt = -1;
  for (const owner of overridden ? owners : []) {
    collidingAt = combos.findIndex((spec) => owner(spec) !== null);
    if (collidingAt >= 0) {
      collision = owner(combos[collidingAt]);
      break;
    }
  }
  const collisionId = useId();
  // The custom combinations a text field edits with (#377): they act outside text fields
  // only (`always`), or not in them on the layouts where AltGr types there (`layout`).
  const fieldKeys = (kind: "always" | "layout") =>
    overridden ? combos.filter((spec) => textFieldKeyFor(id, spec) === kind) : [];
  const alwaysField = fieldKeys("always");
  const layoutField = fieldKeys("layout");
  const noteId = useId();
  const layoutNoteId = useId();
  const keysText = (specs: string[]) => specs.map((spec) => formatShortcut(spec)).join(", ");

  useEffect(() => {
    if (recording === null) return;
    const at = recording;
    // Installed before this listener: a press is named with the layout script it shows (#131).
    installLayoutTracker();
    // Capture phase on the document: nothing else (the dialog's Escape, global shortcuts) sees the key.
    const onKey = (e: KeyboardEvent) => {
      if (MODIFIER_CODES.test(e.code) || e.key === "Dead" || e.key === "Process") return;
      const bare = !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
      if (e.code === "Tab" && bare) {
        setRecording(null); // focus navigation: let the browser move on
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      e.stopImmediatePropagation();
      if (e.repeat) return;
      if (e.code === "Escape" && bare) {
        setRecording(null);
        setError(null);
        return;
      }
      const spec = specFromEvent(e, isMac());
      if (!isValidShortcut(spec)) {
        setError(S.shortcutInvalid);
        return;
      }
      const current = keymapRef.current;
      const other = conflictAnywhere(id, spec, current);
      if (other !== null) {
        setError(S.shortcutConflict(ownerNameRef.current(other)));
        return;
      }
      const builtin = builtinKeyAnywhere(id, spec);
      if (builtin !== null) {
        setError(S.shortcutConflict(BUILTIN_OWNERS[builtin]));
        return;
      }
      // Another combination of this action, on either platform.
      const list = effectiveShortcuts(id, current);
      if ([isMac(), !isMac()].some((mac) => list.some((s, i) => i !== at && sameCombination(s, spec, mac)))) {
        setError(S.shortcutConflict(strings.keymap[id]));
        return;
      }
      setRecording(null);
      setError(null);
      if (list[at] !== undefined && sameCombination(spec, list[at])) return;
      void update({ keymap: withCombination(current, id, at, spec) });
    };
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, [recording, id, update]);

  // Same rule as recording: the defaults (with the alternates) come back only if no other
  // action uses one of them now.
  const reset = () => {
    const next = { ...keymap };
    delete next[id];
    const other =
      effectiveShortcuts(id, {})
        .map((spec) => conflictAnywhere(id, spec, next))
        .find((o) => o !== null) ?? null;
    if (other !== null) {
      setError(S.shortcutConflict(ownerName(other)));
      return;
    }
    setError(null);
    void update({ keymap: next });
  };

  // A combination goes on its own (#432); the last one leaves the action with no shortcut
  // (an empty entry, not an absent one); Reset is the way back to the defaults.
  const remove = (at: number) => {
    const next = withoutCombination(keymap, id, at);
    if (next === keymap) return;
    setError(null);
    setRecording(null);
    void update({ keymap: next });
    // The row keeps one button per combination: focus the one now in the removed one's place.
    const focusAt = Math.max(0, Math.min(at, combos.length - 2));
    requestAnimationFrame(() => changeButtons.current[focusAt]?.focus());
  };

  return (
    <li className="flex flex-col gap-1 py-1">
      <div className="flex items-center justify-between gap-4">
        <span className="min-w-0">{label}</span>
        <span className="flex items-center gap-2">
          <span className="flex flex-wrap justify-end gap-1">
            {combos.length === 0 && (
              <button
                ref={(el) => {
                  changeButtons.current[0] = el;
                }}
                type="button"
                aria-label={S.setShortcutFor(label)}
                {...tip(S.changeShortcutHint)}
                className={smallButton}
                onClick={() => {
                  setError(null);
                  setRecording(0);
                }}
                onBlur={() => {
                  setRecording(null);
                  setError(null);
                }}
              >
                {recording === 0 ? S.recording : <span className="text-text-2">{S.noShortcut}</span>}
              </button>
            )}
            {combos.map((spec, i) => (
              // One group per position: the main combination, then each alternate.
              <span key={i} className="flex items-center gap-0.5">
              <button
                ref={(el) => {
                  changeButtons.current[i] = el;
                }}
                type="button"
                aria-label={S.changeShortcutFor(label, formatShortcut(spec))}
                // The combination the collision note is about (#41), and the text-field notes (#377).
                aria-describedby={
                  error
                    ? undefined
                    : [
                        i === collidingAt && collision ? collisionId : null,
                        alwaysField.includes(spec) ? noteId : null,
                        layoutField.includes(spec) ? layoutNoteId : null,
                      ]
                        .filter((x) => x !== null)
                        .join(" ") || undefined
                }
                {...tip(S.changeShortcutHint)}
                className={smallButton}
                onClick={() => {
                  setError(null);
                  setRecording(i);
                }}
                onBlur={() => {
                  setRecording(null);
                  setError(null);
                }}
              >
                {recording === i ? (
                  S.recording
                ) : (
                  <kbd
                    className={`font-mono ${i === collidingAt && collision ? "underline decoration-danger decoration-wavy" : ""}`}
                  >
                    {formatShortcut(spec)}
                  </kbd>
                )}
              </button>
              <button
                type="button"
                aria-label={S.removeShortcutFor(label, formatShortcut(spec))}
                {...tip(S.removeShortcutHint)}
                className={smallButton}
                onClick={() => remove(i)}
              >
                <span aria-hidden="true">×</span>
              </button>
              </span>
            ))}
          </span>
          {overridden && (
            <button
              type="button"
              aria-label={S.resetShortcutFor(label)}
              className={smallButton}
              onClick={reset}
            >
              {S.resetShortcut}
            </button>
          )}
        </span>
      </div>
      {error && (
        <p role="alert" className="text-danger-text">
          {error}
        </p>
      )}
      {collision && !error && (
        <p id={collisionId} role="status" className="text-sm text-danger-text">
          {S.shortcutCollision(collision)}
        </p>
      )}
      {alwaysField.length > 0 && !error && (
        <p id={noteId} role="status" className={hint}>
          {S.textFieldKeyNote(keysText(alwaysField))}
        </p>
      )}
      {layoutField.length > 0 && !error && (
        <p id={layoutNoteId} role="status" className={hint}>
          {S.textFieldKeyLayoutNote(keysText(layoutField))}
        </p>
      )}
    </li>
  );
}

/** Theme, interface size, font sizes and the editor font (spec §2.2). */
function FontsSection() {
  const settings = useSettings((s) => s.settings);
  const update = useSettings((s) => s.update);
  const themeId = useId();
  const sizeId = useId();
  const increase = formatShortcut(useEffectiveShortcut("font.increase"));
  const decrease = formatShortcut(useEffectiveShortcut("font.decrease"));
  return (
    <>
      <Group>
        <Row label={S.theme} labelId={`${themeId}-label`}>
          <div
            role="radiogroup"
            aria-labelledby={`${themeId}-label`}
            aria-describedby={`${themeId}-hint`}
            className="flex min-h-7 flex-wrap items-center gap-x-4 gap-y-1"
          >
            {THEMES.map((t) => (
              <label key={t.value} className="flex items-center gap-1.5">
                <input
                  type="radio"
                  name="theme"
                  value={t.value}
                  checked={settings.theme === t.value}
                  onChange={() => void update({ theme: t.value })}
                  className={focusRing}
                />
                {t.label}
              </label>
            ))}
          </div>
          <p id={`${themeId}-hint`} className={hint}>
            {S.themeSystemHint}
          </p>
        </Row>
        <Row label={S.interfaceSize} labelFor={sizeId}>
          <select
            id={sizeId}
            value={String(scalePercent(settings.interfaceScale) / 100)}
            aria-describedby={`${sizeId}-hint`}
            onChange={(e) => void update({ interfaceScale: Number(e.target.value) })}
            className={`${input} w-36`}
          >
            {INTERFACE_SCALE_PERCENTS.map((p) => (
              <option key={p} value={String(p / 100)}>
                {S.interfaceSizeOption(p)}
              </option>
            ))}
          </select>
          <p id={`${sizeId}-hint`} className={hint}>
            {S.interfaceSizeHint}
          </p>
        </Row>
      </Group>
      <Group>
        <NumberField field="dataFontSize" label={S.dataFontSize} describedBy={`${sizeId}-keys`} />
        <NumberField field="editorFontSize" label={S.editorFontSize} describedBy={`${sizeId}-keys`} />
        <Row>
          <p id={`${sizeId}-keys`} className={hint}>
            {S.fontSizeKeysHint(increase, decrease)}
          </p>
        </Row>
        <FontFamilyField />
      </Group>
    </>
  );
}

/**
 * Every shortcut, grouped by where it acts; each can be changed or reset (spec §5.3). The
 * actions of a feature no engine of this build offers are left out (`isActionListed`); their
 * combinations stay taken, and a refusal names their owner as a later feature, not the action.
 */
function KeymapSection() {
  const flags = useFlags();
  const workspaces = useWorkspaces((s) => s.workspaces);
  const listed = KEYMAP_ACTIONS.filter((a) => isActionListed(a.id, (cap) => engineOffers(cap, flags, workspaces)));
  const shown = new Set(listed.map((a) => a.id));
  const ownerName = (other: KeymapActionId) => (shown.has(other) ? strings.keymap[other] : S.reservedKeysOwner);
  return (
    <>
      {SCOPES.map((scope) => {
        const actions = listed.filter((a) => a.scope === scope);
        if (actions.length === 0) return null;
        return <KeymapGroup key={scope} title={S.scopes[scope]} actions={actions} ownerName={ownerName} />;
      })}
    </>
  );
}

function KeymapGroup({
  title,
  actions,
  ownerName,
}: {
  title: string;
  actions: typeof KEYMAP_ACTIONS;
  ownerName: (other: KeymapActionId) => string;
}) {
  const id = useId();
  return (
    <div role="group" aria-labelledby={id} className="flex flex-col">
      <h3 id={id} className="mb-1 font-semibold">
        {title}
      </h3>
      <ul className="flex flex-col divide-y divide-grid-sep">
        {actions.map((a) => (
          <KeyboardRow key={a.id} id={a.id} label={a.label} ownerName={ownerName} />
        ))}
      </ul>
    </div>
  );
}

/**
 * General → Updates: the automatic check ("auto" checked; "ask" and "off" not; a change
 * answers the question of the second launch too), Check Now, and when the last check was.
 * An update found opens the update dialog over the settings.
 */
function UpdatesGroup() {
  const U = strings.updates;
  const policy = useSettings((s) => s.settings.updateCheck);
  const update = useSettings((s) => s.update);
  const lastCheck = useUpdates((s) => s.status?.lastCheck ?? null);
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<CheckOutcome | null>(null);
  useEffect(() => {
    void useUpdates
      .getState()
      .loadStatus()
      .catch(() => {});
  }, []);
  const checkNow = async () => {
    setChecking(true);
    setResult(null);
    try {
      setResult(await useUpdates.getState().checkNow({ dialog: false }));
    } finally {
      setChecking(false);
    }
  };
  const said = checking ? U.checking : result?.kind === "upToDate" ? U.upToDate(result.version) : null;
  return (
    <Group title={U.group}>
      <Row>
        <label className="flex h-7 items-center gap-2">
          <input
            type="checkbox"
            checked={policy === "auto"}
            aria-describedby="settings-update-check-hint"
            onChange={(e) => {
              useUpdates.getState().dismissQuestion();
              void update({ updateCheck: e.target.checked ? "auto" : "off" });
            }}
            className={focusRing}
          />
          {U.autoCheck}
        </label>
        <p id="settings-update-check-hint" className={hint}>
          {U.autoCheckHint}
        </p>
      </Row>
      <Row>
        <div className="flex flex-wrap items-center gap-3">
          <button type="button" className={button} onClick={() => void checkNow()}>
            {U.checkNow}
          </button>
          <span className={hint}>
            {lastCheck === null ? U.neverChecked : U.lastChecked(new Date(lastCheck).toLocaleString())}
          </span>
        </div>
        <StatusText text={said} className={hint} />
        {result?.kind === "failed" && (
          <p role="alert" className="break-words text-sm text-danger-text">
            {U.checkFailed(result.message)}
          </p>
        )}
      </Row>
    </Group>
  );
}

function SectionContent({
  section,
  version,
  shown,
  focusHeading,
}: {
  section: SectionId;
  version: string | null;
  shown: boolean;
  focusHeading: boolean;
}) {
  const settings = useSettings((s) => s.settings);
  const update = useSettings((s) => s.update);
  switch (section) {
    case "general":
      return (
        <>
          <Group>
            <Row label={S.window}>
              <label className="flex h-7 items-center gap-2">
                <input
                  type="checkbox"
                  checked={settings.useSystemTitleBar}
                  aria-describedby="settings-system-title-bar-hint"
                  onChange={(e) => void update({ useSystemTitleBar: e.target.checked })}
                  className={focusRing}
                />
                {S.systemTitleBar}
              </label>
              <p id="settings-system-title-bar-hint" className={hint}>
                {S.systemTitleBarHint}
              </p>
            </Row>
          </Group>
          <UpdatesGroup />
          <Group title={S.about}>
            <p>
              {S.version}: {version ?? S.versionUnknown}
            </p>
            <p>{S.license}</p>
            <p>
              {S.repository}: {S.repositoryUrl}
            </p>
          </Group>
        </>
      );
    case "table":
      return (
        <Group>
          <NumberField field="pageSize" label={S.pageSize} />
          <NumberField field="exactCountThreshold" label={S.exactCount} />
        </Group>
      );
    case "editor":
      return (
        <Group>
          <Row label={S.queries}>
            <label className="flex h-7 items-center gap-2">
              <input
                type="checkbox"
                checked={settings.autoLimitDefault}
                onChange={(e) => void update({ autoLimitDefault: e.target.checked })}
                className={focusRing}
              />
              {S.autoLimit}
            </label>
          </Row>
          <NumberField field="autoLimitValue" label={S.autoLimitValue} />
        </Group>
      );
    case "fonts":
      return <FontsSection />;
    case "backupTools":
      return <BackupToolsSection shown={shown} focusHeading={focusHeading} />;
    case "keymap":
      return <KeymapSection />;
  }
}

/**
 * Modal settings editor (spec §2.2 / §5.3, Task 11): the sections on the left as a
 * vertical tablist (one Tab stop; ↑ / ↓, Home / End move and show), the selected one on
 * the right. Valid changes are saved through the settings store at once (the font family
 * and numbers on Enter or blur; the interface size zooms the window at once).
 */
export function SettingsDialog({ onClose, initialSection }: { onClose: () => void; initialSection?: SectionId }) {
  const dialogRef = useRef<HTMLDivElement>(null);
  // Tab stays inside, even after a press on the background; the hidden sections stay
  // mounted (their drafts survive a switch) and are skipped.
  // Escape is the topmost modal's, even when the focus left the dialog.
  useModalFocus(dialogRef, undefined, onClose);
  const error = useSettings((s) => s.error);
  const [version, setVersion] = useState<string | null>(null);
  const [section, setSection] = useState<SectionId>(initialSection ?? "general");
  const closeRef = useRef<HTMLButtonElement>(null);
  const domId = useId();
  const tabId = (s: SectionId) => `${domId}-tab-${s}`;
  const panelId = (s: SectionId) => `${domId}-panel-${s}`;

  useEffect(() => {
    // Opened on a section: that section's own heading takes the focus (it does, when shown).
    if (!initialSection) closeRef.current?.focus();
    let live = true;
    ipc
      .appVersion()
      .then((v) => live && setVersion(v))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, []);

  const onTabKeyDown = (e: ReactKeyboardEvent) => {
    const i = SECTIONS.indexOf(section);
    const next =
      e.key === "ArrowDown"
        ? SECTIONS[(i + 1) % SECTIONS.length]
        : e.key === "ArrowUp"
          ? SECTIONS[(i - 1 + SECTIONS.length) % SECTIONS.length]
          : e.key === "Home"
            ? SECTIONS[0]
            : e.key === "End"
              ? SECTIONS[SECTIONS.length - 1]
              : null;
    if (!next) return;
    e.preventDefault();
    setSection(next);
    document.getElementById(tabId(next))?.focus();
  };

  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="settings-title"
        className="flex h-[min(36rem,85vh)] w-[46rem] max-w-[90vw] flex-col overflow-hidden rounded-xl border border-pill-border bg-content text-text shadow-lg"
      >
        <div className="flex h-12 shrink-0 items-center justify-between border-b border-sep bg-win px-4">
          <h2 id="settings-title" className="font-semibold">
            {S.title}
          </h2>
          <button ref={closeRef} type="button" className={button} onClick={onClose}>
            {S.close}
          </button>
        </div>
        {error && (
          <p role="alert" className="shrink-0 border-b border-sep px-4 py-2 text-danger-text">
            {S.saveFailed(error)}
          </p>
        )}
        <div className="flex min-h-0 flex-1">
          <div
            role="tablist"
            aria-label={S.sectionsLabel}
            aria-orientation="vertical"
            className="flex w-44 shrink-0 flex-col gap-0.5 overflow-y-auto border-r border-sep bg-side p-2"
          >
            {SECTIONS.map((s) => (
              <button
                key={s}
                id={tabId(s)}
                type="button"
                role="tab"
                aria-selected={section === s}
                aria-controls={panelId(s)}
                tabIndex={section === s ? 0 : -1}
                onClick={() => setSection(s)}
                onKeyDown={onTabKeyDown}
                className={`h-8 shrink-0 truncate rounded-md px-3 text-left hover:bg-seg-sel aria-selected:bg-sel aria-selected:font-medium ${focusRingInset}`}
              >
                {S.sections[s]}
              </button>
            ))}
          </div>
          {/* Every section stays mounted, the others hidden: a draft (even an invalid one,
              kept so it can be fixed) survives a switch. */}
          {SECTIONS.map((s) => (
            <div
              key={s}
              id={panelId(s)}
              role="tabpanel"
              aria-labelledby={tabId(s)}
              hidden={section !== s}
              className="flex min-h-0 min-w-0 flex-1 flex-col gap-6 overflow-y-auto px-6 py-5"
            >
              <SectionContent section={s} version={version} shown={section === s} focusHeading={s === initialSection} />
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
