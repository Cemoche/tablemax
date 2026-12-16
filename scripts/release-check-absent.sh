#!/usr/bin/env bash
# Fails when the repository already has a release for <tag>, published or DRAFT. The publish
# job of .github/workflows/release.yml runs it first: it must start from nothing, or a re-run
# after a failure part-way (a draft left by `gh release create --draft`, or a draft whose
# `gh release edit --draft=false` failed) would make a second release for the same tag.
# Drafts have no tag yet, so they are found in the list of releases (`gh api`, which lists
# them for a token that can push, as the publish job's).
# Usage: bash scripts/release-check-absent.sh <owner/repo> <tag>   (GH_TOKEN in the environment)
# Exit: 0 none, 1 one exists (what to do is printed), 2 usage or the list could not be read.
set -euo pipefail

repo="${1:-}"
tag="${2:-}"
if [[ ! "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ || ! "$tag" =~ ^v[0-9A-Za-z.+-]+$ ]]; then
  echo "Usage: bash scripts/release-check-absent.sh <owner/repo> <tag>" >&2
  exit 2
fi

# The tag matched the pattern above: it is safe inside the jq string.
filter=".[] | select(.tag_name == \"$tag\") | (if .draft then \"draft\" else \"release\" end) + \" \" + .html_url"
if ! found="$(gh api "repos/$repo/releases?per_page=100" --paginate --jq "$filter")"; then
  echo "error: could not list the releases of $repo: nothing is published" >&2
  exit 2
fi
if [[ -n "$found" ]]; then
  echo "error: $repo already has a release for $tag; nothing is published:" >&2
  printf '  %s\n' "$found" >&2
  echo "A draft is what a failed publish leaves: check its files, then publish it by hand" >&2
  echo "(gh release edit $tag --draft=false) or delete it (gh release delete $tag --yes, the" >&2
  echo "tag stays) and re-run. A published release is never replaced: make a new version." >&2
  exit 1
fi
echo "ok   no release or draft for $tag yet"
