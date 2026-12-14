#!/usr/bin/env bash
# ci-apt-install.sh <package>... — install system packages on a GitHub Ubuntu runner without
# hanging on a slow mirror.
#
# The runner's regional Ubuntu mirror is sometimes very slow (about 30 s per file): a plain
# `apt-get install` then runs until the job's timeout. Here the downloads run under a time
# limit; when they fail or exceed it, they are retried on archive.ubuntu.com. Killing a download
# is safe (nothing is unpacked yet); the install itself then runs from the local cache.
set -euo pipefail

if (( $# == 0 )); then
  echo "usage: ci-apt-install.sh <package>..." >&2
  exit 2
fi

# Third-party sources of the runner image must not decide the job (see ci-apt-guard.sh).
bash "$(dirname "$0")/ci-apt-guard.sh"

opts=(-o Acquire::Retries=2 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15)

fetch() {
  sudo timeout 150 apt-get "${opts[@]}" update &&
    sudo timeout 240 apt-get "${opts[@]}" install -y --no-install-recommends --download-only "$@"
}

if ! fetch "$@"; then
  echo "::warning::slow or failing Ubuntu mirror on this runner, retrying on archive.ubuntu.com"
  if [[ -f /etc/apt/apt-mirrors.txt ]]; then
    printf 'http://archive.ubuntu.com/ubuntu/\tpriority:1\nhttp://azure.archive.ubuntu.com/ubuntu/\tpriority:2\n' |
      sudo tee /etc/apt/apt-mirrors.txt >/dev/null
  fi
  fetch "$@"
fi

sudo DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@"
