#!/usr/bin/env bash
# Fails when a `uses:` in a workflow or composite action is not pinned by a full 40-hex commit sha.
# Local `./` paths are allowed; tags, branches and docker:// references are not (issue #447).
# Usage: bash scripts/check-pinned-actions.sh [dir ...]   (default: .github under the repository root)
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
dirs=("$@")
[[ ${#dirs[@]} -eq 0 ]] && dirs=("$ROOT/.github")

bad=0
while IFS= read -r file; do
  while IFS= read -r hit; do
    line="${hit%%:*}"
    text="${hit#*:}"
    ref="${text#*uses:}"
    ref="${ref%%#*}"                    # drop the trailing comment
    ref="$(echo "$ref" | tr -d " \t\r\"'")"
    [[ "$ref" == ./* ]] && continue
    if ! [[ "$ref" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}$ ]]; then
      echo "unpinned action: $file:$line: uses: $ref (pin it by its full 40-character commit sha)"
      bad=$((bad + 1))
    fi
  done < <(grep -nE '^[[:space:]]*(-[[:space:]]+)?uses:' "$file")
done < <(find "${dirs[@]}" -type f \( -name '*.yml' -o -name '*.yaml' \) -not -path '*/node_modules/*' | sort)

if [[ "$bad" -gt 0 ]]; then
  echo "$bad unpinned action reference(s)"
  exit 1
fi
echo "every action reference is pinned by commit sha"
