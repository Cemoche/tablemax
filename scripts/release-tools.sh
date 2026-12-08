#!/usr/bin/env bash
# Pinned tools for the AppImage build (used by .github/workflows/release.yml).
# `tauri build` downloads AppRun, linuxdeploy and linuxdeploy's AppImage plugin into its tools
# directory when they are missing there, and appimagetool (inside the plugin) fetches the
# AppImage runtime, all from GitHub releases that can move, with no checksum. This script
# puts the versions pinned below there first, each checked against its SHA-256, and points
# appimagetool at the pinned runtime, so the build downloads nothing else.
# Usage:
#   bash scripts/release-tools.sh install [dir]
#       downloads every pinned tool, checks its SHA-256 (one mismatch installs nothing) and
#       installs it into <dir> under the name the bundler looks for (default: Tauri's tools
#       directory, ${XDG_CACHE_HOME:-~/.cache}/tauri)
#   bash scripts/release-tools.sh env [dir]
#       prints `export LDAI_RUNTIME_FILE=…`: eval it before `pnpm build:app`
#   bash scripts/release-tools.sh check <file.AppImage> [dir]
#       after the build: fails if the bundler downloaded a tool into <dir> since `install`
#       (a Tauri CLI update that wants another version: update the pins) or if the AppImage
#       does not start with the pinned runtime
#   bash scripts/release-tools.sh list
#       prints the pins
# RELEASE_TOOLS_PINS=<file> replaces the pin table below (tests).
set -euo pipefail

# Name the bundler looks for, SHA-256, URL; x86_64 only. The names come from the Tauri CLI
# (crates/tauri-bundler/src/bundle/linux/appimage/linuxdeploy.rs of @tauri-apps/cli 2.12.3,
# see pnpm-lock.yaml): a CLI update can rename them, which `check` reports.
# - AppRun and linuxdeploy: the builds the CLI itself downloads (tauri-apps/binary-releases).
# - linuxdeploy-plugin-appimage: its last tagged release (the CLI takes `continuous`).
# - The runtime: AppImage/type2-runtime's last tagged release (appimagetool takes `continuous`).
#   Static, so the AppImage needs `fusermount` or `fusermount3`, not libfuse2.
PINS="
AppRun-x86_64 f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-x86_64
linuxdeploy-07333c6-x86_64.AppImage 36a2d7e274d12e1050d0e9ecfe11d339ed54720b2bec464c286d53f8b07f5c62 https://github.com/tauri-apps/binary-releases/releases/download/linuxdeploy-07333c6/linuxdeploy-x86_64.AppImage
linuxdeploy-plugin-appimage.AppImage 992d502a248e14ab185448ddf6f6e7d25558cb84d4623c354c3af350c25fccb3 https://github.com/linuxdeploy/linuxdeploy-plugin-appimage/releases/download/1-alpha-20250213-1/linuxdeploy-plugin-appimage-x86_64.AppImage
type2-runtime-x86_64 2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
"
# Our name for the runtime (appimagetool reads it from LDAI_RUNTIME_FILE, not from the dir).
RUNTIME=type2-runtime-x86_64
# Plugin scripts the CLI carries inside itself and rewrites into the tools directory on
# every build: pinned by the CLI version, not downloaded.
EMBEDDED="linuxdeploy-plugin-gtk.sh linuxdeploy-plugin-gstreamer.sh"
# Written last by `install`: `check` looks for files newer than it.
MARKER=.tablemax-release-tools

die() { echo "error: $*" >&2; exit 1; }

# The pins, one "name sha256 url" per line, without blank lines and comments.
pins() {
  local table="$PINS"
  if [[ -n "${RELEASE_TOOLS_PINS:-}" ]]; then table="$(cat "$RELEASE_TOOLS_PINS")"; fi
  awk 'NF && $1 !~ /^#/' <<<"$table"
}

# Where the bundler keeps its tools (Rust's dirs::cache_dir(), joined with "tauri") while
# bundle.useLocalToolsDir is off.
tools_dir() {
  local base="${XDG_CACHE_HOME:-}"
  [[ "$base" == /* ]] || base="$HOME/.cache"
  printf '%s/tauri\n' "$base"
}

is_pinned() {
  local n sum url
  while read -r n sum url; do [[ "$n" == "$1" ]] && return 0; done < <(pins)
  return 1
}

cmd_install() {
  local dir="${1:-$(tools_dir)}" name sum url got
  # Global: the EXIT trap runs after this function's locals are gone.
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  # Everything is downloaded and checked before anything is installed.
  while read -r name sum url; do
    curl -fsSL --retry 3 -o "$tmp/$name" "$url" || die "$name: download failed ($url)"
    got="$(sha256sum "$tmp/$name" | cut -d' ' -f1)"
    [[ "$got" == "$sum" ]] || die "$name: SHA-256 mismatch: expected $sum, got $got ($url)"
  done < <(pins)
  mkdir -p "$dir"
  while read -r name sum url; do
    install -m 755 "$tmp/$name" "$dir/$name"
    echo "ok   $name (sha256 $sum)"
  done < <(pins)
  pins >"$dir/$MARKER"
}

cmd_env() {
  local dir="${1:-$(tools_dir)}"
  [[ -f "$dir/$RUNTIME" ]] || die "$dir: no pinned AppImage runtime (run install first)"
  printf 'export LDAI_RUNTIME_FILE=%q\n' "$dir/$RUNTIME"
}

# Number of leading bytes appimagetool copies unchanged from the runtime: up to the first
# section it fills in (MD5 digest, update information, signature), or the whole file.
runtime_prefix() {
  local file="$1" min="" off
  while read -r off; do
    off=$((16#$off))
    if [[ -z "$min" || $off -lt $min ]]; then min=$off; fi
  done < <({ readelf -S -W "$file" 2>/dev/null || true; } | sed -n 's/^ *\[ *[0-9]*\] //p' \
            | awk '$1 ~ /^\.(digest_md5|upd_info|sha256_sig|sig_key)$/ { print $4 }')
  echo "${min:-$(stat -c %s "$file")}"
}

cmd_check() {
  local appimage="$1" dir="${2:-$(tools_dir)}" status=0 f name extra=()
  [[ -f "$appimage" ]] || die "no such file: $appimage"
  [[ -f "$dir/$MARKER" ]] || die "$dir: no pinned tools (run install first)"
  while IFS= read -r -d '' f; do
    name="${f##*/}"
    # Pinned files may change (the bundler patches linuxdeploy in place); embedded scripts too.
    is_pinned "$name" || [[ " $EMBEDDED " == *" $name "* ]] || extra+=("$name")
  done < <(find "$dir" -maxdepth 1 -type f -newer "$dir/$MARKER" -print0)
  if [[ ${#extra[@]} -gt 0 ]]; then
    echo "FAIL the bundler downloaded tools that are not pinned: ${extra[*]}"
    echo "     (a Tauri CLI update looks for other versions: update the pins in $0)"
    status=1
  else
    echo "ok   the bundler downloaded no tool into $dir"
  fi
  local runtime="$dir/$RUNTIME" bytes
  bytes="$(runtime_prefix "$runtime")"
  if cmp -s -n "$bytes" "$runtime" "$appimage"; then
    echo "ok   $(basename "$appimage") starts with the pinned AppImage runtime"
  else
    echo "FAIL $(basename "$appimage") does not start with the pinned AppImage runtime"
    echo "     (was the build run after: eval \"\$(bash $0 env)\"?)"
    status=1
  fi
  return "$status"
}

case "${1:-}" in
  install) shift; cmd_install "$@" ;;
  env) shift; cmd_env "$@" ;;
  check) shift; [[ $# -ge 1 ]] || die "usage: check <file.AppImage> [dir]"; cmd_check "$@" ;;
  list) pins ;;
  *) sed -n '2,21p' "$0" >&2; exit 2 ;;
esac
