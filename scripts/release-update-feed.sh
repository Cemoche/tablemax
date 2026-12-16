#!/usr/bin/env bash
# The update feed's fixed home: the release `update-feed` of the repository, whose asset
# latest.json is what installed apps read (plugins.updater.endpoints of tauri.conf.json:
# https://github.com/<owner/repo>/releases/download/update-feed/latest.json). GitHub's
# releases/latest/ never points at a pre-release, so a beta's latest.json published there
# would never reach a beta install; every release, beta or stable, updates this one instead.
# The release is a pre-release (never GitHub's "latest") and holds latest.json only.
#
#   compare <a> <b>
#       prints -1, 0 or 1: SemVer 2.0.0 precedence of two versions (as the updater compares
#       them: 0.2.0-beta.2 < 0.2.0-beta.10 < 0.2.0 < 0.2.1).
#   decide <new latest.json> <current latest.json | ->
#       the feed never goes BACKWARD: prints `upload ...` when the new version is not lower
#       than the current feed's (`-`: no feed yet, or one whose version cannot be read),
#       `keep ...` when it is lower (the feed stays as it is: a 0.2.x patch published after
#       0.3.0 does not take the feed back to 0.2.x).
#   plan <new latest.json> <current feed URL>
#       the dry run: reads the public feed (curl, no token; a 404 is "no feed yet") and
#       prints what publish would do. Changes nothing.
#   publish <owner/repo> <new latest.json>
#       (GH_TOKEN with contents: write) creates the release `update-feed` once if missing
#       (a pre-release), reads its latest.json, and uploads the new one with --clobber only
#       when decide says upload; otherwise logs why the feed is left alone.
#
# Exit: 0 done (upload or keep), 1 refused or failed (the reason on stderr), 2 usage.
set -euo pipefail

TAG="update-feed"

usage() {
  sed -n '2,26p' "$0" >&2
  exit 2
}

die() {
  echo "error: $*" >&2
  exit 1
}

is_version() {
  [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]
}

# SemVer precedence (build metadata is not allowed by is_version, so not handled).
cmp_versions() { # $1 $2 → prints -1 0 1
  local a="$1" b="$2" ca cb pa="" pb="" i
  ca="${a%%-*}"; cb="${b%%-*}"
  [[ "$a" == *-* ]] && pa="${a#*-}"
  [[ "$b" == *-* ]] && pb="${b#*-}"
  local -a xa xb
  IFS=. read -r -a xa <<<"$ca"
  IFS=. read -r -a xb <<<"$cb"
  for i in 0 1 2; do
    if ((10#${xa[i]} < 10#${xb[i]})); then echo -1; return; fi
    if ((10#${xa[i]} > 10#${xb[i]})); then echo 1; return; fi
  done
  # Same core: a pre-release is lower than the release itself.
  if [[ -z "$pa" && -z "$pb" ]]; then echo 0; return; fi
  if [[ -z "$pa" ]]; then echo 1; return; fi
  if [[ -z "$pb" ]]; then echo -1; return; fi
  local -a ia ib
  IFS=. read -r -a ia <<<"$pa"
  IFS=. read -r -a ib <<<"$pb"
  local n=${#ia[@]} na nb
  ((${#ib[@]} > n)) && n=${#ib[@]}
  for ((i = 0; i < n; i++)); do
    # The longer list of identifiers is higher when all before are equal.
    if ((i >= ${#ia[@]})); then echo -1; return; fi
    if ((i >= ${#ib[@]})); then echo 1; return; fi
    na=0; nb=0
    [[ "${ia[i]}" =~ ^[0-9]+$ ]] && na=1
    [[ "${ib[i]}" =~ ^[0-9]+$ ]] && nb=1
    if ((na && nb)); then
      if ((10#${ia[i]} < 10#${ib[i]})); then echo -1; return; fi
      if ((10#${ia[i]} > 10#${ib[i]})); then echo 1; return; fi
    elif ((na)); then echo -1; return  # numeric identifiers are lower than alphanumeric ones
    elif ((nb)); then echo 1; return
    else
      if [[ "${ia[i]}" < "${ib[i]}" ]]; then echo -1; return; fi
      if [[ "${ia[i]}" > "${ib[i]}" ]]; then echo 1; return; fi
    fi
  done
  echo 0
}

manifest_version() { # $1 = file → prints its version, or nothing if unreadable / not one
  local v
  v="$(jq -r 'if type == "object" and (.version | type) == "string" then .version else empty end' "$1" 2>/dev/null)" || return 0
  v="${v#v}"
  if is_version "$v"; then printf '%s\n' "$v"; fi
}

cmd_compare() {
  [[ $# -eq 2 ]] || usage
  is_version "$1" || die "'$1' is not a version"
  is_version "$2" || die "'$2' is not a version"
  cmp_versions "$1" "$2"
}

cmd_decide() {
  [[ $# -eq 2 ]] || usage
  local new cur
  [[ -f "$1" ]] || die "no such file: $1"
  new="$(manifest_version "$1")"
  [[ -n "$new" ]] || die "$1 has no valid version: nothing is uploaded"
  if [[ "$2" == - || ! -s "$2" ]]; then
    echo "upload $new: no feed yet"
    return 0
  fi
  cur="$(manifest_version "$2")"
  if [[ -z "$cur" ]]; then
    echo "upload $new: the current feed has no readable version (replaced)"
    return 0
  fi
  case "$(cmp_versions "$new" "$cur")" in
    1) echo "upload $new: newer than the feed's $cur" ;;
    0) echo "upload $new: the feed's version already (same version, replaced)" ;;
    *) echo "keep $cur: $new is lower than the feed's $cur, the feed never goes backward" ;;
  esac
}

cmd_plan() {
  [[ $# -eq 2 ]] || usage
  local dir code decision
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  if ! code="$(curl -sSL --max-time 30 -o "$dir/current.json" -w '%{http_code}' -- "$2")"; then
    die "could not read the current feed $2"
  fi
  # file:// (tests) has no HTTP status: 000 with a file is a read.
  if [[ "$code" == 404 ]]; then
    : >"$dir/current.json"
    echo "dry run: no feed at $2 yet: publish would create the release $TAG (a pre-release)"
  elif [[ "$code" != 200 && "$code" != 000 ]]; then
    die "the current feed $2 answered HTTP $code"
  fi
  decision="$(cmd_decide "$1" "$dir/current.json")"
  if [[ "$decision" == upload* ]]; then
    echo "dry run: would upload latest.json to the release $TAG with --clobber ($decision)"
  else
    echo "dry run: would leave the feed alone ($decision)"
  fi
}

cmd_publish() {
  [[ $# -eq 2 ]] || usage
  local repo="$1" new="$2" dir rel err decision
  [[ "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || usage
  [[ -f "$new" && "$(basename -- "$new")" == latest.json ]] || die "$new is not a latest.json file"
  [[ -n "$(manifest_version "$new")" ]] || die "$new has no valid version: nothing is uploaded"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  if ! rel="$(gh api "repos/$repo/releases/tags/$TAG" 2>"$dir/err")"; then
    err="$(cat "$dir/err")"
    [[ "$err" == *"HTTP 404"* || "$err" == *"Not Found"* ]] || die "could not read the release $TAG of $repo: $err"
    echo "the release $TAG does not exist yet: creating it (a pre-release, never GitHub's latest)"
    gh release create "$TAG" --repo "$repo" --title "Update feed" --prerelease \
      --notes "The update feed of TableMax: latest.json, read by installed apps to find the newest version (beta or stable). Not a version of TableMax: download it from the versioned releases." \
      || die "could not create the release $TAG"
    rel='{"assets":[]}'
  fi
  : >"$dir/current.json"
  if jq -e '.assets | any(.name == "latest.json")' <<<"$rel" >/dev/null; then
    mkdir -p "$dir/dl"
    gh release download "$TAG" --repo "$repo" --pattern latest.json --dir "$dir/dl" \
      || die "could not download the current feed of the release $TAG"
    mv "$dir/dl/latest.json" "$dir/current.json"
  fi
  decision="$(cmd_decide "$new" "$dir/current.json")"
  echo "$decision"
  if [[ "$decision" == upload* ]]; then
    gh release upload "$TAG" "$new" --repo "$repo" --clobber || die "could not upload $new to the release $TAG"
    echo "ok   the release $TAG serves latest.json $(manifest_version "$new")"
  else
    echo "::notice::the update feed was left alone: $decision"
  fi
}

[[ $# -ge 1 ]] || usage
sub="$1"
shift
case "$sub" in
  compare) cmd_compare "$@" ;;
  decide) cmd_decide "$@" ;;
  plan) cmd_plan "$@" ;;
  publish) cmd_publish "$@" ;;
  *) usage ;;
esac
