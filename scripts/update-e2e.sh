#!/usr/bin/env bash
# End-to-end update test (.github/workflows/update-e2e.yml): an old debug build of TableMax
# finds, downloads, verifies and installs a new one from a local signed feed, then restarts
# as the new version. The app side is the debug-only hook src-tauri/src/updates/e2e.rs
# (TABLEMAX_UPDATE_E2E=1: `started <version>` and every outcome in
# <app_data_dir>/update-e2e.log). Test keys are made at run time and never committed; the
# feed is served on http://127.0.0.1:8765 by a python3 http.server started on the host (the
# runner) for the duration of a run-appimage* command, and the test container uses the host
# network to reach it: the container installs no python3 (a package the Ubuntu mirrors have
# served inconsistently).
#
#   key <dir>
#       a throwaway key pair without password: <dir>/e2e.key and <dir>/e2e.key.pub
#   overlay <version> <pubkey-file>
#       prints the --config overlay of an e2e build: the version, the public key and the one
#       endpoint http://127.0.0.1:8765/latest.json (dangerousInsecureTransportProtocol: the
#       feed is plain HTTP on loopback). Never written into the repository.
#   build <version> <bundle> <out-dir> <pubkey-file>
#       `tauri build --debug --bundles <bundle>` (debug assertions, no debug info) with that
#       overlay (written to $RUNNER_TEMP or a temporary directory), then copies the package of
#       <version> into <out-dir>
#   feed <version> <dir> <key-file>
#       <dir> holds TableMax_<version>_amd64.AppImage: adds stand-in files for the other
#       platforms (this test reads the AppImage entry only), signs everything with the key
#       (scripts/release-updater.sh sign, as a release does), and writes <dir>/latest.json
#       (release-updater.sh manifest) whose URLs point at http://127.0.0.1:8765. The
#       signature is checked by the app itself (minisign, for release-updater.sh verify, is
#       not packaged for Ubuntu 22.04, where the builds run)
#   run-appimage <old.AppImage> <feed-dir> <expected-version> <timeout-seconds>
#       in a clean ubuntu:24.04 container (as release-smoke.sh appimage: Xvfb, empty HOME,
#       desktop libraries only; the container shares the host network), starts the old AppImage
#       with TABLEMAX_UPDATE_E2E=1 and waits for `started <expected-version>` in the log, then
#       for the restarted app's `up to date`; the AppImage file must then be the new one
#   run-appimage-refused <old.AppImage> <feed-dir> <refused-version> <timeout-seconds>
#       the same with a feed the app must refuse: waits for an `error:` line that names the
#       signature, no `started <refused-version>`, the AppImage file unchanged, and the old
#       app still running
#
# Exit: 0 passed, 1 failed (the log and the app's output are printed), 2 usage.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SELF="$ROOT/scripts/update-e2e.sh"
UPDATER="$ROOT/scripts/release-updater.sh"
PORT=8765
FEED_URL="http://127.0.0.1:$PORT"
IMAGE="ubuntu:24.04"
# What every Linux desktop provides and AppImages leave to the host: the list of
# release-smoke.sh (DESKTOP_LIBS), plus what this test needs (Xvfb, ca-certificates: the updater's HTTP client is not built without system root certificates).
DESKTOP_LIBS="libx11-6 libx11-xcb1 libxcb1 libwayland-client0 libfontconfig1 libfreetype6
  libharfbuzz0b libfribidi0 libexpat1 libdrm2 libgbm1 libegl1 libgl1"

usage() {
  sed -n '2,/^# Exit:/p' "$0" >&2
  exit 2
}

die() {
  echo "error: $*" >&2
  exit 1
}

check_version() {
  [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "'$1' is not a version"
}

tauri_cli() {
  local cli="$ROOT/node_modules/.bin/tauri"
  [[ -x "$cli" ]] || die "no Tauri CLI at $cli (pnpm install --frozen-lockfile first)"
  printf '%s\n' "$cli"
}

cmd_key() {
  [[ $# -eq 1 ]] || usage
  local dir="$1" cli
  cli="$(tauri_cli)"
  mkdir -p "$dir"
  rm -f "$dir/e2e.key" "$dir/e2e.key.pub"
  # The CLI prints the private key: not shown (a throwaway key, but no log shows a key).
  if ! "$cli" signer generate --ci -p "" -w "$dir/e2e.key" >/dev/null 2>&1 || [[ ! -s "$dir/e2e.key.pub" ]]; then
    die "tauri signer generate failed"
  fi
  echo "ok   test key pair in $dir (e2e.key, e2e.key.pub)"
}

cmd_overlay() {
  [[ $# -eq 2 ]] || usage
  local version="$1" pubkey_file="$2"
  check_version "$version"
  [[ -s "$pubkey_file" ]] || die "no such public key file: $pubkey_file"
  jq -n --arg version "$version" --arg pubkey "$(tr -d '\n' <"$pubkey_file")" --arg url "$FEED_URL/latest.json" \
    '{version: $version, plugins: {updater: {pubkey: $pubkey, endpoints: [$url], dangerousInsecureTransportProtocol: true}}}'
}

cmd_build() {
  [[ $# -eq 4 ]] || usage
  local version="$1" bundle="$2" out="$3" pubkey_file="$4" cli tmp overlay dir found=0 file
  check_version "$version"
  [[ "$bundle" =~ ^[a-z]+$ ]] || die "'$bundle' is not a bundle name (appimage, nsis, app…)"
  cli="$(tauri_cli)"
  tmp="${RUNNER_TEMP:-}"
  [[ -n "$tmp" ]] || tmp="$(mktemp -d)"
  overlay="$tmp/update-e2e-$version.json"
  cmd_overlay "$version" "$pubkey_file" >"$overlay"
  # A debug build (debug assertions on: the hook is compiled in) without debug info, so the
  # package stays under the app's download cap (updates::MAX_DOWNLOAD_BYTES).
  (cd "$ROOT" && CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_STRIP=debuginfo \
    "$cli" build --debug --bundles "$bundle" --config "$overlay")
  # shellcheck disable=SC2012 # a size for the log
  ls -lh "$ROOT/src-tauri/target/debug/bundle/$bundle" | sed 's/^/  /'
  dir="$ROOT/src-tauri/target/debug/bundle/$bundle"
  mkdir -p "$out"
  while IFS= read -r -d '' file; do
    cp -- "$file" "$out/"
    echo "ok   built $(basename -- "$file")"
    found=1
  done < <(find "$dir" -maxdepth 1 -type f -name "*_${version}_*" -print0)
  [[ $found -eq 1 ]] || die "the build left no package of $version in $dir"
}

cmd_feed() {
  [[ $# -eq 3 ]] || usage
  local version="$1" dir="$2" key="$3" name files=()
  check_version "$version"
  [[ -f "$dir/TableMax_${version}_amd64.AppImage" ]] || die "$dir has no TableMax_${version}_amd64.AppImage"
  [[ -s "$key" && -s "$key.pub" ]] || die "no key pair at $key and $key.pub"
  for name in "TableMax_${version}_amd64.deb" "TableMax_${version}_x64-setup.exe" "TableMax_${version}_universal.app.tar.gz"; do
    printf 'stand-in: the Linux update test reads the AppImage entry only\n' >"$dir/$name"
  done
  files=("$dir/TableMax_${version}_amd64.AppImage" "$dir/TableMax_${version}_amd64.deb"
    "$dir/TableMax_${version}_x64-setup.exe" "$dir/TableMax_${version}_universal.app.tar.gz")
  TAURI_SIGNING_PRIVATE_KEY="$(cat -- "$key")" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" \
    bash "$UPDATER" sign "$version" "${files[@]}"
  printf 'TableMax %s, update test build.\n' "$version" >"$dir/notes.txt"
  bash "$UPDATER" manifest "$version" "$dir/notes.txt" "$FEED_URL" "$dir" >"$dir/latest.json.tmp"
  mv -- "$dir/latest.json.tmp" "$dir/latest.json"
  jq -e --arg url "$FEED_URL/TableMax_${version}_amd64.AppImage" \
    '.platforms["linux-x86_64-appimage"].url == $url' "$dir/latest.json" >/dev/null ||
    die "latest.json does not point at the local AppImage"
  echo "ok   feed of $version in $dir (latest.json → $FEED_URL)"
}

FEED_PID=""
stop_feed() {
  [[ -z "$FEED_PID" ]] || kill "$FEED_PID" 2>/dev/null || true
  FEED_PID=""
}

# Host side: the container, with the old AppImage, the feed and this script mounted read-only.
run_container() { # $1 = mode (positive|refused), $2 = old AppImage, $3 = feed dir, $4 = version, $5 = timeout
  local mode="$1" file="$2" feed="$3" version="$4" seconds="$5" dir name libs i status
  [[ -f "$file" ]] || die "no such file: $file"
  [[ -f "$feed/latest.json" ]] || die "$feed has no latest.json (run feed first)"
  check_version "$version"
  [[ "$seconds" =~ ^[0-9]+$ ]] || die "'$seconds' is not a number of seconds"
  dir="$(cd "$(dirname -- "$file")" && pwd)"
  name="$(basename -- "$file")"
  feed="$(cd "$feed" && pwd)"
  libs="${DESKTOP_LIBS//$'\n'/ }"
  # The feed is served from the host, on loopback; the container shares the host network.
  python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$feed" >/tmp/update-e2e-feed.log 2>&1 &
  FEED_PID=$!
  trap 'stop_feed' EXIT
  for i in $(seq 50); do
    if (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null; then break; fi
    kill -0 "$FEED_PID" 2>/dev/null || { cat /tmp/update-e2e-feed.log >&2; die "the feed server did not start"; }
    [[ $i -lt 50 ]] || die "the feed server did not start"
    sleep 0.2
  done
  status=0
  docker run --rm --network host -v "$dir:/pkg:ro" -v "$feed:/feed:ro" -v "$SELF:/e2e.sh:ro" "$IMAGE" bash -euo pipefail -c "
    export DEBIAN_FRONTEND=noninteractive
    # A mirror can be mid-sync: retry the install up to 3 times.
    for attempt in 1 2 3; do
      if apt-get update -qq && apt-get install -y -qq --no-install-recommends xvfb xauth ca-certificates $libs >/dev/null; then break; fi
      [[ \$attempt -lt 3 ]] || { echo 'apt-get failed 3 times' >&2; exit 1; }
      sleep 10
    done
    cp '/pkg/$name' /tmp/app.AppImage
    bash /e2e.sh run-here '$mode' /tmp/app.AppImage /feed '$version' '$seconds'
  " || status=$?
  stop_feed
  return "$status"
}

# Inside the container (the feed is served by the host: see run_container).
cmd_run_here() {
  [[ $# -eq 5 ]] || usage
  local mode="$1" app="$2" feed="$3" version="$4" seconds="$5"
  local home log="" pid i before after deadline status=0
  chmod +x "$app"
  before="$(sha256sum "$app" | cut -d' ' -f1)"
  home="$(mktemp -d)"
  Xvfb :99 -screen 0 1280x800x24 -nolisten tcp >/tmp/xvfb.log 2>&1 &
  sleep 1
  # Not under xvfb-run: the old app ends when it restarts, and the new one needs the display.
  DISPLAY=:99 HOME="$home" XDG_DATA_HOME="$home/.local/share" XDG_CONFIG_HOME="$home/.config" \
    XDG_CACHE_HOME="$home/.cache" APPIMAGE_EXTRACT_AND_RUN=1 GDK_BACKEND=x11 \
    WEBKIT_DISABLE_DMABUF_RENDERER=1 TABLEMAX_UPDATE_E2E=1 \
    "$app" >/tmp/app.log 2>&1 &
  pid=$!
  deadline=$((SECONDS + seconds))

  found_log() {
    [[ -n "$log" ]] || log="$(find "$home" -name update-e2e.log -print -quit 2>/dev/null || true)"
    [[ -n "$log" && -f "$log" ]]
  }
  has_line() { found_log && grep -q -- "$1" "$log"; }
  report() {
    echo "--- update-e2e.log"
    if found_log; then cat "$log"; else echo "(none)"; fi
    echo "--- app output (last 60 lines)"
    tail -60 /tmp/app.log || true
  }

  if [[ "$mode" == positive ]]; then
    until has_line "^started $version\$"; do
      if has_line '^error: '; then echo "FAIL the old version logged an error"; report; return 1; fi
      if [[ $SECONDS -ge $deadline ]]; then echo "FAIL no 'started $version' within ${seconds}s"; report; return 1; fi
      sleep 1
    done
    echo "ok   the old version installed $version and restarted as it"
    until has_line '^up to date$'; do
      if [[ $SECONDS -ge $deadline ]]; then echo "FAIL the restarted $version did not finish its check"; report; return 1; fi
      sleep 1
    done
    after="$(sha256sum "$app" | cut -d' ' -f1)"
    if [[ "$after" != "$(sha256sum "$feed/TableMax_${version}_amd64.AppImage" | cut -d' ' -f1)" ]]; then
      echo "FAIL the AppImage file is not the $version of the feed"; status=1
    else
      echo "ok   the AppImage file is now the $version of the feed"
    fi
  else
    until has_line '^error: '; do
      if has_line "^started $version\$"; then echo "FAIL $version was installed from a feed signed by another key"; report; return 1; fi
      if [[ $SECONDS -ge $deadline ]]; then echo "FAIL no error logged within ${seconds}s"; report; return 1; fi
      sleep 1
    done
    sleep 5
    if ! grep '^error: ' "$log" | grep -qi signature; then echo "FAIL the error does not name the signature"; status=1; fi
    if grep -q "^started $version\$" "$log"; then echo "FAIL $version started"; status=1; fi
    after="$(sha256sum "$app" | cut -d' ' -f1)"
    if [[ "$after" != "$before" ]]; then echo "FAIL the AppImage file was replaced"; status=1; fi
    if ! kill -0 "$pid" 2>/dev/null; then echo "FAIL the old app is no longer running"; status=1; fi
    [[ $status -ne 0 ]] || echo "ok   the update signed by another key was refused, the old app runs on unchanged"
  fi
  report
  return "$status"
}

cmd="${1:-}"
[[ $# -gt 0 ]] && shift
case "$cmd" in
  key) cmd_key "$@" ;;
  overlay) cmd_overlay "$@" ;;
  build) cmd_build "$@" ;;
  feed) cmd_feed "$@" ;;
  run-appimage) [[ $# -eq 4 ]] || usage; run_container positive "$@" ;;
  run-appimage-refused) [[ $# -eq 4 ]] || usage; run_container refused "$@" ;;
  run-here) cmd_run_here "$@" ;;
  *) usage ;;
esac
