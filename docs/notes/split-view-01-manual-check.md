# Split view étape 1 manual check (for a human)

Plan: `docs/superpowers/plans/2026-12-08-tablemax-split-view-01.md`, Task 6 (#268). Spec:
`docs/superpowers/specs/2026-12-08-tablemax-windowing-design.md`, part A. Epic #17.

**NOTHING in this list has been verified on a real display yet.** No agent that built the
feature (PRs #390, #389, #404, #407, #470) has a display: the code is covered by jsdom tests
only (focus, DOM order, scroll and WebKit button behaviour are simulated there). Every box
below is unticked on purpose. Tick them as you go and note what you saw.

Needs a specific setup:

- **macOS build required**: steps 21 and 22 (a button click does not focus the button in
  WebKit on macOS, the safety rule depends on it).
- **Screen reader required (Orca on Linux)**: steps 12, 17, 23, 24, 25 and 51 (17 also works without one, only the announcement needs it).
- **Another build required**: step 47 (a version without the split view).
- Everything else: Linux (Wayland), a PostgreSQL connection with a few tables (`users`,
  `orders`), started with `pnpm dev`.

Sources: the "Manual check (for a human)" lists of PR #389 (step 1), PR #407 (steps 2 to 4,
16 to 21, 23, 26 to 28, 30 to 33, 35, 48, 50, 52) and PR #470 (steps 5 to 15, 22, 24, 25, 29,
34, 38 to 43, 49, 50, 52), each step tagged with its original number, plus the Task 6 list of
the plan (steps tagged "plan": 36, 37, 44 to 47, 51). PRs #390 (store) and #404 (session) had
no manual list of their own. Nothing was dropped; steps are ordered by theme, with the safety
steps (focus and commits) in section D.

## A. Keymap (#389)

- [ ] 1. Settings > Keymap shows "Split pane" (`Ctrl+Shift+D`), "Next pane" (`F6`) and "Previous
  pane" (`Shift+F6`) in the global group. Changing one to a combination already in use is
  refused.

## B. Splitting and closing the split

- [ ] 2. (#407 1) **Split from the keyboard.** Open a table (users). Press `Ctrl+Shift+D`. A
  second pane appears on the right with a new "Query N" tab, its editor focused (type to
  check). The left pane still shows users and its grid did not reload (same scroll position).
  Its active capsule is now **outlined**, the right pane's active capsule is **filled**.
- [ ] 3. (#407 2) Type a few characters in Query N and **at once** press `Ctrl+Shift+D` again.
  One pane again, tab bar users then Query N. No tab closed, Query N active, what you typed is
  still there (same editor, caret kept).
- [ ] 4. (#407 3) `Ctrl+Shift+D` **inside the SQL editor** (cursor in the text): the split
  toggles and no character or line changes in the editor.
- [ ] 5. (#470 1) **Split button.** Open users. Hover the button at the right end of the tab bar
  (two columns): the tooltip says "Split Pane Right" with `Ctrl+Shift+D`. Click it: a second
  pane opens on the right with a new "Query N" tab, you can type in its editor at once, the
  users grid did not reload (same scroll position).
- [ ] 6. (#470 2) Each pane's bar now has the button, **filled and outlined** (not only a colour
  change), tooltip "Close Split Pane" with `Ctrl+Shift+D`. Type `select 1` in Query N, then
  click the **right** pane's button: one pane, tabs users then Query N, Query N active, the text
  still there.
- [ ] 7. (#470 3) Split again, type in Query N, click in the users grid (left pane focused),
  then click the **left** pane's button: one pane, **users** stays the tab shown, Query N is
  still in the bar with its text.
- [ ] 8. (#470 4) Keyboard: Tab to the button (two-tone focus ring around it), press Enter: it
  splits and the caret is in the new editor. Tab or Shift+Tab to the split button of either
  pane, press Space: the split closes, that pane's tab stays shown and the button keeps the
  focus.
- [ ] 9. (#470 5) Change the shortcut of "Split pane" in Settings: the tooltip shows the new key.
- [ ] 10. (#470 6) **Tab menu, split.** One pane, two tabs (users, Query 1). Right-click Query 1:
  the menu has "Split Right" before "Rename...". Choose it: Query 1 alone in a new right pane,
  focused, its text kept; users on the left.
- [ ] 11. (#470 12) **Palette, split.** `Ctrl+P`, type `>`. One pane: "Split Pane Right" (shows
  `Ctrl+Shift+D`) and "Split Pane Down" are listed; no "Close Split Pane", no "Move Tab to Other
  Pane". Choose "Split Pane Down": the new pane is **under** the first, the line between them
  is horizontal, the button's icon shows two rows.
- [ ] 12. (#470 21) **Screen reader (Orca).** On the split button: "Split view, toggle button,
  not pressed" / "pressed". Choosing "Split Pane Down" / "Split Pane Right" / "Close Split
  Pane" (button, palette or `Ctrl+Shift+D`): Orca says "Two panes, stacked" / "Two panes, side
  by side" / "One pane". Restarting with a saved split says nothing by itself.
- [ ] 13. (#470 13) Split: the palette lists "Close Split Pane" (`Ctrl+Shift+D`), "Focus Other
  Pane" (`F6`), "Move Tab to Other Pane" and the other direction ("Split Pane Right" when
  stacked, "Split Pane Down" side by side). "Split Pane Right" turns the stacked panes side by
  side: no tab added, nothing reloaded.
- [ ] 14. (#470 15) "Close Split Pane": one pane, the tab you were on stays shown and the focus
  is back in it (type, or press `Ctrl+I` in a table: it acts).
- [ ] 15. (#470 16) With no connection open (welcome screen), `>split` lists nothing.
- [ ] 16. (#407 13) **Stacked.** Panes named Top / Bottom, separator horizontal (up / down
  arrows), minimum height about 160 px. (Reachable now from the palette, step 11.)

## C. Separator

- [ ] 17. (#407 5) **Separator, keyboard.** Press Tab until the separator has focus. A two-tone
  focus ring shows around the line. Left / right arrows (up / down when stacked) move it by
  5 %, `Home` / `End` go to the bounds. With a screen reader (Orca): "Resize panes, separator"
  and the value are announced.
- [ ] 18. (#407 4) **Separator, mouse.** Drag the vertical line. It follows the pointer and stops
  at about 20 % / 80 %. Neither pane gets narrower than about 280 px; on the narrowest window
  with a wide sidebar both panes stay on screen (each at least half), nothing pushed out of
  view. Double-click the line: back to 50 / 50.

## D. Focus, shortcuts and the focused pane (safety)

- [ ] 19. (#407 6) **`F6` / `Shift+F6`.** Each press moves to the other pane. The focus lands in
  its content (the editor of a SQL tab, otherwise the table area) and the filled / outlined
  capsules swap. Without a split, `F6` does nothing.
- [ ] 20. (#407 12) **Click** anywhere in the unfocused pane (its grid, a tab, a gap of its tab
  bar): it becomes the focused pane, the focus is in it, the capsules swap.
- [ ] 21. (#407 12e) **macOS build.** Right pane focused with a pending row in each pane's
  table; click a grid button of the left pane (+ Row, Filters) then press `Cmd+S`: only the left
  table commits and the left capsule is filled. Same with the left pane's Back.
- [ ] 22. (#470 18) **macOS build.** Right pane focused with a pending row in each pane's table.
  Click the **left** pane's split button (it takes no focus on macOS): the split closes and the
  left pane's table is the tab shown; press `Cmd+S`: only that table commits. Split again, put a
  pending row in each table, right-click a left tab > "Move to Other Pane", then `Cmd+S`: only
  the moved table (now right, filled capsule) commits. Also click a grid button of the left
  pane (+ Row, Filters), then `Cmd+S`: only the left table commits.
- [ ] 23. (#407 12f) **Orca, reading order.** Split, then unsplit, then split again: Tab order
  and the screen reader's reading order follow the screen (Left pane before Right pane), and
  the panes are announced by name.
- [ ] 24. (#470 20) **Orca, reading order after "Move to Other Pane".** Split, then move the
  left pane's shown tab to the right with its menu, and back. Each time, walk with Tab from the
  sidebar: left pane's bar and content, the separator, then the right pane's bar and content
  (never right before left). Orca reads "Left pane" before "Right pane" in browse order too.
- [ ] 25. (#470 22) **Orca in the tab menu**: "Tab actions, menu", then each entry by name,
  "Move to Other Pane" included.
- [ ] 26. (#407 7) **`Ctrl+I` in each pane.** Open two tables, one per pane (click a table in
  the sidebar while the right pane is focused). `Ctrl+I`: one new row, only in the focused
  pane's grid. `F6`, `Ctrl+I`: one row in the other grid.
- [ ] 27. (#407 8) **`Ctrl+S` in each pane.** With a pending row in both tables, press
  `Ctrl+S`. Only the focused pane's table commits; the other keeps its pending row. `F6`,
  `Ctrl+S` commits that one.
- [ ] 28. (#407 12b) **Caret in one pane, action in the other, then `Ctrl+S`.** Caret in the
  right pane's SQL editor, left pane showing a table with a pending row and a second tab.
  **Middle-click** the left pane's second tab: it closes, the caret stays in the editor, the
  right capsule stays filled. Press `Ctrl+S`: the query's save (dialog), never a commit of the
  left table; its pending row is still there.
- [ ] 29. (#470 17) Pending row in users (left) and in orders (right), caret in the right pane.
  Right-click the users tab > "Move to Other Pane", then press `Ctrl+S`: users commits (it is the
  tab shown in the pane with the filled capsule), orders keeps its pending row. Do it again the
  other way round, and after "Move Tab to Other Pane" from the palette: `Ctrl+S` always commits
  the table of the pane with the filled capsule, never the other one.
- [ ] 30. (#407 9) `Alt+2` / `Alt+1` (Structure / Data) affect only the focused pane's table.
- [ ] 31. (#407 10) **Row details.** `Ctrl+Space` opens the row details panel in the focused pane
  only. `F6` moves it to the other pane. `Ctrl+Space` closes it (one press, not two).
- [ ] 32. (#407 11) `Ctrl+Tab` and the palette's **Next tab / Previous tab** cycle only through
  the focused pane's tabs.
- [ ] 33. (#407 12c) Right pane focused: open from the **sidebar** or the **palette** (`Ctrl+P`)
  a table already open in the left pane. The left pane becomes focused and, after the palette
  closes, the focus is in the left pane, not back in the right one.
- [ ] 34. (#470 19) Open the tab menu in the left pane, then press Escape: the focus is back on
  that tab and the left capsule is the filled one. Open the palette from the right pane,
  Escape: the focus is back in the right pane.
- [ ] 35. (#407 12g) With a pending row in both tables, `Ctrl+Shift+Backspace` in the left pane
  asks "Discard 1 pending change to public.users?" (its table named); `Ctrl+W` on the right one
  names the right table.
- [ ] 36. (plan) Open a table from the sidebar in each pane: a single click gives a preview tab
  per pane (italic), each pane keeps its own, opening another table replaces the preview of the
  focused pane only. A table already open in the other pane is activated there (no second tab).
- [ ] 37. (plan) The toolbar's **Discard**, **Preview** and **Commit** buttons, in each pane,
  act on the focused pane's table only (the pill and the window title follow the focused pane).

## E. Tab menu and moving tabs

- [ ] 38. (#470 7) **Keyboard.** Focus a tab of a pane with two tabs, press `Shift+F10` (or the
  menu key): the menu opens on "New tab". Down to "Move to Other Pane", Enter: the tab is at the
  end of the other pane, active, and the **focus is on that tab** in its new bar (press Enter
  or right arrow to check). Escape instead of Enter gives the focus back to the tab the menu
  came from.
- [ ] 39. (#470 8) A pane with a single tab: its menu has **no** "Move to Other Pane" (and no
  "Split Right" for the only tab of an unsplit workspace).
- [ ] 40. (#470 9) **Nothing is lost.** Left pane showing Query 1 with a long unsaved text,
  scrolled down, the caret in it. Its menu > "Move to Other Pane", then again from the right
  pane: each time the text, the scroll position and the caret's place are the same (no jump to
  the top). Same with users shown in a pane, a pending row added and the grid scrolled: after
  the move the pending row is there, the grid is at the same scroll position and did not reload
  (no flash). No question is asked.
- [ ] 41. (#470 14) Palette "Focus Other Pane": the filled / outlined capsules swap and you can
  type in the other pane at once. "Move Tab to Other Pane": the active tab goes to the other
  pane and keeps the focus (type in its editor at once). It is not listed when the focused pane
  has one tab.

## F. Nothing is lost (pending changes, running work)

- [ ] 42. (#470 10) Run a long query (`select pg_sleep(20)`) in a SQL tab, then move the tab
  with its menu, then close the split: "Running..." stays, the query ends normally, nothing was
  cancelled. Same while a table commits (a slow commit): the tab moves, the commit ends,
  "Close" is not in its menu meanwhile.
- [ ] 43. (#470 11) With a pending row in users **and** in orders (one per pane), close the
  split with the button: nothing is asked, both tabs are in the bar. Then `Ctrl+W` on users:
  "Discard 1 pending change to public.users?"; Cancel; show orders, `Ctrl+W`: it names
  public.orders.
- [ ] 44. (plan) Close the split with pending changes in both panes (button, `Ctrl+Shift+D`,
  palette): nothing lost, every pending change is still there on its tab.
- [ ] 45. (plan) With a split holding tabs with pending changes, switch database (PostgreSQL,
  `Ctrl+K`): the panes that keep tabs stay, nothing is lost or asked twice.

## G. Session, disconnected state

- [ ] 46. (plan) **Restart** the app with a split open (direction, share, focused pane, the
  tab shown in each pane): the layout is back, the focus rule holds on first paint (focus in
  the focused pane, the other pane's editor not focused), and nothing is announced by itself.
  Also with a stacked split.
- [ ] 47. (plan) **Previous version.** Open the same session with a build without the split
  view: all tabs are in one pane, the right one active.
- [ ] 48. (#407 12d) Disconnect (or restore a session without connecting) a split workspace:
  **one** Reconnect button, in the left pane.
- [ ] 49. (#470 23) Restart with a saved session and do not connect (or lose the connection):
  the split button, the tab menu's move and the palette entries still work, the tab bars
  follow, there is **one** Reconnect button (left pane), and no password or connect prompt
  appears because of them. Connect: both panes load their tabs. With #368: during
  "Reconnecting to ..." the entries still change the layout and the panes load when it is back.

## H. Looks

- [ ] 50. (#407 14, #470 24) **Themes.** Light and dark: the outlined capsule is clearly visible
  in both, the separator line and its hover tint show, the pressed split button's outline and
  fill are clearly visible, hover and focus ring too.
- [ ] 51. (plan) **Screen reader, names.** The panes are announced as "Left pane" / "Right pane"
  (or "Top pane" / "Bottom pane") and the separator as "Resize panes" with its value.
- [ ] 52. (#407 15, #470 24) **Interface size 90 % and 130 %** (Settings): the separator stays
  easy to grab, the minimums hold, nothing overflows the window at the default size, and the
  bar's right end (split button, tab list) stays on screen in each pane at the minimum window
  width.
