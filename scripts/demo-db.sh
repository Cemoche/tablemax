#!/usr/bin/env bash
# Seed a "shop" demo database (tablemax_demo; MongoDB: shop) into the test containers and a
# SQLite file, then register one TableMax connection per engine. Usage: demo-db.sh [--no-register]
# Re-running drops and recreates the demo data. Requires: docker, sqlite3, test-dbs.sh up.
# SQL Server is on demand (about 2 GB of RAM): TABLEMAX_DEMO_SQLSERVER=1 also starts it, seeds
# the database `shop` and registers "Demo · SQL Server" (like TABLEMAX_TEST_SQLSERVER=1 for the
# tests). Never started without that variable.
# ClickHouse is part of the default test stack: its database `tablemax_demo` (events, daily_events,
# country_names, recent_events) is seeded from scripts/demo/clickhouse.sql and "Demo · ClickHouse"
# is registered.
set -euo pipefail

cd "$(dirname "$0")/.."
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/io.github.cemoche.tablemax"
SQLITE_FILE="$DATA_DIR/demo/shop.sqlite"
APP_DB="$DATA_DIR/app.db"
# Same overrides as scripts/test-dbs.sh.
PROJECT="${TABLEMAX_TEST_PROJECT:-tablemax-test}"
PG_PORT="${TABLEMAX_TEST_PG_PORT:-54321}"
MYSQL_PORT="${TABLEMAX_TEST_MYSQL_PORT:-33061}"
MARIADB_PORT="${TABLEMAX_TEST_MARIADB_PORT:-33062}"
MONGO_PORT="${TABLEMAX_TEST_MONGO_PORT:-27117}"
MSSQL_PORT="${TABLEMAX_TEST_MSSQL_PORT:-14331}"
CLICKHOUSE_PORT="${TABLEMAX_TEST_CLICKHOUSE_PORT:-18123}"
case "${TABLEMAX_DEMO_SQLSERVER:-}" in
  1) DEMO_SQLSERVER=1 ;;
  "") DEMO_SQLSERVER=0 ;;
  *) echo "$0: TABLEMAX_DEMO_SQLSERVER='${TABLEMAX_DEMO_SQLSERVER}' is not understood: use 1 or leave it unset." >&2; exit 2 ;;
esac
# test-dbs.sh starts the mssql service only with TABLEMAX_TEST_SQLSERVER=1.
if [[ "$DEMO_SQLSERVER" == 1 ]]; then export TABLEMAX_TEST_SQLSERVER=1; fi

bash scripts/test-dbs.sh up

echo "seeding postgres 16…"
docker exec "$PROJECT-pg16-1" psql -U postgres -q \
  -c "DROP DATABASE IF EXISTS tablemax_demo" -c "CREATE DATABASE tablemax_demo" 2>&1 | grep -v NOTICE || true
docker exec -i "$PROJECT-pg16-1" psql -U postgres -d tablemax_demo -q -v ON_ERROR_STOP=1 \
  < scripts/demo/postgres.sql

for svc in mysql8:mysql mariadb11:mariadb; do
  container="$PROJECT-${svc%%:*}-1"
  cli="${svc##*:}"
  echo "seeding ${svc%%:*}…"
  docker exec "$container" "$cli" -uroot -ptablemax \
    -e "DROP DATABASE IF EXISTS tablemax_demo; CREATE DATABASE tablemax_demo CHARACTER SET utf8mb4" \
    2>&1 | grep -v "Using a password" || true
  docker exec -i "$container" "$cli" --default-character-set=utf8mb4 -uroot -ptablemax tablemax_demo \
    < scripts/demo/mysql.sql 2>&1 | grep -v "Using a password" || true
done

echo "seeding mongo7…"
docker exec -i "$PROJECT-mongo7-1" mongosh --quiet -u root -p tablemax --authenticationDatabase admin \
  < scripts/demo/mongo.js

echo "seeding clickhouse 25.8…"
# tablemax / tablemax is the fake, documented user of the test stack (every right). The file drops
# and recreates the database; a million rows take a few seconds.
docker exec -i "$PROJECT-clickhouse25-1" clickhouse-client --user tablemax --password tablemax \
  --multiquery < scripts/demo/clickhouse.sql

if [[ "$DEMO_SQLSERVER" == 1 ]]; then
  echo "seeding sql server 2022…"
  # sa and its password are the fake, documented ones of the test stack (-b: stop at an error).
  sqlcmd_in() { docker exec -i "$PROJECT-mssql-1" /opt/mssql-tools18/bin/sqlcmd -C -S localhost -U sa -P Tablemax-test-1 -b -r0 "$@"; }
  sqlcmd_in -Q "IF DB_ID(N'shop') IS NOT NULL BEGIN ALTER DATABASE shop SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE shop; END; CREATE DATABASE shop" >/dev/null
  sqlcmd_in -d shop < scripts/demo/sqlserver.sql >/dev/null
fi

echo "seeding sqlite → $SQLITE_FILE"
# Owner-only, like the data directory TableMax creates (it tightens an existing one too).
(umask 077 && mkdir -p "$(dirname "$SQLITE_FILE")")
rm -f "$SQLITE_FILE"
sqlite3 -bail "$SQLITE_FILE" < scripts/demo/sqlite.sql

if [[ "${1:-}" == "--no-register" ]]; then
  exit 0
fi
if pgrep -x tablemax >/dev/null; then
  echo "TableMax is running: close it, then re-run to register the demo connections." >&2
  exit 1
fi
if [[ ! -f "$APP_DB" ]]; then
  echo "No $APP_DB yet: launch TableMax once, close it, then re-run." >&2
  exit 1
fi

# Passwords are never stored: the server connections use "ask" (password: tablemax).
conn() { # id name color env kind port user database sqlite_path password_mode
  local db sqlite
  db=$([[ -n "$8" ]] && echo "\"$8\"" || echo null)
  sqlite=$([[ -n "$9" ]] && echo "\"$9\"" || echo null)
  local host=$([[ "$5" == sqlite ]] && echo "" || echo 127.0.0.1)
  local json="{\"id\":\"$1\",\"name\":\"$2\",\"color\":\"$3\",\"envTag\":\"$4\",\"kind\":\"$5\",\"host\":\"$host\",\"port\":$6,\"user\":\"$7\",\"database\":$db,\"sqlitePath\":$sqlite,\"passwordMode\":\"${10}\",\"group\":\"Demo\"}"
  sqlite3 "$APP_DB" "INSERT OR REPLACE INTO connections (id, name, config_json) VALUES ('$1', '$2', '$json')"
}
conn demo-sqlite  "Demo · SQLite"      swatch-2 local   sqlite  0     ""       ""              "$SQLITE_FILE" none
conn demo-pg      "Demo · Postgres 16" swatch-1 dev     postgres "$PG_PORT" postgres tablemax_demo ""             ask
conn demo-mysql   "Demo · MySQL 8"     swatch-3 staging mySql   "$MYSQL_PORT" root     tablemax_demo   ""             ask
conn demo-mariadb "Demo · MariaDB 11"  swatch-5 prod    mariaDb "$MARIADB_PORT" root     tablemax_demo   ""             ask
# MongoDB: TLS off (the test server takes both), its own settings, authentication on admin.
mongo_json="{\"id\":\"demo-mongo\",\"name\":\"Demo · MongoDB\",\"color\":\"swatch-4\",\"envTag\":\"dev\",\"kind\":\"mongoDb\",\"host\":\"127.0.0.1\",\"port\":$MONGO_PORT,\"user\":\"root\",\"database\":\"shop\",\"sqlitePath\":null,\"passwordMode\":\"ask\",\"group\":\"Demo\",\"ssl\":{\"mode\":\"disable\"},\"mongo\":{\"srv\":false,\"extraHosts\":[],\"authSource\":\"admin\",\"authMechanism\":\"default\",\"replicaSet\":null,\"options\":[]}}"
sqlite3 "$APP_DB" "INSERT OR REPLACE INTO connections (id, name, config_json) VALUES ('demo-mongo', 'Demo · MongoDB', '$mongo_json')"
# ClickHouse: HTTP interface, TLS off (the HTTPS port needs the test CA), the user `tablemax`.
clickhouse_json="{\"id\":\"demo-clickhouse\",\"name\":\"Demo · ClickHouse\",\"color\":\"swatch-2\",\"envTag\":\"dev\",\"kind\":\"clickHouse\",\"host\":\"127.0.0.1\",\"port\":$CLICKHOUSE_PORT,\"user\":\"tablemax\",\"database\":\"tablemax_demo\",\"sqlitePath\":null,\"passwordMode\":\"ask\",\"group\":\"Demo\",\"ssl\":{\"mode\":\"disable\"}}"
sqlite3 "$APP_DB" "INSERT OR REPLACE INTO connections (id, name, config_json) VALUES ('demo-clickhouse', 'Demo · ClickHouse', '$clickhouse_json')"
registered=6
if [[ "$DEMO_SQLSERVER" == 1 ]]; then
  # TLS prefer (what a local server gets by default: encrypted, certificate not checked). The
  # server password is `Tablemax-test-1` (SQL Server refuses a simpler one); never stored.
  mssql_json="{\"id\":\"demo-sqlserver\",\"name\":\"Demo · SQL Server\",\"color\":\"swatch-6\",\"envTag\":\"dev\",\"kind\":\"sqlServer\",\"host\":\"127.0.0.1\",\"port\":$MSSQL_PORT,\"user\":\"sa\",\"database\":\"shop\",\"sqlitePath\":null,\"passwordMode\":\"ask\",\"group\":\"Demo\",\"ssl\":{\"mode\":\"prefer\"}}"
  sqlite3 "$APP_DB" "INSERT OR REPLACE INTO connections (id, name, config_json) VALUES ('demo-sqlserver', 'Demo · SQL Server', '$mssql_json')"
  registered=7
fi
echo "registered $registered demo connections (server password: tablemax; SQL Server: Tablemax-test-1)"
