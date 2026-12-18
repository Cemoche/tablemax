#!/usr/bin/env bash
# Tests scripts/ci-apt-install.sh in container mode (no sudo) with a fake apt-get: a first try that
# fails (mirror mid-sync, 404) falls back to archive.ubuntu.com and is retried; a mirror that never
# recovers fails the script. Usage: bash scripts/test-ci-apt-install.sh
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failures=0
ok() { echo "ok   - $1"; }
fail() { echo "FAIL - $1"; failures=$((failures + 1)); }

mkdir -p "$TMP/bin" "$TMP/sources.list.d"
# Fake apt-get: logs every call; `install --download-only` fails while $TMP/fail-downloads > 0
# (the counter goes down by one per failed download), and while the sources still name the
# security mirror when $TMP/need-archive exists.
cat >"$TMP/bin/apt-get" <<'EOS'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_APT_LOG"
case "$*" in
  *--download-only*)
    if [[ -f "$FAKE_APT_DIR/need-archive" ]] && grep -q security.ubuntu.com "$APT_SOURCES_DIR/ubuntu.sources"; then exit 100; fi
    n=$(cat "$FAKE_APT_DIR/fail-downloads" 2>/dev/null || echo 0)
    if (( n > 0 )); then echo $((n - 1)) >"$FAKE_APT_DIR/fail-downloads"; exit 100; fi ;;
esac
exit 0
EOS
chmod +x "$TMP/bin/apt-get"

export PATH="$TMP/bin:$PATH" FAKE_APT_LOG="$TMP/log" FAKE_APT_DIR="$TMP"
export APT_INSTALL_SUDO="" APT_GUARD_SUDO="" APT_INSTALL_PAUSE=0 APT_GUARD_PAUSE=0
export APT_MIRRORS_FILE="$TMP/apt-mirrors.txt" APT_SOURCES_DIR="$TMP/sources.list.d" APT_SOURCES_LIST="$TMP/sources.list"
reset() {
  : >"$TMP/log"; : >"$APT_MIRRORS_FILE"; rm -f "$TMP/need-archive"; echo 0 >"$TMP/fail-downloads"
  printf 'URIs: http://archive.ubuntu.com/ubuntu/\nURIs: http://security.ubuntu.com/ubuntu/\n' >"$APT_SOURCES_DIR/ubuntu.sources"
  echo 'deb http://security.ubuntu.com/ubuntu noble-security main' >"$APT_SOURCES_LIST"
}
run() { bash "$ROOT/scripts/ci-apt-install.sh" "$@" >"$TMP/out" 2>&1; }

reset
run xvfb && grep -q '^install -y --no-install-recommends xvfb$' "$TMP/log" \
  && ! grep -q archive "$TMP/out" && grep -q security.ubuntu.com "$APT_SOURCES_DIR/ubuntu.sources" \
  && ok "a healthy mirror installs at once, sources untouched" || fail "healthy mirror"

reset; echo 1 >"$TMP/fail-downloads"
run xvfb && grep -q 'retrying on archive.ubuntu.com' "$TMP/out" && [[ "$(grep -c -- '--download-only' "$TMP/log")" == 2 ]] \
  && ok "one failed download is retried (404 mid-sync)" || fail "one failed download retried"

reset; touch "$TMP/need-archive"
run xvfb && ! grep -q security.ubuntu.com "$APT_SOURCES_DIR/ubuntu.sources" "$APT_SOURCES_LIST" \
  && grep -q 'archive.ubuntu.com' "$APT_SOURCES_LIST" \
  && ok "the fallback moves the image's sources to archive.ubuntu.com" || fail "fallback rewrites sources"

reset; echo 2 >"$TMP/fail-downloads"
run xvfb && ok "two failures are still absorbed (third try)" || fail "third try"

reset; echo 99 >"$TMP/fail-downloads"
run xvfb && fail "a mirror that never recovers must fail" || ok "a mirror that never recovers fails after bounded tries"
[[ "$(grep -c -- '--download-only' "$TMP/log")" == 3 ]] && ok "bounded at three download attempts" || fail "bounded attempts"
run && fail "no package is a usage error" || ok "no package is a usage error"

(( failures == 0 )) && echo "all passed" || { echo "$failures failed"; exit 1; }
