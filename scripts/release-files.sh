#!/usr/bin/env bash
# Prints the files a release publishes from <dir>, one path per line: exactly one .deb, one
# .AppImage, one Windows installer (*_x64-setup.exe), one macOS DMG (*_universal.dmg), one
# macOS update archive (*_universal.app.tar.gz) and, when present, the update manifest
# latest.json and SHA256SUMS (in that order, last). A signature (*.sig) is refused: its text
# is in latest.json, scripts/release-updater.sh. Exits 1
# (with the reason) when <dir> holds anything else, so a stray file or directory can never be
# uploaded by accident.
# - A package is a regular file (no symbolic link) whose name is made of letters, digits and
#   . _ + - only: GitHub renames an asset that has other characters, and its SHA256SUMS line
#   would no longer match. Names are data here: never run, split or expanded.
# - SHA256SUMS must list every package (and latest.json when present) once, nothing else, and
#   match them.
# - --platform linux|windows|macos checks one build's artifact instead: the .deb and the
#   AppImage, the installer alone, or the DMG and the update archive (no latest.json nor
#   SHA256SUMS: the publish job writes them over all of them).
# - With <dist-dir> (the frontend build embedded in the app, dist/), it also requires the font
#   licence licenses/JetBrainsMono-OFL.txt in it (non-empty): the OFL must ship with the font.
# - --version <version> requires the exact names TableMax_<version>_amd64.deb,
#   TableMax_<version>_amd64.AppImage, TableMax_<version>_x64-setup.exe,
#   TableMax_<version>_universal.dmg and TableMax_<version>_universal.app.tar.gz, not just
#   their endings (the publish job passes the
#   version of the tag).
# Runs with macOS's bash 3.2 too (build-macos): an empty array is expanded as
# ${a[@]+"${a[@]}"}, which set -u accepts there.
# Usage: bash scripts/release-files.sh [--platform linux|windows|macos] [--version <version>] <dir> [<dist-dir>]
set -euo pipefail

usage() {
  echo "Usage: bash scripts/release-files.sh [--platform linux|windows|macos] [--version <version>] <dir> [<dist-dir>]" >&2
  exit 2
}

platform=all
version=""
while [[ "${1:-}" == --* ]]; do
  case "$1" in
    --platform)
      platform="${2:-}"
      case "$platform" in linux | windows | macos) shift 2 ;; *) usage ;; esac
      ;;
    --version)
      version="${2:-}"
      [[ "$version" =~ ^[0-9A-Za-z.+-]+$ ]] || usage
      shift 2
      ;;
    *) usage ;;
  esac
done
dir="${1:-}"
dist="${2:-}"
[[ -d "$dir" && "$dir" != *$'\n'* ]] || { printf 'error: no such directory: %q\n' "$dir" >&2; exit 1; }

wanted() { # $1 = kind of file; is it part of what this platform publishes?
  case "$platform:$1" in
    all:* | linux:deb | linux:appimage | windows:installer | macos:dmg | macos:apptar) return 0 ;;
    *) return 1 ;;
  esac
}

safe_name='^[A-Za-z0-9][A-Za-z0-9._+-]*$'
debs=() appimages=() installers=() dmgs=() apptars=() manifests=() sums=() others=()
for path in "$dir"/* "$dir"/.[!.]* "$dir"/..?*; do
  [[ -e "$path" || -L "$path" ]] || continue
  name="${path##*/}"
  kind=other
  if [[ -f "$path" && ! -L "$path" && "$name" =~ $safe_name ]]; then
    case "$name" in
      *.deb) kind=deb ;;
      *.AppImage) kind=appimage ;;
      *_x64-setup.exe) kind=installer ;;
      *_universal.dmg) kind=dmg ;;
      *_universal.app.tar.gz) kind=apptar ;;
      latest.json) kind=manifest ;;
      SHA256SUMS) kind=sums ;;
    esac
  fi
  wanted "$kind" || kind=other
  case "$kind" in
    deb) debs+=("$path") ;;
    appimage) appimages+=("$path") ;;
    installer) installers+=("$path") ;;
    dmg) dmgs+=("$path") ;;
    apptar) apptars+=("$path") ;;
    manifest) manifests+=("$path") ;;
    sums) sums+=("$path") ;;
    *) others+=("$(printf '%q' "$name")") ;; # quoted: a name cannot forge a line of output
  esac
done

status=0
packages=()
if wanted deb; then
  [[ ${#debs[@]} -eq 1 ]] || { echo "error: expected 1 .deb in $dir, found ${#debs[@]}" >&2; status=1; }
  [[ ${#appimages[@]} -eq 1 ]] || { echo "error: expected 1 .AppImage in $dir, found ${#appimages[@]}" >&2; status=1; }
  packages+=(${debs[@]+"${debs[@]}"} ${appimages[@]+"${appimages[@]}"})
fi
if wanted installer; then
  [[ ${#installers[@]} -eq 1 ]] || {
    echo "error: expected 1 Windows installer (*_x64-setup.exe) in $dir, found ${#installers[@]}" >&2
    status=1
  }
  packages+=(${installers[@]+"${installers[@]}"})
fi
if wanted dmg; then
  [[ ${#dmgs[@]} -eq 1 ]] || {
    echo "error: expected 1 macOS DMG (*_universal.dmg) in $dir, found ${#dmgs[@]}" >&2
    status=1
  }
  packages+=(${dmgs[@]+"${dmgs[@]}"})
fi
if wanted apptar; then
  [[ ${#apptars[@]} -eq 1 ]] || {
    echo "error: expected 1 macOS update archive (*_universal.app.tar.gz) in $dir, found ${#apptars[@]}" >&2
    status=1
  }
  packages+=(${apptars[@]+"${apptars[@]}"})
fi
[[ ${#others[@]} -eq 0 ]] || { echo "error: unexpected entries in $dir: ${others[*]}" >&2; status=1; }
if [[ -n "$dist" && ! -s "$dist/licenses/JetBrainsMono-OFL.txt" ]]; then
  echo "error: licenses/JetBrainsMono-OFL.txt is missing or empty in $dist" >&2
  status=1
fi
if [[ -n "$version" ]]; then
  for want in "TableMax_${version}_amd64.deb:deb" "TableMax_${version}_amd64.AppImage:appimage" \
    "TableMax_${version}_x64-setup.exe:installer" "TableMax_${version}_universal.dmg:dmg" \
    "TableMax_${version}_universal.app.tar.gz:apptar"; do
    wanted "${want##*:}" || continue
    found=0
    for p in ${packages[@]+"${packages[@]}"}; do [[ "${p##*/}" == "${want%:*}" ]] && found=1; done
    [[ $found -eq 1 ]] || { echo "error: $dir has no ${want%:*} (the name must carry the version $version)" >&2; status=1; }
  done
fi
[[ $status -eq 0 ]] || exit 1
# The update manifest is published with the packages and covered by SHA256SUMS like them.
packages+=(${manifests[@]+"${manifests[@]}"})

if [[ ${#sums[@]} -eq 1 ]]; then
  expected="$(printf '%s\n' "${packages[@]##*/}" | LC_ALL=C sort)"
  listed="$(sed -E 's/^[0-9a-f]{64} [ *]//' "${sums[0]}" | LC_ALL=C sort)"
  if [[ "$listed" != "$expected" ]]; then
    echo "error: SHA256SUMS does not list exactly the packages of $dir (once each, nothing else)" >&2
    exit 1
  fi
  (cd -- "$dir" && sha256sum --check --strict --quiet SHA256SUMS) >&2 || {
    echo "error: SHA256SUMS does not match the packages of $dir" >&2
    exit 1
  }
fi

printf '%s\n' "${packages[@]}"
[[ ${#sums[@]} -eq 0 ]] || printf '%s\n' "${sums[0]}"
