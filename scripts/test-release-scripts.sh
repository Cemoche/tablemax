#!/usr/bin/env bash
# Tests for scripts/release-check-version.sh, the glibc check of scripts/release-smoke.sh,
# scripts/release-files.sh, scripts/release-bump.sh, scripts/release-check-order.sh,
# scripts/release-notes.sh, scripts/release-tools.sh, scripts/release-updater.sh (keys made
# at run time), scripts/release-signer.sh (no download: a local archive) and the shape of the
# signing jobs of release.yml, scripts/release-update-feed.sh (fixture manifests, fake gh), scripts/release-check-absent.sh (fake gh) and the logic of scripts/release-smoke-macos.sh (against stubs of the macOS
# tools).
# Usage: bash scripts/test-release-scripts.sh
#   (needs jq, dpkg-deb, objdump, objcopy, readelf, curl, minisign; no network: file:// URLs
#   only)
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

# appimage-fuse: usage, a missing file, and the in-container checks against stub "AppImages"
# (the real mount runs in the release workflow only).
expect "appimage-fuse: no file prints the usage line" 1 "usage: appimage-fuse <file.AppImage> [seconds] [image]" \
  bash "$SMOKE" appimage-fuse
expect "appimage-fuse: a missing file fails" 1 "no such file" bash "$SMOKE" appimage-fuse "$TMP/nope.AppImage"
printf '#!/bin/sh\nexit 3\n' >"$TMP/fuse-exits.AppImage"
printf '#!/bin/sh\nsleep 30\n' >"$TMP/fuse-nomount.AppImage"
expect "appimage-fuse: an AppImage that exits fails" 1 "FAIL AppImage exited with 3 before 4s without extract-and-run" \
  env SMOKE_XVFB=env bash "$SMOKE" appimage-fuse-here "$TMP/fuse-exits.AppImage" 4
expect "appimage-fuse: an AppImage that runs without a FUSE mount fails" 1 "nothing is mounted through FUSE" \
  env SMOKE_XVFB=env bash "$SMOKE" appimage-fuse-here "$TMP/fuse-nomount.AppImage" 4
expect "appimage-fuse: seconds below 2 are refused" 1 "seconds must be a number of 2 or more" \
  env SMOKE_XVFB=env bash "$SMOKE" appimage-fuse-here "$TMP/fuse-nomount.AppImage" 1

# --- font licence in the packages (#384) ---------------------------------------------
mkdir -p "$TMP/lic/DEBIAN" "$TMP/lic/usr/share/doc/tablemax"
cp "$TMP/deb/DEBIAN/control" "$TMP/lic/DEBIAN/control"
echo "SIL OPEN FONT LICENSE Version 1.1" >"$TMP/lic/usr/share/doc/tablemax/JetBrainsMono-OFL.txt"
dpkg-deb -b --root-owner-group "$TMP/lic" "$TMP/lic.deb" >/dev/null
expect "licence: a .deb holding the OFL text passes" 0 "JetBrainsMono-OFL.txt is present and readable" \
  bash "$SMOKE" licence "$TMP/lic.deb"
expect "licence: a .deb without the file fails" 1 "is missing, empty or not the OFL text" \
  bash "$SMOKE" licence "$TMP/empty.deb"
: >"$TMP/lic/usr/share/doc/tablemax/JetBrainsMono-OFL.txt"
dpkg-deb -b --root-owner-group "$TMP/lic" "$TMP/lic-empty.deb" >/dev/null
expect "licence: an empty file fails" 1 "is missing, empty or not the OFL text" \
  bash "$SMOKE" licence "$TMP/lic-empty.deb"

# --- release file list ---------------------------------------------------------------

FILES="$ROOT/scripts/release-files.sh"
mk() { mkdir -p "$1"; shift; local f; for f in "$@"; do : >"$f"; done; }
# rel <dir> [<extra file name>...]: the five packages of a release, plus the extra files.
rel() {
  local dir="$1" f; shift
  mk "$dir" "$dir/T_1_amd64.deb" "$dir/T_1_amd64.AppImage" "$dir/T_1_x64-setup.exe" "$dir/T_1_universal.dmg" \
    "$dir/T_1_universal.app.tar.gz"
  for f in "$@"; do : >"$dir/$f"; done
}
# sums <dir> <file name>...: writes <dir>/SHA256SUMS over these files, as the publish job does.
sums() { local dir="$1"; shift; (cd "$dir" && sha256sum -- "$@" >SHA256SUMS); }

rel "$TMP/rel-ok"
printf 'deb\n' >"$TMP/rel-ok/T_1_amd64.deb"; printf 'appimage\n' >"$TMP/rel-ok/T_1_amd64.AppImage"
printf 'installer\n' >"$TMP/rel-ok/T_1_x64-setup.exe"; printf 'dmg\n' >"$TMP/rel-ok/T_1_universal.dmg"
printf 'app archive\n' >"$TMP/rel-ok/T_1_universal.app.tar.gz"
expect "one .deb and one AppImage are listed" 0 "T_1_amd64.AppImage" bash "$FILES" "$TMP/rel-ok"
expect "release-files: one setup.exe is listed" 0 "T_1_x64-setup.exe" bash "$FILES" "$TMP/rel-ok"
expect "release-files: one universal dmg is listed" 0 "T_1_universal.dmg" bash "$FILES" "$TMP/rel-ok"
listed="$(bash "$FILES" "$TMP/rel-ok" 2>&1)"
if [[ "$listed" == "$TMP/rel-ok/T_1_amd64.deb"$'\n'"$TMP/rel-ok/T_1_amd64.AppImage"$'\n'"$TMP/rel-ok/T_1_x64-setup.exe"$'\n'"$TMP/rel-ok/T_1_universal.dmg"$'\n'"$TMP/rel-ok/T_1_universal.app.tar.gz" ]]; then
  ok "the list is the five packages, one path per line"
else
  fail "the list is the five packages, one path per line (got: $listed)"
fi

mk "$TMP/rel-two-exe" "$TMP/rel-two-exe/T.deb" "$TMP/rel-two-exe/T.AppImage" \
  "$TMP/rel-two-exe/a_x64-setup.exe" "$TMP/rel-two-exe/b_x64-setup.exe" "$TMP/rel-two-exe/T_universal.dmg"
expect "release-files: two setup.exe are refused" 1 "expected 1 Windows installer (*_x64-setup.exe) in $TMP/rel-two-exe, found 2" \
  bash "$FILES" "$TMP/rel-two-exe"
rel "$TMP/rel-msi" T_1_x64_en-US.msi
expect "release-files: a stray .msi is refused" 1 "unexpected entries in $TMP/rel-msi: T_1_x64_en-US.msi" \
  bash "$FILES" "$TMP/rel-msi"
mk "$TMP/rel-no-exe" "$TMP/rel-no-exe/T.deb" "$TMP/rel-no-exe/T.AppImage" "$TMP/rel-no-exe/T_universal.dmg"
expect "release-files: missing setup.exe is refused" 1 "expected 1 Windows installer (*_x64-setup.exe) in $TMP/rel-no-exe, found 0" \
  bash "$FILES" "$TMP/rel-no-exe"
mk "$TMP/rel-two-dmg" "$TMP/rel-two-dmg/T.deb" "$TMP/rel-two-dmg/T.AppImage" "$TMP/rel-two-dmg/T_x64-setup.exe" \
  "$TMP/rel-two-dmg/a_universal.dmg" "$TMP/rel-two-dmg/b_universal.dmg"
expect "release-files: two dmg are refused" 1 "expected 1 macOS DMG (*_universal.dmg) in $TMP/rel-two-dmg, found 2" \
  bash "$FILES" "$TMP/rel-two-dmg"
mk "$TMP/rel-no-dmg" "$TMP/rel-no-dmg/T.deb" "$TMP/rel-no-dmg/T.AppImage" "$TMP/rel-no-dmg/T_x64-setup.exe"
expect "release-files: missing dmg is refused" 1 "expected 1 macOS DMG (*_universal.dmg) in $TMP/rel-no-dmg, found 0" \
  bash "$FILES" "$TMP/rel-no-dmg"
# Only the universal DMG: a single-architecture one (an aarch64 or x64 build) is another file.
rel "$TMP/rel-arm-dmg" T_1_aarch64.dmg
expect "release-files: a DMG that is not the universal one is refused" 1 "unexpected entries in $TMP/rel-arm-dmg: T_1_aarch64.dmg" \
  bash "$FILES" "$TMP/rel-arm-dmg"
rel "$TMP/rel-app-tgz" T_2_universal.app.tar.gz
expect "release-files: two app archives are refused" 1 "expected 1 macOS update archive (*_universal.app.tar.gz) in $TMP/rel-app-tgz, found 2" \
  bash "$FILES" "$TMP/rel-app-tgz"
rel "$TMP/rel-no-tgz"; rm "$TMP/rel-no-tgz/T_1_universal.app.tar.gz"
expect "release-files: a missing app archive is refused" 1 "expected 1 macOS update archive (*_universal.app.tar.gz) in $TMP/rel-no-tgz, found 0" \
  bash "$FILES" "$TMP/rel-no-tgz"
# The update feed (scripts/release-updater.sh): latest.json is published, the signatures are
# not (their text is in latest.json).
rel "$TMP/rel-feed" latest.json
expect "release_files_accepts_tarball_and_manifest" 0 \
  "$TMP/rel-feed/T_1_universal.app.tar.gz"$'\n'"$TMP/rel-feed/latest.json" bash "$FILES" "$TMP/rel-feed"
rel "$TMP/rel-sig" latest.json T_1_amd64.AppImage.sig
expect "release-files: a signature file is refused" 1 "unexpected entries in $TMP/rel-sig: T_1_amd64.AppImage.sig" \
  bash "$FILES" "$TMP/rel-sig"
rel "$TMP/rel-feed-other" latest.json other.json
expect "release-files: another JSON file is refused" 1 "unexpected entries in $TMP/rel-feed-other: other.json" \
  bash "$FILES" "$TMP/rel-feed-other"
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
if [[ ${#lines[@]} -eq 5 && -f "${lines[0]}" && -f "${lines[1]}" && "${lines[2]}" == "$weird/T_1_x64-setup.exe" \
   && "${lines[3]}" == "$weird/T_1_universal.dmg" && "${lines[4]}" == "$weird/T_1_universal.app.tar.gz" \
   && -z "$(ls -A "$TMP/rel-meta-cwd")" ]]; then
  ok "a directory name with spaces and shell metacharacters is listed as it is"
else
  fail "a directory name with spaces and shell metacharacters is listed as it is (got: ${lines[*]})"
fi

# SHA256SUMS, when it is there, must cover every package (the Windows installer and the DMG
# included).
sums "$TMP/rel-ok" T_1_amd64.deb T_1_amd64.AppImage T_1_x64-setup.exe T_1_universal.dmg T_1_universal.app.tar.gz
expect "SHA256SUMS is listed when present" 0 "$TMP/rel-ok/T_1_universal.app.tar.gz"$'\n'"$TMP/rel-ok/SHA256SUMS" \
  bash "$FILES" "$TMP/rel-ok"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-feed"; printf '{}\n' >"$TMP/rel-sums-feed/latest.json"
expect "a SHA256SUMS without latest.json is refused" 1 \
  "SHA256SUMS does not list exactly the packages" bash "$FILES" "$TMP/rel-sums-feed"
sums "$TMP/rel-sums-feed" T_1_amd64.deb T_1_amd64.AppImage T_1_x64-setup.exe T_1_universal.dmg T_1_universal.app.tar.gz latest.json
expect "SHA256SUMS covers latest.json, listed after it" 0 "$TMP/rel-sums-feed/latest.json"$'\n'"$TMP/rel-sums-feed/SHA256SUMS" \
  bash "$FILES" "$TMP/rel-sums-feed"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-tgz"; sums "$TMP/rel-sums-tgz" T_1_amd64.deb T_1_amd64.AppImage T_1_x64-setup.exe T_1_universal.dmg
expect "a SHA256SUMS without the app archive is refused" 1 \
  "SHA256SUMS does not list exactly the packages" bash "$FILES" "$TMP/rel-sums-tgz"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-linux"; sums "$TMP/rel-sums-linux" T_1_amd64.deb T_1_amd64.AppImage T_1_universal.dmg T_1_universal.app.tar.gz
expect "a SHA256SUMS without the Windows installer is refused" 1 \
  "SHA256SUMS does not list exactly the packages" bash "$FILES" "$TMP/rel-sums-linux"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-nodmg"; sums "$TMP/rel-sums-nodmg" T_1_amd64.deb T_1_amd64.AppImage T_1_x64-setup.exe T_1_universal.app.tar.gz
expect "a SHA256SUMS without the DMG is refused" 1 \
  "SHA256SUMS does not list exactly the packages" bash "$FILES" "$TMP/rel-sums-nodmg"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-dmg-old"; printf 'changed\n' >"$TMP/rel-sums-dmg-old/T_1_universal.dmg"
expect "a SHA256SUMS that does not match the DMG is refused" 1 "T_1_universal.dmg: FAILED" \
  bash "$FILES" "$TMP/rel-sums-dmg-old"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-old"; printf 'changed\n' >"$TMP/rel-sums-old/T_1_x64-setup.exe"
expect "a SHA256SUMS that does not match a package is refused" 1 "T_1_x64-setup.exe: FAILED" \
  bash "$FILES" "$TMP/rel-sums-old"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-twice"
sums "$TMP/rel-sums-twice" T_1_amd64.deb T_1_amd64.AppImage T_1_x64-setup.exe T_1_x64-setup.exe T_1_universal.dmg T_1_universal.app.tar.gz
expect "a SHA256SUMS that lists a package twice is refused" 1 \
  "SHA256SUMS does not list exactly the packages" bash "$FILES" "$TMP/rel-sums-twice"
cp -r "$TMP/rel-ok" "$TMP/rel-sums-empty"; : >"$TMP/rel-sums-empty/SHA256SUMS"
expect "an empty SHA256SUMS is refused" 1 "SHA256SUMS does not list exactly the packages" \
  bash "$FILES" "$TMP/rel-sums-empty"

# A line that is a bare file name (no hash) is still "listed" by name; only sha256sum --strict
# refuses it, without --strict the line is skipped and the package it named goes unchecked.
cp -r "$TMP/rel-ok" "$TMP/rel-sums-bare"
(cd "$TMP/rel-sums-bare" && sha256sum -- T_1_amd64.AppImage T_1_x64-setup.exe T_1_universal.dmg T_1_universal.app.tar.gz >SHA256SUMS \
  && echo T_1_amd64.deb >>SHA256SUMS)
expect "a SHA256SUMS line that is a bare file name without a hash is refused" 1 \
  "SHA256SUMS does not match the packages" bash "$FILES" "$TMP/rel-sums-bare"

# --version: the exact names of the tag's version, not any name with the right ending.
mk "$TMP/rel-named" "$TMP/rel-named/TableMax_1.2.3_amd64.deb" "$TMP/rel-named/TableMax_1.2.3_amd64.AppImage" \
  "$TMP/rel-named/TableMax_1.2.3_x64-setup.exe" "$TMP/rel-named/TableMax_1.2.3_universal.dmg" \
  "$TMP/rel-named/TableMax_1.2.3_universal.app.tar.gz"
mk "$TMP/rel-named-win" "$TMP/rel-named-win/TableMax_1.2.3_x64-setup.exe"
mk "$TMP/rel-named-mac" "$TMP/rel-named-mac/TableMax_1.2.3_universal.dmg" "$TMP/rel-named-mac/TableMax_1.2.3_universal.app.tar.gz"
expect "--version accepts the exact names" 0 "TableMax_1.2.3_x64-setup.exe" bash "$FILES" --version 1.2.3 "$TMP/rel-named"
expect "--version accepts the exact DMG name" 0 "TableMax_1.2.3_universal.dmg" bash "$FILES" --version 1.2.3 "$TMP/rel-named"
cp -r "$TMP/rel-named" "$TMP/rel-named-dmg-old"
mv "$TMP/rel-named-dmg-old/TableMax_1.2.3_universal.dmg" "$TMP/rel-named-dmg-old/TableMax_1.2.2_universal.dmg"
expect "--version refuses a DMG of another version" 1 "has no TableMax_1.2.3_universal.dmg" \
  bash "$FILES" --version 1.2.3 "$TMP/rel-named-dmg-old"
cp -r "$TMP/rel-named" "$TMP/rel-named-dmg-name"
mv "$TMP/rel-named-dmg-name/TableMax_1.2.3_universal.dmg" "$TMP/rel-named-dmg-name/tablemax_1.2.3_universal.dmg"
expect "--version refuses a DMG with another name" 1 "has no TableMax_1.2.3_universal.dmg" \
  bash "$FILES" --version 1.2.3 "$TMP/rel-named-dmg-name"
cp -r "$TMP/rel-named" "$TMP/rel-named-tgz-old"
mv "$TMP/rel-named-tgz-old/TableMax_1.2.3_universal.app.tar.gz" "$TMP/rel-named-tgz-old/TableMax_1.2.2_universal.app.tar.gz"
expect "--version refuses an app archive of another version" 1 "has no TableMax_1.2.3_universal.app.tar.gz" \
  bash "$FILES" --version 1.2.3 "$TMP/rel-named-tgz-old"
expect "--version refuses files of another version" 1 "has no TableMax_1.2.4_amd64.deb" \
  bash "$FILES" --version 1.2.4 "$TMP/rel-named"
expect "--version refuses names that only end right" 1 "has no TableMax_1_amd64.AppImage" \
  bash "$FILES" --version 1 "$TMP/rel-ok"
expect "--platform windows --version checks the installer only" 0 "TableMax_1.2.3_x64-setup.exe" \
  bash "$FILES" --platform windows --version 1.2.3 "$TMP/rel-named-win"
expect "--platform macos --version checks the DMG and the app archive" 0 \
  "TableMax_1.2.3_universal.dmg"$'\n'"$TMP/rel-named-mac/TableMax_1.2.3_universal.app.tar.gz" \
  bash "$FILES" --platform macos --version 1.2.3 "$TMP/rel-named-mac"
expect "--platform macos --version refuses a DMG of another version" 1 "has no TableMax_1.2.4_universal.dmg" \
  bash "$FILES" --platform macos --version 1.2.4 "$TMP/rel-named-mac"
expect "--version without a usable value prints usage" 2 "Usage:" bash "$FILES" --version "" "$TMP/rel-named"

# One platform's build artifact, before the publish job puts them together.
mk "$TMP/rel-linux" "$TMP/rel-linux/T_1_amd64.deb" "$TMP/rel-linux/T_1_amd64.AppImage"
expect "--platform linux lists the .deb and the AppImage without an installer" 0 \
  "$TMP/rel-linux/T_1_amd64.deb"$'\n'"$TMP/rel-linux/T_1_amd64.AppImage" bash "$FILES" --platform linux "$TMP/rel-linux"
expect "--platform linux refuses a Windows installer, a DMG and an app archive" 1 "unexpected entries in $TMP/rel-ok: SHA256SUMS T_1_universal.app.tar.gz T_1_universal.dmg T_1_x64-setup.exe" \
  bash "$FILES" --platform linux "$TMP/rel-ok"
mk "$TMP/rel-linux-vite" "$TMP/rel-linux-vite/T.deb" "$TMP/rel-linux-vite/T.AppImage" "$TMP/rel-linux-vite/index.html"
expect "--platform linux refuses a frontend build next to the packages (#60)" 1 "unexpected entries" \
  bash "$FILES" --platform linux "$TMP/rel-linux-vite"
mk "$TMP/rel-windows" "$TMP/rel-windows/T_1_x64-setup.exe"
expect "--platform windows lists the installer alone" 0 "$TMP/rel-windows/T_1_x64-setup.exe" \
  bash "$FILES" --platform windows "$TMP/rel-windows"
expect "--platform windows refuses the Linux packages and the DMG" 1 "unexpected entries in $TMP/rel-msi: T_1_amd64.AppImage T_1_amd64.deb T_1_universal.app.tar.gz T_1_universal.dmg T_1_x64_en-US.msi" \
  bash "$FILES" --platform windows "$TMP/rel-msi"
mk "$TMP/rel-macos" "$TMP/rel-macos/T_1_universal.dmg" "$TMP/rel-macos/T_1_universal.app.tar.gz"
expect "--platform macos lists the DMG and the app archive" 0 \
  "$TMP/rel-macos/T_1_universal.dmg"$'\n'"$TMP/rel-macos/T_1_universal.app.tar.gz" \
  bash "$FILES" --platform macos "$TMP/rel-macos"
mk "$TMP/rel-macos-dmg-only" "$TMP/rel-macos-dmg-only/T_1_universal.dmg"
expect "--platform macos refuses a build without its app archive" 1 "expected 1 macOS update archive" \
  bash "$FILES" --platform macos "$TMP/rel-macos-dmg-only"
mk "$TMP/rel-macos-feed" "$TMP/rel-macos-feed/T_1_universal.dmg" "$TMP/rel-macos-feed/T_1_universal.app.tar.gz" \
  "$TMP/rel-macos-feed/latest.json"
expect "--platform macos refuses latest.json (the publish job writes it)" 1 "unexpected entries in $TMP/rel-macos-feed: latest.json" \
  bash "$FILES" --platform macos "$TMP/rel-macos-feed"
rel "$TMP/rel-macos-mixed"
expect "--platform macos refuses the Linux packages and the installer" 1 "unexpected entries in $TMP/rel-macos-mixed: T_1_amd64.AppImage T_1_amd64.deb T_1_x64-setup.exe" \
  bash "$FILES" --platform macos "$TMP/rel-macos-mixed"
mk "$TMP/rel-macos-two" "$TMP/rel-macos-two/a_universal.dmg" "$TMP/rel-macos-two/b_universal.dmg"
expect "--platform macos refuses two DMG" 1 "expected 1 macOS DMG (*_universal.dmg) in $TMP/rel-macos-two, found 2" \
  bash "$FILES" --platform macos "$TMP/rel-macos-two"
mk "$TMP/rel-macos-none"
expect "--platform macos refuses a build without its DMG" 1 "expected 1 macOS DMG (*_universal.dmg) in $TMP/rel-macos-none, found 0" \
  bash "$FILES" --platform macos "$TMP/rel-macos-none"
expect "an unknown platform prints usage" 2 "Usage:" bash "$FILES" --platform darwin "$TMP/rel-ok"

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
for needle in "not signed" "Run anyway" "Get-FileHash" "SHA256SUMS" "TableMax_0.3.0-beta.2_universal.dmg" \
  "13.3 or later, Apple Silicon and Intel" "drag TableMax to Applications **first**" "signed ad hoc and not notarised" \
  "Control-click TableMax" "Privacy & Security ▸ **Open Anyway**" "**macOS 15 and later**: only System Settings" \
  "may hide this button" "shasum -a 256 -c SHA256SUMS --ignore-missing"; do
  if [[ "$body_out" != *"$needle"* ]]; then fail "release-notes: the install text says '$needle'"; continue; fi
  ok "release-notes: the install text says '$needle'"
done
# The quarantine shortcut is for the README's fallback only, with its warning; never in the notes.
for needle in "xattr" "not available yet"; do
  if [[ "$body_out" == *"$needle"* ]]; then fail "release-notes: the install text never says '$needle'"; continue; fi
  ok "release-notes: the install text never says '$needle'"
done
expect "the repository has notes for its next release, 0.2.0-beta.1" 0 "docs/release-notes/0.2.0-beta.1.md" \
  bash "$NOTES" check 0.2.0-beta.1
body_out="$(bash "$NOTES" body 0.2.0-beta.1 2>&1)"
for needle in "xattr" "not available yet"; do
  if [[ "$body_out" == *"$needle"* ]]; then fail "release-notes: the 0.2.0-beta.1 release text never says '$needle'"; continue; fi
  ok "release-notes: the 0.2.0-beta.1 release text never says '$needle'"
done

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

# --- macOS smoke test (scripts/release-smoke-macos.sh) -------------------------------
#
# The script runs for real on macOS runners only (release.yml, smoke-macos). Here its logic
# runs on Linux against stubs of the macOS tools (hdiutil, codesign, lipo, vtool, otool,
# plutil, xattr, spctl, open, osascript, screencapture…), put first on PATH: each check must
# print FAIL when its tool reports what the check refuses, and a check whose tool gives
# nothing must FAIL too, never pass by silence.

MAC="$ROOT/scripts/release-smoke-macos.sh"
M="$TMP/mac"
mkdir -p "$M/bin" "$M/vtool" "$M/state"
stub() { cat >"$M/bin/$1"; chmod +x "$M/bin/$1"; }
# The slice a stubbed file stands for: its first line after the 4 magic bytes.
cat >"$M/bin/_slice_of" <<'EOF'
#!/bin/sh
tail -c +5 "$1" | head -1 | sed -n 's/^slice //p'
EOF
chmod +x "$M/bin/_slice_of"
stub uname <<'EOF'
#!/bin/sh
case "$1" in -s) echo "${STUB_UNAME_S:-Darwin}" ;; -m) echo arm64 ;; *) echo Darwin ;; esac
EOF
stub sw_vers <<'EOF'
#!/bin/sh
case "$1" in -productVersion) echo 15.5 ;; -buildVersion) echo 24F74 ;; *) echo macOS ;; esac
EOF
stub sysctl <<'EOF'
#!/bin/sh
echo 0
EOF
stub hdiutil <<'EOF'
#!/bin/sh
cmd="$1"; shift
case "$cmd" in
  attach)
    mp="" dmg=""
    while [ $# -gt 0 ]; do
      case "$1" in -mountpoint) mp="$2"; shift 2 ;; -*) shift ;; *) dmg="$1"; shift ;; esac
    done
    [ -s "$dmg" ] || { echo "hdiutil: attach failed - image not recognized" >&2; exit 1; }
    mkdir -p "$mp" && cp -a "$STUB_DMG_ROOT"/. "$mp"/ && printf '/dev/disk4s1\tApple_HFS\t%s\n' "$mp" ;;
  detach)
    for a; do case "$a" in -*) ;; *) find "$a" -mindepth 1 -delete ;; esac; done
    echo '"disk4" ejected.' ;;
  *) exit 1 ;;
esac
EOF
stub ditto <<'EOF'
#!/bin/sh
cp -a "$1" "$2"
EOF
stub plutil <<'EOF'
#!/bin/sh
# plutil -extract <key> raw -o - <Info.plist>; the fixture plist is "key=value" lines.
v="$(sed -n "s/^$2=//p" "$6")"
[ -n "$v" ] || { echo "Could not extract value" >&2; exit 1; }
printf '%s\n' "$v"
EOF
stub codesign <<'EOF'
#!/bin/sh
for a; do
  case "$a" in
    --verify)
      [ "${STUB_CODESIGN_VERIFY:-0}" = 0 ] && exit 0
      echo "TableMax.app: a sealed resource is missing or invalid" >&2; exit 1 ;;
    -dv)
      {
        echo "Identifier=${STUB_CS_IDENTIFIER:-io.github.cemoche.tablemax}"
        echo "Format=app bundle with Mach-O universal (x86_64 arm64)"
        if [ "${STUB_CS_SIGNATURE:-adhoc}" = adhoc ]; then
          echo "CodeDirectory v=20400 size=1 flags=0x10002(adhoc,runtime) hashes=1+7 location=embedded"
          echo "Signature=adhoc"
        else
          echo "CodeDirectory v=20500 size=1 flags=0x10000(runtime) hashes=1+7 location=embedded"
          echo "Authority=Developer ID Application: Someone (ABCDE12345)"
        fi
        echo "TeamIdentifier=not set"
      } >&2
      exit 0 ;;
    --entitlements)
      [ "${STUB_ENTITLEMENTS:-0}" = 1 ] && echo '<?xml version="1.0"?><plist><dict><key>com.apple.security.get-task-allow</key><true/></dict></plist>'
      exit 0 ;;
    -r-) echo '# designated => cdhash H"0123456789abcdef0123456789abcdef01234567"'; exit 0 ;;
  esac
done
exit 1
EOF
stub lipo <<'EOF'
#!/bin/sh
if [ "$1" = -archs ]; then
  s="$(_slice_of "$2")"
  if [ -n "$s" ]; then echo "$s"; else echo "${STUB_LIPO_ARCHS-x86_64 arm64}"; fi
  exit 0
fi
in="" arch="" out=""
while [ $# -gt 0 ]; do
  case "$1" in -thin) arch="$2"; shift 2 ;; -output) out="$2"; shift 2 ;; *) in="$1"; shift ;; esac
done
case " ${STUB_LIPO_ARCHS-x86_64 arm64} " in
  *" $arch "*) ;;
  *) echo "lipo: $in does not contain the specified architecture ($arch) to thin it to" >&2; exit 1 ;;
esac
[ "${STUB_SAME_SLICES:-0}" = 1 ] && arch=arm64
printf '\317\372\355\376slice %s\n' "$arch" >"$out"
EOF
cat >"$M/vtool/vtool" <<'EOF'
#!/bin/sh
s="$(_slice_of "$2")"
eval "m=\${STUB_MINOS_$s:-13.3}"
printf '%s:\nLoad command 10\n      cmd LC_BUILD_VERSION\n  cmdsize 32\n platform MACOS\n    minos %s\n      sdk 15.2\n' "$2" "$m"
EOF
chmod +x "$M/vtool/vtool"
stub otool <<'EOF'
#!/bin/sh
s="$(_slice_of "$2")"
echo "$2:"
case "$1" in
  -L)
    [ "${STUB_OTOOL_NO_LIBS:-0}" = 1 ] && exit 0
    for lib in /System/Library/Frameworks/WebKit.framework/Versions/A/WebKit /usr/lib/libobjc.A.dylib \
      /usr/lib/libSystem.B.dylib ${STUB_OTOOL_EXTRA_LIB:-}; do
      printf '\t%s (compatibility version 1.0.0, current version 1.0.0)\n' "$lib"
    done ;;
  -l)
    eval "m=\${STUB_MINOS_$s:-13.3}"
    printf 'Load command 0\n      cmd LC_SEGMENT_64\n  cmdsize 72\n  segname __PAGEZERO\n'
    if [ "${STUB_OTOOL_NO_MINOS:-0}" != 1 ]; then
      printf 'Load command 10\n      cmd LC_BUILD_VERSION\n  cmdsize 32\n platform 1\n    minos %s\n      sdk 15.2\n' "$m"
    fi
    if [ -n "${STUB_RPATH:-}" ]; then
      printf 'Load command 15\n          cmd LC_RPATH\n      cmdsize 32\n         path %s (offset 12)\n' "$STUB_RPATH"
    fi ;;
esac
EOF
stub xattr <<'EOF'
#!/bin/sh
# Extended attributes kept in a file: "<path>\t<name>\t<value>" per line.
db="$STUB_STATE/xattrs"; touch "$db"
case "$1" in
  -p)
    P="$3" N="$2" awk -F'\t' '$1 == ENVIRON["P"] && $2 == ENVIRON["N"] { print $3; f = 1 } END { exit !f }' "$db" \
      || { echo "xattr: $3: No such xattr: $2" >&2; exit 1; } ;;
  -w)
    shift; [ "$1" = -r ] && shift
    find "$3" | while IFS= read -r f; do printf '%s\t%s\t%s\n' "$f" "$1" "$2" >>"$db"; done ;;
  -dr)
    [ "${STUB_XATTR_KEEPS:-0}" = 1 ] && exit 0
    P="$3" N="$2" awk -F'\t' '!(index($1, ENVIRON["P"]) == 1 && $2 == ENVIRON["N"])' "$db" >"$db.new"
    mv "$db.new" "$db" ;;
  -lr)
    P="$2" awk -F'\t' 'index($1, ENVIRON["P"]) == 1 { print $1 ": " $2 ": " $3 }' "$db" ;;
  *) exit 1 ;;
esac
EOF
stub spctl <<'EOF'
#!/bin/sh
case "$1" in
  --status) echo "assessments enabled" ;;
  *) for a; do p="$a"; done; printf '%s: rejected\nsource=no usable signature\n' "$p" >&2; exit 3 ;;
esac
EOF
# open: starts the fake app with the executable's path in its arguments (as ps shows a real
# app), unless it is the quarantined copy, which "Gatekeeper" blocks.
stub open <<'EOF'
#!/bin/sh
out=/dev/null err=/dev/null app=""
while [ $# -gt 0 ]; do
  case "$1" in
    --stdout) out="$2"; shift 2 ;; --stderr) err="$2"; shift 2 ;; --env) shift 2 ;; -*) shift ;;
    *) app="$1"; shift ;;
  esac
done
case "$app" in */quarantined/*) exit 0 ;; esac
exe="$(sed -n 's/^CFBundleExecutable=//p' "$app/Contents/Info.plist")"
sh "$STUB_STATE/../fake-app.sh" "$app/Contents/MacOS/$exe" </dev/null >"$out" 2>"$err" &
EOF
cat >"$M/fake-app.sh" <<'EOF'
#!/bin/sh
echo $$ >"$STUB_STATE/app.pid"
[ "${STUB_APP_EXIT:-0}" = 1 ] && { echo "dyld: Library not loaded" >&2; sleep 0.5; exit 1; }
mkdir -p "$HOME/Library/Application Support/io.github.cemoche.tablemax"
echo db >"$HOME/Library/Application Support/io.github.cemoche.tablemax/app.db"
[ "${STUB_APP_PANIC:-0}" = 1 ] && echo "thread 'main' panicked at src/lib.rs:1:1:" >&2
# The page script starts at once (commands.rs window_ready), unless it never does.
[ "${STUB_APP_NO_SCRIPT:-0}" = 1 ] || echo "tablemax: page script of window \"main\" started 0.40s after the app started" >&2
trap 'exit 0' TERM
# The page answers its close request (close_gate's line), unless it is silent.
if [ "${STUB_APP_SILENT:-0}" != 1 ]; then
  trap 'echo "tablemax: window \"main\" answered its close request after 0.05s" >&2; exit 0' TERM
fi
# Falls back on its first launch only (a slow page, once).
if [ "${STUB_APP_FALLBACK_ONCE:-0}" = 1 ] && [ ! -e "$STUB_STATE/fell" ]; then
  : >"$STUB_STATE/fell"
  STUB_APP_FALLBACK=1
fi
if [ "${STUB_APP_FALLBACK:-0}" = 1 ]; then
  trap 'echo "tablemax: window \"main\" did not answer its close request within 2s, closed by the fallback" >&2; exit 0' TERM
fi
if [ "${STUB_APP_CRASH_REPORT:-0}" = 1 ]; then
  mkdir -p "$HOME/Library/Logs/DiagnosticReports"
  : >"$HOME/Library/Logs/DiagnosticReports/tablemax-2026-12-09-120000.ips"
fi
while :; do sleep 0.1; done
EOF
stub osascript <<'EOF'
#!/bin/sh
s="$2"
case "$s" in
  *AXStaticText*) echo "CoreServicesUIAgent: “TableMax” Not Opened / CoreServicesUIAgent: Apple could not verify “TableMax” is free of malware. / " ;;
  *"click menu item"*)
    pid="$(cat "$STUB_STATE/app.pid")"
    (sleep "${STUB_MENU_QUIT_DELAY:-0.2}"; kill "$pid") </dev/null >/dev/null 2>&1 & ;;
  *"to quit"*) kill "$(cat "$STUB_STATE/app.pid")" ;;
  *"count windows"*) echo "1|TableMax|1400x900" ;;
  *) exit 1 ;;
esac
EOF
# lsof -a -p <pid> -d 1,2 -Fn: where the process's stdout and stderr go (/proc on Linux).
stub lsof <<'EOF'
#!/bin/sh
while [ $# -gt 0 ]; do [ "$1" = -p ] && pid="$2"; shift; done
o="$(readlink "/proc/$pid/fd/1")" e="$(readlink "/proc/$pid/fd/2")"
[ "${STUB_LSOF_DEVNULL:-0}" = 1 ] && o=/dev/null e=/dev/null
printf 'p%s\nf1\nn%s\nf2\nn%s\n' "$pid" "$o" "$e"
EOF
stub screencapture <<'EOF'
#!/bin/sh
[ "${STUB_SCREENCAPTURE_FAIL:-0}" = 1 ] && { echo "could not create image from display" >&2; exit 1; }
for a; do f="$a"; done
printf '\211PNG\r\n' >"$f"
EOF
stub sips <<'EOF'
#!/bin/sh
for a; do f="$a"; done
printf '%s\n  pixelWidth: 1920\n  pixelHeight: 1080\n' "$f"
EOF

# The DMG as hdiutil would mount it: the app (an Info.plist of "key=value" lines and a fake
# universal executable: Mach-O fat magic bytes) and the Applications link.
dmgroot() { # $1 = dir, $2 = version
  mkdir -p "$1/TableMax.app/Contents/MacOS" "$1/TableMax.app/Contents/Resources"
  printf 'CFBundleShortVersionString=%s\nCFBundleIdentifier=io.github.cemoche.tablemax\nLSMinimumSystemVersion=13.3\nCFBundleExecutable=tablemax\n' \
    "$2" >"$1/TableMax.app/Contents/Info.plist"
  printf '\312\376\272\276fake universal executable\n' >"$1/TableMax.app/Contents/MacOS/tablemax"
  chmod +x "$1/TableMax.app/Contents/MacOS/tablemax"
  : >"$1/TableMax.app/Contents/Resources/icon.icns"
  ln -s /Applications "$1/Applications"
}
dmgroot "$M/root" 1.2.3
printf 'not really a disk image\n' >"$M/TableMax_1.2.3_universal.dmg"
: >"$M/empty.dmg"

# mac [VAR=value...] -- <script args...>: runs the script with the stubs and a fresh HOME.
mac() {
  local envs=() run
  run="$(mktemp -d "$M/run.XXXXXX")"
  local path="$M/bin:$M/vtool:$PATH" root="$M/root"
  while [[ "$1" != -- ]]; do
    case "$1" in
      NO_VTOOL=1) path="$M/bin:$PATH" ;; # vtool is missing (older Xcode command line tools)
      ROOT=*) root="${1#ROOT=}" ;;       # another DMG content
      *) envs+=("$1") ;;
    esac
    shift
  done
  shift
  rm -rf "$M/state"; mkdir -p "$M/state" "$run/home" "$run/tmp"
  env PATH="$path" HOME="$run/home" RUNNER_TEMP="$run/tmp" STUB_STATE="$M/state" \
    STUB_DMG_ROOT="$root" ${envs[@]+"${envs[@]}"} bash "$MAC" "$@"
}
# mac_expect <description> <expected exit code> <expected output substring> [VAR=value...] -- <args...>
mac_expect() { local d="$1" c="$2" n="$3"; shift 3; expect "$d" "$c" "$n" mac "$@"; }
DMG="$M/TableMax_1.2.3_universal.dmg"

expect "macOS smoke: no argument prints usage" 2 "Usage:" mac --
expect "macOS smoke: a version that is not x.y.z prints usage" 2 "Usage:" mac -- "$DMG" v1.2
expect "macOS smoke: seconds that are not a number print usage" 2 "Usage:" mac -- "$DMG" 1.2.3 soon
expect "macOS smoke: zero seconds print usage" 2 "Usage:" mac -- "$DMG" 1.2.3 0
mac_expect "macOS smoke: refuses to run anywhere but macOS" 1 "FAIL this smoke test runs on macOS only" \
  STUB_UNAME_S=Linux -- "$DMG" 1.2.3
mac_expect "macOS smoke: a missing DMG fails" 1 "FAIL no such DMG" -- "$M/nope.dmg" 1.2.3
mac_expect "macOS smoke: a DMG that does not attach fails (the fake DMG of smoke-macos)" 1 "FAIL hdiutil attach" \
  -- "$M/empty.dmg" 1.2.3

# The whole run, every check passing: static checks, Gatekeeper record, two launches.
out="$(mac -- "$DMG" 1.2.3 1 "$M/shots/arm64.png" 2>&1)"; rc=$?
missing=""
for needle in "ok   TableMax_1.2.3_universal.dmg attached read-only" \
  "ok   the DMG holds TableMax.app and the Applications link (-> /Applications), nothing else" \
  "ok   CFBundleShortVersionString 1.2.3" "ok   CFBundleIdentifier io.github.cemoche.tablemax" \
  "ok   LSMinimumSystemVersion 13.3" "ok   codesign --verify --deep --strict" "ok   signed ad hoc" \
  "ok   universal executable: arm64 x86_64" "ok   two different slices" \
  "ok   the arm64 slice needs macOS 13.3 or later (vtool)" "ok   the x86_64 slice needs macOS 13.3 or later (vtool)" \
  "ok   the arm64 slice links 3 libraries, all under /System/Library or /usr/lib" \
  "ok   the x86_64 slice has no LC_RPATH" "ok   no other Mach-O file in the bundle" \
  "info designated requirement: cdhash H\"0123456789abcdef0123456789abcdef01234567\"" "info spctl --assess --type execute, the quarantined copy" \
  "window shown" "page script started" "ok   still running 1s after its window showed" "ok   screenshot $M/shots/arm64.png (1920x1080)" \
  "after AppleScript quit" "ok   data written:" "ok   menu 'Quit TableMax'" \
  "before close_gate's 2s fallback" "ok   first launch: the app's stdout and stderr go to the files the panic check reads (lsof)" \
  "info macOS showed no window of the quarantined copy, and started no process of it" \
  "info dialog on screen: CoreServicesUIAgent: “TableMax” Not Opened" \
  "ok   the README's xattr -dr com.apple.quarantine removed the attribute" \
  "ok   no crash report" "ok   no Rust panic" "ok   no window closed by close_gate's fallback"; do
  [[ "$out" == *"$needle"* ]] || missing+=" [$needle]"
done
if [[ $rc -eq 0 && -z "$missing" && "$out" != *"FAIL"* && -s "$M/shots/arm64.png" ]]; then
  ok "macOS smoke: a good DMG passes every check, with a screenshot"
else
  fail "macOS smoke: a good DMG passes every check, with a screenshot (exit $rc, missing:$missing; output: $out)"
fi
if [[ -z "$(cat "$M/state/app.pid" 2>/dev/null | xargs -r ps -o pid= -p 2>/dev/null)" ]]; then
  ok "macOS smoke: no app process is left running"
else
  fail "macOS smoke: no app process is left running"
fi

# Each static check is a gate. A failed one stops the run before the app is started.
mac_expect "macOS smoke: a wrong version fails (the wrong-version step of smoke-macos)" 1 \
  "FAIL CFBundleShortVersionString is '1.2.3', expected '1.2.4'" -- "$DMG" 1.2.4 1
mac_expect "macOS smoke: after a failed check the app is not started, and it says so" 1 \
  "FAIL launch checks not run: 1 earlier check(s) failed" -- "$DMG" 1.2.4 1
mac_expect "macOS smoke: a broken signature fails" 1 "FAIL codesign --verify --deep --strict" \
  STUB_CODESIGN_VERIFY=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: a signature that is not ad hoc fails" 1 "FAIL not signed ad hoc" \
  STUB_CS_SIGNATURE=developer -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: another code signing identifier fails" 1 "FAIL code signing identifier is 'com.example.other'" \
  STUB_CS_IDENTIFIER=com.example.other -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: an arm64-only executable fails" 1 "FAIL lipo -archs says 'arm64', expected arm64 and x86_64" \
  STUB_LIPO_ARCHS=arm64 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: one slice twice fails" 1 "FAIL the arm64 and x86_64 slices are the same bytes" \
  STUB_SAME_SLICES=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: a slice for an older macOS fails" 1 "FAIL the x86_64 slice needs macOS 10.12 (vtool), expected 13.3" \
  STUB_MINOS_x86_64=10.12 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: a slice for a newer macOS fails" 1 "FAIL the arm64 slice needs macOS 14.0 (vtool), expected 13.3" \
  STUB_MINOS_arm64=14.0 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: without vtool the minimum macOS comes from otool -l" 0 \
  "ok   the x86_64 slice needs macOS 13.3 or later (otool)" NO_VTOOL=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: no minimum macOS from vtool or otool fails (never skipped)" 1 \
  "FAIL minimum macOS of the arm64 slice: neither vtool -show-build nor otool -l gave it" \
  NO_VTOOL=1 STUB_OTOOL_NO_MINOS=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: a homebrew library fails" 1 \
  "FAIL the arm64 slice links /opt/homebrew/opt/openssl@3/lib/libssl.3.dylib, outside /System/Library and /usr/lib" \
  STUB_OTOOL_EXTRA_LIB=/opt/homebrew/opt/openssl@3/lib/libssl.3.dylib -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: an @rpath library fails" 1 "FAIL the x86_64 slice links @rpath/libfoo.dylib, outside" \
  STUB_OTOOL_EXTRA_LIB=@rpath/libfoo.dylib -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: otool -L listing no library fails (the check would be blind)" 1 \
  "FAIL otool -L listed no library for the arm64 slice" STUB_OTOOL_NO_LIBS=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: an LC_RPATH to the build machine fails" 1 \
  "FAIL the arm64 slice has LC_RPATH /Users/runner/work/lib, outside /System/Library and /usr/lib" \
  STUB_RPATH=/Users/runner/work/lib -- "$DMG" 1.2.3 1

# What the DMG holds: the app and the Applications link, Finder's hidden files at most.
variant() { # $1 = name: a copy of the good DMG content to change
  rm -rf "$M/$1"; cp -a "$M/root" "$M/$1"; printf '%s' "$M/$1"
}
r="$(variant root-extra)"; : >"$r/README.txt"; : >"$r/.DS_Store"
mac_expect "macOS smoke: a file next to the app in the DMG fails (Finder's .DS_Store is fine)" 1 \
  "FAIL unexpected entries in the DMG: README.txt" ROOT="$r" -- "$DMG" 1.2.3 1
r="$(variant root-hidden)"; : >"$r/.payload"
mac_expect "macOS smoke: an unknown hidden file in the DMG fails" 1 "FAIL unexpected entries in the DMG: .payload" \
  ROOT="$r" -- "$DMG" 1.2.3 1
r="$(variant root-nolink)"; rm "$r/Applications"
mac_expect "macOS smoke: a DMG without the Applications link fails" 1 \
  "FAIL the DMG has no Applications link to /Applications" ROOT="$r" -- "$DMG" 1.2.3 1
r="$(variant root-badlink)"; rm "$r/Applications"; ln -s /tmp "$r/Applications"
mac_expect "macOS smoke: an Applications link elsewhere fails" 1 \
  "FAIL the DMG has no Applications link to /Applications" ROOT="$r" -- "$DMG" 1.2.3 1
r="$(variant root-noapp)"; rm -rf "$r/TableMax.app"
mac_expect "macOS smoke: a DMG without TableMax.app fails" 1 "FAIL the DMG holds no TableMax.app" \
  ROOT="$r" -- "$DMG" 1.2.3 1
r="$(variant root-dylib)"; mkdir -p "$r/TableMax.app/Contents/Frameworks"
printf '\317\372\355\376slice arm64\n' >"$r/TableMax.app/Contents/Frameworks/libssl.3.dylib"
mac_expect "macOS smoke: a library bundled in the app fails" 1 \
  "FAIL Mach-O files besides the executable: Contents/Frameworks/libssl.3.dylib" ROOT="$r" -- "$DMG" 1.2.3 1
r="$(variant root-script)"; printf '#!/bin/sh\n' >"$r/TableMax.app/Contents/MacOS/tablemax"
mac_expect "macOS smoke: an executable that is not Mach-O fails" 1 \
  "FAIL Contents/MacOS/tablemax is not a Mach-O file" ROOT="$r" -- "$DMG" 1.2.3 1
r="$(variant root-minos)"; sed -i 's/^LSMinimumSystemVersion=.*/LSMinimumSystemVersion=10.13/' "$r/TableMax.app/Contents/Info.plist"
mac_expect "macOS smoke: Info.plist for another minimum macOS fails" 1 \
  "FAIL LSMinimumSystemVersion is '10.13', expected 13.3" ROOT="$r" -- "$DMG" 1.2.3 1
r="$(variant root-id)"; sed -i 's/^CFBundleIdentifier=.*/CFBundleIdentifier=com.example.other/' "$r/TableMax.app/Contents/Info.plist"
mac_expect "macOS smoke: another bundle identifier fails" 1 \
  "FAIL CFBundleIdentifier is 'com.example.other', expected 'io.github.cemoche.tablemax'" ROOT="$r" -- "$DMG" 1.2.3 1
r="$(variant root-noexe)"; sed -i '/^CFBundleExecutable=/d' "$r/TableMax.app/Contents/Info.plist"
mac_expect "macOS smoke: an Info.plist without CFBundleExecutable fails" 1 \
  "FAIL CFBundleExecutable '' is not an executable file in Contents/MacOS" ROOT="$r" -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: the README's quarantine removal is checked" 1 \
  "FAIL xattr -dr com.apple.quarantine (exit 0) left the attribute on" STUB_XATTR_KEEPS=1 -- "$DMG" 1.2.3 1

# Launch checks.
mac_expect "macOS smoke: an app that exits at once fails and shows its output" 1 \
  "dyld: Library not loaded" STUB_APP_EXIT=1 -- "$DMG" 1.2.3 1
out="$(mac STUB_APP_PANIC=1 STUB_APP_CRASH_REPORT=1 STUB_SCREENCAPTURE_FAIL=1 -- "$DMG" 1.2.3 1 "$M/shots/x.png" 2>&1)"; rc=$?
if [[ $rc -eq 1 && "$out" == *"FAIL crash report of the app: "*"tablemax-2026-12-09-120000.ips"* \
   && "$out" == *"FAIL Rust panic in the app's output: "*"panicked at src/lib.rs:1:1:"* \
   && "$out" == *"FAIL screenshot: screencapture exited with 1"* ]]; then
  ok "macOS smoke: a crash report, a panic in the output and a failed screenshot each fail"
else
  fail "macOS smoke: a crash report, a panic in the output and a failed screenshot each fail (exit $rc, output: $out)"
fi
mac_expect "macOS smoke: output that does not reach the files the panic check reads fails" 1 \
  "FAIL first launch: the app's stdout and stderr are '/dev/null' and '/dev/null' (lsof)" STUB_LSOF_DEVNULL=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: a window closed by close_gate's fallback fails" 1 \
  "FAIL close_gate's fallback closed a window: tablemax: window \"main\" did not answer its close request within 2s, closed by the fallback" \
  STUB_APP_FALLBACK=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: a menu Quit that waits for close_gate's fallback fails" 1 \
  "at or past close_gate's 2s fallback" STUB_MENU_QUIT_DELAY=2.3 STUB_APP_SILENT=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: a slow menu Quit whose page answered passes, with a warning" 0 \
  "info warning: the app ended 2s or more after the menu click although its page answered" \
  STUB_MENU_QUIT_DELAY=2.3 -- "$DMG" 1.2.3 1

mac_expect "macOS smoke: a page script that never starts is waited for, bounded, and said" 0 \
  "info first launch: page script did not start within 1s of open" \
  STUB_APP_NO_SCRIPT=1 TABLEMAX_SMOKE_READY_TIMEOUT=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: a retry after the fallback passes, and says so" 0 \
  "info first launch: closed by close_gate's fallback on the first attempt" STUB_APP_FALLBACK_ONCE=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: a fallback on the retry too fails" 1 \
  "FAIL first launch: closed by close_gate's fallback again on the retry" STUB_APP_FALLBACK=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: an entitlement in the signature fails" 1 \
  "FAIL the signature carries entitlements" STUB_ENTITLEMENTS=1 -- "$DMG" 1.2.3 1
mac_expect "macOS smoke: no entitlement passes" 0 \
  "ok   the signature carries no entitlement" -- "$DMG" 1.2.3 1

# release-macos-needed.sh: which pull requests build the macOS app.
NEEDED="$ROOT/scripts/release-macos-needed.sh"
needed() { printf '%s' "$1" | bash "$NEEDED"; }
expect "macOS needed: only scripts/release-notes.sh -> false" 0 "false" needed $'scripts/release-notes.sh\n'
expect "macOS needed: src-tauri/Cargo.toml -> true" 0 "true" needed $'src/App.tsx\nsrc-tauri/Cargo.toml\n'
expect "macOS needed: src-tauri/icons/x.png -> true" 0 "true" needed $'src-tauri/icons/x.png\n'
expect "macOS needed: vite.config.ts -> false" 0 "false" needed $'vite.config.ts\n'
expect "macOS needed: scripts/release-updater.sh (build-macos makes the update archive) -> true" 0 "true" \
  needed $'scripts/release-updater.sh\n'
expect "macOS needed: an empty list -> false" 0 "false" needed ''
expect "macOS needed: a look-alike path -> false" 0 "false" needed $'docs/src-tauri/Cargo.toml\nsrc-tauri/src/lib.rs\n'

# Version comparison (minimum macOS): dotted numbers, missing parts are 0.
veq() { (source "$MAC" && version_eq "$1" "$2"); }
for pair in "13.3 13.3" "13.3 13.3.0" "13.3.0 13.3" "13 13.0.0" "13.03 13.3"; do
  if veq $pair; then ok "macOS smoke: version_eq $pair"; else fail "macOS smoke: version_eq $pair"; fi
done
for pair in "13.3 13.30" "13.3 14.3" "11.0 13.3" "13.3 13.3.1" "13.3 13.3-beta" "13.3 13." "x 13.3"; do
  if veq $pair; then fail "macOS smoke: not version_eq $pair"; else ok "macOS smoke: not version_eq $pair"; fi
done

# The script's expectations are the shipped configuration's.
if grep -q 'closed by the fallback' "$ROOT/src-tauri/src/close_gate.rs"; then
  ok "release-smoke-macos.sh looks for a line close_gate.rs still prints ('closed by the fallback')"
else
  fail "release-smoke-macos.sh looks for a line close_gate.rs still prints ('closed by the fallback')"
fi
# release-smoke-windows.ps1 decides from the app's stderr lines (#607), with the patterns and
# decisions of release-smoke-windows-verdict.ps1: each pattern is in a line close_gate.rs's unit
# tests pin (written there with escaped quotes).
WIN="$ROOT/scripts/release-smoke-windows.ps1"
VERDICT="$ROOT/scripts/release-smoke-windows-verdict.ps1"
for var in ReadyLine AnsweredLine FallbackLine; do
  pattern="$(sed -n "s/^\\\$$var = '\\(.*\\)'\$/\\1/p" "$VERDICT")"
  escaped="${pattern//\"/\\\"}"
  if [[ -n "$pattern" ]] && grep -qF -- "$escaped" "$ROOT/src-tauri/src/close_gate.rs"; then
    ok "release-smoke-windows-verdict.ps1 \$$var ('$pattern') is a line close_gate.rs prints"
  else
    fail "release-smoke-windows-verdict.ps1 \$$var ('$pattern') is a line close_gate.rs prints"
  fi
done
if grep -qF -- 'Start-Process -FilePath $Exe -PassThru -RedirectStandardError $err' "$WIN" \
  && grep -qF -- ". (Join-Path \$PSScriptRoot 'release-smoke-windows-verdict.ps1')" "$WIN"; then
  ok "release-smoke-windows.ps1 starts the app with its stderr in a file and decides with the verdict functions"
else
  fail "release-smoke-windows.ps1 starts the app with its stderr in a file and decides with the verdict functions"
fi
# The verdict functions on fixture logs (scripts/test-release-smoke-windows.ps1). pwsh ships on
# GitHub's Ubuntu runners: in CI a missing pwsh is a failure, never a silent skip.
if command -v pwsh >/dev/null 2>&1; then
  if out="$(pwsh -NoProfile -File "$ROOT/scripts/test-release-smoke-windows.ps1" 2>&1)"; then
    ok "release-smoke-windows verdicts on fixture logs (pwsh): $(grep -c '^ok   - ' <<<"$out") checks"
  else
    fail "release-smoke-windows verdicts on fixture logs (pwsh)"
    printf '%s\n' "$out" | sed 's/^/       /'
  fi
elif [[ "${GITHUB_ACTIONS:-}" == true ]]; then
  fail "pwsh is missing on this CI runner: the release-smoke-windows verdict tests cannot run"
else
  echo "SKIP - release-smoke-windows verdicts on fixture logs: pwsh is not installed here (CI runs them)"
fi
# The app builds its windows hidden and shows them when the page script starts, or after its
# fallback (#804): both smoke tests know that fallback, print its line, and wait for a window
# longer than it.
show_fallback="$(sed -n 's/^pub const SHOW_FALLBACK: Duration = Duration::from_secs(\([0-9]*\));/\1/p' "$ROOT/src-tauri/src/window_show.rs")"
win_show="$(sed -n 's/^\$ShowFallback = \([0-9]*\)$/\1/p' "$WIN")"
win_wait="$(sed -n 's/^\$WindowTimeout = \([0-9]*\)$/\1/p' "$WIN")"
mac_wait="$(sed -n 's/^WINDOW_TIMEOUT=\([0-9]*\)$/\1/p' "$MAC")"
mac_show="$(sed -n 's/^SHOW_FALLBACK=\([0-9]*\) .*/\1/p' "$MAC")"
if [[ -n "$show_fallback" && "$win_show" == "$show_fallback" && "$mac_show" == "$show_fallback" \
   && -n "$win_wait" && -n "$mac_wait" && win_wait -gt show_fallback && mac_wait -gt show_fallback ]]; then
  ok "smoke tests: SHOW_FALLBACK is the app's ${show_fallback}s and they wait longer for a window (Windows ${win_wait}s, macOS ${mac_wait}s)"
else
  fail "smoke tests: SHOW_FALLBACK '$show_fallback' (Windows '$win_show', macOS '$mac_show') below the window waits (Windows '$win_wait', macOS '$mac_wait')"
fi
if grep -qF 'window shown by the fallback' "$ROOT/src-tauri/src/window_show.rs" \
  && grep -qF "\$ShownByFallbackLine = 'window shown by the fallback'" "$WIN" \
  && grep -qF "grep -q 'window shown by the fallback'" "$MAC"; then
  ok "smoke tests look for the show-fallback line window_show.rs prints ('window shown by the fallback')"
else
  fail "smoke tests look for the show-fallback line window_show.rs prints ('window shown by the fallback')"
fi
conf="$ROOT/src-tauri/tauri.macos.conf.json"
const() { sed -n -e "s/^$1=\"\([^\"]*\)\".*/\1/p" -e "s/^$1=\([^\" ][^ ]*\).*/\1/p" "$MAC"; }
if [[ "$(jq -c '.bundle.targets' "$conf")" == '["app","dmg"]' && "$(jq -r '.bundle.macOS.signingIdentity' "$conf")" == - \
   && "$(jq -r '.bundle.macOS.minimumSystemVersion' "$conf")" == 13.3 ]]; then
  ok "tauri.macos.conf.json: app + dmg, ad hoc signature, macOS 13.3"
else
  fail "tauri.macos.conf.json: app + dmg, ad hoc signature, macOS 13.3 (bundle: $(jq -c .bundle "$conf"))"
fi
for pair in "MIN_MACOS:$(jq -r '.bundle.macOS.minimumSystemVersion' "$conf")" \
  "IDENTIFIER:$(jq -r .identifier "$ROOT/src-tauri/tauri.conf.json")" \
  "PRODUCT:$(jq -r .productName "$ROOT/src-tauri/tauri.conf.json")" \
  "QUIT_ITEM:$(jq -r .labels.quit "$ROOT/src/lib/macos-menu.json")" \
  "CLOSE_FALLBACK:$(sed -n 's/^pub const CLOSE_FALLBACK: Duration = Duration::from_secs(\([0-9]*\));/\1/p' "$ROOT/src-tauri/src/close_gate.rs")"; do
  name="${pair%%:*}" want="${pair#*:}"
  if [[ -n "$want" && "$(const "$name")" == "$want" ]]; then ok "release-smoke-macos.sh $name is the shipped '$want'"; else
    fail "release-smoke-macos.sh $name is '$(const "$name")', the shipped value is '$want'"
  fi
done

# --- macOS publication (release.yml publish, README) ----------------------------------

# sign and publish run after the macOS smoke tests and download the DMG they tested.
publish_job="$(sed -n '/^  publish:$/,$p' "$ROOT/.github/workflows/release.yml")"
sign_job="$(sed -n '/^  sign:$/,/^  publish:$/p' "$ROOT/.github/workflows/release.yml")"
if [[ "$publish_job" == *"needs: [smoke, smoke-windows, smoke-macos, sign]"* && "$publish_job" == *"name: tablemax-macos"* \
   && "$sign_job" == *"needs: [smoke, smoke-windows, smoke-macos]"* && "$sign_job" == *"name: tablemax-macos"* \
   && "$publish_job" == *'dmg="packages/TableMax_${version}_universal.dmg"'* ]]; then
  ok "release.yml: sign and publish need smoke-macos, download tablemax-macos; publish checks the DMG"
else
  fail "release.yml: sign and publish need smoke-macos, download tablemax-macos; publish checks the DMG"
fi
build_macos_job="$(sed -n '/^  build-macos:$/,/^  smoke-macos:$/p' "$ROOT/.github/workflows/release.yml")"
if [[ "$build_macos_job" == *'bash scripts/release-files.sh --platform macos --version "$version" packages'* ]]; then
  ok "release.yml: build-macos checks its artifact with release-files.sh --platform macos"
else
  fail "release.yml: build-macos checks its artifact with release-files.sh --platform macos"
fi
# The quarantine shortcut appears once in the README, as a fallback with its warning.
xattr_warning="Only for a DMG you downloaded from the Releases page and checked against SHA256SUMS: this skips Apple's malware check for TableMax only. Prefer Open Anyway."
readme_flat="$(tr -s ' \n' '  ' <"$ROOT/README.md")"
if [[ "$(grep -c 'xattr' "$ROOT/README.md")" == 1 && "$readme_flat" == *"$xattr_warning"* ]]; then
  ok "README: xattr appears once, with its warning"
else
  fail "README: xattr appears once, with its warning"
fi

# --- update feed (scripts/release-updater.sh) -----------------------------------------
# Keys made here with minisign (the format of the Tauri signer: its .sig is the base64 of a
# minisign signature, its public key the base64 of a minisign public key file), in $TMP:
# never committed. The Tauri signer itself is stubbed; the sign-dry-run job of release.yml
# runs the real one (scripts/release-signer.sh) with a throwaway key.

UPD="$ROOT/scripts/release-updater.sh"
F="$TMP/feed"
mkdir -p "$F/bin" "$F/keys" "$F/rel"
# job_text <job id>: the lines of one job of release.yml, up to the next job.
job_text() {
  awk -v job="  $1:" '$0 == job { f = 1; print; next } f && /^  [a-z][a-z0-9-]*:$/ { f = 0 } f' \
    "$ROOT/.github/workflows/release.yml"
}

# app-tarball: TableMax.app/ at the root of the archive, links kept as links.
mkdir -p "$F/app/TableMax.app/Contents/MacOS" "$F/app/TableMax.app/Contents/Frameworks"
printf 'binary\n' >"$F/app/TableMax.app/Contents/MacOS/tablemax"
printf 'plist\n' >"$F/app/TableMax.app/Contents/Info.plist"
ln -s ../MacOS/tablemax "$F/app/TableMax.app/Contents/Frameworks/link"
mkdir -p "$F/app/NotAnApp"
if out="$(bash "$UPD" app-tarball "$F/app/TableMax.app/" "$F/app.tar.gz" 2>&1)"; then
  entries="$(tar -tzf "$F/app.tar.gz")"
  mkdir -p "$F/untar" && tar -xzf "$F/app.tar.gz" -C "$F/untar"
  if [[ -n "$entries" ]] && ! grep -qv '^TableMax\.app/' <<<"$entries" \
     && grep -qx 'TableMax.app/Contents/MacOS/tablemax' <<<"$entries" \
     && [[ -L "$F/untar/TableMax.app/Contents/Frameworks/link" ]] \
     && [[ "$(cat "$F/untar/TableMax.app/Contents/Frameworks/link")" == binary ]]; then
    ok "app_tarball_has_app_at_root"
  else
    fail "app_tarball_has_app_at_root (entries: $entries)"
  fi
else
  fail "app_tarball_has_app_at_root (exit $?, output: $out)"
fi
expect "app-tarball refuses a directory that is not an app bundle" 1 "is not an app bundle" \
  bash "$UPD" app-tarball "$F/app/NotAnApp" "$F/x.tar.gz"
expect "app-tarball refuses a missing app" 1 "no such app bundle" \
  bash "$UPD" app-tarball "$F/app/Missing.app" "$F/x.tar.gz"

# sign: the key comes from the environment only, and its absence is explained.
cat >"$F/bin/tauri" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@" >>"$PNPM_ARGS_LOG"
if [[ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ]]; then echo "(key in the environment)" >>"$PNPM_ARGS_LOG"; fi
if [[ "${STUB_SIGNER_FAILS:-}" == 1 ]]; then echo "stub signer: failed to decode secret key"; exit 1; fi
last="${*: -1}"
printf 'c2lnbmF0dXJl' >"$last.sig"
EOF
chmod +x "$F/bin/tauri"
export RELEASE_UPDATER_TAURI="$F/bin/tauri"
printf 'appimage\n' >"$F/rel/TableMax_1.2.3_amd64.AppImage"
printf 'deb\n' >"$F/rel/TableMax_1.2.3_amd64.deb"
printf 'installer\n' >"$F/rel/TableMax_1.2.3_x64-setup.exe"
printf 'app archive\n' >"$F/rel/TableMax_1.2.3_universal.app.tar.gz"
fake_key="fake-updater-key-value-for-tests"
export PNPM_ARGS_LOG="$F/pnpm-args.log"
mkdir -p "$F/sign" && cp "$F/rel/TableMax_1.2.3_amd64.deb" "$F/sign/"
: >"$PNPM_ARGS_LOG"
expect "sign_refuses_without_key" 1 "the updater signing key is a secret of the GitHub environment 'release'" \
  env -u TAURI_SIGNING_PRIVATE_KEY -u TAURI_SIGNING_PRIVATE_KEY_PASSWORD PATH="$F/bin:$PATH" \
  bash "$UPD" sign 1.2.3 "$F/sign/TableMax_1.2.3_amd64.deb"
out="$(env -u TAURI_SIGNING_PRIVATE_KEY_PASSWORD TAURI_SIGNING_PRIVATE_KEY="$fake_key" PATH="$F/bin:$PATH" \
  bash "$UPD" sign 1.2.3 "$F/sign/TableMax_1.2.3_amd64.deb" 2>&1)"; rc=$?
if [[ $rc -eq 1 && "$out" == *"TAURI_SIGNING_PRIVATE_KEY_PASSWORD is not set"* && "$out" != *"$fake_key"* \
   && ! -s "$PNPM_ARGS_LOG" ]]; then
  ok "sign refuses a key without its password variable, and prints neither"
else
  fail "sign refuses a key without its password variable, and prints neither (exit $rc, output: $out)"
fi
out="$(cd "$F" && TAURI_SIGNING_PRIVATE_KEY="$fake_key" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" PATH="$F/bin:$PATH" \
  bash "$UPD" sign 1.2.3 sign/TableMax_1.2.3_amd64.deb 2>&1)"; rc=$?
args="$(cat "$PNPM_ARGS_LOG")"
want="signer"$'\n'"sign"$'\n'"--app-version"$'\n'"1.2.3"$'\n'"$F/sign/TableMax_1.2.3_amd64.deb"$'\n'"(key in the environment)"
if [[ $rc -eq 0 && "$out" == "signed sign/TableMax_1.2.3_amd64.deb" && "$args" == "$want" \
   && -s "$F/sign/TableMax_1.2.3_amd64.deb.sig" ]]; then
  ok "sign runs the Tauri signer bound to the version, on the absolute path, the key in the environment only"
else
  fail "sign runs the Tauri signer bound to the version, on the absolute path, the key in the environment only (exit $rc, output: $out, args: $args)"
fi
out="$(STUB_SIGNER_FAILS=1 TAURI_SIGNING_PRIVATE_KEY="$fake_key" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" PATH="$F/bin:$PATH" \
  bash "$UPD" sign 1.2.3 "$F/sign/TableMax_1.2.3_amd64.deb" 2>&1)"; rc=$?
if [[ $rc -eq 1 && "$out" == *"the Tauri signer failed on $F/sign/TableMax_1.2.3_amd64.deb (exit 1;"* \
   && "$out" != *"stub signer"* && "$out" != *"$fake_key"* && ! -e "$F/sign/TableMax_1.2.3_amd64.deb.sig" ]]; then
  ok "sign fails with a fixed message and the exit code, not the signer's output, without a stale signature"
else
  fail "sign fails with a fixed message and the exit code, not the signer's output, without a stale signature (exit $rc, output: $out)"
fi
expect "sign refuses a missing Tauri CLI" 1 "no Tauri CLI at $F/bin/none" env RELEASE_UPDATER_TAURI="$F/bin/none" \
  TAURI_SIGNING_PRIVATE_KEY="$fake_key" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" bash "$UPD" sign 1.2.3 "$F/sign/TableMax_1.2.3_amd64.deb"
expect "sign refuses a missing file" 1 "no such file" env TAURI_SIGNING_PRIVATE_KEY="$fake_key" \
  TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" PATH="$F/bin:$PATH" bash "$UPD" sign 1.2.3 "$F/sign/nope.deb"
unset PNPM_ARGS_LOG RELEASE_UPDATER_TAURI

if ! command -v minisign >/dev/null; then
  fail "minisign is needed by the update feed tests (apt-get install minisign)"
else
  minisign -G -W -p "$F/keys/a.pub" -s "$F/keys/a.key" >/dev/null
  minisign -G -W -p "$F/keys/b.pub" -s "$F/keys/b.key" >/dev/null
  PUB_A="$(base64 -w0 "$F/keys/a.pub")"
  PUB_B="$(base64 -w0 "$F/keys/b.pub")"
  # msign <key> <file> <version>: <file>.sig as the Tauri signer writes it.
  msign() {
    local comment
    printf -v comment 'timestamp:1765000000\tfile:%s\tversion:%s' "${2##*/}" "$3"
    minisign -S -s "$1" -m "$2" -x "$2.minisig" -t "$comment" >/dev/null
    base64 -w0 "$2.minisig" >"$2.sig"
    rm -f "$2.minisig"
  }
  files=("$F/rel/TableMax_1.2.3_amd64.AppImage" "$F/rel/TableMax_1.2.3_amd64.deb"
         "$F/rel/TableMax_1.2.3_x64-setup.exe" "$F/rel/TableMax_1.2.3_universal.app.tar.gz")
  for f in "${files[@]}"; do msign "$F/keys/a.key" "$f" 1.2.3; done

  out="$(bash "$UPD" verify "$PUB_A" 1.2.3 "${files[@]}" 2>&1)"; rc=$?
  if [[ $rc -eq 0 && "$(grep -c '^ok   TableMax_1.2.3_.*: signature verified, version 1.2.3$' <<<"$out")" == 4 ]]; then
    ok "verify_accepts_matching_key"
  else
    fail "verify_accepts_matching_key (exit $rc, output: $out)"
  fi
  expect "verify_rejects_foreign_key" 1 \
    "FAIL TableMax_1.2.3_amd64.AppImage: the signature does not match this file and this public key" \
    bash "$UPD" verify "$PUB_B" 1.2.3 "${files[@]}"
  mkdir -p "$F/tampered" && cp "$F/rel/"* "$F/tampered/"
  printf 'x' >>"$F/tampered/TableMax_1.2.3_amd64.deb"
  out="$(bash "$UPD" verify "$PUB_A" 1.2.3 "$F/tampered/TableMax_1.2.3_amd64.AppImage" "$F/tampered/TableMax_1.2.3_amd64.deb" 2>&1)"; rc=$?
  if [[ $rc -eq 1 && "$out" == *"ok   TableMax_1.2.3_amd64.AppImage"* \
     && "$out" == *"FAIL TableMax_1.2.3_amd64.deb: the signature does not match this file and this public key"* ]]; then
    ok "verify_rejects_tampered_file"
  else
    fail "verify_rejects_tampered_file (exit $rc, output: $out)"
  fi
  mkdir -p "$F/oldver" && cp "$F/rel/TableMax_1.2.3_amd64.deb" "$F/oldver/"
  msign "$F/keys/a.key" "$F/oldver/TableMax_1.2.3_amd64.deb" 1.2.2
  expect "verify refuses a file signed for another version" 1 "FAIL TableMax_1.2.3_amd64.deb: signed for another version" \
    bash "$UPD" verify "$PUB_A" 1.2.3 "$F/oldver/TableMax_1.2.3_amd64.deb"
  mkdir -p "$F/nosig" && cp "$F/rel/TableMax_1.2.3_amd64.deb" "$F/nosig/"
  expect "verify refuses a file without its .sig" 1 "FAIL TableMax_1.2.3_amd64.deb: no TableMax_1.2.3_amd64.deb.sig" \
    bash "$UPD" verify "$PUB_A" 1.2.3 "$F/nosig/TableMax_1.2.3_amd64.deb"
  mkdir -p "$F/badsig" && cp "$F/rel/TableMax_1.2.3_amd64.deb" "$F/badsig/"
  printf 'not base64!\n' >"$F/badsig/TableMax_1.2.3_amd64.deb.sig"
  expect "verify refuses a .sig that is not base64" 1 "is not one line of base64" \
    bash "$UPD" verify "$PUB_A" 1.2.3 "$F/badsig/TableMax_1.2.3_amd64.deb"
  expect "verify refuses a public key that is not a minisign one" 1 "is not the base64 of a minisign public key" \
    bash "$UPD" verify "$(printf 'hello\n' | base64 -w0)" 1.2.3 "${files[@]}"
  expect "verify refuses an empty public key" 1 "is not the base64 of a minisign public key" \
    bash "$UPD" verify "" 1.2.3 "${files[@]}"
  # The committed key parses, and a file signed by another key fails against it.
  committed="$(jq -r .plugins.updater.pubkey "$ROOT/src-tauri/tauri.conf.json")"
  expect "verify reads the committed public key, and refuses a file it did not sign" 1 \
    "FAIL TableMax_1.2.3_amd64.deb: the signature does not match this file and this public key" \
    bash "$UPD" verify "$committed" 1.2.3 "$F/rel/TableMax_1.2.3_amd64.deb"

  # manifest: five platform keys, signatures copied from the .sig files, notes as text.
  printf '## What'"'"'s new\n\n- "quoted" text, $(touch pwned) and a \\ backslash\n' >"$F/notes.md"
  base="https://github.com/Cemoche/tablemax/releases/download/v1.2.3"
  if (cd "$F" && bash "$UPD" manifest 1.2.3 "$F/notes.md" "$base/" "$F/rel" >"$F/latest.json" 2>"$F/manifest.err"); then
    if jq -e --rawfile notes "$F/notes.md" --arg base "$base" \
         --rawfile s0 "$F/rel/TableMax_1.2.3_amd64.AppImage.sig" --rawfile s1 "$F/rel/TableMax_1.2.3_amd64.deb.sig" \
         --rawfile s2 "$F/rel/TableMax_1.2.3_x64-setup.exe.sig" --rawfile s3 "$F/rel/TableMax_1.2.3_universal.app.tar.gz.sig" '
         (keys == ["notes", "platforms", "pub_date", "version"])
         and .version == "1.2.3" and .notes == $notes
         and (.pub_date | test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$"))
         and (.platforms | keys) == ["darwin-aarch64", "darwin-x86_64", "linux-x86_64-appimage", "linux-x86_64-deb", "windows-x86_64-nsis"]
         and .platforms["linux-x86_64-appimage"] == {url: ($base + "/TableMax_1.2.3_amd64.AppImage"), signature: $s0}
         and .platforms["linux-x86_64-deb"] == {url: ($base + "/TableMax_1.2.3_amd64.deb"), signature: $s1}
         and .platforms["windows-x86_64-nsis"] == {url: ($base + "/TableMax_1.2.3_x64-setup.exe"), signature: $s2}
         and .platforms["darwin-aarch64"] == {url: ($base + "/TableMax_1.2.3_universal.app.tar.gz"), signature: $s3}
         and .platforms["darwin-x86_64"] == .platforms["darwin-aarch64"]' "$F/latest.json" >/dev/null \
       && [[ ! -e "$F/pwned" ]]; then
      ok "manifest_lists_five_platform_keys"
    else
      fail "manifest_lists_five_platform_keys (got: $(cat "$F/latest.json"))"
    fi
  else
    fail "manifest_lists_five_platform_keys (error: $(cat "$F/manifest.err"))"
  fi
  mkdir -p "$F/nosig-rel" && cp "$F/rel/"* "$F/nosig-rel/" && rm "$F/nosig-rel/TableMax_1.2.3_x64-setup.exe.sig"
  expect "manifest_refuses_missing_signature" 1 "has no signature TableMax_1.2.3_x64-setup.exe.sig" \
    bash "$UPD" manifest 1.2.3 "$F/notes.md" "$base" "$F/nosig-rel"
  mkdir -p "$F/nofile-rel" && cp "$F/rel/"* "$F/nofile-rel/" && rm "$F/nofile-rel/TableMax_1.2.3_universal.app.tar.gz"
  expect "manifest refuses a missing update file" 1 "has no TableMax_1.2.3_universal.app.tar.gz" \
    bash "$UPD" manifest 1.2.3 "$F/notes.md" "$base" "$F/nofile-rel"
  expect "manifest refuses files of another version" 1 "has no TableMax_1.2.4_amd64.AppImage" \
    bash "$UPD" manifest 1.2.4 "$F/notes.md" "$base" "$F/rel"
  cp -r "$F/rel" "$F/badsig-rel" && printf 'not base64!\n' >"$F/badsig-rel/TableMax_1.2.3_amd64.deb.sig"
  expect "manifest refuses a .sig that is not base64" 1 "TableMax_1.2.3_amd64.deb.sig is not one line of base64" \
    bash "$UPD" manifest 1.2.3 "$F/notes.md" "$base" "$F/badsig-rel"
  expect "manifest refuses a base URL that is not http(s)" 1 "is not an http(s) URL" \
    bash "$UPD" manifest 1.2.3 "$F/notes.md" "file:///tmp" "$F/rel"
  expect "manifest refuses a missing notes file" 1 "no such notes file" \
    bash "$UPD" manifest 1.2.3 "$F/nope.md" "$base" "$F/rel"
fi

# The configuration: the owner's public key, one HTTPS endpoint, no updater artifacts from the
# bundler (the sign job signs), the plugin not yet registered in the app (Task 12).
conf="$ROOT/src-tauri/tauri.conf.json"
pub_text="$(jq -r .plugins.updater.pubkey "$conf" | base64 -d 2>/dev/null)"
if [[ "$pub_text" == "untrusted comment: minisign public key: F6376630A4DEF643"$'\n'RW* ]]; then
  ok "plugins.updater.pubkey is the owner's minisign public key (F6376630A4DEF643)"
else
  fail "plugins.updater.pubkey is the owner's minisign public key (F6376630A4DEF643)"
fi
if jq -e '.plugins.updater.endpoints == ["https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json"]
          and .plugins.updater.windows == {installMode: "passive"}
          and .plugins.updater.requireSignedVersion == true
          and ((.plugins.updater | keys) == ["endpoints", "pubkey", "requireSignedVersion", "windows"])' "$conf" >/dev/null; then
  ok "plugins.updater: one HTTPS endpoint (latest.json of the release update-feed), signed version required (sign --app-version), no other option"
else
  fail "plugins.updater: one HTTPS endpoint (latest.json of the release update-feed), signed version required (sign --app-version), no other option"
fi
if ! grep -l 'createUpdaterArtifacts\|dangerous' "$ROOT"/src-tauri/tauri*.conf.json >/dev/null 2>&1; then
  ok "no committed Tauri configuration sets createUpdaterArtifacts or a dangerous* option"
else
  fail "no committed Tauri configuration sets createUpdaterArtifacts or a dangerous* option"
fi

# The signing key reaches one job only: sign, on a tag, in the environment `release`.
WF="$ROOT/.github/workflows/release.yml"
# The code of each job, without comment lines (a comment saying "no pnpm" is not a pnpm step).
job_code() { job_text "$1" | grep -v '^[[:space:]]*#'; }
sign_only="$(job_code sign)"
publish_only="$(job_code publish)"
sign_dry="$(job_code sign-dry-run)"
dry_run="$(job_code publish-dry-run)"
all_secrets="$(grep -c 'secrets\.' "$WF")"
if [[ "$sign_only" == *"environment: release"* && "$sign_only" == *"secrets.TAURI_SIGNING_PRIVATE_KEY }}"* \
   && "$sign_only" == *"secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD }}"* \
   && "$(grep -c 'secrets\.' <<<"$sign_only")" == "$all_secrets" \
   && "$(grep -c '^ *environment:' "$WF")" == 1 \
   && "$sign_only" == *"if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')"* ]]; then
  ok "release.yml: only sign (tag push, environment release) reads a secret; no other job has an environment"
else
  fail "release.yml: only sign (tag push, environment release) reads a secret; no other job has an environment"
fi
# sign installs only the signer: no Node, no pnpm, no dependency, no apt package (root package
# scripts), no cache, no Rust toolchain, a read-only token not kept in .git/config, and hands
# on the signatures only. sign-dry-run installs the same.
shape_ok() { # $1 = job text
  [[ -n "$1" && "$1" != *"setup-node"* && "$1" != *"pnpm"* && "$1" != *"npm "* && "$1" != *"npx"* \
     && "$1" != *"node_modules"* && "$1" != *"cache"* && "$1" != *"rust-toolchain"* \
     && "$1" != *"cargo install"* && "$1" != *"contents: write"* \
     && "$1" == *"persist-credentials: false"* && "$1" =~ permissions:[[:space:]]+contents:\ read \
     && "$1" == *'bash scripts/release-signer.sh install "$RUNNER_TEMP/signer"'* \
     && "$1" != *"apt-get"* && "$1" != *"ci-apt-install"* && "$1" != *"minisign"* \
     && "$1" != *"release-updater.sh verify"* && "$1" == *'RELEASE_UPDATER_TAURI="$'* \
     && "$(grep -c 'actions/upload-artifact@' <<<"$1")" -ge 1 ]]
}
if shape_ok "$sign_only" && [[ "$(grep -c 'actions/upload-artifact@' <<<"$sign_only")" == 1 \
   && "$sign_only" == *"name: tablemax-update-signatures"* && "$sign_only" == *"path: signatures/"* \
   && "$sign_only" == *'mv packages/*.sig signatures/'* ]]; then
  ok "release.yml: sign installs only the pinned signer (no Node, pnpm, dependency, apt package, cache), read-only token, uploads the signatures only"
else
  fail "release.yml: sign installs only the pinned signer (no Node, pnpm, dependency, apt package, cache), read-only token, uploads the signatures only"
fi
if shape_ok "$sign_dry" && [[ "$sign_dry" != *"secrets."* && "$sign_dry" != *"environment:"* \
   && "$sign_dry" == *"signer generate --ci"* && "$sign_dry" == *"name: tablemax-update-signatures-dry-run"* \
   && "$sign_dry" == *"github.event_name != 'push'"* \
   && "$sign_dry" == *"needs.build-macos.result == 'skipped'"* \
   && "$sign_dry" != *"needs.smoke-macos.result == 'skipped'"* ]]; then
  ok "release.yml: sign-dry-run has sign's shape, a throwaway key, no secret or environment; stand-ins only when macOS was not built"
else
  fail "release.yml: sign-dry-run has sign's shape, a throwaway key, no secret or environment; stand-ins only when macOS was not built"
fi
# publish: no environment, no secret, no signer; it takes the four signatures of sign.
if [[ -n "$publish_only" && "$publish_only" != *"secrets."* && "$publish_only" != *"environment:"* \
   && "$publish_only" != *"release-updater.sh sign"* && "$publish_only" != *"release-signer.sh install"* \
   && "$publish_only" != *"pnpm"* && "$publish_only" != *"setup-node"* \
   && "$publish_only" == *"persist-credentials: false"* && "$publish_only" == *"contents: write"* \
   && "$publish_only" == *"name: tablemax-update-signatures"* && "$publish_only" == *"ci-apt-install.sh minisign"* \
   && "$publish_only" == *'release-signer.sh take "$version" signatures packages'* ]]; then
  ok "release.yml: publish has no environment, secret or signer, and takes the signatures of sign"
else
  fail "release.yml: publish has no environment, secret or signer, and takes the signatures of sign"
fi
if [[ -n "$dry_run" && "$dry_run" != *"secrets."* && "$dry_run" != *"environment:"* \
   && "$dry_run" != *"gh release"* && "$dry_run" != *"contents: write"* && "$dry_run" != *"pnpm"* \
   && "$dry_run" == *"needs: [smoke-macos, sign-dry-run]"* \
   && "$dry_run" == *"name: tablemax-update-signatures-dry-run"* \
   && "$dry_run" == *'release-signer.sh take "$version" signatures packages'* \
   && "$dry_run" == *"ci-apt-install.sh minisign"* && "$dry_run" == *'release-updater.sh verify "$PUBKEY"'* \
   && "$dry_run" == *'release-updater.sh verify "$committed"'* ]]; then
  ok "release.yml: publish-dry-run takes the dry-run signatures and checks them again, without secret, environment or publication"
else
  fail "release.yml: publish-dry-run takes the dry-run signatures and checks them again, without secret, environment or publication"
fi
# Every action of the workflow is pinned to a full commit SHA.
unpinned="$(grep -E '^\s*-?\s*uses:' "$WF" | grep -vE 'uses: [A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}( |$)' || true)"
if [[ -z "$unpinned" && "$(grep -cE '^\s*-?\s*uses:' "$WF")" -gt 0 ]]; then
  ok "release.yml: every uses: is pinned to a commit SHA"
else
  fail "release.yml: every uses: is pinned to a commit SHA ($unpinned)"
fi
# In sign: the key checked, then the signing, then the upload. In publish: the signatures
# verified against the committed key before the manifest, the manifest before
# the release, the release a draft until every file is up.
in_order() { # $1 = job text, then the steps in order
  local text="$1" step line prev=0; shift
  for step in "$@"; do
    line="$(grep -nF -- "$step" <<<"$text" | head -1 | cut -d: -f1)"
    if [[ -z "$line" || "$line" -le "$prev" ]]; then return 1; fi
    prev="$line"
  done
}
if in_order "$sign_only" 'The updater signing key is there' 'release-updater.sh sign' 'actions/upload-artifact@'; then
  ok "release.yml: sign checks the key is there, signs, then hands on the signatures"
else
  fail "release.yml: sign checks the key is there, signs, then hands on the signatures"
fi
# publish runs only when sign succeeded: it needs sign, and its condition has no status
# function that would let it run after a failed or skipped sign.
publish_if="$(grep -E '^    if:' <<<"$publish_only")"
needs_sign_re='^    needs: \[(.*, )?sign(, .*)?\]$'
if [[ "$(grep -E '^    needs:' <<<"$publish_only")" =~ $needs_sign_re && "$publish_if" == "    if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')" \
   && "$publish_if" != *"always()"* && "$publish_if" != *"cancelled()"* && "$publish_if" != *"failure()"* ]]; then
  ok "release.yml: publish needs sign, and its if: has no always() / !cancelled() / failure()"
else
  fail "release.yml: publish needs sign, and its if: has no always() / !cancelled() / failure() ($publish_if)"
fi
if in_order "$publish_only" 'release-check-absent.sh' 'release-signer.sh take' \
     'jq -r .plugins.updater.pubkey src-tauri/tauri.conf.json' 'release-updater.sh verify "$pubkey"' \
     'release-updater.sh manifest' 'gh release create' '--draft=false' \
   && grep -qE 'gh release create .* --draft \\$' <<<"$publish_only"; then
  ok "release.yml: publish verifies the signatures against the committed key, writes latest.json, then publishes a draft"
else
  fail "release.yml: publish verifies the signatures against the committed key, writes latest.json, then publishes a draft"
fi
# release-check-absent.sh: publish starts only when no release nor draft exists for the tag.
# A fake gh runs the script's own jq filter on a fixture list of releases.
ABSENT="$ROOT/scripts/release-check-absent.sh"
mkdir -p "$F/gh"
cat >"$F/gh/gh" <<'EOF'
#!/usr/bin/env bash
[[ "${FAKE_GH_FAILS:-}" == 1 ]] && { echo "HTTP 502" >&2; exit 1; }
[[ "$1 $2" == "api repos/o/r/releases?per_page=100" ]] || { echo "unexpected gh call: $*" >&2; exit 3; }
while [[ $# -gt 0 && "$1" != --jq ]]; do shift; done
jq -r "$2" "$FAKE_GH_RELEASES"
EOF
chmod +x "$F/gh/gh"
printf '[{"tag_name":"v1.2.2","draft":false,"html_url":"https://example.com/r/1"}]\n' >"$F/releases-other.json"
printf '[{"tag_name":"v1.2.2","draft":false,"html_url":"https://example.com/r/1"},{"tag_name":"v1.2.3","draft":true,"html_url":"https://example.com/r/2"}]\n' >"$F/releases-draft.json"
printf '[{"tag_name":"v1.2.3","draft":false,"html_url":"https://example.com/r/3"}]\n' >"$F/releases-pub.json"
expect "release-check-absent: no release for the tag passes" 0 "ok   no release or draft for v1.2.3 yet" \
  env PATH="$F/gh:$PATH" FAKE_GH_RELEASES="$F/releases-other.json" bash "$ABSENT" o/r v1.2.3
expect "release-check-absent: a draft left by a failed publish stops a re-run" 1 "draft https://example.com/r/2" \
  env PATH="$F/gh:$PATH" FAKE_GH_RELEASES="$F/releases-draft.json" bash "$ABSENT" o/r v1.2.3
expect "release-check-absent: a published release for the tag stops it" 1 "release https://example.com/r/3" \
  env PATH="$F/gh:$PATH" FAKE_GH_RELEASES="$F/releases-pub.json" bash "$ABSENT" o/r v1.2.3
expect "release-check-absent: a list that cannot be read stops it" 2 "could not list the releases" \
  env PATH="$F/gh:$PATH" FAKE_GH_FAILS=1 bash "$ABSENT" o/r v1.2.3
expect "release-check-absent: a tag with a quote is refused" 2 "Usage:" \
  env PATH="$F/gh:$PATH" FAKE_GH_RELEASES="$F/releases-other.json" bash "$ABSENT" o/r 'v1" or true'
# publish: release-check-absent.sh is its first step after the checkout.
first_run="$(grep -nE '^      - (name|uses|run):' <<<"$publish_only" | sed -n 2p)"
absent_line="$(grep -nF 'release-check-absent.sh' <<<"$publish_only" | head -1 | cut -d: -f1)"
second_step="$(grep -nE '^      - (name|uses|run):' <<<"$publish_only" | sed -n 3p | cut -d: -f1)"
if [[ "$first_run" == *"No release or draft exists for this tag yet"* && -n "$absent_line" \
   && "$absent_line" -lt "$second_step" ]]; then
  ok "release.yml: publish first checks that no release or draft exists for the tag"
else
  fail "release.yml: publish first checks that no release or draft exists for the tag"
fi

# release-signer.sh: the signer of sign, pinned to the Tauri CLI of pnpm-lock.yaml.
SIGNER="$ROOT/scripts/release-signer.sh"
lock_cli="$(awk '/^      .@tauri-apps\/cli.:$/ { f = 1; next } f && /version:/ { print $2; exit }' "$ROOT/pnpm-lock.yaml")"
if [[ -n "$lock_cli" && "$(bash "$SIGNER" version)" == "$lock_cli" ]]; then
  ok "release-signer: pins the Tauri CLI version of pnpm-lock.yaml ($lock_cli)"
else
  fail "release-signer: pins the Tauri CLI version of pnpm-lock.yaml (signer $(bash "$SIGNER" version), lock '$lock_cli')"
fi
if grep -qE '^SHA256="[0-9a-f]{64}"$' "$SIGNER" && grep -qF -- "--proto '=https'" "$SIGNER" \
   && grep -qE '^URL="https://github\.com/tauri-apps/tauri/releases/download/tauri-cli-v\$\{VERSION\}/' "$SIGNER"; then
  ok "release-signer: downloads the Tauri release over HTTPS only, checked against a pinned SHA-256"
else
  fail "release-signer: downloads the Tauri release over HTTPS only, checked against a pinned SHA-256"
fi
S="$TMP/signer"
mkdir -p "$S/fake/x"
printf '#!/bin/sh\necho "tauri-cli %s"\n' "$lock_cli" >"$S/fake/x/cargo-tauri"
chmod +x "$S/fake/x/cargo-tauri"
tar -czf "$S/fake.tgz" -C "$S/fake/x" cargo-tauri
expect "release-signer: an archive without the pinned SHA-256 is refused" 1 "does not have the pinned SHA-256" \
  env RELEASE_SIGNER_ARCHIVE="$S/fake.tgz" bash "$SIGNER" install "$S/bin"
if [[ ! -e "$S/bin/cargo-tauri" ]]; then ok "release-signer: nothing installed from a refused archive"; else
  fail "release-signer: nothing installed from a refused archive"; fi
# take: the four signatures of the version, and nothing else.
take_fixture() { # $1 = dir: packages/ with the update files, sigs/ with their four .sig
  mkdir -p "$1/packages" "$1/sigs"
  local n
  for n in TableMax_1.2.3_amd64.AppImage TableMax_1.2.3_amd64.deb TableMax_1.2.3_x64-setup.exe \
    TableMax_1.2.3_universal.app.tar.gz; do
    printf 'file\n' >"$1/packages/$n"
    printf 'c2lnbmF0dXJl' >"$1/sigs/$n.sig"
  done
}
take_fixture "$S/t1"
out="$(bash "$SIGNER" take 1.2.3 "$S/t1/sigs" "$S/t1/packages" 2>&1)"; rc=$?
if [[ $rc -eq 0 && "$(grep -c '^ok   ' <<<"$out")" == 4 && "$(find "$S/t1/packages" -name '*.sig' | wc -l)" == 4 \
   && -z "$(ls -A "$S/t1/sigs")" ]]; then
  ok "release-signer take: moves the four signatures next to their files"
else
  fail "release-signer take: moves the four signatures next to their files (exit $rc, output: $out)"
fi
take_fixture "$S/t2" && printf 'x' >"$S/t2/sigs/extra.sh"
expect "release-signer take: refuses anything else in the artifact" 1 "unexpected entry in the signatures artifact: extra.sh" \
  bash "$SIGNER" take 1.2.3 "$S/t2/sigs" "$S/t2/packages"
if [[ -z "$(find "$S/t2/packages" -name '*.sig')" ]]; then ok "release-signer take: moves nothing when it refuses"; else
  fail "release-signer take: moves nothing when it refuses"; fi
take_fixture "$S/t3" && rm "$S/t3/sigs/TableMax_1.2.3_amd64.deb.sig"
expect "release-signer take: refuses a missing signature" 1 "has no TableMax_1.2.3_amd64.deb.sig" \
  bash "$SIGNER" take 1.2.3 "$S/t3/sigs" "$S/t3/packages"
take_fixture "$S/t4" && rm "$S/t4/sigs/TableMax_1.2.3_amd64.deb.sig" \
  && ln -s "$S/t4/packages/TableMax_1.2.3_amd64.deb" "$S/t4/sigs/TableMax_1.2.3_amd64.deb.sig"
expect "release-signer take: refuses a signature that is a link" 1 "has no TableMax_1.2.3_amd64.deb.sig" \
  bash "$SIGNER" take 1.2.3 "$S/t4/sigs" "$S/t4/packages"
take_fixture "$S/t5"
expect "release-signer take: refuses signatures of another version" 1 "unexpected entry in the signatures artifact" \
  bash "$SIGNER" take 1.2.4 "$S/t5/sigs" "$S/t5/packages"
take_fixture "$S/t6" && rm "$S/t6/packages/TableMax_1.2.3_x64-setup.exe"
expect "release-signer take: refuses a signature without its file" 1 "has no TableMax_1.2.3_x64-setup.exe for the signature" \
  bash "$SIGNER" take 1.2.3 "$S/t6/sigs" "$S/t6/packages"

# release-update-feed.sh: the fixed feed (release update-feed) every release updates, which
# never goes backward. Fixture manifests; a fake gh records what publish would change.
FEED="$ROOT/scripts/release-update-feed.sh"
for pair in "0.2.0-beta.2 0.2.0-beta.3 -1" "0.2.0-beta.10 0.2.0-beta.9 1" "0.2.0-beta.3 0.2.0 -1" \
  "0.3.0 0.2.9 1" "0.2.10 0.2.9 1" "0.2.0 0.2.0 0" "1.0.0-alpha 1.0.0-alpha.1 -1" \
  "1.0.0-alpha.beta 1.0.0-beta -1" "1.0.0-1 1.0.0-alpha -1" "1.0.0-rc.1 1.0.0-beta.11 1"; do
  read -r a b want <<<"$pair"
  expect "update feed: compare $a $b is $want (SemVer precedence)" 0 "$want" bash "$FEED" compare "$a" "$b"
done
mkdir -p "$F/feed"
for v in 0.2.0-beta.2 0.2.0-beta.3 0.2.1 0.3.0; do
  printf '{"version":"%s","platforms":{}}\n' "$v" >"$F/feed/$v.json"
done
printf 'not json\n' >"$F/feed/garbage.json"
expect "update feed: no feed yet is an upload" 0 "upload 0.2.0-beta.2: no feed yet" \
  bash "$FEED" decide "$F/feed/0.2.0-beta.2.json" -
expect "update feed: the next beta replaces the beta (a beta install is offered the next beta)" 0 \
  "upload 0.2.0-beta.3: newer than the feed's 0.2.0-beta.2" \
  bash "$FEED" decide "$F/feed/0.2.0-beta.3.json" "$F/feed/0.2.0-beta.2.json"
expect "update feed: a stable after the betas replaces them" 0 "upload 0.3.0: newer than the feed's 0.2.0-beta.3" \
  bash "$FEED" decide "$F/feed/0.3.0.json" "$F/feed/0.2.0-beta.3.json"
expect "update feed: a 0.2.x patch after 0.3.0 leaves the feed at 0.3.0 (never backward)" 0 \
  "keep 0.3.0: 0.2.1 is lower than the feed's 0.3.0, the feed never goes backward" \
  bash "$FEED" decide "$F/feed/0.2.1.json" "$F/feed/0.3.0.json"
expect "update feed: a beta of a lower version after a stable leaves the feed alone" 0 "keep 0.3.0" \
  bash "$FEED" decide "$F/feed/0.2.0-beta.3.json" "$F/feed/0.3.0.json"
expect "update feed: the same version again (a re-run) is uploaded" 0 "upload 0.3.0: the feed's version already" \
  bash "$FEED" decide "$F/feed/0.3.0.json" "$F/feed/0.3.0.json"
expect "update feed: an unreadable current feed is replaced" 0 "upload 0.3.0: the current feed has no readable version" \
  bash "$FEED" decide "$F/feed/0.3.0.json" "$F/feed/garbage.json"
expect "update feed: a new manifest without a version is refused" 1 "has no valid version" \
  bash "$FEED" decide "$F/feed/garbage.json" -
expect "update feed: the dry run says what publish would upload" 0 \
  "dry run: would upload latest.json to the release update-feed with --clobber (upload 0.3.0: newer than the feed's 0.2.1)" \
  bash "$FEED" plan "$F/feed/0.3.0.json" "file://$F/feed/0.2.1.json"
expect "update feed: the dry run says when the feed would be left alone" 0 "dry run: would leave the feed alone (keep 0.3.0" \
  bash "$FEED" plan "$F/feed/0.2.1.json" "file://$F/feed/0.3.0.json"
# publish against a fake gh: FAKE_FEED_CURRENT = the feed's latest.json ("none": the release
# does not exist; "empty": it exists without latest.json); FAKE_FEED_NEXT=1: a latest.json.next
# left by an earlier run; FAKE_FEED_FAIL = a call that fails. Every call is logged.
mkdir -p "$F/feedgh"
cat >"$F/feedgh/gh" <<'EOF2'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_GH_LOG"
[[ -n "${FAKE_FEED_FAIL:-}" && "$*" == *"$FAKE_FEED_FAIL"* ]] && { echo "HTTP 502" >&2; exit 1; }
case "$*" in
  "api repos/o/r/releases/tags/update-feed")
    [[ "$FAKE_FEED_CURRENT" == none ]] && ! grep -q '^release create' "$FAKE_GH_LOG" &&
      { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
    assets='[]'
    [[ "$FAKE_FEED_CURRENT" != empty && "$FAKE_FEED_CURRENT" != none ]] && assets='[{"name":"latest.json","id":11}]'
    if [[ "${FAKE_FEED_NEXT:-}" == 1 ]] || grep -q '^release upload' "$FAKE_GH_LOG"; then
      assets="$(jq -c '. + [{"name":"latest.json.next","id":22}]' <<<"$assets")"
    fi
    echo "{\"assets\":$assets}" ;;
  "release create update-feed "*) ;;
  "release download update-feed "*)
    while [[ $# -gt 0 && "$1" != --dir ]]; do shift; done
    cp "$FAKE_FEED_CURRENT" "$2/latest.json" ;;
  "release upload update-feed "*/latest.json.next" --repo o/r") ;;
  "api -X DELETE repos/o/r/releases/assets/11" | "api -X DELETE repos/o/r/releases/assets/22") ;;
  "api -X PATCH repos/o/r/releases/assets/22 -f name=latest.json") ;;
  *) echo "unexpected gh call: $*" >&2; exit 3 ;;
esac
EOF2
chmod +x "$F/feedgh/gh"
mkdir -p "$F/feed/new"
cp "$F/feed/0.2.1.json" "$F/feed/new/latest.json"
feed_publish() { # $1 = FAKE_FEED_CURRENT, then extra arguments of publish
  local cur="$1"; shift
  : >"$F/feed/gh.log"
  env PATH="$F/feedgh:$PATH" FAKE_GH_LOG="$F/feed/gh.log" FAKE_FEED_CURRENT="$cur" \
    bash "$FEED" publish o/r "$F/feed/new/latest.json" "$@"
}
feed_calls() { grep -v '^api repos/o/r/releases/tags/update-feed$\|^release download' "$F/feed/gh.log" | sed 's#update-feed .*/latest.json.next#update-feed <tmp>/latest.json.next#' | paste -sd ';'; }
expect "update feed publish: keeps a higher feed" 0 "keep 0.3.0" feed_publish "$F/feed/0.3.0.json"
if [[ -z "$(feed_calls)" ]]; then ok "update feed publish: nothing changed when the feed is higher"; else
  fail "update feed publish: nothing changed when the feed is higher ($(feed_calls))"; fi
expect "update feed publish: replaces a lower feed" 0 "ok   the release update-feed serves latest.json 0.2.1" \
  feed_publish "$F/feed/0.2.0-beta.3.json" 0.2.1
want_calls="release upload update-feed <tmp>/latest.json.next --repo o/r;api -X DELETE repos/o/r/releases/assets/11;api -X PATCH repos/o/r/releases/assets/22 -f name=latest.json"
if [[ "$(feed_calls)" == "$want_calls" ]]; then
  ok "update feed publish: uploads latest.json.next, then deletes the old feed, then renames (no --clobber)"
else fail "update feed publish: uploads latest.json.next, then deletes the old feed, then renames ($(feed_calls))"; fi
expect "update feed publish: a file that does not announce the tag's version is refused" 1 "announces 0.2.1, not 0.2.2" \
  feed_publish "$F/feed/0.2.0-beta.3.json" 0.2.2
export FAKE_FEED_FAIL="release upload"
expect "update feed publish: a failed upload leaves the old feed in place" 1 "the feed is unchanged" \
  feed_publish "$F/feed/0.2.0-beta.3.json"
unset FAKE_FEED_FAIL
if ! grep -q 'DELETE' "$F/feed/gh.log"; then ok "update feed publish: nothing deleted when the upload failed"; else
  fail "update feed publish: nothing deleted when the upload failed ($(feed_calls))"; fi
export FAKE_FEED_NEXT=1
expect "update feed publish: a re-run removes a left-over latest.json.next first" 0 "removing latest.json.next left by an earlier run" \
  feed_publish "$F/feed/0.2.0-beta.3.json"
unset FAKE_FEED_NEXT
if [[ "$(feed_calls)" == "api -X DELETE repos/o/r/releases/assets/22;$want_calls" ]]; then
  ok "update feed publish: the re-run then replaces the feed as usual"
else fail "update feed publish: the re-run then replaces the feed as usual ($(feed_calls))"; fi
export FAKE_FEED_NEXT=1
expect "update feed publish: a re-run after a lost feed (rename not done) uploads again" 0 "upload 0.2.1: no feed yet" \
  feed_publish empty
unset FAKE_FEED_NEXT
expect "update feed publish: creates the release once when it is missing" 0 "serves latest.json 0.2.1" feed_publish none
if grep -q '^release create update-feed --repo o/r --title Update feed --prerelease' "$F/feed/gh.log"; then
  ok "update feed publish: the feed's release is created as a pre-release (never GitHub's latest)"
else fail "update feed publish: the feed's release is created as a pre-release ($(cat "$F/feed/gh.log"))"; fi
expect "update feed: pre-release identifiers compare in ASCII whatever the locale" 0 "1" \
  env LC_ALL=en_US.UTF-8 bash "$FEED" compare 1.0.0-alpha 1.0.0-Beta
update_feed_job="$(job_text update-feed)"
if [[ "$update_feed_job" == *"needs: [publish]"* && "$update_feed_job" == *"contents: write"* \
   && "$update_feed_job" == *"group: update-feed"* && "$update_feed_job" == *"cancel-in-progress: false"* \
   && "$update_feed_job" != *"environment:"* && "$update_feed_job" != *"secrets."* \
   && "$update_feed_job" == *"if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')"* \
   && "$update_feed_job" == *'gh release download "$GITHUB_REF_NAME"'* && "$update_feed_job" == *'sha256sum -c -'* \
   && "$update_feed_job" == *'release-update-feed.sh publish "$GITHUB_REPOSITORY" "$RUNNER_TEMP/new/latest.json" "$version"'* \
   && "$publish_only" != *'release-update-feed.sh publish'* ]]; then
  ok "release.yml: the job update-feed (after publish, tag push only, job token, one at a time) copies the public latest.json to the feed"
else
  fail "release.yml: the job update-feed (after publish, tag push only, job token, one at a time) copies the public latest.json to the feed"
fi
if [[ "$dry_run" == *'release-update-feed.sh plan feed/latest.json'* && "$dry_run" != *'release-update-feed.sh publish'* ]]; then
  ok "release.yml: the dry run only plans the feed update"
else
  fail "release.yml: the dry run only plans the feed update"
fi
if [[ "$(grep -c 'release-update-feed.sh publish' "$ROOT/.github/workflows/release.yml")" == 1 ]]; then
  ok "release.yml: only one step (job update-feed) writes the update feed"
else fail "release.yml: only one step (job update-feed) writes the update feed"; fi

build_macos_only="$(job_text build-macos)"
if [[ "$build_macos_only" == *'release-updater.sh app-tarball'* ]]; then
  ok "release.yml: build-macos makes the update archive"
else
  fail "release.yml: build-macos makes the update archive"
fi
if grep -q 'ci-apt-install.sh minisign' "$ROOT/.github/workflows/ci.yml"; then
  ok "ci.yml: the Hygiene job installs minisign for these tests"
else
  fail "ci.yml: the Hygiene job installs minisign for these tests"
fi

# --- end-to-end update test (scripts/update-e2e.sh, update-e2e.yml) -------------------

E2E="$ROOT/scripts/update-e2e.sh"
printf 'dGVzdCBwdWJsaWMga2V5\n' >"$TMP/e2e.key.pub"
overlay="$(bash "$E2E" overlay 0.0.2 "$TMP/e2e.key.pub" 2>&1)"
if [[ "$(jq -c . <<<"$overlay" 2>/dev/null)" == '{"version":"0.0.2","plugins":{"updater":{"pubkey":"dGVzdCBwdWJsaWMga2V5","endpoints":["http://127.0.0.1:8765/latest.json"],"dangerousInsecureTransportProtocol":true}}}' ]]; then
  ok "update-e2e: the build overlay names the version, the test key and the loopback feed only"
else
  fail "update-e2e: the build overlay names the version, the test key and the loopback feed only ($overlay)"
fi
expect "update-e2e: overlay refuses a non-version" 1 "is not a version" bash "$E2E" overlay v1 "$TMP/e2e.key.pub"
expect "update-e2e: feed refuses a directory without an update package" 1 "has no update package of 0.0.2" \
  bash "$E2E" feed 0.0.2 "$TMP" "$TMP/e2e.key"
expect "update-e2e: unknown command prints the usage" 2 "run-appimage" bash "$E2E" nope
expect "update-e2e: the usage names run-macos" 2 "run-macos <old.app>" bash "$E2E" nope
expect "update-e2e: run-macos with three arguments prints the usage" 2 "run-macos" bash "$E2E" run-macos a b c
expect "update-e2e: run-macos-refused with five arguments prints the usage" 2 "run-macos" \
  bash "$E2E" run-macos-refused a b c d e
if [[ "$(uname -s)" != Darwin ]]; then
  expect "update-e2e: run-macos refuses to run off macOS" 1 "runs on macOS only" \
    bash "$E2E" run-macos "$TMP/TableMax.app" "$TMP" 0.0.2 10
fi
# scripts/update-e2e.ps1 (Windows): its argument checks run on any system with pwsh, which
# ships on GitHub's Ubuntu runners (a missing pwsh in CI is a failure, as above).
E2E_PS="$ROOT/scripts/update-e2e.ps1"
if command -v pwsh >/dev/null 2>&1; then
  mkdir -p "$TMP/e2e-ps-feed" "$TMP/e2e-ps-empty"
  printf '{}\n' >"$TMP/e2e-ps-feed/latest.json"
  printf 'not an installer\n' >"$TMP/e2e-ps-setup.exe"
  printf '%s\n' 'param([string] $Path)' '$errors = $null' \
    '$null = [System.Management.Automation.Language.Parser]::ParseFile($Path, [ref]$null, [ref]$errors)' \
    '$errors | ForEach-Object { $_.ToString() }' >"$TMP/e2e-ps-parse.ps1"
  ps_errors="$(pwsh -NoProfile -File "$TMP/e2e-ps-parse.ps1" -Path "$E2E_PS" 2>&1)"
  if [[ -z "$ps_errors" ]]; then ok "update-e2e.ps1 parses"; else fail "update-e2e.ps1 parses ($ps_errors)"; fi
  expect "update-e2e.ps1 refuses a non-version" 2 "'v2' is not a version" \
    pwsh -NoProfile -File "$E2E_PS" -Installer "$TMP/e2e-ps-setup.exe" -Feed "$TMP/e2e-ps-feed" -Expected v2 -TimeoutSeconds 10
  expect "update-e2e.ps1 refuses a missing installer" 2 "no such installer" \
    pwsh -NoProfile -File "$E2E_PS" -Installer "$TMP/none.exe" -Feed "$TMP/e2e-ps-feed" -Expected 0.0.2 -TimeoutSeconds 10
  expect "update-e2e.ps1 refuses a feed without latest.json" 2 "has no latest.json" \
    pwsh -NoProfile -File "$E2E_PS" -Installer "$TMP/e2e-ps-setup.exe" -Feed "$TMP/e2e-ps-empty" -Expected 0.0.2 -TimeoutSeconds 10
  if [[ "$(uname -s)" != MINGW* && "$(uname -s)" != MSYS* ]]; then
    expect "update-e2e.ps1 refuses to run off Windows" 1 "runs on Windows only" \
      pwsh -NoProfile -File "$E2E_PS" -Installer "$TMP/e2e-ps-setup.exe" -Feed "$TMP/e2e-ps-feed" -Expected 0.0.2 -TimeoutSeconds 10
  fi
elif [[ "${GITHUB_ACTIONS:-}" == true ]]; then
  fail "pwsh is missing on this CI runner: the update-e2e.ps1 tests cannot run"
else
  echo "skip - update-e2e.ps1 argument tests (no pwsh here; CI runs them)"
fi
# Issue #876: no unbounded wait in the Windows script, and the workflow ends a hung job.
if ! grep -n -E 'Start-Process[^#]*-Wait|\.WaitForExit\(\)' "$E2E_PS" >/dev/null; then
  ok "update-e2e.ps1: no Start-Process -Wait and no WaitForExit() without a timeout"
else
  fail "update-e2e.ps1: no Start-Process -Wait and no WaitForExit() without a timeout"
fi
for needle in 'ScriptDeadline' 'Show-Running' 'Stop-Leftovers' 'Start-Transcript'; do
  if grep -q "$needle" "$E2E_PS"; then ok "update-e2e.ps1 has: $needle"; else fail "update-e2e.ps1 has: $needle"; fi
done
for needle in 'if: always()' 'Kill leftover TableMax' 'actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9' \
  'update-e2e-transcript.txt'; do
  if grep -qF "$needle" "$ROOT/.github/workflows/update-e2e.yml"; then ok "update-e2e.yml has: $needle"; else fail "update-e2e.yml has: $needle"; fi
done
e2e_jobs="$(sed -n '/^jobs:/,$p' "$ROOT/.github/workflows/update-e2e.yml")"
for needle in 'runs-on: windows-latest' 'build 0.0.1 nsis' 'scripts/update-e2e.ps1' 'runs-on: macos-latest' \
  'build 0.0.1 app' 'update-e2e.sh run-macos \' 'update-e2e.sh run-macos-refused' 'needs.macos.result'; do
  if [[ "$e2e_jobs" == *"$needle"* ]]; then ok "update-e2e.yml has: $needle"; else fail "update-e2e.yml has: $needle"; fi
done
e2e_wf="$ROOT/.github/workflows/update-e2e.yml"
if [[ -f "$e2e_wf" ]] && ! grep -q -E 'secrets\.|^[[:space:]]*environment:' "$e2e_wf"; then
  ok "update-e2e.yml: no secret and no environment"
else
  fail "update-e2e.yml: no secret and no environment"
fi
if grep -rq --include='tauri*.conf.json' -i 'dangerous\|127\.0\.0\.1' "$ROOT/src-tauri"; then
  fail "the committed Tauri configuration has no insecure transport and no loopback endpoint"
else
  ok "the committed Tauri configuration has no insecure transport and no loopback endpoint"
fi
if [[ "$(job_text build)" == *'grep -a -q TABLEMAX_UPDATE_E2E src-tauri/target/release/tablemax'* ]]; then
  ok "release.yml: the Linux build checks that the release binary has no update test hook"
else
  fail "release.yml: the Linux build checks that the release binary has no update test hook"
fi

echo
if [[ $failures -eq 0 ]]; then echo "all release script tests passed"; else
  echo "$failures release script test(s) failed"; exit 1
fi
