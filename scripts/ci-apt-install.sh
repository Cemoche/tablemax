#!/usr/bin/env bash
# ci-apt-install.sh <package>... — install system packages on a GitHub Ubuntu runner without
# hanging on a slow mirror.
#
# The runner's regional Ubuntu mirror is sometimes very slow (about 30 s per file): a plain
# `apt-get install` then runs until the job's timeout. Here the downloads run under a time
# limit; when they fail or exceed it, they are retried on archive.ubuntu.com. Killing a download
# is safe (nothing is unpacked yet); the install itself then runs from the local cache.
#
# Inside a container (the update e2e and release smoke tests, `ubuntu:24.04` as root, no sudo):
# run it with APT_INSTALL_SUDO="" (and APT_GUARD_SUDO=""). The fallback then also rewrites the
# image's own sources (security.ubuntu.com, ports mirrors) to archive.ubuntu.com, and a mirror
# that is mid-sync (404 on a package) is retried after a pause, with fresh package lists.
# Test knobs: APT_MIRRORS_FILE, APT_SOURCES_DIR, APT_SOURCES_LIST, APT_MIRRORS_FILE, APT_INSTALL_PAUSE (see test-ci-apt-install.sh).
set -euo pipefail

if (( $# == 0 )); then
  echo "usage: ci-apt-install.sh <package>..." >&2
  exit 2
fi

# Third-party sources of the runner image must not decide the job (see ci-apt-guard.sh).
bash "$(dirname "$0")/ci-apt-guard.sh"

sudo_cmd="${APT_INSTALL_SUDO-sudo}"
pause="${APT_INSTALL_PAUSE:-10}"
sources_dir="${APT_SOURCES_DIR:-/etc/apt/sources.list.d}"
sources_list="${APT_SOURCES_LIST:-/etc/apt/sources.list}"
mirrors_file="${APT_MIRRORS_FILE:-/etc/apt/apt-mirrors.txt}"

opts=(-o Acquire::Retries=2 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15)

fetch() {
  $sudo_cmd timeout 150 apt-get "${opts[@]}" update &&
    $sudo_cmd timeout 240 apt-get "${opts[@]}" install -y --no-install-recommends --download-only "$@"
}

if ! fetch "$@"; then
  echo "::warning::slow or failing Ubuntu mirror on this runner, retrying on archive.ubuntu.com"
  if [[ -f "$mirrors_file" ]]; then
    printf 'http://archive.ubuntu.com/ubuntu/\tpriority:1\nhttp://azure.archive.ubuntu.com/ubuntu/\tpriority:2\n' |
      $sudo_cmd tee "$mirrors_file" >/dev/null
  fi
  # Containers: the image's own sources (deb822 and classic), not the runner's mirror list.
  shopt -s nullglob
  for f in "$sources_dir"/ubuntu*.sources "$sources_dir"/ubuntu*.list "$sources_list"; do
    [[ -f "$f" ]] && $sudo_cmd sed -i -E 's#https?://(security|[a-z]{2}\.archive|ports)\.ubuntu\.com/ubuntu/?#http://archive.ubuntu.com/ubuntu/#g' "$f"
  done
  sleep "$pause"
  fetch "$@" || { sleep "$pause"; fetch "$@"; }
fi

$sudo_cmd env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@"
