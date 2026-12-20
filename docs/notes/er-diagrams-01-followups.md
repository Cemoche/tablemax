# ER diagrams step 1 — follow-ups

Plan: `docs/superpowers/plans/2026-12-08-tablemax-er-diagrams-01.md` (Task 15, #349); epic #9;
spec `docs/superpowers/specs/2026-12-08-tablemax-er-diagrams-design.md` (with its amendment of
2026-12-20 for what was built). The issue is the source of truth for each line; this list says
what matters for step 1 and what the user sees today.
Merged pull requests of the step: #245 (spec and plan), #409 (graph contract, dedicated session,
`diagrams` capability), #481 (model), #485 (tab, restore, cancel), #487 (scene, viewport, canvas
drawing), #391 (layout in a worker), #507 / #510 / #513 (MySQL and MariaDB, SQLite, PostgreSQL
readers), #527 (interactive canvas), #559 (saved positions), #562 (image save command), #570
(limits shared by the readers), #652 (PNG and SVG export), #661 (find, neighbours, panel, Show in
Diagram), #712, #726 (keyboard and announcements), #805, #836 (performance), #874 (save dialogs).

## Known limits of step 1 (by design or by a decision of the plan)

- **Tables only.** Views and materialized views are not drawn (they have no foreign keys); a
  partitioned PostgreSQL table is one table (partitions and their key copies are left out).
  One schema per diagram. Links from other schemas to this one are not read.
- **Caps** (`driver/graph.rs` `GraphLimits::DEFAULT`, checked again by the tab): 2,000 tables
  (counted before any column is read), 200,000 columns and key columns, 50,000 links, 100,000
  link columns, 32 MiB of names, 30 s for the whole read (each statement stopped by the server at
  that bound or at the session's own limit when smaller). A schema past a cap is refused with the
  precise reason; reading by neighbourhood above 2,000 tables is step 2.
- **Read**: a fixed number of catalog statements whatever the number of tables (PostgreSQL 4,
  MySQL and MariaDB 4, SQLite a fixed number of blocking calls with `pragma_*` per table, in
  memory), on a dedicated session that the tab opens and closes. A table SQLite cannot read (a
  missing virtual table module) is listed with no columns and a note. Unique keys with an
  expression part or a `WHERE` clause are not keys of the graph. A cardinality "one" needs the
  key columns to be the primary key or a plain unique key.
- **Placeholders**: a foreign key to another schema (PostgreSQL, MySQL and MariaDB across
  databases) or to a table that does not exist (SQLite allows it) draws a dashed box with no
  columns, "not found" for a missing one.
- **Layout**: layered, deterministic, in a Web Worker (a file of the bundle, same origin: the CSP
  `default-src 'self'` is unchanged, never a `blob:` worker); the work stays on the main thread
  only where `Worker` does not exist (tests). Links are straight lines between the key columns
  (orthogonal routing around tables is step 2). Long self-loops are drawn on the right side.
- **Detail by zoom**: columns from 50 %, names only from 20 %, boxes below. Table boxes show 40
  columns at most, then the key columns, then "+ N more columns". The model is built in slices
  that yield to the UI, and links are indexed in a grid per frame (#836, #805, #535, #800).
- **Positions** (`localStorage`, `tablemax.diagramLayouts`, 50 diagrams, entries bounded in
  names and size): per machine, not in `app.db` (the spec's open question 7); a failed write
  (quota, blocked storage) is silent and the places last for the session. Several windows can still
  overwrite each other's entry (#575, closed). Each entry keeps every box's size
  next to its place: a box that changed size (Keys Only, new columns) stays put unless it now
  overlaps another, and is then moved to the right with a line saying so. Known loss: tables
  packed tightly in Keys Only, then moved apart in full mode, lose their Keys Only places once
  any table is moved in full mode (one saved set). The Neighbours view saves nothing.
- **Export**: PNG at 2 px per CSS pixel, reduced to 16,384 px a side and 64 Mpx, refused under
  half that scale ("Too large for PNG; export as SVG"); drawn in chunks of 100 tables with
  progress and Cancel. SVG: only `svg`, `title`, `g`, `rect`, `path` and `text`, fixed attribute
  names, names only in text nodes, texts clipped to their box (#712). The save dialog is the
  backend's; the page sends bytes and a suggested name, never a path; the answer is the file
  name and size, so "Saved <file name>" without the folder (the plan's "Copy path" button was
  dropped for that reason: #562). One save dialog at a time per window; a body is refused
  before the dialog opens when it is too large (256 MiB) or not a PNG or an SVG of the expected
  shape.
- **Accessibility**: the canvas is hidden from assistive technology; the area is one list box
  whose single rendered option is the focused table (a name made of the table, its column
  count and up to three references and referrers), with a polite live region; the Tables Panel
  carries all the information as text. The stable keys are the area's own, not entries of the
  shortcut registry. Checked by the tests with the DOM only: Orca is part of the manual check.
- **MongoDB**: no entry (`diagrams` false); inferred relations are step 4.
- **Flag**: gone with the draft pull request (#349): `ensure_diagrams_enabled` of the commands
  `schema_graph` and `diagram_export_save` and `diagrams_on` of the manager are removed, the
  frontend's `sqlCapabilities` says `diagrams` per dialect like the Rust side;
  `TABLEMAX_EXPERIMENTAL=diagrams` is an unknown name, ignored.

## Open issues about the step

- **#9** the epic (steps 2 to 4 of the spec).
- No other issue about ER diagrams was open when this was written: the review findings of the
  step (#446, #525, #535, #575, #638, #658, #800) are closed.

## Next steps (spec section 2)

2. **Comfort and big schemas**: a mini map; views and their dependencies (`pg_depend`,
   `VIEW_TABLE_USAGE`); several schemas in one diagram; named diagrams of a subset of tables;
   grouping and colour by prefix (`catalog_*`, `sales_*`); orthogonal routing of links around
   tables; the path between two tables; copy of the image to the clipboard; reading by
   neighbourhood past the cap; refresh after a structure commit.
3. **Modelling** (with the epic #16, step 2): draw a link from a column to a table to create a
   foreign key, delete a link, create a table on the diagram, always through the pending changes
   and the SQL preview of structure editing, never a direct DDL; DBML and Mermaid export.
4. **Documents** (with the epic #7, step 5): relations inferred for MongoDB (indexed `*_id`
   fields, a sample), after Compass's Data Modeling.

## Open questions of the spec (section 8) and what the build chose

The questions had a default answer (decisions D1 to D15 "taken without the owner, to challenge");
the build followed them, so the owner can still change any of them:

1. Views in step 1: no (D1, D5); step 2.
2. A default shortcut to open the diagram: none (D2); the palette and the table menu are the
   entries.
3. Export in the current theme (chosen) rather than always light for documentation (D14).
4. The Neighbours view is recomputed and laid out apart (chosen), not a filter of the saved
   layout (D11).
5. The 2,000 table cap (D6), and the other caps listed above, which the build added.
6. Crow's foot notation (chosen) rather than plain arrows (D15).
7. Positions in `localStorage` (per machine, D10), not in `app.db`.

## Candidate issues found while writing this note

- The manual check asks for screenshots and a real Orca run: none was done here (no display).
