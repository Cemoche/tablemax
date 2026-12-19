# Structure editing step 1 — manual check before activation (for a human)

Plan: `docs/superpowers/plans/2026-12-08-tablemax-structure-editing-01.md` (Task 17, #218);
spec: `docs/superpowers/specs/2026-12-08-tablemax-structure-editing-design.md`; activation
gates: #560. The activation PR turns `structure_editing_ready` on for PostgreSQL, MySQL,
MariaDB and SQLite: **do not merge it before every box below is ticked** (or the owner has
decided to leave one open, in writing on the PR).

**Nothing in this file has been checked on a real window yet**: until this check, the
Structure changes panel, the editable Structure and Index views and the Truncate / Drop
window were only seen by tests (jsdom) and by the layout suite (Chromium, fake backend).
The integration tests (`src-tauri/tests/structure_pg.rs`, `structure_mysql.rs`,
`structure_sqlite.rs`, `table_actions.rs`) cover the backend on real servers in CI; what they
cannot show is what is drawn, the focus, the keys, the dialogs and how it feels on a table
another session is using. Tick the boxes, note what you saw, attach a screenshot where a line
says so.

## Setup

```bash
bash scripts/test-dbs.sh up     # PostgreSQL 16, MySQL 8, MariaDB 11 (+ the test sshd)
pnpm tauri dev                  # once, then close the window (creates app.db)
pnpm demo:db                    # "Demo · Postgres 16" (dev), "Demo · MySQL 8" (staging),
                                # "Demo · MariaDB 11" (prod), "Demo · SQLite" (local); password: tablemax
pnpm tauri dev                  # the branch of the activation PR, WITHOUT TABLEMAX_EXPERIMENTAL
```

Work on scratch tables, created in a SQL tab of each connection (the demo tables stay as
they are). PostgreSQL:

```sql
CREATE TABLE s1 (id serial PRIMARY KEY, name text, qty int, note varchar(20));
INSERT INTO s1 (name, qty, note) SELECT 'n' || g, g, 'x' FROM generate_series(1, 1000) g;
CREATE TABLE s1_child (extra int) INHERITS (s1);
CREATE TABLE big AS SELECT g AS id, md5(g::text) AS v FROM generate_series(1, 5000000) g;
CREATE VIEW s1_names AS SELECT name FROM s1;
```

MySQL and MariaDB: `CREATE TABLE s1 (id int AUTO_INCREMENT PRIMARY KEY, name varchar(50),
qty int, note varchar(20) COMMENT 'kept') ENGINE=InnoDB;` with a few rows, and a `big` table
of a few million rows (`INSERT … SELECT` from itself until it is large enough).
SQLite: `CREATE TABLE parent (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT);
CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id) ON DELETE
CASCADE, code TEXT); CREATE INDEX child_code ON child(code); CREATE VIEW v_child AS SELECT *
FROM child; CREATE TRIGGER t_child AFTER INSERT ON child BEGIN SELECT 1; END;` with rows in
both, one child row per parent.

## 0. The capability is on in the default build

| | Step | Expected |
|---|---|---|
| [ ] | Open `s1` on each of the four connections, `Alt+2` | Columns are editable (`+ Column` in the bottom bar); `Alt+3`: `+ Index` |
| [ ] | Open the view `s1_names` (PostgreSQL), `Alt+2` | Read-only, a line says it is a view; no `+ Column` |
| [ ] | Open the MongoDB demo connection | No structure editing anywhere |

## 1. The gestures, on each engine

Do this block once per engine (PostgreSQL, MySQL, MariaDB, SQLite), on `s1` (SQLite: `child`).

| | Step | Expected |
|---|---|---|
| [ ] | Structure view: double-click the type of `qty`, type `bigint`, `Enter` | Cell marked changed; the Structure changes panel opens below with one line "Change column · qty · type bigint" and, about 200 ms later, the SQL; Commit counter on the toolbar shows 1 |
| [ ] | `Space` on Nullable of `note`; `Alt+Enter` on its Default | Nullable switches; the menu lists the defaults (No default, NULL, …) |
| [ ] | `+ Column` (then `Ctrl+I`) | New row `column_<n>` whose name is in edit; type it, `Enter` |
| [ ] | Select `name`, `Delete`; press it again | Row struck through and marked "Dropped", then restored |
| [ ] | Try to drop `id` | Refused, the reason shown on hover / in the line |
| [ ] | Table name field: rename to `s1_renamed`, `Enter` | A "Rename table" line, "Renamed from s1 when you commit" next to the field |
| [ ] | Index view (`Alt+3`): `+ Index`, columns `name, qty`, Unique | Name proposed (`s1_name_qty_idx` / `_key`); an "Add index" line |
| [ ] | Undo one line in the panel | That change goes, the SQL is planned again |
| [ ] | Read the SQL and the notes | Statements in the engine's order (PostgreSQL: one per kind; MySQL / MariaDB: ONE `ALTER TABLE`; SQLite: a rebuild for the type change). Notes in words, none says "cannot explain". Screenshot of the panel per engine |
| [ ] | **Copy SQL**, paste in a text editor | The same text as shown |
| [ ] | `Ctrl+S` | Committed; Structure, Index, DDL and rows read again; the tab title follows the rename; the sidebar shows the new name |
| [ ] | Make a change, `Ctrl+Shift+Backspace` | Asks first, then the change is gone, nothing ran (DDL unchanged) |
| [ ] | Make a structure change, then try to edit a cell in Data | Refused: "Commit or discard the structure changes first" (and the other way round) |
| [ ] | Close the tab with a pending structure change | Asks first |
| [ ] | Keyboard only: `Tab` into the columns list, arrows, `F2`, `Escape`, the panel's Undo buttons | Focus ring always visible, nothing unreachable |

## 2. The gates of #560, one check each

| | Gate | Engine | What to click | What to see |
|---|---|---|---|---|
| [ ] | 1. Lock mode | PostgreSQL | Add an index on `big(v)` only; while it builds, `SELECT count(*) FROM big` in a SQL tab of another connection | The preview notes "Building these indexes reads the whole table…" and "other sessions can read the table but their changes wait"; the `SELECT` answers during the build |
| [ ] | 1. Lock mode | PostgreSQL | Change the type of `big.id` to `bigint` | Notes: rewrite of the whole table, "can neither read nor change the table" |
| [ ] | 1. Lock mode | MySQL, MariaDB | Change a type on `big` | Notes: copy of the table, writers wait (MariaDB 11.2+: no writers note) |
| [ ] | 1. Lock wait | PostgreSQL, MySQL | In a SQL tab: `BEGIN; SELECT * FROM s1 LIMIT 1;` (leave it open). In `s1`'s tab rename a column, `Ctrl+S` | After about 5 s the commit fails with a lock timeout message, nothing applied, changes still pending; `ROLLBACK` the SQL tab and commit again: applied |
| [ ] | 1. Lock wait | SQLite | Open the same file in `sqlite3`, `BEGIN IMMEDIATE;`; commit a change in TableMax | Fails after about 5 s (database locked), nothing applied |
| [ ] | 2. Cancel | PostgreSQL | Type change on `big` plus a column rename, `Ctrl+S`, then **Cancel** on the toolbar during the rewrite | "Cancelled"/nothing applied: the rename did not run, the DDL is unchanged; the tab is usable at once |
| [ ] | 2. Cancel | MySQL, MariaDB | A type change on `big`, `Ctrl+S`, **Cancel** | Stopped, table unchanged (DDL), no "outcome unknown" |
| [ ] | 3. Approved preview | any | Make a change, wait for the SQL; in a SQL tab of another connection add a column to the same table; `Ctrl+S` in the first tab | "The table changed since this SQL was planned, so nothing was committed"; the new SQL is shown; commit again works |
| [ ] | 4. Children | PostgreSQL | On `s1` (parent of `s1_child`) drop `note` | Note "These column changes are also made on the 1 table that inherits from this one … : public.s1_child"; after commit `s1_child` has no `note` either. A comment-only change: no such note |
| [ ] | 5. System objects | all | Sidebar menu of a system table; PostgreSQL `information_schema` tables; MySQL `mysql.user`; SQLite `sqlite_sequence` | Structure read-only, no Truncate… / Drop… |
| [ ] | 6. `search_path` | PostgreSQL | `CREATE SCHEMA evil; CREATE TABLE evil.pg_attribute (x int);` then `ALTER ROLE postgres SET search_path = evil, pg_catalog, public;`, reconnect, open `s1` | Columns, indexes and the structure preview are the same as before; reset the role's `search_path` after |
| [ ] | 7. Notes in words | all | Across the checks above, look at every note | Each note is a sentence of its own, never the "cannot explain" fallback |
| [ ] | 8. Errors | PostgreSQL | A role that does not own `s1` (`CREATE ROLE r LOGIN PASSWORD 'tablemax'; GRANT SELECT ON s1 TO r;`), a connection as `r`, change a column | A clear "must be owner" style refusal, nothing applied |
| [ ] | 8. Errors | MySQL | A user with only `SELECT` on `s1` | The message says which privilege is missing |
| [ ] | 9. Table actions | PostgreSQL | Truncate… `s1` with and without **Cascade**; Drop… a table referenced by a foreign key, without then with Cascade | The SQL shown changes with the option (`… CASCADE`) and the Cascade note appears; without Cascade the server's refusal is shown, nothing done |

## 3. Safe mode (a `prod` connection)

| | Step | Expected |
|---|---|---|
| [ ] | "Demo · MariaDB 11" (tagged prod): change a column, `Ctrl+S` | The confirmation dialog lists the `ALTER TABLE` and the notes; Cancel: nothing ran, the change stays pending; Run: applied |
| [ ] | Same connection: Truncate… a table | The window shows the connection and its prod tag; Run asks once more ("Run on prod"), then runs |
| [ ] | A connection with safe mode **Off** | Commit runs without a dialog; Truncate… / Drop… are still confirmed in their window |

## 4. Truncate and drop (each engine)

| | Step | Expected |
|---|---|---|
| [ ] | Right-click a table, Truncate… | Options of the engine (PostgreSQL Cascade, Restart identity; SQLite Reset AUTOINCREMENT only on `parent`; MySQL / MariaDB none), the exact SQL, the notes (MySQL: AUTO_INCREMENT reset, no trigger; SQLite: DELETE triggers fire, referencing tables) |
| [ ] | Run | Rows gone; the table's open tabs reload |
| [ ] | Drop… | Run stays off until the table's name is typed exactly; after Run the table's tabs close and the sidebar no longer lists it |
| [ ] | With a pending cell edit in the table's tab, Drop… | Refused: commit or discard first |
| [ ] | Open Drop…, then in a SQL tab drop and recreate the table, then Run | Nothing ran: "dropped and created again … since this window read it" |
| [ ] | SQLite: Drop… `child` | Note naming the view `v_child` that will fail |
| [ ] | MySQL: Truncate… `big`, **Stop** quickly | Either "Stopped: nothing was changed" or the "may or may not have been emptied" message; never a false "done" |

## 5. SQLite rebuild with a foreign key

| | Step | Expected |
|---|---|---|
| [ ] | `child`: change the type of `code` to INTEGER (some codes like `'007'`) | Notes: the table is rebuilt; values of `code` converted ('007' → 7) |
| [ ] | Commit | `child_code` index, `v_child` view and `t_child` trigger are back (`sqlite_schema`); rows and ids kept; `PRAGMA foreign_key_check` clean; `PRAGMA foreign_keys` is as before |
| [ ] | Insert a child row with a `parent_id` that does not exist (with foreign keys off in a SQL tab), then change `child`'s type again | The commit fails naming the violating row, nothing applied |
| [ ] | `parent` (AUTOINCREMENT): change a type, commit, insert a row | The next id continues after the old maximum |

## 6. Connection lost and owner decisions

| | Step | Expected |
|---|---|---|
| [ ] | PostgreSQL: type change on `big`, `Ctrl+S`, then `docker restart` the PostgreSQL container during the rewrite | "The connection was lost during the commit: … may or may not have been applied"; after reconnect the structure is read again |
| [ ] | **Owner decision, MySQL / MariaDB concurrent `ALTER`** (`driver/mysql/structure.rs`, "What is left open"): a second connection's `ALTER` queued behind an open transaction, then a TableMax commit on the same table | Known: TableMax's `ALTER` can restate definitions read before the other change and undo it silently. Decide: accept as a documented limit (README "Known limits of structure editing") or require `LOCK TABLES … WRITE` before activating |
| [ ] | **Owner decision, 10-minute statement bound** (PostgreSQL `DDL_STATEMENT_TIMEOUT_SECS`) and 5 s lock wait (`DDL_LOCK_TIMEOUT_SECS`) | Keep, or make them settings |
