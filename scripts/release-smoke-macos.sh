#!/usr/bin/env bash
# Smoke test for the macOS DMG (used by .github/workflows/release.yml, job smoke-macos).
# Usage: bash scripts/release-smoke-macos.sh <TableMax_<v>_universal.dmg> <version> [seconds] [screenshot.png]
#
# A gate: one line per check, "ok   ...", "FAIL ..." or "info ..." (as scripts/release-smoke.sh
# and scripts/release-smoke-windows.ps1), then exit code 0 when every check passed, 1 otherwise
# (2: usage). A check that cannot run prints FAIL: nothing is skipped silently.
# 1. The DMG is attached read-only (hdiutil, no Finder window) and must hold TableMax.app and
#    the Applications link, nothing else (hidden Finder files aside); the app is copied out
#    (ditto, under $RUNNER_TEMP or $TMPDIR) and the image detached.
# 2. The app before it runs: Info.plist (version = <version>, identifier, minimum macOS); the
#    signature is valid (codesign --verify --deep --strict, every architecture) and ad hoc;
#    the executable is universal, arm64 and x86_64, two different slices, each built for
#    macOS 13.3 (vtool, or otool -l when vtool is missing) and linked to system libraries only
#    (/System/Library, /usr/lib), without LC_RPATH outside them; no other Mach-O file in the
#    bundle.
# 3. Gatekeeper, recorded for the README (info lines, not checks): what spctl says of the app
#    as built (never downloaded, so without the quarantine attribute) and of a copy carrying
#    the quarantine attribute a browser download sets.
# 4. Only when 1 and 2 passed: the app is opened (`open`, like a double click); a window
#    within 30 s (the app builds it hidden and shows it when its page script starts, or after
#    its SHOW_FALLBACK, #804; System Events, which needs the Accessibility permission GitHub's macOS
#    runners give osascript); its stdout and stderr in the files read below (lsof); still
#    running <seconds> (default 20) later; screenshot
#    (screencapture); AppleScript `quit` -> the process ends within 10 s (an Apple event,
#    which goes through close_gate since #526, terminate.rs). app.db exists. Second launch:
#    the menu item "Quit TableMax" (ours, which menu.rs sends through close_gate) -> the
#    process ends before close_gate's 2 s fallback, or later with close_gate's "answered its
#    close request" line on its stderr (a warning: the runner was slow, #607). Neither launch's stderr may hold
#    close_gate's "closed by the fallback" line: the page answered both flush requests
#    (whether it wrote anything, and the pending-changes question, are not visible here). The quarantined copy is opened as a user would: whether macOS
#    showed its window and the texts of the dialogs on screen are recorded (info), with a
#    second screenshot.
#    A launch that close_gate's fallback closed (its stderr line) is tried once more, with an
#    info line for the first attempt; the retry falling back too fails. Since #795 that
#    fallback closes only a window whose page script did not run at the close request (a
#    blank webview); a page that runs and does not answer is never closed unasked (the app
#    asks its user natively after close_gate's UNRESPONSIVE_BOUND), so its quit does not end
#    the process and fails the check above.
#    Last: no crash report in ~/Library/Logs/DiagnosticReports, no Rust panic in the output.
# 5. The README's `xattr -dr com.apple.quarantine` removes the attribute from the copy.
# Processes it started are stopped on the way out; the data directory is left in place.
set -uo pipefail

PRODUCT=TableMax                      # productName in src-tauri/tauri.conf.json
IDENTIFIER=io.github.cemoche.tablemax # identifier: names the data directory
MIN_MACOS=13.3                        # bundle.macOS.minimumSystemVersion, tauri.macos.conf.json
QUIT_ITEM="Quit TableMax"             # labels.quit in src/lib/macos-menu.json
CLOSE_FALLBACK=2                      # seconds: CLOSE_FALLBACK in src-tauri/src/close_gate.rs
READY_TIMEOUT="${TABLEMAX_SMOKE_READY_TIMEOUT:-60}" # seconds after open for the page script's stderr line (#607)
READY_WARN_AFTER=20                   # later than this: a warning annotation (a slow first start)
SHOW_FALLBACK=10                      # seconds: SHOW_FALLBACK in src-tauri/src/window_show.rs (WINDOW_TIMEOUT stays above it)
WINDOW_TIMEOUT=30
EXIT_TIMEOUT=10
GATEKEEPER_WAIT=20
# Hidden entries the disk image tools and Finder may leave at the root of a DMG.
DMG_HIDDEN_OK=".DS_Store .VolumeIcon.icns .background .fseventsd .Trashes .Spotlight-V100 .TemporaryItems .journal .journal_info_block"

FAILURES=0
ok() { printf 'ok   %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*"; FAILURES=$((FAILURES + 1)); }
info() { printf 'info %s\n' "$*"; }
usage() {
  echo "Usage: bash scripts/release-smoke-macos.sh <TableMax_<v>_universal.dmg> <version> [seconds] [screenshot.png]" >&2
  exit 2
}
# Text on one line, for a FAIL or info line.
one_line() { printf '%s' "$1" | tr '\n' ' ' | sed -e 's/  */ /g' -e 's/ $//'; }
# A tool's output under an info line.
quote() { sed 's/^/     | /'; }

# Seconds since the epoch, with a fraction when the shell or perl gives one.
now() {
  if [[ -n "${EPOCHREALTIME:-}" ]]; then printf '%s\n' "${EPOCHREALTIME/,/.}"
  elif command -v perl >/dev/null 2>&1; then perl -MTime::HiRes=time -e 'printf "%.3f\n", time'
  else date +%s; fi
}
since() { awk -v a="$1" -v b="$(now)" 'BEGIN { printf "%.2f", b - a }'; }
less_than() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a + 0 < b + 0) }'; }

# bounded <seconds> <command...>: runs it and stops it after <seconds> (exit 124, like
# timeout(1), which macOS does not have).
bounded() {
  local limit="$1" pid ticks=0
  shift
  "$@" &
  pid=$!
  while kill -0 "$pid" 2>/dev/null; do
    if ((ticks >= limit * 20)); then
      kill "$pid" 2>/dev/null; sleep 0.2; kill -9 "$pid" 2>/dev/null
      wait "$pid" 2>/dev/null
      return 124
    fi
    sleep 0.05
    ticks=$((ticks + 1))
  done
  wait "$pid"
}

# version_eq <a> <b>: the same dotted number, a missing part being 0 (13.3 = 13.3.0).
version_eq() {
  local dotted='^[0-9]+(\.[0-9]+)*$'
  [[ "$1" =~ $dotted && "$2" =~ $dotted ]] || return 1
  awk -v a="$1" -v b="$2" 'BEGIN {
    na = split(a, x, "."); nb = split(b, y, "."); n = na > nb ? na : nb
    for (i = 1; i <= n; i++) if ((x[i] + 0) != (y[i] + 0)) exit 1
    exit 0
  }'
}

is_system_path() { case "$1" in /System/Library/* | /usr/lib/*) return 0 ;; *) return 1 ;; esac; }

is_macho() { # thin (32/64-bit, either byte order) or universal
  case "$(od -An -tx1 -N4 "$1" 2>/dev/null | tr -d ' \n')" in
    cffaedfe | cefaedfe | feedfacf | feedface | cafebabe | cafebabf) return 0 ;;
  esac
  return 1
}

# PIDs of the processes whose command line holds <text> (a path: compared as text, not as a
# pattern; it travels in the environment so that awk's own command line does not hold it).
pids_of() {
  ps -A -o pid= -o args= 2>/dev/null | TEXT="$1" awk 'index($0, ENVIRON["TEXT"]) { print $1 }'
}
alive() { # a live process, not a zombie
  kill -0 "$1" 2>/dev/null || return 1
  case "$(ps -o stat= -p "$1" 2>/dev/null)" in Z*) return 1 ;; esac
  return 0
}
# wait_gone <pid> <start> <limit>: polls until the process ends or <limit> seconds after
# <start>; prints the seconds since <start>; exit 1 when it is still running.
wait_gone() {
  while alive "$1"; do
    if ! less_than "$(since "$2")" "$3"; then since "$2"; return 1; fi
    sleep 0.05
  done
  since "$2"
}
stop() { # stops a process this script started
  alive "$1" || return 0
  kill "$1" 2>/dev/null
  wait_gone "$1" "$(now)" 5 >/dev/null || kill -9 "$1" 2>/dev/null
}

plist_value() { plutil -extract "$1" raw -o - "$APP/Contents/Info.plist" 2>/dev/null; }

slice_minos() { # prints "<minos> <tool>" for a thin Mach-O file
  local out v
  if command -v vtool >/dev/null 2>&1; then
    out="$(vtool -show-build "$1" 2>/dev/null)"
    v="$(awk '$1 == "minos" { print $2; exit }' <<<"$out")"
    if [[ -n "$v" ]]; then echo "$v vtool"; return 0; fi
  fi
  if command -v otool >/dev/null 2>&1; then
    out="$(otool -l "$1" 2>/dev/null)"
    v="$(awk '$1 == "cmd" { cmd = $2 }
      cmd == "LC_BUILD_VERSION" && $1 == "minos" { print $2; exit }
      cmd == "LC_VERSION_MIN_MACOSX" && $1 == "version" { print $2; exit }' <<<"$out")"
    if [[ -n "$v" ]]; then echo "$v otool"; return 0; fi
  fi
  return 1
}

assess() { # what Gatekeeper's policy says of an app (recorded, not judged)
  local out rc
  out="$(bounded 60 spctl --assess --type execute -vv "$1" 2>&1)"
  rc=$?
  info "spctl --assess --type execute, $2: $(one_line "$out") (exit $rc)"
}

# --- 1. the DMG --------------------------------------------------------------------------

detach() {
  local i
  for i in 1 2 3; do
    if bounded 60 hdiutil detach "$MNT" >/dev/null 2>&1; then ATTACHED=0; return 0; fi
    sleep 2
  done
  bounded 60 hdiutil detach -force "$MNT" >/dev/null 2>&1 && ATTACHED=0
  [[ $ATTACHED -eq 0 ]]
}

attach_and_copy() {
  local out rc entry kind visible="" unexpected="" has_app=0 has_link=0
  out="$(bounded 120 hdiutil attach -nobrowse -readonly -noautoopen -mountpoint "$MNT" "$DMG" 2>&1)"
  rc=$?
  if [[ $rc -ne 0 ]]; then fail "hdiutil attach $DMG_NAME exited with $rc: $(one_line "$out")"; return 1; fi
  ATTACHED=1
  ok "$DMG_NAME attached read-only ($(wc -c <"$DMG" | tr -d ' ') bytes)"

  while IFS= read -r entry; do
    [[ -n "$entry" ]] || continue
    if [[ -L "$MNT/$entry" ]]; then kind="link to $(readlink "$MNT/$entry")"
    elif [[ -d "$MNT/$entry" ]]; then kind=directory
    else kind="file, $(wc -c <"$MNT/$entry" | tr -d ' ') bytes"; fi
    info "the DMG holds $entry ($kind)"
    case "$entry" in
      "$PRODUCT.app") [[ -d "$MNT/$entry" && ! -L "$MNT/$entry" ]] && has_app=1 ;;
      Applications) [[ -L "$MNT/$entry" && "$(readlink "$MNT/$entry")" == /Applications ]] && has_link=1 ;;
      .*) case " $DMG_HIDDEN_OK " in *" $entry "*) ;; *) unexpected="$unexpected $entry" ;; esac ;;
      *) unexpected="$unexpected $entry" ;;
    esac
  done < <(ls -A "$MNT")
  [[ $has_app -eq 1 ]] || fail "the DMG holds no $PRODUCT.app"
  [[ $has_link -eq 1 ]] || fail "the DMG has no Applications link to /Applications"
  [[ -z "$unexpected" ]] || fail "unexpected entries in the DMG:$unexpected"
  if [[ $has_app -eq 1 && $has_link -eq 1 && -z "$unexpected" ]]; then
    ok "the DMG holds $PRODUCT.app and the Applications link (-> /Applications), nothing else"
  fi

  if [[ $has_app -eq 1 ]]; then
    mkdir -p "$WORK/app"
    if out="$(ditto "$MNT/$PRODUCT.app" "$APP" 2>&1)"; then
      ok "$PRODUCT.app copied out of the DMG to $APP"
    else
      fail "ditto could not copy $PRODUCT.app out of the DMG: $(one_line "$out")"
      has_app=0
    fi
  fi
  if detach; then ok "$DMG_NAME detached"; else fail "hdiutil detach $MNT failed, even with -force"; fi
  [[ $has_app -eq 1 ]]
}

# --- 2. the app before it runs -----------------------------------------------------------

check_bundle() {
  local v out rc details req archs sorted a slice m tool libs lib n bad rpaths rp f others=""
  v="$(plist_value CFBundleShortVersionString)"
  if [[ "$v" == "$VERSION" ]]; then ok "CFBundleShortVersionString $v"
  else fail "CFBundleShortVersionString is '$v', expected '$VERSION'"; fi
  v="$(plist_value CFBundleIdentifier)"
  if [[ "$v" == "$IDENTIFIER" ]]; then ok "CFBundleIdentifier $v"
  else fail "CFBundleIdentifier is '$v', expected '$IDENTIFIER'"; fi
  v="$(plist_value LSMinimumSystemVersion)"
  if version_eq "$v" "$MIN_MACOS"; then ok "LSMinimumSystemVersion $v"
  else fail "LSMinimumSystemVersion is '$v', expected $MIN_MACOS"; fi
  EXE_NAME="$(plist_value CFBundleExecutable)"
  EXE="$APP/Contents/MacOS/$EXE_NAME"
  if [[ -z "$EXE_NAME" || "$EXE_NAME" == */* || ! -f "$EXE" || ! -x "$EXE" ]]; then
    fail "CFBundleExecutable '$EXE_NAME' is not an executable file in Contents/MacOS"
    return
  fi
  if ! is_macho "$EXE"; then fail "Contents/MacOS/$EXE_NAME is not a Mach-O file"; return; fi
  ok "executable Contents/MacOS/$EXE_NAME"

  # Signature.
  out="$(codesign --verify --deep --strict --all-architectures --verbose=2 "$APP" 2>&1)"
  rc=$?
  if [[ $rc -eq 0 ]]; then ok "codesign --verify --deep --strict passes, every architecture"
  else fail "codesign --verify --deep --strict --all-architectures exited with $rc: $(one_line "$out")"; fi
  details="$(codesign -dv --verbose=4 "$APP" 2>&1)"
  if grep -qx 'Signature=adhoc' <<<"$details"; then ok "signed ad hoc (codesign -dv: Signature=adhoc)"
  else fail "not signed ad hoc: codesign -dv says $(one_line "$(grep -E '^(Signature|Authority)' <<<"$details")")"; fi
  v="$(sed -n 's/^Identifier=//p' <<<"$details")"
  if [[ "$v" == "$IDENTIFIER" ]]; then ok "code signing identifier $v"
  else fail "code signing identifier is '$v', expected '$IDENTIFIER'"; fi
  info "codesign -dv: $(one_line "$(grep -E '^(Format|CodeDirectory|TeamIdentifier|Runtime Version)' <<<"$details")")"
  req="$(codesign -d -r- "$APP" 2>&1 | sed -n 's/^.*designated => //p')"
  # No entitlement at all (in particular no get-task-allow, which lets another process attach
  # to the app): stdout of `codesign -d --entitlements -` is empty.
  out="$(codesign -d --entitlements - "$APP" 2>/dev/null)"
  rc=$?
  if [[ $rc -ne 0 ]]; then fail "codesign -d --entitlements - exited with $rc"
  elif [[ -z "${out//[[:space:]]/}" ]]; then ok "the signature carries no entitlement (no get-task-allow)"
  else fail "the signature carries entitlements: $(one_line "$out")"; fi
  info "designated requirement: ${req:-none} (ad hoc: the hash of this build, so the Keychain takes each build for another app)"

  # One executable, two architectures, two different slices.
  archs="$(lipo -archs "$EXE" 2>&1)"
  rc=$?
  sorted="$(tr ' ' '\n' <<<"$archs" | grep -v '^$' | LC_ALL=C sort | tr '\n' ' ')"
  if [[ $rc -eq 0 && "$sorted" == "arm64 x86_64 " ]]; then ok "universal executable: arm64 x86_64 (lipo -archs: $archs)"
  else fail "lipo -archs says '$(one_line "$archs")', expected arm64 and x86_64"; fi
  for a in arm64 x86_64; do
    slice="$WORK/slice-$a"
    if ! out="$(lipo "$EXE" -thin "$a" -output "$slice" 2>&1)"; then
      fail "lipo -thin $a: $(one_line "$out")"
      continue
    fi
    v="$(lipo -archs "$slice" 2>&1)"
    [[ "$v" == "$a" ]] || fail "the $a slice says it is '$(one_line "$v")'"

    # Minimum macOS.
    if m="$(slice_minos "$slice")"; then
      tool="${m#* }"
      m="${m%% *}"
      if version_eq "$m" "$MIN_MACOS"; then ok "the $a slice needs macOS $m or later ($tool)"
      else fail "the $a slice needs macOS $m ($tool), expected $MIN_MACOS"; fi
    else
      fail "minimum macOS of the $a slice: neither vtool -show-build nor otool -l gave it"
    fi

    # Libraries: the system's only.
    out="$(otool -L "$slice" 2>&1)"
    rc=$?
    libs="$(sed -n '2,$p' <<<"$out" | awk 'NF { print $1 }')"
    n=0 bad=0
    while IFS= read -r lib; do
      [[ -n "$lib" ]] || continue
      n=$((n + 1))
      if ! is_system_path "$lib"; then
        fail "the $a slice links $lib, outside /System/Library and /usr/lib"
        bad=$((bad + 1))
      fi
    done <<<"$libs"
    if [[ $rc -ne 0 || $n -eq 0 ]]; then
      fail "otool -L listed no library for the $a slice (exit $rc): the check cannot run"
    elif [[ $bad -eq 0 ]]; then
      ok "the $a slice links $n libraries, all under /System/Library or /usr/lib"
      info "$a libraries: $(one_line "$libs")"
    fi
    if out="$(otool -l "$slice" 2>&1)"; then
      rpaths="$(awk '$1 == "cmd" { cmd = $2 } cmd == "LC_RPATH" && $1 == "path" { print $2 }' <<<"$out")"
      bad=0
      while IFS= read -r rp; do
        [[ -n "$rp" ]] || continue
        if is_system_path "$rp"; then info "the $a slice has LC_RPATH $rp"
        else fail "the $a slice has LC_RPATH $rp, outside /System/Library and /usr/lib"; bad=1; fi
      done <<<"$rpaths"
      [[ -n "$rpaths" ]] || ok "the $a slice has no LC_RPATH"
    else
      fail "otool -l failed on the $a slice: $(one_line "$out")"
    fi
  done
  if [[ -f "$WORK/slice-arm64" && -f "$WORK/slice-x86_64" ]]; then
    if cmp -s "$WORK/slice-arm64" "$WORK/slice-x86_64"; then
      fail "the arm64 and x86_64 slices are the same bytes"
    else
      ok "two different slices: arm64 $(wc -c <"$WORK/slice-arm64" | tr -d ' ') bytes, x86_64 $(wc -c <"$WORK/slice-x86_64" | tr -d ' ') bytes"
    fi
  fi

  # Nothing else to load: no library or helper bundled in the app.
  while IFS= read -r -d '' f; do
    [[ "$f" == "$EXE" ]] && continue
    is_macho "$f" && others="$others ${f#"$APP"/}"
  done < <(find "$APP" -type f -print0)
  if [[ -z "$others" ]]; then ok "no other Mach-O file in the bundle (no bundled library)"
  else fail "Mach-O files besides the executable:$others"; fi
  info "the bundle's files: $(cd "$APP" && find . -type f | LC_ALL=C sort | tr '\n' ' ')"
}

# --- 3. Gatekeeper, recorded ---------------------------------------------------------------

record_gatekeeper() {
  local q stamp out
  if q="$(xattr -p com.apple.quarantine "$APP" 2>/dev/null)"; then
    info "the copied app carries com.apple.quarantine ($q)"
  else
    info "the copied app carries no quarantine attribute (built here, never downloaded): opening it does not go through Gatekeeper's first-open check, like an app after the README's xattr -dr"
  fi
  info "spctl --status: $(one_line "$(spctl --status 2>&1)")"
  assess "$APP" "the app as built"
  # A copy marked as a browser download marks it (flags 0083, Safari).
  mkdir -p "$WORK/quarantined"
  if ! out="$(ditto "$APP" "$QAPP" 2>&1)"; then fail "ditto could not copy the app for the quarantine record: $(one_line "$out")"; return; fi
  stamp="0083;$(printf '%x' "$(date +%s)");Safari;"
  if out="$(xattr -w -r com.apple.quarantine "$stamp" "$QAPP" 2>&1)" \
    && [[ "$(xattr -p com.apple.quarantine "$QAPP" 2>/dev/null)" == "$stamp" ]]; then
    info "a copy marked as downloaded: com.apple.quarantine $stamp on every file of $QAPP"
  else
    fail "could not set com.apple.quarantine on a copy of the app: $(one_line "$out")"
    return
  fi
  assess "$QAPP" "the quarantined copy"
}

remove_quarantine() { # the README's command, on the quarantined copy
  local out rc left
  [[ -d "$QAPP" ]] || { fail "no quarantined copy: the README's xattr -dr command was not checked"; return; }
  out="$(xattr -dr com.apple.quarantine "$QAPP" 2>&1)"
  rc=$?
  left="$(xattr -lr "$QAPP" 2>/dev/null | grep -c 'com.apple.quarantine')"
  if [[ $rc -eq 0 && "$left" == 0 ]]; then
    ok "the README's xattr -dr com.apple.quarantine removed the attribute from every file of the copy"
  else
    fail "xattr -dr com.apple.quarantine (exit $rc) left the attribute on $left file(s): $(one_line "$out")"
  fi
  assess "$QAPP" "the copy after xattr -dr"
}

# --- 4. launch ---------------------------------------------------------------------------

show_output() { # the app's output of one launch
  local f
  for f in "$WORK/$1.out" "$WORK/$1.err"; do
    [[ -s "$f" ]] || continue
    info "${f##*/}, last lines:"
    tail -15 "$f" | quote
  done
}

window_script() {
  cat <<EOF
tell application "System Events"
  set p to first process whose unix id is $1
  set n to count windows of p
  if n is 0 then return "0"
  set w to window 1 of p
  set {ww, wh} to size of w
  return (n as text) & "|" & (name of w as text) & "|" & ww & "x" & wh
end tell
EOF
}

menu_quit_script() {
  cat <<EOF
tell application "System Events"
  set p to first process whose unix id is $1
  set frontmost of p to true
  delay 0.5
  click menu item "$QUIT_ITEM" of menu 1 of menu bar item 2 of menu bar 1 of p
end tell
EOF
}

# The texts of every window on screen but Finder's and the Dock's, by process: Gatekeeper's
# dialog, whichever process shows it.
dialog_script() {
  cat <<'APPLESCRIPT'
tell application "System Events"
  set out to ""
  repeat with p in (every process whose name is not "Finder" and name is not "Dock")
    try
      if (count windows of p) > 0 then
        repeat with w in (windows of p)
          repeat with e in (entire contents of w)
            try
              if role of e is "AXStaticText" then set out to out & (name of p) & ": " & (value of e as text) & " / "
            end try
          end repeat
        end repeat
      end if
    end try
  end repeat
  return out
end tell
APPLESCRIPT
}

# capture_check <name>: the app's stdout and stderr are the files the panic check reads.
capture_check() {
  local fds out err
  if ! command -v lsof >/dev/null 2>&1; then
    fail "$1: lsof is missing: cannot see where the app's output goes, the panic check would be blind"
    return
  fi
  fds="$(lsof -a -p "$PID" -d 1,2 -Fn 2>/dev/null)"
  out="$(awk '/^f/ { fd = substr($0, 2) } /^n/ && fd == "1" { print substr($0, 2) }' <<<"$fds")"
  err="$(awk '/^f/ { fd = substr($0, 2) } /^n/ && fd == "2" { print substr($0, 2) }' <<<"$fds")"
  if [[ -n "$out" && -n "$err" && "$out" -ef "$WORK/$1.out" && "$err" -ef "$WORK/$1.err" ]]; then
    ok "$1: the app's stdout and stderr go to the files the panic check reads (lsof)"
  else
    fail "$1: the app's stdout and stderr are '${out:-?}' and '${err:-?}' (lsof), not the files the panic check reads"
  fi
}

# launch <name>: opens the app and waits for its window; sets PID.
launch() {
  local start out rc win="" err="" count title size
  PID=""
  : >"$WORK/$1.out"
  : >"$WORK/$1.err"
  start="$(now)"
  out="$(bounded 30 open -n --env RUST_BACKTRACE=1 --stdout "$WORK/$1.out" --stderr "$WORK/$1.err" "$APP" 2>&1)"
  rc=$?
  if [[ $rc -ne 0 ]]; then fail "$1: open $PRODUCT.app exited with $rc: $(one_line "$out")"; return 1; fi
  while less_than "$(since "$start")" "$WINDOW_TIMEOUT"; do
    PID="$(pids_of "$EXE" | head -1)"
    [[ -n "$PID" ]] && break
    sleep 0.2
  done
  if [[ -z "$PID" ]]; then
    fail "$1: no $EXE_NAME process within ${WINDOW_TIMEOUT}s of open (it did not start, or ended at once)"
    show_output "$1"
    return 1
  fi
  STARTED="$STARTED $PID"
  while less_than "$(since "$start")" "$WINDOW_TIMEOUT"; do
    if ! alive "$PID"; then
      fail "$1: the app ended before showing a window"
      show_output "$1"
      return 1
    fi
    win="$(bounded 15 osascript -e "$(window_script "$PID")" 2>"$WORK/osascript.err")"
    rc=$?
    if [[ $rc -eq 0 && "$win" == [1-9]* ]]; then break; fi
    err="$(one_line "$(cat "$WORK/osascript.err")")"
    win=""
    sleep 0.5
  done
  if [[ -z "$win" ]]; then
    fail "$1: no window of the app within ${WINDOW_TIMEOUT}s (System Events: ${err:-0 windows})"
    show_output "$1"
    return 1
  fi
  IFS='|' read -r count title size <<<"$win"
  ok "$1: window shown $(since "$start")s after open (System Events: $count window(s), the first named '$title', $size)"
  if grep -q 'window shown by the fallback' "$WORK/$1.err" 2>/dev/null; then
    info "$1: page script not started within ${SHOW_FALLBACK}s: the app's fallback showed the window (#804)"
  fi
  capture_check "$1"
  wait_page_script "$1" "$start"
  return 0
}

# wait_page_script <name> <start>: waits at most READY_TIMEOUT s after open for the page
# script's stderr line (commands.rs `window_ready`, sent before React mounts) and says how long
# it took, with a warning annotation past READY_WARN_AFTER s: a slow first start is told apart
# from a page that never started, before the app is asked to quit. None within the bound: an
# info line; the quit then goes to close_gate's fallback (its line is checked by the caller).
wait_page_script() {
  local line="" t
  while less_than "$(since "$2")" "$READY_TIMEOUT"; do
    line="$(grep -m1 'page script of window "main" started' "$WORK/$1.err" 2>/dev/null)"
    [[ -n "$line" ]] && break
    alive "$PID" || break
    sleep 0.25
  done
  if [[ -n "$line" ]]; then
    t="$(since "$2")"
    ok "$1: page script started ${t}s after open: $line"
    if ! less_than "$t" "$READY_WARN_AFTER"; then
      echo "::warning title=Slow page start::macOS: $1: the page script started ${t}s after open, more than ${READY_WARN_AFTER}s"
    fi
  else
    info "$1: page script did not start within ${READY_TIMEOUT}s of open (no 'page script of window \"main\" started' line on its stderr)"
  fi
}

# fell_back <name>: close_gate printed its "closed by the fallback" line in that launch's
# stderr (close_gate.rs). This line, not the measured time, is the authoritative signal.
fell_back() { grep -q 'closed by the fallback' "$WORK/$1.err" 2>/dev/null; }
# answered <name>: close_gate printed its "answered its close request" line (the page
# flushed and confirmed) in that launch's stderr.
answered() { grep -q 'window "main" answered its close request' "$WORK/$1.err" 2>/dev/null; }

# first_cycle <name>: launch, up for <seconds>, screenshot, AppleScript quit. Returns 0 (clean),
# 1 (a FAIL was printed) or 3 (closed by close_gate's fallback: nothing judged yet, the caller
# decides whether to try again).
first_cycle() {
  local out rc start elapsed
  launch "$1" || return 1
  sleep "$SECONDS_UP"
  if ! alive "$PID"; then
    fail "the app ended within ${SECONDS_UP}s of showing its window"
    show_output "$1"
    return 1
  fi
  ok "still running ${SECONDS_UP}s after its window showed"
  if [[ -n "$SHOT" ]]; then
    mkdir -p "$(dirname "$SHOT")"
    out="$(bounded 30 screencapture -x "$SHOT" 2>&1)"
    rc=$?
    if [[ $rc -eq 0 && -s "$SHOT" ]]; then
      ok "screenshot $SHOT ($(sips -g pixelWidth -g pixelHeight "$SHOT" 2>/dev/null | awk '/pixelWidth/ { w = $2 } /pixelHeight/ { h = $2 } END { print w "x" h }'))"
    else
      fail "screenshot: screencapture exited with $rc: $(one_line "$out")"
    fi
  fi
  start="$(now)"
  out="$(bounded 20 osascript -e "tell application id \"$IDENTIFIER\" to quit" 2>&1)"
  rc=$?
  if elapsed="$(wait_gone "$PID" "$start" "$EXIT_TIMEOUT")"; then
    if fell_back "$1"; then LAST_DETAIL="the app ended ${elapsed}s after AppleScript quit"; return 3; fi
    ok "the app ended ${elapsed}s after AppleScript quit (osascript exit $rc): an Apple event, which goes through close_gate since #526 (its fallback line is checked below)"
  else
    fail "the app was still running ${EXIT_TIMEOUT}s after AppleScript quit (osascript exit $rc: $(one_line "$out"))"
    stop "$PID"
    return 1
  fi
}

# second_cycle <name>: launch, up for <seconds>, then our menu item Quit, which goes through
# close_gate. Same return codes as first_cycle.
second_cycle() {
  local out rc start elapsed
  launch "$1" || return 1
  sleep "$SECONDS_UP"
  if ! alive "$PID"; then
    fail "second launch: the app ended before the menu Quit"
    show_output "$1"
    return 1
  fi
  out="$(bounded 20 osascript -e "$(menu_quit_script "$PID")" 2>&1)"
  rc=$?
  start="$(now)"
  if [[ $rc -ne 0 ]]; then
    fail "could not choose '$QUIT_ITEM' in the menu (System Events, exit $rc: $(one_line "$out"))"
    stop "$PID"
    return 1
  elif ! elapsed="$(wait_gone "$PID" "$start" "$EXIT_TIMEOUT")"; then
    fail "menu '$QUIT_ITEM': the app was still running ${EXIT_TIMEOUT}s after the click"
    stop "$PID"
    return 1
  elif fell_back "$1"; then
    LAST_DETAIL="the app ended ${elapsed}s after the menu click"
    return 3
  elif less_than "$elapsed" "$CLOSE_FALLBACK"; then
    ok "menu '$QUIT_ITEM': the app ended ${elapsed}s after the click, before close_gate's ${CLOSE_FALLBACK}s fallback (our item goes through close_gate; the page answered its flush request)"
  elif answered "$1"; then
    # The page's own line says it answered: the time measured the runner, not the page (#607).
    ok "menu '$QUIT_ITEM': the app ended ${elapsed}s after the click; the page answered its flush request (close_gate's line)"
    info "warning: the app ended ${CLOSE_FALLBACK}s or more after the menu click although its page answered: a slow runner"
  else
    fail "menu '$QUIT_ITEM': the app ended ${elapsed}s after the click, at or past close_gate's ${CLOSE_FALLBACK}s fallback: the page did not answer its flush request in time"
    return 1
  fi
}

# run_cycle <name> <function>: one launch-and-quit cycle. Only when close_gate's fallback closed
# the window (a page that was slow to answer, as on a loaded runner), the cycle is run once
# more; the first attempt is recorded (info), its output kept apart for the panic check.
run_cycle() {
  local name="$1" fn="$2" rc=0
  "$fn" "$name" || rc=$?
  if [[ $rc -eq 3 ]]; then
    info "$name: closed by close_gate's fallback on the first attempt ($LAST_DETAIL), trying once more"
    mv "$WORK/$name.err" "$WORK/$name.attempt1.err" 2>/dev/null
    mv "$WORK/$name.out" "$WORK/$name.attempt1.out" 2>/dev/null
    rc=0
    "$fn" "$name" || rc=$?
    if [[ $rc -eq 3 ]]; then
      fail "$name: closed by close_gate's fallback again on the retry ($LAST_DETAIL)"
    fi
  fi
}

launch_checks() {
  local out rc start elapsed db shot_q pid dialog
  touch "$WORK/before-launch"
  DB="$HOME/Library/Application Support/$IDENTIFIER/app.db"
  [[ -e "$DB" ]] && info "$DB existed before this run"

  run_cycle "first launch" first_cycle
  if [[ -f "$DB" ]]; then ok "data written: $DB ($(wc -c <"$DB" | tr -d ' ') bytes)"
  else fail "no $DB after a run of the app"; fi

  run_cycle "second launch" second_cycle

  # The quarantined copy, opened as a user would after a download (recorded, not judged).
  # `open` waits while Gatekeeper's dialog is up. App Translocation runs a quarantined app
  # from a random path, where its process can exist, held, without any window: only a window
  # shows that macOS let it start.
  if [[ -d "$QAPP" ]]; then
    out="$(bounded 15 open "$QAPP" 2>&1)"
    rc=$?
    if [[ $rc -eq 124 ]]; then info "open on the quarantined copy was still waiting 15s later (stopped)"
    else info "open on the quarantined copy: exit $rc $(one_line "$out")"; fi
    start="$(now)"
    pid="" win="" dialog=""
    while less_than "$(since "$start")" "$GATEKEEPER_WAIT"; do
      pid="$(pids_of "$PRODUCT.app/Contents/MacOS/$EXE_NAME" | head -1)"
      if [[ -n "$pid" ]]; then
        win="$(bounded 15 osascript -e "$(window_script "$pid")" 2>/dev/null)"
        [[ "$win" == [1-9]* ]] && break
        win=""
      fi
      dialog="$(bounded 30 osascript -e "$(dialog_script)" 2>/dev/null)"
      [[ -n "$dialog" ]] && break
      sleep 1
    done
    [[ -n "$pid" ]] && STARTED="$STARTED $pid"
    if [[ -n "$win" ]]; then
      info "macOS started the quarantined copy and showed its window ($(ps -o args= -p "$pid" 2>/dev/null)): Gatekeeper did not block it on this runner"
    elif [[ -n "$pid" ]]; then
      info "macOS showed no window of the quarantined copy; its process is held ($(ps -o args= -p "$pid" 2>/dev/null))"
    else
      info "macOS showed no window of the quarantined copy, and started no process of it"
    fi
    info "dialog on screen: ${dialog:-none found by System Events}"
    if [[ -n "$SHOT" ]]; then
      shot_q="${SHOT%.png}-quarantined.png"
      if bounded 30 screencapture -x "$shot_q" >/dev/null 2>&1 && [[ -s "$shot_q" ]]; then
        info "screenshot after opening the quarantined copy: $shot_q"
      fi
    fi
    [[ -n "$pid" ]] && stop "$pid"
  fi

  # Last, so that a report of a crash at quit had time to be written.
  out="$(find "$HOME/Library/Logs/DiagnosticReports" -type f -newer "$WORK/before-launch" \
    \( -iname "*$EXE_NAME*" -o -iname "*$PRODUCT*" \) 2>/dev/null)"
  if [[ -z "$out" ]]; then ok "no crash report of the app in ~/Library/Logs/DiagnosticReports"
  else fail "crash report of the app: $(one_line "$out")"; fi
  out="$(cat "$WORK"/*launch*.out "$WORK"/*launch*.err 2>/dev/null | grep -n 'panicked at')"
  if [[ -z "$out" ]]; then
    ok "no Rust panic in the app's output ($(cat "$WORK"/*launch*.out "$WORK"/*launch*.err 2>/dev/null | wc -l | tr -d ' ') lines, both launches)"
  else
    fail "Rust panic in the app's output: $(one_line "$out")"
  fi
  # close_gate prints this when a page did not answer its flush request (close_gate.rs).
  out="$(cat "$WORK"/*launch.err 2>/dev/null | grep 'closed by the fallback')"
  if [[ -z "$out" ]]; then
    ok "no window closed by close_gate's fallback: the page answered the flush request of both quits"
  else
    fail "close_gate's fallback closed a window: $(one_line "$out")"
  fi
  show_output "first launch"
  show_output "second launch"
}

cleanup() {
  local pid
  for pid in $STARTED; do stop "$pid"; done
  [[ $ATTACHED -eq 1 ]] && bounded 60 hdiutil detach -force "$MNT" >/dev/null 2>&1
  [[ -n "$WORK" ]] && rm -rf "$WORK"
}

main() {
  local number='^[0-9]+$' semver='^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$'
  [[ $# -ge 2 && $# -le 4 ]] || usage
  DMG="$1" VERSION="$2" SECONDS_UP="${3:-20}" SHOT="${4:-}"
  [[ "$VERSION" =~ $semver ]] || usage
  [[ "$SECONDS_UP" =~ $number ]] && ((SECONDS_UP >= 1 && SECONDS_UP <= 600)) || usage
  WORK="" ATTACHED=0 STARTED="" LAST_DETAIL=""
  if [[ "$(uname -s)" != Darwin ]]; then fail "this smoke test runs on macOS only"; exit 1; fi
  if [[ ! -f "$DMG" ]]; then fail "no such DMG: $DMG"; exit 1; fi
  DMG_NAME="${DMG##*/}"
  if [[ -n "$SHOT" && "$SHOT" != /* ]]; then SHOT="$PWD/$SHOT"; fi
  info "runner: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion)), $(uname -m)$([[ "$(sysctl -in sysctl.proc_translated 2>/dev/null)" == 1 ]] && echo ', under Rosetta')"

  WORK="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/tablemax-smoke.XXXXXX")" || { fail "no temporary directory"; exit 1; }
  trap cleanup EXIT
  MNT="$WORK/dmg"
  APP="$WORK/app/$PRODUCT.app"
  QAPP="$WORK/quarantined/$PRODUCT.app"
  mkdir -p "$MNT"

  if attach_and_copy; then
    check_bundle
    record_gatekeeper
    if [[ $FAILURES -eq 0 ]]; then
      launch_checks
    else
      fail "launch checks not run: $FAILURES earlier check(s) failed"
    fi
    remove_quarantine
  fi
  exit $((FAILURES > 0 ? 1 : 0))
}

# Sourced by scripts/test-release-scripts.sh for its helpers: run only when executed.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then main "$@"; fi
