#!/usr/bin/env bash
# Manage the test databases and the test sshd. Usage: test-dbs.sh up|down|env
# To add a DB version: one service in docker-compose.test.yml + one URL below.
#
# Overridable (e.g. to run two worktrees side by side; use the same values for every
# command, `env` included):
#   TABLEMAX_TEST_PROJECT       compose project name     (default tablemax-test)
#   TABLEMAX_TEST_PG_PORT       PostgreSQL 16 host port  (default 54321)
#   TABLEMAX_TEST_MYSQL_PORT    MySQL 8.4 host port      (default 33061)
#   TABLEMAX_TEST_MARIADB_PORT  MariaDB 11.4 host port   (default 33062)
#   TABLEMAX_TEST_TOOLS_DIR     backup tools base folder (default ${XDG_CACHE_HOME:-~/.cache}/tablemax/test-tools;
#                               `env` prints the folder of the pinned list inside it)
#   TABLEMAX_TEST_SSH_PORT      test sshd host port      (default 2222)
#   TABLEMAX_TEST_MONGO_PORT    MongoDB 7.0 host port    (default 27117)
#   TABLEMAX_TEST_MSSQL_PORT    SQL Server 2022 host port (default 14331)
#   TABLEMAX_TEST_CLICKHOUSE_PORT      ClickHouse 25.8 HTTP host port   (default 18123)
#   TABLEMAX_TEST_CLICKHOUSE_TLS_PORT  ClickHouse 25.8 HTTPS host port  (default 18443)
#   TABLEMAX_TEST_REDIS_PORT           Redis 7 host port, plain        (default 63791)
#   TABLEMAX_TEST_REDIS_TLS_PORT       Redis 7 host port, TLS          (default 63792)
#   TABLEMAX_TEST_PG_LOCALE_PORT       French-message PostgreSQL 16 host port (default: chosen
#                                      by Docker, read back by `env`)
#
# SQL Server is on demand (about 2 GB of RAM, an amd64-only image): `up` starts it, and `env`
# prints its URLs, only with TABLEMAX_TEST_SQLSERVER=1. Without it the SQL Server tests skip.
# Any other value (0, true, yes…) is refused by `up` and `env`, never read as "no".
set -euo pipefail

cd "$(dirname "$0")/.."
export TABLEMAX_TEST_PG_PORT="${TABLEMAX_TEST_PG_PORT:-54321}"
export TABLEMAX_TEST_MYSQL_PORT="${TABLEMAX_TEST_MYSQL_PORT:-33061}"
export TABLEMAX_TEST_MARIADB_PORT="${TABLEMAX_TEST_MARIADB_PORT:-33062}"
export TABLEMAX_TEST_SSH_PORT="${TABLEMAX_TEST_SSH_PORT:-2222}"
export TABLEMAX_TEST_MONGO_PORT="${TABLEMAX_TEST_MONGO_PORT:-27117}"
export TABLEMAX_TEST_MSSQL_PORT="${TABLEMAX_TEST_MSSQL_PORT:-14331}"
export TABLEMAX_TEST_CLICKHOUSE_PORT="${TABLEMAX_TEST_CLICKHOUSE_PORT:-18123}"
export TABLEMAX_TEST_CLICKHOUSE_TLS_PORT="${TABLEMAX_TEST_CLICKHOUSE_TLS_PORT:-18443}"
export TABLEMAX_TEST_REDIS_PORT="${TABLEMAX_TEST_REDIS_PORT:-63791}"
export TABLEMAX_TEST_REDIS_TLS_PORT="${TABLEMAX_TEST_REDIS_TLS_PORT:-63792}"

# Where `env` points the TLS and SSH test material. It must match the running stack (every
# checkout generates its own CA and keys), so: the checkout that owns the running stack of
# this compose project (its working_dir label); else, no stack or no docker, this checkout's
# .test-secrets/, else (a worktree before `up`) the main checkout's.
SECRETS_ROOT="$(pwd)"
stack_dir=""
if command -v docker >/dev/null 2>&1; then
  cid="$(docker ps -q --filter "label=com.docker.compose.project=${TABLEMAX_TEST_PROJECT:-tablemax-test}" \
    --filter "label=com.docker.compose.service=pg16" 2>/dev/null | head -1 || true)"
  if [[ -n "$cid" ]]; then
    stack_dir="$(docker inspect -f '{{ index .Config.Labels "com.docker.compose.project.working_dir" }}' "$cid" 2>/dev/null || true)"
  fi
fi
if [[ -n "$stack_dir" && -d "$stack_dir/.test-secrets" ]]; then
  SECRETS_ROOT="$stack_dir"
elif [[ ! -d .test-secrets ]]; then
  main_root="$(cd "$(git rev-parse --git-common-dir 2>/dev/null)/.." 2>/dev/null && pwd || true)"
  [[ -n "$main_root" && -d "$main_root/.test-secrets" ]] && SECRETS_ROOT="$main_root"
fi
COMPOSE=(docker compose -p "${TABLEMAX_TEST_PROJECT:-tablemax-test}" -f docker-compose.test.yml)

PG_URLS="postgres://postgres:tablemax@127.0.0.1:${TABLEMAX_TEST_PG_PORT}/tablemax_test"
MYSQL_URLS="mysql://root:tablemax@127.0.0.1:${TABLEMAX_TEST_MYSQL_PORT}/tablemax_test,mysql://root:tablemax@127.0.0.1:${TABLEMAX_TEST_MARIADB_PORT}/tablemax_test"
# root (every right) and reader (`read` on tablemax_test only), both defined in admin.
MONGO_URLS="mongodb://root:tablemax@127.0.0.1:${TABLEMAX_TEST_MONGO_PORT}/tablemax_test?authSource=admin"
MONGO_READER_URL="mongodb://reader:tablemax@127.0.0.1:${TABLEMAX_TEST_MONGO_PORT}/tablemax_test?authSource=admin"
# ClickHouse over HTTP: tablemax (every right) and reader (readonly = 1, SELECT on
# tablemax_test only). Its HTTPS interface is on TABLEMAX_TEST_CLICKHOUSE_TLS_PORT, same host.
CLICKHOUSE_URLS="http://tablemax:tablemax@127.0.0.1:${TABLEMAX_TEST_CLICKHOUSE_PORT}/tablemax_test"
CLICKHOUSE_READER_URL="http://reader:tablemax@127.0.0.1:${TABLEMAX_TEST_CLICKHOUSE_PORT}/tablemax_test"
# Redis 7, database 0: default (every right) and reader (+@read +@connection -@dangerous);
# the TLS URL is the same server's TLS port.
REDIS_URLS="redis://default:tablemax@127.0.0.1:${TABLEMAX_TEST_REDIS_PORT}/0"
REDIS_READER_URL="redis://reader:tablemax@127.0.0.1:${TABLEMAX_TEST_REDIS_PORT}/0"
REDIS_TLS_URL="rediss://default:tablemax@127.0.0.1:${TABLEMAX_TEST_REDIS_TLS_PORT}/0"
# SQL Server (compose profile `sqlserver`): sa, and reader (db_datareader on tablemax_test
# only); both created with the fake, documented test password.
case "${TABLEMAX_TEST_SQLSERVER:-}" in
  1) SQLSERVER=1 ;;
  "") SQLSERVER=0 ;;
  *)
    # `down` removes everything whatever the value.
    if [[ "${1:-}" != down ]]; then
      echo "$0: TABLEMAX_TEST_SQLSERVER='${TABLEMAX_TEST_SQLSERVER}' is not understood:" \
        "set it to 1 to start SQL Server, or unset it" >&2
      exit 2
    fi
    SQLSERVER=0
    ;;
esac
MSSQL_PROFILE=(--profile sqlserver)
MSSQL_URLS="sqlserver://sa:Tablemax-test-1@127.0.0.1:${TABLEMAX_TEST_MSSQL_PORT}/tablemax_test"
MSSQL_READER_URL="sqlserver://reader:Tablemax-test-1@127.0.0.1:${TABLEMAX_TEST_MSSQL_PORT}/tablemax_test"

# `up -d --wait` (extra arguments, e.g. a profile, go before `up`). When it fails, say why
# (state of every container, the log of each one that is not running, who listens on the
# published host ports), then retry ONCE from clean containers and say so. #781: the mongo7
# container once stopped with exit code 48 ("Address already in use", raised by mongod
# itself, so a bind inside the container) in CI, and the next run passed; the cause could not
# be reproduced (see the compose file), so the next occurrence must explain itself.
compose_up() {
  if "${COMPOSE[@]}" "$@" up -d --wait --build; then
    return 0
  fi
  local stopped svc
  {
    echo "test-dbs: 'compose up --wait' failed; state of the containers:"
    "${COMPOSE[@]}" ps -a || true
    stopped="$("${COMPOSE[@]}" ps -a --format '{{.Service}} {{.State}}' 2>/dev/null \
      | awk '$2 != "running" { print $1 }' || true)"
    for svc in $stopped; do
      echo "test-dbs: log of ${svc} (last 60 lines):"
      "${COMPOSE[@]}" logs --no-color --tail 60 "$svc" || true
    done
    if command -v ss >/dev/null 2>&1; then
      echo "test-dbs: listeners on the published host ports:"
      ss -ltnp 2>/dev/null | grep -E ":(${TABLEMAX_TEST_PG_PORT}|${TABLEMAX_TEST_MYSQL_PORT}|${TABLEMAX_TEST_MARIADB_PORT}|${TABLEMAX_TEST_SSH_PORT}|${TABLEMAX_TEST_MONGO_PORT}|${TABLEMAX_TEST_CLICKHOUSE_PORT}|${TABLEMAX_TEST_CLICKHOUSE_TLS_PORT}|${TABLEMAX_TEST_REDIS_PORT}|${TABLEMAX_TEST_REDIS_TLS_PORT})\\b" || echo "(none)"
    fi
    echo "test-dbs: RETRYING ONCE after removing: ${stopped:-nothing stopped}"
  } >&2
  if [[ -n "$stopped" ]]; then
    # shellcheck disable=SC2086 # the service names are split on purpose
    "${COMPOSE[@]}" "$@" rm -sfv $stopped || true
  fi
  "${COMPOSE[@]}" "$@" up -d --wait --build
}

case "${1:-}" in
  up)
    bash scripts/test-secrets.sh
    # Pinned pg_dump / mysqldump / mariadb-dump for the backup tests (no root).
    bash scripts/test-tools.sh
    if [[ "$SQLSERVER" == 1 ]]; then
      compose_up "${MSSQL_PROFILE[@]}"
      # Databases, fixture schema and the reader login (tests/docker/mssql-init.sql);
      # idempotent. Errors go to stderr (-r0), the "Changed database context" notes nowhere.
      "${COMPOSE[@]}" exec -T mssql /opt/mssql-tools18/bin/sqlcmd -C -S localhost -U sa \
        -P Tablemax-test-1 -b -r0 -i /mssql-init.sql >/dev/null
    else
      compose_up
    fi
    # Client-certificate login role (see tests/docker/pg-ssl.sh); idempotent.
    "${COMPOSE[@]}" exec -T pg16 psql -q -U postgres -d postgres -c \
      "DO \$\$ BEGIN CREATE ROLE certuser LOGIN; EXCEPTION WHEN duplicate_object THEN NULL; END \$\$"
    # Client keys added since the sshd started (it only copies them at start).
    "${COMPOSE[@]}" exec -T sshd \
      install -o tunnel -g tunnel -m 0600 /keys/authorized_keys /home/tunnel/.ssh/authorized_keys
    ;;
  down)
    # With the profile, so a SQL Server started by an earlier `up` goes too.
    "${COMPOSE[@]}" "${MSSQL_PROFILE[@]}" down -v
    ;;
  env)
    echo "export TABLEMAX_TEST_PG_URLS=${PG_URLS}"
    echo "export TABLEMAX_TEST_MYSQL_URLS=${MYSQL_URLS}"
    # PostgreSQL with French messages (service pg16fr), not part of the PG_URLS matrix: its own
    # variable, and nothing printed (the tests skip) while that server is not running.
    locale_addr="$("${COMPOSE[@]}" port pg16fr 5432 2>/dev/null | head -1 || true)"
    if [[ -n "$locale_addr" ]]; then
      echo "export TABLEMAX_TEST_PG_LOCALE_URL=postgres://postgres:tablemax@127.0.0.1:${locale_addr##*:}/tablemax_test"
    fi
    echo "export TABLEMAX_TEST_MONGO_URLS='${MONGO_URLS}'"
    echo "export TABLEMAX_TEST_MONGO_READER_URL='${MONGO_READER_URL}'"
    echo "export TABLEMAX_TEST_CLICKHOUSE_URLS='${CLICKHOUSE_URLS}'"
    echo "export TABLEMAX_TEST_CLICKHOUSE_READER_URL='${CLICKHOUSE_READER_URL}'"
    echo "export TABLEMAX_TEST_CLICKHOUSE_TLS_PORT=${TABLEMAX_TEST_CLICKHOUSE_TLS_PORT}"
    echo "export TABLEMAX_TEST_REDIS_URLS='${REDIS_URLS}'"
    echo "export TABLEMAX_TEST_REDIS_READER_URL='${REDIS_READER_URL}'"
    echo "export TABLEMAX_TEST_REDIS_TLS_URL='${REDIS_TLS_URL}'"
    # The backup tools of scripts/test-tools.sh, installed by `up` (shared by every checkout):
    # the folder of this checkout's pinned list, under TABLEMAX_TEST_TOOLS_DIR.
    tools_dir="$(bash scripts/test-tools.sh --print-dir)"
    echo "export TABLEMAX_TEST_TOOLS_DIR=${tools_dir}"
    echo "export TABLEMAX_TEST_TLS_DIR=${SECRETS_ROOT}/.test-secrets/tls"
    echo "export TABLEMAX_TEST_SSH=127.0.0.1:${TABLEMAX_TEST_SSH_PORT}"
    echo "export TABLEMAX_TEST_SSH_DIR=${SECRETS_ROOT}/.test-secrets/ssh"
    if [[ "$SQLSERVER" == 1 ]]; then
      echo "export TABLEMAX_TEST_MSSQL_URLS=${MSSQL_URLS}"
      echo "export TABLEMAX_TEST_MSSQL_READER_URL=${MSSQL_READER_URL}"
    fi
    # Redis and SQL Server are experimental until they ship (flags.rs); each name is removed
    # with its flag. MongoDB left the list with #76 and ClickHouse with #367: their tests
    # prove the default build connects.
    echo "export TABLEMAX_EXPERIMENTAL=redis,sqlserver"
    ;;
  *)
    echo "usage: $0 up|down|env" >&2
    exit 2
    ;;
esac
