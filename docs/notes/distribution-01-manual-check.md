# Distribution 01 manual check (for a human)

Plan: `docs/superpowers/plans/2026-12-08-tablemax-distribution-01.md`. Task 16 completes this
file (Linux updates, the keychain after an update, the Windows part); the sections below come
from the pull requests that could not be checked without the hardware.

**Nothing in this file has been verified on real hardware yet.** Tick the boxes as you go
and note what you saw.

## For a human with a Mac: install from the DMG, Gatekeeper, first launch, uninstall (#193)

Plan Task 9. CI builds the universal DMG (`.github/workflows/release.yml`, job `build-macos`,
artefact `tablemax-macos`) and runs `scripts/release-smoke-macos.sh` on two Macs: Apple
Silicon (`macos-latest`, macOS 26) and Intel (`macos-15-intel`, macOS 15). There the app is
checked (ad hoc signature, `lipo`, macOS 13.3 minimum, system libraries only), opened, shown,
captured and quit twice through close_gate (an AppleScript `quit`, the menu item): #526
step 6 below, with nothing pending, passes there on both. What CI cannot show: Gatekeeper's
dialogs for a download (a CI build carries no quarantine attribute; for a copy marked as
downloaded the runner only records that `spctl` rejects it and that macOS holds it without a
window, with nobody to click), macOS 13 and 14, a Finder drag, the uninstall.

The app is signed ad hoc (no Apple Developer ID) and not notarised, so Gatekeeper refuses
its first open after a download: expected; steps 4 and 5 are how a user gets past it on each
macOS version. Sources (checked on 2026-12-14 on Apple's pages; Context7 has no Apple
Gatekeeper documentation): the Mac User Guide "Open a Mac app from an unknown developer"
(`support.apple.com/guide/mac-help/mh40616`) for macOS 13, 14 and 15, Apple Support "Safely
open apps on your Mac" (`support.apple.com/102445`) and Apple's developer news "Updates to
runtime protection in macOS Sequoia" (2024-08-06): from macOS 15, "users will no longer be
able to Control-click to override Gatekeeper when opening software that isn't signed
correctly or notarized"; they go to System Settings ▸ Privacy & Security, whose "Open
Anyway" button stays for about an hour after the refused attempt.

**The DMG is published without these steps** (Task 10, #194, the coordinator's decision for
`v0.2.0-beta.1`): as "macOS (experimental)", signed ad hoc, not notarised, checked by
automated tests only. Steps 1, 3, 4, 5 and 7 are still the first human check: their results
and the exact dialog texts go into the README's macOS section (it gives the dialog texts in
general terms until then). **Ten-minute subset**: 1 to 5 and 7.
Note your Mac (Apple Silicon or Intel) and its macOS version first; one pass on macOS 13 or 14
and one on 15 or later cover both ways of step 5.

Setup: no TableMax in `/Applications` (remove an earlier one as in step 9).

- **Once a release with a DMG exists** (`v0.2.0-beta.1` or later), take the published DMG,
  as a user would: on the [Releases page](https://github.com/Cemoche/tablemax/releases),
  download `TableMax_<v>_universal.dmg` and `SHA256SUMS` of the same release **in Safari or
  Chrome** (so that the DMG is marked as downloaded), then `shasum -a 256 -c SHA256SUMS
  --ignore-missing` in their folder must print `TableMax_<v>_universal.dmg: OK`. This also
  checks the README's macOS section as written.
- **Before a release, or to test a pull request's build**: a CI artefact, as below.

CI artefact: take the DMG
only from a green Release run on a `Cemoche/tablemax` branch or tag, never from a run of a
fork's pull request (its content is not ours). Downloading an artefact needs a GitHub
sign-in, and artefacts expire after 14 days. Download it **in Safari or Chrome** (the run's
Summary ▸ Artifacts ▸ `tablemax-macos`) and unzip it with a double-click: a browser download
is marked as downloaded, as a user's would be. Then compare the DMG with the SHA-256 printed
in the run's summary ("SHA-256 of the DMG"): `shasum -a 256 TableMax_<v>_universal.dmg`. A
managed or company Mac may hide "Open Anyway" (an administrator's policy): note it and use
another Mac. `gh run download` does not mark it: then add the mark the way the smoke
test does, `xattr -w com.apple.quarantine "0083;$(printf %x "$(date +%s)");Safari;" TableMax_<v>_universal.dmg`.

- [ ] 1. **The download is marked.** `xattr -p com.apple.quarantine TableMax_<v>_universal.dmg`
  prints a value (`0083;…`). Without it Gatekeeper never asks and steps 4–5 prove nothing.
- [ ] 2. **The DMG opens.** Double-click it: a Finder window with TableMax and an Applications
  link, nothing else. Note any warning shown while it mounts (none expected).
- [ ] 3. **Install and check the copy.** Drag TableMax onto Applications, eject the DMG. In
  Terminal:
  - `xattr -p com.apple.quarantine /Applications/TableMax.app` prints a value (the copy kept
    the mark; if not, note it: step 4 will not happen);
  - `lipo -archs /Applications/TableMax.app/Contents/MacOS/tablemax` prints `x86_64 arm64`;
  - `codesign --verify --deep --strict /Applications/TableMax.app && echo valid` prints `valid`;
  - `codesign -dv /Applications/TableMax.app 2>&1 | grep -E 'Signature|TeamIdentifier'` prints
    `Signature=adhoc` and `TeamIdentifier=not set`;
  - `spctl --assess --type execute -v /Applications/TableMax.app` says `rejected` (expected:
    not notarised).
- [ ] 4. **First open: Gatekeeper refuses.** Double-click TableMax in Applications: a dialog,
  no TableMax window. **Copy its title, text and buttons exactly** (for the README). On macOS 15
  and later the text is confirmed by the CI screenshots: title "“TableMax” Not Opened", "Apple
  could not verify…", buttons Done and Move to Trash. On macOS 13 and 14, expected, to
  confirm: "“TableMax” can't be opened because Apple cannot check it for malicious software."
  Click Done or OK, never Move to Trash. A possible variant: "“TableMax” is damaged and can’t
  be opened": note it, never Move to Trash, and go to step 6.
- [ ] 5. **Open it anyway, within the hour after step 4.**
  - **macOS 13 Ventura and 14 Sonoma.** In Finder ▸ Applications (not Launchpad: it has no
    shortcut menu), Control-click TableMax ▸ Open: the dialog now has an **Open** button;
    click it: TableMax starts. Check the other way too, on a fresh install (step 9, then 1–4):
    System Settings ▸ Privacy & Security, Security section, **Open Anyway**, then **Open** in
    the dialog that comes back (note whether a password was asked).
  - **macOS 15 Sequoia and later.** First check the old way is gone: Control-click TableMax ▸
    Open shows the step 4 refusal again, with no Open button (note what it shows). Then System
    Settings ▸ Privacy & Security, Security section: a line saying TableMax was blocked (copy
    it) and **Open Anyway**; your login password (or Touch ID); the dialog comes back with
    **Open**: click it, TableMax starts.
  - Every version: from now on a double-click opens it without a question (saved as an
    exception). Note whether `xattr -p com.apple.quarantine /Applications/TableMax.app` still
    prints a value, and which.
- [ ] 6. **The README's shortcut** (a fallback only, scoped to the app, never `-r` on
  `/Applications`). Only for a DMG you downloaded from the project's Releases page (or a run of
  the project's own repository) and checked against its checksum: this skips Apple's malware
  check for TableMax only. Prefer Open Anyway. On a fresh install (step 9, then 1–3), before
  opening it: `xattr -dr com.apple.quarantine /Applications/TableMax.app`, then double-click:
  TableMax starts at once, no dialog, nothing about it in Privacy & Security.
- [ ] 7. **First launch.** The window shows within a few seconds, native traffic lights, the
  interface drawn (compare the CI screenshots, artefacts `tablemax-macos-screenshot-*`). On
  Apple Silicon, Activity Monitor's Kind column says **Apple** for TableMax (Intel would mean
  Rosetta, i.e. a missing arm64 slice). ⌘Q, then `ls ~/Library/Application\ Support/io.github.cemoche.tablemax/`
  lists `app.db`; start it again: the window comes back. Then run the #526 subset below on
  this install.
- [ ] 8. **Opened without moving it** (optional; what the README warns against). From a fresh
  marked DMG, double-click TableMax inside the DMG window and get past Gatekeeper as in step
  5. Note what happens and where it runs (`ps -axo command | grep -i '[t]ablemax'`): CI saw
  macOS run such a copy from an `AppTranslocation` folder, a read-only random path, where an
  update (Task 12) cannot replace it.
- [ ] 9a. **Update test (the Keychain).** Install build A, open a PostgreSQL connection and
  save its password. Quit, then install build B over it (another CI run, or the same version
  rebuilt: any new build). Connect: macOS must ASK again for access to the stored password
  (Keychain dialog; "Always Allow" works), and the password must not be lost (no new password
  prompt from TableMax itself). Note the dialog text.
- [ ] 9. **Uninstall.** Quit TableMax, drag `/Applications/TableMax.app` to the Bin. As on Linux
  and Windows, user data stays: note which of these exist afterwards (for the README):
  `~/Library/Application Support/io.github.cemoche.tablemax/`,
  `~/Library/Caches/io.github.cemoche.tablemax/`, `~/Library/WebKit/io.github.cemoche.tablemax/`,
  `~/Library/Saved Application State/io.github.cemoche.tablemax.savedState/`, and in Keychain
  Access the passwords of the service `dev.tablemax.app` (if you saved one). Deleting them all
  is a full uninstall; without that, a reinstall finds its connections and session again.
- [ ] 10. **The oldest supported macOS** (if you have one). On macOS 13.3 to 13.7, steps 1–7
  pass. On an older macOS, a double-click refuses with a message about the macOS version
  (note it) and nothing starts.

Keychain note: with ad hoc signing every new build is "another app" for the Keychain (its
designated requirement is the hash of that build), so macOS asks once per saved password
after each update. The passwords are kept (step 9a).

Not covered here: notarisation and a Developer ID signature (the project has no Apple
account), the keychain question after an update beyond step 9a (Task 16).

## For a human with a Mac: every way of quitting asks first (#526)

Spec distribution decision 9: Dock ▸ Quit, Q in the app switcher, an Apple event `quit`, log
out, restart and shut down go through the same close gate as ⌘Q (session saved, the question
"Quit TableMax?" when changes are pending). CI on macOS only proves the AppKit mechanics
(`src-tauri/tests/macos_terminate.rs`): `terminate:` asks the method added to tao's
delegate, "cancel" and "later" work, Tauri's messages run while AppKit waits; and (#585) the
whole chain with a real window that no page answers: its 2 s fallback closes it while AppKit
waits, the system is answered "terminate", the app exits with status 0, for a `terminate:`
and for a quit Apple event carrying the log out reason (`kAEReallyLogOut`, sent by the test
process to itself; the page is then told `systemRequest: true`). That the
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
  still pending. The question has one more sentence, after what would be lost (#585): "The
  log out, restart or shut down of macOS was stopped: once you have chosen, start it again."
  **Discard and Quit** instead: TableMax quits; the log out does NOT resume by itself
  (expected, as the sentence says): log out again, it goes through. Then Dock ▸ Quit with a
  pending edit: the question has no such sentence (it is the user's own Quit), nor with ⌘Q.
- [ ] 11. **Restart and Shut Down with a pending edit.** As step 10: stopped, the question in
  front with the same extra sentence, nothing lost. Without a pending edit they go through (this really restarts / shuts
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
