# TableMax

A free, fast desktop database client. Tauri 2 + React + TypeScript + Rust.

**New here? Take the 10-minute tour: [docs/DEMO.md](docs/DEMO.md).**

## Download

Ready-made packages are on the **[Releases page](https://github.com/Cemoche/tablemax/releases)**,
built and smoke-tested by `.github/workflows/release.yml`:

| System | File |
|---|---|
| [Windows](#windows) 10 (version 1809 or later) and 11, x64 | `TableMax_<version>_x64-setup.exe` (releases after 0.1.0) |
| [Linux](#linux) x86_64: Ubuntu 22.04, Debian 12 and newer | `TableMax_<version>_amd64.deb` |
| [Linux](#linux) x86_64: other distributions | `TableMax_<version>_amd64.AppImage` |
| [macOS](#macos) 13.3 or later, Apple Silicon and Intel (experimental) | `TableMax_<version>_universal.dmg` (releases after 0.1.0) |

Each release also has `SHA256SUMS`, the SHA-256 of every package, to check a download:
`sha256sum -c SHA256SUMS --ignore-missing` on Linux, `shasum -a 256 -c SHA256SUMS --ignore-missing`
on macOS, `Get-FileHash` on Windows (below).

### Windows

`TableMax_<version>_x64-setup.exe` installs TableMax **for your user only**, in
`%LOCALAPPDATA%\TableMax`, with a Start menu shortcut: it needs no administrator rights.
Windows 11 and an up-to-date Windows 10 already have the WebView2 runtime the app needs;
when it is missing, the installer downloads Microsoft's WebView2 installer and runs it.

**The installer is not signed.** TableMax has no code-signing certificate, so Windows cannot
tell who made the file, and warns about it. Do not click through on trust: check the file
first, then pass the warnings.

1. Download the installer and `SHA256SUMS` from the same release. The browser may say that
   the file "isn't commonly downloaded": choose **Keep**.
2. Check the download. In PowerShell, in the folder of the two files (`cd $HOME\Downloads`).
   Replace `<version>` in the second line with the version in the file name (for example
   `0.2.0`), or PowerShell reports a parse error:

   ```powershell
   $expected = (Select-String -Path SHA256SUMS -Pattern '_x64-setup\.exe$').Line.Split(' ')[0]
   (Get-FileHash TableMax_<version>_x64-setup.exe -Algorithm SHA256).Hash -eq $expected
   ```

   It must print `True`. `False` or an error: delete the file and download it again, from
   the Releases page only. `True` means that the file is the one published on that page,
   complete and unchanged; it is not a signature and does not say who built it.
3. Run the installer. SmartScreen shows "Windows protected your PC": choose **More info**,
   then **Run anyway**.

Where things are:

- App data (connections, `settings.json`, the app's `known_hosts`, saved queries):
  `%APPDATA%\io.github.cemoche.tablemax\`. The WebView2 profile (cache) is in
  `%LOCALAPPDATA%\io.github.cemoche.tablemax\`.
- Saved passwords: the Windows Credential Manager (Control Panel → Credential Manager →
  Windows Credentials → Generic Credentials), one entry per password, named
  `<connection id>:<kind>.dev.tablemax.app`. Deleting a connection in TableMax deletes its
  passwords.

Uninstall from Settings → Apps → Installed apps ("Apps & features" on Windows 10) →
TableMax → Uninstall. What stays behind:

- **Your data stays**, so that a reinstall finds your connections: the release smoke test
  checks that `app.db` is still there after an uninstall. To remove it too, tick "Delete the
  application data" in the uninstaller (it deletes the two `io.github.cemoche.tablemax`
  folders above), or delete them by hand.
- **Saved passwords stay** in the Credential Manager, whatever you tick: delete the
  connections in TableMax before uninstalling, or remove the entries ending in
  `.dev.tablemax.app` by hand in the Credential Manager.

### macOS

**Experimental.** `TableMax_<version>_universal.dmg` holds one app for Apple Silicon and Intel
Macs, for **macOS 13.3 or later**. It has been checked by automated tests only (on macOS 15
and 26 runners), not yet by a person on a real Mac.

**The app is signed ad hoc and not notarised.** TableMax has no Apple Developer ID, so macOS
cannot check who made it, and refuses its first launch. Check the file first, then get past
that refusal once.

1. Download the DMG and `SHA256SUMS` from the same release.
2. Check the download. In Terminal, in the folder of the two files (`cd ~/Downloads`):

   ```bash
   shasum -a 256 -c SHA256SUMS --ignore-missing
   ```

   It must print `TableMax_<version>_universal.dmg: OK` (macOS has no `sha256sum`). `FAILED`
   or an error: delete the file and download it again, from the Releases page only. `OK`
   means that the file is the one published on that page, complete and unchanged; it is not
   a signature and does not say who built it.
3. Open the DMG and drag TableMax onto Applications **first**, then eject the DMG and start
   TableMax from Applications. Started from the DMG window or from Downloads, macOS runs it
   from a read-only temporary copy.
4. macOS refuses the first launch with a message that Apple could not check TableMax for
   malware. Close the message (**Done** or **OK**); never choose **Move to Trash**. Then:
   - **macOS 13 Ventura and 14 Sonoma**: in Finder ▸ Applications, Control-click TableMax ▸
     **Open**, then **Open** in the dialog. Or System Settings ▸ Privacy & Security ▸
     **Open Anyway**.
   - **macOS 15 Sequoia and later**: Control-click no longer helps. After that one refused
     launch, open System Settings ▸ Privacy & Security; in its Security section, next to the
     line about TableMax, choose **Open Anyway**, enter your login password, then **Open**.

   From then on TableMax opens without a question. A Mac managed by an organisation may hide
   **Open Anyway**: ask its administrator.

   A fallback, when Open Anyway is not available: in Terminal,
   `xattr -dr com.apple.quarantine /Applications/TableMax.app`, then open TableMax. Only for a
   DMG you downloaded from the Releases page and checked against SHA256SUMS: this skips
   Apple's malware check for TableMax only. Prefer Open Anyway.

Where things are:

- App data (connections, `settings.json`, the app's `known_hosts`, saved queries):
  `~/Library/Application Support/io.github.cemoche.tablemax/`.
- Saved passwords: the login Keychain, service `dev.tablemax.app` (search for it in Keychain
  Access). Deleting a connection in TableMax deletes its passwords.
- **After each update, macOS asks again** whether TableMax may use each saved password:
  enter your login password and choose **Always Allow**. The passwords are kept, not lost:
  with an ad hoc signature every new build is another app for the Keychain.

Uninstall: quit TableMax and drag it from Applications to the Bin. Your data and your saved
passwords stay, so that a reinstall finds your connections; to remove them too, delete the
folder above and the `dev.tablemax.app` entries in Keychain Access.

### Linux

The Linux packages are built on Ubuntu 22.04, so they run on **Ubuntu 22.04, Debian 12 and
newer** (glibc 2.35), and each release is smoke-tested on Ubuntu 24.04.

- **Ubuntu / Debian — `.deb`** (`TableMax_<version>_amd64.deb`, Debian package name
  `table-max`): `sudo apt install ./TableMax_<version>_amd64.deb`. apt pulls in WebKitGTK
  4.1 and GTK 3 from the distribution. Run `tablemax` or use the "TableMax" desktop entry
  (category Development). Remove with `sudo apt remove table-max`.
- **Other distributions — AppImage** (`TableMax_<version>_amd64.AppImage`), bundles
  WebKitGTK, GTK and their libraries (X11/Wayland, fonts and Mesa EGL/GL come from the
  system, as for any AppImage): `chmod +x TableMax_*.AppImage && ./TableMax_*.AppImage`.
  It mounts itself with FUSE: its runtime is static, so `libfuse2` is not needed, only a
  setuid `fusermount3` or `fusermount` (packages `fuse3` or `fuse`); without one, run it with
  `APPIMAGE_EXTRACT_AND_RUN=1`. Its GTK hook picks a light
  or dark Adwaita theme from the desktop's `color-scheme` setting, and the app's "System"
  theme follows that; `APPIMAGE_GTK_THEME=Adwaita:dark` forces dark.
- Check a download: `sha256sum -c SHA256SUMS --ignore-missing`.

### Updates

TableMax can look for a new version, download it and install it. **It never does so without
you:** by default it makes no request at all until you agree.

**What leaves your machine.** A check is one `GET` of a public file,
`https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json`, which every
release updates, beta or stable: betas get updates too, and a beta is offered to a stable
install when it is newer ([the update feed](#cutting-a-release-maintainers)). The address is the
same for everyone, with no query and no cookie. The request carries two headers,
`User-Agent: tauri-plugin-updater/<version>` (the version of the updater library, not of
TableMax) and `Accept`; it carries neither TableMax's version, nor your system, nor any
identifier: the comparison of versions is done on your machine. GitHub sees your IP address
and that user agent, as for any download. Nothing about your connections, databases or queries
is ever sent. The request comes from the Rust side of the app, never from the window. Only
when you press **Install Update** does a second `GET` fetch the package named in that file
(a file of the same release on `github.com`, over HTTPS).

**When.** The setting is in Settings → General → Updates.

- **Ask** (the default): nothing is requested on its own. At the second launch, TableMax asks
  once, "Check for updates automatically?", and says what is sent. **Check Automatically**
  switches to Auto, **Don't Check** to Off. Closing the question with Escape answers nothing:
  it is asked again at the next launch, and until you answer no automatic request is made.
- **Auto** (the checkbox "Check for updates automatically"): 15 seconds after the launch, then
  at most once every 24 hours, counted from the last attempt (a failed one included).
- **Off**: never.
- **Check Now** (Settings → General → Updates; "Check for Updates…" in the command palette
  and, on macOS, in the TableMax menu) always makes a check, whatever the setting.

**Installing.** An available version opens a dialog with its version, release notes (shown as
plain text) and three choices: **Skip This Version**, **Remind Me Later** and **Install
Update**. The download shows its progress and can be cancelled; it is stopped if the file is
larger than 200 MiB or takes longer than 30 minutes. When it is done, **Restart to Update**
installs it. **Nothing restarts without that click.** If tabs have unsaved changes, a query is
running, an SQL tab holds a session (an open transaction in it would be rolled back) or an
export or import is running, TableMax says so first and waits for your answer; it saves your open tabs before it restarts.

**Why you can trust the file.** Every update file is signed by the project (minisign) with a
key that is never in the repository and that only the release job can use. TableMax checks the
signature against the public key built into the app when the download ends and again just
before installing, and installs nothing that does not match. A version that is not newer than
the running one is never offered, and a package whose signature does not carry the version the
manifest announces is refused, so an old signed package cannot be replayed. These signatures
are not code signatures: Windows and macOS do not see them (see
[Windows](#windows) and [macOS](#macos) for what they say about the installer and the app).

**By system.**

- **Windows**: the installer runs in passive mode (a progress bar, no questions), still for
  your user only, without administrator rights. It closes TableMax and starts it again when it
  is done.
- **macOS**: TableMax cannot replace itself while it runs from a disk image or from the
  temporary read-only location macOS uses for a freshly downloaded app: it says "Move TableMax
  to the Applications folder to update it". After each update macOS asks again for access to each saved
  password (the app is signed ad hoc): see [macOS](#macos).
- **Linux, AppImage**: the AppImage file is replaced in place, so the file and its folder must
  be writable; otherwise the dialog says that TableMax cannot replace it.
- **Linux, `.deb`**: TableMax tells you that a new version exists and shows its release page
  with a **Copy Download Link** button; it does not install anything. A `.deb` is owned by
  `apt`, and installing one behind its back with `dpkg` does not resolve dependencies and can
  leave the package half configured; an apt repository, which would update it, is planned.
- A development build, an `.rpm` or an MSI cannot update itself: the dialog says why.

**The first version that has this feature must be installed by hand.** An older TableMax has
no updater and cannot update itself to it: download the package of that version from the
[Releases page](https://github.com/Cemoche/tablemax/releases) once; later versions come
through the dialog.

### Build the packages yourself

`pnpm build:app` (`tauri build`) writes `src-tauri/target/release/bundle/deb/*.deb` and
`bundle/appimage/*.AppImage`. Neither bundles its own libc: they need a glibc at least as
new as the build machine's (an AppImage built on Ubuntu 26.04 needs glibc 2.43 and fails on
24.04 with ``version `GLIBC_2.43' not found``). Build on the oldest distribution you want to
support. Check a build with `bash scripts/release-smoke.sh glibc 2.35 <package>…`,
`… deb <file.deb>` (clean `ubuntu:24.04` container), `… appimage <file.AppImage>` (Xvfb,
extract-and-run) and `… appimage-fuse <file.AppImage>` (the real FUSE mount, as users start it).
Building the AppImage needs `libfuse2t64` (`libfuse2` before Ubuntu 24.04) on the build host.

On its own, the AppImage step downloads its tools (linuxdeploy, its AppImage plugin, AppRun,
the AppImage runtime) from moving GitHub releases, unchecked. The release build pins them
by version and SHA-256 (`scripts/release-tools.sh`; `… list` shows them); to do the same:

```bash
bash scripts/release-tools.sh install              # into Tauri's cache, ~/.cache/tauri
eval "$(bash scripts/release-tools.sh env)"        # appimagetool takes the pinned runtime
pnpm build:app 2>&1 | tee build.log
bash scripts/release-tools.sh check-log build.log  # no "Downloading https://…"
bash scripts/release-tools.sh check src-tauri/target/release/bundle/appimage/*.AppImage
```

The pins are made for one Tauri CLI (`PINNED_FOR_CLI` in the script): a `@tauri-apps/cli`
update in `pnpm-lock.yaml` fails the release script tests until the pins are checked
against the new CLI and that line is updated.

### Cutting a release (maintainers)

With Claude Code: **`/release [version]`** (or "make a release") runs the steps below, proposes
the version from the commits since the last tag, and asks before pushing the tag. By hand:

1. Choose the version. After a pre-release `X.Y.Z-beta.N`, the stable release is `X.Y.(Z+1)`
   (or higher), never `X.Y.Z`: dpkg ranks `0.2.0-beta.1` above `0.2.0`
   (`dpkg --compare-versions 0.2.0-beta.1 gt 0.2.0` is true), so apt would not upgrade a beta
   install to a `0.2.0` `.deb`. `release-bump.sh` refuses a stable `X.Y.Z` once a `vX.Y.Z-*`
   tag exists (run `git fetch origin --tags` first), and so does the Release workflow on the
   tag (`scripts/release-check-order.sh`).
2. `bash scripts/release-bump.sh <version>` sets the version in `package.json`,
   `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`. In the same
   change, write the release notes `docs/release-notes/<version>.md`: what users get, in
   English, and only what the default build **shows**; never a feature behind an
   experimental flag or a switched-off capability (the rule and the "do not announce" list:
   [docs/release-notes/README.md](docs/release-notes/README.md)).
   `bash scripts/release-notes.sh body <version>` prints the release text as it will be
   published. Commit both through a normal issue and PR (that PR also runs the Release build
   and smoke tests).
3. Once it is merged, before tagging: the exact commit to tag needs a green **CI** run, a
   green **Portability** run and a green **Frontend on Windows** run. A run on `main` is
   cancelled while queued when a newer push supersedes it, so check that commit's own runs,
   not the PR's: `gh run list --commit <sha> --workflow ci.yml` (and `--workflow
   portability.yml`, `--workflow frontend-windows.yml`) must show a `success`. Cancelled or missing: re-run it on that commit (`gh run rerun <run id>`) and
   wait for green.
4. Before the tag, list what it will publish: the five packages (`.deb`, AppImage, the
   **unsigned** Windows installer, the macOS DMG: **macOS experimental, unsigned**, i.e. signed
   ad hoc and not notarised, and the macOS update archive `TableMax_<version>_universal.app.tar.gz`),
   the update manifest `latest.json` and `SHA256SUMS`. Then
   `git tag -a v<version> <sha> -m "TableMax <version>" && git push origin v<version>`
   (`v<version>-beta.1` and the like make a prerelease).
5. The Release workflow checks, in its first minute, that the tag matches the four version
   files, that the version has release notes and that no pre-release of it was tagged if it is
   a stable version; builds on Ubuntu 22.04, on Windows and on macOS (universal),
   smoke-tests the packages (Ubuntu 24.04; the installer on Windows Server 2022 and 2025:
   install, start, close, uninstall; the DMG on an Apple Silicon and an Intel macOS runner:
   mount, signature and architectures checked, start, quit) and, when every smoke test
   passed **and the owner approved the deployment** (below), signs the update files, checks the signatures against the public key of
   `src-tauri/tauri.conf.json`, writes `latest.json` and publishes the GitHub Release with the
   `.deb`, the AppImage, the Windows installer, the DMG, the update archive, `latest.json`,
   `SHA256SUMS` (the six of them) and, as its text, the install and checksum notes followed
   by `docs/release-notes/<version>.md` (no generated list of PR titles). The release is
   created as a draft and made public once every file is uploaded. It takes about
   35 minutes (the macOS build is the longest). A failed run publishes nothing (at most a
   draft: delete it): fix, delete the tag, tag again. Then check the published files:
   `gh release download v<version>` and `sha256sum -c SHA256SUMS` (six `OK` lines), and
   `curl -sL https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json | jq -r .version`
   (its version, beta or stable, unless a higher version was already published: the feed never
   goes backward).

   **The sign job waits for the owner's approval.** It runs in the GitHub environment
   `release`, which holds the update key and has a required reviewer (the owner, with no
   administrator bypass); the publish job runs only after it. Once the smoke tests are green
   the run stops at "Waiting": the owner opens Actions → the run → **Review deployments**,
   ticks `release` and chooses **Approve and deploy**. Until then nothing is signed or
   published; the tags `v*` are also covered by a ruleset that restricts creating, updating
   and deleting them (administrators can bypass it). `/release` checks both settings before
   it tags.

**The update feed.** `latest.json` is what installed apps will read (tauri-plugin-updater,
endpoint `https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json` in
`src-tauri/tauri.conf.json`; what the app does with it is described in
[Download › Updates](#updates)). GitHub's
`releases/latest/` never points at a pre-release, so the feed has a fixed home instead: the
release `update-feed` (a pre-release itself, holding `latest.json` only), to which the job
`update-feed`, after `publish`, copies the new `latest.json` from the public versioned release
(`scripts/release-update-feed.sh`; re-runnable on its own with "Re-run failed jobs"; the pull
request dry run says what it would upload). Keep the repository setting "immutable releases"
off: it would forbid replacing that asset. Every
release updates it, beta or stable, but never backward: a version lower than the feed's (a
0.2.x patch after 0.3.0) leaves it alone. Its tag is outside the `v*` tag rules; the feed is
trusted for nothing but the version it announces: the app downloads packages only from
`releases/download/v<version>/` (`package_url_allowed`), installs them only with the owner's
signature for that version (`requireSignedVersion`) and never offers a lower version, so a
tampered feed can stop updates (deleting it, or announcing a version that does not exist) but
cannot install anything. For each platform it
gives the URL of the release's file and its signature, made with the updater key
(`scripts/release-updater.sh`): the AppImage, the `.deb`, the Windows installer and, for both
Mac architectures, the universal app archive. Its `notes` are
`docs/release-notes/<version>.md`. An app installs an update only if its signature matches
the public key it was built with, `plugins.updater.pubkey`.

- The private key and its password are secrets of the GitHub environment **`release`**
  (`TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`), which only `v*` tags
  can use, after the reviewer's approval; the owner created the pair once with `pnpm tauri signer generate -w <file>` (a
  strong password) and keeps a backup of both, off GitHub, in a password manager. The key
  is never committed, printed or given to a pull request: only the `sign` job, on a tag,
  gets it. Two of its steps name the secrets, but the key is available to the whole job, so
  that job runs nothing else than the pinned artifact actions, the repository's scripts and
  the signer (the prebuilt Tauri CLI, pinned by version and SHA-256 in
  `scripts/release-signer.sh`): no Node, no pnpm, no project dependency, no apt package. It
  hands on the four signatures only, which `publish` checks with minisign against the
  committed public key before anything is public. If the secrets are missing, `sign` stops at
  "The updater signing key is there" and nothing is published; set them with
  `gh secret set TAURI_SIGNING_PRIVATE_KEY --env release --repo Cemoche/tablemax < <key file>`
  and `gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD --env release --repo Cemoche/tablemax`.
- Losing the private key means installed apps can no longer be updated (they would need a
  manual install of a build with a new public key); a leaked key means rotating it the same
  way. Changing `plugins.updater.pubkey` is that rotation: never do it to make a release pass.
- Pull requests that touch the release files run `sign-dry-run` and `publish-dry-run`
  instead: the same two jobs, with a throwaway key made in `sign-dry-run` and no environment, `latest.json` kept as the artifact
  `tablemax-update-feed-dry-run`, nothing published.

The Windows installer is published **unsigned** and the macOS app **signed ad hoc, not
notarised**: there is no code-signing certificate and no Apple Developer ID (the updater
signatures above are not code signatures: Windows and macOS do not see them). The release
notes say so and give the SmartScreen and Gatekeeper steps and the checksum
checks of [Download › Windows](#windows) and [Download › macOS](#macos); read them on the
published release.

Runtime notes (Linux; for Windows see [Download › Windows](#windows)): saving passwords in
the keyring needs a Secret Service provider
(GNOME Keyring or KWallet, present on standard desktops); without one, choose "Ask each
time" for passwords. App data (connections, `settings.json`, the app's `known_hosts`, saved
queries) lives in `~/.local/share/io.github.cemoche.tablemax/` (the app identifier). Builds
made before the identifier changed (#49, before the first release) used
`~/.local/share/dev.tablemax.app/`: its content is moved at the first start of a newer build,
and SQLite connections to files inside it follow. Saved passwords stay
under the keyring service `dev.tablemax.app`.

The app icon is drawn for TableMax (`assets/icon/tablemax.svg`); `pnpm icons` regenerates
`src-tauri/icons/` from it.

## Development

Prerequisites (Ubuntu): `libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev`, Node 22, pnpm, Rust, Docker.

```bash
pnpm install
pnpm dev          # tauri dev
pnpm test         # frontend tests (vitest)
pnpm test:rust    # starts test databases, runs cargo tests
pnpm lint         # tsc (src + configs) + clippy --all-targets
```

### Experimental (developers)

Engines and features still in development are switched off in released builds.
`TABLEMAX_EXPERIMENTAL=<name>[,<name>…]` turns one on for the contributors working on it
(`src-tauri/src/flags.rs` lists the names). They are unfinished and may break: never use them
with data you care about.

## Contributing

Pick an issue with no assignee, assign yourself, work on a branch `issue-<n>-<slug>` and
open a pull request to `main` with `Closes #<n>`; the owner merges. Setup, workflow and
rules (for people and their Claude Code agents) are in [CONTRIBUTING.md](CONTRIBUTING.md);
agent rules in [CLAUDE.md](CLAUDE.md).

## License

TableMax is free software: you can redistribute it and modify it under the terms of the GNU
General Public License, version 3 or (at your option) any later version. It is distributed
without any warranty. See [LICENSE](LICENSE) for the full text.

## Connections

The connections screen shows a welcome pane (**Create connection…**, **Import
connections…**) and the list of saved connections, filed in groups that fold. `Ctrl+F`
searches the list (name, group, host, database, path); the arrow keys move through the
rows, `Enter` or a double-click connects, right-click or `Shift+F10` opens **Connect** /
**Edit…**. The form opens in place of the list (`+`, `Ctrl+N`, **Create connection…**,
**Edit…**; **←** goes back, and unsaved edits are never dropped without asking). From an
open connection, `Ctrl+Shift+K` shows the list again.

- **SSL / TLS**: modes `disable`, `prefer`, `require` (encrypted, certificate not checked),
  `verify-ca` (chain checked, not the name; PostgreSQL only for now) and `verify-full`
  (chain and host name). Optional CA, client certificate and key files. New connections
  default to `verify-full` for remote hosts and `prefer` for local hosts or SSH tunnels.
- **SSH tunnels**: password, private key (passphrase asked when the key is encrypted) or
  SSH agent: on Linux and macOS (where launchd provides it) the agent that `SSH_AUTH_SOCK`
  names; on Windows `SSH_AUTH_SOCK` when it names a pipe, then the OpenSSH agent of Windows
  (or an agent of yours that uses its pipe, such as 1Password, Bitwarden or KeePassXC), then
  Pageant (the first one that answers is used, and a missing agent never falls back to a
  password or a key file). On Windows the program behind an agent pipe is checked before
  anything is sent to it: it must run as you, an administrator or SYSTEM (Pageant: as you),
  so another user of the machine cannot pose as your agent. Pageant 0.75 or later is
  needed: older versions only answer through a window message, which cannot be checked
  and is not used. A request the agent does not answer within 15 seconds ends the attempt. `~/.ssh/config` aliases are resolved (`HostName`, `User`, `Port`,
  `IdentityFile`). An unknown host key is shown as a `SHA256:…` fingerprint to confirm,
  then saved in the app's `known_hosts`; a changed key blocks the connection. A tunnel does
  not open a forwarding port on your machine for anyone to use: TableMax lets only its
  own connections through it, so that other programs and other users of the machine
  do not get to the database host that way. PostgreSQL uses no local port at all.
  MySQL and MariaDB use one for the instant each connection is made, protected by a
  secret: a connection is only served when it comes from TableMax's own process. That check is
  tested on Linux, macOS and Windows; through a real SSH server, on Linux only. It
  stops other users of the machine; a program running as you could in theory still get
  one of its own connections accepted (on Linux, by handing TableMax a socket over the
  session bus), and any local program can slow these connections down. MongoDB keeps
  such a port open for as long as its tunnel is open, protected the same way; its secret
  crosses the loopback interface in clear text (readable by a program allowed to capture
  packets).
- **Groups**: connections can be filed under a group; groups fold in the connection list.
- **URLs**: "Copy URL" in the form (never includes the password) and "Import from URL…" in the form
  (`postgresql://`, `mysql://`, `mariadb://`, `sqlite://`; `sslmode`, `ssh`, `ssh-auth`
  parameters; `mongodb://` and `mongodb+srv://`, see [MongoDB](#mongodb-read-only)).
- **Import connections…** (on the connections screen): reads a `.tableplusconnection` file
  with its export password, lists its connections (duplicates of existing ones are
  unchecked) and imports the chosen ones. Exports do not carry SSH key paths, SSL
  settings or colors: set them afterwards in the connection form.

Passwords, SSH passwords and key passphrases live only in the system keyring (or are
asked at each connect), never in `app.db`.

## The main window

- **Toolbar** (it is also the title bar; a setting brings back the system one): sidebar and
  connection buttons; **Discard · Preview · Commit** for the pending changes of a table
  tab; safe mode, database (`Ctrl+K`) and **SQL** (new SQL tab); in the middle the status
  pill (tag badge such as `PROD`, engine and version, `SSH` through a tunnel, connection,
  database, `schema.object`; click it for the connection details, **Edit**, **Reconnect**,
  **Disconnect**); reload (`Ctrl+R`), **Open anything** (`Ctrl+P`) and the row details
  panel. A `production` connection also shows `[PROD]` in the window title.
- **Reconnect** (`Ctrl+Shift+R`, or the pill's popover) closes every connection of the
  connection shown and opens them again with the same settings and safe mode; tabs and
  pending grid changes stay. It asks first when a SQL tab holds a session: that session's
  uncommitted transaction is rolled back, its running query cancelled, and its temporary
  tables and session settings (search path, variables, `USE`) are lost. It waits while a
  grid commit runs.
- **Open connections**, the narrow column on the left: one tile per open connection, in
  its colour (`Ctrl+Shift+[` / `Ctrl+Shift+]` switch); the settings button sits at its
  bottom.
- **Sidebar** (`Ctrl+0` shows or hides it; drag its edge to resize): **Items** (tables,
  views and functions of the schema; a table or view's chevron lists its columns),
  **Queries** (saved queries) and **History**, each with its search (`Ctrl+Shift+F`).
  Single-click a table for a preview tab (*italic*, reused), double-click to keep it. At the
  bottom: **+** (new SQL tab), **⌄** (New SQL query, Refresh) and the schema picker.
- **Tabs**: capsules sharing the bar, back / forward arrows (`Alt+←` / `Alt+→`), the list of
  all tabs (**⌄**). Right-click a tab for New tab / Close / Close others / Rename… (`F2`).
- **Split view**: a workspace can show two panes, side by side or stacked, each with its own tab
  bar (two panes at most, both on the same connection). Split with the button at the right end
  of the tab bar, `Ctrl+Shift+D`, a tab's right-click menu (**Split Right**), or the palette
  (**Split Pane Right** / **Split Pane Down**); the same button, shortcut or **Close Split Pane**
  ends it, and no tab is closed when it ends. A new split opens a new SQL tab in the new pane
  (an empty pane when the connection has no SQL editor). **Move to Other Pane** (tab menu) or
  **Move Tab to Other Pane** (palette) sends a tab across; **Focus Other Pane** (`F6` /
  `Shift+F6`, also in the palette) moves the focus. The focused pane has a filled tab capsule,
  the other an outlined one; clicking in a pane focuses it. Shortcuts and the toolbar
  (Discard, Preview, Commit, `Ctrl+S`, `Ctrl+I`…) act on the focused pane's tab only. Opening a
  table from the sidebar or the palette uses the focused pane (or focuses the pane that has it
  open already); each pane has its own preview tab. Drag the separator (or focus it and use the
  arrow keys, `Home` / `End`; double-click for 50 / 50): each pane keeps a minimum size. Pending
  changes, running queries and unsaved text survive splitting, moving and closing the split.
  The layout (direction, share, focused pane, the tab shown in each pane, the pane of each tab)
  is saved in the session and comes back at the next start; a version without split view opens
  the same session with all tabs in one pane. Not supported yet: dragging tabs between panes,
  more than two panes, panes of different connections (see the windowing spec).
- **Open anything** (`Ctrl+P`): tables, views, tabs and connections; type `>` first for
  the actions (each with its shortcut).

## Table tabs

Opening a table shows its rows in a grid (300 rows a page). The bar under the grid holds
**Data | Structure | Index** (`Alt+1` / `Alt+2` / `Alt+3`), **+ Row**, the count in the
middle (`1–300 of 1,250 rows`, `415 rows`, or `1 of 415 rows selected`), **Filters**,
**Columns** and the pager **‹ ⚙ ›** (⚙ sets the offset and the page size).

- **Grid**: click a row number to select the row, `Shift`+click to extend, `Ctrl`+click to
  add or remove a row; click a header to sort (ascending, descending, none), drag it to move
  the column, double-click its right edge to fit the width. Right-click a header for Filter
  with column, Hide column, Fit to content, Reset positions, Show all, Sort and Copy column
  name. `Enter` shows the whole value of a cell (Quick Look, JSON indented).
- **Editing**: double-click a cell, press `Alt+Enter` or start typing. Right-click a cell for
  **Set value** (NULL, EMPTY, DEFAULT for new rows), **Revert cell**, copies, **Quick
  filter**, **Add row**, **Duplicate**, **Delete** / **Restore**. Edits are not written right
  away: changed cells, new rows and rows to delete are highlighted as **pending changes**.
  Only tables with a primary key (or a unique index on `NOT NULL` columns) can be edited;
  views, tables without such a key, generated and binary columns are read-only, with the
  reason shown above the grid. SQL results are always read-only.
- **Pending changes** panel (below the grid): one line per change with its SQL (`UPDATE` /
  `INSERT` / `DELETE`, values shown as literals) and an **Undo** button. **Preview**
  (`Ctrl+Shift+P`) opens it.
- **Commit** (`Ctrl+S`) writes all pending changes in one transaction, values sent as bound
  parameters; the toolbar's Commit shows how many are pending. Each `UPDATE` / `DELETE` must
  touch exactly one row: if the row was deleted or its key changed since it was loaded,
  everything is rolled back, nothing is written and the changes stay pending. Concurrent
  edits of other columns are not detected: the last write wins (like other desktop
  clients). A commit waiting for a row locked elsewhere gives up after 30 s (a normal
  failure, nothing written) and can be cancelled meanwhile (**Cancel**, everything rolled
  back). If the connection drops during a commit, the outcome is unknown: reload and check
  before committing again. **Discard** drops them (`Ctrl+Shift+Backspace` asks first);
  closing a tab or workspace that has some asks first. Paging, sorting, filtering,
  reloading and following a foreign key wait until the pending changes are committed or
  discarded.
- **Row details** (`Ctrl+Space`, or `Space` in the grid): a panel on the right with the
  selected row's fields, a field search, indented JSON and long text loaded in full; edits
  there are pending changes too. It stays open across tabs and restarts; drag its edge to
  resize.
- **Filters** (`Ctrl+F` or **Filters**): a bar above the grid, one line per condition: a
  checkbox, the column (or **Any column**, or **Raw SQL**), the operator, the value,
  **Apply** (this condition alone), **−** and **+**. **Apply All** applies every ticked
  condition, joined by AND, or by OR from its **⌄** menu (`Ctrl+Enter` /
  `Ctrl+Shift+Enter`). The bar's footer has **SQL**, which shows the `WHERE` clause with
  the values written in (display only: the page always sends them as parameters; **Copy**
  copies it), **Clear** and the bar's shortcuts. `Esc` hides the bar and keeps what is
  typed. A **Raw SQL** condition reads the quick syntax first, for example
  `status = delivered and total > 100`:
  - `col = value` (also `!=`, `<>`, `<`, `>`, `<=`, `>=`), `col is null`, `col is not null`;
  - `col in (a, b, c)`, `col not in (…)`, `col between 1 and 10`, `col not between …`;
  - `col like 'A%'`, `col not like …`, `col ilike …`, `col contains text`,
    `col not contains …`;
  - `any contains text` (also `any = …`, `any not contains …`, `any like …`) searches
    every column;
  - quote values with `'…'` or `"…"` (the quote doubled escapes it: `'O''Brien'`), and
    columns with `"…"` or `` `…` ``; a keyword used as a value must be quoted (`'and'`).

  Anything else is sent as SQL as typed (only there is your text inserted in the query);
  the line says how it was read. With filters, the count is exact up to 500,000 rows, then
  shown as `500,000+`.
- **Columns** (`Alt+F`): tick the columns to show; widths, order and hidden columns are
  kept per table for the session.
- **Foreign keys**: a cell that references a row has a `↗` marker. `Ctrl+click` it, or
  right-click → **Open referenced row** (or the `→ table` button in the row details), to
  show the referenced table filtered on that row in the same tab. The trail above the grid
  (`orders › customers (id = 42)`) goes back to any earlier table exactly as it was
  (filters, sort, page); `Alt+←` goes back one step.
- **Copy**: `Ctrl+C` or `Ctrl+Shift+C` copies the selected cells as TSV; right-click →
  **Copy rows** / **Copy rows as** TSV, CSV, CSV with a header, JSON, Markdown or SQL
  `INSERT`, or **Copy selected cells** (shown values, pending edits included).
- **Structure** (read-only): **Columns** (type, nullable, default, auto-increment or
  generated, comment; primary and foreign key columns marked), **Foreign keys** (columns →
  referenced table and columns, `ON UPDATE` / `ON DELETE`; the table name opens it in a new
  tab) and **DDL** (highlighted, **Copy** button). **Index** lists the indexes (columns,
  unique, type and condition of a partial index; MySQL gives no type or condition).
  **Refresh** reloads them from the database.

### Known limit: MySQL `TIMESTAMP` keys when daylight saving time ends

When daylight saving time ends, one local hour happens twice. A MySQL / MariaDB session
shows the two instants of that hour as the same local time, so a `TIMESTAMP` value loaded
as a key cannot tell the two rows apart. Editing or deleting a row **by a `TIMESTAMP`
key** (a primary key, or the unique key the grid uses) whose value falls in that repeated
hour can therefore:

- write to the other row of that hour: the exactly-one-row check sees one row either way,
  so it does not stop it; or
- match no row: the commit fails with "the row was deleted or its key changed since it was
  loaded", everything is rolled back and the changes stay pending.

Other hours, other column types and `TIMESTAMP` columns that are not the key are not
affected. TableMax does not set the session time zone, so a session follows the server's
`time_zone`. To avoid the problem, use a `DATETIME` key (it has no time zone), or have the
server use a time zone without daylight saving time (`UTC`). Background:
[`docs/notes/plan-03-followups.md`](docs/notes/plan-03-followups.md) (Behaviour changes,
last bullet).

## SQL editor

- **Toolbar** above the editor: **No limit ⌄** (add a `LIMIT` to `SELECT` queries: 100,
  500, 1000 or the value of the settings, chosen per tab; a tab follows the settings until
  you choose), **Beautify** (`Ctrl+I`, also `Ctrl+Shift+F`: the
  selection or all of it), **Save**, and **Run Current** (`Ctrl+Enter`: the statement under
  the cursor, or the selection) with its **⌄** for **Run All** (`Ctrl+Shift+Enter`). The
  statement Run Current would run has a tinted background.
- **Results**: **Data** (the rows, one **Result N** tab per result set when there are
  several, with the row count and the time) and **Message** (each statement's SQL, as
  sent, above what it did: rows returned or changed, its error; a cancel). An error or a
  cancel shows Message; an error while you keep Data on screen puts a red mark on the
  Message tab until you open it. The row
  details panel (`Space` or `Ctrl+Space` in the results grid, or the toolbar's right-panel
  button) shows the selected row of the result set on screen, read-only.
- **Completion**: table and column names as you type; `Ctrl+Space` asks for it.
- **History** (sidebar, **History**): every statement run on a connection, newest first (the
  last 1,000 are kept), with a search box. A click opens it in a new SQL tab; right-click for
  Run, Copy, Insert into SQL editor and Delete. Statements containing the word
  `IDENTIFIED` or `PASSWORD` (`CREATE/ALTER USER … IDENTIFIED BY`, `SET PASSWORD`,
  PostgreSQL `… PASSWORD '…'`) are never recorded. It may still hold other values you
  typed: "Clear history" erases it for the connection (deleted rows are overwritten in
  `app.db`), and it is deleted with the connection.
- **Session restore**: open workspaces and tabs come back after a restart, disconnected
  until you activate them (`Ctrl+Shift+R` connects the one shown). A table tab keeps its
  filters, sort, page and foreign key trail, a SQL tab the row limit picked in its limit
  menu. The text of each SQL tab is kept as typed, like an unsaved document, and so are
  the filter values, whether typed (raw SQL filters included) or taken from a cell
  (following a foreign key, Quick filter): whatever you typed there (a password included)
  and those cell values are stored in `app.db`. The rows of a page and pending grid changes
  are not. Quitting with pending grid changes asks first. Deleting a connection also
  removes its tabs from the stored session. On Linux and macOS `app.db` and the saved
  queries are readable by your user only.
- **Saved queries** (sidebar, **Queries**, per connection): `Ctrl+S` asks for a name the
  first time, then overwrites; the tab takes the name and shows a dot while it differs from
  the saved file. A click opens it (or its open tab); right-click for Run, Copy, Insert into
  SQL editor, Rename… and Delete.
- **MySQL / MariaDB `DELIMITER`**: a `DELIMITER //` line changes the statement delimiter
  like in the mysql client and is not sent to the server. Without it, the `BEGIN … END`
  body of `CREATE PROCEDURE/FUNCTION/TRIGGER/EVENT` is still sent as one statement.
  Formatting is not available for a script with `DELIMITER` lines.
- **MySQL / MariaDB single-statement guard**: each statement is checked before it is sent,
  and anything the check cannot read with certainty is refused rather than sent. So some
  valid scripts do not run as is: compound statements inside executable comments (the
  `/*!50003 CREATE TRIGGER … BEGIN … END */` blocks of `mysqldump` output), dollar-quoted
  bodies (`AS $$ … $$`, MySQL 9 JavaScript routines), and anything at all while the
  session's client character set is `big5`, `cp932`, `gb18030`, `gbk` or `sjis` (run
  `SET NAMES utf8mb4` to go back).

## MongoDB (read only)

TableMax reads MongoDB 4.4 and newer, 4.4.0 included (checked on a real 4.4.0 server; an older server is refused with a message saying so).
It writes nothing: no document, index or collection can be created, changed or deleted, and
the collection tab carries a **Read only** badge.

**Connecting.** Pick the MongoDB driver in the form, or paste a `mongodb://` or
`mongodb+srv://` URI in **URI**, in **Import from URL…** or in Host: the URI and the fields
stay in sync, and the password goes to the Password field (then the keyring), never into
the saved URI. A URI option that holds a secret or that TableMax does not support
(an authentication mechanism other than SCRAM or PLAIN, `authMechanismProperties`, a client
certificate, a proxy, `tlsAllowInvalidHostnames`, automatic encryption) makes the import
impossible and is named; an option it does not use is dropped and named. Authentication: the server's default, SCRAM-SHA-1, SCRAM-SHA-256 or
LDAP (PLAIN, on `$external`); the auth database is **Auth database**, else the URI's
database, else `admin`. One host connects directly; an SRV record, several hosts or a
replica set name discover the replica set. Reads prefer the primary (`primaryPreferred`)
unless the URI says otherwise.

**TLS.** Three modes: **Disable**, **Require** (encrypted, certificate not checked) and
**Verify-full** (chain and host name). New connections use Verify-full for a remote host or
an SRV record, Disable for a local host or through SSH. Certificates are checked against the
Mozilla root list built into TableMax, not the system's store: a server whose certificate
comes from a company's own CA needs that CA's file in **CA…**. Client certificates are not
supported.

**SSH.** A tunnel leads to one host: through SSH, an SRV record, other hosts and a replica
set are refused, and so is Verify-full (use Require, or Disable: the tunnel encrypts the
way to the SSH server). See the tunnel note in [Connections](#connections).

**A collection tab.** The sidebar lists the collections and views of the database chosen
at its foot; resting the pointer on one of them, or on the database, shows its statistics. Opening a collection shows its documents, sorted by
`_id` unless you sort (a view keeps its own order). The query bar takes a **Filter** and,
under **Options**, **Project**, **Sort**, **Collation**, **Hint**, **Skip**, **Limit** and
**Max time (ms)** (60 000 when empty), written in JSON5 and read as Extended JSON
(`{ status: 'paid' }`, `{ _id: { $oid: '…' } }`); `$where`, `$function` and `$accumulator`
are refused. **Find** runs it, **Cancel** stops it on the server. The documents show as a
**Table**, as **JSON** or as a **Tree** with the BSON type of each value; `Ctrl+I` opens the
selected document whole, and a value's menu filters by it. **History** keeps the last 20
queries of each collection and your named favorites (**Clear history** deletes the recent
ones). **Structure** (`Alt+2`) shows the statistics, the indexes (TTL, partial, unique,
size and usage), the validation rules, the options or a view's pipeline. **Explain** shows
how the server runs the query of the page, and **Export…** writes the documents of the
query or of the page to a JSON (relaxed or canonical Extended JSON) or CSV file.

**Limits.** A page stops at a size limit (a very large document is loaded on demand), the
count is capped on large collections, and every read has a server-side time limit.
MongoDB is read only in this version, so the confirmations of safe mode do not apply to it:
**Confirm all queries** is not offered on a MongoDB connection.

## SQL Server

TableMax reads and edits SQL Server 2012 and newer (checked on 2022; Azure SQL Database
connects too, with the catalog queries kept compatible). **Experimental until the manual
check of `docs/notes/sqlserver-01-manual-check.md` is done:** start TableMax with
`TABLEMAX_EXPERIMENTAL=sqlserver` to see it.

**Connecting.** Login with a SQL Server user name and password (the password lives in the
keyring or is asked). Host takes the server name alone and Port its port (1433); named
instances (`server\INSTANCE`), protocol prefixes (`tcp:`, `np:`) and `(local)` / `(localdb)`
are refused with a message, and there is no Windows (integrated) or Microsoft Entra
authentication. An empty Database means the login's default database; switching database
reconnects. The test stack is `127.0.0.1:14331`, login `sa`.

**TLS.** The login is always encrypted, in every mode. **Disable** encrypts only the login
(the rest of the session is clear text, which is what SQL Server does when the server does
not force encryption); **Prefer** and **Require** encrypt everything and do not check the
certificate; **Verify-full** checks the chain and the host name against the system roots or
against **CA…** (one certificate, `.pem`, `.crt` or `.der`; a file holding several is
refused), with TLS 1.2. `verify-ca` is not offered (a URL asking for it opens as
Verify-full), and there is no client certificate. A server that offers no encryption at all
is refused before the login is sent.

**SSH.** A tunnel works like for the other engines, and nothing listens on your machine:
TableMax dials through the SSH session itself.

**Browsing and editing.** Databases, schemas, tables and views, `Ctrl+P`, the grid with
pages, sorting and filters (`contains` escapes `[`, `%` and `_`; the count is capped on large
tables), and row edits with the usual pending changes panel. A commit runs in one
transaction and each change must touch exactly the row shown (a trigger's extra counts or
`SET NOCOUNT ON` do not confuse it); a table dropped, recreated or altered (a column renamed
or retyped) since the tab read it is refused (`TABLE_REPLACED`). Identity columns, `rowversion`
and computed columns are read only: leave an identity cell empty on a new row and the server
fills it. Safe mode reads T-SQL itself: a batch with `DECLARE`, a table hint, `OPENQUERY`,
`SELECT … INTO` or a statement word it is not sure about is a write.

**The SQL tab.** A script may use `GO` on its own line (with a count, `GO 5`), `DECLARE`,
temporary tables and several `SELECT`s: each result set has its own tab, up to a cap
(extra sets are counted and not kept). Run adds `TOP (n)` to a batch that is one plain
`SELECT`. **Cancel** sends an attention signal on the same connection: a `WAITFOR` or a
stream of rows stops within about a second; in the worst case (a server that does not
answer) it takes about 10 seconds and the session is lost.

**Structure.** Columns with their full types, defaults, identity, computed columns, keys,
indexes and foreign keys, and **DDL**: a view's stored definition as is (an encrypted module
says so), a table's `CREATE TABLE` rebuilt SSMS-style with `GO` between statements.
Read only: no table, column or index can be edited from the Structure tab yet.

**What it does not do yet.** Money exactness: `money` and `smallmoney` reach the grid through
a floating point number, so a value above about 5.5 × 10¹¹ may differ in its last digit;
every other number type (`decimal`, `numeric`, `bigint`) is exact. Import and export (CSV,
JSON, SQL) are not wired to SQL Server; boards, diagrams and the process list are not
offered; the account lists of a database (users, roles, permissions) exist in the backend
and are read only, with no screen yet and no login or server role; there is no routine
definition view; DDL of a table does not cover everything a server can hold (the notes of
`docs/notes/sqlserver-01-followups.md` list the gaps); the grid page of a table blocked by
another session's lock cannot be cancelled (#946). The licence of the test image (Microsoft's
Developer edition) allows development and tests only.

## ClickHouse

TableMax reads ClickHouse (checked on 25.8 LTS) in the grid and runs any statement in the SQL
tab. **Experimental until the manual check of `docs/notes/clickhouse-01-manual-check.md` is
done:** start TableMax with `TABLEMAX_EXPERIMENTAL=clickhouse` to see it.

**Connecting.** TableMax speaks ClickHouse's **HTTP interface**: port 8123 (8443 with TLS, the
port follows the SSL mode while you have not changed it). The native protocol (9000, 9440) is
not used and the form says so. User empty means `default`; an empty Database means the user's
default database; the password lives in the keyring, is asked each time, or is empty. URLs are
`clickhouse://user@host:port/database?sslmode=…` (never a password; other parameters, such as a
server setting, are dropped with a warning). The test stack is HTTP on `127.0.0.1:18123`, HTTPS
on `18443`, users `tablemax` and `reader`.

**TLS.** Modes **Disable**, **Require** (encrypted, certificate not checked), **Verify CA**
and **Verify-full** (system roots or **CA…**, which may hold several certificates), and a
client certificate. There is no **Prefer** (HTTP and HTTPS are two ports); a URL asking for it
is read as Disable. Without TLS the password crosses the network in clear text (a request
header): the form warns about it. Default: Verify-full for a remote host, Disable for a local
one or behind SSH.

**SSH.** A tunnel works like for the other engines and nothing listens on your machine; Verify-full
still checks the server's own name through the tunnel.

**Browsing.** Databases take the role of schemas (system databases included). Under one:
**Tables** (every storage engine, `Distributed`, `Merge`, `Buffer`...) and **Views** (views,
materialized views and dictionaries; the `.inner` tables of a materialized view are hidden).
`Ctrl+P` and the completion catalog list them like the other engines. The grid never reads a
stream engine (Kafka, RabbitMQ, NATS, FileLog...): opening one shows the server's error and
consumes no message.

**The grid is read only.** Pages, sorting, filters (`ILIKE` included; `contains` escapes `%` and
`_`), the row count (capped on large tables), copy as TSV, CSV, JSON or `INSERT`, and a read
only row detail. The tab says why it cannot be edited, there is no pending changes panel, and no
write is sent from the grid. Change data in the SQL tab.

**Structure.** Columns with their full type (`LowCardinality(Nullable(String))`), nullable,
`DEFAULT`, `MATERIALIZED` and `ALIAS` marked generated, comments; the primary key (not unique) and
the data skipping indexes; no foreign keys. **DDL** is the server's `SHOW CREATE TABLE`
(`SHOW CREATE DICTIONARY` for a dictionary). Read only: no structure editing.

**The SQL tab.** Each tab has its own server session: `USE`, `SET` and temporary tables last as
long as the tab. Highlighting, completion, formatting, comments, history and saved queries work as
for the other engines; Run adds `LIMIT n` to a `SELECT` that has none (before `SETTINGS` and
`FORMAT`). A statement with its own `FORMAT` clause shows the server's raw output as text, one
row per line; a write shows the rows it wrote when the server counts them. The tab keeps the first
10,000 rows (a banner says "truncated") and stops reading; a value of hundreds of megabytes is
shown as a preview. A server error in the middle of a result is an error, never a short result
shown as complete. **Cancel** returns at once and kills the query on the server (reads and
`INSERT ... SELECT` alike); the tab stays usable.

**Safe mode.** Reads are `SELECT`, `WITH`, `SHOW`, `DESCRIBE`, `EXISTS` and `EXPLAIN` of a read;
everything else is a write and asks for confirmation on a `prod` connection. Every read also goes
out with the server's `readonly = 2`, so a statement taken for a read that writes is refused by the
server. A text it is not sure about (an unknown function in a table position, a statement over
256 KiB, a lifted `max_...` limit) is a write. A table function that takes credentials
(`remote`, `mysql`, `s3`, `url`...) never reaches the history.

**Export.** A table or a filtered grid goes to CSV, JSON or a SQL file, streamed row by row
with the values whole (a value above 32 MiB is refused, never cut). Exporting a SQL tab's result
is not offered on ClickHouse yet (the tab runs in a server session the export does not share).

**Read only accounts.** A user with `readonly = 1` works: TableMax sends no setting for it (the
server would refuse them) and reads its results with `FORMAT` added to the text. Without
`SELECT(query_id, user, query) ON system.processes` the server refuses `KILL QUERY`: Cancel returns at
once but the query may run on until it ends, and the next statement of the tab can wait for it
(#689). Without a grant on `system.data_skipping_indices` the skip indexes are left out.

**What it does not do yet.** Writing from the grid, import (step 2); live progress, the process
list, `FINAL`, dedicated sidebar sections for materialized views and dictionaries (step 3);
HTTP paths and proxies, clusters, JWT and certificate authentication (step 4); the native
protocol, never. Row edits, boards, diagrams, users, backup and routines are not offered. After a
`SET` in a SQL tab every later statement of that tab asks for confirmation on a protected
connection (#643, #982): the notes of `docs/notes/clickhouse-01-followups.md` list the
limits of each merged pull request.

## Import and export

TableMax writes a table, a filtered grid, a page, some selected rows or a whole query result
to a file, and reads a CSV file into a table. Both run as background jobs: they stream, they
can be cancelled, and they never hold a whole table or file in memory. They are offered on
PostgreSQL, MySQL / MariaDB and SQLite; a MongoDB connection has neither (it is read only).
**Transfers** in the toolbar lists the running and finished jobs of the workspace (at most
4 running at a time per workspace), with Cancel and the path of a finished file.

### Export

Entries: **Export...** in the sidebar's menu of a table or view; **Export** in the filter
bar and the **Export** group of the grid's menus (**All rows...**, **Current page...**,
**Selected rows...**); **Export...** in a SQL tab's result bar; the palette actions
**Export Table...** and **Export Result...**. None has a shortcut.

- **What is exported**: a whole table or view; the rows the grid shows through its applied
  filters and sort; the rows of the current page; or the whole result of a statement. Chosen
  columns only, in the order you set (Alt+Up / Alt+Down).
- **Selected rows** are read again from the database by their row key, so values are
  complete. At most 1,000 rows can be selected for an export; the entry is off, and says
  why, on a view, a table without a row key, with only new (uncommitted) rows selected, or
  with more than 1,000 rows selected. Pending edits are not exported.
- **A SQL result** is the statement run again as a stream on the tab's own session, without
  the automatic `LIMIT`, so it goes past the 10,000 rows the tab keeps. Only a statement
  the tab ran and that reads (`SELECT`, `WITH`, `VALUES`, `SHOW`...) is accepted; a write,
  DDL, several statements or a statement the tab did not run is refused. The tab is busy
  while it runs, and its Cancel stops the export. On MySQL / MariaDB the export is refused
  while the tab has an open transaction (or autocommit is off): commit or roll back first.
  A cancelled export there closes the tab's connection, and the tab reconnects on its next run.
- **Formats**: CSV (delimiter `,` `;` Tab or `|`, header on or off, NULL written as empty,
  `NULL` or `\N`, LF or CRLF, optional UTF-8 BOM); JSON (an array of objects); SQL (`INSERT`
  statements, 1 to 1,000 rows each, with optional `CREATE TABLE` and, with it, `DROP TABLE IF
  EXISTS`; for a view or a result you give the table name the INSERTs go to, and no `CREATE`
  or `DROP` is written). Files are the same text as the grid's Copy formats, plus a final
  line break. The last format and options are remembered.
- **Values are whole**: text, JSON and binary are read in full. If a value cannot be read in
  full the export fails; it never writes a cut value.
- **Safe mode**: exporting a table never asks. Exporting a SQL result asks only on
  **Confirm all queries**, because the statement is run again.

### Import from CSV

Entries: **Import from CSV...** in the sidebar's table menu, **Import** in the grid's menu of
a table tab, the palette action **Import CSV...**. TableMax opens the file picker itself,
detects the delimiter (`,` `;` Tab `|`) and the encoding, and shows a 100-row preview.

- **File**: UTF-8 (BOM allowed) or Windows-1252; UTF-16 files are refused with a message.
  You can change the delimiter, quote, encoding and header. A record is limited to 64 MiB and
  16,384 fields. There is no limit on the file size or the number of rows.
- **NULL text**: a field equal to this text (at most 64 characters; empty by default, so an
  empty field is NULL) becomes NULL.
- **Mapping**: each field of the file goes to a column of the table, or **Do not import**.
  **By name** and **By position** fill it in; generated columns are never offered. Binary
  columns take `0x<hex>`.
- **New table**: choose **New table...** as the target. The name defaults to the file name;
  each column has a name and a type guessed from the first 1,000 records (at most 16 MiB):
  integers, decimals, dates and timestamps only when every value keeps its text exactly
  (`007` and `+5` stay text). Types can be edited; **Detect types** and **All text** reset
  them. **Add an id column** makes the table editable in the grid. An existing table or view
  name is refused; nothing is replaced or appended.
- **One transaction, all or nothing**: if a row is refused, nothing is written and the
  message gives the line and column of the file (never the value); when the failure is a
  conflict with a row of the same batch it gives a range of lines. Cancelling writes nothing.
- **Values that would change are refused**: on MySQL / MariaDB an integer column takes only
  `[+-]digits`, a decimal no more decimals than its scale, a `BIT` column only `0x<hex>`;
  other values are refused with their line and column rather than converted silently.
- **New table on failure**: on PostgreSQL and SQLite the `CREATE TABLE` is part of the
  transaction and is rolled back with it. MySQL / MariaDB cannot roll a `CREATE TABLE` back:
  TableMax drops the table it created, and says so; if the drop fails, or the outcome of the
  commit is unknown, the table is left and the message tells you to check it.
- **Refused up front**: views, sequences, engines without transactions, and on MySQL /
  MariaDB tables with an `INSERT` trigger.
- **Safe mode**: an import is a write. On a connection that confirms writes, the window shows
  the statements (the `CREATE TABLE` first, then the first `INSERT`) and nothing is
  connected or read beyond the preview until you confirm.
- **Done**: the tabs of the table reload; for a new table the sidebar reloads.

### Partial files and what stays on disk

An export writes to a hidden file `.<name>.<8 hex>.tablemax-part` in the folder you chose,
then renames it to the name you chose when it is complete. A cancelled or failed export, or
quitting TableMax during an export, leaves no final file and removes the partial one; a file
that already had that name is replaced only by the final rename. TableMax only opens the
file dialogs itself: the app has no permission to read or write other paths, and nothing is
sent anywhere but the database and the file you chose.

Not yet: Excel files, exporting several tables at once, conflict handling on import (update
or replace), other encodings, and MongoDB.

## Diagrams

TableMax draws the tables of a schema and their foreign keys as an ER diagram, on PostgreSQL,
MySQL, MariaDB and SQLite (not MongoDB: no entry is offered there). **Experimental until the
manual check of `docs/notes/er-diagrams-01-manual-check.md` is done:** start TableMax with
`TABLEMAX_EXPERIMENTAL=diagrams` to see it.

**Opening.** `Ctrl+P`, **Open ER Diagram** (the current schema of the workspace), or the menu of a
table in the sidebar, **Show in Diagram** (also **Show Table in Diagram** in the palette, on a
table tab). A diagram is one tab per workspace and schema (the tab is called `Diagram: <schema>`
and can be renamed); opening it again shows the open one. The tab reads the catalog on a
connection of its own, in a fixed number of queries whatever the number of tables, shows
**Reading schema…** with **Cancel**, and reads again with **Reload** (`Ctrl+R`) or Refresh. A
restored tab reads again when it is shown. Navigation never waits for the read.

**What is drawn.** Tables only (views are not drawn; a partitioned PostgreSQL table is one
table). Each table is a box: its name, then a row per column with its type and the `PK` and `FK`
badges (the first 40 columns, then the key columns, then "+ N more columns"); **Keys Only**
shows the key columns alone. Each foreign key is a link from its column to the referenced one,
in crow's foot notation: one (a bar) on the referenced side, a zero-or-one circle when a column
of the key accepts `NULL`, many (the foot) on the side that references, or one when the key's
columns are the primary key or a unique key. A table that references a table of another schema
or a table that does not exist is drawn as a dashed placeholder (`not found`). A schema of more
than 2,000 tables is not drawn: the tab says so.

**Mouse.** Wheel scrolls (Shift: sideways); `Ctrl` + wheel or a pinch zooms (10 % to 200 %)
around the pointer; drag the background, or use the middle button or `Space`, to pan; drag a
table to move it (its links follow, `Esc` puts it back); click selects (its links light up),
double-click opens its data. Text is drawn at 50 % and more; between 20 % and 50 % only table
names; below, boxes.

**Keyboard.** The diagram area is one tab stop (`Tab` leaves it). Arrow keys move to the nearest
table that way and the view follows, `Home` and `End` go to the first and last table by name,
`Enter` opens the data, `Space` selects, `Shift` + arrow moves the table by 16 px, `+` and `-`
zoom, `0` fits the diagram, `Esc` clears the selection, and any other character starts a search
in Find. A screen reader hears the area as "Diagram of schema `public`: 312 tables, 455
relationships" and each table reached with its columns and links; the **Tables Panel** holds
the same information as text.

**Toolbar and panel.** Zoom out, the zoom level (click: 100 %), zoom in, **Fit**, **Keys Only**,
**Reset Layout**, **Find table** (filters the panel, marks the tables found; `Enter` selects and
centres the first), **Neighbours** with a depth of 1 or 2 links (the selected table and the
tables it references or that reference it, laid out apart; **All tables** returns to the saved
layout), **Open Data**, **Refresh**, **Export** and the **Tables Panel**. The panel lists the
tables (searchable), and for the selected one its columns (name, type, key, nullable),
**References** and **Referenced by** (a button each: it selects and centres the other table),
**Open Data**, **Open Structure** and **Show Neighbours**.

**Positions.** The first layout is automatic (referenced tables left, the ones that reference
them right, isolated tables in a grid at the end) and is computed off the interface thread, the
same for the same schema. As soon as you move a table the positions of all tables and the view
are kept on this machine for that connection, database and schema (the 50 most recent diagrams).
On return the diagram takes them again; new tables are placed on the right of the set and a line
says so, tables that were dropped are forgotten. **Reset Layout** forgets the saved places. The
Neighbours view does not save its positions.

**Export.** **Export** gives **PNG Image…** or **SVG Image…** for what is shown (every table, or
the neighbours; Keys Only respected), whole and at full detail whatever the zoom, in the current
theme, with no selection or highlight; the native save dialog opens (`<schema>-diagram.png`).
PNG is drawn at twice the size of the diagram, reduced to fit 16,384 px on a side and 64 million
pixels; below half that scale it is refused with "Too large for PNG; export as SVG". SVG is plain
vector text without script, link or embedded font. The result is "Saved <file name>" (the folder is
not shown).

**What it does not do yet.** Views and their dependencies, several schemas in one diagram, named
sub-set diagrams, a mini map, grouping by name prefix, orthogonal links routed around tables, the
path between two tables, copy to the clipboard, reading by neighbourhood above 2,000 tables
(step 2); drawing a link to create a foreign key and every edit (step 3, through structure
editing); relations inferred for MongoDB (step 4). The notes of
`docs/notes/er-diagrams-01-followups.md` list the details.

## Safe mode

Each connection has a safe mode, set in its form or from the toolbar: **Off**, **Confirm
writes** or **Confirm all queries**. A connection tagged `prod` uses **Confirm writes**
unless you choose another one. The statements that need a confirmation are shown in a
dialog and nothing of the batch is sent until you confirm; grid commits go through the same
dialog.

With **Confirm writes**, a statement runs without asking only when TableMax is sure that it
reads: `SELECT`, `WITH`, `VALUES`, `SHOW`, and `EXPLAIN` without `ANALYZE`. Everything else
asks, and so does a query that:

- writes or locks anyway (`SELECT … INTO`, `SELECT … FOR UPDATE`, a `WITH` holding an
  `UPDATE`);
- calls a built-in function known to act on the server or on other sessions:
  `pg_terminate_backend`, `pg_cancel_backend`, `nextval`, `setval`, `set_config`, advisory
  locks, large object writers, `dblink`…; MySQL / MariaDB `GET_LOCK` and MariaDB sequences;
  SQLite `load_extension`;
- TableMax cannot read with certainty.

**Known limit: your own functions are not recognised.** TableMax knows built-in functions
by name; it cannot know what other code does. A `SELECT` that calls a user-defined
function, reads a view built on one, or calls a function of an extension that is not in its
list (pg_cron `cron.schedule`, PostGIS `DropGeometryTable`, TimescaleDB, pg_net…) is taken
for a read and runs without a confirmation. Only **Confirm all queries** covers these.
Functions that only read a server file (`pg_read_file`, `LOAD_FILE`) or wait (`pg_sleep`,
`SLEEP`) are reads too.

The other way round, a name can ask for a confirmation it does not need: in PostgreSQL
`x.f` calls `f(x)`, so a column named like one of these functions (`t.setval`) asks.

## Settings and keyboard shortcuts

**Settings** (`Ctrl+,`, or the button at the bottom of the open connections column) has
five sections: **General** (system title bar, [updates](#updates), version), **Table** (page size, exact count
threshold), **Editor** (Auto LIMIT), **Fonts & Themes** (System / Light / Dark, **Interface
size** 90 % to 130 %, data and editor font sizes, editor font) and **Keymap**, where the
shortcuts below can be changed (press one of an action's combinations, then the new one:
only that combination changes, the action's other ones stay; one already in use is refused)
or reset. The grid's plain keys are fixed: `Enter` (Quick Look), `Space`
(row details), `Delete` (delete rows), `Esc` and `Ctrl+click`. While it has the focus the
grid also keeps `Ctrl+A`, `Ctrl+Enter`, `Ctrl` / `Ctrl+Shift` / `Alt` with an arrow and `Esc`
with any modifier: Settings refuses them only to the actions that would see them after the
grid. Back / Forward, the page keys, the views, Columns, Reload and the row actions (row
details, copy, duplicate, delete) read them first and may use them, as Back (`Alt+←`) and
Previous page (`Ctrl+←`) do by default. The SQL editor's own keys (`Ctrl+F` find, `Ctrl+Z`
/ `Ctrl+Y` undo / redo, `Ctrl+D` next occurrence, `F3`, `Alt` / `Ctrl` with an arrow…) are
refused to the editor's actions and to the global and SQL tab ones, and `Ctrl+C` / `Ctrl+X`
/ `Ctrl+V` to every action.

The defaults, on Linux and Windows. On macOS `Ctrl` is `⌘` and `Alt` is `⌥`, except
`Ctrl+Tab`, `Ctrl+Shift+Tab` and `Ctrl+Space`, which stay `Ctrl`; the other macOS
differences are in the last column.

| Where | Shortcut | Action | macOS |
|---|---|---|---|
| Everywhere | `Ctrl+P` | Open anything (`>` for actions) | |
| | `Ctrl+K` | Open a database or schema | |
| | `Ctrl+Shift+K` | Show the connection list | |
| | `Ctrl+N` | New connection | |
| | `Ctrl+,` | Settings | |
| | `Ctrl+T` / `Ctrl+E` | New SQL tab / open the SQL editor (new SQL tab) | |
| | `Ctrl+W` | Close the tab | |
| | `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab, most recent first | |
| | `Ctrl+]` / `Ctrl+[`, `Ctrl+PageDown` / `Ctrl+PageUp` | Next / previous tab in bar order | |
| | `Ctrl+1`, `Ctrl+2`, `Ctrl+3`, `Ctrl+4`, `Ctrl+5`, `Ctrl+6`, `Ctrl+7`, `Ctrl+8`, `Ctrl+9` | Go to tab 1 … 9 | |
| | `Ctrl+Shift+]` / `Ctrl+Shift+[`, `Ctrl+Shift+PageDown` / `Ctrl+Shift+PageUp` | Next / previous open connection | |
| | `Alt+←` / `Alt+→` | Back (the foreign key trail first) / forward | |
| | `Ctrl+0` | Show or hide the sidebar | |
| | `Ctrl+Shift+F` | Search the sidebar (in the editor: format) | |
| | `Ctrl+Shift+H` | Show the query history | |
| | `Ctrl+R` | Reload the sidebar and the table data | |
| | `Ctrl+Shift+R` | Reconnect the connection shown (connects a disconnected one) | |
| | `Ctrl+=` (`Ctrl+Shift+=`, `Ctrl+Num +`) / `Ctrl+-` (`Ctrl+Num −`) | Larger / smaller data and editor fonts | |
| Workspace | `Ctrl+Shift+D` | Split the workspace into two panes, or close the split | |
| | `F6` | Next pane | |
| | `Shift+F6` | Previous pane | |
| Table tabs | `Ctrl+S` | Commit the pending changes | |
| | `Ctrl+Shift+Backspace` | Discard the pending changes (asks first) | |
| | `Ctrl+Shift+P` | Preview the SQL of the pending changes | |
| | `Ctrl+Space`, `Space` in the grid | Show or hide the row details | |
| | `Alt+1` / `Alt+2` / `Alt+3` | Data / Structure / Index | also `⌘+⌥+[` / `⌘+⌥+]` |
| | `Alt+R` | Reload this table's data | `⌘+⌥+R` |
| | `Ctrl+F` | Show or hide the filter bar | |
| | `Alt+F` | Columns | `⌘+⌥+F` |
| | `Alt+V` | Documents tab (MongoDB): switch the view, Table / JSON / Tree | `⌘+⌥+V` |
| | `Ctrl+I` | Add a row | |
| Table grid | `Enter` / `Alt+Enter` | Quick Look / edit the cell | |
| | `Ctrl+Shift+C` | Copy the selected cells | |
| | `Ctrl+D` | Duplicate the selected rows | |
| | `Ctrl+Backspace`, `Delete` | Delete the selected rows | |
| | `Ctrl+←` / `Ctrl+→` | Previous / next page | |
| | `Ctrl+click` | Follow a foreign key | |
| Filter bar | `Ctrl+B` | Turn the condition on or off | |
| | `Ctrl+I` / `Ctrl+Shift+I` | Add a condition after this one / remove it | |
| | `Ctrl+Enter` / `Ctrl+Shift+Enter` | Apply all, joined by AND / by OR | |
| | `Ctrl+↑` / `Ctrl+↓` | Previous / next condition | |
| | `Alt+C` / `Alt+O` | Jump to the column / the operator | `⌘+←` / `⌘+→` |
| | `Esc` | Hide the bar | |
| SQL tabs | `Ctrl+S` | Save the query | |
| | `Space`, `Ctrl+Space` in the results grid | Show or hide the row details | |
| SQL editor | `Ctrl+Enter` / `Ctrl+Shift+Enter` | Run the current statement (or the selection) / all | |
| | `Ctrl+I`, `Ctrl+Shift+F` | Format (Beautify) | |
| | `Ctrl+/` | Comment or uncomment the lines | |
| | `Ctrl+Space` | Show completions | |
| Connection list | `Ctrl+F` | Search the list | |

A shortcut acts only where it belongs: in a text field or the editor, keys such as
`Ctrl+←`, `Ctrl+I` or `Space` keep their usual text meaning.

Letters and punctuation follow the character your layout types, and the digit row stays
digits: on QWERTZ `Ctrl+/` is `Ctrl+Shift+7`; on AZERTY `Ctrl+,` is the "," key and
`Ctrl+-` is the ")" key or the keypad's − (the "-" key is `Ctrl+6`). `Ctrl` and a "+" key
typed without Shift enlarge the fonts (QWERTZ, Nordic layouts); on QWERTZ that key is no
longer `Ctrl+]`, so the next tab is `Ctrl+Tab` or `Ctrl+PageDown`. On a non-Latin layout
(Russian, Hebrew, Greek…) keys go by their US legend, as in browsers: `Ctrl+/` is the "/"
key. TableMax tells the layout from the last letter you typed, so right after switching
layouts type one letter before using a punctuation shortcut. The keypad's Enter works as
Enter.

## Test databases

Host tools needed by `pnpm test:rust`: `docker compose` (v2), `openssl` and `ssh-keygen`
(test certificates and keys), `ssh-agent` and `ssh-add` (agent authentication test);
`pnpm demo:db` also needs `sqlite3`. Bind mounts carry the SELinux `z` option, so
Fedora/RHEL hosts work as is.

`scripts/test-dbs.sh up|down|env` manages PostgreSQL 16 (port 54321), MySQL 8.4 (33061),
MariaDB 11.4 (33062), MongoDB 7.0 (27117; users `root` and `reader`, read only on
`tablemax_test`), ClickHouse 25.8 (HTTP on 18123, HTTPS on 18443 with the test
certificate; users `tablemax` and `reader`, `readonly = 1` with `SELECT` on
`tablemax_test`), Redis 7 (63791, TLS on 63792 with the test certificate; users `default`
and `reader`, read only without the dangerous commands; `tests/docker/redis.conf`) and a
test sshd (2222, user `tunnel`) via `docker-compose.test.yml`
(project `tablemax-test`). `up` first runs `scripts/test-secrets.sh`, which generates the
throwaway TLS certificates and SSH keys into `.test-secrets/` (gitignored; existing keys
are kept, missing ones are added). `scripts/test-dbs.sh env` prints the `TABLEMAX_TEST_*`
exports, and `scripts/test-dbs.sh down` stops the containers and deletes their volumes.
The test sshd host keys (Ed25519 and ECDSA) are generated once in `.test-secrets/ssh/host/`,
so their fingerprints survive image rebuilds. `pnpm demo:db` seeds a demo database and
registers demo connections.

`up` then runs `scripts/test-tools.sh`, which installs the native backup tools the backup tests
drive under `${XDG_CACHE_HOME:-~/.cache}/tablemax/test-tools/` (outside the repository, so every worktree shares one download; `TABLEMAX_TEST_TOOLS_DIR` overrides it), in a folder named by the
fingerprint of the pinned list: `pg_dump`, `pg_restore` and `psql` 16, `mysqldump`
and `mysql` 8.0, `mariadb-dump` and `mariadb` 10.11 (Ubuntu 24.04 packages), and
`mariadb-dump` 11.4 (`mariadb114/`, from MariaDB's own archive, built for Ubuntu 24.04:
Connector/C 3.4, zero-configuration TLS). Each is fetched by exact URL, checked against the
SHA-256 written in the script and unpacked with `dpkg-deb -x` (no root, no apt, so the MySQL
and MariaDB clients sit side by side), behind a small wrapper that sets `LD_LIBRARY_PATH`.
The second `up` downloads nothing; a changed list of packages installs into a new folder
beside the old ones (older folders can be deleted by hand). `env` prints
`TABLEMAX_TEST_TOOLS_DIR`, that folder (`scripts/test-tools.sh --print-dir`), which the
tests use (`common::tool_folders()`); CI caches the base folder by the script's hash. Needs
`curl`, `dpkg-deb`, `sha256sum` and `ldd`, on x86_64 Linux.

SQL Server 2022 is part of the stack on demand only: it needs about 2 GB of RAM and its
image (2 GB on disk) exists for amd64 only. `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust` (or
`TABLEMAX_TEST_SQLSERVER=1 scripts/test-dbs.sh up`, then the same variable for `env`) starts
the `mssql` service on port 14331 and seeds it from `tests/docker/mssql-init.sql`: databases
`tablemax_test` and `tablemax_other`, logins `sa` and `reader` (read only on
`tablemax_test`), both with the fake test password `Tablemax-test-1`. Without the variable
the container is not started and the SQL Server tests skip (`cargo test -- --nocapture`
shows the message). The image is Microsoft's Developer edition, free for development and
tests only; starting it accepts its licence terms (`ACCEPT_EULA=Y` in
`docker-compose.test.yml`). `scripts/test-dbs.sh down` stops it with the rest.

### Two worktrees side by side

Each checkout has its own `.test-secrets/`. To run the tests of two worktrees at the same
time, give the second one its own compose project and host ports (the defaults are
`tablemax-test`, 54321, 33061, 33062, 2222 and 27117, then 18123 and 18443 for
ClickHouse, 63791 and 63792 for Redis; plus `TABLEMAX_TEST_MSSQL_PORT`, default 14331, when
both run SQL Server), and keep them set for every command:

```bash
export TABLEMAX_TEST_PROJECT=tablemax-test-b TABLEMAX_TEST_PG_PORT=55321 \
  TABLEMAX_TEST_MYSQL_PORT=34061 TABLEMAX_TEST_MARIADB_PORT=34062 TABLEMAX_TEST_SSH_PORT=3222 \
  TABLEMAX_TEST_MONGO_PORT=27217 \
  TABLEMAX_TEST_CLICKHOUSE_PORT=19123 TABLEMAX_TEST_CLICKHOUSE_TLS_PORT=19443 \
  TABLEMAX_TEST_REDIS_PORT=64791 TABLEMAX_TEST_REDIS_TLS_PORT=64792
pnpm test:rust               # `env` then exports URLs with these ports
scripts/test-dbs.sh down     # stops this project only
```

`pnpm demo:db` follows the same variables.
