#!/usr/bin/env bash
# ci-apt-guard.sh [-- <command>...] — keep an apt update on a GitHub Ubuntu runner independent of
# the third-party sources of the runner image.
#
# `apt-get update` (also the first thing `playwright install-deps` does) contacts EVERY source
# of the image; one unrelated source answering 403 makes apt exit 100 and fails the job before
# anything runs. This script disables every source list that is not Ubuntu's own (the files of
# /etc/apt/sources.list.d/ other than ubuntu.sources / ubuntu*.list, both `.list` and deb822
# `.sources`), by renaming them to `<name>.disabled`. With a command after `--`, the command then
# runs up to 3 times with a pause between tries.
# APT_SOURCES_DIR overrides the directory (tests); APT_GUARD_SUDO="" runs without sudo (tests).
set -euo pipefail

dir="${APT_SOURCES_DIR:-/etc/apt/sources.list.d}"
sudo_cmd="${APT_GUARD_SUDO-sudo}"
pause="${APT_GUARD_PAUSE:-10}"

shopt -s nullglob
for f in "$dir"/*.list "$dir"/*.sources; do
  case "$(basename "$f")" in
    ubuntu.sources | ubuntu.list | ubuntu-*.sources | ubuntu-*.list) continue ;;
  esac
  echo "apt guard: disabling third-party source $(basename "$f")"
  $sudo_cmd mv "$f" "$f.disabled"
done

if [[ "${1:-}" == "--" ]]; then
  shift
  for try in 1 2 3; do
    if "$@"; then exit 0; fi
    (( try < 3 )) || break
    echo "::warning::attempt $try of 3 failed, retrying in ${pause}s: $*"
    sleep "$pause"
  done
  exit 1
fi
