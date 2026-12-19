#!/usr/bin/env bash
# The signed update feed of a release (tauri-plugin-updater): the macOS update archive, the
# signatures of the update files, their check against the public key, and latest.json.
#
#   app-tarball <TableMax.app> <out.tar.gz>
#       gzip tar archive with TableMax.app/ at its root (what the updater unpacks on macOS),
#       without AppleDouble files (COPYFILE_DISABLE=1). Runs on macOS (bash 3.2) and Linux.
#   sign <version> <file>...
#       `tauri signer sign --app-version <version>` for each file: writes <file>.sig (base64 of
#       a minisign signature whose trusted comment carries `version:<version>`). Reads the key
#       from TAURI_SIGNING_PRIVATE_KEY and its password from TAURI_SIGNING_PRIVATE_KEY_PASSWORD
#       (which must be set, empty for a key without one); never prints either, nor the
#       signer's own output. The Tauri CLI is RELEASE_UPDATER_TAURI: in release.yml the pinned
#       cargo-tauri of scripts/release-signer.sh (no Node, no dependency install); a stub in
#       the tests; node_modules/.bin/tauri, run directly, when unset.
#   verify <public key> <version> <file>...
#       the public key as in plugins.updater.pubkey of tauri.conf.json (base64 of a minisign
#       public key file): `minisign -V` on each file with its <file>.sig, and the signed
#       trusted comment must carry `version:<version>`. One `ok   ` / `FAIL ` line per file.
#   manifest <version> <notes-file> <base-url> <dir>
#       prints latest.json: version, notes (the file's text), pub_date (RFC 3339, UTC) and
#       platforms linux-x86_64-appimage, linux-x86_64-deb, windows-x86_64-nsis,
#       darwin-aarch64 and darwin-x86_64 (both the universal app archive), each
#       { "url": "<base-url>/<name>", "signature": "<content of <name>.sig>" } for the files
#       TableMax_<version>_{amd64.AppImage,amd64.deb,x64-setup.exe,universal.app.tar.gz} of
#       <dir>. Refuses a missing file or signature.
#
# Exit: 0 done, 1 refused (the reason on stderr, or the FAIL lines), 2 usage.
# File names are data: never run, split or expanded.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
README_HINT="README.md, \"Cutting a release\""

usage() {
  sed -n '2,25p' "$0" >&2
  exit 2
}

die() {
  echo "error: $*" >&2
  exit 1
}

check_version() {
  [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] ||
    die "'$1' is not a version (expected <major>.<minor>.<patch>[-suffix], without v)"
}

# The update files of a version, in the order of the manifest's platforms.
update_files() { # $1 = version
  printf '%s\n' "TableMax_$1_amd64.AppImage" "TableMax_$1_amd64.deb" "TableMax_$1_x64-setup.exe" \
    "TableMax_$1_universal.app.tar.gz"
}

absolute() { # $1 = path of an existing file
  (cd -- "$(dirname -- "$1")" && printf '%s/%s\n' "$(pwd -P)" "$(basename -- "$1")")
}

cmd_app_tarball() {
  [[ $# -eq 2 ]] || usage
  local app="${1%/}" out="$2" name parent entries
  name="${app##*/}"
  parent="."
  [[ "$app" != */* ]] || parent="${app%/*}"
  [[ "$name" == *.app && "$name" != -* ]] || die "$app is not an app bundle (its name must end in .app)"
  [[ -d "$app" && ! -L "$app" ]] || die "no such app bundle: $app"
  rm -f "$out"
  # -C: the archive holds <name>.app/… and nothing above it. Symbolic links inside the bundle
  # stay links (tar's default), so the ad hoc signature of the bundle still matches.
  COPYFILE_DISABLE=1 tar -czf "$out" -C "$parent" "$name"
  entries="$(tar -tzf "$out")"
  if grep -q -e '^\./' -e '/\._' -e '^\._' <<<"$entries"; then
    die "$out holds AppleDouble (._*) files or a ./ prefix"
  fi
  echo "ok   $out"
}

cmd_sign() {
  [[ $# -ge 2 ]] || usage
  local version="$1" file abs rc tauri="${RELEASE_UPDATER_TAURI:-$ROOT/node_modules/.bin/tauri}"
  shift
  check_version "$version"
  if [[ -z "${TAURI_SIGNING_PRIVATE_KEY:-}" ]]; then
    die "TAURI_SIGNING_PRIVATE_KEY is not set: the updater signing key is a secret of the GitHub environment 'release', given to the sign job only ($README_HINT)"
  fi
  if [[ -z "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD+set}" ]]; then
    die "TAURI_SIGNING_PRIVATE_KEY_PASSWORD is not set (empty for a key without a password): a secret of the GitHub environment 'release' ($README_HINT)"
  fi
  for file in "$@"; do
    [[ -f "$file" && ! -L "$file" ]] || die "no such file: $file"
  done
  [[ -x "$tauri" ]] || die "no Tauri CLI at $tauri (scripts/release-signer.sh install, or pnpm install --frozen-lockfile)"
  for file in "$@"; do
    abs="$(absolute "$file")"
    rm -f -- "$abs.sig"
    # The key and its password reach the CLI through the environment only, never argv. Its
    # output is not shown, even on failure: a fixed message and the exit code only.
    rc=0
    (cd "$ROOT" && "$tauri" signer sign --app-version "$version" "$abs") >/dev/null 2>&1 || rc=$?
    if [[ $rc -ne 0 ]]; then
      rm -f -- "$abs.sig"
      die "the Tauri signer failed on $file (exit $rc; its output is not shown: check that the key and its password match)"
    fi
    [[ -s "$abs.sig" ]] || die "the Tauri signer wrote no $file.sig"
    echo "signed $file"
  done
}

# Decodes base64 $1 into file $2; fails on anything that is not one line of base64.
decode_base64() {
  [[ "$1" =~ ^[A-Za-z0-9+/]+=*$ ]] || return 1
  printf '%s' "$1" | base64 -d >"$2" 2>/dev/null
}

cmd_verify() {
  [[ $# -ge 3 ]] || usage
  local pubkey="$1" version="$2" work file name sig comment status=0
  shift 2
  check_version "$version"
  command -v minisign >/dev/null || die "minisign is not installed (Ubuntu: apt-get install minisign)"
  work="$(mktemp -d)"
  # shellcheck disable=SC2064 # expand now: $work is local
  trap "rm -rf '$work'" EXIT
  if ! decode_base64 "$pubkey" "$work/key.pub" || ! head -1 "$work/key.pub" | grep -q '^untrusted comment: minisign public key'; then
    die "the public key is not the base64 of a minisign public key (plugins.updater.pubkey of src-tauri/tauri.conf.json)"
  fi
  for file in "$@"; do
    name="$(basename -- "$file")"
    if [[ ! -f "$file" ]]; then echo "FAIL $name: no such file"; status=1; continue; fi
    if [[ ! -s "$file.sig" ]]; then echo "FAIL $name: no $name.sig"; status=1; continue; fi
    sig="$(cat -- "$file.sig")"
    if ! decode_base64 "$sig" "$work/sig"; then
      echo "FAIL $name: $name.sig is not one line of base64"; status=1; continue
    fi
    # -Q prints the trusted comment once the signature and the comment's signature are good.
    if ! comment="$(minisign -V -Q -p "$work/key.pub" -m "$file" -x "$work/sig" 2>&1)"; then
      echo "FAIL $name: the signature does not match this file and this public key"; status=1; continue
    fi
    if [[ $'\t'"$comment"$'\t' != *$'\t'"version:$version"$'\t'* ]]; then
      echo "FAIL $name: signed for another version (trusted comment: $comment), expected version:$version"
      status=1; continue
    fi
    echo "ok   $name: signature verified, version $version"
  done
  return "$status"
}

cmd_manifest() {
  [[ $# -eq 4 ]] || usage
  local version="$1" notes="$2" base="${3%/}" dir="$4" name sig args=() platforms status=0 i=0
  check_version "$version"
  [[ -f "$notes" ]] || die "no such notes file: $notes"
  [[ "$base" =~ ^https?://[^[:space:]\"\\]+$ ]] || die "'$3' is not an http(s) URL"
  [[ -d "$dir" ]] || die "no such directory: $dir"
  while IFS= read -r name; do
    if [[ ! -f "$dir/$name" ]]; then
      echo "error: $dir has no $name" >&2; status=1
    elif [[ ! -s "$dir/$name.sig" ]]; then
      echo "error: $dir has no signature $name.sig: sign the update files first" >&2; status=1
    else
      sig="$(cat -- "$dir/$name.sig")"
      if [[ ! "$sig" =~ ^[A-Za-z0-9+/]+=*$ ]]; then
        echo "error: $name.sig is not one line of base64" >&2; status=1
      fi
      args+=(--arg "url$i" "$base/$name" --arg "sig$i" "$sig")
    fi
    i=$((i + 1))
  done < <(update_files "$version")
  [[ $status -eq 0 ]] || exit 1
  # darwin-x86_64 is the same universal archive as darwin-aarch64.
  platforms='{
    "linux-x86_64-appimage": {url: $url0, signature: $sig0},
    "linux-x86_64-deb": {url: $url1, signature: $sig1},
    "windows-x86_64-nsis": {url: $url2, signature: $sig2},
    "darwin-aarch64": {url: $url3, signature: $sig3},
    "darwin-x86_64": {url: $url3, signature: $sig3}
  }'
  jq -n --arg version "$version" --rawfile notes "$notes" \
    --arg pub_date "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "${args[@]}" \
    "{version: \$version, notes: \$notes, pub_date: \$pub_date, platforms: $platforms}"
}

cmd="${1:-}"
[[ $# -gt 0 ]] && shift
case "$cmd" in
  app-tarball) cmd_app_tarball "$@" ;;
  sign) cmd_sign "$@" ;;
  verify) cmd_verify "$@" ;;
  manifest) cmd_manifest "$@" ;;
  *) usage ;;
esac
