# Split view étape 1 — known limits and candidate issues

Written by the last task of the plan (#268), from the bodies of PRs #390, #389, #404, #407 and
#470 (no review comment was left on the PRs themselves) and from a read of the merged code.
Open issues were searched on 2026-12-08 (`gh issue list --state open --search …`). Nothing was
filed by this task: the "To file" list is for the owner or the orchestrator.

## Known limits (by design, spec part A.3, étapes 2 and 3)

- Two panes at most; both on the same connection (a workspace is one connection).
- No drag and drop of tabs between panes, no tab reordering, no "Open in Other Pane" from the
  sidebar or the palette (the sidebar and the palette open in the focused pane).
- The same table cannot be open in both panes (a table open in the other pane is activated there).
- One toolbar, shared: Discard / Preview / Commit and the status pill follow the focused pane.
- A split on a connection without a SQL editor starts with an empty pane ("No tabs open"); an
  empty pane is folded back when the layout is saved or restored (#390, #404).
- Restoring a session now gives a workspace with tabs but no valid active tab its most recently
  used tab (a side effect of `normalizeSplit` in `restoreWorkspaces`, pinned by a test, #404).

## Decisions taken in the PRs (to contest if the owner disagrees)

- A tab moved to the other pane is pinned (no longer a preview tab) (#390).
- Merging two preview tabs when the split ends: the active one stays a preview, the other is
  pinned; nothing is closed (#390).
- The workspace notice shows under the first pane's tab bar; a disconnected split shows one
  Reconnect, in the first pane (#407).
- F6 is bound only while the workspace is split, so without a split the key is left to the system
  (#407).
- A disconnected or reconnecting workspace keeps every split entry: it is layout only (#470).
- Nothing is disabled: an entry that cannot act (move the only tab of a pane) is absent (#470).
- Two palette rows share the id `pane.split` ("Split Pane Right" / "Close Split Pane"); they are
  the two sides of one toggle and never listed together (#470).
- The README keymap rows leave the macOS column empty: `F6` and `Shift+F6` are the same everywhere
  (#389).

## Already covered by an open issue

- #430 (status messages are not live regions, several panels): the split announcement is a
  separate `aria-live` span, but the general problem is tracked there. It does not cover the
  remount below.
- #77 / #17: the epic and the feature; étapes 2 and 3 of the windowing spec are in the spec, not
  filed as issues yet (see "To file").

## To file (not found in the open issues)

1. **The workspace notice (`role="status"`) remounts when the two pane slots swap.** The notice is
   the `banner` of pane 0 (`WorkspaceView.tsx`) and the panes render in two keyed slots
   (`paneSlots.ts`); when "Move to Other Pane" swaps the slots, the notice moves to another
   `PaneView` and remounts, so a screen reader may read it again. Check with Orca (manual-check
   steps 24 and 25) and keep the notice in one place if it does.
2. **`ContextMenu` (`src/features/sidebar/ContextMenu.tsx`) has no disabled entries.** The split
   entries are hidden instead of disabled (the only tab of a pane has no "Move to Other Pane"),
   so a user cannot learn why an entry is missing. A disabled entry with a `softDisabled` reason
   would follow the repository rule for buttons.
3. **`SlotState.dom` is dead code** (`src/features/workspace/paneSlots.ts`): since #470 the slots
   render in DOM order, `dom` is always set to `slots` and only read as `prev.dom.includes(s)`.
   Remove the field and simplify `assignSlots`.
4. **The tab-list (**⌄**) path does not use the bar's `own()`.** Back, Forward, New tab and the
   split button take the focused pane first through `own()` so a click that moves no focus
   (WebKit on macOS) still acts from its own pane; choosing a tab in `TabList` relies only on
   `PaneView`'s capture-phase press handler. Verify on macOS (manual-check steps 21 and 22 with
   the tab list) and route it through `own()` if a click without a press is possible.
5. **Two palette rows share the id `pane.split`** (#470): any code that keys rows by id (tests,
   recents) sees a collision; give the "close" row its own id and keep the shortcut display.
6. **Split view étapes 2 and 3** (windowing spec A.3): tab drag and drop between panes, "Open in
   Other Pane", more than two panes, panes of two connections. Nothing is filed yet beyond the
   epic #17; the owner decides whether to open them now.
7. **No end-to-end check on a real display.** The whole feature is covered by jsdom tests only
   (focus, WebKit button behaviour, DOM order, scroll are simulated). The manual check in
   `docs/notes/split-view-01-manual-check.md` is the only evidence to come; a Playwright or
   Tauri-driver smoke of "split, type in one pane, Ctrl+S commits only that pane" would replace
   the most important steps.

## Not found as issues but not worth one

- `--text-2` on `--win` is asserted at 4.5:1 for the outlined capsule (`tokens.test.ts`); other
  uses of the outlined cue are not measured.
