# SQL Server step 1 — follow-ups

Plan: `docs/superpowers/plans/2026-12-08-tablemax-sqlserver-01.md` (Task 14, #334); epic #5;
spec `docs/superpowers/specs/2026-12-08-tablemax-sqlserver-design.md`. The issue is the source of
truth for each line, this list says why it matters for step 1 and what the user sees today.

## Known limits of step 1 (by design or by a decision of the plan)

- **Authentication**: SQL Server logins only. No Windows (integrated) authentication, no
  Microsoft Entra, no client certificate, no `verify-ca` (a URL asking for it opens as
  Verify-full). Named instances (`server\INSTANCE`), `tcp:` / `np:` / `lpc:` / `admin:` prefixes
  and `(local)` / `(localdb)` are refused with a message (Host and Port take the server and the
  instance's port).
- **TLS**: the login is always encrypted; `disable` leaves the rest in clear text. Verify-full
  forces TLS 1.2 and takes one certificate (`.pem`, `.crt`, `.der`).
- **Unverified modes** (`disable`, `prefer`, `require`) do not check the TLS handshake signature,
  unlike the other engines' `NoVerify`: tiberius-ng builds its own rustls configuration and its
  trust settings are crate-private (#933, closed as "won't fix until upstream", documented on
  `Trust::AnyCertificate`). `require` still gives encryption without identity.
- **Vendored `tiberius-ng` 0.13.2** (#330): one marked change so that the attention
  acknowledgement after an interrupted `WAITFOR` is read. At every version bump re-apply it and
  run `tests/sqlserver_exec.rs` (`src-tauri/CLAUDE.md`). Upstream report: not filed.
- **Cancel**: by attention on the same connection. Normal case under a second; worst case about
  10.1 s (5 s to finish sending the request, 0.1 s grace, 5 s for the acknowledgement), after
  which the session is lost. A cancel during `COMMIT` is an unknown outcome. Editor statements
  have no time bound (the 60 s bound of #935 is for browse reads only).
- **Money exactness**: `money` / `smallmoney` come through an `f64` (the driver cannot tell the
  scale otherwise): exact below about +-5.5 x 10^11, past it the last digit may differ (decision
  14). `decimal`, `numeric` and the integers are exact. A `money` inside a `sql_variant` reads as
  a float.
- **Result sets**: at most `MAX_RESULT_SETS` per batch and one row budget for the whole batch;
  the rest is read and counted in `sets_dropped`. An error after result sets keeps the sets
  received (also the empty set of the failing `SELECT`).
- **Accounts**: read only (database users and roles, memberships, permissions, the mapped
  login and its disabled flag). Logins and server roles are not read, no ownership, no
  `public`. The backend exists; no screen shows it yet (`users` capability is off).
- **DDL**: a view is its stored definition, an encrypted module or a definition the login may
  not see answers a comment. A table is rebuilt SSMS-style (`GO` between statements); what the
  rebuild does not carry is listed in `driver/sqlserver/ddl.rs` (not the data, not statistics,
  not permissions). Read only: no structure editing, no routine definition view (no `Session`
  method shows a routine's text).
- **Row edits**: the table guard (#791) locks one unlocked row (or the table, when none) to the end
  of the transaction; it does not see a changed constraint, default, trigger or index, and a
  trigger of INSTEAD OF type that keeps the row counts as touching it (pinned by a test).
  Identity columns are refused before sending (`Default` and an empty cell are fine).
- **Boards, diagrams, process list, import, export**: not offered for SQL Server. Boards answer
  `NO_SQL_SERVER_BOARDS`; import and export answer "not supported by this connection" (the
  Dialect arms of `transfer/`). They are the next steps of the spec (2 to 4).
- **Test stack**: SQL Server 2022 only, on demand (about 2 GB of RAM, amd64). Versions 2012 to
  2019 and Azure SQL Database are covered by catalog queries kept compatible and by the fake
  server tests, not by a real server in CI.

## Open issues

- #951 — two grid commits editing a table's first row can deadlock (S to X conversion), the
  sibling of #949 (empty table, fixed in #950). Until it lands, one of two simultaneous
  commits on the same first row may fail with error 1205 and be retried by hand.
- #946 — grid pages cannot be cancelled while blocked by a lock, on any engine. On SQL Server a
  grid page has no lock timeout (`SET LOCK_TIMEOUT -1`): a page waiting on an open transaction
  of another session waits until it ends. The plan's `grid_page_blocked_by_a_lock_is_cancellable`
  was not built for that reason (the issue is marked closed: check its PR before relying on
  this line).
- #456 — "contains" over float, money and xml columns goes through a lossy `CAST` to `nvarchar`.

## Closed while the step was built (kept so the review is not repeated)

- #932 browse calls bounded at 60 s (the session is lost past it); #934 the CA file the
  driver checked is the one tiberius-ng reads, system roots load off the runtime thread; #945
  PostgreSQL table identity now covers the column list like SQL Server's; #949 and #950 the
  table guard no longer deadlocks two commits on an empty table.

## Candidates found while writing Task 14 (not filed)

- The README says import and export are not wired: a check of the Export menu on a SQL Server
  table (manual check section 11) tells whether the menu hides or answers an error.
- `scripts/test-dbs.sh env` prints `TABLEMAX_EXPERIMENTAL=redis,sqlserver,clickhouse`: it loses
  `sqlserver` with the flag (Task 14, second pull request).
