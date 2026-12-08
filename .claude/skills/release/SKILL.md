---
name: release
description: Cut a TableMax release end to end — pick the version, bump it through an issue and a PR, tag the merged commit after an explicit confirmation, watch the Release workflow, and check the published files. Use when the user asks to make, cut or publish a release or a version (e.g. "fais une release", "publish v0.2.0", "sors une beta").
argument-hint: "[version, e.g. 0.2.0 or 0.2.0-beta.1]"
---

# Release

Argument: `$ARGUMENTS` (optional version, without `v`). This follows README "Cutting a
release": the version lives in `package.json`, `src-tauri/tauri.conf.json`,
`src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`; a pushed tag `v<version>` on a `main`
commit makes `.github/workflows/release.yml` build on Ubuntu 22.04 and on Windows, smoke-test
the Linux packages on Ubuntu 24.04 and the Windows installer on Windows Server 2022 and 2025,
and, when every smoke test passed, publish the GitHub Release (`.deb`, AppImage, Windows
installer, `SHA256SUMS`). The Windows installer is **not signed** (no code-signing
certificate): the release notes and README "Download" say so. Nothing here needs a secret,
a signing key or an update manifest.

**Hard rules**
- **Pushing the tag publishes a public release: never push it without the user's explicit
  "yes" in this conversation, given after you showed the summary of step 5.** A general
  "go ahead" given earlier does not count.
- **The owner merges** (`CLAUDE.md`): you never merge the version PR on your own initiative.
  Ask the user to merge it, or to tell you to; a "merge it" from the user is the owner merging
  through you.
- Tag only a commit that is on `origin/main` and whose four files hold the version (step 4).
- Never reuse a version that already has a GitHub Release, never delete or edit a published
  release, never force-push. Moving a tag is allowed only when **no** release exists for it
  (step 7).
- Talk to the user in their language; issue, PR and commit text in English.

Helper used below — the four version files of a commit, extracted to check them without a
checkout:

```bash
tree_at() { # $1 = commit; prints a temp dir holding its four version files
  local d; d="$(mktemp -d)"
  git archive "$1" package.json src-tauri/tauri.conf.json src-tauri/Cargo.toml src-tauri/Cargo.lock | tar -x -C "$d"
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

Show: last release, proposed version and why, the user-visible changes (one line each), and
how many internal commits are left out — then ask the user to confirm the version.

## 3. Bump the version (issue → branch → PR)

Skip this step when `origin/main` already holds the version:
`RELEASE_ROOT="$(tree_at origin/main)" bash scripts/release-check-version.sh v<version>`
prints the version.

1. Issue (form sections, like `/new-issue`), labels `type:chore`, `status:in-progress`,
   `area:infra`, `size:S`, assigned to the user cutting the release: title
   `Release v<version>`; Context = last release and the changes list; To do = bump, tag,
   publish; Acceptance = release published with the three packages (`.deb`, AppImage, Windows
   installer) and `SHA256SUMS`, checksums OK.
   Put it on the board (Stage "In progress"), as `/new-issue` step 7 does.
2. Worktree, anchored to the main checkout (not to the current worktree):
   ```bash
   main_dir="$(git worktree list --porcelain | awk 'NR==1 { print $2 }')"
   git -C "$main_dir" worktree add -b "issue-<n>-release-v<version>" "$main_dir/.worktrees/issue-<n>" origin/main
   ```
3. In that worktree:
   ```bash
   bash scripts/release-bump.sh <version>              # exactly 4 lines change
   bash scripts/release-check-version.sh v<version>
   git diff --stat                                      # the four files only
   git add package.json src-tauri/tauri.conf.json src-tauri/Cargo.toml src-tauri/Cargo.lock
   git commit -m "🔥 chore(release): v<version>"       # + the Co-Authored-By trailer
   ```
4. Ship it as `/ship` does (push, PR with `Closes #<n>`, `status:review`). The PR changes
   `tauri.conf.json`, so it also runs the Release workflow's builds and smoke tests, Linux
   and Windows (no publish): wait until **every** check is green (`gh pr checks <pr>`),
   "Smoke test on windows-2022" and "Smoke test on windows-2025" included: they install,
   start, close and uninstall the installer of this exact version. A red check stops the
   release: report it; it gets fixed through its own issue.
5. Ask the user to merge (hard rules). Once merged: `git fetch origin`, and
   `SHA` = `gh pr view <pr> --json mergeCommit --jq .mergeCommit.oid`.

When step 3 was skipped, `SHA` = `git rev-parse origin/main`.

## 4. Pre-flight on `SHA`

```bash
git merge-base --is-ancestor "$SHA" origin/main && echo on-main                # must print on-main
RELEASE_ROOT="$(tree_at "$SHA")" bash scripts/release-check-version.sh "v<version>"   # all four files
git ls-remote --tags origin "v<version>"                                       # must print nothing
gh release view "v<version>" 2>&1 | grep -q 'release not found' && echo no-release   # must print no-release
```

The last check must print `no-release`; any other output (a release, or an auth / network
error) means you cannot tell: stop. `SHA` is normally `origin/main` itself; if other PRs were
merged after the version PR, say so: tagging `SHA` releases without them.

## 5. Confirm, then tag

Show: version, tag `v<version>`, commit (short sha + title), prerelease or not, the
user-visible changes, the files it will publish (`.deb`, AppImage, **unsigned** Windows
installer, `SHA256SUMS`), and that pushing the tag publishes a public GitHub Release. Ask
for an explicit yes. After the yes:

```bash
git tag -a "v<version>" "$SHA" -m "TableMax <version>"
git push origin "v<version>"
```

## 6. Watch the Release workflow

The run for the tag can take a few seconds to appear; select it by tag, never "the latest":

```bash
gh run list --workflow release.yml --branch "v<version>" --event push --limit 1 --json databaseId,status
gh run watch <id> --exit-status --interval 60     # about 20 minutes; run it in the background
```

Tell the user it is running and roughly how long it takes. Its jobs: "Build on Ubuntu 22.04",
"Smoke test on Ubuntu 24.04", "Build on Windows", "Smoke test on windows-2022", "Smoke test
on windows-2025", then "Publish the GitHub Release", which starts only when every smoke test
passed.

## 7. If the run fails

`gh run view <id> --log-failed`, then check whether something was published
(`gh release view "v<version>"`):

- **"release not found"** (the publish job never ran, for instance because a Linux or
  Windows build or smoke test failed, or `gh` removed its draft): nothing is public. File
  the problem as an issue (`/new-issue`, type bug, with the log excerpt), fix it through the
  normal flow, and once the fix is on `main`, ask the user before moving the tag:
  ```bash
  git push origin --delete "v<version>" && git tag -d "v<version>"
  ```
  then steps 4–6 again with `SHA` = the new `origin/main` (the version files are unchanged).
- **A release exists** (partial or complete): stop and ask the user. Never delete or replace
  it yourself; the usual way out is a new patch version.

## 8. Check what was published

```bash
d="$(mktemp -d)" && gh release download "v<version>" --dir "$d"
(cd "$d" && sha256sum -c SHA256SUMS)                                   # three lines, every one OK
grep -c . "$d/SHA256SUMS"                                              # 3: .deb, AppImage, installer
dpkg-deb -f "$d/TableMax_<version>_amd64.deb" Package Version          # table-max, <version> (Debian/Ubuntu hosts)
file -b "$d/TableMax_<version>_x64-setup.exe"                          # PE32 executable … Nullsoft Installer self-extracting archive
gh release view "v<version>" --json url,isPrerelease,assets --jq '.url, .isPrerelease, [.assets[].name]'
gh release view "v<version>" --json body --jq .body | grep -o -e 'not signed' -e 'Run anyway' -e 'Get-FileHash' | sort -u   # all three
```

Expect exactly `TableMax_<version>_amd64.deb`, `TableMax_<version>_amd64.AppImage`,
`TableMax_<version>_x64-setup.exe` and `SHA256SUMS`.

Windows, without a Windows machine: the installer cannot be run here, and it is unsigned, so
there is no signature to check. What stands for it is the run of step 6: its two
"Smoke test on windows-…" jobs installed, started, closed and uninstalled the very file that
was published (the publish job downloads the artifact they tested, and the download fails on
a digest mismatch).

```bash
gh run view <id> --json jobs --jq '.jobs[] | select(.name | startswith("Smoke test on windows")) | [.name, .conclusion] | @tsv'   # two lines, success
gh run download <id> --pattern 'tablemax-windows-screenshot-*' --dir "$d/screenshots"   # look at both: the TableMax window
```

Then move the issue's board item to "Done" and remove its `status:*` label (the merged PR
closed the issue).

## 9. Report

One short message: the release URL, its files and sizes, the checksum result, the result of
the two Windows smoke tests, and the install instructions from README "Download" ("Windows"
and "Linux"), ready to send to users. For Windows, always pass on that the installer is not
signed, with the checksum check before the SmartScreen steps (More info → Run anyway): never
the SmartScreen steps alone.
