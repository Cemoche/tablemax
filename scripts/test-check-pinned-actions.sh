#!/usr/bin/env bash
# Tests scripts/check-pinned-actions.sh on fake workflow trees. Usage: bash scripts/test-check-pinned-actions.sh
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failures=0
ok() { echo "ok   - $1"; }
fail() { echo "FAIL - $1"; failures=$((failures + 1)); }
SHA=0123456789abcdef0123456789abcdef01234567

# expect_result <name> <exit code wanted> <uses line>
expect_result() {
  local d="$TMP/$1"
  mkdir -p "$d/workflows"
  printf 'jobs:\n  j:\n    steps:\n%s\n' "$3" >"$d/workflows/w.yml"
  bash "$ROOT/scripts/check-pinned-actions.sh" "$d" >/dev/null 2>&1
  [[ $? -eq $2 ]] && ok "$1" || fail "$1"
}

expect_result sha_with_comment 0 "      - uses: actions/checkout@$SHA # v7.0.1"
expect_result sha_without_comment 0 "      - uses: actions/checkout@$SHA"
expect_result sha_without_dash 0 "        uses: actions/cache@$SHA # v6.1.0"
expect_result local_action 0 "      - uses: ./.github/actions/setup"
expect_result reusable_workflow_sha 0 "      - uses: o/r/.github/workflows/x.yml@$SHA # v1"
expect_result tag 1 "      - uses: actions/checkout@v7"
expect_result branch 1 "      - uses: dtolnay/rust-toolchain@master"
expect_result short_sha 1 "      - uses: actions/checkout@${SHA:0:12}"
expect_result sha_upper 1 "      - uses: actions/checkout@${SHA^^}"
expect_result no_ref 1 "      - uses: actions/checkout"
expect_result docker 1 "      - uses: docker://alpine:3"
expect_result tag_hidden_by_comment 1 "      - uses: actions/checkout@v7 # $SHA"
expect_result reusable_workflow_tag 1 "      - uses: o/r/.github/workflows/x.yml@v1"
expect_result quoted_tag 1 "      - uses: 'actions/checkout@v7'"

mkdir -p "$TMP/composite/actions/a"
printf 'runs:\n  using: composite\n  steps:\n    - uses: actions/checkout@v7\n' >"$TMP/composite/actions/a/action.yml"
bash "$ROOT/scripts/check-pinned-actions.sh" "$TMP/composite" >/dev/null 2>&1 && fail "composite action is scanned" || ok "composite action is scanned"

bash "$ROOT/scripts/check-pinned-actions.sh" >/dev/null 2>&1 && ok "the repository's own workflows are pinned" || fail "the repository's own workflows are pinned"

[[ "$failures" -eq 0 ]] && echo "all passed" || { echo "$failures failed"; exit 1; }
