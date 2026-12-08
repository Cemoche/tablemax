#!/usr/bin/env bash
# Regenerate the app icons (src-tauri/icons/*) from the original SVG source
# assets/icon/tablemax.svg with the Tauri CLI. Idempotent; runs from any directory.
# Needs pnpm and the dev dependencies installed (`pnpm install`): `pnpm tauri icon` is the
# @tauri-apps/cli devDependency (a prebuilt binary), which renders the SVG itself: no Rust
# toolchain or system package needed. PNG and ICO outputs are byte-identical between runs;
# icon.icns differs byte-wise, not visually (CLI encoding): do not commit it alone.
# Usage: scripts/gen-icons.sh   (or `pnpm icons`)
set -euo pipefail

cd "$(dirname "$0")/.."
# The CLI logs every file it writes on stderr: only show that log when it fails.
if ! log=$(pnpm tauri icon assets/icon/tablemax.svg --output src-tauri/icons 2>&1); then
  echo "$log" >&2
  exit 1
fi
# Desktop app only: drop the mobile icon sets the CLI also writes.
rm -rf src-tauri/icons/android src-tauri/icons/ios
echo "icons written to src-tauri/icons/"
