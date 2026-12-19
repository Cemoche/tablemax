#!/usr/bin/env bash
# Does a pull request need the macOS build? Used by the `changes` job of
# .github/workflows/release.yml (a macOS build costs about 30 minutes of runner time).
# Usage: git diff --name-only <base>...<head> | bash scripts/release-macos-needed.sh
# Reads file names (one per line) on stdin; prints `true` when one of them can change the
# macOS app or its checks, `false` otherwise (also for an empty list).
set -euo pipefail

needed=false
while IFS= read -r file || [[ -n "$file" ]]; do
  case "$file" in
    src-tauri/tauri.conf.json | src-tauri/tauri.macos.conf.json | src-tauri/Cargo.toml | src-tauri/Cargo.lock \
      | src-tauri/icons/* | .github/workflows/release.yml | scripts/release-smoke-macos.sh \
      | scripts/release-updater.sh \
      | pnpm-lock.yaml)
      needed=true
      break
      ;;
  esac
done
echo "$needed"
