# ClickHouse step 1 — manual check (for a human)

Plan: `docs/superpowers/plans/2026-12-08-tablemax-clickhouse-01.md` (Task 15, #367). The pull
request that removes the experimental flag (the draft one) stays a draft until this list is done.

**Nothing in this file has been checked on a real window yet.** Tick the boxes as you go, note what
you saw, attach a screenshot where a line says "shot" (the plan asks for screenshots of the three
connections, the sidebar, the grid, the structure and the SQL tab). The column "Automated" names
the tests that cover the backend side (CI, `src-tauri/tests/`); what they cannot show is the
window: what is drawn, focus, keys, dialogs. Passwords here are the fake, documented test ones
(`tablemax` for the users `tablemax` and `reader`).

## Setup

```bash
bash scripts/test-dbs.sh up                             # ClickHouse 25.8 on 127.0.0.1:18123 (HTTP) and 18443 (HTTPS), the test sshd on 2222
pnpm tauri dev                                          # once, then close the window (creates app.db)
pnpm demo:db                                            # seeds the database tablemax_demo and adds "Demo · ClickHouse"
pnpm tauri dev
```

(This branch has no experimental flag: ClickHouse is in every build.) Check the seed first:

```bash
docker exec tablemax-test-clickhouse25-1 clickhouse-client --user tablemax --password tablemax --query \
  "SELECT (SELECT count() FROM tablemax_demo.events), (SELECT count() FROM tablemax_demo.daily_events), \
          (SELECT count() FROM system.dictionaries WHERE database = 'tablemax_demo'), \
          (SELECT count() FROM system.tables WHERE database = 'tablemax_demo' AND engine = 'View')"
```

It prints `1000000`, a number between 1 and 1440 (`daily_events` is summed in the background),
`1` and `1`. The seed was written without a server at hand: if the script fails, note the error
and fix `scripts/demo/clickhouse.sql` first.

- [ ] Seed ran: 1,000,000 events, the materialized view, the dictionary and the view exist.

Test-stack facts used below: the container is `tablemax-test-clickhouse25-1` (SSH name
`clickhouse25`, HTTP `8123`, HTTPS `8443` inside the compose network); users `tablemax` (every
right) and `reader` (`readonly = 1`, `SELECT` on `tablemax_test` only); TLS certificates in
`.test-secrets/tls/` (CA `ca.pem`).

## 1. The flag and the form

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Start WITHOUT `TABLEMAX_EXPERIMENTAL` (check with `env \| grep TABLEMAX_`), `Ctrl+N`, open the driver list | ClickHouse is listed after SQLite (and SQL Server), before MongoDB; a saved ClickHouse connection opens with no note about a flag | `clickhouse_visible_without_flag` (App, ConnectionForm), `clickhouse_connects_without_flag` (Rust) |
| [ ] | Start with `TABLEMAX_EXPERIMENTAL=clickhouse` anyway | Nothing changes: the name is unknown and ignored | `clickhouse_is_not_a_flag` |
| [ ] | Choose ClickHouse | It has its own tile; the form shows Host, Port (`8123`), User (placeholder `default`), Password, Database (placeholder "The user's default database"), SSL mode, Over SSH | ConnectionForm tests |
| [ ] | Change SSL mode to Require, Verify CA, Verify-full, back to Disable | Port follows: `8443` with TLS, `8123` without; a port you typed yourself is not touched | `withClickHousePort` tests |
| [ ] | Type port `9000`, then `9440` | A line says TableMax uses the HTTP interface (8123, or 8443 with TLS) | `ConnectionForm.test.tsx` |
| [ ] | Mode Disable on a remote host name | A clear-text warning that also says the password travels in a request header | `SslSection` tests |
| [ ] | The mode list | No "Prefer"; Disable, Require, Verify CA, Verify-full; CA… and a client certificate and key are offered | `SslSection` tests |
| [ ] | Import from URL…: `clickhouse://tablemax@127.0.0.1:18123/tablemax_demo` | Fields filled, mode Disable, no password | `connectionUrl.test.ts` |
| [ ] | Import from URL…: `clickhouse://tablemax@127.0.0.1:18443/tablemax_demo?sslmode=prefer&readonly=0` | A warning that prefer was read as disable and a warning that `readonly` was dropped; port 8443 with TLS off is flagged | `connectionUrl.test.ts` |
| [ ] | Copy the connection as a URL | `clickhouse://tablemax@127.0.0.1:18123/tablemax_demo`, never a password | `connectionUrl.test.ts` |

## 2. Direct connection: HTTP, HTTPS

Connection `127.0.0.1`, user `tablemax`, password `tablemax`, database `tablemax_demo`. After each
mode: connect, open `events`, disconnect.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | HTTP: port `18123`, mode **Disable** (or **Demo · ClickHouse**) | Connects; the sidebar lists the database; the status shows the connection as not encrypted (shot) | `tests/clickhouse_driver.rs` `connects_and_reports_version_and_readonly_level` |
| [ ] | HTTPS: port `18443`, mode **Require** | Connects; encrypted, certificate not checked | `clickhouse_http.rs` `tls_modes_against_the_https_port` |
| [ ] | HTTPS: **Verify-full**, host `127.0.0.1`, CA… `.test-secrets/tls/ca.pem` | Connects and shows the connection as verified (shot); if the name of the test certificate does not match `127.0.0.1`, the refusal names the host and you note which | `tls_verify_full` |
| [ ] | HTTPS: **Verify-full** with host `127.0.0.1` and NO CA file | Refused with a certificate-untrusted message (self-signed test CA); no password in any message | `tls_modes_against_the_https_port` |
| [ ] | HTTP mode **Disable** on port `18443` | A message that the port speaks TLS (not a bare protocol error), within a few seconds | `wrong_port_for_the_tls_mode_says_so` |
| [ ] | HTTPS mode on port `18123` | A message that TLS is unavailable on that port, within a few seconds | `#896`, same test |
| [ ] | Wrong password | An authentication error with a fixed text; the server's text and the password are not shown; the form stays | `wrong_password_is_auth` |
| [ ] | Unknown database in Database | A not-found message, no crash | `connects_and_reports_version_and_readonly_level` family |
| [ ] | Password storage **Ask each time**, then **Store in keyring**, then **None** (user `default` has no password on the test server: check `tablemax` still needs one) | Each works as for the other engines; "None" is offered for ClickHouse | `connectionDraft` tests |
| [ ] | After connecting, hover or open the connection's details | The server version (25.8) and the user are shown where the other engines show them | `connects_and_reports_version_and_readonly_level` |

## 3. Through SSH

Connection over SSH (SSH host `127.0.0.1`, port `2222`, user `tunnel`, password `tunnel-pass`);
the SSH server reaches the database as `clickhouse25`: use Host `clickhouse25`, Port `8123` (HTTP)
or `8443` (HTTPS) in the database fields.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | HTTP through SSH; **Trust and connect** on the host key dialog | Connects; `events` loads | `clickhouse_http.rs` `through_ssh_http_and_https_verify_full`, `clickhouse_driver.rs` `through_ssh_tunnel` |
| [ ] | While connected: `ss -ltnp` | No new listening port opened by TableMax for this connection | same tests (listening ports) |
| [ ] | HTTPS **Verify-full** through SSH, Host `clickhouse25`, CA… `.test-secrets/tls/ca.pem` | Connects: the certificate is checked against the name the tunnel was given | same |
| [ ] | Stop the SSH server (`docker stop tablemax-test-sshd-1`) while connected, then use the tab | A connection-lost message, not a freeze; reconnect works after `docker start` | lost-link tests |
| [ ] | The same with a SQL tab that runs a statement while the tunnel is closed | The statement fails with the connection-lost message; the tab stays usable after reconnecting | `expired_server_session_is_connection_lost` |

## 4. The sidebar

Connect **Demo · ClickHouse** (database `tablemax_demo`).

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Items | **Tables** lists `countries` and `events` (not the `.inner...` table of the materialized view); **Views** lists `country_names` (dictionary), `daily_events` (materialized view) and `recent_events` (view). Shot | `lists_databases_tables_and_views` |
| [ ] | `Ctrl+K` (switch database) | The server's databases are listed, `system` and `information_schema` included; switching changes the sidebar | `catalog` tests |
| [ ] | Chevron on `events` | The columns with their full types (`LowCardinality(String)`, `Nullable(String)`, `Array(String)`, `Decimal(12, 2)`), in table order | `catalog_lists_columns_in_order` |
| [ ] | Rest the pointer on `events` | A tooltip with the row count and size read from the server (an exact count for a table; estimated or capped for a view) | `counts_exact_from_total_rows_and_capped_for_views` |
| [ ] | `Ctrl+P`, type `daily` | The materialized view is found; open it | palette tests |
| [ ] | Right-click `events` → **Copy CREATE** | The clipboard holds `CREATE TABLE tablemax_demo.events ... ENGINE = MergeTree ... ORDER BY (event_date, user_id)` | `ddl_of_table_view_materialized_view_and_dictionary` |
| [ ] | Close TableMax and start it again | The workspace, the tabs and the selected database come back | session restore tests |

## 5. The grid (read only)

Open `events`.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | The tab | Rows appear at once, ordered by the sorting key (`event_date`, `user_id`); the tab says it is read only and why ("Read-only: rows of this database cannot be edited in the grid yet. Use the SQL editor to change data."). Shot | `page_orders_by_sorting_key_then_user_sort` |
| [ ] | Double-click a cell, `Ctrl+I` (new row), `Ctrl+S`, Delete on a selected row | No edit starts, no pending changes panel, no write is sent (watch `SELECT query FROM system.query_log WHERE type = 'QueryStart' ORDER BY event_time DESC LIMIT 10`: only reads) | `changes_apply_refused_on_clickhouse` |
| [ ] | Click the header of `revenue`, then `duration_ms` (descending), then clear the sort | Pages re-ordered by that column; a third click returns to the key order | `page_orders_by_sorting_key_then_user_sort` |
| [ ] | Page size and next page | The next 1,000 rows (or your setting) follow with no overlap | same |
| [ ] | The count | A count appears and is not "exact" on this size if it is capped; an exact one for `countries` (8 rows) | `filtered_count_capped` |
| [ ] | Filter `country` `=` `FR` | Only `FR` rows; the filtered count updates | `filters_bind_typed_parameters` |
| [ ] | Filter `url` `ILIKE` `%PRODUCTS/1%` | Case-insensitive matches (`/products/1...`) | same |
| [ ] | Filter `note` **contains** `100%` | Only the rows whose note holds `100%` (the `%` is a literal: `100% organic traffic`, not every row starting with `100`) | `contains_escapes_like_metacharacters` |
| [ ] | Filter `coupon` **contains** `%` | Only the rows whose coupon holds a `%` (`SPRING%`) | same |
| [ ] | Filter `coupon` **is null**, then **is not null** | One tenth of the rows each | `filters_bind_typed_parameters` |
| [ ] | Filter **any column** contains `SPRING` | Works without an error on the table (aggregate-state columns are skipped, none here) | `any_column_contains_skips_aggregate_states` |
| [ ] | The **SQL** preview of the filter | The `WHERE` clause with the values, in ClickHouse syntax (shot) | `filters_bind_typed_parameters` |
| [ ] | Raw SQL filter `toYear(event_date) = 2026 AND user_id < 10` | Applies | grid dialect tests |
| [ ] | Cells: `Array(String)` `tags`, a `Decimal(12, 2)` `revenue`, a `Nullable` `coupon`, a `DateTime` | Arrays as a list, decimals with two digits and no rounding, `NULL` shown apart from the text `\N`, times without a time zone shift | `every_type_through_a_page` |
| [ ] | Select rows, copy as TSV, CSV, JSON, then `INSERT` | Each copy is well formed; the INSERT uses ClickHouse quoting | copy tests |
| [ ] | Row detail (`Space` or the detail panel) | Values shown in full, read only | row detail tests |
| [ ] | Open `daily_events`, `country_names` (dictionary) and `recent_events` | Each opens read only; the dictionary lists `code` and `name` | `readonly_user_reads_structure_and_pages` |
| [ ] | A stream engine (create one: `docker exec ... clickhouse-client --user tablemax --password tablemax --query "CREATE TABLE tablemax_demo.feed (a String) ENGINE = Kafka SETTINGS kafka_broker_list = 'kafka:9092', kafka_topic_list = 't', kafka_group_name = 'g', kafka_format = 'TSV'"`), then open `feed` | The server's error is shown (direct select refused); no message is consumed; the app stays usable | `internal_reads_are_guarded_by_the_server` |

## 6. Structure and DDL

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `Alt+2` on `events` | Columns with full type, nullable, default; `coupon` Nullable; the table's primary key shown (not unique) as `(event_date, user_id)`. Shot | `table_info_columns_keys_and_indexes` |
| [ ] | Add a skip index first: `ALTER TABLE tablemax_demo.events ADD INDEX url_idx url TYPE bloom_filter GRANULARITY 4`, reopen the structure | An index `url_idx` with its expression, type and granularity | same |
| [ ] | No foreign keys, no edit controls | The Structure tab is read only: no add or drop column, no index editing | `capabilities` tests |
| [ ] | DDL of `events` | `CREATE TABLE ...` with the engine, `PARTITION BY`, `ORDER BY`, settings | `ddl_of_table_view_materialized_view_and_dictionary` |
| [ ] | DDL of `daily_events`, `recent_events`, `country_names` | The materialized view, the view and `CREATE DICTIONARY` (the dictionary one through `SHOW CREATE DICTIONARY`) | same |
| [ ] | A table with a `MATERIALIZED` or `ALIAS` column (create one with `ALTER TABLE ... ADD COLUMN day_of_week UInt8 MATERIALIZED toDayOfWeek(event_date)`) | The column is marked generated; the default shows its expression | `table_info_columns_keys_and_indexes` |
| [ ] | A column or table name with a backtick, a dot, a space and an accent (create `CREATE TABLE tablemax_demo.`odd ``name.é` (`a b` UInt8) ENGINE = Memory`) | It lists, opens, pages and shows its DDL | `odd_identifiers_round_trip` |

## 7. The SQL editor

Open a query tab on **Demo · ClickHouse**.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Type `select * from ev` | Completion offers `events`; after `events.` or `from events e where e.` the columns; keywords and ClickHouse types and functions are offered; highlighting reads strings, `--` and `/* */` comments, backtick and double-quoted names | `clickhouseDialect`, `completion` tests |
| [ ] | `Ctrl+Enter` on `select * from events` | A result of 1,000 rows (your Auto LIMIT) and the hint "Run adds LIMIT 1000..."; the column header shows the names and the ClickHouse types. Shot | `execute_select_names_types_rows` |
| [ ] | `select * from events limit 5 settings max_threads = 1` and `select 1 settings max_threads = 1` | No second LIMIT; with no LIMIT the clause is added before `SETTINGS` and the statement runs | `autoLimit` tests |
| [ ] | Format (`Ctrl+Shift+F`) on a messy `select` | Formatted in ClickHouse style; with an `INSERT ... VALUES` or a nested block comment the toast says formatting is not available | `formatClickHouse` string, format tests |
| [ ] | Two statements `select 1; select 2` run together | Each statement gives its own result (or the tab runs them in order); no statement is lost | `splitStatements` tests |
| [ ] | `use tablemax_demo;` then, as a SEPARATE run, `select count() from events` | The count works with no database prefix: `USE` holds for the tab | `server_session_keeps_use_set_and_temporary_tables` |
| [ ] | A second SQL tab, `select currentDatabase()` | The connection's database, not the first tab's `USE` | same |
| [ ] | `create temporary table tmp (n UInt8)`, then `insert into tmp values (1)`, `select * from tmp` | The temporary table lives as long as the tab; another tab does not see it | same |
| [ ] | `select number from numbers(50000) limit 50000` | 10,000 rows and a "truncated" banner; the app stays smooth, the grid scrolls; on the server the query is gone from `system.processes` | `rows_capped_and_query_stopped` |
| [ ] | `select repeat('ab', 20000000) as big` (40 MB) | A cell with a preview and the length counted; no freeze; memory of the app stays bounded (watch `top` or the process list) | `tsv`/`session` tests |
| [ ] | `select * from events format JSON limit 3` | The server's raw JSON as text, one row per line, in a `result` column | `own_format_clause_is_shown_as_text` |
| [ ] | `select number, throwIf(number = 50000) from numbers(100000)` | An error with the server's message after rows were already sent; NOT a partial result shown as complete | `mid_stream_exception_is_an_error` |
| [ ] | A syntax error, an unknown table, a division by zero | Each shows the server's message, with its code, and the tab stays usable | `server_errors_keep_code_and_kind` |
| [ ] | `create table tablemax_demo.scratch (n UInt64) engine = MergeTree order by n`, then `insert into tablemax_demo.scratch select number from numbers(1000)` | The second reports 1,000 rows written | `execute_insert_reports_written_rows` |
| [ ] | `describe table events`, `show tables`, `exists table events`, `explain select 1`, `explain pipeline select 1` | Each is a result with columns and rows (reads, no confirmation anywhere) | `execute_select_names_types_rows` |
| [ ] | `select dictGet('tablemax_demo.country_names', 'name', 'FR')` | `France` | n/a |
| [ ] | History and saved queries | The statements run appear in History; a statement with a password in a table function (`select * from remote('h', db.t, 'u', 'secret')`) is NOT recorded | `history` tests (`has_credentials`) |
| [ ] | Comment and uncomment lines (`Ctrl+/`) | `--` comments are toggled | editor tests |

### Cancel

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Run `select count() from numbers(100000000000)` and press Cancel (Esc or the button) | The tab is free in under a second ("Cancelled"); on the server the query is gone within a second or two: `docker exec tablemax-test-clickhouse25-1 clickhouse-client --user tablemax --password tablemax --query "select count() from system.processes where query like '%numbers(100000000000)%' and query not like '%system.processes%'"` prints `0` | `cancel_slow_select_frees_the_session` |
| [ ] | Run another statement right after the cancel | It runs (maybe after a very short wait), never "session is locked" for long | same |
| [ ] | Run `insert into tablemax_demo.scratch select number from numbers(10000000000)` and cancel | Same: free at once, the INSERT SELECT is killed (`system.processes`), the table holds only what was written before | `cancel_insert_select_is_killed` |
| [ ] | Close the SQL tab while a long query runs | The query is killed on the server (`system.processes` empty) | `level_one_close_kills_what_runs` |
| [ ] | Close the connection while a query runs | Same | same |

## 8. Safe mode on a `prod` connection

Edit **Demo · ClickHouse**: tag `prod`, safe mode on (Confirm all queries off). Reconnect.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | The status pill | Shows `prod` | existing UI |
| [ ] | `select count() from events`, `show tables`, `describe table events`, `explain select 1` | Run with no confirmation | `execute_batch_on_prod_confirms_clickhouse_writes_only` |
| [ ] | `insert into scratch values (1)` | A confirmation dialog shows the statement; Cancel leaves the table untouched; Confirm runs it | same |
| [ ] | `drop table scratch`, `truncate table scratch`, `alter table scratch delete where 1`, `optimize table events` | Each asks | `safety` tests |
| [ ] | `select * from remote('127.0.0.1', tablemax_demo.countries)` and `select x as distinct from newfn()` | Both ask (a table function and an unknown function in a table position are treated as writes) | `clickhouse_safety_fuzz.rs`, #624 |
| [ ] | `select 1 settings max_threads = 0` | Asks (a lifted limit) | #624 |
| [ ] | `SET max_threads = 2`: confirm | It runs | `a_set_in_a_sql_tab_asks_for_every_later_statement` (#982) |
| [ ] | Then `select 1` in the SAME tab | Asks for confirmation (only once #982 is merged; before it, runs without asking: note which build you tested) | same |
| [ ] | The same `select 1` in a NEW SQL tab | Runs with no confirmation | same |
| [ ] | Turn **Confirm all queries** on | Every statement asks | existing UI |
| [ ] | Tag the connection back to `dev` | Writes run with no confirmation | existing UI |

## 9. Export

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Right-click `events` → **Export…** → CSV, all rows | A file with 1,000,000 data rows and a header; the progress bar moves; the UI stays smooth; `wc -l` gives 1,000,001 (a few more if a `note` or `url` holds a line break: none does) | `clickhouse_exports_a_table`, `stream_rows.rs` |
| [ ] | Cancel an export half-way | The file is removed; the query is gone from `system.processes` | `stream_rows.rs` cancel and `clickhouse_stream_is_bounded_by_the_byte_budget` |
| [ ] | Export JSON and SQL | The SQL file names the table qualified (`tablemax_demo.events`) and is accepted by `clickhouse-client` for a 100-row filtered export | `transfer_export.rs` |
| [ ] | Export a filtered grid (`country = FR`) | Only the filtered rows | same |
| [ ] | In a SQL tab: the result's **Export…** | Not offered on ClickHouse (known limit, see the follow-ups) | `exportSupport.test.ts` |
| [ ] | Import CSV | Not offered (step 2) | `importSupported` tests |

## 10. The `reader` user (`readonly = 1`)

Create something to read as `tablemax`: `docker exec tablemax-test-clickhouse25-1 clickhouse-client
--user tablemax --password tablemax --multiquery --query "CREATE TABLE IF NOT EXISTS tablemax_test.r
(id UInt32, name String) ENGINE = MergeTree ORDER BY id; INSERT INTO tablemax_test.r VALUES (1,
'a'), (2, 'b')"`. Connection: HTTP `127.0.0.1:18123`, user `reader`, password `tablemax`, database
`tablemax_test`.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Connect | Connects with no error about settings; the sidebar lists `r` | `readonly_user_lists_and_counts_without_settings` |
| [ ] | Open `r`: grid, sort, a filter, the count | Work as for the other user | `readonly_user_reads_structure_and_pages` |
| [ ] | Structure and DDL of `r` | Columns and DDL show; if the skip index list is empty it says nothing is wrong (the reader has no grant on `system.data_skipping_indices`) | same, #972 |
| [ ] | SQL tab `select * from r` | Rows are shown with names and types | `readonly_user_sql_tab` |
| [ ] | `select * from r format JSON` | The server's JSON as text | same |
| [ ] | `insert into r values (3, 'c')` | The server's refusal ("readonly") is shown; nothing written | same |
| [ ] | `set max_threads = 2` | The server's refusal is shown | same |
| [ ] | Run `select count() from numbers(100000000000)`, Cancel | The tab frees at once; the server may keep the query running (the reader cannot `KILL QUERY`); the next statement can wait and say the previous query is still stopping (#689) | `level_one_cancel_without_the_grant_is_reported` |
| [ ] | As `tablemax`: `GRANT SELECT(query_id, user, query) ON system.processes TO reader`, reconnect as `reader`, repeat the cancel; then `REVOKE` it | The cancel now stops the query on the server (gone from `system.processes`) | `level_one_cancel_is_a_kill` |
| [ ] | Database `system` as `reader` | Listed but unreadable tables show the server's access error | access tests |

## 11. Last checks

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Light and dark theme on the grid, structure and SQL tab | No unreadable text | layout suite |
| [ ] | Keyboard only: open the connection, open `events`, filter, open the SQL tab, run, cancel | Possible without the mouse | existing |
| [ ] | Orca (screen reader) on the sidebar and the grid | Objects and cells are announced | existing |
| [ ] | Save a connection with Password storage **Ask each time** and connect, then `sqlite3 <data dir>/app.db "select config_json from connections"` | The saved JSON holds no password; the SQL tab history holds none either | secrets tests |
| [ ] | `docker exec ... --query "select user, query from system.query_log where query like '%tablemax%' limit 5"` | The statements are named by their `query_id` (`tablemax-<uuid>`); no password appears in any text | `clickhouse_http.rs` |
| [ ] | `pnpm build:app`, then the installed app | Connects and runs `select 1` (the rustls, HTTP and SSH paths work in the packaged build) | release smoke tests |

113 checks in the tables, plus the seed check. Tick them all, then mark the second pull request ready.
