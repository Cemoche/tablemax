# Frontend rules (`src/`)

Stack: React 19, TypeScript, Zustand 5 (stores in `src/stores/`), Tailwind 4, Glide Data
Grid (canvas), CodeMirror 6, icons from `lucide-react` (plus our own SVGs). Feature code
lives in `src/features/<area>/`: `chrome` (toolbar, status pill, window controls, open
connections column, tooltips), `backup` (the Back Up Database window `BackupDialog`, mounted by
`WorkspaceView` on `useChrome().requestBackup(workspaceId)` when the workspace's connection can
back up; `backupForm.ts`: the form, what is hidden or off and why, the request;
`backupPrefs.ts`: the choices remembered per connection, never the tables; the command, the
tool and the file are the backend's: the page sends no path), `connections`, `diagram` (the ER diagram tab, plan `2026-12-08-tablemax-er-diagrams-01.md`: `useSchemaGraph` reads the schema on a dedicated session, `model.ts` / `useDiagramModel.ts` build the model in slices, `layout.ts` runs in a Web Worker (`layout.worker.ts`, `runLayout.ts`), `scene.ts` / `draw.ts` / `canvasSurface.ts` draw one canvas with no React update per frame, `DiagramCanvas.tsx` is the interactive area and its keys (`spatialNav.ts`), `DiagramPanel.tsx` the Tables panel, `find.ts` find and neighbours, `svg.ts` / `png.ts` / `ExportMenu.tsx` the export; per-tab state in `stores/diagramGraphs.ts` and `stores/diagramViews.ts`, positions in `stores/diagramLayouts.ts`; names are data: text nodes, never markup), `editor`, `grid`, `palette` (Open anything),
`safety`, `settings`, `updates` (the question of the second launch, the update dialog and its
warning before the restart; `stores/updates.ts`; every request is the backend's: the page only
calls the `update_*` commands and shows the release notes as plain text, never as markup or a
link), `sidebar`, `structure`, `transfer` (progress and the transfer center of exports and imports, the export window `ExportDialog` and the CSV import window `ImportCsvDialog` hosted once by `TransferDialogs` and opened through `useTransfers().openExport` / `openImport` (one at a time; the import window asks the backend for the file first and forgets it on close unless an import holds it); `stores/transfers.ts` holds them per application, progress coalesced to one store update per 250 ms, a bounded history of finished jobs; names, paths and errors are data: text nodes cut with `tipIfCut`, never a link), `workspace` (tab bar, tab content).
The UI follows the redesign spec `docs/superpowers/specs/2026-10-19-tablemax-ui-redesign-design.md`
(its dated amendments record what was built).

## Strings

- Every user-visible string (labels, buttons, placeholders, aria labels, messages) comes
  from `src/lib/strings.ts`. No literal UI text in components. The UI language is English;
  strings are centralized for a future translation.
- Tests may import `strings` instead of repeating the wording.

## Colors and theme

- Colors only through the design tokens in `src/styles/tokens.css` (spec §5.1), exposed to
  Tailwind by the `@theme inline` block of `src/index.css` (`bg-content`, `bg-side`,
  `bg-pill`, `text-text-2`, `border-sep`, `bg-accent-strong`, `bg-swatch-3-tint`,
  `text-swatch-3-icon`, `bg-tag-prod-bg`…; `bg-surface`, `text-muted`, `border-border` are
  older aliases). No hex, `rgb()` or Tailwind palette colors (`blue-500`…) in components.
- A new color = a token in `tokens.css` (dark and light values) + a `--color-*` line in
  `src/index.css`. Text tokens keep ≥ 4.5:1 on their backgrounds in both themes
  (`src/styles/tokens.test.ts` checks the pairs it draws).
- Accent fills: `bg-accent-strong` + `text-accent-contrast`, never an opaque `bg-accent`
  (white is 4.0:1 there). Same for danger (#128): a destructive button is
  `bg-danger-strong` + `text-danger-contrast`, never `bg-danger`
  (`src/styles/accentText.test.ts` checks both, #107).
- Accent or danger as a text colour (links, error messages, destructive labels, an icon
  coloured through `text-*`): `text-accent-text` / `text-danger-text`, never `text-accent` /
  `text-danger` (under 4.5:1 on some backgrounds); the canvas reads `--accent-text` /
  `--danger-text` too. `--accent` and `--danger` stay for tints (`bg-accent/30`), focus rings,
  borders and outlines (`src/styles/textColor.test.ts` checks it, #129). A new background
  under these texts goes into the lists of `tokens.test.ts`.
- One base text colour per class string: Tailwind 4 orders same-property utilities by
  name, so `.text-text` / `.text-icon` beat `.text-danger-text` whatever the class order.
  A coloured variant of a shared style uses its colourless base (`btnBase`,
  `buttonBaseClass`, `iconButtonBase`) plus one colour (`textColor.test.ts` checks it).
  The same for widths (#589): one base `w-*` per class string, so a fixed-width field of the
  connection form is `fieldBaseClass` plus its width, never `fieldClass` (which holds `w-full`).
- Canvas code (the grid) reads tokens at runtime: see `src/features/grid/gridTheme.ts`.
- Focus rings (#135): one two-tone ring, `outline-none focus-visible:focus-ring` (outside the
  control) or `outline-none focus-visible:focus-ring-inset` (inside it: list rows, tabs,
  toolbar and menu items, fields, anything a scrolling or `overflow-hidden` parent would cut);
  `focus-within:` / `has-[:focus-visible]:` work too. The utilities (`src/index.css`) draw a
  2 px `--accent` outline plus a `--focus-ring-inner` band (black / white), 3:1 on every
  background (`tokens.test.ts`). Never an `outline-*`, `ring-*` or border colour under a focus
  variant, nor an `outline-none` without the ring, and every `<button>`, `<input>`, `<select>`,
  `<textarea>`, `<a href>` or tab stop draws it through its className (literal or constant;
  `src/styles/focusRing.test.ts`, exceptions in its `ALLOWED` / `UNRINGED_ALLOWED`). Native
  checkboxes: `accent-accent-control`, not `accent-accent`. The grid draws the same band
  inside its `--cell-focus` ring (`drawFocusInnerBand`).
- Live regions (#430): status text that appears or changes after an action (loading, empty,
  "Connecting…", a result count, an inline success line) goes through `<StatusText>`
  (`features/chrome/StatusText.tsx`, `role="status"`, polite): the region stays mounted and is
  filled after mount, because a region mounted together with its text is not announced. Errors
  the user must act on now are `role="alert"`. Never `aria-live` on a large container, and never
  announce every tick of a progress counter: announce milestones (start, every 25 %, end).
- Sizes follow spec §5.2 at 100 %; the interface size is the webview's native zoom
  (`interfaceScale`), never CSS scaling. Zoom moves `devicePixelRatio` (1.3 at 130 %): a canvas
  draws at that exact ratio, its backing store in whole device pixels (the diagram's
  `backingStore`; Glide through `patches/glide-data-grid-exact-pixel-ratio.patch`, #853: exact
  ratio, last partial pixel row / column filled, blits only by whole device pixels). The patch is
  pinned to Glide 6.0.3: a Glide bump fails `pnpm install` until it is carried over, and
  `src/features/grid/gridPixelRatio.test.ts` and `tests/layout/gridPixelRatio.spec.ts` fail without it.

## Tooltips

- No native `title`. A control declares its hint with `{...tip(label, shortcut)}` from
  `src/lib/tooltip.ts` (one `TooltipLayer` shows it), or `tipIfCut(name)` for text that
  may be truncated. The shortcut text comes from the live keymap
  (`formatShortcut(useEffectiveShortcut(id))`), never written by hand.
- An off button with a tooltip uses `softDisabled(off, onClick)` from
  `src/lib/softDisabled.ts` (aria-disabled), not native `disabled`, so WebKitGTK still shows
  its tooltip (#110); style it with `aria-disabled:` variants.

## Stacking (z-index)

- One scale, in `src/index.css`: `z-popover` (40) < `z-modal` (50) < `z-modal-popover` (60, context
  menus: above the dialog they open from) < `z-confirm` (70, a question over a dialog or a
  menu, and the connection prompts) < `z-toast` (75) < `z-system` (80, the window's close
  question: `<ConfirmDialog system>`) < `z-tooltip` (90) < `z-window-edge` (100). A layer opened
  from another is ABOVE it by layer, never by a bigger number. The shared primitives
  (ConfirmDialog, ContextMenu, GridContextMenu, MenuButton, TooltipLayer, ResizeHandles) carry
  their layer: their users add none.
- Escape in a modal (#426): the TOPMOST open modal owns it, wherever the focus is. A dialog never
  listens for Escape itself: it passes `onEscape` to `useModalFocus(ref, fallback, onEscape)`
  (`useFocusTrap(ref, active, onEscape)`), which runs one document listener for the top trap, once
  per press; a busy dialog's handler does nothing and the press is still consumed. A menu or
  popover inside a modal keeps its own Escape only on its element (React `onKeyDown`, prevent or
  stop) or in the capture phase (a document listener registered after the trap opened never sees
  the key; an open `role="menu"` is left the key). The top is the last OPENED trap, not the one
  drawn on top (an async `z-modal` opened over a `z-confirm` gets the key), and a nested dialog
  mounted in the same commit as its parent becomes the top (its effect runs first: the parent is).
- A new dialog uses `z-modal`, a toolbar or page popover `z-popover`, a nested question
  `z-confirm`. A raw `z-50` / `-z-10` / `z-[n]` / `z-(--x)` / inline `zIndex` / CSS `z-index` is
  refused by `src/styles/zIndex.test.ts`, except the LOCAL cases of its allow-list (a sticky
  header, a drag handle inside a pane: each with its reason, none ever compared with an
  overlay) and the Glide portal in `index.html`. The allow-list has no LEGACY part any more (#708).
- Decisions (#708, #743). The Open anything palette is a dialog: `z-modal`. A context menu is
  dismissed by any outside press, Escape and Tab, and ALSO by any dialog opening: every
  transient overlay (context menus, popovers, menu buttons' lists) calls
  `useDismissOnModalOpen` (`src/lib/transientOverlay.ts`), which listens to `onModalOpen`
  (fired by `useFocusTrap`, so by every `useModalFocus` dialog and the palette; the tab switcher
  fires it with `notifyModalOpen`). A new menu or popover uses it. It closes without moving the
  focus (the dialog holds it) and registers a focus handoff: the dialog's `useRestoreFocus`
  (and the palette) read the opener with `resolveOpener()`, which swaps a menu item that is
  about to vanish for the element the menu took the focus from. Tooltips hide on any key press
  and on a press; an SQL completion closes on `onModalOpen`; an open grid cell editor (Glide's
  portal, 9999) is cancelled the same way (`DataGrid`). CodeMirror's `.cm-tooltip` (500) and
  `.cm-panels` (300), and Glide's overlay portal (9999), are inside the editor and the grid and
  sit above every layer on purpose, as the editors they belong to. The cell editor and the
  focus after it are not verified in a real window. The #425 acceptance "ConfirmDialog over Quick Look / Settings" is asserted by layer
  (`src/styles/stackingOrder.test.tsx`, `zLayer`); jsdom has no layout, so the visual check stays
  manual.

## Keyboard shortcuts

- Every shortcut is an action of the registry `src/lib/keymapRegistry.ts`: id, scope
  (`global`, `tableTab`, `queryTab`, `editor`, `filterBar`, `connectionList`), default,
  alternates, macOS default. Bind it with `useAction(id, handler)` from `src/lib/keymap.ts`;
  never match keys by hand for a reassignable shortcut.
- A new action: its entry in the registry, its label in `strings.keymap`, its id at the end
  of `src/lib/keymap-actions.json` **and** of `KEYMAP_ACTION_IDS` in
  `src-tauri/src/settings.rs` (both sides test their list against that file). A §5.3 row is
  pinned by `src/lib/shortcutParity.test.ts`.
- The macOS application menu is data shared with Rust: labels, accelerators and the action each
  item sends are in `src/lib/macos-menu.json` (read by `src/lib/macosMenu.ts` and by
  `src-tauri/src/menu.rs`, which test each other's lists). An item sends `menu-action` with
  either a keymap action id or one of `PAGE_COMMAND_IDS` (commands of the page that have no
  shortcut, such as `updates.check`); the menu has no "Close Window" item (⌘W is the tab's).
- No Ctrl+Alt default off macOS (it is AltGr there). A shortcut never steals a key from a
  text field or the editor when that is not its scope; a focus region marked
  `data-shortcut-scope` makes its scope's actions win inside it.

## IPC (frontend ↔ Rust)

- Call the backend only through `src/lib/ipc.ts`: one function per Tauri command, names
  mirroring `src-tauri/src/commands.rs`. No `invoke()` anywhere else.
- Wire types live in `src/lib/types.ts`, a hand-written mirror of the Rust serde types
  (camelCase on the wire). Change both sides together and update
  `src/lib/types.shape.test.ts`, which pins the shapes.
- A rejected call carries an `AppError { kind, message }`: normalize it with `toAppError`
  from `src/lib/errors.ts`, and branch on `kind`, not on free text (except the helpers
  already in `errors.ts`).
- Secrets typed by the user go to the backend once and are never stored in a store,
  `localStorage` or logs. A password field is a `<SecretInput>`
  (`src/features/connections/SecretInput.tsx`), never an `<input type="password">`: a
  controlled input copies its value into the markup (`src/styles/secretInput.test.ts`, #372).

## Tests

- Vitest + Testing Library (`jsdom`, setup in `src/test/setup.ts`); test files sit next to
  the code: `Foo.tsx` → `Foo.test.tsx`, `bar.ts` → `bar.test.ts`.
- Mock the backend with `vi.mock("../../lib/ipc")` (path relative to the test) and
  `vi.mocked(ipc.someCommand).mockResolvedValue(...)`; reset with `vi.resetAllMocks()` in
  `beforeEach`. Reset Zustand stores with `useX.setState(...)`.
- Prefer user-level queries (`getByRole`, `getByLabelText`) and `userEvent`.
- Run: `pnpm test` (all) or `pnpm test src/features/grid` (one folder); `pnpm lint` for tsc.

## UI behaviour

- Never block the UI: long work is an async IPC call with a visible pending state and,
  for queries, a cancel action.
- The app loads no remote content (fonts, images, scripts): everything ships in the bundle.
