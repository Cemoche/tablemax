# ER diagrams step 1 — manual check (for a human)

Plan: `docs/superpowers/plans/2026-12-08-tablemax-er-diagrams-01.md` (Task 15, #349); spec
`docs/superpowers/specs/2026-12-08-tablemax-er-diagrams-design.md`. The pull request that turns
diagrams on (the draft one) stays a draft until this list is done.

**Nothing in this file has been checked on a real window yet.** Tick the boxes as you go, note
what you saw, attach a screenshot where a line says "shot". The column "Automated" names the
tests that cover the logic (vitest in `src/features/diagram/`, Rust in `src-tauri/tests/`); what
they cannot show is the window: what is drawn, how smooth it is, focus, keys, dialogs, the real
screen reader and the installed app. Passwords are the fake, documented test ones (`tablemax`;
the SSH tunnel user `tunnel`, password `tunnel-pass`).

## Setup

```bash
bash scripts/test-dbs.sh up                             # PostgreSQL 54321, MySQL 33061, MariaDB 33062, the test sshd 2222
TABLEMAX_EXPERIMENTAL=diagrams pnpm tauri dev           # once, then close the window (creates app.db)
pnpm demo:db                                            # the "shop" data and the Demo connections
TABLEMAX_EXPERIMENTAL=diagrams pnpm tauri dev
```

(The draft pull request removes the flag: then run the same without `TABLEMAX_EXPERIMENTAL`.)
The demo databases hold five tables (`customers`, `products`, `orders`, `order_items`,
`edge_cases`) with three foreign keys: `orders` → `customers`, `order_items` → `orders` and
`products`.

### A schema of 400 tables (PostgreSQL)

Tables `t000` to `t399`; every table references its parent in a tree of branching 3 and the root
(`owner_id`), so there are about 800 links. Run it once:

```bash
docker exec -i tablemax-test-pg16-1 psql -U postgres -d tablemax_demo -v ON_ERROR_STOP=1 <<'SQL'
DROP SCHEMA IF EXISTS er400 CASCADE;
CREATE SCHEMA er400;
DO $$
BEGIN
  CREATE TABLE er400.t000 (id bigint PRIMARY KEY, name text NOT NULL);
  FOR i IN 1..399 LOOP
    EXECUTE format(
      'CREATE TABLE er400.t%s (id bigint PRIMARY KEY, parent_id bigint REFERENCES er400.t%s(id), '
      || 'owner_id bigint REFERENCES er400.t000(id), name text NOT NULL, created_at timestamptz, note text)',
      lpad(i::text, 3, '0'), lpad(((i - 1) / 3)::text, 3, '0'));
  END LOOP;
END $$;
SELECT count(*) FROM information_schema.tables WHERE table_schema = 'er400';
SQL
```

It prints `400`. Remove it at the end with `DROP SCHEMA er400 CASCADE`. In TableMax, `Ctrl+K` to
switch to the schema `er400`.

### Many tables on MariaDB (for the Cancel check)

```bash
{ echo "DROP DATABASE IF EXISTS er1500; CREATE DATABASE er1500;"; for i in $(seq 1 1500); do \
  echo "CREATE TABLE er1500.t$i (id INT PRIMARY KEY, p INT, name VARCHAR(50), note TEXT);"; done; } \
  | docker exec -i tablemax-test-mariadb11-1 mariadb -uroot -ptablemax
```

Remove it with `DROP DATABASE er1500`.

- [ ] Seeds ran: `er400` has 400 tables, `er1500` has 1,500.

## 1. The flag and the entry points

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Start WITHOUT `TABLEMAX_EXPERIMENTAL`, connect **Demo · Postgres 16**, `Ctrl+P`, type `diagram` | No diagram action; the table menu in the sidebar has no "Show in Diagram" (before the flag removal only) | `diagrams_capability_needs_the_flag` |
| [ ] | Start with `TABLEMAX_EXPERIMENTAL=diagrams`, same steps | **Open ER Diagram** is listed; right-click a table in the sidebar: **Show in Diagram** | palette and sidebar tests |
| [ ] | Connect **Demo · MongoDB** | No diagram entry anywhere: not in the palette, not in the table menu | `capabilities` fixture (`diagrams` false for MongoDB) |
| [ ] | A disconnected workspace (restored session) | No call is made until it is reconnected; the tab says nothing is available rather than failing | `DiagramTab.test.tsx` |

## 2. The shop diagram, every engine

For each connection do the steps below, then the next one: **Demo · Postgres 16**, **Demo ·
MySQL 8**, **Demo · MariaDB 11** (tagged `prod`: a diagram is a read, no confirmation is asked),
**Demo · SQLite** (SQLite has one schema, `main`).

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `Ctrl+P` → **Open ER Diagram** | A tab "Diagram: <schema>" opens; "Reading schema…" then "5 tables · 3 relationships" (shot, once per engine); the tables are placed with `customers` and `products` left, `orders` in the middle, `order_items` right | `useSchemaGraph.test.ts`, `schema_graph_pg.rs`, `schema_graph_mysql.rs`, `schema_graph_sqlite.rs` |
| [ ] | Each table box | Name in a header, a row per column with its type in a quieter colour, `PK` and `FK` badges as in the Structure view | `scene.test.ts`, `draw.test.ts` |
| [ ] | Each link | A crow's foot at the table that references (many) and a bar at the referenced one; a zero-or-one circle when the key column accepts `NULL` (none in the shop data: check `orders.customer_id` NOT NULL has a bar, no circle) | `model.test.ts` (cardinalities) |
| [ ] | `edge_cases` | A table with no link, placed in the grid of isolated tables at the end | `layout.test.ts` |
| [ ] | `Ctrl+P` → **Open ER Diagram** again | The existing tab is shown, no second tab, no new read | `workspaces.test.ts` |
| [ ] | Close the tab, open it again | Read again (the tab keeps nothing of the graph) and the same layout | same |
| [ ] | Double-click `orders` | A data tab for `orders` opens (pinned, not a preview) | `DiagramCanvas.test.tsx` |
| [ ] | Select `order_items` → **Open Data**, then the Tables Panel's **Open Structure** | The data tab, then the same tab on its Structure view | `DiagramPanel.test.tsx` |
| [ ] | Sidebar: right-click `orders` → **Show in Diagram** | The diagram of the table's schema opens (the open one if any) with `orders` selected and centred | `workspaces.test.ts`, `DiagramTab.test.tsx` |
| [ ] | Palette on a table tab: **Show Table in Diagram** | Same | palette tests |
| [ ] | Rename the tab (double-click its title), close and restore the session (`Ctrl+Shift+R` after a restart) | The new name is kept; the diagram reads again once reconnected | session tests |

## 3. Through SSH

Connection to PostgreSQL over SSH: SSH host `127.0.0.1`, port `2222`, user `tunnel`, password
`tunnel-pass`; database host `pg16`, port `5432`, user `postgres`, database `tablemax_demo`.
Do the same with `mysql8` (3306) and `mariadb11` (3306), root and `tablemax_demo`.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | PostgreSQL over SSH: connect (**Trust and connect**), open the diagram | Same five tables and three links as the direct connection | SSH tests of the graph readers use the same session |
| [ ] | MySQL and MariaDB over SSH | The same | same |
| [ ] | While it reads, `ss -ltnp` | No new listening port opened by TableMax | `relay` and SSH tests |
| [ ] | Stop the SSH server (`docker stop tablemax-test-sshd-1`) while the diagram is open, press Refresh | An error line with the cause and Retry, not a freeze; after `docker start` and a reconnect, Retry works | `useSchemaGraph.test.ts` |

## 4. Reading: Cancel, errors, caps

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | MariaDB (a connection to `127.0.0.1:33062`, user `root`, database `er1500`): open the diagram and press **Cancel** during "Reading schema…" | The line becomes "Cancelled" with **Retry** within about a second; no error; in `SHOW PROCESSLIST` the catalog query is gone. If the read ends before you can press, note it and add tables | `useSchemaGraph.test.ts` (cancel), `schema_graph_limits.rs` |
| [ ] | Retry | Reads again; "1,500 tables" is more than a screen: Fit shows boxes | same |
| [ ] | Close the tab while it reads | The read stops (no process left on the server), the app stays responsive | same |
| [ ] | Press Refresh while a read is in flight | Nothing starts: one read at a time | same |
| [ ] | Navigate the sidebar and open a grid while a diagram reads | They do not wait for it | manager tests |
| [ ] | A schema with no table (`CREATE SCHEMA empty_s`, switch to it) | "This schema has no tables." | `DiagramCanvas.test.tsx` |
| [ ] | A link to another schema (`CREATE SCHEMA other_s; CREATE TABLE other_s.ref (id int PRIMARY KEY); CREATE TABLE public.x (id int PRIMARY KEY, r int REFERENCES other_s.ref(id))`) | `other_s.ref` is a dashed placeholder without columns | `model.test.ts` |
| [ ] | SQLite: a link to a missing table (`PRAGMA foreign_keys = OFF; CREATE TABLE p2 (id INTEGER PRIMARY KEY, q INTEGER REFERENCES nothing(id));` on a copy of the demo file) | A dashed placeholder `nothing` marked "not found" | `schema_graph_sqlite.rs` |

## 5. The 400-table schema: smoothness

Switch to the schema `er400` on **Demo · Postgres 16** and open the diagram.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Open | "400 tables · about 800 relationships" and the diagram appears; the window stays responsive during "Laying out…" (type in Find, move the pointer) | `useDiagramLayout.test.ts`, `renderCost.test.tsx` |
| [ ] | The same schema opened a second time (close the tab first) | The same picture (the layout is deterministic) | `layout.test.ts` |
| [ ] | Zoom with `Ctrl` + wheel from 10 % to 200 % and back, quickly, over the whole schema | Smooth, no stutter you can feel; text appears from 50 %, table names alone between 20 % and 50 %, plain boxes below | `draw.test.ts`, `scene.test.ts` |
| [ ] | Pan by dragging the background across the whole schema; wheel scrolling | Smooth | `DiagramCanvas.test.tsx` (one draw per frame) |
| [ ] | Drag one table with many links | It follows the pointer without lag; its links follow; `Esc` during the drag puts it back | same |
| [ ] | Hover tables while moving the pointer fast | Highlight of the table's links, no lag | same |
| [ ] | **Fit** | The whole diagram in the view | `viewport.test.ts` |
| [ ] | Select a table | Its links turn to the active colour, the others fade | `draw.test.ts` |
| [ ] | Watch the process: `top -p $(pgrep -f tablemax)` while panning for 30 seconds | CPU stays modest when idle; memory does not climb | `renderCost.test.tsx` |

## 6. Moving, closing, positions

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | In the shop diagram drag `orders` somewhere, then zoom and pan, close the tab, open it again | `orders` is where you left it, the zoom and pan are the same | `diagramLayouts.test.ts`, `useDiagramLayout.test.ts` |
| [ ] | Quit TableMax and start it again, open the diagram | The positions are still there (kept on this machine) | same |
| [ ] | Another connection to the same server, same database | Its own layout (the key holds the connection), not this one | same |
| [ ] | Create a table in a SQL tab: `CREATE TABLE audit_log (id serial PRIMARY KEY, order_id bigint REFERENCES orders(id));` then back on the diagram `Ctrl+R` | The new table is placed on the right of the set, with a line "1 new table placed on the right. Reset Layout to rearrange." (shot); the rest has not moved | `useDiagramLayout.test.ts` |
| [ ] | `DROP TABLE audit_log`, `Ctrl+R` | The table is gone, no error, nothing else moved | same |
| [ ] | **Reset Layout** | The tables are arranged again as on first opening, the view is fitted, the saved positions are forgotten (close and reopen: automatic layout) | same |
| [ ] | **Keys Only** on and off after moving tables | The boxes change; tables that would overlap are moved right with a line saying how many | `useDiagramLayout.test.ts` |
| [ ] | In `localStorage` (developer tools, if you have them): `tablemax.diagramLayouts` | An entry per diagram, at most 50; nothing is written before you move a table | `diagramLayouts.test.ts` |

## 7. Neighbours, find, panel

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Select `orders`, switch on **Neighbours**, depth 1 | `orders`, `customers` and `order_items` only, laid out apart; the status line says "Neighbours of orders" and "Positions in this view are not saved" | `find.test.ts`, `DiagramTab.test.tsx` |
| [ ] | Depth 2 | `products` appears too | same |
| [ ] | Move a table in this view, switch back to **All tables** | The saved layout of every table, as before | `useDiagramLayout.test.ts` |
| [ ] | In `er400`, select `t010`, Neighbours depth 2 | A few tables only, near their centre | `find.test.ts` |
| [ ] | **Find table**: type `ord` | The panel's list is filtered; matching tables are marked; "N tables found" is announced; `Enter` selects and centres the first (animated unless reduced motion is on); `Esc` empties it | `find.test.ts`, `FindField` tests |
| [ ] | Open the **Tables Panel** (toolbar), drag its left edge | The width changes and is kept after a restart; hiding it is kept too | `DiagramPanel.test.tsx` |
| [ ] | Select `orders` | The panel shows its columns in a table (Name, Type, Key, Nullable), **References** `customers`, **Referenced by** `order_items`; each is a button that selects and centres the other table | same |
| [ ] | In `er400` scroll the panel's list | Smooth (it is virtualized), arrow keys, Home / End, Page Up / Down move in it | same |
| [ ] | Panel buttons **Open Data**, **Open Structure**, **Show Neighbours** | Each acts on the selected table | same |

## 8. Keyboard only

Do this part without touching the mouse.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `Tab` until the diagram area has the focus | A two-tone focus ring around the area and a ring around the focused table; `Tab` again leaves (no trap) | `DiagramCanvas.test.tsx` |
| [ ] | Arrow keys | The focus goes to the nearest table in that direction and the view follows; at an edge "No table to the left" (etc.) is announced and the focus stays | `spatialNav.test.ts` |
| [ ] | `Home`, `End` | First and last table by name | same |
| [ ] | `Space`, then `Escape` | "<table> selected", then "Selection cleared" | same |
| [ ] | `Enter` | The table's data opens | same |
| [ ] | `Shift` + arrow, several presses | The table moves by 16 px each; once the keys rest the positions are saved (restart to check) | same |
| [ ] | `+`, `-`, `0` | Zoom in and out, then fit | same |
| [ ] | Type a letter (say `o`) | The Find field takes the focus with the letter; a name that starts with `0` is typed in Find directly | same |
| [ ] | Toolbar: arrow keys move along the buttons; each button has a name and a tooltip | Reachable and named | `DiagramToolbar.test.tsx` |
| [ ] | Reduced motion (the system setting) on, then Find `Enter` | The view jumps, no animation | `DiagramCanvas.test.tsx` |

## 9. Orca (Linux screen reader)

Start Orca (`orca`), then TableMax.

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Move the focus onto the diagram area | Orca says "Diagram of schema public: 5 tables, 3 relationships" and the keys help once | `DiagramCanvas.test.tsx` |
| [ ] | Arrow to `orders` | "orders, 5 columns, references customers, referenced by order_items" (the numbers as in the data); each move is announced once, a repeated identical message is announced again | `spatialNav.test.ts` |
| [ ] | Read the Tables Panel with the browse keys | Every table, its columns as a table, its relationships as buttons: everything the picture shows, without the canvas | `DiagramPanel.test.tsx` |
| [ ] | The status line ("Reading schema…", "5 tables · 3 relationships", "N new tables placed…") | Announced politely, never twice | `DiagramTab.test.tsx` |
| [ ] | Export | "Saved <file>" is announced; an error is announced as an alert | `ExportMenu.test.tsx` |

## 10. Light and dark theme

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Settings → **Fonts & Themes** → Light, then Dark, with the diagram open | Boxes, links, text, badges and the selection colours follow the theme at once; no unreadable text; link and box edges are visible against the background (shot of each) | `diagramTheme.test.ts` |
| [ ] | A table found by Find, the focused table, the selected one | Three visibly different marks in both themes | `draw.test.ts` |
| [ ] | Interface size 130 % and 90 % | The toolbar and panel do not clip; the canvas stays sharp | layout suite |

## 11. Export

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | **Export** → **PNG Image…** in the shop diagram | A native save dialog opens with `<schema>-diagram.png`; after saving, "Saved <file name>" (no folder); the file opens in an image viewer at twice the diagram's size, all five tables, in the current theme, no selection or highlight (shot) | `png.test.ts`, `ExportMenu.test.tsx`, `transfer/image.rs` tests |
| [ ] | **Export** → **SVG Image…** | `<schema>-diagram.svg`; opens in a browser and in Inkscape or another viewer; text is selectable; `grep -c "<script\|href\|<image\|<style" file.svg` prints `0` | `svg.test.ts` |
| [ ] | Export while zoomed on one corner | The WHOLE diagram, at full detail | same |
| [ ] | **Keys Only** on, export | Key columns only | same |
| [ ] | Neighbours view, export | Only the neighbours; the name is `<table>-neighbours.png` or `.svg` | same |
| [ ] | `er400`: **Export** → PNG | A "Rendering… n / N" line with **Cancel**; the window stays responsive; the file opens | `png.test.ts` |
| [ ] | Press **Cancel** during that render | No dialog, no file | same |
| [ ] | Cancel the save dialog | Nothing is shown, nothing is written | `ExportMenu.test.tsx` |
| [ ] | A table name with `<`, `&`, an accent and a quote (create `CREATE TABLE "a<b&c""é" (id int PRIMARY KEY)`), export SVG and open it | The file is valid XML and shows the name (cut if long) | `svg.test.ts` |
| [ ] | Save over an existing file | The dialog asks to replace; the file is complete | `transfer/image.rs` tests |

## 12. The installed app (the CSP and the layout worker)

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `pnpm build:app`, install the `.deb` (or run the AppImage) from `src-tauri/target/release/bundle/`, start it WITHOUT `TABLEMAX_EXPERIMENTAL` if the flag is already removed (else with `diagrams`) | The app starts | n/a |
| [ ] | Connect **Demo · Postgres 16**, open the diagram of `er400` | The layout is computed ("Laying out…" then the picture): the worker starts under the production CSP (`default-src 'self'`, no `blob:`); in the app's console there is no "Refused to create a worker" message (open it with `Ctrl+Shift+I` if the build allows, else note "console not available") | `runLayout.test.ts` (the fallback only: the worker under the CSP is what this line checks) |
| [ ] | Export PNG and SVG from the installed app | Same as in section 11 | same |
| [ ] | Restore: quit with a diagram tab open, start the app, reconnect | The tab comes back and reads again | session tests |

## 13. MongoDB

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | **Demo · MongoDB**: palette, sidebar menus, toolbar | No diagram anywhere, no disabled entry that mentions it | `capabilities` fixture, palette tests |

86 checks in the tables, plus the seed check. A schema over the cap of 2,000 tables is covered by `schema_graph_limits.rs` and `useSchemaGraph.test.ts` only (a 2,001-table schema is too heavy for a check by hand). Tick them all, then mark the second pull request ready.
