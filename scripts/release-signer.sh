#!/usr/bin/env bash
# The Tauri signer of the job that holds the updater signing key (release.yml, job sign) and of
# its dry run: the prebuilt `cargo-tauri` of the Tauri CLI release, Linux x86_64, at the
# version of @tauri-apps/cli in pnpm-lock.yaml (scripts/test-release-scripts.sh checks they
# match), its archive checked against the SHA-256 written below. One file, no Node, no pnpm,
# no project dependency and no build script in the job that gets the key.
#
#   version
#       prints the pinned version.
#   install <dir>
#       downloads the archive (HTTPS only), checks its SHA-256, unpacks cargo-tauri into <dir>
#       and checks that it reports the pinned version; prints the binary's path.
#       RELEASE_SIGNER_ARCHIVE=<file> uses a local archive instead of the download (tests):
#       it is held to the same SHA-256.
#   take <version> <signatures dir> <packages dir>
#       moves the four signatures of <version>'s update files (TableMax_<version>_{amd64.AppImage,
#       amd64.deb,x64-setup.exe,universal.app.tar.gz}.sig), downloaded as an artifact, next to
#       the files in <packages dir>. Refuses anything else in the artifact, a missing, empty or
#       non-regular signature, a signature without its file, and a .sig already in place.
#
# Exit: 0 done, 1 refused (the reason on stderr), 2 usage.
set -euo pipefail

VERSION="2.12.3"
URL="https://github.com/tauri-apps/tauri/releases/download/tauri-cli-v${VERSION}/cargo-tauri-x86_64-unknown-linux-gnu.tgz"
# The digest GitHub records for that release asset; the same as `sha256sum` of the download.
SHA256="2f635874cbb0103878cd04794aab9f1fec9adf3950ca7c4b1be7f1d845244501"

usage() {
  sed -n '2,22p' "$0" >&2
  exit 2
}

die() {
  echo "error: $*" >&2
  exit 1
}

cmd_install() {
  [[ $# -eq 1 ]] || usage
  local dir="$1" work archive reported
  work="$(mktemp -d)"
  # shellcheck disable=SC2064 # expand now: $work is local
  trap "rm -rf '$work'" EXIT
  archive="$work/cargo-tauri.tgz"
  if [[ -n "${RELEASE_SIGNER_ARCHIVE:-}" ]]; then
    cp -- "$RELEASE_SIGNER_ARCHIVE" "$archive"
  else
    curl -fsSL --proto '=https' --tlsv1.2 --retry 3 --max-time 120 -o "$archive" "$URL" ||
      die "could not download $URL"
  fi
  if ! printf '%s  %s\n' "$SHA256" "$archive" | sha256sum -c --quiet - >/dev/null 2>&1; then
    die "the Tauri CLI archive does not have the pinned SHA-256 ($SHA256): not installed"
  fi
  mkdir -p "$work/x"
  tar -xzf "$archive" -C "$work/x" cargo-tauri 2>/dev/null || die "the archive holds no cargo-tauri"
  [[ -f "$work/x/cargo-tauri" && ! -L "$work/x/cargo-tauri" ]] || die "the archive's cargo-tauri is not a regular file"
  mkdir -p "$dir"
  install -m 0755 "$work/x/cargo-tauri" "$dir/cargo-tauri"
  reported="$("$dir/cargo-tauri" --version 2>/dev/null || true)"
  if [[ "$reported" != "tauri-cli $VERSION" ]]; then
    rm -f "$dir/cargo-tauri"
    die "the installed Tauri CLI reports '$reported', expected 'tauri-cli $VERSION'"
  fi
  printf '%s\n' "$dir/cargo-tauri"
}

cmd_take() {
  [[ $# -eq 3 ]] || usage
  local version="$1" sigs="$2" packages="$3" name entry expected=() status=0
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "'$version' is not a version"
  [[ -d "$sigs" && -d "$packages" ]] || die "no such directory: $sigs or $packages"
  expected=("TableMax_${version}_amd64.AppImage" "TableMax_${version}_amd64.deb"
            "TableMax_${version}_x64-setup.exe" "TableMax_${version}_universal.app.tar.gz")
  shopt -s nullglob dotglob
  for entry in "$sigs"/*; do
    name="${entry##*/}"
    case " ${expected[*]/%/.sig} " in
      *" $name "*) ;;
      *) echo "error: unexpected entry in the signatures artifact: $name" >&2; status=1 ;;
    esac
  done
  for name in "${expected[@]}"; do
    if [[ ! -f "$sigs/$name.sig" || -L "$sigs/$name.sig" || ! -s "$sigs/$name.sig" ]]; then
      echo "error: the signatures artifact has no $name.sig (or it is empty or not a regular file)" >&2; status=1
    elif [[ ! -f "$packages/$name" ]]; then
      echo "error: $packages has no $name for the signature $name.sig" >&2; status=1
    elif [[ -e "$packages/$name.sig" || -L "$packages/$name.sig" ]]; then
      echo "error: $packages already holds $name.sig" >&2; status=1
    fi
  done
  [[ $status -eq 0 ]] || exit 1
  for name in "${expected[@]}"; do
    mv -- "$sigs/$name.sig" "$packages/$name.sig"
    echo "ok   $name.sig"
  done
}

cmd="${1:-}"
[[ $# -gt 0 ]] && shift
case "$cmd" in
  version) [[ $# -eq 0 ]] || usage; echo "$VERSION" ;;
  install) cmd_install "$@" ;;
  take) cmd_take "$@" ;;
  *) usage ;;
esac
