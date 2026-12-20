# ClickHouse step 1 — follow-ups

Plan: `docs/superpowers/plans/2026-12-08-tablemax-clickhouse-01.md` (Task 15, #367); epic #8;
spec `docs/superpowers/specs/2026-12-08-tablemax-clickhouse-design.md`. The issue is the source
of truth for each line; this list says why it matters for step 1 and what the user sees today.
Merged pull requests of the step: #281 (spec and plan), #472 (test stack), #509 (driver kind,
flag, TLS modes), #522 (types, decoder), #524, #532, #551, #558, #565 (HTTP transport), #566
(editor lexing), #573 (safe mode), #659 (session), #896, #972 (structure, DDL, grid), #976 (SQL
tabs), #980, #981 (export). #982 was still in review when this was written.

## Known limits of step 1 (by design or by a decision of the plan)

- **Protocol**: the HTTP interface only. The native protocol (9000, 9440) is never used; the
  form says so under Port.
- **TLS**: no `prefer` (two ports, not one negotiation); a URL asking for it opens as Disable.
  Default Verify-full for a remote host, Disable for a local one or behind SSH. Without TLS the
  password travels in a request header, in clear text (the form warns).
- **Grid**: read only on every table, view, materialized view and dictionary
  (`grid_editing` off; `changes_apply` and `changes_preview` refuse before anything else).
  Row edits, insert, delete and CSV import are step 2. The grid never reads a stream engine
  (Kafka, RabbitMQ, NATS, FileLog...): the server's error is shown and no message is consumed.
- **Structure**: read only. The primary key is shown as a non-unique `primary key` index; skip
  indexes come from `system.data_skipping_indices`, which needs its own grant (code 497): a
  `readonly = 1` user with only `SELECT` on its database sees no skip index (the DDL still
  shows them). `EPHEMERAL` columns are left out (they hold nothing and cannot be selected; the
  DDL shows them). No foreign keys.
- **Table identity** (#972, decision for #791): the `system.tables` UUID plus a SHA-256 of the
  column list. Misses databases without table UUIDs (`Ordinary`, `Memory`, `Lazy`, the MySQL /
  PostgreSQL / SQLite engines: a table re-created with the same columns looks the same) and
  changes of codec, TTL, settings or skip index (on purpose). Nothing commits on it yet.
- **SQL tab**:
  - A server session per tab (`session_timeout = 3600`): an expired session is a lost
    connection (code 372); a session locked by a query still stopping (373) is retried for
    `CANCEL_TIMEOUT`, then "the previous query is still stopping".
  - The tab keeps the first `MAX_RESULT_ROWS` (10,000) rows and drops the response; a value is
    kept whole up to `MAX_ROW_BYTES` (32 MiB) per cell and a result up to `MAX_RESULT_BYTES`
    (64 MiB).
  - A statement with its own `FORMAT`, or a statement ending in a comma, shows the server's
    text in one `result` column. A trailing comma (`SELECT 1,`) gets no clause added.
  - Exporting a SQL tab's result is refused on ClickHouse (the tab's session is not the
    export job's); exporting a table or a filtered grid works (#981).
- **Safe mode**: reads are `SELECT`, `WITH`, `SHOW`, `DESCRIBE`, `EXISTS`, `EXPLAIN` of a read,
  fail closed. Cost of failing closed (#980): `x IN tuple(1, 2)`, `ARRAY JOIN range(3)`,
  `max_threads = 0` and `= DEFAULT`, a statement over 256 KiB, an unknown name in a table
  position all ask for confirmation on a protected connection (`KNOWN_REFUSALS` of the fuzz
  file). `IS DISTINCT FROM` as an operator is not in the server corpus: the server's full
  support came after 25.8. A large `max_...` value still raises a profile's limit within its
  constraints (more work for the server, not another kind of work).
- **Session settings** (#643, #982): a confirmed `SET` stays in force for every later request of
  the tab's session. Decision of #982 (option 2): after a statement that may change the session
  (every `SET`, `SET ROLE`, `GRANT`, an unknown first word, a `CREATE`/`ALTER` naming a
  user, role, profile, quota, policy or setting), every later statement of that tab is a write
  for safe mode until the session is replaced (a new tab session or a reconnect). A `SET
  max_threads = 2` counts too. `ALTER USER` or a profile change acts on the user for every
  later session, like a profile set by an administrator: the statement itself is marked.
- **History**: a call of a table function that takes credentials (`remote`, `mysql`,
  `postgresql`, `s3`, `url`, `jdbc`... and their `...Cluster` forms) is never recorded.
- **Cancel**: abort plus `KILL QUERY ... ASYNC` on a new connection. On 25.8 the `KILL` needs
  `SELECT(query_id, user, query) ON system.processes`, even for the user's own queries. A user
  without it (the test `reader`) gets "Cancelled" at once while the query runs on until it
  ends; the tab's next statement waits for it (decision of #976: no grant added to the test
  user). At level 0 or 2 the server stops a read when its client goes away.
- **Exports** (#981): streamed with no row cap, `readonly = 2` (nothing at level 1); a value over
  32 MiB is refused (`Invalid`), never cut; the SQL file names tables qualified (as `SHOW
  CREATE` does).
- **Version**: tested on 25.8 LTS (image pinned by tag and digest). Older servers are not
  covered by a test; the system tables read are the ones of 25.8.
- **Test stack**: always started with `scripts/test-dbs.sh up` (one small container); the
  demo database `tablemax_demo` is seeded by `pnpm demo:db` (a million rows, a few seconds).

## Open issues about the step

- **#643** SET in a SQL tab changes what later statements do: fixed by PR #982 (open, in review
  when this was written); the manual check has the lines for it.
- **#644** make the editor's lexer tests read `tests/fixtures/clickhouse-lexer-cases.json`, check
  the corpus against the real server, widen the fuzz alphabet.
- **#689** tell the user when the server refuses to stop a query (a specific message instead of
  "Cancelled"), a `readonly = 2` test user, the count of a materialized view's inner table, a
  tighter row-policy test.
- **#983** CI flake: `export_cancelled_before_its_cursor_leaves_no_cursor` (not ClickHouse
  specific; seen in the ClickHouse export tests).
- **#8** the epic: steps 2 to 4 of the spec.

Closed: #624 (classifier: aliases, long statements, lifted limits; PR #980), #894 (CI flake of
`wrong_port_for_the_tls_mode_says_so`, 10 s TLS limit under load),
#896 (a plain port silent after the ClientHello is "TLS unavailable").

## Next steps (spec section 3)

2. **Write**: insert from the grid (one multi-row `INSERT` per commit, no transaction, said on
   screen), delete and update by matching every column with an "exactly one row" check
   (lightweight `DELETE` / `UPDATE` when the server has them, else a mutation with
   `mutations_sync` and a cost warning), CSV import.
3. **Analytic comfort**: live progress, the process list (`system.processes`, `KILL QUERY`,
   the `processes` capability), HTTP compression of large results, `FINAL` for Replacing and
   Collapsing engines, dedicated "Materialized views" and "Dictionaries" sidebar sections,
   nested types as JSON, completion of functions read from `system.functions`, user functions
   as routines. Also here: exporting a SQL tab's result.
4. **Extras**: HTTP path and proxy, load balancer keep-alive headers, cluster awareness,
   TablePlus import of ClickHouse connections, certificate or JWT authentication.

## Open questions of the spec (section 8) and what the build chose

The spec's eight questions had a default answer ("decisions taken without the owner, to
challenge"); the build followed them, so the owner can still change any of them:

1. Insert from the grid in step 1: no (step 2).
2. Arrays, maps and tuples as ClickHouse literals rather than JSON: not in step 1 (nested types
   as JSON is step 3; the grid shows the server's text form).
3. Materialized views and dictionaries under "Views": yes (dedicated sections in step 3).
4. `readonly = 2` forced on reads: yes, and the server refuses a misclassified write.
5. `User-Agent` and `query_id` naming TableMax: yes (`User-Agent: TableMax/<version>`, `query_id` `tablemax-<uuid>`).
6. Dates without a time zone conversion: yes, as the server writes them (the column's zone).
7. Live progress in step 1: no (step 3).
8. The native protocol: never.

## Candidate issues found while writing this note

- The seed `scripts/demo/clickhouse.sql` was written without a server at hand (the container is
  never started on the authoring machine): the first run is the first line of the manual check.
- `docs/notes/clickhouse-01-manual-check.md` asks for screenshots: none was taken.
