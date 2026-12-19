#!/usr/bin/env bash
# Security advisories of the dependencies, for the Hygiene job of ci.yml and the daily
# advisories.yml. The advisory databases float (a new advisory can be published at any time),
# so the caller decides how hard the result is:
#   MODE=enforce  a finding, or an unreachable database, fails the step (pull requests that
#                 change the dependency files, pushes to main, the scheduled run);
#   MODE=warn     findings and an unreachable database become ::warning annotations and the
#                 step passes (every other pull request: it did not bring the advisory).
# Usage: MODE=enforce|warn bash scripts/check-advisories.sh rust|npm
#   rust: cargo-deny (pinned by version and SHA-256, like gitleaks in ci.yml), RustSec,
#         ignore list with reasons and dates in deny.toml; then the crates vendored under
#         src-tauri/vendor, which cargo-deny skips (scripts/vendored-advisories.mjs: bson,
#         #619 until #671; mongodb, #770 until #777). Needs the runner's cargo and node.
#   npm:  pnpm audit --prod (the lockfile alone), ignore list in pnpm-workspace.yaml
#         (auditConfig.ignoreGhsas), pnpm must be on the PATH.
# Needs no token.
set -uo pipefail

CARGO_DENY_VERSION=0.22.3
CARGO_DENY_SHA256=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c

MODE="${MODE:-enforce}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT" || exit 1

# A result that is not green: an error in enforce mode, a warning otherwise.
bad() {
  local title="$1" text="$2"
  if [[ "$MODE" == enforce ]]; then
    echo "::error title=$title::$text"
    return 1
  fi
  echo "::warning title=$title::$text (not enforced here: this change does not touch the dependency files)"
  return 0
}

rust() {
  local dir tarball out
  dir="$(mktemp -d)"
  tarball="cargo-deny-${CARGO_DENY_VERSION}-x86_64-unknown-linux-musl.tar.gz"
  curl -fsSL --retry 3 --connect-timeout 10 --max-time 60 --proto '=https' --proto-redir '=https' \
    -o "$dir/$tarball" "https://github.com/EmbarkStudios/cargo-deny/releases/download/${CARGO_DENY_VERSION}/$tarball" \
    || { bad "cargo-deny download failed" "github.com not reachable: rerun the job"; return; }
  echo "$CARGO_DENY_SHA256  $dir/$tarball" | sha256sum --check --strict - || { echo "::error::cargo-deny download does not match its pinned SHA-256"; return 1; }
  tar -xzf "$dir/$tarball" -C "$dir" --strip-components=1 "cargo-deny-${CARGO_DENY_VERSION}-x86_64-unknown-linux-musl/cargo-deny" || return 1
  # Fetching the RustSec database first tells "unreachable" from "findings" (the check below reuses the fresh copy).
  "$dir/cargo-deny" --manifest-path src-tauri/Cargo.toml fetch db \
    || { bad "RustSec database not reachable" "cargo-deny could not fetch the advisory database: rerun the job"; return; }
  out="$("$dir/cargo-deny" --manifest-path src-tauri/Cargo.toml check advisories 2>&1)"
  local code=$?
  echo "$out"
  local status=0
  if [[ $code -ne 0 ]]; then
    bad "Rust advisories" "$(grep -cE '^error\[' <<<"$out") advisory finding(s) in src-tauri/Cargo.lock (see the log; fix them or list them in deny.toml with a reason and a date)" || status=1
  fi
  vendored || status=1
  return "$status"
}

# The crates copied under src-tauri/vendor (#619, #770) are path dependencies: cargo-deny does not
# match them against RustSec. scripts/vendored-advisories.mjs reads the database it just
# fetched (default db-path, $CARGO_HOME/advisory-dbs) for advisories covering their version.
# Goes away with the last vendored crate (#671, #777).
vendored() {
  local db out
  db="$(find "${CARGO_HOME:-$HOME/.cargo}/advisory-dbs" -mindepth 1 -maxdepth 1 -type d -name 'advisory-db-*' 2>/dev/null | head -n 1)"
  if [[ -z "$db" ]] || ! command -v node >/dev/null; then
    bad "Vendored crates' advisories" "no RustSec database or no node to read it: rerun the job"
    return
  fi
  out="$(node scripts/vendored-advisories.mjs "$db" 2>&1)"
  case $? in
    0) echo "$out" ;;
    1) echo "$out"
       bad "Rust advisories (vendored crates)" "$(grep -c '^RUSTSEC-' <<<"$out") RustSec advisory(ies) cover a crate vendored under src-tauri/vendor, which cargo-deny does not check (see the log; port the fix to the copy)" ;;
    *) echo "$out"
       bad "Vendored crates' advisories" "the RustSec database or deny.toml could not be read, or the database is incomplete (see the log): rerun the job" ;;
  esac
}

npm() {
  local out code
  out="$(pnpm audit --prod 2>&1)"
  code=$?
  echo "$out"
  if [[ $code -eq 0 ]]; then return 0; fi
  if grep -qE 'vulnerabilit(y|ies) found' <<<"$out"; then
    bad "npm advisories" "pnpm audit --prod found vulnerabilities in pnpm-lock.yaml (see the log; fix them or list the GHSA ids in pnpm-workspace.yaml auditConfig with a reason and a date)"
  else
    bad "npm audit registry not reachable" "pnpm audit could not get an answer from the registry: rerun the job"
  fi
}

case "${1:-}" in
  rust) rust ;;
  npm) npm ;;
  *) echo "usage: MODE=enforce|warn $0 rust|npm" >&2; exit 2 ;;
esac
