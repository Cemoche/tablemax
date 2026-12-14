#!/usr/bin/env bash
# Tests scripts/ci-apt-guard.sh on a fake sources directory: third-party .list and .sources files
# are disabled, Ubuntu's own stay, and the wrapped command is retried. Usage: bash scripts/test-ci-apt-guard.sh
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failures=0
ok() { echo "ok   - $1"; }
fail() { echo "FAIL - $1"; failures=$((failures + 1)); }

export APT_SOURCES_DIR="$TMP/sources.list.d" APT_GUARD_SUDO="" APT_GUARD_PAUSE=0
mkdir -p "$APT_SOURCES_DIR"
for n in ubuntu.sources microsoft-prod.list azure-cli.sources google-chrome.list; do : >"$APT_SOURCES_DIR/$n"; done

bash "$ROOT/scripts/ci-apt-guard.sh" >/dev/null
[[ -f "$APT_SOURCES_DIR/ubuntu.sources" ]] && ok "ubuntu's own source stays" || fail "ubuntu's own source stays"
left=$(ls "$APT_SOURCES_DIR" | grep -vc '^ubuntu.sources$\|\.disabled$')
[[ "$left" == 0 ]] && ok "third-party .list and .sources are disabled" || fail "third-party sources left: $left"
bash "$ROOT/scripts/ci-apt-guard.sh" >/dev/null && ok "second run is a no-op" || fail "second run is a no-op"

echo 0 >"$TMP/n"
cat >"$TMP/flaky.sh" <<'EOS'
n=$(( $(cat "$1") + 1 )); echo "$n" >"$1"; [[ "$n" -ge "$2" ]]
EOS
bash "$ROOT/scripts/ci-apt-guard.sh" -- bash "$TMP/flaky.sh" "$TMP/n" 3 >/dev/null 2>&1 && [[ "$(cat "$TMP/n")" == 3 ]] \
  && ok "a command failing twice passes on the third try" || fail "retry to success"
echo 0 >"$TMP/n"
bash "$ROOT/scripts/ci-apt-guard.sh" -- bash "$TMP/flaky.sh" "$TMP/n" 9 >/dev/null 2>&1 && fail "a command failing always must fail" \
  || { [[ "$(cat "$TMP/n")" == 3 ]] && ok "gives up after 3 tries" || fail "tries count"; }

(( failures == 0 )) || { echo "$failures failure(s)"; exit 1; }
echo "all passed"
