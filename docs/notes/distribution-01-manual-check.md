# Distribution 01 manual check (for a human)

Plan: `docs/superpowers/plans/2026-12-08-tablemax-distribution-01.md`. Three parts, by who
can do them: **Linux (the owner)**, **a human with a Mac**, **a human with a Windows PC**.
The Mac sections written by the macOS tasks come first; the rest was added by Task 16.

**Nothing in this file has been verified on real hardware yet.** Tick the boxes as you go
and note what you saw. What CI already proves is said at the start of each part, so that a
box here is only what CI cannot see: the end-to-end update runs (`update-e2e.yml`) replace
the app with a feed served on `127.0.0.1` and a throwaway key, in a debug build with a test
hook, never through the dialog and never from a real release.

## Linux (the owner)

CI: `Update e2e / linux` updates a debug AppImage 0.0.1 to 0.0.2 from a local signed feed
and refuses a 0.0.2 signed by another key (#198). Not covered: the real release, the dialog,
the `.deb`.

- [ ] L1. **AppImage, real update, N to N+1.** Needs two published releases with the update
  feed: install N (an AppImage of the first release that has Updates, by hand: older ones
  cannot update themselves), start it. Settings → General → Updates → **Check Now**: the
  dialog "A new version of TableMax is available" names N+1 and N, shows the release notes as
  plain text (no formatting, no links). **Install Update**: a progress bar, then **Restart to
  Update**; TableMax restarts as N+1 (Settings → General shows the version) and the
  AppImage file is the N+1 one. With a table tab holding an unsaved change, **Restart to
  Update** first lists it and installs nothing until you confirm; **Cancel** keeps everything.
  Note how long the restart took and whether the tabs came back.
- [ ] L2. **AppImage in a read-only folder.** Put N in a folder you cannot write to and
  check: the dialog gives the reason ("TableMax cannot replace its AppImage…") and no
  **Install Update** button.
- [ ] L3. **`.deb` announces the version, installs nothing.** `sudo apt install` the N
  `.deb`, **Check Now**: the dialog names N+1, shows the release page address as selectable
  text and **Copy Download Link** (paste it somewhere: `…/releases/tag/vN+1`), no
  **Install Update** button; nothing was downloaded (no new file in `~/Downloads`, no
  traffic to the asset host if you watch with `ss` or a proxy).
- [ ] L4. **What is sent.** With the default setting (Ask), start TableMax for the first
  time and watch its network (for example `strace -f -e trace=connect -o log tablemax`, or
  your firewall's log): no connection to GitHub at the first launch. At the second launch the
  question "Check for updates automatically?" appears once; Escape closes it; the next
  launch asks again. **Don't Check**: no more question, no request until **Check Now**.
  **Check Now** makes one request to `github.com` (then its CDN) and none other.
- [ ] L5. **Auto.** Choose **Check Automatically**, restart: within about 15 s one request;
  restart again at once: none (a check at most every 24 h); the "Last checked" date is the
  first check's.
- [ ] L6. **A refused package.** (Only with a test feed: `scripts/update-e2e.sh` shows how
  to make one.) A feed signed by another key: the dialog shows an error with **Try Again**,
  nothing is installed.

## For a human with a Mac: the menu, the window and the keys (Tasks 7 and 8)

CI: the menu's content and keys are unit tests (`menu_spec_has_no_close_window_accelerator`,
`menu_accelerators_never_shadow_a_mac_default`); `release-smoke-macos.sh` quits the app
through the menu item and an AppleScript `quit`; the traffic lights, the clipboard and
the full screen are not seen by any test.

- [ ] M1. **Keys.** In a query tab: type, select, ⌘C, ⌘V, ⌘X, ⌘A, ⌘Z and ⇧⌘Z work (the Edit
  menu is ours: without it, WKWebView ignores them). In a table, try ⌘C on selected cells.
  Note every key that does nothing.
- [ ] M2. **⌘W closes the tab, not the window.** With two tabs open, ⌘W closes one (the menu
  has no "Close Window" item on purpose). Note what ⌘W does when no tab is left.
- [ ] M3. **⌘Q saves the session.** Open two tabs, ⌘Q, start again: both are back. The
  window's red button, with nothing pending, does the same.
- [ ] M4. **Native traffic lights.** At the top left, the three native buttons; the toolbar
  leaves room for them; no TableMax buttons for minimise / maximise / close on the right.
  Red closes, yellow minimises (the Dock shows the window), green zooms. Note what a
  double-click on an empty part of the title bar does.
- [ ] M5. **Full screen.** The green button's full-screen action (or fn-F, or Window ▸ Enter
  Full Screen if the menu has it: note whether it does): the window fills the screen, the
  toolbar stays usable, the traffic lights show on mouse-over at the top; leaving it restores
  the window.
- [ ] M6. **Focus after an outside click** (#158). Click the desktop or another app, then the
  TableMax window: the first click focuses it and a second is not needed to type in the
  editor.
- [ ] M7. **System title bar.** Settings → General → "Use the system title bar" on and off
  (it takes effect at the next start): the standard title bar appears and goes away, the
  traffic lights stay native.
- [ ] M8. **Check for Updates….** TableMax ▸ Check for Updates… (right after About): a check
  runs; the dialog or "TableMax <v> is the latest version.".
- [ ] M9. **The SSH agent of launchd.** `ssh-add -l` in Terminal lists a key (add one with
  `ssh-add <key>` if it prints "The agent has no identities"). Create a connection with an
  SSH tunnel, authentication **SSH agent**, to a host you can reach with that key: it
  connects without asking for a password or a passphrase. Remove the key from the agent
  (`ssh-add -D`) and connect again: the connection fails with an error, and TableMax does
  not ask for a password instead (agent authentication never falls back to a weaker one).
- [ ] M10. **A real update, N to N+1** (needs two releases with the update feed). Install N in
  Applications (as in the first part, steps 1 to 5; Gatekeeper's questions are expected for
  the first install), start it, save a PostgreSQL password. **Check Now** → **Install
  Update** → **Restart to Update**: TableMax quits and comes back as N+1 on its own. Note
  whether the relaunch needed a Gatekeeper question, the Keychain dialog (step 9a above), and that the
  old copy is gone from Applications. From the disk image (without moving the app) the dialog
  must say "Move TableMax to the Applications folder to update it" and offer no button.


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
account). The keychain question after an update is step 9a above and M10.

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

## For a human with a Windows PC (Tasks 5 and 6, and the updates)

CI: the installer is installed silently, started, closed and uninstalled on Windows Server
2022 and 2025 (`scripts/release-smoke-windows.ps1`: uninstall entry with the right
`DisplayVersion`, per-user install location and no machine-wide entry, main window shown,
clean exit, `app.db` kept); the real Credential Manager and the OpenSSH agent service are
tested by `portability.yml` and `ssh-agent.yml`; `Update e2e / windows` updates a debug 0.0.1
to 0.0.2 through the installer (the app runs it as `/P /UPDATE /R`) and finds the installed
app at 0.0.2. Not covered: SmartScreen, a Windows 10 (the runners are newer), a user
without administrator rights, Pageant, the keyboard, the real update through the dialog.
Note the Windows version (10 or 11) and whether the account is a standard user.

- [ ] W1. **Download and SmartScreen.** In Edge or Chrome, download `TableMax_<v>_x64-setup.exe`
  and `SHA256SUMS` of a published release as the README's Windows section says: the browser may
  warn about an uncommon file (**Keep**); the PowerShell check prints `True`; running the
  installer shows "Windows protected your PC" with **More info** and **Run anyway**. Compare
  with the README's words and note any difference (the dialog's exact texts).
- [ ] W2. **Install without administrator rights.** From a standard user account, or an
  account that is not an administrator: no UAC prompt, TableMax in
  `%LOCALAPPDATA%\TableMax`, a Start menu shortcut, and it starts. Settings → Apps → Installed
  apps lists it with the version.
- [ ] W3. **First launch.** The window shows within a few seconds, with TableMax's own title
  bar and window buttons (the main window has no system decorations on Windows); no WebView2 installer ran if the machine already
  had the runtime (note it if one did).
- [ ] W4. **Credential Manager.** Save a connection with a password. Control Panel →
  Credential Manager → Windows Credentials → Generic Credentials lists an entry named
  `<connection id>:<kind>.dev.tablemax.app`. Delete the connection in TableMax: the entry is
  gone.
- [ ] W5. **SSH agent.** A tunnel with authentication **SSH agent**, three cases, to a host
  you can reach with the key: (a) the OpenSSH Authentication Agent service started
  (`Start-Service ssh-agent`, `ssh-add <key>`): connects; (b) the service stopped, Pageant
  0.75+ running with the key loaded and `SSH_AUTH_SOCK` set to its pipe (the `IdentityAgent`
  path of `pageant --openssh-config <file>`): connects; Pageant without `SSH_AUTH_SOCK` is not
  used; (c) no agent at all: the error says "ssh agent not available (tried: OpenSSH agent)"
  (with `SSH_AUTH_SOCK` set to a pipe, it is listed first) and TableMax does not offer a
  password in its place; (d) with the service stopped, an agent of yours on
  `\\.\pipe\openssh-ssh-agent` (1Password, Bitwarden) and no `SSH_AUTH_SOCK`: refused,
  the error names the pipe and says to set `SSH_AUTH_SOCK`; with it set: connects.
- [ ] W6. **AltGr in the editor.** On a keyboard layout with an AltGr key (German, French,
  Polish…): in the SQL editor AltGr+E types `€` (or the layout's own character), `{`, `[`
  and `\` can be typed; no editor shortcut fires. In a grid cell being edited the same keys
  type their characters (a known limit: AltGr characters do not start type-to-edit in a cell
  that is not being edited; double-click first).
- [ ] W7. **A real update, N to N+1, in passive mode** (needs two releases with the update
  feed). Install N, start it, **Check Now** → **Install Update** → **Restart to Update**: a
  small installer window with a progress bar and no question appears (no UAC), TableMax closes
  and comes back by itself as N+1 (the CI test saw the installer relaunch the app). Note how
  long it took, whether a SmartScreen question came back, and that connections, tabs and saved passwords are intact.
- [ ] W8. **Uninstall.** Settings → Apps → Installed apps → TableMax → Uninstall: the
  uninstaller offers "Delete the application data"; without it `%APPDATA%\io.github.cemoche.tablemax\`
  stays; the Credential Manager entries stay (as the README says).
