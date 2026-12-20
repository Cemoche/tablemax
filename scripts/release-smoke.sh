#!/usr/bin/env bash
# Smoke tests for the Linux release packages (used by .github/workflows/release.yml).
# Usage:
#   bash scripts/release-smoke.sh glibc <max> <file.deb|file.AppImage>...
#       no ELF file inside needs a glibc symbol newer than <max> (e.g. 2.35)
#   bash scripts/release-smoke.sh licence <file.deb|file.AppImage>...
#       the JetBrains Mono OFL text is a readable, non-empty file at
#       usr/share/doc/tablemax/JetBrainsMono-OFL.txt inside each package (#384)
#   bash scripts/release-smoke.sh deb <file.deb> [image]
#       installs it with apt in a clean container (default ubuntu:24.04) and checks that
#       every library of /usr/bin/tablemax resolves (needs docker)
#   bash scripts/release-smoke.sh appimage <file.AppImage> [seconds] [image]
#       starts it under Xvfb (extract-and-run, no FUSE needed) with an empty HOME, in a clean
#       container (default ubuntu:24.04) holding only the desktop libraries an AppImage
#       expects from the host, and checks it is still running after <seconds> (default 15)
#       (needs docker)
#   bash scripts/release-smoke.sh appimage-fuse <file.AppImage> [seconds] [image]
#       the same without APPIMAGE_EXTRACT_AND_RUN, the way users start it: the AppImage
#       mounts itself through fusermount3 (container with fuse3, /dev/fuse and SYS_ADMIN),
#       and the mount must be seen while it runs (needs docker)
set -euo pipefail

# What every Linux desktop provides and AppImages leave to the host by convention
# (linuxdeploy's excludelist): X11/Wayland client libraries, fonts, Mesa EGL/GL/GBM.
DESKTOP_LIBS="libx11-6 libx11-xcb1 libxcb1 libwayland-client0 libfontconfig1 libfreetype6
  libharfbuzz0b libfribidi0 libexpat1 libdrm2 libgbm1 libegl1 libgl1"

die() { echo "error: $*" >&2; exit 1; }

# Extracts a package into $2: the .deb's data, or the AppImage's squashfs.
extract() {
  local file="$1" dest="$2"
  mkdir -p "$dest"
  case "$file" in
    *.deb) dpkg-deb -x "$file" "$dest" ;;
    *.AppImage)
      local abs; abs="$(cd "$(dirname "$file")" && pwd)/$(basename "$file")"
      chmod +x "$abs"
      (cd "$dest" && "$abs" --appimage-extract >/dev/null)
      ;;
    *) die "unknown package type: $file" ;;
  esac
}

# Highest GLIBC_x.y[.z] version referenced by an ELF file's dynamic symbols ("" if none).
max_glibc() {
  { objdump -T "$1" 2>/dev/null || true; } | { grep -o 'GLIBC_[0-9][0-9.]*' || true; } \
    | sed 's/GLIBC_//' | sort -uV | tail -1
}

cmd_glibc() {
  local max="$1"; shift
  [[ $# -gt 0 ]] || die "glibc: no package given"
  local tmp status=0 file f v
  tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' RETURN
  for file in "$@"; do
    local dest; dest="$tmp/$(basename "$file")"
    extract "$file" "$dest"
    local count=0 report="$tmp/report" worst worst_file
    : >"$report"
    while IFS= read -r -d '' f; do
      [[ "$(head -c 4 "$f" | od -An -tx1 | tr -d ' ')" == 7f454c46 ]] || continue
      count=$((count + 1))
      v="$(max_glibc "$f")"
      [[ -z "$v" ]] || printf '%s\t%s\n' "$v" "${f#"$dest"/}" >>"$report"
    done < <(find "$dest" -type f -print0)
    IFS=$'\t' read -r worst worst_file < <(sort -t $'\t' -k1,1V "$report" | tail -1) || true
    [[ $count -gt 0 ]] || die "$(basename "$file"): no ELF file found"
    if [[ "$(printf '%s\n%s\n' "$max" "${worst:-0}" | sort -V | tail -1)" != "$max" ]]; then
      echo "FAIL $(basename "$file"): $worst_file needs GLIBC_$worst (max $max)"
      status=1
    else
      echo "ok   $(basename "$file"): $count ELF files, newest glibc symbol ${worst:-none} (max $max)"
    fi
  done
  return "$status"
}

# The OFL asks that the licence travel with the font: it must be a plain readable file in the
# package, where Debian keeps documentation (/usr/share/doc/<package>/).
cmd_licence() {
  [[ $# -gt 0 ]] || die "licence: no package given"
  local tmp status=0 file
  tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' RETURN
  for file in "$@"; do
    local dest rel="usr/share/doc/tablemax/JetBrainsMono-OFL.txt"
    dest="$tmp/$(basename "$file")"
    extract "$file" "$dest"
    [[ "$file" != *.AppImage ]] || dest="$dest/squashfs-root" # what --appimage-extract creates
    if [[ -f "$dest/$rel" && ! -L "$dest/$rel" && -r "$dest/$rel" && -s "$dest/$rel" ]] \
      && grep -q 'SIL OPEN FONT LICENSE' "$dest/$rel"; then
      echo "ok   $(basename "$file"): $rel is present and readable"
    else
      echo "FAIL $(basename "$file"): $rel is missing, empty or not the OFL text"
      status=1
    fi
  done
  return "$status"
}

cmd_deb() {
  local file="$1" image="${2:-ubuntu:24.04}"
  [[ -f "$file" ]] || die "no such file: $file"
  local dir name
  dir="$(cd "$(dirname "$file")" && pwd)"; name="$(basename "$file")"
  docker run --rm -v "$dir:/pkg:ro" -v "$(cd "$(dirname "$0")" && pwd):/scripts:ro" "$image" bash -euo pipefail -c "
    export DEBIAN_FRONTEND=noninteractive
    APT_INSTALL_SUDO= APT_GUARD_SUDO= bash /scripts/ci-apt-install.sh '/pkg/$name' >/dev/null
    test -x /usr/bin/tablemax
    missing=\$(ldd /usr/bin/tablemax | grep 'not found' || true)
    if [ -n \"\$missing\" ]; then echo \"\$missing\"; exit 1; fi
    test -f /usr/share/applications/TableMax.desktop
    echo 'ok   $name installs on $image, every library resolves'
  "
}

cmd_appimage() {
  local file="$1" seconds="${2:-15}" image="${3:-ubuntu:24.04}"
  [[ -f "$file" ]] || die "no such file: $file"
  local dir name script libs
  dir="$(cd "$(dirname "$file")" && pwd)"; name="$(basename "$file")"
  script="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
  libs="${DESKTOP_LIBS//$'\n'/ }" # one line for apt-get
  docker run --rm -v "$dir:/pkg:ro" -v "$script:/smoke.sh:ro" -v "$(dirname "$script"):/scripts:ro" "$image" bash -euo pipefail -c "
    export DEBIAN_FRONTEND=noninteractive
    APT_INSTALL_SUDO= APT_GUARD_SUDO= bash /scripts/ci-apt-install.sh xvfb xauth $libs >/dev/null
    cp '/pkg/$name' /tmp/app.AppImage
    bash /smoke.sh appimage-here /tmp/app.AppImage '$seconds' '$image'
  "
}

# Inside the container: start the AppImage under Xvfb and expect it still running.
cmd_appimage_here() {
  local file="$1" seconds="${2:-15}" image="${3:-this machine}"
  chmod +x "$file"
  local abs home log rc=0
  abs="$(cd "$(dirname "$file")" && pwd)/$(basename "$file")"
  home="$(mktemp -d)"; log="$home/app.log"
  # timeout exits 124 when it had to stop the app: the app was still running, which is the pass.
  HOME="$home" XDG_DATA_HOME="$home/.local/share" XDG_CONFIG_HOME="$home/.config" \
    APPIMAGE_EXTRACT_AND_RUN=1 GDK_BACKEND=x11 WEBKIT_DISABLE_DMABUF_RENDERER=1 \
    xvfb-run -a timeout "$seconds" "$abs" >"$log" 2>&1 || rc=$?
  if [[ $rc -eq 124 ]]; then
    echo "ok   AppImage still running after ${seconds}s under Xvfb on $image"
    rm -rf "$home"
  else
    echo "FAIL AppImage exited with $rc before ${seconds}s on $image; its output:"
    tail -50 "$log"
    rm -rf "$home"
    return 1
  fi
}

cmd_appimage_fuse() {
  local file="$1" seconds="${2:-15}" image="${3:-ubuntu:24.04}"
  [[ -f "$file" ]] || die "no such file: $file"
  local dir name script libs
  dir="$(cd "$(dirname "$file")" && pwd)"; name="$(basename "$file")"
  script="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
  libs="${DESKTOP_LIBS//$'\n'/ }"
  docker run --rm --device /dev/fuse --cap-add SYS_ADMIN --security-opt apparmor:unconfined \
    -v "$dir:/pkg:ro" -v "$script:/smoke.sh:ro" -v "$(dirname "$script"):/scripts:ro" "$image" bash -euo pipefail -c "
    export DEBIAN_FRONTEND=noninteractive
    APT_INSTALL_SUDO= APT_GUARD_SUDO= bash /scripts/ci-apt-install.sh fuse3 xvfb xauth $libs >/dev/null
    cp '/pkg/$name' /tmp/app.AppImage
    bash /smoke.sh appimage-fuse-here /tmp/app.AppImage '$seconds' '$image'
  "
}

# Inside the container: start the AppImage under Xvfb WITHOUT extract-and-run, and expect it
# running with its squashfs mounted through FUSE, then still running at the end.
# SMOKE_XVFB: the command that wraps it (default `xvfb-run -a`; the script's tests use `env`).
cmd_appimage_fuse_here() {
  local file="$1" seconds="${2:-15}" image="${3:-this machine}"
  [[ "$seconds" =~ ^[0-9]+$ && "$seconds" -ge 2 ]] || die "appimage-fuse: seconds must be a number of 2 or more"
  chmod +x "$file"
  local abs home log pid rc=0 wrapper
  abs="$(cd "$(dirname "$file")" && pwd)/$(basename "$file")"
  home="$(mktemp -d)"; log="$home/app.log"
  read -r -a wrapper <<<"${SMOKE_XVFB:-xvfb-run -a}"
  HOME="$home" XDG_DATA_HOME="$home/.local/share" XDG_CONFIG_HOME="$home/.config" \
    GDK_BACKEND=x11 WEBKIT_DISABLE_DMABUF_RENDERER=1 \
    env -u APPIMAGE_EXTRACT_AND_RUN "${wrapper[@]}" timeout "$seconds" "$abs" >"$log" 2>&1 &
  pid=$!
  sleep "$((seconds / 2))"
  if ! kill -0 "$pid" 2>/dev/null; then
    wait "$pid" || rc=$?
    echo "FAIL AppImage exited with $rc before ${seconds}s without extract-and-run on $image; its output:"
    tail -50 "$log"; rm -rf "$home"; return 1
  fi
  # The type 2 runtime mounts its image under /tmp/.mount_<random>.
  if ! grep -q ' /tmp/\.mount_[^ ]* fuse' /proc/mounts; then
    echo "FAIL AppImage runs but nothing is mounted through FUSE (/tmp/.mount_*) on $image; its output:"
    tail -50 "$log"; kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true
    rm -rf "$home"; return 1
  fi
  wait "$pid" || rc=$?
  if [[ $rc -eq 124 ]]; then
    echo "ok   AppImage mounted through FUSE and still running after ${seconds}s under Xvfb on $image"
    rm -rf "$home"
  else
    echo "FAIL AppImage exited with $rc before ${seconds}s on $image; its output:"
    tail -50 "$log"; rm -rf "$home"; return 1
  fi
}

case "${1:-}" in
  glibc) shift; [[ $# -ge 2 ]] || die "usage: glibc <max> <package>..."; cmd_glibc "$@" ;;
  licence) shift; cmd_licence "$@" ;;
  deb) shift; [[ $# -ge 1 ]] || die "usage: deb <file.deb> [image]"; cmd_deb "$@" ;;
  appimage) shift; [[ $# -ge 1 ]] || die "usage: appimage <file.AppImage> [seconds] [image]"; cmd_appimage "$@" ;;
  appimage-fuse) shift; [[ $# -ge 1 ]] || die "usage: appimage-fuse <file.AppImage> [seconds] [image]"; cmd_appimage_fuse "$@" ;;
  appimage-fuse-here) shift; cmd_appimage_fuse_here "$@" ;;
  appimage-here) shift; cmd_appimage_here "$@" ;;
  *) sed -n '2,20p' "$0" >&2; exit 2 ;;
esac
