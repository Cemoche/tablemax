---
name: release
description: Cut a TableMax release end to end — pick the version, bump it through an issue and a PR, tag the merged commit after an explicit confirmation, watch the Release workflow, and check the published files. Use when the user asks to make, cut or publish a release or a version (e.g. "fais une release", "publish v0.2.0", "sors une beta").
argument-hint: "[version, e.g. 0.2.0 or 0.2.0-beta.1]"
---

# Release

Argument: `$ARGUMENTS` (optional version, without `v`). This follows README "Cutting a
release": the version lives in `package.json`, `src-tauri/tauri.conf.json`,
`src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`; a pushed tag `v<version>` on a `main`
commit makes `.github/workflows/release.yml` build on Ubuntu 22.04, on Windows and on macOS
(universal), smoke-test the Linux packages on Ubuntu 24.04, the Windows installer on Windows
Server 2022 and 2025 and the DMG on an Apple Silicon and an Intel macOS runner, and, when
every smoke test passed, publish the GitHub Release (`.deb`, AppImage, Windows installer,
macOS DMG, macOS update archive `.app.tar.gz`, the update manifest `latest.json`,
`SHA256SUMS`). Its text is the install and checksum notes followed by the curated
notes of the version, `docs/release-notes/<version>.md`, written in the version PR (never a
generated list of PR titles). The Windows installer is **not signed** (no code-signing
certificate) and the macOS app is **experimental, signed ad hoc and not notarised** (no Apple
Developer ID): the release notes and README "Download" say so. The update files are signed
by the sign job only, with the updater key of the GitHub environment `release` (secrets
`TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, set once by the owner:
README "Cutting a release"); nothing here handles that key, and you never read, print or set it.

**Hard rules**
- **Pushing the tag publishes a public release: never push it without the user's explicit
  "yes" in this conversation, given after you showed the summary of step 5.** A general
  "go ahead" given earlier does not count.
- **The owner merges** (`CLAUDE.md`): you never merge the version PR on your own initiative.
  Ask the user to merge it, or to tell you to; a "merge it" from the user is the owner merging
  through you.
- Tag only a commit that is on `origin/main`, whose four files hold the version, that has the
  version's notes, and whose CI, Portability and Frontend on Windows (`frontend-windows.yml`) runs are green (step 4).
- The release notes announce only what the default build of that version **shows**: never a
  feature behind an experimental flag or a capability that is off (the rule and the "do not
  announce" list: `docs/release-notes/README.md`).
- Never reuse a version that already has a GitHub Release, never delete or edit a published
  release, never force-push. Moving a tag is allowed only when **no** release exists for it
  (step 7).
- Talk to the user in their language; issue, PR and commit text in English.

Helper used below — the four version files and the release notes of a commit, extracted to
check them without a checkout:

```bash
tree_at() { # $1 = commit; prints a temp dir holding its four version files and docs/release-notes/
  local d; d="$(mktemp -d)"
  git archive "$1" package.json src-tauri/tauri.conf.json src-tauri/Cargo.toml src-tauri/Cargo.lock \
    docs/release-notes | tar -x -C "$d"
  echo "$d"
}
```

## 1. State

```bash
gh auth status --active --json hosts --jq '.hosts[][] | select(.active) | .login'
gh api 'repos/{owner}/{repo}' --jq '.permissions | {admin, maintain}'
git fetch origin --tags
gh release list --exclude-pre-releases --limit 1 --json tagName,publishedAt   # last stable release
gh release list --limit 5                                                       # incl. prereleases
git show origin/main:package.json | jq -r .version                             # version on main
gh run list --workflow release.yml --limit 3
```

- No `admin` / `maintain` permission → stop: releases are cut by the maintainers.
- **The protections around the update key** (read-only; both must hold, otherwise stop and tell
  the owner, who sets them in the repository settings: never set them yourself). The sign
  job (the only one with the updater key; publish runs after it) runs in the environment
  `release`, which holds that key: it needs a required
  reviewer, and no administrator bypass of it. Tags `v*` are covered by an active ruleset that
  restricts creating, updating and deleting them:
  ```bash
  gh api 'repos/{owner}/{repo}/environments/release' --jq '{admins_bypass: .can_admins_bypass, reviewers: [.protection_rules[] | select(.type == "required_reviewers") | .reviewers[].reviewer.login]}'
  # must show "admins_bypass":false and at least one reviewer
  for id in $(gh api 'repos/{owner}/{repo}/rulesets' --jq '.[] | select(.target == "tag" and .enforcement == "active") | .id'); do
    gh api "repos/{owner}/{repo}/rulesets/$id" --jq 'select(.conditions.ref_name.include | index("refs/tags/v*")) | "\(.name): \([.rules[].type] | sort | join(" "))"'
  done
  # must print a line that holds creation, deletion and update
  ```
  A missing environment (404), no reviewer, `admins_bypass` true, or no such line: stop.
- A Release run in progress or queued → say so and wait (`gh run watch <id>`).
- `LAST` = the last stable release's tag; **none** → this is the first release: the range is
  all of `origin/main`.
- What the release would contain (titles **and** bodies, for breaking changes):
  ```bash
  git log --format='%h %s%n%b' "$LAST"..origin/main      # or origin/main when there is no LAST
  ```
- Nothing in the range → say there is nothing to release and stop, unless the user insists
  (a rebuild: next **patch**).

## 2. Choose the version

If the user gave one, check it: `<major>.<minor>.<patch>[-suffix]`, greater than `LAST`, no
release and no tag with that name. Otherwise propose one from the **user-visible** changes in
the range: commits whose type is `feat`, `fix`, `perf` or `security` **and** whose scope is
not internal tooling (`claude`, `ci`, `release`, `scripts`, `test`, `docs`, `deps`, `git`):

- a `!` after the type, or `BREAKING` in a body → next **minor** while the major is 0
  (`0.x`), next major from 1.0;
- any user-visible `feat` → next **minor**;
- otherwise (user-visible fixes, perf, security, or nothing user-visible) → next **patch**;
- a beta / rc on request → `<next>-beta.N` / `-rc.N` (N = 1 + the highest existing one; a
  GitHub prerelease).
- **Debian ordering**: dpkg reads `X.Y.Z-beta.N` as `X.Y.Z` plus a Debian revision and ranks
  it **above** `X.Y.Z` (`dpkg --compare-versions 0.2.0-beta.1 gt 0.2.0` is true), so a `X.Y.Z`
  `.deb` would be a downgrade that apt does not install over the beta. The stable release that
  follows `X.Y.Z-<suffix>` is therefore `X.Y.(Z+1)` (or a higher minor / major), never `X.Y.Z`:
  when `git tag -l "vX.Y.Z-*"` lists anything, do not propose `X.Y.Z`, and say why.
  `release-bump.sh` refuses it too (local tags), and so does the Release workflow on the tag
  (origin's tags), both through `scripts/release-check-order.sh`.

Show: last release, proposed version and why, the user-visible changes (one line each), and
how many internal commits are left out — then ask the user to confirm the version.

## 3. Bump the version (issue → branch → PR)

Skip this step when `origin/main` already holds the version and its notes:
`d="$(tree_at origin/main)"; RELEASE_ROOT="$d" bash scripts/release-check-version.sh v<version> && RELEASE_ROOT="$d" bash scripts/release-notes.sh check <version>`
prints the version and the notes file.

1. Issue (form sections, like `/new-issue`), labels `type:chore`, `status:in-progress`,
   `area:infra`, `size:S`, assigned to the user cutting the release: title
   `Release v<version>`; Context = last release and the changes list; To do = bump, tag,
   publish; Acceptance = release published with the five packages (`.deb`, AppImage, Windows
   installer, macOS DMG and update archive), `latest.json` and `SHA256SUMS`, checksums OK,
   signatures verified.
   Put it on the board (Stage "In progress"), as `/new-issue` step 7 does.
2. Worktree, anchored to the main checkout (not to the current worktree):
   ```bash
   main_dir="$(git worktree list --porcelain | awk 'NR==1 { print $2 }')"
   git -C "$main_dir" worktree add -b "issue-<n>-release-v<version>" "$main_dir/.worktrees/issue-<n>" origin/main
   ```
3. In that worktree, the version (`git fetch origin --tags` first: the bump checks the tags):
   ```bash
   bash scripts/release-bump.sh <version>              # exactly 4 lines change
   bash scripts/release-check-version.sh v<version>
   ```
   Then the release notes, `docs/release-notes/<version>.md`, by hand, following
   `docs/release-notes/README.md`: `## What's new`, `## Fixed`, `## Security`, and for a
   pre-release `## Known limits of this beta`; user-facing English, no PR numbers or internal
   work. Build them from the user-visible changes of step 1, checked against the code, and
   **leave out every feature the default build does not show** (the README's "do not
   announce" list, plus anything else behind an experimental flag or an off capability).
   Show the draft to the user and apply their corrections before committing.
   ```bash
   bash scripts/release-notes.sh check <version>       # the file exists and is not blank
   bash scripts/release-notes.sh body <version>        # the whole release text, as it will be published
   git diff --stat                                      # the four files and the notes file only
   git add package.json src-tauri/tauri.conf.json src-tauri/Cargo.toml src-tauri/Cargo.lock \
     docs/release-notes/<version>.md
   git commit -m "🔥 chore(release): v<version>"       # + the Co-Authored-By trailer
   ```
4. Ship it as `/ship` does (push, PR with `Closes #<n>`, `status:review`). The PR changes
   `tauri.conf.json`, so it also runs the Release workflow's builds and smoke tests, Linux,
   Windows and macOS (no publish): wait until **every** check is green (`gh pr checks <pr>`),
   "Smoke test on windows-2022" and "Smoke test on windows-2025" included: they install,
   start, close and uninstall the installer of this exact version (its uninstall entry must
   say `DisplayVersion` = `<version>`); so are "Smoke test on macos-latest" and "Smoke test on
   macos-15-intel" (the app's `CFBundleShortVersionString` must be `<version>`). A red check
   stops the release: report it; it gets fixed through its own issue. That run's artefacts
   `tablemax-linux`, `tablemax-windows` and `tablemax-macos` are the first builds that carry the new version: they are the ones to hand to the user to
   try before the tag (artefacts of earlier PRs still carry the previous version).
5. Ask the user to merge (hard rules). Once merged: `git fetch origin`, and
   `SHA` = `gh pr view <pr> --json mergeCommit --jq .mergeCommit.oid`.

When step 3 was skipped, `SHA` = `git rev-parse origin/main`.

## 4. Pre-flight on `SHA`

```bash
git merge-base --is-ancestor "$SHA" origin/main && echo on-main                # must print on-main
d="$(tree_at "$SHA")"
RELEASE_ROOT="$d" bash scripts/release-check-version.sh "v<version>"            # all four files
RELEASE_ROOT="$d" bash scripts/release-notes.sh check "<version>"               # its notes
git ls-remote --tags origin "v<version>"                                       # must print nothing
gh release view "v<version>" 2>&1 | grep -q 'release not found' && echo no-release   # must print no-release
```

The `gh release view` check must print `no-release`; any other output (a release, or an auth
/ network error) means you cannot tell: stop. `SHA` is normally `origin/main` itself; if other
PRs were merged after the version PR, say so: tagging `SHA` releases without them.

**Green CI, Portability and Frontend on Windows on `SHA` itself.** The PR's runs tested the PR, not the commit
`main` got; and a run on `main` is cancelled while still queued when a newer push to `main`
supersedes it, so the commit to tag may have no finished run. Check the three workflows on `SHA`:

```bash
for wf in ci.yml portability.yml frontend-windows.yml; do
  echo "$wf: $(gh run list --commit "$SHA" --workflow "$wf" --json databaseId,status,conclusion \
    --jq 'if any(.[]; .conclusion == "success") then "green"
          else "NOT GREEN: \([.[] | "\(.databaseId) \(.status) \(.conclusion)"])" end')"
done
```

All three must print `green`. Otherwise (failed, cancelled, still running, or no run at all) do not
tag: a failure goes to its own issue; for a cancelled or missing run, ask the user (the
maintainer) to re-run it on that commit (`gh run rerun <id>` of its cancelled run, or, while
`SHA` is still `origin/main`, Actions → the workflow → "Run workflow" on `main`, then check the
new run's `headSha` is `SHA`), and wait until it is green. Prefer that "Run workflow" on `main` to a
re-run: a re-run of a run on `main` may be replaced by the next push (concurrency group of
`portability.yml`), a manual run has a group of its own. A Portability run whose macOS job
"Clippy and Rust tests (macos-latest)" is cancelled with no runner is GitHub's macOS capacity (#653), not
the commit. Do not start or re-run a workflow yourself.

## 5. Confirm, then tag

Show: version, tag `v<version>`, commit (short sha + title), prerelease or not, that CI and
Portability are green on it, the release text it will publish
(`RELEASE_ROOT="$(tree_at "$SHA")" bash scripts/release-notes.sh body <version>`), the files
it will publish — five packages, `latest.json` and `SHA256SUMS`: `.deb`, AppImage,
**unsigned** Windows installer, macOS DMG (**macOS: experimental, unsigned**: signed ad hoc,
not notarised, checked by automated tests only) and update archive; `latest.json` signs the
AppImage, the `.deb`, the installer and the archive with the updater key, which installed apps
will check (for a stable release, the update feed of every install points to it) — and that
pushing the tag publishes a public GitHub Release. Ask for an explicit yes. After the yes:

```bash
git tag -a "v<version>" "$SHA" -m "TableMax <version>"
git push origin "v<version>"
```

## 6. Watch the Release workflow

The run for the tag can take a few seconds to appear; select it by tag, never "the latest":

```bash
gh run list --workflow release.yml --branch "v<version>" --event push --limit 1 --json databaseId,status
gh run watch <id> --exit-status --interval 60     # about 35 minutes; run it in the background
```

Tell the user it is running and roughly how long it takes. **The sign job (and so the publish
job after it) does not start by itself: it waits for the owner's approval in the `release`
environment** (Actions → the run →
**Review deployments** → tick `release` → **Approve and deploy**; the reviewer is the one
step 1 showed). Say so as soon as the smoke tests are done: until the owner approves, the run
stays "Waiting" and nothing is published. You never approve it, and you never ask for the
owner's approval to be bypassed. A tag whose version files or notes
are wrong fails "Build on Ubuntu 22.04" in its first step, within a minute. Its jobs: "Build on Ubuntu 22.04",
"Smoke test on Ubuntu 24.04", "Build on Windows", "Smoke test on windows-2022", "Smoke test
on windows-2025", "Does the macOS app need a build?" (always yes on a tag), "Build on macOS
(universal)", "Smoke test on macos-latest", "Smoke test on macos-15-intel", then "Sign the
update files", which starts only when every smoke test passed and the owner approved it
(Review deployments, above): it signs the update files; then "Publish the GitHub Release"
checks the signatures against the public key of `src-tauri/tauri.conf.json`, writes `latest.json` and creates the release as a draft, made public once every file
is up.
A missing secret fails it at "The updater signing key is there", a key that does not match
the committed public key at "The signatures match the public key the app checks": nothing is
published in either case (tell the owner; the fix is the secret, never the committed key).
Last, "Update the feed (release update-feed)" copies the release's `latest.json` to the
release `update-feed`, the address every installed app reads (beta or stable; never back to
a lower version: its log then says "the update feed was left alone").

## 7. If the run fails

`gh run view <id> --log-failed`, then check whether something was published
(`gh release view "v<version>"`):

- **"release not found"** (the publish job never ran, for instance because a Linux, Windows
  or macOS build or smoke test failed, or `gh` removed its draft): nothing is public. File
  the problem as an issue (`/new-issue`, type bug, with the log excerpt), fix it through the
  normal flow, and once the fix is on `main`, ask the user before moving the tag:
  ```bash
  git push origin --delete "v<version>" && git tag -d "v<version>"
  ```
  then steps 4–6 again with `SHA` = the new `origin/main` (the version files are unchanged).
- **A draft release exists** (the publish job failed while uploading): nothing is public.
  Ask the user; once they agree, `gh release delete "v<version>" --yes` (the draft only, never
  the tag with it) before moving the tag as above.
- **A release exists** (partial or complete): stop and ask the user. Never delete or replace
  it yourself; the usual way out is a new patch version.
- **Only "Update the feed (release update-feed)" failed** (the versioned release is public
  and complete): re-run just that job, `gh run rerun <id> --failed` (never re-tag, never
  re-run publish: it stops at its first step since the release exists). The job is safe to
  run again at any point (a left-over `latest.json.next` is removed first). Then check that
  `curl -sL https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json | jq -r .version`
  gives `<version>` (or the higher version the feed already had). If it still fails, tell the
  owner: installed apps are not offered this version until the feed is fixed.

## 8. Check what was published

```bash
d="$(mktemp -d)" && gh release download "v<version>" --dir "$d"
(cd "$d" && sha256sum -c SHA256SUMS)                                   # six lines, every one OK
grep -c . "$d/SHA256SUMS"                                              # 6: .deb, AppImage, installer, DMG, app archive, latest.json
dpkg-deb -f "$d/TableMax_<version>_amd64.deb" Package Version          # table-max, <version> (Debian/Ubuntu hosts)
file -b "$d/TableMax_<version>_x64-setup.exe"                          # PE32 executable … Nullsoft Installer self-extracting archive
gh release view "v<version>" --json url,isPrerelease,assets --jq '.url, .isPrerelease, [.assets[].name]'
gh release view "v<version>" --json body --jq .body | grep -o -e 'not signed' -e 'Run anyway' -e 'Get-FileHash' | sort -u   # all three
gh release view "v<version>" --json body --jq .body | grep -o -e 'not notarised' -e 'Open Anyway' -e 'shasum -a 256' | sort -u   # all three
gh release view "v<version>" --json body --jq .body | grep -c "^## What's new"  # 1: the curated notes, not a PR list
```

Expect exactly `TableMax_<version>_amd64.deb`, `TableMax_<version>_amd64.AppImage`,
`TableMax_<version>_x64-setup.exe`, `TableMax_<version>_universal.dmg`,
`TableMax_<version>_universal.app.tar.gz`, `latest.json` and `SHA256SUMS` (no `.sig` file:
the signatures are in `latest.json`).

The update feed: `latest.json` names this version, five platforms whose URLs are this
release's files, and signatures that the committed public key accepts (needs `minisign`;
`scripts/release-updater.sh verify` reads each file's `<file>.sig`):

```bash
jq -r '.version, (.platforms | keys | join(" "))' "$d/latest.json"   # <version>; darwin-aarch64 darwin-x86_64 linux-x86_64-appimage linux-x86_64-deb windows-x86_64-nsis
jq -r '.platforms[].url' "$d/latest.json" | sort -u                   # four URLs under releases/download/v<version>/
for k in linux-x86_64-appimage linux-x86_64-deb windows-x86_64-nsis darwin-aarch64; do
  f="$d/$(jq -r --arg k "$k" '.platforms[$k].url | split("/") | last' "$d/latest.json")"
  jq -r --arg k "$k" '.platforms[$k].signature' "$d/latest.json" >"$f.sig"
done
bash scripts/release-updater.sh verify "$(jq -r .plugins.updater.pubkey src-tauri/tauri.conf.json)" <version> \
  "$d"/TableMax_<version>_{amd64.AppImage,amd64.deb,x64-setup.exe,universal.app.tar.gz}   # four ok lines
```

The address every installed app reads (the release `update-feed`, updated by every release,
beta or stable) now serves it, unless a higher version was published before (the feed never
goes backward: the publish log then says "the update feed was left alone"):

```bash
curl -sL https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json | jq -r .version   # <version>
```

Windows, without a Windows machine: the installer cannot be run here, and it is unsigned, so
there is no signature to check. What stands for it is the run of step 6: its two
"Smoke test on windows-…" jobs installed, started, closed and uninstalled the very file that
was published (the publish job downloads the artifact they tested, and the download fails on
a digest mismatch).

```bash
gh run view <id> --json jobs --jq '.jobs[] | select(.name | startswith("Smoke test on windows")) | [.name, .conclusion] | @tsv'   # two lines, success
gh run download <id> --pattern 'tablemax-windows-screenshot-*' --dir "$d/screenshots"   # look at both: the TableMax window
```

macOS, without a Mac: the same. Its two "Smoke test on macos-…" jobs mounted the published
DMG, checked the app (ad hoc signature, arm64 and x86_64, macOS 13.3, system libraries
only), started it, captured it and quit it, on Apple Silicon and on Intel.

```bash
gh run view <id> --json jobs --jq '.jobs[] | select(.name | startswith("Smoke test on macos")) | [.name, .conclusion] | @tsv'   # two lines, success
gh run download <id> --pattern 'tablemax-macos-screenshot-*' --dir "$d/screenshots"     # look at both: the TableMax window
```

Then move the issue's board item to "Done" and remove its `status:*` label (the merged PR
closed the issue).

## 9. Report

One short message: the release URL, its files and sizes, the checksum result, the result of
the two Windows and the two macOS smoke tests, and the install instructions from README
"Download" ("Windows", "macOS" and "Linux"), ready to send to users. For Windows, always pass
on that the installer is not signed, with the checksum check before the SmartScreen steps
(More info → Run anyway): never the SmartScreen steps alone. For macOS, always pass on that
it is experimental, signed ad hoc and not notarised, with the checksum check before the
Gatekeeper steps (Open Anyway): never the Gatekeeper steps alone, and never the `xattr`
fallback without its README warning.
