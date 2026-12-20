# Backend rules (`src-tauri/`)

Rust 1.96, edition 2024, Tauri 2, tokio. Library crate `tablemax_lib` (`src/lib.rs`).

## Modules (`src/`)

- `driver/` — the capability layer (`mod.rs`): `SessionBase` is what every session does
  (list, count, cancel, close, lost), `Session` the SQL family, `DocumentSession` the
  documents (MongoDB) and `KeyValueSession` the keys (Redis); `connect` returns an
  `AnySession` of one family, and `capabilities(kind)` (`Capabilities`) tells the frontend
  what to offer (MongoDB: `documents` only, every write and SQL capability off). A SQL entry
  point of the manager reaches a session through `.sql()` and refuses the other families
  (`Invalid`). `flags.rs`: the experimental engines (Redis, SQL Server, ClickHouse), each
  refused unless `TABLEMAX_EXPERIMENTAL` names it; MongoDB is not one since #76.
  `Session` / `Canceller` traits and one driver per engine: `postgres.rs`
  (tokio-postgres), `mysql.rs` (mysql_async, MySQL + MariaDB; `mysql/structure.rs`: its
  `ddl_context` / `apply_ddl`), `sqlite.rs` (rusqlite; `sqlite/structure.rs`: its
  `ddl_context` / `apply_ddl`, the table rebuild with `foreign_keys` off around it and
  `foreign_key_check` before `COMMIT`, the context read again under `BEGIN IMMEDIATE`),
  shared SQL helpers `sql.rs`, TLS settings `tls.rs`, `retry.rs` (`until_through`: a
  `ROLLBACK` or a settings restore refused as cancelled by a late cancel is sent again for
  up to `INTERRUPTED_BOUND`, then the caller closes the connection; MySQL / MariaDB grid
  commits, imports and structure commits also stop their `KILL QUERY`s before it, #815);
  `mongo/` (official `mongodb` crate,
  read only, in every build: no write API is called, checked by source-scan tests in
  `query.rs`, `info.rs` and `explain.rs`; `options.rs`: client options and SSH refusals; `bson_value.rs`:
  BSON → cells, relaxed / canonical / shell document formats; `input.rs`: query bar input,
  JSON5 read as Extended JSON, `$where` / `$function` / `$accumulator` refused, "filter by
  this value"; `query.rs`: the document reads of `DocumentSession` — a page of a `find`
  capped in documents and bytes, bounded count, sampled field names, one document by its
  typed `_id` — each with a `maxTimeMS` and cancellable per collection; `info.rs`: collection
  structure (statistics, indexes, validation, options, view pipeline) and database
  statistics, fixed reads only; `explain.rs`: the explain of a page, one `explain` command;
  `export.rs`: the documents of a query to JSON / CSV for `transfer/documents.rs`; a
  cancelled export also sends `killSessions` of its own session to the server of its `find`
  (#915), the one command besides
  its `find`, #912).
  `mod.rs`: `connect_mongo`
  runs `hello` (`isMaster` when the server refuses it as an unknown command: MongoDB 4.4.0 and
  4.4.1 have no `hello`, #774) and `buildInfo` on one explicit session kept out of the session pool until the
  connect is over (a refused server then gets no `endSessions`), under a time bound, and
  `check_hello` refuses a server older than 4.4 or announcing a `maxMessageSizeBytes` over
  48,000,000: it only stops us going on using such a server (the app's `hello`, the
  authentication replies and the monitors' heartbeats are read before it; what bounds every
  read is the vendored driver's own cap, see "Vendored crates", #770). `keyvalue.rs`:
  the key-value family (`KeyValueSession`, its wire types); `redis/` (redis-rs without
  any TLS feature, experimental): `stream.rs` opens the stream itself (`Route`: TCP or an
  SSH channel, no listener; TLS by tokio-rustls, no `Prefer`) and checks every reply
  against RESP2 framing and bounds (`RespGuard`, `RESP_LIMITS`); `server.rs`: `HELLO` /
  `INFO` (version, cluster and sentinel refused), number of databases; `mod.rs`:
  `connect_redis`, `RedisSession` (one multiplexed connection, each browser call a
  pipeline that starts with `SELECT n`, bounded at 60 s; cancel and close abort the task
  that drives it); `key.rs`: escaped key form, `db<n>` schemas, search patterns, `redis-cli` quoting;
  `keys.rs`: keyspace, key pages by bounded `SCAN` (never `KEYS`), key header, `UNLINK`; `command.rs`: console
  lines and command classes. `meta.rs`:
  table metadata (`TableInfo`: columns, keys, indexes, foreign keys, row key). `query.rs`: parameterized
  grid statements (`Statement`/`SqlParam`, filters, page and capped filtered count).
  `dml.rs`: row changes from the grid (`RowChange` → UPDATE/INSERT/DELETE, display-only
  preview, full cell value statements); `Session::apply` runs them in one transaction
  (`apply_probed`: an UPDATE / DELETE that touched no row is probed there, a row still
  present was skipped by a trigger or rule; `apply_guarded`, #791: first thing in that
  transaction the table is locked against DROP / ALTER where the engine allows and its
  `TableInfo::identity` read again — PostgreSQL `pg_class.oid` plus a SHA-256 of the live
  column list in `attnum` order (name, type, typmod, not null, collation, identity,
  generated: a rename, retype, added or dropped column is refused, an index is not; #945),
  MySQL / MariaDB `CREATE_TIME`
  plus the column list, SQLite the schema cookie, SQL Server `object_id` plus a hash of
  `create_date` and the column list (`sqlserver/meta.rs`; never `modify_date`, which an index
  moves; its server identity is `@@SERVERNAME`, `sqlserver/connect.rs`; its lock: one
  `REPEATABLEREAD` read of no row (`WHERE 1 = 0`), whose intent-shared table lock is held to
  the end; never a row lock, which deadlocked two commits updating that row, #951, nor a
  stronger table lock on top, which deadlocked two commits on an empty table, #949,
  `sqlserver/apply.rs`); ClickHouse, read only in the grid, reports one too (the table's
  `system.tables` UUID plus its column list, no server identity: `clickhouse/meta.rs`
  `identity_of` lists what it misses) — and a table that is not the one the tab
  read is refused, `dml::TABLE_REPLACED`). SQLite rows whose key holds NULL are found
  by their rowid (`query::rowid_fallback`: pages select it, `TablePage.row_ids` hands it
  over apart from the columns).
  `processes.rs`: server processes (Process List) through the `Session` trait: `list`
  (PostgreSQL `pg_stat_activity`, MySQL / MariaDB `SHOW FULL PROCESSLIST`, never the
  listing session itself), `kill_sql` / `kill` on typed `KillTarget { id, started }` (no
  id-only kill; PostgreSQL: one statement checks the session's start, `PG_STARTED`, and
  that it is not the listing session, then signals; MySQL / MariaDB: the id alone, at most
  `u32::MAX`), one outcome per target with a `KillOutcomeKind` read from server error
  codes (`AppError::sqlstate` on PostgreSQL, the number `AppError::code` on MySQL /
  MariaDB; neither is serialised), targets deduplicated and capped. Other
  sessions' statement text is cut like a cell, never logged, never in an error. The
  manager's `processes_*` commands add the safe mode guard, the confirmed statements,
  the batch control and the history, and kill only what the session's last list showed.
  `readonly.rs`: metrics board widget queries on any `&dyn Session`. `run` holds a lock per
  session for its whole sequence, sends only one read statement (allow-list of first
  keywords per engine; MySQL executable comments, hints and `INTO OUTFILE` refused), sends
  its settings around it (PostgreSQL: limits local to a `READ ONLY` transaction, nothing at
  session level; MySQL / MariaDB: session limit and read-only default, then a `READ ONLY`
  transaction; SQLite: `query_only`), always ends with `ROLLBACK` (one refused as cancelled
  is sent again for up to `ROLLBACK_BOUND`; still failing, the session is closed as lost;
  `run_marked` clears the caller's in-statement flag before it, so the manager's cancel
  stops there, #688) and caps rows at `boards::MAX_WIDGET_ROWS`; `prepare` checks the
  settings once. The manager classifies the SQL first (`safety::classify`).
  `Session::stream_rows` (file exports): every row of one statement, values whole (bytes
  too), sent in `RowBatch`es of at most `STREAM_BATCH_ROWS` rows or `STREAM_BATCH_BYTES`
  (plus one row) through a `RowSender`: a channel bounded in batches and, for an export, in
  bytes (`stream_budget::ByteBudget`, `STREAM_IN_FLIGHT_BYTES`, taken by the driver and given
  back by the file's writer thread once the batch's text is written; a row larger than the
  budget goes alone); reads only, cancellable, and a reader that goes away (channel or
  budget closed) stops the read on the server. SQLite text that is not valid UTF-8 stops the
  export (`Invalid`, naming the column, never the value) instead of becoming U+FFFD (#845).
  ClickHouse (#366): its own HTTP request and `query_id`, `readonly = 2` (nothing at level
  1), decoded `Fidelity::Whole` without cap; a reader gone drops the response and kills
  the query. Its export opens no transaction (each request is its own); a SQL tab's
  result is not exported there yet.
  `bulk.rs` + `Session::insert_batches` (file imports, `transfer/import.rs`): rows from
  a bounded channel written by multi-row `INSERT`s in one transaction, all or nothing.
  Values are always bound parameters, names quoted (`sql.rs`), a NUL byte in a name
  refused; batches bounded in rows and bytes (`BulkBatcher`, enforced), statements by the
  server's own limits (parameters, `max_allowed_packet`); a failed statement is rolled
  back, then replayed row by row in a transaction that is never kept, to name the line;
  cancel by flag or `canceller()`; an interrupted `COMMIT` or a rollback that could not
  be confirmed (the connection is then dropped at once and nothing more is sent on it)
  are the errors with an unknown outcome (`bulk::outcome_unknown`); messages are cut to
  `MAX_MESSAGE_BYTES` (a database quotes the value it refuses). MySQL / MariaDB: only a
  base table on a transactional engine without an `INSERT` trigger (fails closed). The
  caller applies safe mode first.
  `accounts/`: users, roles and privileges, read only (`list_accounts`, `account_detail`
  dispatch by dialect to `postgres.rs` / `mysql.rs` / `sqlserver.rs` (the current database's
  users and roles; logins and server roles are not read); every statement in the file's
  `ALL_SQL`, tested to be a read that never names a password or hash column nor reads
  `*`: `accounts::secrets_in`, `safety::star_outside_count`).
  `graph.rs` (ER diagrams, plan `2026-12-08-tablemax-er-diagrams-01.md`): the `SchemaGraph`
  contract (`GraphTable`, `GraphColumn`, `GraphLink`, `GraphNote`), `GraphBuilder` (what the
  three readers of `postgres.rs`, `mysql.rs` and `sqlite.rs` give it: keys that name an unknown
  column are dropped, `REFERENCES p` takes `p`'s primary key, case folding for MySQL and SQLite)
  and `GraphLimits` (`DEFAULT`: 2,000 tables, 200,000 columns, 50,000 links, 32 MiB of names,
  30 s; `Session::schema_graph_limited` is the test hook). A read runs as the batch of a dedicated
  SQL session (`SessionManager::schema_graph`, cancelled by `sql_cancel`), never on the browse
  session, with no history and no safe mode. `transfer/image.rs`: the diagram export, the bytes
  come as the raw body of `diagram_export_save` with the format and a suggested name in headers,
  `check_image` (PNG signature; SVG scanned against an allow-list), one save dialog per window,
  the answer is a file name and a size, never a path.
  `clickhouse/` (the server's HTTP interface, no native protocol; plan
  `2026-12-08-tablemax-clickhouse-01.md`): `http.rs` (hyper 1 on a stream the app opens itself,
  through `relay::Route`, TLS with `tls::rustls_client_config`, SSH without a local port; the
  settings table of spec §6.4 by `readonly` level: nothing at level 1), `session.rs`
  (`ClickHouseSession`: the probe at connect, `settings_for`, a SQL tab's server session
  `session_id = tablemax-<uuid>`, one request per statement, the row cap
  `MAX_RESULT_ROWS`, cancel = abort + `KILL QUERY ... ASYNC` on a new connection, `stream_rows`
  for exports), `meta.rs` (`system.*` reads, parameterized, table identity = UUID + column hash),
  `tsv.rs` (the streaming `TabSeparatedWithNamesAndTypes` decoder, `Fidelity::Whole` for
  exports), `types.rs`. Read only in the grid (`grid_editing` off: `changes_apply` and
  `changes_preview` refuse first). Safe mode: `safety/clickhouse.rs` (reads only, fail closed;
  every read also goes with `readonly=2`; after a `SET` every later statement of that tab is a
  write). Tests: `clickhouse_http.rs`, `clickhouse_driver.rs`, `manager_clickhouse.rs`,
  `clickhouse_safety_fuzz.rs` (the classifier against the real server), `stream_rows.rs`,
  `transfer_export.rs`, against the `clickhouse25` service (`TABLEMAX_TEST_CLICKHOUSE_URLS`,
  `TABLEMAX_TEST_CLICKHOUSE_READER_URL`, `TABLEMAX_TEST_CLICKHOUSE_TLS_PORT`).
- `ssh/` — tunnels with russh (`tunnel.rs`), `~/.ssh/config` aliases (`config.rs`),
  host key checks (`known_hosts.rs`: OpenSSH's user and global files as the config sets
  them, `HostKeyAlias`, the app file the only one written; a changed key names its
  `<file>:<line>`, shown to the user, never logged), MongoDB's loopback end of a tunnel (`socks.rs`), the
  SSH agent a tunnel authenticates with (`agent.rs`: `SSH_AUTH_SOCK` on Unix; on Windows
  `SSH_AUTH_SOCK` when it names a pipe, then the OpenSSH agent pipe, then Pageant's pipe
  (`pageant.rs`: its per-user name computed as PuTTY does; the old window-message transport
  is never used), each pipe's server checked before use (`pipe_owner_rule`: the user,
  Administrators or SYSTEM, the user only for Pageant; a refusal ends the search, #455);
  each agent request bounded, `tunnel::AGENT_REQUEST_TIMEOUT`; an agent only ever falls
  back to another agent, never to a password or a key file).
  `acl.rs`: on Windows the config and every `Include`d file must pass OpenSSH for Windows'
  owner / ACL rule (owner the user, Administrators or SYSTEM; no write for any other
  trustee), read through the opened handle with `windows-sys`; the decision is plain data,
  tested everywhere (#839). It also reads who serves an agent pipe (`pipe_server`: owner
  of the pipe object, user of the server process when readable).
  A tunnel is never a forwarder on a local port (#151, see "Loopback listeners").
- `relay.rs` — the connections to a server that the app opens itself (`Route`: over TCP
  to count the bytes, or on an SSH channel) and the one-connection relay MySQL needs
  (`OneShot`), and the relay of an external program the app starts (`ToolRelay`: a backup's
  dump tool through SSH, #316); `peer.rs` — whether a loopback connection comes from this
  process (`is_this_process`) or from a given started process (`is_process`, by its pid);
  `traffic.rs` — byte counters of a workspace.
- `import/` — connection import from other tools' exports (`tableplus.rs`, `rncryptor.rs`);
  parsed secrets stay in memory in the backend only.
- `transfer/` — file export and import (plan `2026-12-08-tablemax-import-export-01.md`):
  `mod.rs` (`TransferEvent`, `TransferStart`, `EventSink`), `jobs.rs` (`Transfers`: jobs per
  workspace, at most `MAX_JOBS_PER_WORKSPACE`, cancel re-sent like `changes_cancel`,
  `shutdown` at app exit, picked files behind an opaque id for `PICK_TTL`; `Throttle` for
  progress; `PartPaths`: a job's part files, removed at exit, each recorded while it exists in
  `ledger.rs`'s `PartLedger`, `<app data>/parts/`, whose `sweep` at start removes the parts of
  instances that are gone, only a recorded regular file of the user still with the recorded
  identity, never by pattern, #984), `file.rs` (`FileSink`:
  hidden owner-only `.tablemax-part` file next to the chosen one, blocking writer thread,
  moved only at `commit`: renamed over a file the dialog confirmed replacing, hard-linked
  otherwise so a file created meanwhile is kept; `commit` gives up after `COMMIT_TIMEOUT` on
  a disk that does not answer and tells the writer thread not to move the file, #845), `dialog.rs` (native save / open dialogs
  from Rust, safe suggested names), `formats.rs` (CSV / JSON / INSERT writers), `csv_in.rs`
  (CSV reading), `export.rs` (export of a table, filtered grid, page or selected rows:
  `check` refuses before the dialog, the job reads in one read-only transaction on its own
  connection, always ends it, starts no statement once cancelled, and abandons the file
  on any error or cancel; exactly one final event, even after a panic), `import.rs` (CSV
  import into an existing table: the picked file behind an id bound to its workspace and to
  the database it was picked on (refused once the workspace switched), one running import per
  pick, preview, the confirmation's SQL; the request checked and safe mode applied before any
  job or connection, then one transaction on the job's own connection; a reader thread with a
  one-batch channel; values an engine would silently change (rounding, ENUM / SET indexes,
  fractional seconds, two-digit years, out-of-range SQLite integers), read from the column's
  full type, refused with line and column; a new table: `ddl.rs` writes its `CREATE TABLE`, names
  quoted and checked like the structure editor's, types only from the dialect's type words,
  `infer.rs` proposes types that keep the file's values; created inside the import's
  transaction on PostgreSQL and SQLite, before it on MySQL / MariaDB and dropped again when the
  import fails or is cancelled; a taken name is refused before anything). No command takes a path: files are chosen in dialogs opened by Rust, and
  requests use `deny_unknown_fields`. A table export or import runs on its own connection
  (`SessionManager::open_job_session`); closing a workspace cancels its jobs first.
- `manager.rs` — `SessionManager`: open workspaces (an open in flight is stopped by
  `cancel_open`, the Connect's Cancel: tunnel and connection closed, `Cancelled`, #608),
  dedicated SQL sessions, batches, cancellation, secret resolution; document reads (`documents_*`) on the browse
  connection, cancelled per collection by `documents_cancel` (same contract as `cancel`). `manager/board_sessions.rs`:
  metrics board sessions (registered with the SQL sessions, marked: `sql_entry` refuses
  them, so only `board_query`, `cancel` and `close_sql_session` reach one; SQLite opened
  read-only; at most `MAX_BOARD_SESSIONS` per workspace; closed with the workspace, by a
  reconnect and by a database switch) and `board_query` (the text checked like a saved
  widget, `boards::check_widget_sql`; safe mode per call; one query at a time;
  `readonly::run` with a backstop that cancels and never drops it; answers at once when
  the session is taken away; time limits → `Query` `WIDGET_TIMED_OUT`, read-only refusals
  of the database → `Invalid`; bounded messages, capped cells; no history).
  Users reads (`users_list`, `user_detail`) on the browse connection, refused by engine
  before it is used, seen by `driver::accounts` through `AccountReads` (only the statements
  of its `ALL_SQL`), stopped by `users_cancel` with each statement's own cancel.
- `store.rs` — `ConnectionStore`: local SQLite `app.db` (connections without secrets).
  Migrations are appended to `MIGRATIONS` (never edited or reordered) and stay additive;
  a `user_version` higher than the build knows is left alone. Pending migrations run in one
  `BEGIN IMMEDIATE` transaction, which is also the start's write check (rolled back when
  nothing is pending). `store/data_folder.rs` (#593): a store that cannot be written at start
  (read-only folder or file, full disk, locked) is opened read-only (`open_or_degraded`:
  tables of pending migrations as empty TEMP tables, `query_only`), one that cannot be read
  is replaced by an empty one in memory; a file with a valid header but damaged pages is found at start by `find_damage` (`PRAGMA quick_check(1)` on its own read-only connection, before any write, interrupted after `CHECK_BUDGET`, #752) and opens as `StoreProblem::Damaged`: empty list, every change refused, file untouched, no backup kept; its lock waits are wall-clock bounded
  (`wait_for_locks`: SQLite's `busy_timeout` counts only the pauses it asked for, which
  last much longer on macOS and Windows) and each step is traced (`StartTrace`, logged when
  the start is degraded); the file is never written, every change is refused
  (`ensure_writable` before the keyring or any file next to the store), and
  `data_folder_notice` answers every window, every time. A degraded read only adds whole new
  tables, so a migration must only create tables and indexes (a test enforces it). Store write errors go through `data_folder::store_error` (plain read-only / disk-full
  refusals).
- `setup_failure.rs` (#736) — a start that fails after the data folder (state, window config,
  main window build, a contained panic in `setup`): `setup` returns `Ok` (an `Err` makes Tauri
  panic, silently), shows one native message naming the cause (`cause`: a plain function; fixed
  texts in `src/lib/native-dialogs.json`, `setupFailure`, never a path or an error's text) through
  the `FailureDialog` seam (`NativeDialog`: rfd, non-blocking on the main thread, no parent),
  then exits with `EXIT_CODE` (1) once it is dismissed. A failed window build checks the
  webview's data folder (`check_folder` on `app_local_data_dir`, the folder Tauri gives the
  webview on Linux and Windows) to name it; it is not checked before the build (WebKitGTK builds
  its window over an unwritable folder). A new fallible step of `start` maps its error to a
  `Step` (`tests::the_setup_hook_reports_every_failure`).
- `boards.rs` — metrics boards: wire types, shared limits (`src/lib/board-limits.json`),
  validation of a whole board (every widget query one read in the connection's dialect
  with the check `board_query` repeats, `check_widget_sql`; bounds, overlaps; SQL Server
  refused until `readonly` has a T-SQL path; a refusal names the widget and carries its
  id, `widgetId`) and storage in `app.db` (`boards`, names unique per connection,
  optimistic saves on `updatedAt`, deleted with the connection).
- `mongo_queries.rs` — recent and favorite queries of a document collection in `app.db`
  (`mongo_queries`, per connection + database + collection, names compared as exact
  strings): the `DocumentQuery` as typed, recorded after a first page that succeeded (best
  effort, off the response path, failures only counted), 20 recent kept, favorites never
  evicted, bounded in size, deleted with the connection; read back as data (the page
  checks it like typed text). The commands take the workspace and refuse another
  connection's queries.
- `safety.rs` — safe mode: statement classification (read / write, strict and fail-safe),
  effective mode per connection (prod defaults to confirm writes), which statements of a
  batch need a confirmation. `safety/side_effects.rs`: the built-in functions that make a
  query a write (`pg_terminate_backend`, `nextval`, `GET_LOCK`…), per dialect, with the
  rule for listing one; user-defined functions are not known and stay reads.
  `safety/tsql.rs`: the SQL Server reader, apart from the shared lexer: a text is a whole
  batch (statements follow each other without `;`), a read only when every statement
  starts with `SELECT` / `WITH` and no word that starts another statement appears
  anywhere; what it is not sure SQL Server reads the same way is a write (the list is in
  its module docs); a T-SQL read may be several statements; `sql_server_single_dml` (one
  statement that changes rows). The questions `sqlcmd` can ask a real server are in
  `tests/docker/mssql-lexing-probe.sql` (SQL Server workflow, run for every change under
  `safety/`): a rule is relaxed only with a probe line that asserts what it relies on.
  `safety/clickhouse.rs`: the ClickHouse reader (one statement, lexed four ways: comments
  nested or not, heredocs as strings or not; reads = `SELECT` / `WITH` / `SHOW` /
  `DESCRIBE` / `EXISTS` / `EXPLAIN` of a query; a table function outside
  `LOCAL_TABLE_FUNCTIONS`, a listed scalar such as `file`, or a setting outside
  `HARMLESS_SETTINGS` is a write), `clickhouse_output` (where a `FORMAT` clause is or
  goes) and `changes_session` (#643: a statement that may change the SQL tab's server
  session, a `SET`…; after one, `manager::execute_batch` classifies every statement of
  that session as a write, `safety::classify_batch`, until a new SQL tab session). Its rules and what `readonly = 1` does not stop are in its module docs. Its
  lexer reads every text as the server does or stops: the tests hold a port of the
  server's lexer (`safety/clickhouse/server_lexer.rs`, from ClickHouse's
  `src/Parsers/Lexer.cpp`) and check both against generated texts and the cases shared
  with the frontend (`tests/fixtures/clickhouse-lexer-cases.json`).
- `settings.rs` — user settings in `<app_data_dir>/settings.json` (versioned, written
  atomically and owner-only, read field by field, values clamped, unsafe editor font
  family reset to "", keymap entries with an unknown action id or an invalid shortcut
  dropped; ids checked against `src/lib/keymap-actions.json`; read through one handle,
  never through a link, at most 1 MiB; a save keeps unknown keys, keeps an unparsable or
  oversized file aside as `settings.json.invalid` and never replaces a file it cannot read).
- `private_fs.rs` — owner-only files (0600) and folders (0700) of the data directory on
  Unix, mode given at creation (`O_EXCL`), never written or chmodded through a symlink;
  `secure_data_dir` tightens the data directory and `PRIVATE_FILES` at startup. Every
  mode change goes through `restrict_mode` (open `O_NOFOLLOW`, then `fchmod`; a link is
  refused); no path-based `set_permissions` in app code (a source-scan test). No-ops
  for modes elsewhere (Windows ACLs).
- `secrets.rs` — `SecretStore` trait; the OS keyring (private `OsKeyring`) is reachable only
  through `os_keyring()`, one `BoundedSecretStore` per process (#386): every call on its own
  thread, the caller waiting at most `FIRST_CALL_TIMEOUT` (90 s: until an answer proved the
  collection open, a successful set or a read that returned a value, again after a timeout,
  and always on macOS, where each item can prompt) or `CALL_TIMEOUT` (15 s); `available()`,
  reads of nothing, deletes and errors never shorten the limit. A timeout is a
  `Secret` error marked `AppError::keyring` = `KeyringUnanswered::TimedOut` (a write may still
  take effect: `store::save_connection` notes the id for the sweep); while it is unanswered,
  new calls are refused at once (`NotTried`). A `set` that succeeds after its timeout is undone;
  an undo that fails is remembered (in memory, until the app quits): the next call on that
  entry removes it first, else a `get` says what the keyring holds and `read_previous` reads
  it as `Unreadable`. Across restarts (#895): `store::save_connection` marks every saved
  entry whose set timed out (`keyring_typed_left`, migration 7: id + kind; a mark it cannot
  write is said in the save's error, and so is one a successful save cannot clear), a
  successful save, delete or start-up repair write of the entry clears it, a deleted row
  drops its marks (and `drop_orphans` at start), and a connect reads through `store::read_keyring_secret`, which removes a marked entry
  first or refuses. Callers serialize same-entry calls with the identity lock.
  `testing::GatedSecretStore` (tests): a store that blocks until opened. `MemorySecretStore` (tests).
- `keyring_sweep.rs` (#850) — the daily keyring cleanup, a spawned task started by the manager after the
  first successful keyring use (`with_keyring_sweep`, `keyring_used`; a locked Linux collection
  would otherwise open an unbounded unlock prompt), delete only (never a read: a read can prompt on macOS), best effort, bounded
  (calls, time, failures in a row), at most once a day (`keyring_sweep` table, migration 6).
  The `keyring` crate cannot list entries, so it deletes, for each id of the store (rows, and
  `keyring_leftovers`: ids of deleted or never saved connections whose removal failed), the
  kinds the row cannot hold (`owns_in_keyring`); the identity lock is taken per entry (row
  re-read, delete, release), an unreadable row skipped, rows visited from a stored cursor. An entry of an id the store never knew is not reachable.
- `migrate.rs` — moves the data directory of an earlier app identifier
  (`PREVIOUS_IDENTIFIERS`) at startup, before anything opens it; a new identifier change
  adds the old one at the front of that list. The keyring service name (`secrets::SERVICE`)
  does not follow the identifier.
- `updates.rs` — updates (spec distribution §3 D and §6): the policy (`settings::UpdateCheck`:
  `ask` by default, `auto`, `off`; `auto_check_due`, `should_ask`), `UpdateState` in
  `updates.json`, `InstallMode` (in place, a download page for the `.deb`, unsupported with a
  reason), the `UpdateSource` trait (`PluginSource` over `tauri-plugin-updater`, a fake in the
  tests) and `UpdateManager` (the found update, verified bytes, a cancellable download of at
  most 200 MiB and 30 min). **The updater plugin is called from Rust only**: no `updater:*`
  permission, `capabilities/default.json` stays `["core:default"]`, the frontend uses the
  `update_*` commands. The only requests are the plugin's `GET` of the one manifest and, after
  the user's "Install Update", of a package under the release's address
  (`package_url_allowed`); a signature (against `plugins.updater.pubkey`, and carrying the
  announced version: `requireSignedVersion`) is checked at download and at install. Nothing
  restarts on its own. `updates/e2e.rs` is a hook compiled in debug builds only (never in a
  release binary: `release.yml` greps for its variable); the test feed's key and plain-HTTP
  endpoint come from a build overlay, never from a committed file.
- `menu.rs` — the macOS application menu (`macos_menu_spec`: data, tested on every system;
  labels and keys in `src/lib/macos-menu.json`, shared with the frontend). `install`
  registers it on macOS only. An item of ours sends `menu-action` (a keymap action id) to
  the focused window; Quit is an item of ours that calls `AppHandle::exit`, which `lib.rs`
  takes through `close_gate::exit_requested` (the native Quit would end the process without
  the close handshake). Never add the predefined Quit or Close Window.
- `terminate.rs` — the system's request to terminate the app (macOS
  `applicationShouldTerminate:`: Dock ▸ Quit, Apple event `quit`, log out, restart, shut down)
  through the same gates as ⌘Q (`close_gate::terminate_requested`: `NSTerminateLater` while
  the pages flush; answered "terminate" when the last window is gone, "cancel" at the first
  question or after `TERMINATE_DEADLINE`). `terminate/macos.rs` is the only Objective-C code:
  it adds that one method to tao's delegate class (`class_addMethod`, never a replacement)
  and replies through a block of the main run loop; `tests/macos_terminate.rs` (no harness) runs it
  on a real AppKit app in the macOS CI job. Other systems: nothing to hook (module docs).
- `commands.rs` — Tauri commands, thin async wrappers over `SessionManager`. Their names
  and parameters are the frontend contract.
- `error.rs` — `AppError`; `value.rs` — typed cell values.
- `windows.rs` — `WindowRegistry` (open windows, last focused, labels `main`, `window-1`…).
  `window_show.rs` — every window is built hidden (`commands::build_window`) and shown when its
  page script reports in (`window_ready`), or after `SHOW_FALLBACK` (10 s) with the system
  decorations if it was frameless, so it can be closed without its page (#804; `ShowGate`).
  `window_guard.rs` — the window guard in front of the whole command table: a workspace
  belongs to the window that opened it (`SessionManager::open_workspace_for`, closed with
  its window by `close_owned_by`), and a call whose JSON arguments contain, anywhere, the id
  of a workspace, a SQL session or a transfer job of another window is refused
  (`OpenInOtherWindow`). The caller is the window Tauri received the call from, never a
  label sent by a page. What it knows: the workspaces, the sessions of
  `SessionManager`'s session table (`open_sql_session`…) and the jobs of `Transfers`. A new
  kind of session or job kept anywhere else must register there or extend
  `SessionManager::ids_of_other_windows`. A workspace is inserted in one place only
  (`Opening::settle`, with its owner).
  `ipc_boundary.rs` — the panic boundary around the guard (#579): every call is answered;
  one whose command panics is rejected with `AppError::internal()` (`Io`, fixed
  `INTERNAL_ERROR`, never the panic's text), and `SessionManager::quarantine` marks what it
  named lost (browse connections rebuilt, SQL sessions closed, later calls on them
  `ConnectionLost`). A `JoinError` becomes an `AppError` through `From` (same fixed text;
  `error::tests::no_join_error_is_formatted_into_an_error` scans the sources), except a grid
  commit's, which is `COMMIT_INTERRUPTED` (outcome unknown). Work a command spawns and does
  not wait for must report its own failure (transfers: `FinalEvent`); `plugin:*` commands do
  not go through it (#723).
  `panics.rs` — panics outside that boundary (#723): `install_hook` (first thing in `run()`)
  writes one fixed line per panic, thread and location, never the payload (debug builds also
  keep the previous hook); `contain` runs each main-thread hook (`setup`, `on_window_event`,
  `on_page_load`, `on_run_event`, `on_menu_event`) under `catch_unwind` with a fixed
  fallback, so a panic there no longer ends the process. A new hook goes through it
  (`panics::tests::every_main_thread_hook_is_contained` scans the sources). It relies on `ipc::Invoke` / `webview::InvokeRequest`, which
  Tauri does not promise to keep: re-check it with any tauri upgrade.
  `navigation.rs` — where a window's page may navigate (#748): only within the app's own
  origin (`tauri://localhost`, or `http(s)://tauri.localhost` on Windows) and the `devUrl` in
  a dev build; everything else refused, outside links included (no opener in the app), and
  every new-window request refused. Every window is built by `commands::build_window`, which
  installs it (`navigation::tests::every_window_is_built_guarded`); the real-runtime proof is
  `tests/navigation_real_runtime.rs`.

A new command = function in `commands.rs` + entry in `tauri::generate_handler!` in
`lib.rs` + wrapper in `src/lib/ipc.ts` + types in `src/lib/types.ts` (and
`src/lib/types.shape.test.ts`). Serde types use `#[serde(rename_all = "camelCase")]`.
Nothing to add in a command for the window guard, with two limits: an id passed inside a
string (JSON as text, SQL) is not seen, and a command that takes `tauri::ipc::Request` (a
bytes body) is refused unless it is in `window_guard::RAW_BODY_COMMANDS`, where it may go
only when neither its body nor its headers carry a workspace, session or job id
(`window_guard::tests::every_registered_command_is_guarded` fails otherwise). tauri is
pinned to an exact version in `Cargo.toml` because of that guard.

## Vendored crates (`vendor/`)

Four crates are copies used through `[patch.crates-io]` in `Cargo.toml`, each the published
`.crate` with a small patch whose every hunk is marked, described in one module that lists the
files it touches; the header of each copy's `Cargo.toml` says what else was left out.
cargo-deny does not check a path dependency: `scripts/vendored-advisories.mjs` does (its
`VENDORED` list must match the copies, a test checks it).

- `vendor/bson` 2.15.0 (#619, `TableMax (#619)`, `src/nesting.rs`): a nesting limit when
  decoding. Dropped for a bson 3.x release with its own limit (#671).
- `vendor/mongodb` 3.9.1 (#770, `TableMax (#770)`, `src/tablemax.rs`): no reply read past the
  driver's own 48 MiB whatever a handshake announces (capped where the limit is stored and
  where a reply is read), reply bodies and documents set aside by the bytes received, never
  by the length announced. `tests/mongo_reply_size.rs` checks it. `TableMax (#784)`: a member
  listing over 50 hosts, or taking the topology past 100 servers, is a server in error and adds
  nothing; SRV polling ignores an answer over 100 hosts; `tests/mongo_topology_bound.rs`. Dropped once a released
  driver bounds this itself (#777). At a driver bump before that: download the new `.crate`,
  check its SHA-256 against the checksum crates.io lists (the one `Cargo.lock` had), replace
  `src/` (without its `#[cfg(test)]`-only files) and `README.md`, rewrite `Cargo.toml` the
  same way (no dev-dependencies, no mail addresses), re-apply every marked hunk (a diff of the
  old copy against the old published `src/` gives them), update `VENDORED`, and run
  `tests/mongo_reply_size.rs` and the MongoDB suites. Never run rustfmt over a copy.
- `vendor/mongodb` also (#783, `TableMax (#783)`, `client/auth/scram.rs`): a SCRAM iteration count over 1,000,000 is refused (`tests/mongo_scram_iterations.rs`); dropped with the copy (#777).
- `vendor/mongodb` also (#915, `TableMax (#915)`, `client/session.rs`, `client/executor.rs`): a
  session records the server selected for its latest operation
  (`ClientSession::tablemax_last_server`), so a cancelled export pins its `killSessions` to the
  server of its `find` (`driver/mongo/export.rs`). Checked in CI by
  `tests/mongo_explain_export.rs::a_session_records_the_server_of_its_find` (none before the
  first operation, the standalone's address after a `find` and its `getMore`s); end to end by
  `replica_set_export_cancel_kills_on_the_finds_member` in the same file, which needs a replica
  set started by hand (`TABLEMAX_TEST_MONGO_RS=<set>/<host:port>,…`, members reachable under
  those names, e.g. three `mongo:7.0 --replSet` on host ports and `rs.initiate`; unset: skipped,
  malformed: a panic). At a bump: re-apply the hunk inside the retry loop, right after server
  selection (or use the driver's own accessor if it gained one), and run both tests.
- `vendor/mysql_common` 0.37.3 (#794, `TableMax (#794)`, `AuthSwitchRequest::plugin_data` in
  `src/packets/mod.rs`; `src/lib.rs` also allows its warnings with `#![allow(warnings)]`): the
  last byte of a MariaDB ed25519 nonce is no longer dropped when it is zero (the nonce is raw
  bytes, so one login in 256 was refused with the right password). It is upstream's own fix,
  commits 279a781 and 0c1e03d of blackbeam/rust_mysql_common (the copy equals 0c1e03d minus the
  `Sha256Password` variant, which 0.37.3 does not have). `tests/mysql_auth_plugins.rs` checks it.
  Dropped once `mysql_async` uses `mysql_common` 0.38.2 or later (#798; 0.38.0 has no fix, 0.38.1
  breaks `caching_sha2_password` switches). At a bump before that: download the new `.crate`,
  check its SHA-256 against the one crates.io lists, replace `src/` and the licence files,
  rewrite `Cargo.toml` the same way (no dev-dependencies, build script or mail addresses),
  re-apply the marked hunk and `#![allow(warnings)]`, update `VENDORED`, and run
  `tests/mysql_auth_plugins.rs`. Never run rustfmt over a copy.

- `vendor/tiberius-ng` 0.13.2 (#330, `TableMax (#330)`, `src/client/connection.rs`,
  `src/tds/stream/token.rs`):
  `Connection::cancel_request` reads message after message until the attention
  acknowledgement (SQL Server 2022 ends an interrupted `WAITFOR` with a DONE of its own and
  sends the acknowledgement as the next message; the published copy stopped at that first
  end and the session was lost), decoding every token on the way as the published code does
  (an ENVCHANGE of the interrupted request, such as the rollback of `XACT_ABORT`, must reach
  the transaction descriptor, or every later request fails with error 3971); it refuses a
  connection poisoned by a half-sent message instead of writing an attention into it, and one
  a dropped reader left in the middle of a token (`Connection::mid_token`, set by a second
  hunk in `src/tds/stream/token.rs` `try_unfold`): decoding from there would read a value's
  bytes as tokens, `FD 20 00…` as a false acknowledgement.
  `src/lib.rs` allows its warnings. Checked by the fake-server tests of
  `driver/sqlserver/exec.rs` and, against the server, by `tests/sqlserver_exec.rs`
  (`cancel_waitfor_returns_within_a_second`, `cancel_while_streaming_rows`,
  `cancel_in_a_transaction_*`). At a bump: replace `src/` and the licence files from the
  `.crate` (SHA-256 checked against the one crates.io lists), rewrite `Cargo.toml` as its
  header says, re-apply the marked hunks, update `VENDORED`, run those tests. Never run
  rustfmt over a copy. Dropped once a release acknowledges an attention that way.

## Errors

- Every fallible path returns `AppResult<T>` = `Result<T, AppError>`.
- `AppError { kind, message }` (plus optional `host` for host key errors and `widgetId`
  for a board save refusal), serialized as `{"kind": "...", "message": "..."}`. `code`
  (MySQL / MariaDB error number, SQLite extended result code) and `sqlstate` are kept by
  the drivers for backend decisions and never serialized. Kinds (`ErrorKind`):
  `Connection`, `Auth`, `Query`, `Cancelled`, `ConnectionLost`, `NotFound`, `Secret`,
  `Io`, `Invalid`, `HostKeyUnknown`, `HostKeyChanged`, `OpenInOtherWindow`,
  `ConfirmationRequired`, `CertificateUntrusted`, `TlsUnavailable`, `AuthUnsupported` (a
  login method TableMax does not answer: no password prompt can help, #608). Pick the kind the
  frontend should branch on; a new kind also goes into `ErrorKind` in `src/lib/types.ts`.
- `ssh` (serialized `"ssh": true` only when set): the error comes from the SSH side, set by
  TableMax (`AppError::from_ssh`; `manager::open_tunnel` marks everything opening a tunnel
  returns), never read from a text a database server could send (#608). The frontend asks
  for an SSH secret only on marked errors.
- `ConfirmationRequired`: `execute_batch` refuses an unconfirmed batch on a protected
  connection before anything of it runs (message: the indices to confirm). Grid commits
  (`changes_apply`) go through the same guard, every change counting as a write, before
  anything is built or the commit slot is taken. Any future write path must too
  (`safety::needs_confirmation` with the stricter-of-saved-and-opened mode of
  `workspace_safe_mode`, which fails closed to `ConfirmAll`).

## Async and I/O

- No blocking I/O on the async runtime: blocking work (rusqlite, keyring, file dialogs,
  file parsing) goes through `tokio::task::spawn_blocking` (in `manager.rs`: the
  `blocking()` helper).
- Never hold a `std::sync::Mutex` guard across an `.await` (see the locking note at the
  top of `manager.rs`).
- Every database operation stays cancellable (PG cancel token, MySQL `KILL QUERY`,
  SQLite interrupt).

## Secrets

- No secret in `Debug` output, error messages, logs or anything returned to the frontend.
  Types holding secrets get a hand-written `Debug` that prints `<redacted>` (examples:
  `HeldSecret` in `manager.rs`, `SshAuthMaterial` in `ssh/tunnel.rs`) and a test proving it.
- Secrets are read from the keyring right before connecting; they are never written to
  `app.db` or any file.

## Loopback listeners

A port on `127.0.0.1` can be dialed by any local process and by other local users: one
that forwards what connects to it is a way into the server's network (through SSH, the
network behind the SSH server). So:

- Prefer no listener: give the driver a stream (`relay::Route::connect`, as PostgreSQL and
  Redis do).
- A driver that only dials TCP gets a `relay::OneShot` per connection; never a listener
  that outlives the connection attempt.
- A driver that dials whenever it wants (MongoDB) goes through `ssh::socks`, which also
  asks every connection for a secret of this process.
- An external program the app starts (a backup's dump tool through SSH) gets a
  `relay::ToolRelay` for its job: bound before it starts, accepting nothing until its pid is
  known, dropped as soon as it exited.
- Every such listener serves a connection only after `peer::is_this_process` (for a
  `ToolRelay`, `peer::is_process` with the tool's pid: this process itself is refused) said
  its other end is a socket of that process, drops the others unread and fails closed when
  the check cannot be made.
- Bind such a listener with `TcpSocket` (no `SO_REUSEADDR`), never `TcpListener::bind`.

What these rules do not cover (say it again in a PR that touches them):

- MongoDB through SSH keeps a loopback port open for the life of the tunnel; its secret
  crosses loopback in clear text (readable with packet capture rights, e.g. `CAP_NET_RAW`).
- The origin check names the process, not the code in it: a socket that another process
  shares with this one passes it. On Linux the app sits on the session bus (tao creates a
  `gtk::Application`), and D-Bus messages can carry descriptors, so a SAME-USER process
  could keep its socket inside the app's descriptor table and pass the check on a MySQL
  relay if it also wins the race for the port (not demonstrated; it cannot be done from
  another user; the robust fix is a MySQL driver that accepts a stream). An external
  program (`pg_dump`, a helper process) can therefore not use these listeners: it gets a
  `ToolRelay`, checked against its own pid.
- A backup through SSH keeps its `ToolRelay`'s port open for the whole dump (minutes), not
  the seconds of a `OneShot`: more time to probe it or keep its queue full. The check names
  the tool's process: whoever can act inside it (its own user, who can debug it) can use the
  relay. The tool must connect itself: a wrapper that starts it as another process is
  refused (`relay::NOT_THE_TOOL`), except on Windows, where a process of the tool's job
  object counts (a Scoop / Chocolatey shim's real tool). Linux reads the tool's descriptors
  in `/proc/<pid>/fd` (a set-uid tool or a `/proc` that hides them: refused, closed). The
  tool's pid is released when `child::Running::wait` reaps it (its first poll after the
  exit; on Windows tokio closes the process handle then), up to 2 s before the relay is
  dropped: a connection is forwarded only if, after its socket was found under that pid,
  the tool is still not reaped (`relay::ToolProcess::reaped`, read under the reap's lock).
- A PostgreSQL consumer that stops reading stalls every channel of its tunnel, cancel
  requests included (they share one SSH session).
- A `relay::OneShot` that cannot accept (lasting `accept` failures, retried 50 ms to 800 ms
  then given up) or whose driver never connects stops serving and keeps the listener
  closed to everything until the driver drops it; the driver is told the last lasting
  accept failure since the last connection accepted (a connection reset before it was
  accepted is not a reason), or nothing when there was none (#549).
- `SshTunnel::close()` aborts no forwarding task: it relies on the SSH session ending,
  which ends every channel.
- Windows and macOS: the check and the relays run in CI's unit tests there
  (`peer::tests`, `relay::tests`, the pid check included); a real driver or dump tool never
  went through sshd there. macOS reads the tool's sockets with `proc_pidfdinfo`, through
  `struct socket_fdinfo` offsets written by hand in `peer.rs` (the libc crate lacks it). On
  Windows the listeners are not bound with `SO_EXCLUSIVEADDRUSE`.
- A program that keeps connecting to such a port slows the driver's connection down.

## TLS

- rustls with the `ring` provider only (`install_crypto_provider` in `driver/tls.rs`),
  never `aws-lc`: new TLS-related crates use `default-features = false` + their `ring`
  feature. Check with `grep -c aws-lc src-tauri/Cargo.lock` (must print 0).
- A refused server certificate is `CertificateUntrusted` and a server without TLS (under a
  mode that requires it) `TlsUnavailable`, each with a fixed text (`driver/tls.rs`:
  `certificate_error` reads the typed rustls / webpki cause through the driver's error
  chain; never the library's text, a host name or the certificate). A driver that connects
  through TLS maps both; `tests/tls_errors.rs` checks them against throwaway servers.

## Tests

- Unit tests in `#[cfg(test)] mod tests` next to the code; integration tests in `tests/`
  (helpers in `tests/common/mod.rs`, TablePlus fixtures in `tests/fixtures/`).
  `tests/common/fake_mysql.rs`: a fake MySQL server for the handshakes real servers cannot
  be made to send (any auth plugin name, malformed keys, repeated switches), used by
  `tests/mysql_auth_plugins.rs` (no database needed).
- Integration tests run against real servers and read `TABLEMAX_TEST_*`
  (`TABLEMAX_TEST_PG_URLS`, `TABLEMAX_TEST_MYSQL_URLS`, `TABLEMAX_TEST_MONGO_URLS`,
  `TABLEMAX_TEST_MONGO_READER_URL`, `TABLEMAX_TEST_TLS_DIR`, `TABLEMAX_TEST_SSH`,
  `TABLEMAX_TEST_SSH_DIR`; ClickHouse: `TABLEMAX_TEST_CLICKHOUSE_URLS` (HTTP),
  `TABLEMAX_TEST_CLICKHOUSE_READER_URL` (user with `readonly = 1`),
  `TABLEMAX_TEST_CLICKHOUSE_TLS_PORT` (HTTPS port of the same host); Redis:
  `TABLEMAX_TEST_REDIS_URLS` (user `default`), `TABLEMAX_TEST_REDIS_READER_URL` (ACL user
  `reader`: `+@read +@connection -@dangerous`), `TABLEMAX_TEST_REDIS_TLS_URL` (`rediss://`,
  TLS port of the same server)), printed by `scripts/test-dbs.sh env`. A Redis test
  creates its keys under `tmx:<uuid>:` and deletes them; big volumes go to databases 9
  and above, emptied by the test.
  They panic with a hint when the variables are missing. Each test loops over every URL
  (the version matrix).
- SQL Server is on demand: `TABLEMAX_TEST_MSSQL_URLS` and `TABLEMAX_TEST_MSSQL_READER_URL`
  exist only when the stack was started with `TABLEMAX_TEST_SQLSERVER=1`. Its tests live in
  `tests/sqlserver_*.rs` and start with
  `let Some(urls) = common::mssql_urls() else { return };`: without the server they skip
  with a message (they do not panic), and with `TABLEMAX_TEST_SQLSERVER=1` set a missing
  URL is a failure. CI runs them in `.github/workflows/sqlserver.yml` (pull requests that
  touch SQL Server paths), not in the ordinary Backend job. A test that writes creates its
  own schema `t_<random>` in `tablemax_test` and drops it at the end.
- A PostgreSQL with French messages (`pg16fr`: Debian image, `lc_messages = fr_FR.UTF-8`,
  `tests/docker/pg-locale`) is NOT in the `TABLEMAX_TEST_PG_URLS` matrix: its URL is
  `TABLEMAX_TEST_PG_LOCALE_URL` (printed by `scripts/test-dbs.sh env` while it runs). A test
  that needs a translated server starts with
  `let Some(url) = common::pg_locale_url() else { return };` and skips with a message
  without it (`pg_errors_are_classified_on_a_french_server`,
  `session_timeout_on_a_french_server_is_a_timeout`).
- Run everything: `pnpm test:rust`. One file, containers already up:
  `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test postgres_driver`.
  Unit tests only (no Docker): `cargo test --manifest-path src-tauri/Cargo.toml --lib`.
- `tests/mysql_guard_fuzz.rs` checks the MySQL single-statement guard (`driver/mysql.rs`:
  `lex`, `Compound`) and `safety::classify` against what MySQL and MariaDB really run
  (differential fuzzing: fixed-seed sample and regression corpus in every `cargo test`,
  long run ignored, command in the file's header). Both only err on the closed side: a
  shape they newly accept goes into the file's generators first, a divergence it reports
  goes into its `CORPUS` with the fix, and what is refused on purpose into `KNOWN_REFUSALS`.
- `tests/clickhouse_safety_fuzz.rs` does the same for the ClickHouse classifier: every
  text it calls a read must run for a `readonly = 1` user (created per test with every
  grant, the harmless settings changeable) without a `READONLY` error, change nothing when
  the read/write user runs it, and accept `FORMAT` where `clickhouse_output` puts it.
- Adding a server version = one service in `docker-compose.test.yml` + one URL in the
  `PG_URLS` / `MYSQL_URLS` list of `scripts/test-dbs.sh`.
- A test that must weaken a limit of the code (a cap, a time bound) passes it as a
  parameter through a path compiled only for tests: `#[cfg(any(test, feature = "test-hooks"))]`.
  The `test-hooks` feature is off by default and turned on only by the crate's
  dev-dependency on itself, so a release build never has it (example: the ER graph readers'
  `Session::schema_graph_limited` with a `driver::graph::GraphLimits`), rather than a
  thread-local or process-wide override that would ship in release builds.
- A unit test in `src/` never builds a Tauri app on Windows: `tauri::test::mock_builder()`
  with a window (or `run`'s builder, `generate_context!`, the `Wry` runtime) links tauri's
  Windows menu code, whose Common Controls v6 imports only the app binary's manifest selects
  (tauri-build embeds it in binaries only), so the whole lib test binary does not start there
  (`STATUS_ENTRYPOINT_NOT_FOUND`, no test runs; #737, #753). The lib's unit-test harness cannot
  get the manifest: `cargo:rustc-link-arg-tests` reaches integration test targets only, and
  `rustc-link-arg` (all targets) would also hit the app binary, which already embeds one.
  Keep the decision in a plain function tested on every system; a test that needs an app goes
  into an integration test binary (`tests/mock_app.rs`: `page_started`, the window guard in a
  mock app; `tests/ipc_real_runtime.rs`, #730), which gets the manifest from `build.rs`
  (`tests/windows-test.manifest`). A unit test that builds an app (menu, terminate, the
  `ipc_boundary` ones) sits in a module gated right above its `mod` line by
  `#[cfg(not(windows))]` (or a Linux / macOS `target_os`); `tests::mock_apps_stay_off_windows`
  (`lib.rs`) checks it.
- `pnpm lint` runs clippy on all targets (tests included) with `-D warnings`, as CI does: fix
  warnings instead of silencing them.
- Tauri permissions (`capabilities/default.json`) stay at `core:default`: file pickers are
  opened from Rust (`commands::file_pick`, `transfer::dialog`), so the webview gets no
  dialog permission (`transfer::tests::capabilities_stay_core_default` checks it).
