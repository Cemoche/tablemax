#!/usr/bin/env bash
# The curated notes of a release: docs/release-notes/<version>.md, written by hand in the
# version PR (docs/release-notes/README.md says what goes in it and what never does).
# Usage:
#   bash scripts/release-notes.sh check <version>   prints the file's path; exits 1 when it is
#                                                   missing or blank
#   bash scripts/release-notes.sh body <version>    prints the GitHub Release body: the install
#                                                   and checksum text, then the notes file
# <version> without v (e.g. 0.2.0-beta.1). RELEASE_ROOT overrides the repository root.
# The notes file is copied as it is (cat): its content never goes through a command line, a
# heredoc or an expansion, so nothing in it can run or change the install text.
set -euo pipefail

ROOT="${RELEASE_ROOT:-$(cd "$(dirname "$0")/.." && pwd)}"

usage() {
  echo "Usage: bash scripts/release-notes.sh check|body <version>" >&2
  exit 2
}

cmd="${1:-}"
version="${2:-}"
[[ "$cmd" == check || "$cmd" == body ]] || usage
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "error: '$version' is not a version (expected <major>.<minor>.<patch>[-suffix], without v)" >&2
  exit 1
fi
rel="docs/release-notes/$version.md"
file="$ROOT/$rel"

if [[ ! -f "$file" ]]; then
  echo "error: no release notes for $version: write $rel in the version PR (docs/release-notes/README.md)" >&2
  exit 1
fi
if ! grep -q '[^[:space:]]' "$file"; then
  echo "error: $rel is empty: write what this release changes for its users" >&2
  exit 1
fi

if [[ "$cmd" == check ]]; then
  echo "$rel"
  exit 0
fi

# Only $version is expanded here; it matched the pattern above.
cat <<EOF
## Install

**Windows** 10 (version 1809 or later) and 11, x64: download \`TableMax_${version}_x64-setup.exe\` and run it. It installs for your user only, without administrator rights.

- The installer is **not signed**: TableMax has no code-signing certificate, so Windows cannot tell who made the file and SmartScreen shows "Windows protected your PC". Check the download first (next line), then choose **More info → Run anyway**.
- Check the download: in PowerShell, \`Get-FileHash TableMax_${version}_x64-setup.exe -Algorithm SHA256\` must print the hash written before that file name in \`SHA256SUMS\` (upper or lower case). It shows that the file is the one published here, complete and unchanged; it is not a signature.

**Linux** x86_64, built on Ubuntu 22.04: runs on Ubuntu 22.04 / Debian 12 and newer.

- **Ubuntu / Debian**: download the \`.deb\`, then \`sudo apt install ./TableMax_${version}_amd64.deb\` and run \`tablemax\`.
- **Other distributions**: download the \`.AppImage\`, \`chmod +x\` it and run it (needs FUSE: \`fusermount3\` or \`fusermount\`; otherwise \`APPIMAGE_EXTRACT_AND_RUN=1\`).
- Check the download: \`sha256sum -c SHA256SUMS --ignore-missing\`.

**macOS** 13.3 or later, Apple Silicon and Intel (one universal app), **experimental**: download \`TableMax_${version}_universal.dmg\`, open it and drag TableMax to Applications **first**, then start it from Applications.

- The app is **signed ad hoc and not notarised**: TableMax has no Apple Developer ID, so macOS cannot check who made it and refuses the first launch with a message that Apple could not check it for malware. Check the download first (last line), close that message (never **Move to Trash**), then:
  - **macOS 13 and 14**: in Finder ▸ Applications, Control-click TableMax ▸ **Open**, then **Open**; or System Settings ▸ Privacy & Security ▸ **Open Anyway**.
  - **macOS 15 and later**: only System Settings ▸ Privacy & Security ▸ **Open Anyway**, after one refused launch; enter your login password, then choose **Open**. A Mac managed by an organisation may hide this button.
- Check the download: in Terminal, in the folder of the DMG and \`SHA256SUMS\`, \`shasum -a 256 -c SHA256SUMS --ignore-missing\` (macOS has no \`sha256sum\`).

EOF
cat -- "$file"
