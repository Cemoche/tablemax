# Structure editing step 1 — follow-ups

Plan: `docs/superpowers/plans/2026-12-08-tablemax-structure-editing-01.md`; spec:
`docs/superpowers/specs/2026-12-08-tablemax-structure-editing-design.md` (§2 roadmap);
activation gates: #560; manual check: `structure-editing-01-manual-check.md`. An open issue,
when there is one, is the source of truth; this list says why each point matters and which
step of the roadmap it belongs to.

## Open issues

- **#729** — PostgreSQL `TRUNCATE` of an inheritance parent also empties its children, and
  `CASCADE` (truncate and drop) reaches objects the window does not name. Step 1 says it in
  words ("not listed here"); naming them is the fix.
- **#928** — the older PostgreSQL metadata queries qualify catalog relations and functions
  (gate 6) but not operators and casts; the structure editor's own context queries already
  qualify everything.

## Decided during the build, to revisit

- **MySQL / MariaDB: a concurrent `ALTER` can be undone silently**
  (`driver/mysql/structure.rs`, "What is left open"). The context is read again just before
  the `ALTER`, but nothing holds the definition between that read and the `ALTER` taking its
  metadata lock: when another connection's DDL is already queued on the table, ours runs after
  it with the definitions read before it. Closing it needs `LOCK TABLES … WRITE` around the
  read and the `ALTER` (commits implicitly, blocks every reader for the whole `ALTER`). Owner's
  call at activation (manual check §6); documented as a known limit in the README meanwhile.
- **No `ALGORITHM` / `LOCK` clause on MySQL / MariaDB** (#929): an explicit `LOCK=NONE` refuses
  statements the server could run; the preview says what may copy or lock instead. Explicit
  hints are step 3 of the roadmap.
- **PostgreSQL time bounds**: 5 s lock wait (`DDL_LOCK_TIMEOUT_SECS`, spec D10) and 10 minutes
  per statement (`DDL_STATEMENT_TIMEOUT_SECS`, #929). Not settings yet; a long rewrite belongs
  to a maintenance window. MySQL / MariaDB `ALTER` has no time bound (only its lock wait).
- **Privilege refusals stay `ErrorKind::Query`** with an explanatory line (#930), not `Auth`.
- **Volatile defaults** (`addedDefault` note) are guessed from the text: a constant or a known
  stable function is not noted, anything else is noted as "may"; a domain type with constraints
  is not seen.

## Roadmap step 2 (keys and creation)

- Foreign keys (add, drop, modify), primary key (set, change, remove), `CHECK` constraints.
- Create a table (a "new table" tab committed with `Ctrl+S`).
- Column order (MySQL / MariaDB `AFTER` / `FIRST`, SQLite by rebuild, refused on PostgreSQL).
- Rename a column in the same commit as a SQLite rebuild.

## Roadmap step 3 (advanced indexes and comfort)

- Index method, partial index condition, expression parts, MySQL prefix lengths, index comment.
- `CREATE INDEX CONCURRENTLY` (PostgreSQL, outside a transaction).
- An optional `USING` expression for a PostgreSQL type change (step 1 writes none: values that
  do not fit are refused by the server).
- A side form for one column; search in the Structure view; multi-table truncate / drop;
  "ignore foreign keys" for truncate / drop on MySQL.

## Roadmap step 4 (other objects)

- Duplicate a table; views, triggers, PostgreSQL types and sequences; table comment; MySQL
  table options (engine, charset, collation, `AUTO_INCREMENT`, row format).
