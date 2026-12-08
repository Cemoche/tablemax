# TableMax — Metrics boards étape 1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Un onglet « Metrics Board » par workspace (PostgreSQL, MySQL, MariaDB, SQLite) : des boards enregistrés par connexion, faits de widgets **Value**, **Table**, **Bar** et **Line** alimentés chacun par une requête de lecture et un rythme de rafraîchissement, placés sur une grille à la souris et au clavier ; les requêtes tournent sur une session dédiée en lecture seule, une à la fois, en pause quand le board n'est pas visible, sans jamais pouvoir écrire.

**Architecture:** Backend : `boards.rs` (types, validation, stockage dans `app.db`), `driver/readonly.rs` (préparation de session et exécution dans une transaction en lecture seule annulée, par dialecte, sur `&dyn Session` : aucun changement des traits), `SessionManager` (sessions de board marquées, `board_query` avec la garde de lecture, le safe mode, l'exclusivité et un délai de secours ; CRUD des boards). Frontend : `src/features/boards/` (graphiques SVG maison, grille de disposition, ordonnanceur pur et hook d'exécution, corps des widgets, onglet, éditeur), store `boardRuns` (état qui survit au changement d'onglet) ; nouveau type d'onglet `board`, restauré avec la session ; la capacité `boards` l'allume (dernière tâche).

**Tech Stack:** rien de nouveau : `tokio-postgres`, `mysql_async`, `rusqlite`, React 19, Zustand, `DataGrid` (Glide), CodeMirror (`SqlEditor`), SVG, Vitest. Aucune dépendance npm ni cargo ajoutée (spec, décision M9).

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-metrics-boards-design.md` (§4 objectifs, §5 non- et anti-objectifs, §6 architecture et modèle, §7 décisions M1 à M17) · epic #10.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, couleurs par les tokens, focus ring, `tip()` et `softDisabled()`, I/O asynchrones et annulables, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`, capabilities Tauri `core:default` inchangées).
- **Capacité éteinte jusqu'à la Task 13** : `Capabilities.boards` existe dès la Task 1 mais vaut `false` partout ; la Task 13 la met à `true` pour PostgreSQL, MySQL, MariaDB et SQLite. Le backend ne lit pas ce drapeau : il refuse d'après le dialecte (MongoDB → `Invalid`, « boards need a SQL connection »), si bien que les commandes marchent et sont testées avant.
- **Lecture seule, quatre barrières** (M4) : (1) `safety::classify(dialect, sql) == Read`, à l'enregistrement (`boards::validate`) **et** à chaque exécution (`board_query`) ; (2) chaque exécution passe par `readonly::run` (PostgreSQL `BEGIN READ ONLY` / requête / `ROLLBACK`, MySQL et MariaDB `START TRANSACTION READ ONLY` / requête / `ROLLBACK`, `ROLLBACK` tenté même après une erreur ou une annulation) ; (3) SQLite : session préparée avec `PRAGMA query_only = ON` ; (4) une session de board refuse `execute_batch`, et `board_query` refuse toute autre session. Le manager n'appelle jamais `Session::execute` sur une session de board hors de `readonly::{prepare, run}`.
- **Session dédiée** : jamais la connexion de navigation (`browse`). Une session par onglet board, ouverte par `board_session_open` (sur la base courante du workspace), préparée (délai serveur, `query_only`), fermée par `sql_session_close`, annulée par `sql_cancel`.
- **Délai maximal** (M7) : `readonly::WIDGET_TIMEOUT` = 30 s posé côté serveur par `prepare` (PostgreSQL `SET statement_timeout`, MySQL `SET SESSION max_execution_time` en ms, MariaDB — `server_version()` contient `MariaDB` — `SET SESSION max_statement_time` en s) ; délai de secours du manager = délai + 5 s, qui appelle l'annulation existante sans abandonner l'exécution (le `ROLLBACK` passe toujours). Un `Cancelled` qui ne vient pas d'un `sql_cancel` devient `Query` avec le message `boards::WIDGET_TIMED_OUT`. `SessionManager::with_widget_timeout(Duration)` règle les deux pour les tests.
- **Safe mode** (M5) : une requête de widget compte `StatementClass::Read` ; `board_query` non confirmé quand `needs_confirmation(workspace_safe_mode, &[Read])` n'est pas vide (`ConfirmAll`) → `ConfirmationRequired` (message `"0"`) avant tout envoi.
- **Hors historique** (M11) : aucune requête de widget dans `query_history`.
- **Plafonds et choix partagés** : `src/lib/board-limits.json` est la seule source des nombres (rythmes, tailles de grille, plafonds) ; `boards.rs` et `src/features/boards/limits.ts` testent leurs constantes contre ce fichier (comme `keymap-actions.json`). Valeurs : `refreshChoices` `[1, 2, 5, 10, 30, 60, 300, 900, 1800]` (secondes ; `null` = Off), `gridColumns` 12, `minW` 2, `minH` 2, `maxH` 12, `maxY` 1000, `maxWidgets` 50, `maxSqlBytes` 65536, `maxNameChars` 120, `maxValueColumns` 6, `maxWidgetRows` 1000, `maxBars` 100, `maxSamples` 500, `widgetTimeoutSecs` 30.
- **Rafraîchissement** (M6) : une seule requête en vol par board ; délai fixe après la fin ; le plus en retard d'abord ; pause quand l'onglet n'est pas monté, quand `document.visibilityState === "hidden"`, ou par « Pause » ; recul 5 s × 2^(n−1) plafonné à 5 min et jamais sous le rythme ; `invalid` arrête le widget ; `connectionLost` rouvre la session une fois ; `confirmationRequired` met le board en pause.
- **Couleurs** : séries par les tokens `--chart-1` … `--chart-6` (≥ 3:1 sur `--content` dans les deux thèmes), `--chart-grid`, `--chart-axis` ; textes des graphiques en `--text-2` ; aucune couleur en dur.
- **Clés de chaînes par tâche** (ajouts en parallèle sans conflit réel) : Task 5 `strings.charts`, Task 6 `strings.boardLayout`, Task 8 et Task 10 `strings.boards`, Task 9 `strings.widgets`, Task 11 `strings.widgetEditor`, Task 12 `strings.boards.edit`.
- **Tests d'intégration** : boucle sur `common::pg_urls()` et `common::mysql_urls()` (MySQL 8.4 puis MariaDB 11.4), plus un fichier SQLite temporaire ; objets de test nommés `tmx_board_<n>`, créés par une connexion ordinaire (`driver::connect`) et supprimés à la fin.

## Review Focus

1. **Aucune écriture possible depuis un widget**, même par une fonction ou un réglage de session → tests `writes_are_refused_by_the_database`, `writing_functions_are_refused`, `setting_changes_do_not_survive` (Task 3), `validate_refuses_writes_and_multi_statements` (Task 2), `board_query_refuses_writes_before_sending`, `board_session_refuses_batches` (Task 4).
2. **Jamais d'empilement de requêtes** : une seule en vol, délai fixe, pas de rattrapage, pause réelle → `never_two_in_flight`, `fixed_delay_after_finish_no_catch_up`, `hidden_window_pauses`, `drop_cancels_and_closes_the_session` (Task 7), `concurrent_board_query_is_refused` (Task 4).
3. **Safe mode `ConfirmAll`** respecté de bout en bout → `confirm_all_needs_confirmation_for_widgets` (Task 4), `confirm_all_waits_for_confirmation` (Task 7), `confirm_all_board_starts_after_confirmation` (Task 10), `edited_sql_needs_confirmation_under_confirm_all` (Task 12).
4. **Les widgets ne gênent pas le workspace** : un commit bloqué ne fige pas le board et inversement → `board_query_answers_while_browse_is_blocked` (Task 4).
5. **Délais et plafonds** → `server_timeout_stops_a_long_query`, `rows_are_capped` (Task 3), `backstop_cancels_a_runaway_query` (Task 4), `bar_categories_capped_at_100` (Task 9).
6. **Accessibilité et couleurs** → `chart_series_contrast` (Task 5), `arrow_keys_move_and_announce` (Task 6), `chart_widget_toggles_to_a_table` (Task 9).

## Ordre et parallélisme

| Vague | Tâches | Pourquoi |
|---|---|---|
| 1 | Task 1 ∥ Task 5 ∥ Task 6 | Task 1 = le contrat (Rust `boards.rs` types, `driver/mod.rs`, `lib.rs`, `types.ts`, `ipc.ts`, `workspaces.ts`, `board-limits.json`). Task 5 (`features/boards/charts/`, tokens) et Task 6 (`features/boards/layout.ts`, `BoardGrid.tsx`) ne dépendent que de types qu'elles définissent ; seul fichier commun : `strings.ts` (clés distinctes). |
| 2 | Task 2 ∥ Task 3 ∥ Task 7 ∥ Task 9 | Task 2 = `boards.rs` (validation, stockage), `store.rs`, `manager.rs`, `commands.rs`, `lib.rs` ; Task 3 = `driver/readonly.rs`, `driver/mod.rs` (une ligne `pub mod`) ; Task 7 = `scheduler.ts`, `useBoardRunner.ts`, `stores/boardRuns.ts` ; Task 9 (après 1 et 5) = `widgetData.ts`, `widgets/`. Aucun fichier commun hors `strings.ts` et `src-tauri/CLAUDE.md` (lignes différentes). |
| 3 | Task 4 (après 2 et 3) ∥ Task 8 (après 7) ∥ Task 11 (après 9) | Task 4 = `manager.rs`, `commands.rs`, `lib.rs` (après Task 2 qui touche les mêmes) ; Task 8 = `workspaces.ts`, `session.ts`, `WorkspaceView.tsx`, `palette/actions.ts`, `BoardTab.tsx`, `BoardList.tsx`, `useBoardDocument.ts` ; Task 11 = `WidgetEditor.tsx`. |
| 4 | Task 10 (après 6, 8, 9) | Assemble la grille, le runner et les corps de widgets dans `BoardTab.tsx`. |
| 5 | Task 12 (après 10 et 11) | Branche l'éditeur : ajouter, modifier, dupliquer, supprimer. |
| 6 | Task 13 (après 4 et 12) | Allume la capacité quand le backend et l'interface sont mergés. |

Avec les plans du jour qui touchent les mêmes fichiers d'enregistrement (process list #15, user management #14, structure editing #16, import-export #12) : `driver/mod.rs` `Capabilities`, `commands.rs`, `lib.rs`, `manager.rs`, `store.rs` (migration : prendre la `user_version` libre au moment du merge), `ipc.ts`, `types.ts`, `types.shape.test.ts`, `strings.ts`, `workspaces.ts`, `palette/actions.ts`, `WorkspaceView.tsx`, `README.md` — uniquement des ajouts, conflits triviaux à résoudre par `git merge origin/main`.

---

### Task 1: Contrat des boards (types, limites partagées, capacité éteinte, IPC)

**Taille :** S · **Dépend de :** —

**Files:**
- Create: `src-tauri/src/boards.rs` (types et constantes seulement), `src/lib/board-limits.json`, `src/features/boards/limits.ts` (+ `limits.test.ts`), `src/features/boards/types.ts`
- Modify: `src-tauri/src/lib.rs` (`pub mod boards;`), `src-tauri/src/driver/mod.rs` (champ `boards` de `Capabilities`, `capabilities()`, test `capabilities_per_kind`), `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`, `src/stores/workspaces.ts` (`sqlCapabilities`, `documentCapabilities`), `src/stores/workspaces.test.ts`, et les objets `Capabilities` écrits en dur dans les tests TS que `tsc` signale
- Test: `src-tauri/src/boards.rs` (tests), `src-tauri/src/driver/mod.rs` (tests), `src/lib/types.shape.test.ts`, `src/features/boards/limits.test.ts`

**Interfaces:**
- Produces (Rust, `boards.rs`, tous `#[serde(rename_all = "camelCase")]`, `Debug, Clone, Serialize, Deserialize, PartialEq`) :
  - `pub struct Board { pub id: String, pub connection_id: String, pub name: String, pub version: u32, pub locked: bool, pub widgets: Vec<Widget>, pub updated_at: i64 }` — `id` vide = nouveau board ; `updated_at` en ms, posé par le backend.
  - `pub struct Widget { pub id: String, pub title: String, pub kind: WidgetKind, pub sql: String, pub refresh_secs: Option<u32>, pub layout: WidgetLayout, #[serde(default)] pub options: WidgetOptions }`.
  - `pub enum WidgetKind { Value, Table, Bar, Line }` (wire `"value"`, `"table"`, `"bar"`, `"line"`) ; `pub struct WidgetLayout { pub x: u32, pub y: u32, pub w: u32, pub h: u32 }` ; `#[derive(Default)] pub struct WidgetOptions { pub label_column: Option<String>, pub value_columns: Vec<String>, pub x_axis: XAxis }` ; `#[derive(Default)] pub enum XAxis { #[default] Column, RefreshTime }` (wire `"column"`, `"refreshTime"`).
  - `pub struct BoardSummary { pub id: String, pub name: String, pub widget_count: u32, pub updated_at: i64 }`.
  - `#[serde(tag = "t", content = "v", rename_all = "camelCase")] pub enum BoardSaveOutcome { Saved(Board), Changed(Board) }`.
  - Constantes lues de `board-limits.json` par le test : `BOARD_VERSION: u32 = 1`, `REFRESH_CHOICES: [u32; 9]`, `GRID_COLUMNS`, `MIN_W`, `MIN_H`, `MAX_H`, `MAX_Y`, `MAX_WIDGETS`, `MAX_SQL_BYTES`, `MAX_NAME_CHARS`, `MAX_VALUE_COLUMNS`, `MAX_WIDGET_ROWS`, `WIDGET_TIMEOUT_SECS` (`MAX_BARS` et `MAX_SAMPLES` ne servent qu'à l'interface).
  - Messages : `pub const NO_SQL_BOARDS: &str = "boards need a SQL connection";`, `pub const NOT_A_READ: &str = "a widget runs one read statement (SELECT, WITH, SHOW, EXPLAIN…)";`, `pub const BOARD_SESSION_ONLY: &str = "this session only runs widget queries";`, `pub const NOT_A_BOARD_SESSION: &str = "not a board session";`, `pub const WIDGET_TIMED_OUT: &str = "the query took longer than the widget time limit";`.
- Produces (Rust, `driver/mod.rs`) : `Capabilities.boards: bool`, `false` pour tous les moteurs.
- Produces (TS) : `Board`, `Widget`, `WidgetKind`, `WidgetLayout`, `WidgetOptions`, `XAxis`, `BoardSummary`, `BoardSaveOutcome` (`{ t: "saved" | "changed"; v: Board }`) dans `types.ts` ; `Capabilities.boards: boolean` ; `ipc.ts` : `boardsList(connectionId): Promise<BoardSummary[]>`, `boardGet(boardId): Promise<Board>`, `boardSave(board: Board): Promise<BoardSaveOutcome>`, `boardDelete(boardId): Promise<void>`, `boardSessionOpen(workspaceId): Promise<string>`, `boardQuery(sessionId, sql, confirmed = false): Promise<StatementOutcome>` (commandes `boards_list`, `board_get`, `board_save`, `board_delete`, `board_session_open`, `board_query`, ajoutées côté Rust par les Tasks 2 et 4) ; `limits.ts` : les mêmes nombres en camelCase (`REFRESH_CHOICES`, `GRID_COLUMNS`, …, `MAX_BARS`, `MAX_SAMPLES`) importés du JSON ; `features/boards/types.ts` : `interface Sample { at: number; columns: string[]; row: CellValue[] }` (un relevé « Time of refresh » : l'heure de fin en ms et la première ligne du résultat, brute), partagé par les Tasks 7 et 9 qui avancent en parallèle ; `sqlCapabilities` et `documentCapabilities` : `boards: false`.

- [ ] **Step 1: Tests qui échouent.** Rust : `board_wire_shape` (un `Board` complet avec deux widgets sérialisé : clés camelCase, `kind` `"line"`, `xAxis` `"refreshTime"`, `refreshSecs` `null` pour Off ; un widget sans `options` se désérialise avec les valeurs par défaut ; `BoardSaveOutcome::Changed` → `{"t":"changed","v":{…}}`) ; `limits_match_the_shared_fixture` (`include_str!("../../src/lib/board-limits.json")`) ; `capabilities_per_kind` attend `boards: false` partout et la clé `"boards"` dans le JSON. TS : `types.shape.test.ts` épingle les formes sur le JSON Rust et `Capabilities.boards` ; `limits.test.ts` `limits_mirror_the_fixture`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib boards driver && pnpm test src/lib/types.shape.test.ts src/features/boards` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Aucune commande ni requête ici : types, constantes, champ de capacité, wrappers IPC.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS ; aucun changement visible dans l'application.
- [ ] **Step 5: Commit** — `✨ feat(boards): wire types, shared limits, IPC wrappers and the boards capability (off)`

---

### Task 2: Stockage des boards (migration, validation, CRUD, commandes)

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Modify: `src-tauri/src/boards.rs` (validation et accès à `app.db`), `src-tauri/src/store.rs` (migration `user_version` suivante : table `boards` ; `ConnectionStore::delete` supprime les boards de la connexion), `src-tauri/src/manager.rs` (+ tests), `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/CLAUDE.md` (ligne `boards.rs` dans la carte des modules)
- Create: `src-tauri/tests/boards_store.rs`

**Interfaces:**
- Consumes : types de la Task 1 ; `safety::classify` ; `ConnectionStore::with_conn`, `history::now_ms`.
- Produces (`boards.rs`) :
  - `pub fn validate(board: &Board, dialect: Dialect) -> AppResult<()>` — `Invalid` avec un message qui nomme le widget (« widget "Sales": … ») : nom vide après `trim`, plus de `MAX_NAME_CHARS` caractères ou avec un caractère de contrôle ; plus de `MAX_WIDGETS` widgets ; ids de widgets vides ou en double ; titre vide ou trop long ; requête vide, plus de `MAX_SQL_BYTES` octets, ou `classify(dialect, sql) != Read` (message `NOT_A_READ`) ; `refresh_secs` hors `REFRESH_CHOICES` ; `w` hors `MIN_W..=GRID_COLUMNS`, `h` hors `MIN_H..=MAX_H`, `x + w > GRID_COLUMNS`, `y > MAX_Y` ; deux widgets qui se chevauchent ; plus de `MAX_VALUE_COLUMNS` colonnes de valeur ou un nom de colonne de plus de 256 caractères ; `XAxis::RefreshTime` sur un autre type que `Line` ; `version` ≠ `BOARD_VERSION`.
  - `pub fn list(store: &ConnectionStore, connection_id: &str) -> AppResult<Vec<BoardSummary>>` (tri par nom sans tenir compte de la casse) ; `pub fn get(store, board_id) -> AppResult<Board>` (`NotFound`) ; `pub fn save(store, board: Board, dialect: Dialect) -> AppResult<BoardSaveOutcome>` — valide ; `id` vide → nouvel UUID ; sinon si la version enregistrée a un autre `updated_at` → `Changed(enregistrée)` sans rien écrire ; nom déjà pris par un autre board de la même connexion → `Invalid` (« a board named "…" already exists ») ; écrit avec `updated_at = now_ms()` et renvoie `Saved` ; `pub fn delete(store, board_id) -> AppResult<()>` (absent → `Ok`).
  - Table : `boards(id TEXT PRIMARY KEY, connection_id TEXT NOT NULL, name TEXT NOT NULL, json TEXT NOT NULL, updated_at INTEGER NOT NULL, UNIQUE(connection_id, name))` + index sur `connection_id`.
- Produces (`SessionManager`, par `blocking`) : `boards_list(connection_id)`, `board_get(board_id)`, `board_save(board)` (dialecte tiré du `kind` de la connexion enregistrée ; connexion inconnue → `NotFound` ; MongoDB → `Invalid` `NO_SQL_BOARDS`), `board_delete(board_id)`.
- Produces (commandes) : `boards_list(connection_id)`, `board_get(board_id)`, `board_save(board)`, `board_delete(board_id)`, enregistrées dans `generate_handler!`.

- [ ] **Step 1: Tests unitaires qui échouent** (`boards.rs`) : `validate_accepts_a_full_board` ; `validate_refuses_writes_and_multi_statements` (`UPDATE t SET a = 1`, `SELECT 1; DELETE FROM t`, `SELECT * FROM t FOR UPDATE`, `WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d`, `SET x = 1`, chacun → `Invalid` qui nomme le widget) ; `validate_accepts_reads_of_every_dialect` (`SHOW GLOBAL STATUS LIKE 'Threads%'` en MySQL, `EXPLAIN SELECT 1`, `WITH a AS (SELECT 1) SELECT * FROM a`) ; `validate_bounds` (un cas par borne de la liste ci-dessus, chevauchement inclus).
- [ ] **Step 2: Tests d'intégration qui échouent** (`tests/boards_store.rs`, store dans un dossier temporaire) : `migration_adds_boards_and_keeps_rows` (un `app.db` en `user_version` 2 avec une connexion et une entrée d'historique → ouverture → table `boards` présente, lignes gardées) ; `save_list_get_delete_roundtrip` ; `name_unique_per_connection` (même nom sur une autre connexion : accepté) ; `stale_save_returns_changed` (deux sauvegardes depuis la même version : la deuxième reçoit `Changed` avec le contenu de la première) ; `connection_delete_removes_its_boards` ; `board_save_uses_the_connection_dialect` (via `SessionManager` : une requête `SHOW …` acceptée sur une connexion MySQL enregistrée, un `INSERT` refusé sur une connexion SQLite) ; `board_save_on_mongo_is_invalid`. Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib boards && cargo test --manifest-path src-tauri/Cargo.toml --test boards_store` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Le JSON stocké est celui de `Board` (avec `id`, `connectionId`, `updatedAt` recopiés des colonnes à la lecture, qui font foi) ; migration dans une transaction comme les précédentes.
- [ ] **Step 4: Vérifier** — Run: `pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib && cargo test --manifest-path src-tauri/Cargo.toml --test boards_store --test persistence` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(boards): store boards per connection in app.db, validated by the backend`

---

### Task 3: Exécution en lecture seule dans le driver

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Create: `src-tauri/src/driver/readonly.rs`, `src-tauri/tests/board_readonly.rs`
- Modify: `src-tauri/src/driver/mod.rs` (`pub mod readonly;`), `src-tauri/CLAUDE.md` (ligne `driver/readonly.rs` dans la carte des modules)

**Interfaces:**
- Consumes : `Session::{execute, dialect, server_version}` ; `boards::{MAX_WIDGET_ROWS, WIDGET_TIMEOUT_SECS}`.
- Produces (`driver/readonly.rs`) :
  - `pub const WIDGET_TIMEOUT: Duration` (= `WIDGET_TIMEOUT_SECS` secondes).
  - `pub async fn prepare(s: &dyn Session, timeout: Duration) -> AppResult<()>` — PostgreSQL `SET statement_timeout = '<ms>ms'` ; MySQL `SET SESSION max_execution_time = <ms>` ; MariaDB (`server_version()` contient `MariaDB`) `SET SESSION max_statement_time = <s>` (secondes, fraction permise) ; SQLite `PRAGMA query_only = ON`. Texte construit depuis un entier, rien venant de l'interface.
  - `pub async fn run(s: &dyn Session, sql: &str) -> AppResult<StatementOutcome>` — PostgreSQL `BEGIN READ ONLY`, MySQL / MariaDB `START TRANSACTION READ ONLY`, puis `sql`, puis `ROLLBACK` **dans tous les cas** (succès, erreur, annulation) ; SQLite : `sql` seul ; un `ROLLBACK` qui échoue → `ConnectionLost` (la session n'est plus fiable) ; résultat tronqué à `MAX_WIDGET_ROWS` lignes (`truncated = true`) ; `rows_affected: None`. Ne classe pas `sql` (c'est le rôle du manager) : ce module est la deuxième barrière, testée seule.

- [ ] **Step 1: Tests unitaires qui échouent** : `prepare_statements_per_dialect` (session factice qui enregistre les textes : les quatre formes pour 30 s et pour 1,5 s) ; `run_wraps_in_a_read_only_transaction_and_always_rolls_back` (session factice : ordre `BEGIN READ ONLY` / requête / `ROLLBACK`, aussi quand la requête échoue ou renvoie `Cancelled`) ; `failed_rollback_is_connection_lost` ; `rows_over_the_cap_are_cut` (résultat factice de 1 500 lignes → 1 000, `truncated`).
- [ ] **Step 2: Tests d'intégration qui échouent** (`tests/board_readonly.rs`, PostgreSQL, MySQL / MariaDB, SQLite ; table `tmx_board_<n>` créée par une connexion ordinaire, session de test ouverte par `driver::connect` puis `prepare(.., WIDGET_TIMEOUT)`) : `reads_run_and_return_rows` ; `writes_are_refused_by_the_database` (`run("INSERT INTO tmx_board_<n> …")` → erreur, aucune ligne ajoutée) ; `writing_functions_are_refused` (PostgreSQL : fonction SQL qui insère, `SELECT tmx_board_f()` → erreur de transaction en lecture seule ; MySQL / MariaDB : fonction `MODIFIES SQL DATA` déclarée `DETERMINISTIC` (vérification du binlog) qui insère → erreur ; aucune ligne ajoutée) ; `setting_changes_do_not_survive` (PostgreSQL : `run("SELECT set_config('statement_timeout', '0', false)")` puis `run("SHOW statement_timeout")` → toujours la valeur de `prepare`) ; `server_timeout_is_set` (PostgreSQL `SHOW statement_timeout`, MySQL `SELECT @@SESSION.max_execution_time`, MariaDB `SELECT @@SESSION.max_statement_time`, SQLite `PRAGMA query_only` → 1) ; `server_timeout_stops_a_long_query` (`prepare` à 1 s ; PostgreSQL `SELECT pg_sleep(5)`, MySQL / MariaDB une requête longue qui n'est pas un `SLEEP()` seul — voir `tests/mysql_driver.rs` sur le `SLEEP()` interrompu — ; la requête finit en moins de 3 s) ; `rows_are_capped` (1 500 lignes générées → 1 000, `truncated`) ; `session_is_usable_after_an_error` (division par zéro puis `SELECT 1` réussit : le `ROLLBACK` est passé) ; `cancel_rolls_back_and_session_survives` (requête longue lancée dans une tâche, `canceller().cancel()`, `Cancelled`, puis `SELECT 1` réussit). Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test board_readonly` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Fonctions sur `&dyn Session` (comme `catalog.rs`, `dml.rs`) : aucun changement des traits ni des drivers.
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS, suites existantes vertes.
- [ ] **Step 5: Commit** — `✨ feat(boards): read-only widget execution with server time limits on every engine`

---

### Task 4: Sessions de board et commande `board_query`

**Taille :** M · **Dépend de :** Task 2, Task 3

**Files:**
- Modify: `src-tauri/src/manager.rs` (+ tests), `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs` (`generate_handler!`)
- Create: `src-tauri/tests/manager_boards.rs`

**Interfaces:**
- Consumes : `readonly::{prepare, run, WIDGET_TIMEOUT}` (Task 3) ; `open_sql_session` (connexion, tunnel, trousseau, trafic), `register_sql_session`, `sql_entry`, `workspace_safe_mode`, `safety::{classify, needs_confirmation}`, `BatchCtl` / `EndBatch` / `request_cancel` ; constantes de message de la Task 1.
- Produces (`SessionManager`) :
  - `SqlSession` gagne `board: bool` ; `pub fn with_widget_timeout(self, d: Duration) -> Self` (tests ; défaut `WIDGET_TIMEOUT`).
  - `pub async fn open_board_session(&self, workspace_id: &str) -> AppResult<String>` — connexion comme `open_sql_session` (base courante du workspace), `readonly::prepare(session, timeout)` (échec → session fermée, erreur rendue), enregistrée avec `board: true` ; MongoDB → `Invalid` `NO_SQL_BOARDS`.
  - `pub async fn board_query(&self, session_id: &str, sql: &str, confirmed: bool) -> AppResult<StatementOutcome>` — ordre : session inconnue → `NotFound` ; pas une session de board → `Invalid` `NOT_A_BOARD_SESSION` ; `classify(dialect, sql) != Read` → `Invalid` `NOT_A_READ` (rien n'est envoyé) ; si `!confirmed` et `needs_confirmation(workspace_safe_mode, &[Read])` non vide → `ConfirmationRequired` `"0"` ; exclusivité par un `BatchCtl` (déjà occupé → `Invalid` « a query is already running ») ; attente des boucles d'annulation restantes ; `readonly::run` avec le délai de secours (timeout + 5 s → `request_cancel`, puis on attend la fin de `run`) ; `Cancelled` sans `sql_cancel` demandé → `Query` `WIDGET_TIMED_OUT` ; aucune entrée d'historique.
  - `execute_batch` sur une session de board → `Invalid` `BOARD_SESSION_ONLY` avant tout.
- Produces (commandes) : `board_session_open(workspace_id)`, `board_query(session_id, sql, confirmed)` ; enregistrées dans `generate_handler!`. Fermeture et annulation : `sql_session_close`, `sql_cancel` existantes.

- [ ] **Step 1: Tests unitaires qui échouent** (`manager.rs`, fixture SQLite) : `board_query_refuses_writes_before_sending` (`INSERT` → `Invalid`, table inchangée) ; `board_query_refuses_multi_statements` ; `board_session_refuses_batches` ; `query_session_refuses_board_query` ; `confirm_all_needs_confirmation_for_widgets` (`SafeMode::ConfirmAll` : non confirmé → `ConfirmationRequired` `"0"`, confirmé → lignes) ; `confirm_writes_runs_widgets_without_asking` (`EnvTag::Prod`, mode par défaut) ; `widget_queries_stay_out_of_history` ; `concurrent_board_query_is_refused` (une CTE récursive infinie en cours → deuxième appel `Invalid`) ; `cancel_stops_a_widget_query` (`cancel(session_id)` → `Cancelled`, puis `SELECT 1` réussit) ; `backstop_cancels_a_runaway_query` (`with_widget_timeout(200 ms)`, CTE infinie sur SQLite → `Query` `WIDGET_TIMED_OUT` en moins de 2 s, session réutilisable).
- [ ] **Step 2: Tests d'intégration qui échouent** (`tests/manager_boards.rs`, PostgreSQL et MySQL / MariaDB, connexion enregistrée puis `open_workspace`) : `board_session_is_prepared` (`board_query` de `SHOW statement_timeout` / `SELECT @@SESSION.max_execution_time` / `max_statement_time` → la valeur du délai) ; `writing_function_fails_through_board_query` (la fonction de la Task 3 → erreur, table inchangée) ; `board_query_answers_while_browse_is_blocked` (une session SQL tient un verrou de ligne, `changes_apply` attend dans une tâche ; `board_query` d'un `SELECT count(*)` sur une autre table répond en moins de 2 s ; puis la transaction est annulée et le commit aboutit) ; `timeout_is_reported_as_a_query_error` (`with_widget_timeout(1 s)`, requête longue → `Query` `WIDGET_TIMED_OUT` en moins de 3 s ; `SELECT 1` ensuite réussit) ; `board_sessions_close_with_the_workspace` (après `close_workspace`, `board_query` → `NotFound`). Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test manager_boards` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Comme `execute_batch` pour la garde et l'exclusivité ; le délai de secours ne lâche jamais le futur de `run` (pas de `select!` qui l'abandonne).
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(boards): dedicated read-only board sessions and the board_query command`

---

### Task 5: Graphiques SVG (échelles, barres, courbes, tableau de repli, tokens)

**Taille :** M · **Dépend de :** —

**Files:**
- Create: `src/features/boards/charts/types.ts`, `src/features/boards/charts/scale.ts`, `src/features/boards/charts/BarChart.tsx`, `src/features/boards/charts/LineChart.tsx`, `src/features/boards/charts/ChartTable.tsx` (+ `scale.test.ts`, `BarChart.test.tsx`, `LineChart.test.tsx`, `ChartTable.test.tsx`)
- Modify: `src/styles/tokens.css` (`--chart-1` … `--chart-6`, `--chart-grid`, `--chart-axis`, clair et les deux blocs sombres), `src/index.css` (`--color-chart-*` dans `@theme inline`), `src/styles/tokens.test.ts`, `src/lib/strings.ts` (`strings.charts`)

**Interfaces:**
- Produces (`charts/types.ts`) : `type XKind = "category" | "number" | "time"` ; `interface ChartPoint { x: string | number; y: number | null }` (`x` : libellé pour `category`, nombre pour `number`, ms depuis l'époque pour `time`) ; `interface ChartSeries { name: string; points: ChartPoint[] }` ; `interface ChartData { xKind: XKind; xLabel: string; series: ChartSeries[] }` (six séries au plus, garanti par l'appelant).
- Produces (`scale.ts`, fonctions pures) : `linearScale(domain: [number, number], range: [number, number], opts?: { includeZero?: boolean })` → `{ map(v), ticks: number[] }` (pas 1-2-5, domaine d'une seule valeur élargi) ; `timeScale(domain, range)` → `{ map(ms), ticks: { at: number; label: string }[] }` (pas de la seconde au mois ; libellés sans décalage de fuseau pour une date naïve, voir la spec §9) ; `bandScale(labels: string[], range)` → `{ map(label), bandwidth }` ; `formatTick(v: number): string`.
- Produces (composants) : `BarChart({ data, width, height, title })` et `LineChart({ data, width, height, title })` : `<svg role="img" aria-label=…>` (« Bar chart, 12 categories, 2 series » par `strings.charts`), séries par classes `fill-chart-<n>` / `stroke-chart-<n>`, axes et quadrillage `stroke-chart-axis` / `stroke-chart-grid`, textes `fill-text-2` ; barres groupées avec zéro sur l'axe ; courbes avec marqueurs différents par série (cercle, carré, triangle, losange, croix, plus) dessinés jusqu'à 100 points, tiret différent au-delà de la troisième série, trou sur `y: null` ; légende en texte (`<ul>` sous le SVG, nom de série + échantillon) ; aucune animation. `ChartTable({ data, caption })` : `<table>` avec `<caption>`, une colonne X puis une colonne par série, toutes les valeurs.

- [ ] **Step 1: Tests qui échouent.** `scale.test.ts` : `nice_ticks_cover_the_domain`, `zero_is_included_for_bars`, `single_value_domain_is_widened`, `time_ticks_pick_a_readable_step` (60 s, 2 h, 10 jours), `naive_times_are_not_shifted`. `BarChart.test.tsx` : `draws_one_bar_per_category_and_series`, `negative_values_go_below_the_axis`, `has_an_image_role_and_summary`, `legend_names_each_series`. `LineChart.test.tsx` : `draws_a_path_per_series_with_distinct_markers`, `null_values_break_the_line`, `time_axis_labels`. `ChartTable.test.tsx` : `table_has_headers_and_every_point`. `tokens.test.ts` : `chart_series_contrast` (chaque `--chart-n` ≥ 3:1 sur `--content`, clair et sombre ; `--chart-axis` ≥ 3:1 sur `--content`) ; les tests existants (`every_token_defined_in_both_themes`, blocs sombres identiques) restent verts.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/boards/charts src/styles` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Taille du SVG donnée par le parent (le widget mesure son cadre) ; aucune couleur en dur ; `textColor.test.ts`, `focusRing.test.ts` restent verts (les graphiques n'ont pas de contrôle focalisable).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(boards): in-house SVG bar and line charts with chart colour tokens`

---

### Task 6: Grille de disposition (moteur pur, souris, clavier, annonces)

**Taille :** M · **Dépend de :** —

**Files:**
- Create: `src/features/boards/layout.ts`, `src/features/boards/BoardGrid.tsx` (+ `layout.test.ts`, `BoardGrid.test.tsx`)
- Modify: `src/lib/strings.ts` (`strings.boardLayout`)

**Interfaces:**
- Produces (`layout.ts`, fonctions pures, sans dépendre des types de la Task 1) : `interface Rect { id: string; x: number; y: number; w: number; h: number }` ; constantes locales `COLUMNS = 12`, `MIN_W = 2`, `MIN_H = 2`, `MAX_H = 12` (la Task 10 vérifie qu'elles égalent `limits.ts`) ; `collides(a, b)` ; `clamp(r)` (dans la grille, tailles bornées) ; `place(rects: Rect[], id: string, target: Omit<Rect, "id">): Rect[]` (pose `id` à `target` borné, pousse vers le bas les widgets touchés, en cascade, puis `compact`) ; `compact(rects)` (remonte chaque widget tant qu'il ne touche rien, ordre `y` puis `x`) ; `firstFree(rects, w, h): { x: number; y: number }` ; `cellFromPoint(px: number, py: number, width: number, rowPx: number): { x: number; y: number }`.
- Produces (`BoardGrid.tsx`) : `BoardGrid({ items: Rect[], locked: boolean, rowPx?: number, titleOf: (id) => string, renderItem: (id) => ReactNode, onChange: (items: Rect[]) => void })` — positionnement absolu en douze colonnes fluides, lignes de `rowPx` (80) ; chaque widget porte un en-tête de glissement (`data-drag-handle`, rendu par la Task 10 dans `renderItem` ; la grille écoute les `pointerdown` qui en partent) et un coin de redimensionnement ; pendant un geste, l'emplacement visé est dessiné (`bg-accent/30`) ; au relâchement, `onChange(place(...))` une fois ; boutons « Move <titre> » et « Resize <titre> » (`strings.boardLayout`) avec focus ring : flèches = une case (déplacement ou taille), `onChange` à chaque pas ; une région `aria-live="polite"` annonce « <titre>: column c, row r » / « <titre>: w columns by h rows » ; `locked` : ni poignées ni gestes.

- [ ] **Step 1: Tests qui échouent.** `layout.test.ts` : `move_pushes_overlapping_items_down`, `compact_moves_items_up_without_overlap`, `clamps_to_the_grid`, `first_free_spot`, `no_overlap_after_any_move` (boucle sur toutes les positions d'un widget dans une disposition de cinq widgets). `BoardGrid.test.tsx` : `arrow_keys_move_and_announce`, `arrow_keys_resize_and_announce`, `locked_hides_handles`, `pointer_drag_snaps_to_cells` (événements pointeur, `getBoundingClientRect` simulé : un seul `onChange`, à la case attendue), `pointer_resize_snaps_to_cells`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/boards/layout.test.ts src/features/boards/BoardGrid.test.tsx` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Les flèches n'agissent que sur les boutons focalisés (comme `ResizeEdge`) : pas d'action du registre des raccourcis (spec M10) ; `focusRing.test.ts` vert.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(boards): twelve-column layout grid with drag, resize and keyboard moves`

---

### Task 7: Ordonnanceur et exécution des widgets (store `boardRuns`, hook `useBoardRunner`)

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Create: `src/features/boards/scheduler.ts`, `src/features/boards/useBoardRunner.ts`, `src/stores/boardRuns.ts` (+ `scheduler.test.ts`, `useBoardRunner.test.ts`, `boardRuns.test.ts`)

**Interfaces:**
- Consumes : `boardSessionOpen`, `boardQuery`, `sqlCancel`, `sqlSessionClose`, `Sample` (Task 1, IPC simulé dans les tests) ; `toAppError` ; `REFRESH_CHOICES`, `MAX_SAMPLES` (`limits.ts`).
- Produces (`scheduler.ts`, pur, horloge injectée) : `interface Job { id: string; intervalMs: number | null }` ; `class Scheduler` : `setJobs(jobs, now)` (nouveau job dû tout de suite ; job retiré oublié ; intervalle changé → replanifié) ; `next(now): string | null` (rien si en pause ou si un job est en vol ; sinon le plus en retard des jobs dus) ; `started(id)` ; `finished(id, result: "ok" | "retry" | "stop", now)` (`ok` → `now + intervalle`, `Off` → plus planifié ; `retry` → `now + max(intervalle, min(5 000 × 2^(n−1), 300 000))` ; `stop` → plus jamais jusqu'à `setJobs` avec une autre requête ou `requestNow`) ; `requestNow(id?)` (un ou tous, une seule fois même répété) ; `pause()` / `resume(now)` ; `msUntilNext(now): number | null`.
- Produces (`stores/boardRuns.ts`) : par onglet : `{ sessionId: string | null, sessionDatabase: string | null, paused: boolean, blocked: "confirm" | "connectionLost" | null, confirmedSql: string[], widgets: Record<string, WidgetRun> }` avec `WidgetRun = { status: "idle" | "running" | "ok" | "error" | "stopped" | "needsConfirm"; outcome: StatementOutcome | null; error: AppError | null; updatedAt: number | null; failures: number; samples: Sample[] }` ; actions de mise à jour ; `drop(tabId)` : `sqlCancel` puis `sqlSessionClose` de la session (erreurs ignorées), état supprimé.
- Produces (`useBoardRunner(workspace: Workspace, tabId: string, board: Board | null, mode: SafeMode): BoardRunner`) : `{ runs, paused, blocked, pendingConfirm: string[], refreshAll(), refresh(widgetId), setPaused(p), confirm(sqls: string[]), retryConnection(), runAdHoc(sql: string, confirmed: boolean): Promise<StatementOutcome> }` — ouvre la session au premier besoin (`boardSessionOpen`), la rouvre si la base du workspace a changé ; boucle : `next` → `boardQuery(sessionId, widget.sql, confirmed)` → résultat rangé ; ligne 1 ajoutée à `samples` (au plus `MAX_SAMPLES`) pour un widget `line` en `refreshTime` ; erreurs : `invalid` → `stop` ; `query` → `retry` ; `connectionLost` → session rouverte une fois puis le widget relancé, sinon `blocked = "connectionLost"` et pause ; `confirmationRequired` → `blocked = "confirm"` et pause ; `cancelled` → rien. Pause sur `visibilitychange` caché et au démontage (sans fermer la session) ; reprise au montage. `mode === "confirmAll"` : un widget dont la requête n'est pas dans `confirmedSql` reste `needsConfirm` (non lancé) et figure dans `pendingConfirm`. `runAdHoc` passe en tête de file (aperçu de l'éditeur), sans toucher aux runs des widgets.

- [ ] **Step 1: Tests qui échouent.** `scheduler.test.ts` : `never_two_in_flight`, `fixed_delay_after_finish_no_catch_up` (une requête de 10 s sur un rythme de 1 s : un tour toutes les 11 s, pas de rafale), `most_overdue_first`, `manual_refresh_runs_once_even_when_clicked_twice`, `backoff_grows_and_resets`, `stop_outcome_never_reschedules`, `off_widgets_run_once_then_only_on_demand`, `pause_and_resume_run_overdue_once`. `useBoardRunner.test.ts` (faux minuteurs, IPC simulé) : `opens_one_session_and_runs_each_widget`, `hidden_window_pauses`, `unmount_pauses_without_closing`, `connection_lost_reopens_once`, `invalid_sql_stops_that_widget_only`, `confirm_all_waits_for_confirmation`, `confirmation_required_pauses_the_board`, `refresh_time_samples_append_and_cap`, `database_switch_reopens_the_session`, `ad_hoc_run_goes_first`. `boardRuns.test.ts` : `drop_cancels_and_closes_the_session`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/boards/scheduler.test.ts src/features/boards/useBoardRunner.test.ts src/stores/boardRuns.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Un seul minuteur par board (`msUntilNext`), jamais un `setInterval` par widget ; les promesses écrivent dans le store, pas dans l'état du composant (elles finissent parfois après le démontage).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(boards): widget scheduler that never overlaps, pauses when hidden and backs off`

---

### Task 8: Onglet « Metrics Board » (type d'onglet, restauration, palette, liste des boards)

**Taille :** M · **Dépend de :** Task 7

**Files:**
- Create: `src/features/boards/BoardTab.tsx`, `src/features/boards/BoardList.tsx`, `src/features/boards/useBoardDocument.ts` (+ `BoardTab.test.tsx`, `BoardList.test.tsx`, `useBoardDocument.test.ts`)
- Modify: `src/stores/workspaces.ts` (+ `workspaces.test.ts`), `src/stores/session.ts` (+ `session.test.ts`), `src/features/workspace/WorkspaceView.tsx` (`TabContent`), `src/features/palette/actions.ts` (+ `actions.test.ts`), `src/lib/strings.ts` (`strings.boards`, `strings.workspace.tabKind.board`, `strings.palette.action.metricsBoard`)

**Interfaces:**
- Consumes : `boardsList`, `boardGet`, `boardSave`, `boardDelete` (Task 1, simulés) ; `useBoardRuns.drop` (Task 7) ; `ConfirmDialog`, `capabilitiesOf`.
- Produces :
  - `Tab` : `| { id: string; kind: "board"; title: string; boardId: string | null }` ; `openBoardTab(wsId)` (active l'onglet board existant, sinon le crée, épinglé, titre `strings.boards.tabTitle` jusqu'au chargement) ; `setBoardTabBoard(wsId, tabId, boardId: string | null, title: string)` ; `closeTab` d'un onglet board appelle `useBoardRuns.getState().drop(tabId)`, `closeWorkspace` aussi pour l'onglet board du workspace (le backend ferme de toute façon ses sessions).
  - Session restaurable : `{ kind: "board", boardId: string | null }` enregistré et relu (`KNOWN_TAB_KINDS` += `"board"`).
  - Palette : action `boards.open` (« Metrics Board »), visible quand le workspace actif est connecté et `capabilitiesOf(ws).boards`, qui appelle `openBoardTab`. Pas de raccourci (spec M16).
  - `useBoardDocument(connectionId, boardId)` → `{ board, loading, error, notice, update(fn: (b: Board) => Board), reload() }` : charge par `boardGet` ; `update` applique la modification tout de suite et enregistre par `boardSave`, une sauvegarde à la fois, la plus récente gagne ; `changed` → board remplacé par la version reçue et `notice` « This board was changed in another tab; it was reloaded. » ; erreur de sauvegarde → `error` en `role="alert"` et l'état local revient à la dernière version enregistrée.
  - `BoardList({ connectionId, selectedId, onSelect })` : `role="listbox"` (flèches, Entrée), boards de `boardsList` ; boutons « New Board » (nom unique « Board n »), « Rename » (champ en place, nom vide ou en double refusé avec un message), « Duplicate » (« <nom> copy », widgets copiés avec de nouveaux ids), « Delete » (`ConfirmDialog`, puis le board suivant est affiché).
  - `BoardTab({ workspace, tab })` : `BoardList` à gauche ; à droite le nom du board et, à cette tâche, l'état vide (« This board has no widgets yet. ») ou le nombre de widgets ; board absent (`notFound`) → premier de la liste, ou état vide « No boards yet » avec « New Board » ; le choix met à jour `boardId` et le titre de l'onglet.
  - `TabContent` rend `BoardTab` pour `kind === "board"`.

- [ ] **Step 1: Tests qui échouent** : `workspaces.test.ts` `board_tab_is_a_singleton`, `closing_the_board_tab_drops_its_runs` ; `session.test.ts` `board_tab_round_trips`, `malformed_board_tab_is_rejected` ; `actions.test.ts` `metrics_board_action_needs_the_capability` (capacités simulées avec `boards: true` / MongoDB / déconnecté) ; `useBoardDocument.test.ts` `saves_are_serialized_latest_wins`, `changed_outcome_reloads_with_notice`, `failed_save_reverts_and_alerts` ; `BoardList.test.tsx` `lists_boards_by_name`, `new_board_gets_a_unique_name`, `rename_validates_and_saves`, `duplicate_copies_widgets_with_new_ids`, `delete_asks_then_removes` ; `BoardTab.test.tsx` `opens_the_most_recent_board`, `missing_board_falls_back_to_the_first`, `selecting_a_board_renames_the_tab`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/boards src/stores src/features/palette` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Contrôles avec focus ring, `softDisabled` pour un bouton éteint avec infobulle ; aucune couleur hors tokens.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS (`readmeShortcuts.test.ts`, `keymap.test.ts` inchangés : aucune action du registre ajoutée).
- [ ] **Step 5: Commit** — `✨ feat(boards): Metrics Board tab with the connection's board list, restored with the session`

---

### Task 9: Corps des widgets (valeur, tableau, graphiques, données)

**Taille :** M · **Dépend de :** Task 1, Task 5

**Files:**
- Create: `src/features/boards/widgetData.ts`, `src/features/boards/widgets/WidgetBody.tsx`, `src/features/boards/widgets/ValueWidget.tsx`, `src/features/boards/widgets/TableWidget.tsx`, `src/features/boards/widgets/ChartWidget.tsx` (+ `widgetData.test.ts`, `WidgetBody.test.tsx`)
- Modify: `src/lib/strings.ts` (`strings.widgets`)

**Interfaces:**
- Consumes : `ResultSet`, `CellValue`, `StatementOutcome`, `Widget`, `WidgetOptions`, `Sample` (Task 1) ; `BarChart`, `LineChart`, `ChartTable`, `ChartData` (Task 5) ; `DataGrid` en lecture seule ; `MAX_BARS`, `MAX_VALUE_COLUMNS` (`limits.ts`).
- Produces (`widgetData.ts`, pur) :
  - `numericValue(v: CellValue): number | null` (`int`, `float`, `bigInt`, `decimal`, et un `text` qui s'écrit entièrement comme un nombre fini ; le reste → `null`) ;
  - `resolveColumns(result: ResultSet, options: WidgetOptions, kind: WidgetKind): { label: number | null; values: number[]; missing: string[] }` (défauts : étiquette = première colonne non numérique à la première ligne, sinon la première ; valeurs = colonnes numériques restantes, `MAX_VALUE_COLUMNS` au plus ; colonnes nommées introuvables dans `missing`) ;
  - `valueOf(result, options): { text: string; detail: string | null } | null` (décimaux et grands entiers groupés par milliers sur leurs chiffres, jamais convertis en `Number`) ;
  - `toChartData(widget: Widget, outcome: StatementOutcome | null, samples: Sample[]): { data: ChartData | null; notes: string[] }` — `bar` : catégories en texte, `MAX_BARS` au plus (note au-delà) ; `line` + `column` : `xKind` d'après la colonne (`temporal` → `time`, numérique → `number`, sinon `category`) ; `line` + `refreshTime` : une série par colonne de valeur tirée des `samples` (`x` = `at`), trou quand deux échantillons sont espacés de plus de 2,5 rythmes.
- Produces (composants) : `WidgetBody({ widget, outcome, samples })` : choisit `ValueWidget` (grand nombre, ligne de détail), `TableWidget` (`DataGrid` lecture seule, `sortable={false}`), `ChartWidget` (`BarChart` / `LineChart` à la taille du cadre, mesurée par `ResizeObserver` ; bouton « Show data » / « Show chart » qui bascule sur `ChartTable`) ; « No rows » ; note « Showing the first 1,000 rows » si `truncated` ; notes de colonnes introuvables et de valeurs ignorées.

- [ ] **Step 1: Tests qui échouent.** `widgetData.test.ts` : `numeric_values_from_every_cell_kind`, `default_columns_label_then_numbers`, `named_columns_missing_are_reported`, `bar_categories_capped_at_100`, `line_x_kind_from_column_type`, `refresh_time_series_from_samples`, `long_pause_breaks_the_sampled_line`, `value_uses_the_value_column_and_detail`, `decimal_text_keeps_exact_digits_for_value`. `WidgetBody.test.tsx` : `value_widget_shows_number_and_detail`, `table_widget_uses_the_grid`, `chart_widget_toggles_to_a_table`, `empty_result_says_no_rows`, `truncated_result_shows_a_note`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/boards/widgetData.test.ts src/features/boards/widgets` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(boards): value, table, bar and line widget bodies with a data table fallback`

---

### Task 10: Board assemblé (cadres, états, rafraîchissement, verrou, démarrage en `ConfirmAll`)

**Taille :** M · **Dépend de :** Task 6, Task 8, Task 9

**Files:**
- Create: `src/features/boards/WidgetFrame.tsx` (+ `WidgetFrame.test.tsx`)
- Modify: `src/features/boards/BoardTab.tsx` (+ `BoardTab.test.tsx`), `src/features/boards/layout.ts` (ses constantes locales remplacées par celles de `limits.ts`) (+ `layout.test.ts`), `src/lib/strings.ts` (`strings.boards`)

**Interfaces:**
- Consumes : `BoardGrid`, `place`, `Rect` (Task 6) ; `useBoardRunner`, `BoardRunner` (Task 7) ; `useBoardDocument`, `BoardTab` (Task 8) ; `WidgetBody` (Task 9) ; `useLiveEnv`, `ConfirmRunDialog`, `MenuButton`, `tip`, `softDisabled`.
- Produces :
  - Barre du board : « Refresh All », « Pause » / « Resume », « Lock » / « Unlock » (enregistré par `update`), état « Paused » ; bandeau « Connection lost » avec « Retry » (`retryConnection`) quand `blocked === "connectionLost"`.
  - `ConfirmAll` : bandeau « This connection confirms every query. » + « Start » → `ConfirmRunDialog` (nom de la connexion, tag, mode, `statements` = `pendingConfirm`, toutes signalées) → `confirm(statements)` ; « Cancel » laisse le board en pause.
  - `WidgetFrame({ widget, run, onRefresh, dragHandleProps })` : en-tête (titre tronqué avec `tipIfCut`, `data-drag-handle`, indicateur « Refreshing… » discret, menu « Widget actions » avec « Refresh » — les autres entrées viennent à la Task 12), corps `WidgetBody`, pied « Updated 12 s ago » (durée en infobulle) ; erreur : message en `role="alert"` avec « Retry », dernières données gardées et marquées « Stale » ; `stopped` : message et « Edit the query to run it again » ; `needsConfirm` : « Waiting for confirmation ».
  - Disposition : `BoardGrid` sur `board.widgets` ; `onChange` → `update` (layouts remplacés) ; `locked` du board → grille verrouillée.

- [ ] **Step 1: Tests qui échouent** : `WidgetFrame.test.tsx` `shows_title_body_and_update_time`, `error_keeps_last_data_and_offers_retry`, `stopped_widget_explains_why`, `needs_confirmation_state`. `BoardTab.test.tsx` (IPC simulé, faux minuteurs) : `widgets_render_with_their_data`, `refresh_all_runs_every_widget_once`, `pause_stops_auto_refresh`, `lock_hides_handles_and_is_saved`, `confirm_all_board_starts_after_confirmation` (aucun `boardQuery` avant « Start » et la confirmation, puis `confirmed: true`), `connection_lost_banner_retries`, `layout_change_is_saved`. `layout.test.ts` `layout_constants_come_from_the_limits`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/boards` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS (`focusRing.test.ts`, `textColor.test.ts`, `accentText.test.ts` inclus).
- [ ] **Step 5: Commit** — `✨ feat(boards): live board with widget frames, refresh controls, lock and confirm-all start`

---

### Task 11: Éditeur de widget (dialogue)

**Taille :** M · **Dépend de :** Task 9

**Files:**
- Create: `src/features/boards/WidgetEditor.tsx` (+ `WidgetEditor.test.tsx`)
- Modify: `src/lib/strings.ts` (`strings.widgetEditor`)

**Interfaces:**
- Consumes : `Widget`, `StatementOutcome` (Task 1) ; `WidgetBody`, `resolveColumns` (Task 9) ; `SqlEditor` et la source de complétion du catalogue (comme `QueryTab`) ; `ConfirmRunDialog` ; `REFRESH_CHOICES`, `MAX_VALUE_COLUMNS` ; `useRestoreFocus`, `toAppError`.
- Produces : `WidgetEditor({ workspace, initial: Widget, title: string, confirmEach: boolean, run: (sql: string, confirmed: boolean) => Promise<StatementOutcome>, onSave: (w: Widget) => void, onCancel: () => void })` — dialogue `role="dialog"`, `aria-modal="true"`, `Escape` et « Cancel » ferment ; champs : « Title », « Type » (groupe radio Value / Table / Bar / Line), « Query » (`SqlEditor` avec complétion ; `Mod+Enter` lance l'aperçu), « Refresh » (Off, 1 s … 30 min, depuis `REFRESH_CHOICES`) ; après un aperçu réussi : « Label column » (liste des colonnes, « Automatic »), « Value columns » (cases, `MAX_VALUE_COLUMNS` au plus, « Automatic » si aucune), et pour Line « X axis » (« Column » / « Time of refresh ») ; « Run » → `run(sql, …)` (avec `confirmEach`, `ConfirmRunDialog` d'abord) → `WidgetBody` en aperçu, ou l'erreur en `role="alert"` (le message `NOT_A_READ` du backend pour une écriture) ; « Save » éteint (`softDisabled`, infobulle) sans titre ou sans requête ; `onSave` reçoit le widget avec ses options (les colonnes choisies par nom).

- [ ] **Step 1: Tests qui échouent** : `edits_fields_and_saves_a_widget`, `run_previews_with_the_widget_body`, `columns_pickers_follow_the_preview`, `x_axis_only_for_line`, `write_statement_error_is_shown`, `save_off_without_title_or_sql`, `escape_cancels`, `confirm_all_asks_before_preview`, `mod_enter_runs_the_preview`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/boards/WidgetEditor.test.tsx` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Le dialogue occupe `max-w-[90vw]`, `h-[80vh]` ; l'éditeur SQL garde ses propres raccourcis (`editor` scope) ; le dialogue modal coupe ceux des onglets (`isModalOpen`).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(boards): widget editor with query preview and column choices`

---

### Task 12: Ajouter, modifier, dupliquer et supprimer des widgets

**Taille :** M · **Dépend de :** Task 10, Task 11

**Files:**
- Create: `src/features/boards/boardEdits.ts` (+ `boardEdits.test.ts`)
- Modify: `src/features/boards/BoardTab.tsx` (+ `BoardTab.test.tsx`), `src/features/boards/WidgetFrame.tsx` (+ `WidgetFrame.test.tsx`), `src/lib/strings.ts` (`strings.boards.edit`)

**Interfaces:**
- Consumes : `WidgetEditor` (Task 11) ; `firstFree`, `compact` (Task 6) ; `useBoardDocument.update` (Task 8) ; `BoardRunner.runAdHoc`, `confirm` (Task 7) ; `ConfirmDialog`, `MenuButton` ; `MAX_WIDGETS`.
- Produces :
  - `boardEdits.ts` (pur) : `newWidget(board, kind): Widget` (UUID, titre « Widget n » unique, taille par défaut Value 3 × 2 et Table / Bar / Line 6 × 4, place `firstFree`, `refreshSecs: null`, options par défaut) ; `addWidget(board, w)`, `replaceWidget(board, w)` (la place reste, la taille aussi), `duplicateWidget(board, id)` (« <titre> copy », placé juste dessous puis `place`), `removeWidget(board, id)` (puis `compact`).
  - « Add Widget » dans la barre du board et dans l'état vide : `WidgetEditor` sur un brouillon, ajouté seulement à « Save » ; éteint (`softDisabled`, infobulle « A board holds at most 50 widgets ») à `MAX_WIDGETS`.
  - Menu du widget : « Edit » (`WidgetEditor` avec le widget), « Duplicate », « Delete » (`ConfirmDialog` « Delete widget "<titre>"? »), « Refresh ».
  - L'aperçu de l'éditeur passe par `runAdHoc` ; `confirmEach` = mode effectif `confirmAll` ; une requête modifiée sous `ConfirmAll` n'est pas confirmée d'office : le widget passe `needsConfirm` et le bandeau « Start » la redemande.

- [ ] **Step 1: Tests qui échouent** : `boardEdits.test.ts` `new_widget_takes_the_first_free_spot`, `default_sizes_per_kind`, `duplicate_goes_below_without_overlap`, `remove_compacts`. `BoardTab.test.tsx` `add_widget_places_it_in_the_first_free_spot`, `edit_widget_saves_and_reruns_it`, `duplicate_widget_copies_below`, `delete_widget_asks_first`, `add_off_at_the_widget_limit`, `edited_sql_needs_confirmation_under_confirm_all`, `cancelled_editor_adds_nothing`. `WidgetFrame.test.tsx` `menu_offers_edit_duplicate_delete_refresh`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/boards` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(boards): add, edit, duplicate and delete widgets`

---

### Task 13: Activation, documentation, vérification manuelle

**Taille :** S · **Dépend de :** Task 4, Task 12

**Files:**
- Modify: `src-tauri/src/driver/mod.rs` (`boards: true` pour PostgreSQL, MySQL, MariaDB, SQLite ; test), `src/stores/workspaces.ts` (`sqlCapabilities` : `boards: true`) (+ `workspaces.test.ts`), `src/lib/types.shape.test.ts` (valeur de l'exemple), `README.md` (section « Metrics boards » : ouverture par la palette, boards par connexion, types de widgets, rythmes et pause, lecture seule et sa limite (fonctions à effet de bord qui n'écrivent pas), délai de 30 s, plafonds, safe mode `ConfirmAll`, disposition au clavier), `src/CLAUDE.md` (dossier `boards` dans la liste des features)
- Create: `docs/notes/metrics-boards-01-manual-check.md`, `docs/notes/metrics-boards-01-followups.md`

**Interfaces:**
- Consumes : tout ce qui précède.
- Produces : les metrics boards visibles pour l'utilisateur sur PostgreSQL, MySQL, MariaDB et SQLite.

- [ ] **Step 1: Tests qui échouent** : `capabilities_per_kind` (Rust) attend `boards` vrai pour PostgreSQL, MySQL, MariaDB, SQLite et faux pour MongoDB ; `workspaces.test.ts` « capability mirrors » idem pour `sqlCapabilities` / `documentCapabilities`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib driver && pnpm test src/stores` → Expected: FAIL.
- [ ] **Step 3: Implémenter**, puis écrire `metrics-boards-01-manual-check.md` (pour un humain, avec `pnpm demo:db` ou la pile de test) : PostgreSQL et MySQL en direct et par SSH, SQLite ; palette « Metrics Board » (absente sur MongoDB) ; créer un board, un widget de chaque type (Value `SELECT count(*) …`, Table des dix dernières lignes, Bar groupé par une colonne, Line `refreshTime` sur `SHOW GLOBAL STATUS LIKE 'Threads_connected'` à 2 s et Line `column` sur un `GROUP BY` de dates) ; glisser, redimensionner, puis les mêmes gestes au clavier avec un lecteur d'écran (Orca) qui annonce les positions ; « Show data » ; changer d'onglet puis revenir (pas de requête pendant l'absence, trou dans la courbe) ; fenêtre réduite ; une requête `UPDATE` refusée à l'enregistrement ; une fonction qui écrit refusée à l'exécution ; un `SELECT pg_sleep(40)` arrêté à 30 s ; une connexion `prod` en `ConfirmAll` : board en pause, « Start », confirmation ; un commit de grille bloqué par un verrou pendant que le board tourne ; thèmes clair et sombre ; redémarrage : l'onglet et le board reviennent ; suppression de la connexion : ses boards partent. `metrics-boards-01-followups.md` : ce qui reste (étapes 2 à 4 de la spec, réponses aux questions ouvertes).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust && bash scripts/check-no-secrets.sh` → Expected: PASS ; la PR liste la vérification manuelle « pour un humain ».
- [ ] **Step 5: Commit** — `✨ feat(boards): turn metrics boards on for PostgreSQL, MySQL, MariaDB and SQLite`
