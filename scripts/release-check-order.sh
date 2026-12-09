#!/usr/bin/env bash
# Debian ordering guard. dpkg (apt) reads X.Y.Z-beta.1 as upstream X.Y.Z with the Debian
# revision "beta.1" and ranks it AFTER X.Y.Z: once a pre-release of X.Y.Z was tagged, an X.Y.Z
# .deb would be a downgrade that apt does not install over it. The stable release that follows
# X.Y.Z-<suffix> is X.Y.(Z+1). This refuses a stable <version> when a tag v<version>-* exists.
# Usage: bash scripts/release-check-order.sh <version> [--remote <remote or URL>]
#   without --remote: the local tags (`git fetch origin --tags` first; release-bump.sh);
#   with --remote: that repository's tags (`git ls-remote`; the Release workflow, on a tag).
# A pre-release version always passes. Exits 1 with the reason otherwise; RELEASE_ROOT
# overrides the repository.
set -euo pipefail

ROOT="${RELEASE_ROOT:-$(cd "$(dirname "$0")/.." && pwd)}"
version="${1:-}"
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "error: '$version' is not a version (expected <major>.<minor>.<patch>[-suffix], without v)" >&2
  exit 1
fi
remote=""
if [[ $# -gt 1 ]]; then
  [[ "$2" == --remote && -n "${3:-}" ]] || { echo "Usage: bash scripts/release-check-order.sh <version> [--remote <remote>]" >&2; exit 2; }
  remote="$3"
fi
[[ "$version" == *-* ]] && exit 0

if [[ -n "$remote" ]]; then
  if ! out="$(git -C "$ROOT" ls-remote --tags "$remote" "v$version-*" 2>&1)"; then
    echo "error: cannot list the tags of $remote to check $version against its pre-releases: $out" >&2
    exit 1
  fi
  # "<sha>\trefs/tags/<name>", plus "<name>^{}" for an annotated tag.
  pre="$(awk '{ sub(/^refs\/tags\//, "", $2); sub(/\^\{\}$/, "", $2); print $2 }' <<<"$out" | sort -u)"
elif ! pre="$(git -C "$ROOT" tag -l "v$version-*" 2>&1)"; then
  echo "error: cannot list the tags of $ROOT to check $version against its pre-releases: $pre" >&2
  exit 1
fi
[[ -z "$pre" ]] && exit 0
first="${pre%%$'\n'*}"
echo "error: $first was tagged, and dpkg orders ${first#v} after $version: apt would not upgrade a" \
  "$first install to a $version .deb. Use $version's next patch, ${version%.*}.$(( 10#${version##*.} + 1 ))." >&2
exit 1
