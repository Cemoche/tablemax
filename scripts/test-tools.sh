#!/usr/bin/env bash
# Install the native backup tools the backup tests drive, under
# BASE = ${TABLEMAX_TEST_TOOLS_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/tablemax/test-tools}
# (outside the repository, shared by every worktree), in the folder <dir> = BASE/<the first
# 12 hex digits of the fingerprint below>:
#   <dir>/pg16/bin/{pg_dump,pg_restore,psql}           PostgreSQL 16 client
#   <dir>/mysql80/bin/{mysqldump,mysql}                MySQL 8.0 client
#   <dir>/mariadb1011/bin/{mariadb-dump,mariadb}       MariaDB 10.11 client
#   <dir>/mariadb114/bin/mariadb-dump                  MariaDB 11.4 client (Connector/C 3.4)
# Each file is a `#!/bin/sh` wrapper that sets LD_LIBRARY_PATH to the extracted libraries and
# execs the extracted binary, so the tools run on a machine that has none of them. Called by
# `scripts/test-dbs.sh up`; `scripts/test-dbs.sh env` prints TABLEMAX_TEST_TOOLS_DIR=<dir>
# (`test-tools.sh --print-dir`, which installs nothing).
#
# Sources: the Ubuntu 24.04 (noble) release pocket, whose pool files are never removed, and
# for MariaDB 11.4 MariaDB's own archive (archive.mariadb.org, every release kept, built for
# noble). Each .deb is fetched by its exact URL, checked against the SHA-256 written below,
# and unpacked with `dpkg-deb -x`: no root, no apt (the MySQL and MariaDB clients conflict in
# apt, here they sit side by side). Versions: pg_dump 16 (the test PostgreSQL is 16: "same
# version" path), mysqldump 8.0 (the test MySQL is 8.4: "older tool" path), mariadb-dump
# 10.11 (the test MariaDB is 11.4: same, Connector/C 3.3) and mariadb-dump 11.4.10 (same
# series as the server, Connector/C 3.4.9: zero-configuration TLS, #977). Libraries the
# packages need and a bare runner may lack (libncurses6, libedit2) are pinned too; `ldd`
# must show no "not found" at the end.
#
# Idempotent: <dir>/.installed holds the fingerprint of the pinned list below; with the same
# fingerprint nothing is downloaded. A changed list gets a folder of its own beside the old
# ones, so an existing BASE picks it up with no manual step, and a checkout still on the old
# list keeps using its folder (an install of the first layout, files directly in BASE, is
# left alone the same way). Old folders can be deleted by hand. TABLEMAX_TEST_TOOLS_DIR may
# also be a finished install of this very list (what `env` printed): it is used as is.
# Only amd64 is supported.
#
# To change a pin: edit PKGS (for noble, the line from its Packages index: Filename, SHA256;
# for MariaDB, the Packages index of
# https://archive.mariadb.org/mariadb-<version>/repo/ubuntu/dists/noble/main/binary-amd64/).
set -euo pipefail

cd "$(dirname "$0")/.."
# Outside the repository, shared by every worktree: one download per machine.
BASE="${TABLEMAX_TEST_TOOLS_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/tablemax/test-tools}"
MIRROR="${TABLEMAX_TEST_TOOLS_MIRROR:-http://archive.ubuntu.com/ubuntu}"
MARIADB_ARCHIVE="https://archive.mariadb.org/mariadb-11.4.10/repo/ubuntu"

# name|pool path (under MIRROR) or https URL|sha256
PKGS='
postgresql-client-16|pool/main/p/postgresql-16/postgresql-client-16_16.2-1ubuntu4_amd64.deb|d9f308ba17d9ac027d3a44fd07e5464e3d69407fb609a7d3ecd6e81937e5282d
libpq5|pool/main/p/postgresql-16/libpq5_16.2-1ubuntu4_amd64.deb|1e0fc42cdf4de9323e454a7bb3ccdf3efc087784b396a094da92d79ba3a707d5
mysql-client-core-8.0|pool/main/m/mysql-8.0/mysql-client-core-8.0_8.0.36-2ubuntu3_amd64.deb|fda22fc012bcbc4e090e71c371aac3fb37c017b4580c4253dcc443e59a9d80cb
mariadb-client|pool/universe/m/mariadb/mariadb-client_10.11.7-2ubuntu2_amd64.deb|08fd4dc5894c10c17cbb09b24f0cf24534bee9b7ec2495d9a598e4b149ff2839
mariadb-client-core|pool/universe/m/mariadb/mariadb-client-core_10.11.7-2ubuntu2_amd64.deb|be7c0781af8433c319ca7ffb49991744c544e4b39de0a84ba1d8d0c657530911
libmariadb3|pool/universe/m/mariadb/libmariadb3_10.11.7-2ubuntu2_amd64.deb|d48b626fba31317d8997ce5f6a9bda84bb018fa79fa44ef477c16de790570809
libncurses6|pool/main/n/ncurses/libncurses6_6.4+20240113-1ubuntu2_amd64.deb|f2b8efe3a3e2f622c5266d5a1301048306441885d2bbebc02685cb8c2d097537
libedit2|pool/main/libe/libedit/libedit2_3.1-20230828-1build1_amd64.deb|3afbc8ddf835049dd4d88275b9d13680e4c4cdd59e191cbd63424152cc08e00e
mariadb-client-11.4|'"$MARIADB_ARCHIVE"'/pool/main/m/mariadb/mariadb-client_11.4.10+maria~ubu2404_amd64.deb|d96f1058a3599dc88845c36917e315263909aa5a4dc18af412196bcfdb64ab23
'
# The wrappers' shape is part of the fingerprint.
WRAPPER_VERSION=1

die() { echo "test-tools: $*" >&2; exit 1; }

fingerprint="$(printf '%s\n%s\n' "$WRAPPER_VERSION" "$PKGS" | sha256sum | cut -d' ' -f1)"
# BASE itself when it is a finished install of this list, else this list's own folder in it.
if [[ "$(cat "$BASE/.installed" 2>/dev/null || true)" == "$fingerprint" ]]; then
  ROOT="$BASE"
else
  ROOT="$BASE/${fingerprint:0:12}"
fi
case "${1:-}" in
  "") ;;
  --print-dir) echo "$ROOT"; exit 0 ;;
  --fingerprint) echo "$fingerprint"; exit 0 ;;
  *) die "usage: $0 [--print-dir|--fingerprint]" ;;
esac

for c in curl dpkg-deb sha256sum ldd; do
  command -v "$c" >/dev/null 2>&1 || die "'$c' is required"
done
[[ "$(uname -m)" == x86_64 ]] || die "only x86_64 Linux is supported (the pinned packages are amd64)"

witness="$ROOT/.installed"
if [[ -f "$witness" ]]; then
  [[ "$(cat "$witness")" == "$fingerprint" ]] \
    || die "$ROOT was installed from a different list of packages: delete it (rm -rf $ROOT) and run scripts/test-tools.sh again"
  exit 0
fi
[[ ! -e "$ROOT" ]] || die "$ROOT exists without a finished install: delete it (rm -rf $ROOT) and run scripts/test-tools.sh again"

# Build in a staging folder, then rename it: two worktrees running `up` at once never see a
# half installed folder (the loser of the rename throws its copy away).
FINAL="$ROOT"
ROOT="$FINAL.stage.$$"
trap 'rm -rf "$ROOT"' EXIT
mkdir -p "$(dirname "$FINAL")"

mkdir -p "$ROOT/dl" "$ROOT/pkg"
while IFS='|' read -r name path sha; do
  [[ -n "$name" ]] || continue
  file="$ROOT/dl/${path##*/}"
  url="$path"
  [[ "$url" == https://* ]] || url="$MIRROR/$path"
  if [[ ! -f "$file" ]]; then
    # -L: archive.mariadb.org redirects to its mirrors (the SHA-256 is what is trusted).
    curl -fsSL --retry 3 --connect-timeout 15 --max-time 180 -o "$file.part" "$url" \
      || die "download of $name failed ($url)"
    mv "$file.part" "$file"
  fi
  echo "$sha  $file" | sha256sum -c --status - || { rm -f "$file"; die "SHA-256 of $name does not match the pinned one"; }
  dpkg-deb -x "$file" "$ROOT/pkg/$name"
done <<<"$PKGS"

lib_path() {
  local p="" n
  for n in "$@"; do p="$p:\$d/pkg/$n/usr/lib/x86_64-linux-gnu"; done
  echo "${p#:}"
}

# wrap <family dir> <extracted binary relative to pkg/> <name> <libs package>...
wrap() {
  local family="$1" bin="$2" name="$3"
  shift 3
  mkdir -p "$ROOT/$family/bin"
  [[ -x "$ROOT/pkg/$bin" ]] || die "$bin is not in the package"
  {
    echo '#!/bin/sh'
    echo 'd=$(cd "$(dirname "$0")/../.." && pwd)'
    echo "LD_LIBRARY_PATH=\"$(lib_path "$@")\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}\""
    echo 'export LD_LIBRARY_PATH'
    echo "exec \"\$d/pkg/$bin\" \"\$@\""
  } >"$ROOT/$family/bin/$name"
  chmod 0755 "$ROOT/$family/bin/$name"
}

pgbin=postgresql-client-16/usr/lib/postgresql/16/bin
for t in pg_dump pg_restore psql; do
  wrap pg16 "$pgbin/$t" "$t" libpq5
done
for t in mysqldump mysql; do
  wrap mysql80 "mysql-client-core-8.0/usr/bin/$t" "$t"
done
wrap mariadb1011 mariadb-client/usr/bin/mariadb-dump mariadb-dump libmariadb3 libncurses6 libedit2
wrap mariadb1011 mariadb-client-core/usr/bin/mariadb mariadb libmariadb3 libncurses6 libedit2
# Connector/C is linked into MariaDB's own build of the tool: no libmariadb3 to pin.
wrap mariadb114 mariadb-client-11.4/usr/bin/mariadb-dump mariadb-dump

# Every binary must find all its libraries (a missing one would only show at run time).
missing=0
for f in "$ROOT"/pg16/bin/* "$ROOT"/mysql80/bin/* "$ROOT"/mariadb1011/bin/* "$ROOT"/mariadb114/bin/*; do
  real="$(sed -n 's/^exec "\$d\/\(.*\)" "\$@"$/\1/p' "$f")"
  # The wrapper's own library path, evaluated with d = $ROOT.
  paths="$(sed -n 's/^LD_LIBRARY_PATH="\(.*\)\${LD_LIBRARY_PATH.*$/\1/p' "$f")"
  d="$ROOT"
  libs="$(eval "echo \"$paths\"")"
  out="$(LD_LIBRARY_PATH="$libs" ldd "$ROOT/$real" 2>&1 || true)"
  if grep -q 'not found' <<<"$out"; then
    echo "test-tools: $f has missing libraries:" >&2
    grep 'not found' <<<"$out" >&2
    missing=1
  fi
done
(( missing == 0 )) || die "missing libraries (see above): add the package that ships them to PKGS"

echo "$fingerprint" >"$ROOT/.installed"
if mv -T "$ROOT" "$FINAL" 2>/dev/null; then
  trap - EXIT
else
  [[ "$(cat "$FINAL/.installed" 2>/dev/null)" == "$fingerprint" ]] || die "could not install into $FINAL"
fi
echo "test-tools: installed in $FINAL"
