# SQL Server step 1 — manual check (for a human)

Plan: `docs/superpowers/plans/2026-12-08-tablemax-sqlserver-01.md` (Task 14, #334). The pull
request that removes the experimental flag stays a draft until this list is done. Run the
window on that PR's branch (the check "visible without flag" needs it).

**Nothing in this file has been checked on a real window yet.** Tick the boxes as you go, note
what you saw, attach a screenshot where a line says "shot". The column "Automated" names the
tests that cover the backend side (CI, `.github/workflows/sqlserver.yml`); what they cannot show
is the window: what is drawn, focus, keys, dialogs. Passwords here are the fake, documented test
ones (`Tablemax-test-1` for SQL Server).

## Setup

```bash
TABLEMAX_TEST_SQLSERVER=1 bash scripts/test-dbs.sh up   # SQL Server 2022 on 127.0.0.1:14331 + the test sshd on 2222 (about 2 GB of RAM)
pnpm tauri dev                                          # once, then close the window (creates app.db)
TABLEMAX_DEMO_SQLSERVER=1 pnpm demo:db                  # seeds the database `shop` and adds "Demo · SQL Server"
pnpm tauri dev
```

Run it on a build WITHOUT `TABLEMAX_EXPERIMENTAL` (SQL Server has no flag since the draft pull
request that this check gates). Check the seed first: `docker exec tablemax-test-mssql-1
/opt/mssql-tools18/bin/sqlcmd -C -S localhost -U sa -P Tablemax-test-1 -d shop -h -1 -Q "SET
NOCOUNT ON; SELECT COUNT(*) FROM sys.tables; SELECT COUNT(*) FROM sys.views"` prints `2` then `1`.
`customers` has 500 rows, `orders` 2000; the procedure is `dbo.orders_of`.

- [ ] Seed ran: 2 tables, 1 view.

## 1. The flag

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Start WITHOUT `TABLEMAX_EXPERIMENTAL`, `Ctrl+N`, open the Driver list | SQL Server is listed after SQLite; its tile is drawn like the others; choosing it shows Host, Port (1433), User, Password, Database | `sql_server_visible_without_flag` (App, ConnectionForm), `sql_server_connects_without_flag` (Rust) |
| [ ] | Start with `TABLEMAX_EXPERIMENTAL=sqlserver` (an old habit) | Nothing changes: the name is not read any more | `sqlserver_is_not_a_flag` |
| [ ] | Form, Host `srv\INST`, then `tcp:srv`, then `(local)`, then `srv,1433` | Named instance, protocol prefix and alias show a fixed message under Host; the comma form splits into Host and Port | `ConnectionForm.test.tsx` (Task 7) |

## 2. Direct connection, the four TLS modes

Connection `127.0.0.1`, port `14331`, user `sa`, password `Tablemax-test-1`, database `shop`.
After each mode: connect, open `customers`, disconnect.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | SSL mode **Disable** | Connects; sidebar lists `dbo` tables and views; the status shows the connection as not verified | `tests/sqlserver_driver.rs` (every mode), `disable_still_encrypts_the_login` |
| [ ] | **Prefer** | Connects; encrypted, certificate not checked | same |
| [ ] | **Require** | Connects; encrypted, certificate not checked | same |
| [ ] | **Verify-full**, no CA file, host `127.0.0.1` | Refused with a certificate-untrusted message (the test certificate is self-signed); no password shown in any message | same |
| [ ] | **Verify-full** with **CA…** `.test-secrets/tls/ca.pem`, host `localhost` | Check the server's certificate: if the test server presents it, it connects; otherwise the refusal names the host name. Note which | same (CA file one certificate) |
| [ ] | **CA…** with a file that holds two certificates (`cat ca.pem ca.pem > /tmp/two.pem`) | Refused before connecting: "the CA file of a SQL Server connection must hold one certificate" | `ca_file_with_two_certificates_is_explained` |
| [ ] | Wrong password | An authentication error with a fixed text; the server's text and the password are not shown; the form stays | `wrong_password_is_auth_error` |
| [ ] | Unknown database in Database | A not-found message, no crash | `unknown_database_is_not_found` |
| [ ] | Port `22` (the sshd of the stack) or `5432` | Refused as not a SQL Server (not a TDS answer), within a few seconds | guard tests |

## 3. Through SSH

Connection to `127.0.0.1:14331` Over SSH (host `127.0.0.1`, port `2222`, user `tunnel`, password
`tunnel-pass`; the SSH server reaches the database as `mssql`, port `1433`: use host `mssql`, port
`1433` in the database fields).

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Connect; **Trust and connect** on the host key dialog | Connects; the grid of `customers` loads | SSH test of `tests/sqlserver_driver.rs` |
| [ ] | While connected: `ss -ltnp` on the machine | No new listening port opened by TableMax for this connection | `common::listening_ports` assertion |
| [ ] | Verify-full through SSH with the CA file and host `mssql` | Check and note: the certificate is checked against the name the tunnel was given | n/a |
| [ ] | Close the SSH server (`docker stop tablemax-test-sshd-1`) while connected, then use the tab | A connection-lost message, not a freeze; reconnect works after `docker start` | lost-link tests |

## 4. Browse, database and schema, `Ctrl+P`

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Demo · SQL Server: connect | `dbo` is the schema; tables `customers`, `orders`, the view `paid_orders` (view icon) and the procedure `orders_of` (Routines) are listed | `tests/sqlserver_meta.rs` |
| [ ] | `Ctrl+K`, pick `master`, then `shop` again | The sidebar and open tabs follow; a table of `shop` is not found while on `master`; no stale list | `tests/sqlserver_meta.rs` |
| [ ] | `Ctrl+K`, switch to the schema `sys` | Lists system objects without error | browse tests |
| [ ] | `Ctrl+P`, type `ord` | `orders`, `orders_of`, `paid_orders` appear; Enter opens one | n/a |
| [ ] | Login `reader` (password `Tablemax-test-1`), database `tablemax_test` | Connects; `tablemax_other` is not listed or not openable; the sidebar shows `fixture` | `reader` tests |

## 5. Grid: paging, sort, filters

Open `shop.dbo.orders` (2000 rows).

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Scroll to the end | Pages load without a freeze; the row count shows 2000 (or an estimate marker, then the exact count) | `tests/sqlserver_grid.rs` pages |
| [ ] | Click `total` header: ascending, then descending | Sorted on the server; the page after the sort follows | same |
| [ ] | Filter `status` = `paid`; `Ctrl+Enter` | 400 rows; **SQL** shows `[dbo].[orders]` / `[status]` with `N'paid'` | `pages_follow_key_order_and_filter_through_the_builders` |
| [ ] | On `customers`: `notes` contains `[brackets]`, then `100%`, then `under_score` | Each finds the 45 rows (every 11th of 500) and not the other rows (`[`, `%`, `_` are literal) | `sql_server_contains_escapes_brackets` |
| [ ] | On `customers`: a filter over **all columns** with `2025-01-01` | Finds rows without a date error, even if the server login language is not English | `iso_dates_read_the_same_under_a_french_login` |
| [ ] | Raw SQL filter `total > 100` | Applies. Then `1=1) DROP TABLE x --` | The second one is refused (a parenthesis it did not open); nothing is dropped | raw filter tests |
| [ ] | Filter that matches nothing | "No rows", no error | n/a |

## 6. Grid: edits, identity guard, safe mode

On `customers` (identity key `id`, `rowversion` column `row_ver`, default `is_vip`).

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Edit `full_name` of row 1, Enter | Cell turns yellow; **Pending changes** shows `UPDATE [dbo].[customers] SET [full_name] = N'…' WHERE [id] = …` | preview tests |
| [ ] | Commit (`Ctrl+S`) | The cell stays; reopen the tab: the value is saved | `tests/sqlserver_grid.rs` |
| [ ] | Double-click an `id` cell | It does not open for edit, or it opens and says "This is an identity column: SQL Server generates its value."; shot | `identity_value_is_refused` |
| [ ] | Double-click `row_ver` | Read only | generated column tests |
| [ ] | **+ Row** with an email and a name, `id` left empty; Commit | The row appears with a server-generated id (501) | `edits_insert_update_delete_in_one_transaction` |
| [ ] | Delete a row of `orders` | Commit deletes it | grid tests |
| [ ] | Edit `full_name` with 300 characters (column is 255) | A named failure ("String or binary data would be truncated" or a too-long message), nothing written, the pending change stays | `string_too_long_is_an_error_not_truncated` |
| [ ] | Two edits, the second one invalid (a country of 3 characters on `nchar(2)`) | The commit fails and rolls both back; reload shows neither | stale / rollback tests |
| [ ] | In a SQL tab run `EXEC sp_rename 'dbo.customers.country', 'region', 'COLUMN'`, then Commit a pending edit of the old tab | Refused as "the table changed since it was read" (TABLE_REPLACED); rename it back afterwards | `column_changes_are_refused_index_changes_are_not` |
| [ ] | Edit a row, in a SQL tab `DELETE` that row, then Commit | A stale-row message, nothing written | `stale_row_rolls_back_everything` |
| [ ] | Tag the connection `prod` (safe mode on): edit and Commit | A confirmation shows the T-SQL first; Cancel writes nothing | safe mode tests |

## 7. SQL tab: batches, `GO`, `DECLARE`, result sets

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `SELECT 1 AS a;` Run | One grid; `TOP` is added only when the batch is a lone SELECT (check the footer note) | `autoLimit` tests |
| [ ] | `DECLARE @n int = 5; SELECT @n AS n;` Run | Returns 5 in one batch (the variable lives in the batch) | `batch_returns_every_result_set` |
| [ ] | `SELECT 1 AS a;\nGO\nSELECT 2 AS b;\nGO 3\nSELECT 3 AS c;` Run | Messages name each batch; `GO 3` runs 3 times; all grids shown | `go_separates_batches_only_on_its_own_line` |
| [ ] | `SELECT 'x' AS a, 1 AS b; SELECT 'y' AS c; SELECT 'z' AS d;` in one batch | One result tab per set, three tabs | `ResultsPanel.sets.test.tsx` |
| [ ] | `EXEC dbo.orders_of 1` | Two tabs: the orders and the count / total | n/a |
| [ ] | A line `-- GO` and a string `'` newline `GO` newline `'` | Neither splits the script | lexer tests |
| [ ] | `SELECT 1/0;` after `SELECT 1;` in one batch | The error shows with its line; the first set is still shown | `server_error_names_number_and_line` |
| [ ] | `GO 5000` | Refused: "A GO count must be between 1 and 1000. Nothing was run." | `ConnectionForm` / `splitStatements` tests |
| [ ] | Types: `SELECT CAST(1.10 AS decimal(5,2)) d, CAST(922337203685477.5807 AS money) m, NEWID() g, SYSDATETIMEOFFSET() o, CAST(0x0A0B AS varbinary(2)) b, CAST('<a/>' AS xml) x` | `1.10` (not `1.1`), the money with 4 places, an upper case guid, a date with its offset, `0x0A0B`, the xml text | `tests/sqlserver_exec.rs` types |
| [ ] | `CREATE TABLE dbo.t_check (id int)` after `SET NOCOUNT ON` in the same batch | The sidebar lists `t_check` without a manual refresh; then `DROP TABLE dbo.t_check` | `changesSchema` tests |
| [ ] | Safe mode `prod`: `DECLARE @x int = 1; DROP TABLE dbo.t_check` and `select 1 drop table t` | Each asks for the write confirmation | `sql_tab_declare_batch_needs_confirmation_on_prod` |

## 8. Cancel

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `WAITFOR DELAY '00:01:00'`, Run, then **Cancel** after 2 s | Stops within a second; the tab says cancelled; running `SELECT 1` right after works (same session) | `cancel_waitfor_returns_within_a_second` |
| [ ] | `SELECT a.object_id FROM sys.all_objects a CROSS JOIN sys.all_objects b CROSS JOIN sys.all_objects c`, Run, **Cancel** while rows stream | Stops within a second; the memory of the app does not grow; `SELECT 1` works | `cancel_while_streaming_rows` |
| [ ] | Click **Cancel** twice quickly, and once with nothing running | The second and the idle one do nothing; the next statement is not cancelled | `stale_cancel_is_ignored` |
| [ ] | Edits pending, Commit, **Cancel** during the commit (hard to time; try with a lock held by a SQL tab: `BEGIN TRAN; UPDATE dbo.customers SET notes = N'x'` in tab A, Commit an edit of the same row in tab B, Cancel) | Cancelled with "nothing written" or an unknown-outcome message; after `ROLLBACK` in tab A the table is consistent | `lock_wait_is_bounded_and_cancel_during_apply_rolls_back` |
| [ ] | Tab A holds the lock above; open `customers` page in a new tab B (not filtered) | The page waits (no lock timeout on pages): note that there is no Cancel for it (#946); after `ROLLBACK` in A the page loads. Not a failure: a known limit | n/a |
| [ ] | Worst case: pause the container (`docker pause tablemax-test-mssql-1`), run `WAITFOR DELAY '00:00:30'`, Cancel | Within about 10 s the call ends as cancelled and the session is shown as lost; unpause, reconnect works | acknowledgement tests (fake server) |

## 9. Structure and DDL

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `customers`, **Structure** (`Alt+2`) | Columns with full types (`nvarchar(255)`, `decimal(12,2)`, `datetime2(3)`, `rowversion`), identity marked, defaults without the server's parentheses, `row_ver` generated; primary key, unique, `orders` foreign key listed under `orders` | `tests/sqlserver_meta.rs` |
| [ ] | `orders` Structure: indexes and foreign keys | `orders_customer_idx`, `pk_orders`, `fk_orders_customer` with the referenced table; the check constraint listed | same |
| [ ] | DDL of `orders` | An SSMS-style `CREATE TABLE [dbo].[orders]` with the identity, defaults, check, foreign key, then `CREATE INDEX`, `GO` between statements; copy it, rename the table, run it in a SQL tab: it creates a twin table | `generated_ddl_recreates_the_table` |
| [ ] | DDL of the view `paid_orders` | The stored `CREATE VIEW` text, unchanged | `view_ddl_is_the_stored_definition` |
| [ ] | Structure of a view | Read only | n/a |
| [ ] | Tab Structure: edit a column | Not offered (structure editing is off for SQL Server) | capabilities fixture |

## 10. Accounts

The backend reads a database's users, roles and permissions; no screen shows them yet.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Look for a **Users** entry in the sidebar or the command palette (`Ctrl+P`, `>`) on a SQL Server connection | Not offered (the `users` capability is off); note it. If it appears, open it: users and roles of `shop`, with permissions and no password hash | `tests/sqlserver_meta.rs` (account statements as `sa` and `reader`) |

## 11. Export, import, other entry points

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Grid toolbar / table menu on SQL Server: Export | Either not offered, or an export runs and writes the page / the table; note which. If it fails, copy the message into the follow-ups | n/a |
| [ ] | Import from CSV | Not offered (or refused with "not supported by this connection") | `NOT_IMPORTABLE` tests |
| [ ] | Boards, Diagram | Not offered for SQL Server | capabilities fixture |
| [ ] | Settings ▸ Keymap and the command palette `>` | No action is listed that SQL Server cannot use | `engine_offers` |

## 12. Wrap-up

- [ ] Close the app with a SQL Server connection open and a query running: it closes without
      hanging, and `docker exec tablemax-test-mssql-1 /opt/mssql-tools18/bin/sqlcmd -C -S
      localhost -U sa -P Tablemax-test-1 -h -1 -Q "SET NOCOUNT ON; SELECT COUNT(*) FROM
      sys.dm_exec_sessions WHERE program_name = N'TableMax'"` goes back to `0` within a few
      seconds.
- [ ] Nothing in `~/.local/share/io.github.cemoche.tablemax/app.db` holds a password
      (`sqlite3 … "select config_json from connections"` shows none).
- [ ] Every line above is ticked, or its failure is an issue number written next to it.
      Then the owner marks the draft pull request that removes the flag ready.
