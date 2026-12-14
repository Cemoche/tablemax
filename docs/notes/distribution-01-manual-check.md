# Distribution 01 manual check (for a human)

Plan: `docs/superpowers/plans/2026-12-08-tablemax-distribution-01.md`. Task 16 completes this
file (Linux updates, Gatekeeper, the keychain, the Windows part); the sections below come from
the pull requests that could not be checked without the hardware.

**Nothing in this file has been verified on real hardware yet.** Tick the boxes as you go
and note what you saw.

## For a human with a Mac: every way of quitting asks first (#526)

Spec distribution decision 9: Dock ▸ Quit, Q in the app switcher, an Apple event `quit`, log
out, restart and shut down go through the same close gate as ⌘Q (session saved, the question
"Quit TableMax?" when changes are pending). CI on macOS only proves the AppKit mechanics
(`src-tauri/tests/macos_terminate.rs`): `terminate:` asks the method added to tao's
delegate, "cancel" and "later" work, Tauri's messages run while AppKit waits. That the
page's own answer (the webview's IPC) gets through while AppKit waits is reasoned, not
tested: step 3 is its proof. Nobody has clicked the Dock or logged out with it. CI ran on one
Mac only (arm64, macOS 26.7.2): please run the minimal subset on the **oldest supported macOS
(13.3)** and on an **Intel Mac** if you have them.

**Steps 2, 3, 6, 7 and 10 block the macOS publication** (plan Tasks 9–10): a failure there
means a quit that drops work or a smoke test that proves nothing. **Ten-minute subset**: 1, 2,
3, 5, 7, 8, 10, 14. The full pass adds the others (17 and 18 included).

After every step where TableMax quits: no "TableMax quit unexpectedly" report appears, then
or at the next launch (a crash on the way out would show one).

Setup: the built app (`pnpm tauri build`, or a CI DMG) in `/Applications`, started from the
Dock or Finder, **not** from a terminal for steps 9 to 12 (a terminal with a running process
interrupts a log out itself). One saved PostgreSQL connection with a table that has a
primary key. "A pending edit": a grid cell changed and not committed. For step 1 and step 13
start it from Terminal instead: `/Applications/TableMax.app/Contents/MacOS/tablemax`, to read
stderr.

- [ ] 1. **The hook is installed.** Started from Terminal, stderr has no line
  `tablemax: Dock ▸ Quit, Apple events and log out will quit without the close question`.
- [ ] 2. **Dock ▸ Quit, nothing pending.** Open a query tab, type `select 42`, at once
  right-click the Dock icon ▸ Quit: the app quits within about a second, without a question.
  Start it again: the tab and `select 42` are back.
- [ ] 3. **Dock ▸ Quit with a pending edit.** The question "Quit TableMax?" appears and the
  app stays. Wait 5 s: it is still there. **Cancel**: the window stays, the edit is still
  pending. Dock ▸ Quit again: asked again. **Discard and Quit**: the app quits. Start it
  again: the tabs are back, the edit is not.
- [ ] 4. **Dock ▸ Quit with a running query and an export.** Run `select pg_sleep(60)`, Dock
  ▸ Quit: the question mentions the running query; Cancel keeps it running. The same with an
  export of a large table in flight: the question mentions it; Discard and Quit leaves no
  `.tablemax-part` file next to the chosen file.
- [ ] 5. **App switcher.** With a pending edit: ⌘Tab, keep ⌘ down on TableMax, press Q: the
  same question, the app stays.
- [ ] 6. **AppleScript, nothing pending.** `osascript -e 'quit app "TableMax"'`: the app
  quits within a second or two, `osascript` prints nothing.
- [ ] 7. **AppleScript with a pending edit.** The same command: the question appears in
  front, the app stays. Note what `osascript` printed (expected: `User canceled. (-128)` or
  nothing). Discard and Quit: the app quits.
- [ ] 8. **Minimised or hidden.** Pending edit, ⌘M, then Dock ▸ Quit: the window comes back
  from the Dock, focused, with the question on it. The same after ⌘H (the app hidden).
  Without a pending edit, Dock ▸ Quit with the window minimised quits at once.
- [ ] 9. **Log out, nothing pending.** Apple menu ▸ Log Out…, confirm: the log out goes
  through; TableMax does not stop it. Log in, start TableMax: the tabs are back.
- [ ] 10. **Log out with a pending edit.** Apple menu ▸ Log Out…, confirm: TableMax comes to
  the front with "Quit TableMax?" and macOS stops the log out (note its exact message, for
  example "TableMax interrupted logout"). **Cancel**: you are still logged in, the edit is
  still pending. **Discard and Quit** instead: TableMax quits; the log out does not resume by
  itself (expected): log out again, it goes through.
- [ ] 11. **Restart and Shut Down with a pending edit.** As step 10: stopped, the question in
  front, nothing lost. Without a pending edit they go through (this really restarts / shuts
  down the Mac).
- [ ] 12. **Log out with the window minimised** and a pending edit: the window comes back with
  the question, the log out is stopped.
- [ ] 13. **A page that does not answer** (optional, `pnpm dev` from Terminal): right-click ▸
  Inspect Element, pause the script in the Sources tab, then Dock ▸ Quit. Within about 2 s
  the window closes and the app quits (stderr: `closed by the fallback`). Note it if the app
  stays instead: after 5 s it must at least come to the front and stay usable once resumed.
- [ ] 14. **⌘Q did not change**: steps 5, 8 and 12 of PR #517's list (⌘Q saves the session,
  asks with a pending edit, brings a minimised window back).
- [ ] 15. **Two windows** (once multi-window lands, Task 8): a pending edit in the second
  window only, Dock ▸ Quit: the first window closes, the second shows "Quit TableMax?";
  Cancel keeps it and the app.

- [ ] 16. **A native file dialog open.** Start an export: its Save dialog is a sheet on the
  window (rfd `beginSheetModalForWindow:`, opened from a Tauri task on the main thread; the
  main thread is not blocked). Then Dock ▸ Quit, once with nothing pending and once with a
  pending edit. What the code does: the page is asked at once. Nothing pending: the page
  confirms and the gate lets the window's close through; whether AppKit closes a window that
  has a sheet on it is AppKit's choice. If no window closed and no page asked within 5 s, the
  deadline cancels the quit and brings the window forward; the close stays let through in
  the gate, so after the dialog is dismissed, quitting again quits at once without a new
  question. With a pending edit: the page asks (its question sits under the sheet until the
  sheet is dismissed) and the quit is cancelled at once. Expected: no hang, and with a
  pending edit the question, never a quit without it. Note which case you saw.
- [ ] 17. **A commit in flight.** In `psql`: `BEGIN; LOCK TABLE <the table>;` (keep that
  session open). In TableMax edit a cell and commit: the commit blocks. Dock ▸ Quit: "Quit
  TableMax?" says that a commit is still running or its outcome is unknown, so quitting now
  may leave it applied or rolled back, and its button reads "Quit anyway". Cancel: the app
  stays. `ROLLBACK;` in `psql` afterwards.
- [ ] 18. **Dock ▸ Quit twice.** With a pending edit, Dock ▸ Quit, then Dock ▸ Quit again
  while "Quit TableMax?" is open: still one question, the app stays. **Discard and Quit**
  then quits.

Not covered on purpose: Force Quit and `kill` end the process without any handler, as on
every system; the session keeps its 1 s autosave.
