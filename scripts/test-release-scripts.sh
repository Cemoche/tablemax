#!/usr/bin/env bash
# Tests for scripts/release-check-version.sh, the glibc check of scripts/release-smoke.sh,
# scripts/release-files.sh, scripts/release-bump.sh, scripts/release-check-order.sh,
# scripts/release-notes.sh and scripts/release-tools.sh.
# Usage: bash scripts/test-release-scripts.sh
#   (needs jq, dpkg-deb, objdump, objcopy, readelf, curl; no network: file:// URLs only)
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHECK="$ROOT/scripts/release-check-version.sh"
SMOKE="$ROOT/scripts/release-smoke.sh"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failures=0

ok() { echo "ok   - $1"; }
fail() { echo "FAIL - $1"; failures=$((failures + 1)); }

# expect <description> <expected exit code> <expected output substring> <command...>
expect() {
  local desc="$1" code="$2" needle="$3"; shift 3
  local out rc=0
  out="$("$@" 2>&1)" || rc=$?
  if [[ $rc -eq $code && "$out" == *"$needle"* ]]; then ok "$desc"; else
    fail "$desc (exit $rc, output: $out)"
  fi
}

# --- version check -------------------------------------------------------------------

fixture() { # $1 = dir, $2 = package.json version, $3 = tauri.conf.json version, $4 = Cargo version
  mkdir -p "$1/src-tauri"
  printf '{"name":"x","version":"%s"}\n' "$2" >"$1/package.json"
  printf '{"productName":"X","version":"%s"}\n' "$3" >"$1/src-tauri/tauri.conf.json"
  cat >"$1/src-tauri/Cargo.toml" <<EOF
[package]
name = "x"
version = "$4"
edition = "2021"

[dependencies]
serde = { version = "1.0.0" }

[workspace.package]
version = "9.9.9"
EOF
}

fixture "$TMP/same" 0.2.0 0.2.0 0.2.0
expect "matching tag passes and prints the version" 0 "0.2.0" \
  env RELEASE_ROOT="$TMP/same" bash "$CHECK" v0.2.0
expect "tag without v is refused" 1 "is not v<major>" \
  env RELEASE_ROOT="$TMP/same" bash "$CHECK" 0.2.0
expect "missing tag is refused" 1 "is not v<major>" \
  env RELEASE_ROOT="$TMP/same" bash "$CHECK"
expect "other version is refused" 1 "package.json has version '0.2.0', tag v0.3.0 wants '0.3.0'" \
  env RELEASE_ROOT="$TMP/same" bash "$CHECK" v0.3.0

fixture "$TMP/pre" 0.2.0-beta.1 0.2.0-beta.1 0.2.0-beta.1
expect "prerelease tag matches a prerelease version" 0 "0.2.0-beta.1" \
  env RELEASE_ROOT="$TMP/pre" bash "$CHECK" v0.2.0-beta.1

fixture "$TMP/cargo" 0.2.0 0.2.0 0.1.0
expect "Cargo.toml [package] version is checked (not a dependency or another table)" 1 \
  "src-tauri/Cargo.toml has version '0.1.0'" env RELEASE_ROOT="$TMP/cargo" bash "$CHECK" v0.2.0

fixture "$TMP/conf" 0.2.0 0.1.9 0.2.0
expect "tauri.conf.json version is checked" 1 "src-tauri/tauri.conf.json has version '0.1.9'" \
  env RELEASE_ROOT="$TMP/conf" bash "$CHECK" v0.2.0

mkdir -p "$TMP/lock"; cp -r "$TMP/same/." "$TMP/lock/"
printf '[[package]]\nname = "tablemax"\nversion = "0.1.0"\n' >"$TMP/lock/src-tauri/Cargo.lock"
expect "Cargo.lock's tablemax entry is checked when the file exists" 1 \
  "src-tauri/Cargo.lock has version '0.1.0'" env RELEASE_ROOT="$TMP/lock" bash "$CHECK" v0.2.0

expect "the repository itself has one version everywhere" 0 "" \
  bash "$CHECK" "v$(jq -r .version "$ROOT/package.json")"

# --- glibc floor ---------------------------------------------------------------------

# A tiny .deb holding a copy of this machine's `true`: its newest glibc symbol is the host's.
mkdir -p "$TMP/deb/DEBIAN" "$TMP/deb/usr/bin"
cp "$(type -P true)" "$TMP/deb/usr/bin/fake"
printf 'Package: fake\nVersion: 1\nArchitecture: amd64\nMaintainer: t <t@example.com>\nDescription: t\n' \
  >"$TMP/deb/DEBIAN/control"
# An ELF file without any glibc symbol (only the magic, so objdump finds nothing) must not
# stop the scan.
printf '\177ELF\002\001\001' >"$TMP/deb/usr/bin/no-glibc"
dpkg-deb -b --root-owner-group "$TMP/deb" "$TMP/fake.deb" >/dev/null
host="$(objdump -T "$(type -P true)" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)"

expect "glibc floor above the binary's needs passes (an ELF file without glibc symbols is fine)" 0 \
  "2 ELF files, newest glibc symbol $host" \
  bash "$SMOKE" glibc 99.0 "$TMP/fake.deb"
expect "glibc floor below the binary's needs fails and names the file" 1 \
  "usr/bin/fake needs GLIBC_$host (max 2.0)" bash "$SMOKE" glibc 2.0 "$TMP/fake.deb"

mkdir -p "$TMP/empty/DEBIAN"
cp "$TMP/deb/DEBIAN/control" "$TMP/empty/DEBIAN/control"
dpkg-deb -b --root-owner-group "$TMP/empty" "$TMP/empty.deb" >/dev/null
expect "a package with no ELF file is an error" 1 "no ELF file found" \
  bash "$SMOKE" glibc 99.0 "$TMP/empty.deb"
expect "unknown subcommand prints usage" 2 "Usage:" bash "$SMOKE" nope

# --- release file list ---------------------------------------------------------------

FILES="$ROOT/scripts/release-files.sh"
mk() { mkdir -p "$1"; shift; local f; for f in "$@"; do : >"$f"; done; }
# rel <dir> [<extra file name>...]: the three packages of a release, plus the extra files.
rel() {
  local dir="$1" f; shift
  mk "$dir" "$dir/T_1_amd64.deb" "$dir/T_1_amd64.AppImage" "$dir/T_1_x64-setup.exe"
  for f in "$@"; do : >"$dir/$f"; done
}
# sums <dir> <file name>...: writes <dir>/SHA256SUMS over these files, as the publish job does.
sums() { local dir="$1"; shift; (cd "$dir" && sha256sum -- "$@" >SHA256SUMS); }

rel "$TMP/rel-ok"
printf 'deb\n' >"$TMP/rel-ok/T_1_amd64.deb"; printf 'appimage\n' >"$TMP/rel-ok/T_1_amd64.AppImage"
printf 'installer\n' >"$TMP/rel-ok/T_1_x64-setup.exe"
expect "one .deb and one AppImage are listed" 0 "T_1_amd64.AppImage" bash "$FILES" "$TMP/rel-ok"
expect "release-files: one setup.exe is listed" 0 "T_1_x64-setup.exe" bash "$FILES" "$TMP/rel-ok"
listed="$(bash "$FILES" "$TMP/rel-ok" 2>&1)"
if [[ "$listed" == "$TMP/rel-ok/T_1_amd64.deb"$'\n'"$TMP/rel-ok/T_1_amd64.AppImage"$'\n'"$TMP/rel-ok/T_1_x64-setup.exe" ]]; then
  ok "the list is the three packages, one path per line"
else
  fail "the list is the three packages, one path per line (got: $listed)"
fi

mk "$TMP/rel-two-exe" "$TMP/rel-two-exe/T.deb" "$TMP/rel-two-exe/T.AppImage" \
  "$TMP/rel-two-exe/a_x64-setup.exe" "$TMP/rel-two-exe/b_x64-setup.exe"
expect "release-files: two setup.exe are refused" 1 "expected 1 Windows installer (*_x64-setup.exe) in $TMP/rel-two-exe, found 2" \
  bash "$FILES" "$TMP/rel-two-exe"
rel "$TMP/rel-msi" T_1_x64_en-US.msi
expect "release-files: a stray .msi is refused" 1 "unexpected entries in $TMP/rel-msi: T_1_x64_en-US.msi" \
  bash "$FILES" "$TMP/rel-msi"
mk "$TMP/rel-no-exe" "$TMP/rel-no-exe/T.deb" "$TMP/rel-no-exe/T.AppImage"
expect "release-files: missing setup.exe is refused" 1 "expected 1 Windows installer (*_x64-setup.exe) in $TMP/rel-no-exe, found 0" \
  bash "$FILES" "$TMP/rel-no-exe"
rel "$TMP/rel-exe" tablemax.exe
expect "an .exe that is not the installer is refused" 1 "unexpected entries in $TMP/rel-exe: tablemax.exe" \
  bash "$FILES" "$TMP/rel-exe"

rel "$TMP/rel-vite" index.html
mkdir -p "$TMP/rel-vite/assets"
expect "a frontend build next to the packages is refused (#60)" 1 "unexpected entries" \
  bash "$FILES" "$TMP/rel-vite"
rel "$TMP/rel-two" b.deb
expect "two .deb files are refused" 1 "expected 1 .deb" bash "$FILES" "$TMP/rel-two"
mk "$TMP/rel-none"
expect "an empty directory is refused" 1 "expected 1 .AppImage" bash "$FILES" "$TMP/rel-none"
rel "$TMP/rel-hidden" .env
expect "a hidden file is refused" 1 ".env" bash "$FILES" "$TMP/rel-hidden"
rel "$TMP/rel-dots" ..hidden
expect "a file whose name starts with two dots is refused" 1 "..hidden" bash "$FILES" "$TMP/rel-dots"
expect "a missing directory is refused" 1 "no such directory" bash "$FILES" "$TMP/nope"
rel "$TMP/rel-link"
rm "$TMP/rel-link/T_1_x64-setup.exe"; ln -s /etc/hostname "$TMP/rel-link/T_1_x64-setup.exe"
expect "a symbolic link named like the installer is refused" 1 "expected 1 Windows installer" \
  bash "$FILES" "$TMP/rel-link"

# File names are data: a space or a shell metacharacter in one is refused (GitHub would rename
# the asset, and SHA256SUMS would no longer match), and never run, split or expanded.
rel "$TMP/rel-space" "T 2_x64-setup.exe"
expect "a package name with a space is refused" 1 "unexpected entries in $TMP/rel-space: T\ 2_x64-setup.exe" \
  bash "$FILES" "$TMP/rel-space"
mkdir -p "$TMP/rel-meta-cwd"
rel "$TMP/rel-meta" '$(touch pwned).deb' ';touch pwned;.AppImage' '`touch pwned`_x64-setup.exe' '*' \
  '-rf' $'new\nline_x64-setup.exe'
out="$(cd "$TMP/rel-meta-cwd" && bash "$FILES" "$TMP/rel-meta" 2>&1)"; rc=$?
if [[ $rc -eq 1 && "$out" == *"unexpected entries in $TMP/rel-meta: "* && "$out" == *'\$\(touch\ pwned\).deb'* \
   && "$(printf '%s\n' "$out" | wc -l)" == 1 \
   && -z "$(ls -A "$TMP/rel-meta-cwd")" && ! -e "$TMP/rel-meta/pwned" ]]; then
  ok "names with shell metacharacters are refused on one line, and nothing in them runs"
else
  fail "names with shell metacharacters are refused on one line, and nothing in them runs (exit $rc, output: $out)"
fi
weird="$TMP/rel dir \$(touch pwned) * ; x"
rel "$weird"
mapfile -t lines < <(cd "$TMP/rel-meta-cwd" && bash "$FILES" "$weird" 2>&1)
if [[ ${#lines[@]} -eq 3 && -f "${lines[0]}" && -f "${lines[1]}" && "${lines[2]}" == "$weird/T_1_x64-setup.exe" \
   && -z "$(ls -A "$TMP/rel-meta-cwd")" ]]; then
  ok "a directory name with spaces and shell metacharacters is listed as it is"
else
  fail "a directory name with spaces and shell metacharacters is listed as it is (got: ${lines[*]})"
fi

# SHA256SUMS, when it is there, must cover every package (the Windows installer included).
sums "$TMP/rel-ok" T_1_amd64.deb T_1_amd64.AppImage T_1_x64-setup.exe
expect "SHA256SUMS is listed when present" 0 "$TMP/rel-ok/T_1_x64-setup.exe"$'\n'"$TMP/rel-ok/SHA256SUMS" \
  bash "$FILES" "$TMP/rel-ok"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-linux"; sums "$TMP/rel-sums-linux" T_1_amd64.deb T_1_amd64.AppImage
expect "a SHA256SUMS without the Windows installer is refused" 1 \
  "SHA256SUMS does not list exactly the packages" bash "$FILES" "$TMP/rel-sums-linux"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-old"; printf 'changed\n' >"$TMP/rel-sums-old/T_1_x64-setup.exe"
expect "a SHA256SUMS that does not match a package is refused" 1 "T_1_x64-setup.exe: FAILED" \
  bash "$FILES" "$TMP/rel-sums-old"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-twice"
sums "$TMP/rel-sums-twice" T_1_amd64.deb T_1_amd64.AppImage T_1_x64-setup.exe T_1_x64-setup.exe
expect "a SHA256SUMS that lists a package twice is refused" 1 \
  "SHA256SUMS does not list exactly the packages" bash "$FILES" "$TMP/rel-sums-twice"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-empty"; : >"$TMP/rel-sums-empty/SHA256SUMS"
expect "an empty SHA256SUMS is refused" 1 "SHA256SUMS does not list exactly the packages" \
  bash "$FILES" "$TMP/rel-sums-empty"

# A line that is a bare file name (no hash) is still "listed" by name; only sha256sum --strict
# refuses it, without --strict the line is skipped and the package it named goes unchecked.
cp -r "$TMP/rel-ok" "$TMP/rel-sums-bare"
(cd "$TMP/rel-sums-bare" && sha256sum -- T_1_amd64.AppImage T_1_x64-setup.exe >SHA256SUMS && echo T_1_amd64.deb >>SHA256SUMS)
expect "a SHA256SUMS line that is a bare file name without a hash is refused" 1 \
  "SHA256SUMS does not match the packages" bash "$FILES" "$TMP/rel-sums-bare"

# --version: the exact names of the tag's version, not any name with the right ending.
mk "$TMP/rel-named" "$TMP/rel-named/TableMax_1.2.3_amd64.deb" "$TMP/rel-named/TableMax_1.2.3_amd64.AppImage" \
  "$TMP/rel-named/TableMax_1.2.3_x64-setup.exe"
mk "$TMP/rel-named-win" "$TMP/rel-named-win/TableMax_1.2.3_x64-setup.exe"
expect "--version accepts the exact names" 0 "TableMax_1.2.3_x64-setup.exe" bash "$FILES" --version 1.2.3 "$TMP/rel-named"
expect "--version refuses files of another version" 1 "has no TableMax_1.2.4_amd64.deb" \
  bash "$FILES" --version 1.2.4 "$TMP/rel-named"
expect "--version refuses names that only end right" 1 "has no TableMax_1_amd64.AppImage" \
  bash "$FILES" --version 1 "$TMP/rel-ok"
expect "--platform windows --version checks the installer only" 0 "TableMax_1.2.3_x64-setup.exe" \
  bash "$FILES" --platform windows --version 1.2.3 "$TMP/rel-named-win"
expect "--version without a usable value prints usage" 2 "Usage:" bash "$FILES" --version "" "$TMP/rel-named"

# One platform's build artifact, before the publish job puts them together.
mk "$TMP/rel-linux" "$TMP/rel-linux/T_1_amd64.deb" "$TMP/rel-linux/T_1_amd64.AppImage"
expect "--platform linux lists the .deb and the AppImage without an installer" 0 \
  "$TMP/rel-linux/T_1_amd64.deb"$'\n'"$TMP/rel-linux/T_1_amd64.AppImage" bash "$FILES" --platform linux "$TMP/rel-linux"
expect "--platform linux refuses a Windows installer" 1 "unexpected entries in $TMP/rel-ok: SHA256SUMS T_1_x64-setup.exe" \
  bash "$FILES" --platform linux "$TMP/rel-ok"
mk "$TMP/rel-linux-vite" "$TMP/rel-linux-vite/T.deb" "$TMP/rel-linux-vite/T.AppImage" "$TMP/rel-linux-vite/index.html"
expect "--platform linux refuses a frontend build next to the packages (#60)" 1 "unexpected entries" \
  bash "$FILES" --platform linux "$TMP/rel-linux-vite"
mk "$TMP/rel-windows" "$TMP/rel-windows/T_1_x64-setup.exe"
expect "--platform windows lists the installer alone" 0 "$TMP/rel-windows/T_1_x64-setup.exe" \
  bash "$FILES" --platform windows "$TMP/rel-windows"
expect "--platform windows refuses the Linux packages" 1 "unexpected entries in $TMP/rel-msi: T_1_amd64.AppImage T_1_amd64.deb T_1_x64_en-US.msi" \
  bash "$FILES" --platform windows "$TMP/rel-msi"
expect "an unknown platform prints usage" 2 "Usage:" bash "$FILES" --platform macos "$TMP/rel-ok"

# README "Download" > Windows: its two PowerShell lines are run on Windows by the
# smoke-windows job of release.yml. The same text in both, or the job tests something else.
for line in "\$expected = (Select-String -Path SHA256SUMS -Pattern '_x64-setup\\.exe\$').Line.Split(' ')[0]" \
  '-Algorithm SHA256).Hash -eq $expected'; do
  if grep -qF -- "$line" "$ROOT/README.md" && grep -qF -- "$line" "$ROOT/.github/workflows/release.yml"; then
    ok "the README's Windows checksum check is the one release.yml runs: $line"
  else
    fail "the README's Windows checksum check is the one release.yml runs: $line"
  fi
done

# The font licence (OFL) must ship in the frontend build embedded in the app (#157).
mkdir -p "$TMP/dist-ok/licenses" "$TMP/dist-none" "$TMP/dist-empty/licenses"
echo "SIL OPEN FONT LICENSE" >"$TMP/dist-ok/licenses/JetBrainsMono-OFL.txt"
: >"$TMP/dist-empty/licenses/JetBrainsMono-OFL.txt"
expect "the packages pass when the frontend build holds the font licence" 0 "T_1_amd64.deb" \
  bash "$FILES" "$TMP/rel-ok" "$TMP/dist-ok"
expect "--platform linux checks the font licence too" 1 "licenses/JetBrainsMono-OFL.txt" \
  bash "$FILES" --platform linux "$TMP/rel-linux" "$TMP/dist-none"
expect "a missing font licence is refused" 1 "licenses/JetBrainsMono-OFL.txt" \
  bash "$FILES" "$TMP/rel-ok" "$TMP/dist-none"
expect "an empty font licence is refused" 1 "licenses/JetBrainsMono-OFL.txt" \
  bash "$FILES" "$TMP/rel-ok" "$TMP/dist-empty"

# --- version bump --------------------------------------------------------------------

BUMP="$ROOT/scripts/release-bump.sh"
bump_fixture() { # $1 = dir, $2 = current version; a git repository (the bump reads its tags)
  mkdir -p "$1/src-tauri"
  git init -q "$1"
  cat >"$1/package.json" <<EOF
{
  "name": "tablemax",
  "private": true,
  "version": "$2",
  "dependencies": {
    "react": "^19.0.0"
  }
}
EOF
  cat >"$1/src-tauri/tauri.conf.json" <<EOF
{
  "\$schema": "https://schema.tauri.app/config/2",
  "productName": "TableMax",
  "version": "$2",
  "identifier": "io.github.cemoche.tablemax"
}
EOF
  cat >"$1/src-tauri/Cargo.toml" <<EOF
[package]
name = "tablemax"
version = "$2"
edition = "2024"

[dependencies]
serde = { version = "1.0.0" }
tokio = "1"
EOF
  cat >"$1/src-tauri/Cargo.lock" <<EOF
version = 4

[[package]]
name = "serde"
version = "$2"

[[package]]
name = "tablemax"
version = "$2"
dependencies = [
 "serde",
]

[[package]]
name = "tablemax-extra"
version = "$2"
EOF
}

bump_fixture "$TMP/bump" 0.1.0
cp -r "$TMP/bump" "$TMP/bump-before"
expect "bump sets the new version" 0 "0.2.0" env RELEASE_ROOT="$TMP/bump" bash "$BUMP" 0.2.0
expect "after a bump the tag check passes" 0 "0.2.0" \
  env RELEASE_ROOT="$TMP/bump" bash "$CHECK" v0.2.0
changed="$(diff -r "$TMP/bump-before" "$TMP/bump" | grep -c '^>' || true)"
if [[ "$changed" == 4 ]]; then ok "bump changes exactly 4 lines (3 manifests + Cargo.lock)"; else
  fail "bump changes exactly 4 lines (changed: $changed)"; diff -r "$TMP/bump-before" "$TMP/bump"
fi
if grep -q 'serde = { version = "1.0.0" }' "$TMP/bump/src-tauri/Cargo.toml"; then
  ok "dependency versions in Cargo.toml are untouched"
else
  fail "dependency versions in Cargo.toml are untouched"
fi
if [[ "$(grep -A1 '^name = "tablemax-extra"' "$TMP/bump/src-tauri/Cargo.lock" | tail -1)" == 'version = "0.1.0"' \
   && "$(grep -A1 '^name = "serde"' "$TMP/bump/src-tauri/Cargo.lock" | tail -1)" == 'version = "0.1.0"' ]]; then
  ok "only the tablemax entry of Cargo.lock moves"
else
  fail "only the tablemax entry of Cargo.lock moves"
fi

bump_fixture "$TMP/bump-bad" 0.1.0
cp -r "$TMP/bump-bad" "$TMP/bump-bad-before"
expect "a non-semver version is refused" 1 "not a version" env RELEASE_ROOT="$TMP/bump-bad" bash "$BUMP" 0.2
expect "a v prefix is refused (the script takes the version, the tag adds v)" 1 "not a version" \
  env RELEASE_ROOT="$TMP/bump-bad" bash "$BUMP" v0.2.0
if diff -r "$TMP/bump-bad-before" "$TMP/bump-bad" >/dev/null; then ok "a refused bump changes nothing"; else
  fail "a refused bump changes nothing"
fi
expect "a prerelease version is accepted" 0 "0.2.0-beta.1" \
  env RELEASE_ROOT="$TMP/bump-bad" bash "$BUMP" 0.2.0-beta.1
expect "bumping to the current version says so and changes nothing" 0 "already" \
  env RELEASE_ROOT="$TMP/bump-bad" bash "$BUMP" 0.2.0-beta.1

bump_fixture "$TMP/bump-drift" 0.1.0
sed -i 's/^version = "0.1.0"$/version = "0.0.9"/' "$TMP/bump-drift/src-tauri/Cargo.toml"
expect "files that disagree before the bump are refused" 1 "disagree" \
  env RELEASE_ROOT="$TMP/bump-drift" bash "$BUMP" 0.2.0

# Debian ordering: dpkg puts 0.2.0-beta.1 after 0.2.0, so no stable 0.2.0 once a 0.2.0
# pre-release was tagged; the next patch, or another pre-release, is fine.
bump_fixture "$TMP/bump-pre" 0.2.0-beta.1
git -C "$TMP/bump-pre" -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m base
git -C "$TMP/bump-pre" tag v0.2.0-beta.1
cp -r "$TMP/bump-pre" "$TMP/bump-pre-before"
if dpkg --compare-versions 0.2.0-beta.1 gt 0.2.0 && dpkg --compare-versions 0.2.1 gt 0.2.0-beta.1; then
  ok "dpkg orders 0.2.0-beta.1 after 0.2.0 and before 0.2.1 (what the guard below is for)"
else
  fail "dpkg orders 0.2.0-beta.1 after 0.2.0 and before 0.2.1"
fi
expect "a stable X.Y.Z after a tagged X.Y.Z pre-release is refused, with the next patch" 1 \
  "v0.2.0-beta.1 was tagged, and dpkg orders 0.2.0-beta.1 after 0.2.0" \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$BUMP" 0.2.0
expect "the refusal names the version to use instead" 1 "Use 0.2.0's next patch, 0.2.1." \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$BUMP" 0.2.0
if diff -r "$TMP/bump-pre-before" "$TMP/bump-pre" >/dev/null; then ok "a refused stable bump changes nothing"; else
  fail "a refused stable bump changes nothing"
fi
expect "another pre-release of the same X.Y.Z is accepted" 0 "0.2.0-beta.1 -> 0.2.0-beta.2" \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$BUMP" 0.2.0-beta.2
expect "the next patch after a tagged pre-release is accepted" 0 "0.2.0-beta.2 -> 0.2.1" \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$BUMP" 0.2.1
mkdir -p "$TMP/bump-nogit"; cp -r "$TMP/bump-before/." "$TMP/bump-nogit/"; rm -rf "$TMP/bump-nogit/.git"
expect "a stable bump outside a git repository is refused (its tags cannot be checked)" 1 \
  "cannot list the tags" env GIT_CEILING_DIRECTORIES="$TMP" RELEASE_ROOT="$TMP/bump-nogit" bash "$BUMP" 0.2.0

# The same guard on a remote's tags (the Release workflow, on a tag: its checkout has no other tag).
ORDER="$ROOT/scripts/release-check-order.sh"
git init -q --bare "$TMP/remote.git"
git -C "$TMP/bump-pre" push -q "$TMP/remote.git" v0.2.0-beta.1
expect "order: a stable tag after a pre-release of the same version on the remote is refused" 1 \
  "v0.2.0-beta.1 was tagged, and dpkg orders 0.2.0-beta.1 after 0.2.0" \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$ORDER" 0.2.0 --remote "$TMP/remote.git"
git -C "$TMP/bump-pre" -c user.name=t -c user.email=t@example.com tag -a v0.3.0-rc.1 -m rc
git -C "$TMP/bump-pre" push -q "$TMP/remote.git" v0.3.0-rc.1
expect "order: an annotated pre-release tag on the remote counts too" 1 \
  "v0.3.0-rc.1 was tagged, and dpkg orders 0.3.0-rc.1 after 0.3.0" \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$ORDER" 0.3.0 --remote "$TMP/remote.git"
expect "order: a stable version without a pre-release on the remote passes" 0 "" \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$ORDER" 0.2.1 --remote "$TMP/remote.git"
git -C "$TMP/bump-pre" tag v0.2.1
git -C "$TMP/bump-pre" push -q "$TMP/remote.git" v0.2.1
expect "order: the tag v0.2.1 itself is no pre-release of 0.2.1 (only v0.2.1-* is)" 0 "" \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$ORDER" 0.2.1 --remote "$TMP/remote.git"
expect "order: a pre-release version passes without looking at the tags" 0 "" \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$ORDER" 0.2.0-beta.2 --remote "$TMP/no-such-remote.git"
expect "order: a remote whose tags cannot be listed is refused" 1 "cannot list the tags of $TMP/no-such-remote.git" \
  env RELEASE_ROOT="$TMP/bump-pre" bash "$ORDER" 0.2.0 --remote "$TMP/no-such-remote.git"
expect "order: a bad option prints usage" 2 "Usage:" env RELEASE_ROOT="$TMP/bump-pre" bash "$ORDER" 0.2.0 --remote
expect "order: a version with a v is refused" 1 "is not a version" bash "$ORDER" v0.2.0

# --- curated release notes -----------------------------------------------------------

NOTES="$ROOT/scripts/release-notes.sh"
mkdir -p "$TMP/notes/docs/release-notes"
expect "release-notes: no notes file for the version is refused" 1 \
  "no release notes for 0.3.0: write docs/release-notes/0.3.0.md" \
  env RELEASE_ROOT="$TMP/notes" bash "$NOTES" check 0.3.0
printf ' \n\t\n' >"$TMP/notes/docs/release-notes/0.3.0.md"
expect "release-notes: a blank notes file is refused" 1 "docs/release-notes/0.3.0.md is empty" \
  env RELEASE_ROOT="$TMP/notes" bash "$NOTES" check 0.3.0
expect "release-notes: body refuses a blank notes file too" 1 "is empty" \
  env RELEASE_ROOT="$TMP/notes" bash "$NOTES" body 0.3.0
body_out="$(RELEASE_ROOT="$TMP/notes" bash "$NOTES" body 0.3.0 2>/dev/null)"
if [[ -z "$body_out" ]]; then ok "release-notes: a refused body prints nothing"; else
  fail "release-notes: a refused body prints nothing (got: $body_out)"
fi
expect "release-notes: a version with a path in it is refused" 1 "is not a version" \
  env RELEASE_ROOT="$TMP/notes" bash "$NOTES" check ../../etc/passwd
expect "release-notes: a v prefix is refused" 1 "is not a version" \
  env RELEASE_ROOT="$TMP/notes" bash "$NOTES" check v0.3.0
expect "release-notes: unknown subcommand prints usage" 2 "Usage:" bash "$NOTES" show 0.3.0
# Shell syntax in the notes is text: copied as it is, never run nor expanded.
cat >"$TMP/notes/docs/release-notes/0.3.0-beta.2.md" <<'NOTES_EOF'
## What's new

- `$(touch PWNED)` and ${version} and $HOME stay text; so does `backtick`.
NOTES_EOF
expect "release-notes: check prints the notes file" 0 "docs/release-notes/0.3.0-beta.2.md" \
  env RELEASE_ROOT="$TMP/notes" bash "$NOTES" check 0.3.0-beta.2
body_out="$(cd "$TMP/notes" && RELEASE_ROOT="$TMP/notes" bash "$NOTES" body 0.3.0-beta.2)"; rc=$?
want_tail="$(cat "$TMP/notes/docs/release-notes/0.3.0-beta.2.md")"
if [[ $rc -eq 0 && "$body_out" == "## Install"* && "$body_out" == *"$want_tail" \
      && "$body_out" == *"TableMax_0.3.0-beta.2_x64-setup.exe"* && "$body_out" == *"TableMax_0.3.0-beta.2_amd64.deb"* ]]; then
  ok "release-notes: the body is the install text for the version, then the notes file as written"
else
  fail "release-notes: the body is the install text for the version, then the notes file as written (exit $rc: $body_out)"
fi
if [[ ! -e "$TMP/notes/PWNED" && "$body_out" == *'`$(touch PWNED)` and ${version} and $HOME'* ]]; then
  ok "release-notes: shell syntax in the notes file is neither run nor expanded"
else
  fail "release-notes: shell syntax in the notes file is neither run nor expanded"
fi
for needle in "not signed" "Run anyway" "Get-FileHash" "SHA256SUMS" "macOS: not available yet"; do
  if [[ "$body_out" != *"$needle"* ]]; then fail "release-notes: the install text says '$needle'"; continue; fi
  ok "release-notes: the install text says '$needle'"
done
expect "the repository has notes for its next release, 0.2.0-beta.1" 0 "docs/release-notes/0.2.0-beta.1.md" \
  bash "$NOTES" check 0.2.0-beta.1

# --- pinned AppImage tools -----------------------------------------------------------

TOOLS="$ROOT/scripts/release-tools.sh"
sha() { sha256sum "$1" | cut -d' ' -f1; }
src="$TMP/tools-src"
mkdir -p "$src"
printf 'apprun\n' >"$src/AppRun"
# linuxdeploy is an AppImage: its type 2 magic "AI\2" is at offset 8.
printf '\177ELF\002\001\001\000AI\002linuxdeploy\n' >"$src/linuxdeploy.AppImage"
# The runtime: a copy of `true` plus the section appimagetool fills in (.digest_md5).
printf '0123456789abcdef' >"$TMP/digest"
objcopy --add-section .digest_md5="$TMP/digest" "$(type -P true)" "$src/runtime"
cat >"$TMP/pins" <<EOF
# name the bundler looks for, SHA-256, URL
AppRun-x86_64 $(sha "$src/AppRun") file://$src/AppRun

linuxdeploy-0000000-x86_64.AppImage $(sha "$src/linuxdeploy.AppImage") file://$src/linuxdeploy.AppImage
type2-runtime-x86_64 $(sha "$src/runtime") file://$src/runtime
EOF
tools() { env RELEASE_TOOLS_PINS="$TMP/pins" bash "$TOOLS" "$@"; }
# What the bundler does to linuxdeploy on every AppImage build: it zeroes the magic. Dated a
# minute ahead, like every file "the bundler" writes below, so that any filesystem sees it
# as newer than the install.
later="@$(($(date +%s) + 60))"
patch_linuxdeploy() {
  printf '\0\0\0' | dd of="$1/linuxdeploy-0000000-x86_64.AppImage" bs=1 seek=8 conv=notrunc 2>/dev/null
  touch -d "$later" "$1/linuxdeploy-0000000-x86_64.AppImage"
}

expect "install downloads each pinned tool and checks its SHA-256" 0 \
  "ok   type2-runtime-x86_64" tools install "$TMP/tools"
if cmp -s "$src/AppRun" "$TMP/tools/AppRun-x86_64" \
   && cmp -s "$src/linuxdeploy.AppImage" "$TMP/tools/linuxdeploy-0000000-x86_64.AppImage" \
   && [[ -x "$TMP/tools/AppRun-x86_64" && -x "$TMP/tools/type2-runtime-x86_64" ]]; then
  ok "install writes each tool, executable, under the name the bundler looks for"
else
  fail "install writes each tool, executable, under the name the bundler looks for"; ls -la "$TMP/tools"
fi
patch_linuxdeploy "$TMP/tools"
expect "install runs again over an existing directory" 0 "ok   AppRun-x86_64" tools install "$TMP/tools"
if cmp -s "$src/linuxdeploy.AppImage" "$TMP/tools/linuxdeploy-0000000-x86_64.AppImage"; then
  ok "a new install replaces a tool changed since"
else
  fail "a new install replaces a tool changed since"
fi
expect "env points appimagetool at the pinned runtime" 0 \
  "export LDAI_RUNTIME_FILE=$TMP/tools/type2-runtime-x86_64" tools env "$TMP/tools"
expect "env refuses a directory without the pinned runtime" 1 "run install first" \
  tools env "$TMP/no-tools"

# The last pin is wrong: the tools before it, though fine, must not be installed either.
sed "s/^type2-runtime-x86_64 [0-9a-f]*/type2-runtime-x86_64 $(printf '0%.0s' {1..64})/" "$TMP/pins" >"$TMP/pins-bad"
expect "a SHA-256 mismatch fails and names the tool" 1 "type2-runtime-x86_64: SHA-256 mismatch" \
  env RELEASE_TOOLS_PINS="$TMP/pins-bad" bash "$TOOLS" install "$TMP/tools-bad"
if [[ -z "$(ls -A "$TMP/tools-bad" 2>/dev/null)" ]]; then ok "a SHA-256 mismatch installs nothing"; else
  fail "a SHA-256 mismatch installs nothing"; ls -la "$TMP/tools-bad"
fi
sed "s#file://$src/runtime#file://$src/missing#" "$TMP/pins" >"$TMP/pins-404"
expect "a failed download fails and names the tool" 1 "type2-runtime-x86_64: download failed" \
  env RELEASE_TOOLS_PINS="$TMP/pins-404" bash "$TOOLS" install "$TMP/tools-404"
sed "s#file://$src/runtime#http://127.0.0.1:9/runtime#" "$TMP/pins" >"$TMP/pins-http"
expect "a plain http URL is refused by protocol, before any connection" 1 'Protocol "http"' \
  env RELEASE_TOOLS_PINS="$TMP/pins-http" bash "$TOOLS" install "$TMP/tools-http"

# An AppImage made by appimagetool: the runtime with its digest section filled in, then the
# squashfs payload.
appimage_from() { # $1 = runtime, $2 = output
  local off
  cp "$1" "$2"
  off="$(grep -obUa 0123456789abcdef "$2" | head -1 | cut -d: -f1)"
  printf 'fedcba9876543210' | dd of="$2" bs=1 seek="$off" conv=notrunc 2>/dev/null
  printf 'hsqs payload\n' >>"$2"
}
appimage_from "$src/runtime" "$TMP/T.AppImage"

# Right after an install, as if the bundler had taken its tools from another directory.
expect "a build that never patched the pinned linuxdeploy fails the check" 1 \
  "the bundler did not patch linuxdeploy-0000000-x86_64.AppImage" \
  tools check "$TMP/T.AppImage" "$TMP/tools"

# A build: linuxdeploy patched, the plugin scripts embedded in the CLI rewritten.
patch_linuxdeploy "$TMP/tools"
for f in linuxdeploy-plugin-gtk.sh linuxdeploy-plugin-gstreamer.sh; do
  printf '#!/bin/sh\n' >"$TMP/tools/$f"; touch -d "$later" "$TMP/tools/$f"
done
expect "check passes when the build used the pinned tools and the AppImage holds the pinned runtime" 0 \
  "T.AppImage starts with the pinned AppImage runtime" tools check "$TMP/T.AppImage" "$TMP/tools"
expect "the patched linuxdeploy still matches its pin, the embedded scripts are not downloads" 0 \
  "the bundler downloaded no tool" tools check "$TMP/T.AppImage" "$TMP/tools"

printf 'other\n' >"$TMP/tools/linuxdeploy-1234567-x86_64.AppImage"
touch -d "$later" "$TMP/tools/linuxdeploy-1234567-x86_64.AppImage"
expect "a tool the bundler downloaded during the build fails the check and is named" 1 \
  "linuxdeploy-1234567-x86_64.AppImage" tools check "$TMP/T.AppImage" "$TMP/tools"
rm "$TMP/tools/linuxdeploy-1234567-x86_64.AppImage"

cp "$TMP/tools/AppRun-x86_64" "$TMP/AppRun-kept"
printf 'replaced\n' >"$TMP/tools/AppRun-x86_64"
expect "a pinned tool replaced after install fails the check" 1 "AppRun-x86_64: SHA-256" \
  tools check "$TMP/T.AppImage" "$TMP/tools"
cp -a "$TMP/tools" "$TMP/tools-missing"
rm "$TMP/tools-missing/AppRun-x86_64"
expect "a pinned tool missing after the build fails the check" 1 "AppRun-x86_64: missing" \
  tools check "$TMP/T.AppImage" "$TMP/tools-missing"
cp "$TMP/AppRun-kept" "$TMP/tools/AppRun-x86_64"

objcopy --add-section .digest_md5="$TMP/digest" "$(type -P false)" "$TMP/other-runtime"
appimage_from "$TMP/other-runtime" "$TMP/other.AppImage"
expect "an AppImage made with another runtime fails the check" 1 \
  "other.AppImage does not start with the pinned AppImage runtime" \
  tools check "$TMP/other.AppImage" "$TMP/tools"
expect "check needs an install first" 1 "run install first" \
  tools check "$TMP/T.AppImage" "$TMP/no-tools"
expect "check needs an existing AppImage" 1 "no such file" \
  tools check "$TMP/nope.AppImage" "$TMP/tools"

# The build log: the Tauri CLI prints "Downloading <url>" for each tool it fetches.
printf '    Bundling T_1_amd64.deb (x)\n    Bundling T_1_amd64.AppImage (x)\n    Finished 2 bundles at:\n' \
  >"$TMP/build-clean.log"
expect "a build log without downloads passes" 0 "the build downloaded nothing" \
  bash "$TOOLS" check-log "$TMP/build-clean.log"
{ cat "$TMP/build-clean.log"
  printf '\033[1m\033[32m Downloading\033[0m https://github.com/x/y/releases/download/continuous/z.AppImage\n'
} >"$TMP/build-dl.log"
expect "a build log with a download (colours included) fails and shows it" 1 \
  "https://github.com/x/y/releases/download/continuous/z.AppImage" \
  bash "$TOOLS" check-log "$TMP/build-dl.log"
expect "check-log needs an existing log" 1 "no such file" bash "$TOOLS" check-log "$TMP/nope.log"

# The pins follow the Tauri CLI of pnpm-lock.yaml.
expect "the pins were made for the Tauri CLI of pnpm-lock.yaml" 0 "@tauri-apps/cli" \
  bash "$TOOLS" cli
printf "packages:\n\n  '@tauri-apps/cli@9.9.9':\n    resolution: {}\n\nsnapshots:\n\n  '@tauri-apps/cli@9.9.9':\n    optionalDependencies: {}\n" \
  >"$TMP/pnpm-lock-other.yaml"
expect "another Tauri CLI in the lockfile fails and says which" 1 "pnpm-lock-other.yaml has @tauri-apps/cli 9.9.9" \
  bash "$TOOLS" cli "$TMP/pnpm-lock-other.yaml"
printf 'packages:\n' >"$TMP/pnpm-lock-none.yaml"
expect "a lockfile without the Tauri CLI fails" 1 "no @tauri-apps/cli" \
  bash "$TOOLS" cli "$TMP/pnpm-lock-none.yaml"

# The real pin table: a SHA-256 and a release that does not move for every tool.
list="$(bash "$TOOLS" list 2>&1)"; rc=$?
bad=""
release_url='^https://github\.com/[^/]+/[^/]+/releases/download/[^/]+/[^/]+$'
while read -r name sum url extra; do
  [[ -n "$name" && -z "$extra" && "$sum" =~ ^[0-9a-f]{64}$ && "$url" =~ $release_url \
     && "$url" != */continuous/* ]] || bad+="${name:-<empty line>} "
done <<<"$list"
if [[ $rc -eq 0 && -n "$list" && -z "$bad" && "$list" == *"type2-runtime-x86_64 "* ]]; then
  ok "every real pin has a SHA-256 and a fixed GitHub release (no continuous build)"
else
  fail "every real pin has a SHA-256 and a fixed GitHub release (exit $rc, bad lines: ${bad:-none}; list: $list)"
fi
expect "release-tools.sh without a subcommand prints usage" 2 "Usage:" bash "$TOOLS"

echo
if [[ $failures -eq 0 ]]; then echo "all release script tests passed"; else
  echo "$failures release script test(s) failed"; exit 1
fi
