# TableMax — Édition de structure étape 1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Éditer la structure d'une table depuis les vues Structure et Index comme on édite les données : colonnes (ajouter, renommer, type, nullabilité, défaut, commentaire, supprimer), index (ajouter, supprimer), table (renommer ; vider et supprimer depuis la barre latérale), en modifications en attente avec l'aperçu du SQL exact, Commit / Discard, safe mode et annulation, sur PostgreSQL, MySQL, MariaDB et SQLite.

**Architecture:** Backend : un module `driver/ddl/` reçoit des changements structurés (`AlterOp`), les valide contre la structure relue en base (`Session::ddl_context`) et produit un `DdlPlan` par moteur avec des générateurs purs (PostgreSQL : une transaction ; MySQL / MariaDB : un seul `ALTER TABLE` ; SQLite : `ALTER` direct ou reconstruction de table). `Session::apply_ddl` exécute le plan ; le `SessionManager` l'encadre comme les commits de la grille (safe mode, créneau d'écriture, annulation, caches). Frontend : le store `pendingChanges` porte, par onglet, soit des changements de lignes, soit un brouillon de structure (`src/features/structure/draft.ts`) ; barre d'outils, `Ctrl+S`, Discard, confirmation et fermeture marchent sans être réécrits ; les vues Structure et Index deviennent éditables et un panneau montre le SQL du commit.

**Tech Stack:** aucune dépendance nouvelle (tokio-postgres, mysql_async, rusqlite déjà là ; React, Zustand, Testing Library).

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-structure-editing-design.md` (§3 objectifs, §4 SQL par moteur, §5 non- et anti-objectifs, §6 décisions) · epic #16.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, jetons de couleur, anneau de focus, `softDisabled`, `tip()`, I/O asynchrones et annulables, `AppResult`, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`).
- **Le SQL n'est écrit que par le backend**, à partir des `AlterOp` / `TableAction` : identifiants par `sql::quote_ident`, textes par `sql::quote_literal` ; les seuls fragments tapés (type, défaut) passent `ddl::fragment` (une seule expression sous toutes les lectures du lexer de `safety.rs`). L'aperçu et le commit appellent la **même** fonction `ddl::plan` : le SQL montré est le SQL exécuté, et un aperçu n'exécute jamais rien.
- **Structure relue en base** (`Session::ddl_context`, jamais le cache `table_info` du manager) à chaque aperçu et à chaque commit ; une opération qui ne s'applique plus est refusée `Invalid` « change <i>: … » (index 0 dans la liste envoyée), format que `refusedChange` du store sait lire.
- **Écritures** : `structure_apply` et `table_action_apply` refusent un appel non confirmé sur une connexion dont le mode effectif (`workspace_safe_mode`) demande de confirmer les écritures, **avant toute lecture** (`ConfirmationRequired`, message = indices des opérations, chaque opération étant une écriture), prennent le créneau `applying` du workspace partagé avec `changes_apply` (`COMMIT_ALREADY_RUNNING`) et s'annulent par `changes_cancel`. Après la tentative, réussie ou non : `invalidate_table_info` de la table (et de son nouveau nom), `catalogs.invalidate(workspace)`.
- **Verrous** : attente bornée par `ddl::DDL_LOCK_TIMEOUT_SECS = 5` (réglable par `ddl::set_ddl_lock_timeout_secs` pour les tests) : PostgreSQL `SET LOCAL lock_timeout`, MySQL / MariaDB `SET SESSION lock_wait_timeout` restauré après.
- **Transactions** : PostgreSQL et SQLite tout ou rien ; MySQL / MariaDB exactement **une** instruction par commit ; `StructureOutcome.committed` = instructions restées appliquées (toujours 0 à l'étape 1).
- **Périmètre** : tables seulement (une vue → `Invalid`) ; pas de clé primaire, de clé étrangère, de création de table, d'ordre de colonnes, d'options d'index (spec §5).
- **Capacité `structureEditing`** : `false` partout jusqu'à ce que la tâche d'un driver l'allume (Task 8 PostgreSQL, Task 9 MySQL / MariaDB, Task 10 SQLite) ; MongoDB toujours `false`. Toute entrée de l'interface (édition, `+ Column`, `+ Index`, Truncate…, Drop…) en dépend. Chaque bras de `structure_editing_ready` (Rust) et chaque entrée de `STRUCTURE_EDITING` (TS) est sur sa propre ligne, séparée de la suivante par une ligne de commentaire (`// Task 8`, `// Task 9`, `// Task 10`), pour que les Tasks 8 à 10 se fusionnent sans conflit ; les tests d'unité vérifient l'invariant (capacité = `structure_editing_ready` / `STRUCTURE_EDITING`), et chaque driver vérifie sa valeur dans son propre fichier de tests d'intégration.
- **Raccourcis** : aucune action nouvelle ; on réutilise `grid.addRow` (`+ Column` / `+ Index`), `grid.deleteRows` (et `Delete`), `grid.setValue` (`Alt+Enter`), `grid.commit`, `grid.discard`, `grid.preview`.
- **Chaînes** : la Task 12 crée le bloc `strings.structureEdit` avec un sous-objet par tâche (`store`, `changes`, `columns`, `indexes`), chacun précédé d'un commentaire `// Task N` ; chaque tâche n'ajoute des clés que dans le sien. La Task 16 crée son propre bloc `tableActions` juste après `sidebar`.
- Moteurs testés : PostgreSQL 16, MySQL 8.4, MariaDB 11.4 (pile de test existante), SQLite embarqué (fichiers temporaires). Les tests d'intégration bouclent sur toutes les URLs et créent leur propre schéma (`common::unique_schema`).

## Review Focus

1. **Aucune seconde instruction cachée** : un type ou un défaut tapé ne passe que s'il forme une expression → tests `fragment_rejects_a_second_statement_or_a_comment` (Task 2) et `confirmation_lists_every_statement` (Task 13).
2. **Rien de perdu par un `MODIFY` MySQL** (charset, collation, `ON UPDATE`, `AUTO_INCREMENT`, `INVISIBLE`, commentaire, `unsigned`, JSON MariaDB) → tests `definition_restates_every_attribute` (Task 4) et `modify_keeps_column_attributes`, `mariadb_json_column_keeps_its_check` (Task 9).
3. **Reconstruction SQLite** : lignes, rowids, index, triggers, vues, contraintes, compteur `AUTOINCREMENT` conservés ; violation de clé étrangère → tout annulé ; `foreign_keys` rétabli même en cas d'échec → tests `round_trip_is_identity` (Task 5), `rebuild_keeps_rows_rowids_indexes_triggers_and_views`, `rebuild_keeps_autoincrement_counter`, `rebuild_rolls_back_on_foreign_key_violation`, `foreign_keys_restored_after_success_and_failure` (Task 10).
4. **Pas de troncature silencieuse** : `shrinking_varchar_fails_instead_of_truncating` (Task 8), `not_strict_sql_mode_is_noted` (Task 4).
5. **Structure périmée et aperçu fidèle** : `stale_change_is_refused_with_its_index` (Task 8), `preview_and_apply_share_one_plan` (Task 7).
6. **Verrous et annulation** : `ddl_lock_wait_is_bounded`, `cancel_while_waiting_for_a_lock_changes_nothing` (Task 8), `metadata_lock_wait_is_bounded_and_restored` (Task 9), `cancel_interrupts_a_long_rebuild` (Task 10).
7. **Safe mode** : `unconfirmed_structure_commit_on_prod_is_refused_before_reading` (Task 7), `table_action_on_prod_needs_confirmation` (Task 11).

## Ordre et parallélisme

| Vague | Tâches (en parallèle dans une vague) | Pourquoi ensemble |
|---|---|---|
| 1 | Task 1 | Le contrat (types, contextes, stubs) que tout le reste consomme. |
| 2 | Tasks 2, 3, 4, 5, 12 | Fichiers disjoints : `ddl/mod.rs` + `ddl/fragment.rs` + `safety.rs` ; `ddl/postgres.rs` ; `ddl/mysql.rs` ; `ddl/sqlite_create.rs` ; store et `draft.ts` côté interface. |
| 3 | Tasks 6, 7, 13 | `ddl/sqlite.rs` ; `driver/mod.rs` (trait) + `manager.rs` + `commands.rs` + `lib.rs` ; panneau, `TableDataTab.tsx`, `workspaces.ts`, `gridViews.ts`, `useTableInfo.ts`. |
| 4 | Tasks 8, 9, 10, 14, 15 | Un fichier de driver chacune (`postgres.rs`, `mysql.rs`, `sqlite.rs`) + son fichier de tests + une ligne de capacité ; `StructureTab.tsx` ; `IndexView.tsx`. |
| 5 | Task 11 | Revient dans `manager.rs`, `commands.rs`, `lib.rs` et a besoin des trois `apply_ddl`. |
| 6 | Task 16 | Interface de la Task 11. |
| 7 | Task 17 | Documentation de ce qui a été livré. |

Séquentiel strict : 1 → 2, 3 → 7 ; 1 → 5 → 6 ; 3 → 8 ; 4 → 9 ; 6 → 10 ; 8, 9, 10 → 11 → 16 ; 12 → 13 → 14, 15 ; tout → 17. Le panneau (Task 13) arrive avant les éditeurs (Tasks 14, 15) : quand une édition devient possible, son SQL est toujours visible avant le commit.

---

### Task 1: Contrat DDL (types de fil, contextes, littéraux SQL, capacité)

**Dépend de :** — · **Taille :** M · **En parallèle de :** aucune (première vague)

**Files:**
- Create: `src-tauri/src/driver/ddl/mod.rs`, `src-tauri/src/driver/ddl/postgres.rs`, `src-tauri/src/driver/ddl/mysql.rs`, `src-tauri/src/driver/ddl/sqlite.rs`, `src-tauri/src/driver/ddl/sqlite_create.rs`, `src-tauri/src/driver/ddl/table_action.rs`
- Modify: `src-tauri/src/driver/mod.rs` (`pub mod ddl;`, `Capabilities.structure_editing`, `structure_editing_ready`), `src-tauri/src/driver/sql.rs` (`quote_literal`), `src-tauri/src/driver/dml.rs` (`render_preview` passe par `quote_literal`), `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`, `src/stores/workspaces.ts` (`sqlCapabilities`, `documentCapabilities`, `STRUCTURE_EDITING`)
- Test: `src-tauri/src/driver/ddl/mod.rs` (tests), `src-tauri/src/driver/sql.rs` (tests), `src-tauri/src/driver/mod.rs` (`capabilities_per_kind`), `src/lib/types.shape.test.ts`, `src/stores/workspaces.test.ts`

**Interfaces:**
- Produces (Rust, `ddl/mod.rs`, serde `camelCase`) :
  - `pub enum ColumnDefault { None, Null, Expression(String) }` (`#[serde(tag = "t", content = "v")]`, comme `EditValue`) ;
  - `pub struct NewColumn { pub name: String, pub type_name: String, pub nullable: bool, pub default: ColumnDefault, #[serde(default)] pub comment: Option<String> }` ;
  - `#[derive(Default)] pub struct ColumnPatch { pub name: Option<String>, pub type_name: Option<String>, pub nullable: Option<bool>, pub default: Option<ColumnDefault>, pub comment: Option<String> /* Some("") efface */ }` (chaque champ `#[serde(default, skip_serializing_if = "Option::is_none")]`) ;
  - `pub struct NewIndex { pub name: String, pub columns: Vec<String>, pub unique: bool }` ;
  - `#[serde(tag = "kind")] pub enum AlterOp { AddColumn { column: NewColumn }, AlterColumn { name: String, patch: ColumnPatch }, DropColumn { name: String }, AddIndex { index: NewIndex }, DropIndex { name: String }, RenameTable { name: String } }` ;
  - `#[serde(tag = "kind")] pub enum TableAction { Truncate { #[serde(default)] cascade: bool, #[serde(default)] restart_identity: bool }, Drop { #[serde(default)] cascade: bool } }` ;
  - `#[serde(tag = "kind")] pub enum DdlNote { TableRebuild, NonTransactional, NotStrictSqlMode, IndexesAffected { names: Vec<String> } }` ;
  - `pub struct StructurePreview { pub statements: Vec<String>, pub transactional: bool, pub notes: Vec<DdlNote> }` ;
  - `pub struct StructureOutcome { pub applied: bool, pub failed_index: Option<usize>, pub error: Option<AppError>, pub committed: usize }` (`failed_index` = instruction du plan) ;
  - `pub struct DdlPlan { pub statements: Vec<String>, pub transactional: bool, pub notes: Vec<DdlNote>, pub rebuild: bool }` et `fn preview(&self) -> StructurePreview` ;
  - `pub struct DdlContext { pub info: TableInfo, pub dialect: DialectContext }`, `pub enum DialectContext { Postgres(postgres::PgContext), MySql(mysql::MyContext), Sqlite(sqlite::SqliteContext) }` ;
  - `pub fn plan(ctx: &DdlContext, ops: &[AlterOp]) -> AppResult<DdlPlan>` (ici : aiguillage seul vers `postgres::plan`, `mysql::plan`, `sqlite::plan`) ; `pub fn not_available() -> AppError` (`Invalid`, « structure editing is not available for this connection ») ; `pub const DDL_LOCK_TIMEOUT_SECS: u64 = 5`, `pub fn ddl_lock_timeout_secs() -> u64`, `#[doc(hidden)] pub fn set_ddl_lock_timeout_secs(secs: u64)` (même forme que `dml::apply_lock_timeout_secs`).
  - `ddl/postgres.rs` : `pub struct PgContext { pub constraint_indexes: Vec<String> }` (index portés par une contrainte `p` / `u` / `x`) ; `pub fn plan(info: &TableInfo, ctx: &PgContext, ops: &[AlterOp]) -> AppResult<DdlPlan>` → `Err(not_available())`.
  - `ddl/mysql.rs` : `pub struct MyContext { pub mariadb: bool, pub version: (u32, u32, u32), pub backslash_escapes: bool, pub strict: bool, pub columns: Vec<MyColumnDef> }`, `pub struct MyColumnDef { pub name: String, pub column_type: String, pub nullable: bool, pub default: Option<String> /* expression SQL, comme ColumnInfo.default */, pub default_is_expression: bool, pub on_update: Option<String>, pub auto_increment: bool, pub invisible: bool, pub charset: Option<String>, pub collation: Option<String>, pub comment: String, pub generated: bool, pub srid: Option<u32>, pub json_check: bool }` ; `pub fn plan(info, ctx: &MyContext, ops)` → `Err(not_available())`.
  - `ddl/sqlite.rs` : `pub struct SqliteContext { pub schema: String, pub create_sql: String, pub dependents: Vec<SqliteDependent>, pub autoincrement_seq: Option<i64>, pub names: Vec<String> /* tous les noms du schéma */, pub virtual_table: bool }`, `pub struct SqliteDependent { pub kind: DependentKind /* Index | Trigger | View */, pub name: String, pub sql: Option<String> /* None : index automatique */ }` ; `pub fn plan(info, ctx: &SqliteContext, ops)` → `Err(not_available())`.
  - `ddl/sqlite_create.rs` : module vide documenté (Task 5) ; `ddl/table_action.rs` : `pub fn plan_table_action(ctx: &DdlContext, action: &TableAction) -> AppResult<DdlPlan>` → `Err(not_available())` (Task 11).
  - `sql.rs` : `pub fn quote_literal(d: Dialect, text: &str, backslash_escapes: bool) -> String` (PostgreSQL : `'…'`, ou `E'…'` avec `\` doublé quand le texte en contient ; MySQL : `'` doublé, `\` doublé si `backslash_escapes` ; SQLite : `'` doublé).
  - `Capabilities.structure_editing: bool` (fil `structureEditing`) = `structure_editing_ready(kind)`, `false` pour chaque driver, un bras par ligne.
- Produces (TS) : les mêmes types dans `types.ts` (`ColumnDefault`, `NewColumn`, `ColumnPatch` aux champs optionnels, `NewIndex`, `AlterOp`, `TableAction`, `DdlNote`, `StructurePreview`, `StructureOutcome`, `Capabilities.structureEditing`) ; `ipc.ts` : `structurePreview(workspaceId, object, ops)`, `structureApply(workspaceId, object, ops, confirmed)` (commandes `structure_preview`, `structure_apply`, livrées par la Task 7), `tableActionPreview(workspaceId, object, action)`, `tableActionApply(workspaceId, object, action, confirmed)` (`table_action_preview`, `table_action_apply`, Task 11) — inutilisées tant que `structureEditing` est faux ; `workspaces.ts` : `const STRUCTURE_EDITING: Record<Dialect, boolean>` (une ligne par dialecte, tout à `false`) lu par `sqlCapabilities`, `documentCapabilities.structureEditing = false`.

- [ ] **Step 1: Tests qui échouent.** Rust : `alter_ops_wire_shape` (JSON de chaque variante d'`AlterOp`, `ColumnDefault`, un `ColumnPatch` partiel dont les champs absents donnent `None`, `TableAction` sans options → `false`, `DdlNote::IndexesAffected`, `StructurePreview`, `StructureOutcome`) ; `quote_literal_per_dialect_and_mode` (`it's`, `a\b`, texte vide, sur les trois dialectes et les deux modes MySQL) ; les tests existants de `render_preview` inchangés ; `capabilities_per_kind` complété (`structure_editing` = `structure_editing_ready(kind)` pour chaque driver, faux pour MongoDB, nom de fil `structureEditing`) ; `structure_editing_not_ready_yet` (les quatre drivers SQL à faux, une assertion par ligne séparée de la suivante par un commentaire ; chaque Task 8 à 10 retire la sienne) ; `plan_is_not_available_yet` (chaque dialecte → `Invalid`). TS : fixtures de forme identiques aux JSON Rust dans `types.shape.test.ts` ; `sqlCapabilities(d).structureEditing === STRUCTURE_EDITING[d]` pour chaque dialecte, `documentCapabilities.structureEditing === false`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib ddl && pnpm test src/lib src/stores` → Expected: FAIL (types et fonctions absents).
- [ ] **Step 3: Implémenter.** Chaque champ de contexte porte un commentaire de doc (d'où il vient, à quoi il sert). `render_preview` appelle `quote_literal(d, t, true)` pour MySQL (comportement inchangé).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS, aucun test existant modifié hors capacités et types.
- [ ] **Step 5: Commit** — `🏗️ refactor(ddl): structure editing wire contract, dialect contexts and SQL literals`

---

### Task 2: Validation commune et fragments tapés

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 3, 4, 5, 12

**Files:**
- Create: `src-tauri/src/driver/ddl/fragment.rs`
- Modify: `src-tauri/src/driver/ddl/mod.rs` (`pub mod fragment;`, `validate`, `plan` appelle `validate` avant l'aiguillage), `src-tauri/src/safety.rs` (`pub(crate) fn single_expression`)
- Test: `src-tauri/src/driver/ddl/fragment.rs` (tests), `src-tauri/src/driver/ddl/mod.rs` (tests), `src-tauri/src/safety.rs` (tests)

**Interfaces:**
- Consumes : `AlterOp` et le reste du contrat (Task 1) ; le lexer privé de `safety.rs` (`lexings`, `skip_quoted`…).
- Produces :
  - `safety.rs` : `pub(crate) fn single_expression(dialect: Dialect, text: &str) -> Result<(), &'static str>` — sous **chaque** lecture de `lexings(dialect)` : guillemets et identifiants cités fermés, parenthèses équilibrées, aucun `;`, aucun commentaire (`--`, `/* */`, `#` sur MySQL, commentaires exécutables compris), aucune virgule de premier niveau, pas de NUL.
  - `fragment.rs` : `pub fn check_type(d: Dialect, text: &str) -> AppResult<()>` (non vide, ≤ 256 caractères, `single_expression`) et `pub fn check_default(d: Dialect, text: &str) -> AppResult<()>` (même règle) ; erreurs `Invalid` avec la raison (« type: unterminated quote »…).
  - `mod.rs` : `pub fn validate(info: &TableInfo, d: Dialect, ops: &[AlterOp]) -> AppResult<()>` ; erreurs `Invalid` « change <i>: <raison> », sauf pour la liste entière (« nothing to change », « <name> is a view »). Règles : liste non vide ; table seulement ; noms non vides, sans NUL ni espace en tête ou en fin, ≤ 63 octets (PostgreSQL) ou ≤ 64 caractères (MySQL) ; une colonne ou un index visé existe ; une seule opération par colonne existante ; un patch non vide, et un renommage différent du nom actuel ; noms finaux de colonnes uniques (sans casse sur MySQL et SQLite, exacts sur PostgreSQL) ; un nom ajouté ou renommé ne reprend pas un nom supprimé ou quitté dans le même commit ; pas de suppression d'une colonne de la clé primaire ni de la dernière colonne ; colonne générée : ni type ni défaut ; pas de commentaire sur SQLite ; types et défauts par `fragment` ; index ajouté : nom valide et libre, au moins une colonne, colonnes connues **après** renommages, ajouts et suppressions, sans doublon ; index supprimé : existe, pas l'index primaire, pas un `sqlite_autoindex_…` ; au plus un `RenameTable`, vers un autre nom.

- [ ] **Step 1: Tests qui échouent.** `fragment_accepts_types_and_defaults` (`numeric(12, 2)`, `varchar(255)`, `enum('a','b;c')`, `timestamp with time zone`, `int[]`, `double precision`, `'it''s'`, `0`, `-1.5`, `now()`, `(uuid())`, `CURRENT_TIMESTAMP`, `E'a\\b'` sur PostgreSQL, `'a\'b'` sur MySQL) ; `fragment_rejects_a_second_statement_or_a_comment` (`int; drop table t`, `0 -- x`, `0 /* x */`, `0 # x` sur MySQL, `/*! 1; drop table t */`, `'abc`, `(1`, `1, 2`, NUL, vide) ; `single_expression_reads_every_lexing` (un texte sûr sous `NO_BACKSLASH_ESCAPES` mais pas sous le mode par défaut est refusé) ; validation : `unknown_and_duplicate_names`, `dropped_or_renamed_name_cannot_be_reused`, `primary_key_and_last_column_cannot_be_dropped`, `generated_column_type_and_default_are_frozen`, `sqlite_has_no_comments`, `index_columns_follow_pending_renames_adds_and_drops`, `identifier_length_limits` (63 octets avec un caractère multi-octet, 64 caractères), `views_and_empty_lists_refused`, `error_names_the_change_index`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib ddl safety` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Ne pas dupliquer le lexer : `single_expression` réutilise celui de `classify`.
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS (les tests de `safety` existants inchangés).
- [ ] **Step 5: Commit** — `✨ feat(ddl): validate structure changes and typed SQL fragments`

---

### Task 3: Génération PostgreSQL

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 2, 4, 5, 12

**Files:**
- Modify: `src-tauri/src/driver/ddl/postgres.rs`
- Test: `src-tauri/src/driver/ddl/postgres.rs` (tests)

**Interfaces:**
- Consumes : `AlterOp`, `PgContext`, `DdlPlan`, `quote_ident`, `quote_literal`, `qualified` (Task 1). Les opérations reçues sont déjà validées (Task 2) ; le générateur ne revalide pas.
- Produces : `pub fn plan(info: &TableInfo, ctx: &PgContext, ops: &[AlterOp]) -> AppResult<DdlPlan>` : `transactional: true`, `rebuild: false`, instructions dans l'ordre du §4 de la spec — `DROP INDEX "s"."i"` (ou `ALTER TABLE … DROP CONSTRAINT "i"` si `i` ∈ `constraint_indexes`) ; un `ALTER TABLE … DROP COLUMN …` sans `CASCADE` ; un `RENAME COLUMN` par colonne ; un `ALTER TABLE` regroupant, sous les nouveaux noms et dans l'ordre de la table, `ALTER COLUMN … DROP DEFAULT` / `TYPE …` (sans `USING`) / `SET DEFAULT …` pour une colonne à défaut qui change de type, `SET` / `DROP NOT NULL`, `SET` / `DROP DEFAULT`, puis les `ADD COLUMN` dans l'ordre d'ajout ; `COMMENT ON COLUMN … IS …` (`IS NULL` pour `Some("")`) ; `CREATE [UNIQUE] INDEX "i" ON "s"."t" ("a", "b")` ; `ALTER TABLE … RENAME TO "t2"`. Note `IndexesAffected` pour les index de `info` qui contiennent une colonne supprimée (PostgreSQL les supprime).

- [ ] **Step 1: Tests qui échouent** (SQL exact attendu) : `add_column_with_type_null_default_and_comment` ; `renames_come_first_and_later_actions_use_the_new_name` ; `type_change_has_no_using_and_wraps_the_default` ; `nullability_and_default_in_one_alter_table` ; `drops_in_one_alter_without_cascade` ; `comment_set_and_cleared` ; `index_create_and_drop_schema_qualified` ; `constraint_index_dropped_as_constraint` ; `table_rename_comes_last` ; `order_does_not_depend_on_op_order` (deux permutations, même plan) ; `identifiers_and_literals_are_quoted` (nom `we"ird`, commentaire `it's \ ok` → `E'it''s \\ ok'`) ; `dropped_column_indexes_are_noted`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib ddl::postgres` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(ddl): PostgreSQL ALTER generation`

---

### Task 4: Génération MySQL / MariaDB

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 2, 3, 5, 12

**Files:**
- Modify: `src-tauri/src/driver/ddl/mysql.rs`
- Test: `src-tauri/src/driver/ddl/mysql.rs` (tests)

**Interfaces:**
- Consumes : `AlterOp`, `MyContext`, `MyColumnDef`, `DdlPlan`, `quote_ident`, `quote_literal`, `qualified` (Task 1) ; opérations déjà validées.
- Produces :
  - `pub fn plan(info: &TableInfo, ctx: &MyContext, ops: &[AlterOp]) -> AppResult<DdlPlan>` : **une** instruction `ALTER TABLE `db`.`t` <clauses>` (clauses séparées par `,\n  `, dans l'ordre `DROP INDEX`, `DROP COLUMN`, `CHANGE` / `MODIFY` / `RENAME COLUMN`, `ADD COLUMN`, `ADD [UNIQUE] INDEX`, `RENAME TO `db`.`t2``) ; `transactional: false` ; notes `NotStrictSqlMode` (`!ctx.strict` et un type ou une nullabilité change), `IndexesAffected` (index qui contiennent une colonne supprimée).
  - `pub fn column_definition(def: &MyColumnDef, patch: &ColumnPatch, ctx: &MyContext) -> AppResult<String>` : `<type> [CHARACTER SET x] [COLLATE y] {NULL | NOT NULL} [DEFAULT …] [ON UPDATE …] [AUTO_INCREMENT] [INVISIBLE] [COMMENT '…']` avec les valeurs du patch, sinon celles de `def` ; `CHARACTER SET` / `COLLATE` seulement si le type final est textuel (`char`, `varchar`, `*text`, `enum`, `set`) et que le type n'a pas changé de famille ; défaut existant marqué expression → `DEFAULT (expr)` sauf `CURRENT_TIMESTAMP[(n)]` ; défaut tapé tel quel ; colonne JSON MariaDB (`json_check`) → `longtext` + `CHECK (json_valid(`c`))` ; colonne `generated` ou à `srid` → `Invalid` « change <i>: … cannot be modified yet ».
  - `pub fn new_column_definition(col: &NewColumn, ctx: &MyContext) -> String`.
  - Renommage seul → `RENAME COLUMN a TO b` si MySQL ≥ 8.0.0 ou MariaDB ≥ 10.5.2, sinon `CHANGE COLUMN a b <définition complète>` ; renommage avec autre changement → `CHANGE COLUMN` ; sinon `MODIFY COLUMN`.

- [ ] **Step 1: Tests qui échouent** : `one_alter_with_clauses_in_canonical_order` ; `definition_restates_every_attribute` (`int(10) unsigned`, `utf8mb4` / `utf8mb4_bin`, `ON UPDATE CURRENT_TIMESTAMP`, `AUTO_INCREMENT`, `INVISIBLE`, commentaire, après un changement du seul commentaire puis du seul défaut) ; `expression_default_in_parentheses_except_current_timestamp` ; `rename_only_uses_rename_column_when_the_server_has_it` (5.7.44 et MariaDB 10.4 → `CHANGE` ; 8.0.0 et MariaDB 10.5.2 → `RENAME`) ; `rename_with_changes_uses_change_column` ; `charset_and_collation_only_for_text_types` ; `generated_and_srid_columns_refuse_modify_but_allow_rename_and_drop` ; `mariadb_json_column_restates_its_check` ; `literals_follow_backslash_escapes` ; `not_strict_sql_mode_is_noted` ; `rename_table_stays_in_its_database` ; `comment_cleared_with_empty_string` ; `dropped_column_indexes_are_noted`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib ddl::mysql` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(ddl): MySQL and MariaDB ALTER generation (one statement per commit)`

---

### Task 5: Lecteur et réécriture du `CREATE TABLE` SQLite

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 2, 3, 4, 12

**Files:**
- Modify: `src-tauri/src/driver/ddl/sqlite_create.rs`
- Test: `src-tauri/src/driver/ddl/sqlite_create.rs` (tests)

**Interfaces:**
- Produces :
  - `pub fn parse(sql: &str) -> AppResult<CreateTable>` : lit le texte de `sqlite_schema.sql` d'une table ; jetons SQLite (identifiants `"…"`, `[…]`, `` `…` ``, chaînes `'…'`, blobs `X'…'`, nombres, commentaires `--` et `/* */`, parenthèses imbriquées) ; découpe le corps aux virgules de premier niveau ; un élément qui commence par `CONSTRAINT`, `PRIMARY`, `UNIQUE`, `CHECK` ou `FOREIGN` est une contrainte de table, sinon une colonne. Refus (`Invalid`, « cannot read this CREATE TABLE: … ») : table virtuelle, texte non terminé, corps absent, élément illisible.
  - `pub struct CreateTable { pub before_name: String, pub name_sql: String, pub items: Vec<Item>, pub options: String }`, `pub enum Item { Column(ColumnDef), Constraint(TableConstraint) }`, `pub struct ColumnDef { pub name: String, pub name_sql: String, pub type_sql: String, pub constraints: Vec<ColumnConstraint> }`, `pub struct ColumnConstraint { pub kind: ConstraintKind, pub sql: String /* avec son `CONSTRAINT nom` et son `ON CONFLICT` */ }`, `pub enum ConstraintKind { PrimaryKey, NotNull, Null, Unique, Check, Default, Collate, References, Generated }`, `pub struct TableConstraint { pub sql: String, pub columns: Vec<String>, pub mentions: Vec<String> }`.
  - `impl CreateTable` : `render(&self, name_sql: &str) -> String` (texte d'origine recopié, seuls les éléments modifiés réécrits) ; `column(&self, name)` / `column_mut` (sans casse) ; `remove_column(&mut self, name) -> AppResult<()>` (refus si une contrainte de table ou l'expression d'une autre colonne la nomme) ; `push_column(&mut self, sql: String)` (avant les contraintes de table) ; `mentions(&self, name) -> bool`.
  - `impl ColumnDef` : `set_type(&mut self, sql)`, `set_not_null(&mut self, on: bool)` (retire les clauses `NULL` / `NOT NULL`, ajoute `NOT NULL`), `set_default(&mut self, expr: Option<&str>)`.
  - `pub fn mentions_identifier(sql: &str, name: &str) -> bool` (jeton identifiant, sans casse ; servira aux vues et triggers dépendants, Task 10).

- [ ] **Step 1: Tests qui échouent** : `splits_columns_and_table_constraints` ; `quoted_names_with_commas_parens_and_quotes` (`"a,b"`, `[x y]`, `` `c` ``, `"q""uote"`) ; `comments_inside_the_body` ; `check_and_generated_expressions_with_nested_parens` ; `default_forms` (`-1`, `'s'`, `X'00'`, `(1 + 2)`, `CURRENT_TIMESTAMP`, `TRUE`) ; `table_options_without_rowid_and_strict` ; `round_trip_is_identity` (corpus d'au moins 15 `CREATE TABLE` réels ou tordus : `render(name_sql)` rend le texte d'origine octet pour octet) ; `edits_touch_only_their_column` ; `set_not_null_replaces_null_clauses_and_their_conflict_clause` ; `remove_column_named_elsewhere_is_refused` ; `mentions_identifier_ignores_strings_and_comments` ; `refuses_what_it_cannot_read`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib ddl::sqlite_create` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Lecteur à la main (pas de dépendance) ; en cas de doute, refuser.
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(ddl): read and rewrite SQLite CREATE TABLE statements`

---

### Task 6: Génération SQLite (ALTER direct ou reconstruction)

**Dépend de :** Tasks 1, 5 · **Taille :** M · **En parallèle de :** Tasks 7, 13

**Files:**
- Modify: `src-tauri/src/driver/ddl/sqlite.rs`
- Test: `src-tauri/src/driver/ddl/sqlite.rs` (tests)

**Interfaces:**
- Consumes : `SqliteContext`, `SqliteDependent` (Task 1) ; `parse`, `CreateTable`, `mentions_identifier` (Task 5).
- Produces : `pub fn plan(info: &TableInfo, ctx: &SqliteContext, ops: &[AlterOp]) -> AppResult<DdlPlan>` (`transactional: true`) :
  - **ALTER direct** quand chaque opération le permet (spec §4) : `ALTER TABLE "s"."t" RENAME TO "t2"`, `RENAME COLUMN`, `ADD COLUMN` (hors `NOT NULL` sans défaut non nul, défauts `CURRENT_*` ou entre parenthèses), `DROP COLUMN` (colonne hors PK, hors index — automatiques compris —, hors clé étrangère, que `CreateTable::mentions` et les dépendants ne nomment pas), `CREATE [UNIQUE] INDEX "s"."i" ON "t" (…)`, `DROP INDEX "s"."i"` ; `rebuild: false`.
  - **Reconstruction** sinon (`rebuild: true`, note `TableRebuild`) : `DROP TRIGGER` / `DROP VIEW` des dépendants ; `CREATE TABLE "s"."<tmp>" …` (`CreateTable` modifié, rendu sous `<tmp>` = `<t>__tablemax_new`, suffixé `_2`, `_3`… s'il est pris dans `ctx.names`) ; `INSERT INTO "s"."<tmp>" (<colonnes gardées>[, rowid]) SELECT … FROM "s"."t"` (sans colonnes générées ; `rowid` pour une table à rowid sans alias `INTEGER PRIMARY KEY`) ; `DROP TABLE "s"."t"` ; `ALTER TABLE "s"."<tmp>" RENAME TO "t"` ; index recréés depuis leur SQL (moins ceux supprimés par l'utilisateur ou qui nomment une colonne supprimée → note `IndexesAffected`) ; triggers puis vues recréés ; `UPDATE "s"."sqlite_sequence" SET seq = <n> WHERE name = 't'` si `autoincrement_seq` ; puis les index ajoutés et le renommage de table.
  - Refus : renommage de colonne et reconstruction dans le même commit (`Invalid` « change <i>: commit the column rename first, this commit rebuilds the table ») ; table virtuelle ; ce que `parse` ou `remove_column` refusent.

- [ ] **Step 1: Tests qui échouent** : `direct_alters_for_rename_add_and_drop` ; `add_column_rebuilds_when_alter_cannot` ; `drop_column_rebuilds_when_the_column_is_referenced` ; `type_null_and_default_changes_rebuild` ; `rebuild_statement_sequence` (liste exacte pour une table avec un index, un trigger, une vue dépendante et `AUTOINCREMENT`) ; `rebuild_copies_rowid_but_not_generated_columns` ; `without_rowid_copy_has_no_rowid` ; `indexes_on_dropped_columns_are_dropped_and_noted` ; `column_rename_with_rebuild_is_refused` ; `temp_name_avoids_existing_names` ; `attached_schema_qualifies_index_names` ; `table_rename_after_rebuild`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib ddl::sqlite` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(ddl): SQLite ALTER generation with table rebuild`

---

### Task 7: Session et manager — aperçu et commit de structure

**Dépend de :** Tasks 2, 3 · **Taille :** M · **En parallèle de :** Tasks 6, 13

**Files:**
- Modify: `src-tauri/src/driver/mod.rs` (méthodes `ddl_context` et `apply_ddl` du trait `Session`), `src-tauri/src/manager.rs`, `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`
- Test: `src-tauri/src/manager.rs` (tests, sessions factices)

**Interfaces:**
- Consumes : `ddl::plan`, `DdlContext`, `DdlPlan`, `StructurePreview`, `StructureOutcome` (Tasks 1, 2) ; le générateur PostgreSQL (Task 3) pour les tests du manager ; `workspace_safe_mode`, `safety::needs_confirmation`, `ApplyCtl` / `EndApply`, `COMMIT_ALREADY_RUNNING`, `invalidate_table_info`, `catalogs`.
- Produces :
  - `Session` : `async fn ddl_context(&self, obj: &ObjectRef) -> AppResult<ddl::DdlContext>` (structure lue en base, jamais un cache) et `async fn apply_ddl(&self, plan: &ddl::DdlPlan) -> AppResult<ddl::StructureOutcome>` (exécution du plan ; un échec de serveur est un `StructureOutcome` non appliqué, une connexion perdue ou une annulation un `Err`), toutes deux avec une implémentation par défaut `Err(ddl::not_available())` (les Tasks 8 à 10 les remplacent par driver).
  - `SessionManager::structure_preview(&self, workspace_id, obj, ops) -> AppResult<StructurePreview>` : `browse`, `ddl_context`, `ddl::plan`, `preview()`.
  - `SessionManager::structure_apply(&self, workspace_id, obj, ops, confirmed) -> AppResult<StructureOutcome>` : garde du safe mode **avant toute lecture** (comme `changes_apply`) ; créneau `applying` partagé avec la grille ; `ddl_context` + `ddl::plan` sur la connexion de navigation ; canceller installé, annulation vérifiée avant d'exécuter ; `apply_ddl` ; `ConnectionLost` → `mark_browse_lost` ; puis, toujours, `invalidate_table_info` (ancien et nouveau nom si `RenameTable`) et `catalogs.invalidate`.
  - `changes_cancel` annule aussi un commit de structure (même `ApplyCtl`).
  - Commandes `structure_preview(workspace_id, object, ops) -> StructurePreview` et `structure_apply(workspace_id, object, ops, confirmed) -> StructureOutcome`, enregistrées dans `generate_handler!` (les wrappers `ipc.ts` existent depuis la Task 1).

- [ ] **Step 1: Tests qui échouent** (unitaires du manager, sessions factices qui implémentent `ddl_context` / `apply_ddl` et comptent leurs appels) : `unconfirmed_structure_commit_on_prod_is_refused_before_reading` (connexion `prod`, `ConfirmationRequired` « 0,1 », zéro appel à `ddl_context`) ; `structure_commit_shares_the_commit_slot` (un commit de grille en cours → `COMMIT_ALREADY_RUNNING`, et l'inverse) ; `changes_cancel_stops_a_structure_commit` (`apply_ddl` qui attend son canceller → `Cancelled`) ; `preview_and_apply_share_one_plan` (instructions reçues par `apply_ddl` = `structure_preview`) ; `caches_dropped_after_success_and_failure` (métadonnées de l'ancien et du nouveau nom, catalogues) ; `plan_refusal_keeps_its_change_index` ; `lost_connection_marks_browse_lost`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib manager` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Documenter les deux fonctions du manager comme `changes_apply` (safe mode, créneau, annulation, issue inconnue).
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(structure): structure preview and commit in the session manager`

---

### Task 8: PostgreSQL — contexte, exécution, intégration

**Dépend de :** Tasks 3, 7 · **Taille :** M · **En parallèle de :** Tasks 9, 10, 14, 15

**Files:**
- Create: `src-tauri/tests/structure_pg.rs`
- Modify: `src-tauri/src/driver/postgres.rs` (`ddl_context`, `apply_ddl`), `src-tauri/src/driver/mod.rs` (bras PostgreSQL de `structure_editing_ready` → `true`, ligne PostgreSQL de `structure_editing_not_ready_yet` retirée), `src/stores/workspaces.ts` (entrée `postgres` de `STRUCTURE_EDITING`)

**Interfaces:**
- Consumes : `Session::ddl_context` / `apply_ddl` (Task 7), `postgres::plan` (Task 3).
- Produces :
  - `ddl_context` : `TableInfo` relu (même code que `table_info`) + `PgContext.constraint_indexes` (`SELECT i.relname FROM pg_constraint c JOIN pg_class i ON i.oid = c.conindid WHERE c.conrelid = $1 AND c.contype IN ('p', 'u', 'x')`).
  - `apply_ddl` : `gate` exclusif ; `BEGIN; SET LOCAL lock_timeout = '<ddl_lock_timeout_secs>s'` ; chaque instruction par le protocole simple ; au premier échec `rollback()` et `StructureOutcome { applied: false, failed_index: Some(i), error, committed: 0 }` ; `COMMIT` ; annulation et connexion perdue comme `apply`.
  - Capacité `structureEditing` vraie pour PostgreSQL (Rust et miroir TS).

- [ ] **Step 1: Tests qui échouent** (intégration, chaque URL PostgreSQL, schéma propre, par `SessionManager` comme `tests/edits.rs`) : `add_rename_retype_and_drop_columns` ; `defaults_nullability_and_comments_round_trip` ; `type_change_keeps_the_default` ; `shrinking_varchar_fails_instead_of_truncating` (`varchar(10)` avec `'abcdefghij'` → `varchar(5)` : erreur, données et type inchangés) ; `failure_rolls_back_every_statement` ; `indexes_add_drop_and_unique_constraint` ; `rename_table_through_the_manager` (le nouveau nom se lit, l'ancien → `NotFound`, le catalogue a le nouveau nom) ; `stale_change_is_refused_with_its_index` (colonne supprimée par une autre connexion entre l'aperçu et le commit → `Invalid` « change 0: … ») ; `ddl_lock_wait_is_bounded` (autre connexion : `BEGIN; LOCK TABLE t IN ACCESS SHARE MODE` ; borne réglée à 1 s ; erreur en moins de 4 s, table inchangée) ; `cancel_while_waiting_for_a_lock_changes_nothing` ; `views_are_refused` ; `structure_editing_is_offered` (`capabilities(DriverKind::Postgres).structure_editing`).
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test structure_pg` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(structure): PostgreSQL structure editing end to end`

---

### Task 9: MySQL / MariaDB — contexte, exécution, intégration

**Dépend de :** Tasks 4, 7 · **Taille :** M · **En parallèle de :** Tasks 8, 10, 14, 15

**Files:**
- Create: `src-tauri/tests/structure_mysql.rs`
- Modify: `src-tauri/src/driver/mysql.rs` (`ddl_context`, `apply_ddl`), `src-tauri/src/driver/mod.rs` (bras MySQL / MariaDB → `true`, leurs lignes de `structure_editing_not_ready_yet` retirées), `src/stores/workspaces.ts` (entrée `mysql`)

**Interfaces:**
- Consumes : `Session::ddl_context` / `apply_ddl` (Task 7), `mysql::plan` (Task 4) ; `columns_of`, `normalize_default`, `extra_has`, `json_columns_in`, `Modes`, le canceller à séquence d'`apply_tx`.
- Produces :
  - `ddl_context` : `TableInfo` relu + `MyContext` : version lue de `server_version()` (`8.4.3`, `11.4.4-MariaDB-…`), `mariadb`, `backslash_escapes` (modes de la session), `strict` (`sql_mode` contient `STRICT_TRANS_TABLES` ou `STRICT_ALL_TABLES`), et un `MyColumnDef` par colonne depuis `information_schema.COLUMNS` (`COLUMN_TYPE`, `IS_NULLABLE`, `COLUMN_DEFAULT`, `EXTRA` → `on_update`, `auto_increment`, `invisible`, `DEFAULT_GENERATED`, généré ; `CHARACTER_SET_NAME`, `COLLATION_NAME`, `COLUMN_COMMENT`, `GENERATION_EXPRESSION`, `SRS_ID` sur MySQL ≥ 8.0 ; `json_check` sur MariaDB).
  - `apply_ddl` : sous le verrou de connexion, `SET @__tablemax_ddl_lock_wait = @@SESSION.lock_wait_timeout, SESSION lock_wait_timeout = <n>` ; instructions une par une, **sans** transaction ; `committed` compte celles qui ont réussi ; valeur restaurée après (réessayée une fois, comme `apply_on`) ; une annulation demandée pendant l'appel → `Cancelled`.
  - Capacité vraie pour MySQL et MariaDB.

- [ ] **Step 1: Tests qui échouent** (intégration, MySQL 8.4 et MariaDB 11.4) : `one_alter_statement_per_commit` (aperçu d'un commit mêlant ajout, modification, suppression, index et renommage de table : une instruction) ; `modify_keeps_column_attributes` (ligne de colonne de `SHOW CREATE TABLE` identique à l'original sauf le commentaire changé) ; `rename_only_keeps_the_definition` ; `expression_default_round_trip` ; `mariadb_json_column_keeps_its_check` (MariaDB seulement) ; `failed_alter_changes_nothing` (ajout d'une colonne + index unique sur des doublons : pas de nouvelle colonne) ; `index_may_name_a_column_renamed_in_the_same_alter` (si le serveur refuse, étendre la validation de la Task 2 pour refuser ce mélange et faire de ce test celui du refus clair) ; `metadata_lock_wait_is_bounded_and_restored` (autre connexion en transaction ayant lu la table ; erreur dans la borne ; `@@SESSION.lock_wait_timeout` revenu à sa valeur) ; `backslashes_under_both_sql_modes` ; `generated_column_modify_is_refused` ; `cancel_while_waiting_for_a_lock_changes_nothing` ; `structure_editing_is_offered` (MySQL et MariaDB).
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test structure_mysql` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(structure): MySQL and MariaDB structure editing end to end`

---

### Task 10: SQLite — contexte, exécution avec reconstruction, intégration

**Dépend de :** Tasks 6, 7 · **Taille :** M · **En parallèle de :** Tasks 8, 9, 14, 15

**Files:**
- Create: `src-tauri/tests/structure_sqlite.rs`
- Modify: `src-tauri/src/driver/sqlite.rs` (`ddl_context`, `apply_ddl`), `src-tauri/src/driver/mod.rs` (bras SQLite → `true`, sa ligne de `structure_editing_not_ready_yet` retirée), `src/stores/workspaces.ts` (entrée `sqlite`)

**Interfaces:**
- Consumes : `Session::ddl_context` / `apply_ddl` (Task 7), `sqlite::plan` (Task 6), `mentions_identifier` (Task 5).
- Produces :
  - `ddl_context` : `TableInfo` relu + `SqliteContext` depuis `"<schema>".sqlite_schema` : `create_sql`, dépendants (index et triggers de `tbl_name = t`, SQL `NULL` pour un index automatique ; vues dont le SQL nomme la table par `mentions_identifier`), `autoincrement_seq` (si `sqlite_sequence` existe), `names`, `virtual_table`.
  - `apply_ddl` : dans **un seul** `with_conn` : si `plan.rebuild`, lire `PRAGMA foreign_keys` et le couper s'il est actif (avant `BEGIN`) ; `BEGIN IMMEDIATE` ; instructions ; si `plan.rebuild`, `PRAGMA "<schema>".foreign_key_check` → au moins une ligne : `ROLLBACK`, `StructureOutcome` non appliqué avec un message qui nomme jusqu'à 5 violations ; `COMMIT` ; dans tous les cas, `foreign_keys` remis à sa valeur d'origine. Interruption (`interrupt`) → `ROLLBACK`, `Cancelled`.
  - Capacité vraie pour SQLite.

- [ ] **Step 1: Tests qui échouent** (intégration, fichiers temporaires) : `direct_alters_keep_data` ; `rebuild_changes_type_nullability_and_default` ; `rebuild_keeps_rows_rowids_indexes_triggers_and_views` ; `rebuild_keeps_autoincrement_counter` (lignes de fin supprimées avant : le prochain id ne réutilise pas un ancien) ; `rebuild_keeps_check_collate_and_table_constraints` ; `children_still_reference_the_rebuilt_table` (avec `foreign_keys` actif, un enfant orphelin est refusé après la reconstruction du parent) ; `rebuild_rolls_back_on_foreign_key_violation` (orphelin préexistant inséré clés coupées, reconstruction de l'enfant : tout annulé, message qui nomme la table) ; `foreign_keys_restored_after_success_and_failure` ; `failure_rolls_back_every_statement` (`NOT NULL` sur une colonne qui a des NULL : table et données inchangées) ; `without_rowid_and_strict_tables` ; `attached_database_index` ; `cancel_interrupts_a_long_rebuild` (200 000 lignes, `changes_cancel` → `Cancelled`, table inchangée, `foreign_keys` rétabli) ; `structure_editing_is_offered`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --test structure_sqlite` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(structure): SQLite structure editing with table rebuild`

---

### Task 11: Vider et supprimer une table (backend)

**Dépend de :** Tasks 8, 9, 10 · **Taille :** M · **En parallèle de :** aucune (revient dans `manager.rs`)

**Files:**
- Create: `src-tauri/tests/table_actions.rs`
- Modify: `src-tauri/src/driver/ddl/table_action.rs`, `src-tauri/src/manager.rs`, `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`
- Test: `src-tauri/src/driver/ddl/table_action.rs` (tests), `src-tauri/src/manager.rs` (tests)

**Interfaces:**
- Consumes : `DdlContext`, `TableAction`, `apply_ddl` des trois drivers, la garde et le créneau de la Task 7.
- Produces :
  - `plan_table_action(ctx: &DdlContext, action: &TableAction) -> AppResult<DdlPlan>` : SQL du tableau « Vider et supprimer » de la spec §4 ; une vue ou une option que le moteur n'a pas → `Invalid` ; « Reset AUTOINCREMENT » SQLite seulement si `autoincrement_seq` existe.
  - `SessionManager::table_action_preview(workspace_id, obj, action) -> AppResult<StructurePreview>` et `table_action_apply(workspace_id, obj, action, confirmed) -> AppResult<StructureOutcome>` (même garde avant lecture, même créneau, même annulation, mêmes invalidations).
  - Commandes `table_action_preview` et `table_action_apply` (`generate_handler!`).

- [ ] **Step 1: Tests qui échouent** : unitaires `statements_per_dialect_and_option`, `unsupported_options_are_refused`, `sqlite_reset_autoincrement_only_with_a_sequence`, `table_action_on_prod_needs_confirmation` (manager, aucune lecture avant) ; intégration `pg_truncate_restart_identity_and_cascade`, `pg_drop_without_cascade_fails_when_referenced`, `mysql_truncate_and_drop` (MySQL et MariaDB), `sqlite_truncate_resets_autoincrement`, `drop_forgets_cached_metadata` (`table_info` → `NotFound`, catalogue sans la table).
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test table_actions` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(structure): truncate and drop table commands`

---

### Task 12: Brouillon de structure dans le store des modifications en attente

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 2, 3, 4, 5

**Files:**
- Create: `src/features/structure/draft.ts`, `src/features/structure/draft.test.ts`
- Modify: `src/stores/pendingChanges.ts`, `src/stores/pendingChanges.test.ts`, `src/features/grid/TableBottomBar.tsx`, `src/features/grid/TableBottomBar.test.tsx`, `src/features/grid/TableDataTab.tsx`, `src/features/grid/TableDataTab.test.tsx`, `src/lib/strings.ts`

**Interfaces:**
- Consumes : types et wrappers `ipc.structurePreview` / `ipc.structureApply` (Task 1) ; `capabilitiesOf`.
- Produces :
  - `draft.ts` (pur) : `interface StructureDraft { columns: Record<string, ColumnPatch> /* par nom actuel, prototype nul */; addedColumns: { tempId: string; column: NewColumn }[]; droppedColumns: Record<string, true>; addedIndexes: { tempId: string; index: NewIndex; nameTouched: boolean }[]; droppedIndexes: Record<string, true>; rename: string | null }`, `EMPTY_DRAFT`, `interface StructureEntry { id: string; op: AlterOp }` (ids `alterColumn:<nom>`, `addColumn:<tempId>`, `dropColumn:<nom>`, `addIndex:<tempId>`, `dropIndex:<nom>`, `renameTable`) ; `draftEntries(d)` (ordre : dropIndex, dropColumn, alterColumn, addColumn, addIndex, renameTable) ; `draftCount(d)` ; `patchColumn(d, original: ColumnInfo, patch)` (un attribut revenu à sa valeur chargée disparaît ; défauts `none` et `null` égaux à un défaut chargé `null`) ; `toggleDropColumn(d, name)` (supprimer jette le patch) ; `addColumn(d, dialect, existing: string[])` → `{ draft, tempId }` (nom `column_<n>` libre, type par défaut du dialecte, nullable, sans défaut) ; `updateAddedColumn`, `removeAddedColumn` ; `addIndex(d)` → `{ draft, tempId }`, `updateAddedIndex(d, tempId, patch, table)` (nom proposé par `defaultIndexName(table, columns, unique)` tant que `nameTouched` est faux), `toggleDropIndex` ; `renameTable(d, info, name)` (le nom d'origine efface le renommage) ; `revertEntry(d, id)` ; `columnNamesAfter(info, d): string[]`.
  - `pendingChanges.ts` : `PendingTab.structure: StructureDraft` ; `count` compte lignes + structure, nouveau `rowCount(tabId)`, et `guardPending` n'utilise que `rowCount` ; `editStructure(tabId, object, touched: string[], fn: (d: StructureDraft) => StructureDraft): boolean` (refusé pendant un commit, pour une autre table, ou si des changements de lignes existent : `refusal = strings.structureEdit.store.rowChangesFirst`) ; les mutations de lignes refusées tant qu'un brouillon existe (`structureChangesFirst`) ; `structureList(tabId): StructureEntry[]` ; `revertChange` connaît les ids de structure ; `commit` / `confirmCommit` aiguillent : `ipc.structureApply`, puis sur `ConfirmationRequired` `ipc.structurePreview` et `confirming[tabId] = { kind: "structure", workspaceId, object, entries, statements, flagged: <toutes les instructions> }` (`CommitConfirm` devient une union `kind: "rows" | "structure"`) ; succès : brouillon vidé, `applied`, `awaitingReload`, `epoch` comme pour les lignes, plus `revisions[tableKey(workspaceId, object)]++` et `structureCommits[tabId] = { seq, workspaceId, object, ops }` ; échec : brouillon gardé, erreur sur l'onglet (« Statement <n> failed: … ») ou sur l'opération refusée (« change <i>: … ») ; `committed > 0` sans `applied` : brouillon jeté, révision incrémentée, `strings.structureEdit.store.partiallyApplied(n)`.
  - `export const tableKey = (wsId: string, o: ObjectRef) => …` et `export function useTableRevision(wsId: string, o: ObjectRef): number`.
  - `TableBottomBar` : prop `add?: { label: string; hint: string; onClick: () => void; disabled: boolean; ref: RefObject<HTMLButtonElement | null> }` affichée quand `data` est nul (vues Structure et Index), au même endroit et avec le même style que `+ Row`.
  - `TableDataTab` : `+ Column` (vue Structure) et `+ Index` (vue Index) quand `capabilitiesOf(workspace).structureEditing` et que la table en est une ; `grid.addRow` lié pour ces vues ; les deux passent par `editStructure`.
  - `strings.ts` : bloc `structureEdit` avec `store` (Task 12), puis `changes` (Task 13), `columns` (Task 14), `indexes` (Task 15), chacun avec une clé de départ et un commentaire `// Task N`.

- [ ] **Step 1: Tests qui échouent.** `draft.test.ts` : `patch_back_to_original_drops_the_attribute`, `null_and_none_defaults_match_a_missing_default`, `drop_discards_the_patch_and_restore_comes_back_without_it`, `entries_in_canonical_order`, `revert_entry_by_id`, `added_column_names_are_unique`, `column_names_after_follow_renames_adds_and_drops`, `default_index_name_until_the_name_is_typed`. `pendingChanges.test.ts` : `structure_counts_in_count_not_in_the_row_guard`, `row_and_structure_changes_exclude_each_other`, `structure_commit_sends_ops_and_clears`, `structure_confirmation_previews_every_statement`, `confirm_resends_the_same_ops`, `refused_op_marks_its_entry`, `failure_keeps_the_draft`, `partial_outcome_discards_and_bumps_the_revision`, `discard_and_drop_forget_the_draft`, `success_bumps_the_revision_and_records_the_commit`. `TableBottomBar.test.tsx` : `structure_view_shows_the_add_button`. `TableDataTab.test.tsx` : `mod_i_adds_a_column_in_the_structure_view`, `no_add_button_without_the_capability_or_on_a_view`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm exec vitest run src/features/structure src/stores/pendingChanges.test.ts src/features/grid` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Aucune réécriture de la logique des lignes : le brouillon est un champ de plus de `PendingTab`, l'envoi est paramétré (lignes ou structure) dans `apply`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS, tests existants du store et de la barre d'outils inchangés.
- [ ] **Step 5: Commit** — `✨ feat(structure): structure drafts in the pending changes store`

---

### Task 13: Panneau des changements de structure et suites d'un commit

**Dépend de :** Task 12 · **Taille :** M · **En parallèle de :** Tasks 6, 7

**Files:**
- Create: `src/features/structure/StructureChangesPanel.tsx`, `src/features/structure/StructureChangesPanel.test.tsx`
- Modify: `src/features/grid/TableDataTab.tsx` (le panneau en bas de l'onglet, toutes vues), `src/features/grid/useTableInfo.ts` (recharge sur `useTableRevision`), `src/stores/workspaces.ts` (`retargetTable`, abonnement aux `structureCommits`), `src/stores/workspaces.test.ts`, `src/stores/gridViews.ts` (`followColumns`), `src/stores/gridViews.test.ts`, `src/lib/strings.ts` (`structureEdit.changes`), `src/features/workspace/WorkspaceView.pending.test.tsx`

**Interfaces:**
- Consumes : `structureList`, `revertChange`, `structureCommits`, `useTableRevision`, `tableKey`, `confirming` (Task 12) ; `ipc.structurePreview` ; `useChrome` (`previews`, `requestReload`) ; `useCatalog.refreshCatalog`.
- Produces :
  - `StructureChangesPanel({ workspaceId, tabId, object })` : rien quand le brouillon est vide ; sinon une ligne par entrée (badge, colonne ou index, attributs changés, Undo), le SQL du commit (aperçu demandé 200 ms après le dernier changement, réponses périmées ignorées, comme `useChangesPreview`), Copy, les notes (`tableRebuild`, `nonTransactional`, `notStrictSqlMode`, `indexesAffected` avec les noms) en phrases de `strings`, l'opération refusée marquée sur sa ligne, l'erreur de l'onglet en tête ; s'ouvre et prend le focus sur la demande Preview (`previews[tabId]`).
  - `useWorkspaces.retargetTable(wsId: string, from: ObjectRef, to: ObjectRef)` : onglets, titres, fil d'Ariane, session restaurée.
  - Abonnement à `structureCommits` (dans `workspaces.ts`, comme celui qui épingle l'onglet d'aperçu) : `RenameTable` → `retargetTable` et `requestReload(wsId)` ; toujours `refreshCatalog(wsId, schema)` et `useGridViews.followColumns(tabId, renames: Record<string, string>, dropped: string[])` (tri et filtres suivent un renommage, disparaissent avec une colonne supprimée).
  - `useTableInfo` recharge quand `useTableRevision(workspaceId, object)` change.

- [ ] **Step 1: Tests qui échouent** : `lists_changes_with_the_sql_of_the_commit` ; `refused_change_is_marked_on_its_line` ; `undo_removes_one_change` ; `notes_are_explained` ; `copy_sql` ; `preview_request_opens_and_focuses_the_panel` ; `confirmation_lists_every_statement` (connexion `prod` : `ConfirmRunDialog` montre toutes les instructions du commit, Run renvoie les mêmes opérations confirmées) ; `rename_retargets_tabs_and_reloads_the_sidebar` ; `sort_and_filters_follow_renames_and_drops` ; `grid_reloads_table_info_after_a_structure_commit` ; `ctrl_s_commits_structure_changes` (dans `WorkspaceView.pending.test.tsx`).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm exec vitest run src/features/structure src/stores src/features/workspace/WorkspaceView.pending.test.tsx` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(structure): structure changes panel and what follows a commit`

---

### Task 14: Vue Structure — colonnes et nom de table éditables

**Dépend de :** Task 13 · **Taille :** M · **En parallèle de :** Tasks 8, 9, 10, 15

**Files:**
- Create: `src/features/structure/ColumnsEditor.tsx`, `src/features/structure/ColumnsEditor.test.tsx`, `src/features/structure/dataTypes.ts`, `src/features/structure/dataTypes.test.ts`
- Modify: `src/features/structure/StructureTab.tsx`, `src/features/structure/StructureTab.test.tsx`, `src/features/structure/tableStyles.tsx` (classes des fonds en attente), `src/lib/strings.ts` (`structureEdit.columns`)

**Interfaces:**
- Consumes : `editStructure`, `patchColumn`, `toggleDropColumn`, `updateAddedColumn`, `renameTable`, `useTableRevision`, l'état verrouillé du store (Task 12) ; `capabilitiesOf` ; actions `grid.setValue`, `grid.deleteRows` ; jetons `bg-pending-edit`, `bg-pending-insert`, `bg-pending-delete`.
- Produces :
  - `dataTypes(dialect: Dialect): string[]` (types courants du moteur, suggestions seulement) et `newColumnType(dialect)`.
  - `ColumnsEditor({ workspaceId, tabId, object, info, dialect, editable })` : `role="grid"` à tabulation itinérante ; colonnes Name, Type, Nullable, Default, Extra, Comment (sans Comment sur SQLite) ; `Enter` / `F2` / double-clic éditent, `Enter` valide, `Escape` annule ; `Space` coche Nullable ; `Alt+Enter` ouvre le menu de la cellule (types ; No default, NULL, Empty string, `CURRENT_TIMESTAMP`) ; `Delete` / `grid.deleteRows` / menu contextuel suppriment ou rétablissent ; colonne de PK non supprimable et colonne générée sans type ni défaut éditables (raison par `tip()`, `softDisabled`) ; une colonne ajoutée prend le focus en édition de son nom ; fonds en attente ; rien d'éditable pendant un commit.
  - `StructureTab` : champ « Table name » (vue éditable seulement), l'éditeur quand `structureEditing` et `info.kind === "table"`, sinon le tableau actuel (une vue dit qu'elle n'est pas éditable) ; recharge sur `useTableRevision`.

- [ ] **Step 1: Tests qui échouent** : `edits_a_type_and_shows_it_pending` ; `back_to_the_original_value_drops_the_change` ; `default_menu_sets_null_empty_and_current_timestamp` ; `nullable_toggles_with_space` ; `added_column_opens_its_name` ; `delete_key_toggles_the_drop` ; `primary_key_column_cannot_be_dropped` ; `generated_column_type_is_read_only` ; `comment_column_hidden_on_sqlite` ; `arrow_keys_move_between_cells` ; `table_name_field_records_a_rename` ; `view_and_missing_capability_stay_read_only` ; `refused_while_row_changes_are_pending` ; `reloads_on_revision` ; `dataTypes` : `every_dialect_has_suggestions`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm exec vitest run src/features/structure` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; « Manual check (for a human) » dans la PR : sur la connexion de démo PostgreSQL, ajouter une colonne `note text`, élargir un `varchar`, rendre une colonne `NOT NULL`, lire l'aperçu, `Ctrl+S`, voir la grille avec la nouvelle colonne.
- [ ] **Step 5: Commit** — `✨ feat(structure): edit columns and the table name in the Structure view`

---

### Task 15: Vue Index — ajouter et supprimer des index

**Dépend de :** Task 13 · **Taille :** S · **En parallèle de :** Tasks 8, 9, 10, 14

**Files:**
- Modify: `src/features/structure/IndexView.tsx`, `src/features/structure/IndexView.test.tsx`, `src/lib/strings.ts` (`structureEdit.indexes`)

**Interfaces:**
- Consumes : `editStructure`, `addIndex`, `updateAddedIndex`, `toggleDropIndex`, `columnNamesAfter`, `useTableRevision` (Task 12) ; `capabilitiesOf`.
- Produces : `IndexView` éditable quand `structureEditing` et `info.kind === "table"` : index existants supprimables ou rétablis (`Delete`, `grid.deleteRows`, menu ; primaire et `sqlite_autoindex_…` non supprimables, raison par `tip()`) ; index ajoutés en lignes éditables (Name, Columns en texte séparé par des virgules, Unique) ; une colonne inconnue de `columnNamesAfter` est signalée sous le champ et l'entrée n'est pas mise à jour ; nom proposé jusqu'à ce qu'il soit tapé ; recharge sur `useTableRevision`.

- [ ] **Step 1: Tests qui échouent** : `add_index_with_columns_and_unique` ; `unknown_column_is_flagged` ; `default_name_follows_columns_until_typed` ; `drop_and_restore_an_index` ; `primary_and_autoindex_cannot_be_dropped` ; `read_only_without_capability` ; `reloads_on_revision`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm exec vitest run src/features/structure/IndexView.test.tsx` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; « Manual check (for a human) » : ajouter un index unique sur deux colonnes, puis le supprimer, sur MySQL et SQLite.
- [ ] **Step 5: Commit** — `✨ feat(structure): add and drop indexes in the Index view`

---

### Task 16: Barre latérale — Truncate… et Drop…

**Dépend de :** Task 11 · **Taille :** M · **En parallèle de :** aucune (vague 6)

**Files:**
- Create: `src/features/structure/TableActionDialog.tsx`, `src/features/structure/TableActionDialog.test.tsx`
- Modify: `src/features/workspace/ObjectSidebar.tsx`, `src/features/workspace/ObjectSidebar.test.tsx`, `src/stores/workspaces.ts` (`closeTableTabs`), `src/stores/workspaces.test.ts`, `src/lib/strings.ts` (bloc `tableActions` après `sidebar`)

**Interfaces:**
- Consumes : `ipc.tableActionPreview`, `ipc.tableActionApply`, `ipc.changesCancel` ; `usePendingChanges.count` ; `useLiveEnv`, `ENV_BG` ; `useChrome.requestReload` ; `useCatalog.refreshCatalog`.
- Produces :
  - Menu d'une **table** (pas d'une vue ni d'une routine) : « Truncate… » et « Drop… », seulement avec `structureEditing`.
  - `TableActionDialog({ workspaceId, object, kind: "truncate" | "drop", dialect, onClose })` : options du moteur (PostgreSQL : Cascade, Restart identity / Cascade ; SQLite : Reset AUTOINCREMENT ; MySQL / MariaDB : aucune) ; SQL exact (`tableActionPreview`, redemandé à chaque option) ; nom et tag de la connexion ; `Run` (`bg-danger-strong` + `text-danger-contrast`) → `tableActionApply(…, confirmed: true)` ; pendant l'exécution, `Cancel` → `changesCancel` ; une erreur reste affichée dans la boîte ; refus, avec la raison, quand un onglet de la table a des changements en attente ; `Escape` ferme, focus piégé et rendu comme `ConfirmRunDialog`.
  - Après un succès : `drop` → `closeTableTabs(wsId, object)` ; `truncate` → `requestReload` de chaque onglet de la table ; dans les deux cas `requestReload(wsId)` et `refreshCatalog`.

- [ ] **Step 1: Tests qui échouent** : `menu_offers_truncate_and_drop_for_tables_with_the_capability` ; `options_follow_the_dialect` ; `shows_the_exact_sql_and_updates_with_options` ; `run_is_confirmed_and_drop_closes_the_table_tabs` ; `truncate_reloads_open_tabs` ; `refused_while_a_tab_of_the_table_has_changes` ; `cancel_while_running` ; `error_keeps_the_dialog_and_the_tabs` ; `escape_closes_and_focus_stays_inside`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm exec vitest run src/features/structure/TableActionDialog.test.tsx src/features/workspace/ObjectSidebar.test.tsx` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; « Manual check (for a human) » : vider puis supprimer une table de démo sur PostgreSQL (avec Restart identity), et sur une connexion taguée `prod`.
- [ ] **Step 5: Commit** — `✨ feat(structure): truncate and drop a table from the sidebar`

---

### Task 17: Documentation, vérification manuelle, suites

**Dépend de :** Tasks 1 à 16 · **Taille :** S · **En parallèle de :** aucune

**Files:**
- Create: `docs/notes/structure-01-manual-check.md`, `docs/notes/structure-01-followups.md`
- Modify: `README.md` (section « Structure editing » : gestes, moteurs, PostgreSQL sans `USING`, MySQL en une instruction, reconstruction SQLite, borne de verrou), `CLAUDE.md` (carte : la spec), `src-tauri/CLAUDE.md` (module `driver/ddl/`, `Session::ddl_context` / `apply_ddl`, règle « tout chemin d'écriture DDL passe par la garde du safe mode »), `src/CLAUDE.md` (vues Structure et Index éditables, brouillon dans `pendingChanges`), `docs/superpowers/specs/2026-12-08-tablemax-structure-editing-design.md` (amendement daté : ce qui a été livré, écarts)

**Interfaces:**
- Consumes : tout ce qui précède.
- Produces : la documentation ; `structure-01-manual-check.md` (par moteur : PostgreSQL, MySQL, MariaDB, fichier SQLite — chaque geste du §3 de la spec, l'aperçu, `Ctrl+S`, Discard, une connexion `prod`, une attente de verrou provoquée par une transaction ouverte dans un onglet SQL, l'annulation d'un `ALTER` long, une reconstruction SQLite avec clé étrangère) ; `structure-01-followups.md` (ce qui a été remarqué et reporté, avec l'étape de la feuille de route visée).

- [ ] **Step 1: Écrire** les documents ; la section du README ne cite que des raccourcis du registre (`src/lib/readmeShortcuts.test.ts` le vérifie).
- [ ] **Step 2: Vérifier** — Run: `pnpm test && pnpm lint && bash scripts/check-no-secrets.sh` → Expected: PASS.
- [ ] **Step 3: Commit** — `📝 docs(structure): structure editing in the README, rules and manual check`
