# Distribution step 1 « Windows, macOS, updates » — follow-ups

Plan: `docs/superpowers/plans/2026-12-08-tablemax-distribution-01.md`; spec
`docs/superpowers/specs/2026-12-08-tablemax-distribution-design.md`. What the tasks left
outside their scope, as their pull requests and issues say it (the issue is the source of
truth for each; this list says why it matters for the step). Nothing here blocks the
update feature itself.

## The update key and the release job

- #859 — a separate job that holds the update key and installs only the signer, instead of
  the `publish` job's full `pnpm install --frozen-lockfile --ignore-scripts` (a follow-up of the
  security review of #852). Until then the key is protected by the environment `release`
  (a required reviewer, no administrator bypass, tags `v*` only), pinned pnpm and Node, and
  `--ignore-scripts`.
- #857 — the release skill checks the environment's reviewer and the `v*` tag ruleset before
  tagging, and says in step 6 that the publish job waits for approval. Done in the pull
  request of Task 16 when it carries `Closes #857`.
- The secret guard has no rule for the updater private key (`rsign encrypted secret key`, in
  clear or base64) and no test `check_no_secrets_flags_updater_private_key`: the plan asked for
  them, #852 left them out because a change to the guard needs the owner's explicit OK. A small
  pull request of its own, with that OK. (Related: #592, follow-ups of the guard.)
- Losing the private key means no installed copy can update again; the owner's backup is
  the only remedy (README "Cutting a release").

## The updater

- A `.deb` only gets a notice and a download link; an apt repository would update it
  (spec distribution, step 3). The Copy Download Link button opens nothing, on purpose (no new
  capability).
- The first version that has Updates must be installed by hand; its release notes should
  say so in plain words when it is cut (README "Updates" says it already).
- On macOS an update comes with a Keychain question for each saved password (ad hoc signature,
  no Apple Developer ID): the spec puts the fix in step 2.
- #750 — sign the Windows installer; today SmartScreen warns on the first install (the
  update itself is verified by the minisign signature, which Windows does not see).
- The end-to-end tests use a debug build with a test hook and a local feed, not the release
  binary: the real release's first update is the manual check in
  `docs/notes/distribution-01-manual-check.md` (L1, M10, W7). The relaunch after an update
  does not keep the old process's environment (macOS goes through LaunchServices, the NSIS
  installer relaunches the app itself), which is why the e2e scripts start the new version
  themselves when the hook variable is missing (#863).

## Windows and macOS (open issues of the area)

- #455 (done) — Windows SSH agent hardening: each agent pipe's server is checked (owner of
  the pipe object and server process user: the user, Administrators or SYSTEM; the user for
  Pageant), each agent request is bounded, Pageant is found by its pipe and its old
  window-message transport is no longer used. Pageant has no CI test (no PuTTY on the
  runners): its pipe name is a unit test, a real try is W5 of the manual check.
- #839 — SSH config on Windows: `Include` and config files with a write ACE for others.
- #450 and #793 — Windows: the app takes 3 to 4.5 s to exit on WebView2 131, past the close
  gate's fallback; the main window sometimes stays blank on windows-2022.
- #378 and #435 — macOS: Option+letter starts a grid cell edit and swallows Alt+letter
  shortcuts; a Mac-only `Mod+Alt+<key>` binding becomes AltGr on other layouts.
- #730 — the real-runtime IPC test in CI under Xvfb, and on Windows and macOS runners.
- #449 and #448 — Linux AppImage tooling: a real FUSE mount in the smoke test, our own copy of
  the pinned tools.

## Not done on purpose

- Multiple windows on macOS (Dock ▸ Quit with two windows: manual check #526 step 15),
  notarisation, Windows ARM64, Linux arm64, MSI, `.rpm`, Flatpak, a beta channel
  (`latest-beta.json`): later steps of the spec (§2).
- A pre-release is never GitHub's "latest": the first beta has no `latest.json` at the update
  address, and a later beta is never offered through it (only the last stable release is).
