# TableMax — SQL Server étape 1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ajouter SQL Server comme driver SQL de TableMax : connexion par login SQL (TLS, SSH), bases et schémas, grille complète avec édition, éditeur T-SQL (lots `GO`, plusieurs jeux de résultats, annulation par attention), structure en lecture seule avec DDL, safe mode T-SQL, pile de test et CI — avec les mêmes gestes et garanties que PostgreSQL.

**Architecture:** Backend : un dialecte de plus, `Dialect::SqlServer`, dans les générateurs partagés (`driver/sql.rs`, `query.rs`, `dml.rs`, `safety.rs`) ; un driver `driver/sqlserver/` sur `tiberius-ng` qui implémente `SessionBase` + `Session` et prend son flux de la route de la connexion (`relay::Route`, #151) ; le `SessionManager` le sert tel quel (secrets, tunnel, annulation, safe mode). `StatementOutcome` gagne `more` et `sets_dropped` pour les lots à plusieurs jeux de résultats (déjà sur `main` par #519 ; amendement 2026-12-09, Task 9). Frontend : le dialecte `"sqlServer"` dans les miroirs (`sqlIdent.ts`, complétion, formatage), un découpeur T-SQL (`GO`, `;`, blocs), le formulaire de connexion derrière le drapeau expérimental.

**Tech Stack:** Rust `tiberius-ng` 0.13.2 (importé `tiberius`, feature `rustls-no-provider`, fournisseur `ring`), `tokio-util` 0.7 (`compat`) ; frontend `@codemirror/lang-sql` (`MSSQL`) et `sql-formatter` (`transactsql`), déjà en dépendances ; image Docker `mcr.microsoft.com/mssql/server:2022-latest`.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-sqlserver-design.md` (§3 objectifs, §4 T-SQL produit / TLS / safe mode, §5 non- et anti-objectifs, §6 décisions) · epic #5 · dépend de #151 (pas de relais local derrière SSH) pour la Task 8.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, jetons de couleur, anneau de focus, I/O asynchrones et annulables, `AppResult`, secrets seulement dans le trousseau, capabilities Tauri `core:default`, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`). Aucune commande Tauri nouvelle dans ce plan.
- **Crate** : `tiberius = { package = "tiberius-ng", version = "0.13.2", default-features = false, features = ["tds73", "rustls-no-provider"] }` et `tokio-util = { version = "0.7", features = ["compat"] }`. Après chaque changement de dépendances : `grep -c aws-lc src-tauri/Cargo.lock` affiche `0` ; `cargo tree --manifest-path src-tauri/Cargo.toml -i openssl` et `-i native-tls` ne trouvent rien. `tls::install_crypto_provider()` est appelé avant chaque connexion SQL Server.
- **Fil** : `DriverKind::SqlServer` ↔ `"sqlServer"`, `Dialect::SqlServer` ↔ `"sqlServer"`, `AppFlags.sqlserver`, `StatementOutcome.more` ↔ `more` et `StatementOutcome.sets_dropped` ↔ `setsDropped` (absents quand vides ou nuls ; amendement 2026-12-09 : noms livrés par #519, le plan disait `more_results` ↔ `moreResults`). Ces noms sont fixés ici : les tâches Rust et TypeScript peuvent avancer en parallèle.
- **Drapeau expérimental** jusqu'à la Task 14 : SQL Server n'existe pour l'utilisateur que si `TABLEMAX_EXPERIMENTAL` contient `sqlserver` (liste séparée par des virgules, `flags.rs`). Sans lui le formulaire ne le propose pas et le backend refuse d'enregistrer, de tester ou d'ouvrir une connexion SQL Server (`Invalid`, « SQL Server support is experimental… »).
- **T-SQL de la grille** (spec §4) : identifiants `[x]` (`]` doublé) ; paramètres `@P1…` dans l'ordre du texte, liés en `nvarchar` / `varbinary`, sans `CAST` ; page `ORDER BY … OFFSET m ROWS FETCH NEXT n ROWS ONLY` (`ORDER BY (SELECT NULL)` sans tri ni clé) ; compte filtré `SELECT COUNT_BIG(*) FROM (SELECT TOP (cap) 1 AS x FROM t WHERE …) AS t` ; `LIKE … ESCAPE '!'` avec `!`, `%`, `_` et `[` échappés ; littéraux d'aperçu `N'…'`, `0x…`, booléens `1` / `0`.
- **Écriture** (`Session::apply`) : `SET NOCOUNT OFF; SET XACT_ABORT ON; SET LOCK_TIMEOUT <dml::apply_lock_timeout_secs() × 1000>; BEGIN TRANSACTION`, une requête par changement (compte retenu = le dernier renvoyé pour la requête), `COMMIT TRANSACTION` ; sinon `IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION`. Une valeur pour une colonne d'identité est refusée avant l'envoi.
- **Dates** : la connexion de navigation passe `SET DATEFORMAT ymd` une fois, avant sa première instruction de grille (`Session::query`, `query_full`, `apply`) ; jamais dans `Session::execute` (onglets SQL).
- **Annulation** : signal d'attention sur la connexion de la session (`Client::cancel_query`), jamais une seconde connexion ; un identifiant par appel ; accusé attendu 5 s au plus, sinon session perdue. Toute requête du driver (catalogue compris) passe par le même enveloppement annulable.
- **TLS** (spec §4) : `disable` → `EncryptionLevel::Off` + `trust_cert()` ; `prefer` → `On` + `trust_cert()` ; `require` → `Required` + `trust_cert()` ; `verifyFull` → `Required` + racines du système ou le seul fichier CA (un certificat, `.pem` / `.crt` / `.der`), `tls_crypto_provider(ring, [TLS 1.2])`. Jamais `NotSupported`. Pas de `verifyCa`, pas de certificat client.
- **Flux** : `ConnectParams::route()` puis `Route::connect()` (#151), adapté par `tokio_util::compat` ; sans route (pas de tunnel, pas de compteur), une `Route` directe avec un `Traffic` neuf. Le driver n'appelle jamais `TcpStream::connect` lui-même et n'ouvre aucun écouteur.
- **Versions** : refus en dessous de SQL Server 2012 (majeure 11) ; requêtes de catalogue compatibles 2012 et Azure SQL Database (pas de `STRING_AGG`, `TRIM`, `DROP … IF EXISTS`, `CREATE OR ALTER` dans le code du driver).
- **`match` sur `Dialect`** : un `match` exhaustif ajouté par un autre plan (import / export, édition de structure) reçoit un bras `SqlServer` qui refuse (`Invalid`, « … is not available for SQL Server yet »). Une capacité ajoutée par un autre plan vaut `false` pour SQL Server.
- **Chaînes** : la Task 3 crée dans `strings.ts` le bloc `sqlServer: { editor: {}, form: {} }`, chaque sous-objet précédé d'un commentaire `// Task 6` / `// Task 7` ; la Task 9 écrit les siennes dans `query`. Chaque tâche n'ajoute des clés que dans le sien.
- **Pile de test** : service `mssql` (profil compose `sqlserver`, port hôte `${TABLEMAX_TEST_MSSQL_PORT:-14331}`), démarré par `scripts/test-dbs.sh up` seulement avec `TABLEMAX_TEST_SQLSERVER=1`, toujours en CI. Login `sa` / `Tablemax-test-1` (faux, documenté), login `reader` / `Tablemax-test-1` (`db_datareader` sur `tablemax_test` seulement). Variables : `TABLEMAX_TEST_MSSQL_URLS`, `TABLEMAX_TEST_MSSQL_READER_URL`. Les tests SQL Server sont dans `src-tauri/tests/sqlserver_*.rs` ; ils commencent par `let Some(urls) = common::mssql_urls() else { return };` (saut avec message en local, échec si `CI` est défini). Chaque test qui écrit crée son schéma `t_<aléatoire>` dans `tablemax_test` et le supprime à la fin.

## Review Focus

1. **Aucune instruction T-SQL d'écriture prise pour une lecture** : instructions sans `;` (`select 1 drop table t`), lots avec `DECLARE`, indications de verrou, `OPENQUERY`, `SELECT … INTO`, commentaires imbriqués, noms entre crochets → tests `sql_server_statement_words_anywhere_are_writes`, `sql_server_nested_comments_and_brackets` (Task 5) et `sql_tab_declare_batch_needs_confirmation_on_prod` (Task 13).
2. **Pas d'`aws-lc`, pas d'OpenSSL, pas de mot de passe en clair** : graphe de dépendances (Task 8, étape 4), `disable` chiffre le login → test `disable_still_encrypts_the_login` (Task 8) ; erreurs sans mot de passe → `wrong_password_is_auth_error` (Task 8).
3. **Annulation par attention** : pendant un `WAITFOR`, pendant la lecture d'un gros résultat, pendant un Commit ; une annulation sans appel en cours ne touche pas le suivant → tests `cancel_waitfor_returns_within_a_second`, `cancel_while_streaming_rows`, `stale_cancel_is_ignored` (Task 10), `cancel_during_apply_rolls_back`, `grid_page_blocked_by_a_lock_is_cancellable` (Task 13).
4. **Une modification touche exactement la ligne affichée** : triggers qui ajoutent des comptes, option serveur `NOCOUNT`, texte trop long, identité → tests `trigger_counts_do_not_break_expect_one`, `nocount_session_does_not_break_edits`, `string_too_long_is_an_error_not_truncated` (Task 13), `identity_value_is_refused` (Task 1).
5. **Filtres justes** : `[` dans « contient », dates sous un login `dmy`, recherche sur toutes les colonnes avec des dates → tests `sql_server_contains_escapes_brackets` (Task 1), `iso_dates_read_the_same_under_a_french_login` (Task 10), `filters_through_the_builders` (Task 13).
6. **Lots `GO` et instructions** : `GO` ni dans une chaîne, ni entre crochets, ni dans un commentaire ; définition de module non coupée ; `DECLARE` + `SELECT` dans un lot ; plusieurs jeux de résultats → tests `go_separates_batches_only_on_its_own_line`, `module_definition_runs_to_the_batch_end` (Task 6), `batch_returns_every_result_set` (Task 10), `one_tab_per_result_set` (Task 9 ; sur `main` : « each set of a CALL has its own tab… » et « a GO batch with three SELECTs is one statement… » de `ResultsPanel.sets.test.tsx`).
7. **Les autres moteurs ne bougent pas** : suites existantes vertes sans modification de leurs attentes (Tasks 1, 4, 9).

## Ordre et parallélisme

| Vague | Tâches (en parallèle dans une vague) | Pourquoi ensemble |
|---|---|---|
| 1 | Tasks 1, 2, 3 | Fichiers disjoints : générateurs Rust (`driver/mod.rs` pour l'enum `Dialect`, `sql.rs`, `query.rs`, `dml.rs`, `safety.rs`) ; pile de test (compose, scripts, CI, `tests/common`) ; contrat TypeScript (aucun fichier Rust). |
| 2 | Tasks 4, 5, 6, 7 | `driver/mod.rs` + `flags.rs` + `tls.rs` + `manager.rs` + `driver/sqlserver/mod.rs` ; `safety.rs` ; `splitStatements.ts` + `sqlLexer.ts` + `autoLimit.ts` + `QueryTab.tsx` ; formulaire, tuile, jetons. `strings.ts` : blocs séparés. |
| 3 | Tasks 8, 9 | `Cargo.toml` / `Cargo.lock` + `driver/sqlserver/*` + `tests/common` + `tests/sqlserver_driver.rs` ; `driver/mod.rs` (`StatementOutcome`) + les trois autres drivers + `manager.rs` + résultats côté interface. |
| 4 | Tasks 10, 11 | `driver/sqlserver/{conn,exec,value}.rs` ; `driver/sqlserver/meta.rs` (la Task 8 a posé les délégations dans `mod.rs`). |
| 5 | Tasks 12, 13 | `driver/sqlserver/ddl.rs` ; `driver/sqlserver/apply.rs` + tests de grille et de workspace. |
| 6 | Task 14 | Documentation, démo, retrait du drapeau. |

Séquentiel strict : 1 → 4, 5 ; 3 → 6, 7, 9 ; 2, 4, #151 → 8 ; 4 → 9 ; 5, 8, 9 → 10 ; 8 → 11 → 12 ; 5, 10, 11 → 13 ; tout → 14.

---

### Task 1: Dialecte T-SQL — instructions de la grille et de l'aperçu

**Dépend de :** — · **Taille :** M · **En parallèle de :** Tasks 2, 3

**Files:**
- Modify: `src-tauri/src/driver/mod.rs` (variante `Dialect::SqlServer`, rien d'autre), `src-tauri/src/driver/sql.rs`, `src-tauri/src/driver/query.rs`, `src-tauri/src/driver/dml.rs`, `src-tauri/src/safety.rs` (bras provisoire)
- Test: `src-tauri/src/driver/sql.rs`, `src-tauri/src/driver/query.rs`, `src-tauri/src/driver/dml.rs`, `src-tauri/src/safety.rs` (modules `tests`)

**Interfaces:**
- Produces (Rust) :
  - `Dialect::SqlServer` (sérialisé `"sqlServer"`). Aucun `DriverKind` ne le rend encore (Task 4).
  - `sql::quote_ident(SqlServer, "we]ird")` → `[we]]ird]` ; `qualified` → `[s].[t]`.
  - `query.rs` : `Builder` numérote `@P1…` ; `typed` / `text` = le paramètre seul ; `contains_pattern` → `N'%' + @Pn + N'%'` avec `[` échappé en plus (`![`) ; `as_text(quoted, base_type)` (nouveau paramètre, ignoré par les autres dialectes) → `CONVERT(nvarchar(max), c, 121)` pour `date`, `time`, `datetime`, `datetime2`, `smalldatetime`, `datetimeoffset`, sinon `CAST(c AS nvarchar(max))` ; `display_literal` → `N'…'`, `0x…` ; `is_binary(SqlServer, _)` vrai pour `binary`, `varbinary`, `image`, `timestamp`, `rowversion`, `geography`, `geometry`, `hierarchyid` ; `build_page` → `ORDER BY … OFFSET m ROWS FETCH NEXT n ROWS ONLY` (`ORDER BY (SELECT NULL)` sans ordre) ; `build_filtered_count` → `SELECT COUNT_BIG(*) FROM (SELECT TOP (cap) 1 AS x FROM … WHERE …) AS t`.
  - `dml.rs` : insertion sans colonne → `INSERT INTO t DEFAULT VALUES` ; `build_cell_size` → `DATALENGTH(c)` ; `render_preview` lit `@P<n>` (chiffres pris en entier : `@P10` n'est pas `@P1` suivi de `0`), recopie `[…]` (avec `]]`) tel quel, écrit `N'…'` et `0x…` ; sur SQL Server, une valeur `Text` pour une colonne `auto_increment` (insertion ou mise à jour) → `Invalid` « <col> is an identity column: SQL Server generates its value » ; `suggests_schema_change` reconnaît « invalid column name » et « invalid object name ».
  - `safety.rs` : `classify(Dialect::SqlServer, _)` rend toujours `Write` (provisoire, sûr ; remplacé par la Task 5).

- [ ] **Step 1: Tests qui échouent.** `quote_ident_brackets_for_sql_server` ; `sql_server_page_uses_offset_fetch` (avec clé, avec tri + clé en départage, sans clé ni tri → `ORDER BY (SELECT NULL)`) ; `sql_server_filtered_count_uses_top` ; `sql_server_placeholders_are_numbered` (douze filtres : `@P1` à `@P12` dans l'ordre du texte) ; `sql_server_contains_escapes_brackets` (`a[b%_!` → motif lié `a![b!%!_!!`) ; `sql_server_any_column_casts_and_formats_dates` ; `sql_server_where_preview_writes_n_literals` (`it's` → `N'it''s'`, octets → `0x0aff`, `\` laissé tel quel) ; `sql_server_insert_default_values` ; `sql_server_cell_size_uses_datalength` ; `sql_server_render_preview_reads_two_digit_placeholders` (`@P10` et `@P1` dans la même instruction, crochets et `N'` recopiés) ; `identity_value_is_refused` (`Text` refusé, `Default` accepté, PostgreSQL et MySQL inchangés) ; `sql_server_binary_types` ; `schema_change_hints_cover_sql_server` (« Invalid column name 'x'. », « Invalid object name 'dbo.t'. ») ; `sql_server_is_write_until_classified`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib -- driver:: safety::` → Expected: FAIL sur les nouveaux tests (et compilation tant que la variante manque).
- [ ] **Step 3: Implémenter.** Ajouter chaque bras `SqlServer` aux `match` existants ; ne changer aucune sortie des autres dialectes (leurs tests restent tels quels).
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS, aucun test existant modifié.
- [ ] **Step 5: Commit** — `✨ feat(sqlserver): T-SQL dialect for grid pages, filters, counts, edits and previews`

---

### Task 2: Pile de test SQL Server à la demande (local) et en CI

**Dépend de :** — · **Taille :** M · **En parallèle de :** Tasks 1, 3

**Files:**
- Create: `tests/docker/mssql.conf` (ou `tests/docker/mssql-entry.sh` qui l'écrit), `tests/docker/mssql-init.sql`, `src-tauri/tests/sqlserver_stack.rs`
- Modify: `docker-compose.test.yml` (service `mssql`), `scripts/test-dbs.sh`, `scripts/test-secrets.sh` (SAN `mssql`), `.github/workflows/ci.yml` (job `backend`), `src-tauri/tests/common/mod.rs`, `README.md` (« Two worktrees side by side », pile de test), `CLAUDE.md` (mots de passe de test documentés), `src-tauri/CLAUDE.md` (variables `TABLEMAX_TEST_MSSQL_*` et règle de saut)

**Interfaces:**
- Produces :
  - Service `mssql` : image `mcr.microsoft.com/mssql/server:2022-latest`, `platform: linux/amd64`, `profiles: ["sqlserver"]`, `ACCEPT_EULA=Y`, `MSSQL_PID=Developer`, `MSSQL_SA_PASSWORD=Tablemax-test-1`, TLS avec `/tls/server.pem` et `/tls/server.key` (`forceencryption = 0`, TLS 1.2), port `127.0.0.1:${TABLEMAX_TEST_MSSQL_PORT:-14331}:1433`, healthcheck `/opt/mssql-tools18/bin/sqlcmd -C -S localhost -U sa -P … -Q "SELECT 1" -b`, joignable par le sshd de test comme `mssql:1433`.
  - `mssql-init.sql` (idempotent, lancé par `test-dbs.sh up` avec `sqlcmd -C -b -i`) : bases `tablemax_test` et `tablemax_other` ; dans `tablemax_test`, schéma `fixture` avec les tables `customers` et `orders` (clé primaire, clé étrangère), la vue `paid_orders`, la procédure `p_orders` et la fonction `f_total` ; login `reader` (`db_datareader` sur `tablemax_test` seulement).
  - `scripts/test-dbs.sh` : `TABLEMAX_TEST_MSSQL_PORT` (défaut 14331) ; avec `TABLEMAX_TEST_SQLSERVER=1`, `up` ajoute `--profile sqlserver` puis lance l'init ; `down` passe toujours `--profile sqlserver` ; `env` écrit `TABLEMAX_TEST_MSSQL_URLS=sqlserver://sa:Tablemax-test-1@127.0.0.1:<port>/tablemax_test` et `TABLEMAX_TEST_MSSQL_READER_URL=…reader…` seulement quand SQL Server est demandé, et `TABLEMAX_EXPERIMENTAL=mongodb,sqlserver`.
  - CI (`backend`) : `TABLEMAX_TEST_SQLSERVER: "1"`, `TABLEMAX_TEST_MSSQL_PORT: "14331"`.
  - `tests/common/mod.rs` : `pub fn urls_or_skip(var: &str, raw: Option<&str>, ci: bool) -> Option<Vec<String>>` (variable absente : `None` et un message `eprintln!` en local, `panic!` avec l'indication `TABLEMAX_TEST_SQLSERVER=1` quand `ci`) ; `pub fn mssql_urls() -> Option<Vec<String>>` ; `pub fn mssql_reader_url() -> Option<String>`.

- [ ] **Step 1: Tests qui échouent** (`tests/sqlserver_stack.rs`, sans base) : `skips_locally_without_the_variable` ; `fails_in_ci_without_the_variable` (`#[should_panic]`) ; `splits_and_trims_urls`. Run: `cargo test --manifest-path src-tauri/Cargo.toml --test sqlserver_stack` → Expected: FAIL (fonctions absentes).
- [ ] **Step 2: Pile.** Service, init, scripts, SAN (le certificat serveur est réémis si son SAN n'a pas `mssql`, comme pour `mongo7`), CI. Run: `TABLEMAX_TEST_SQLSERVER=1 bash scripts/test-dbs.sh up && TABLEMAX_TEST_SQLSERVER=1 bash scripts/test-dbs.sh env | grep MSSQL` → Expected: services sains, deux variables `TABLEMAX_TEST_MSSQL_*` ; `docker compose -p tablemax-test -f docker-compose.test.yml exec -T mssql /opt/mssql-tools18/bin/sqlcmd -C -S localhost -U reader -P Tablemax-test-1 -d tablemax_test -Q "SELECT COUNT(*) FROM fixture.orders" -b` → un nombre. Sans la variable : aucun conteneur `mssql`, aucune variable `MSSQL`.
- [ ] **Step 3: Implémenter** les helpers de `tests/common`.
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --test sqlserver_stack && pnpm test:rust && bash scripts/check-no-secrets.sh` → Expected: PASS (la pile par défaut ne démarre pas SQL Server) ; la CI démarre `mssql`.
- [ ] **Step 5: Commit** — `✅ test(sqlserver): opt-in SQL Server 2022 test service, seed and CI wiring`

---

### Task 3: Contrat frontend — dialecte et driver `sqlServer`

**Dépend de :** — · **Taille :** M · **En parallèle de :** Tasks 1, 2

**Files:**
- Modify: `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/sqlIdent.ts` (+ test), `src/lib/copyFormats.ts` (+ test), `src/lib/ssl.ts` (+ test), `src/lib/connectionUrl.ts` (+ test), `src/features/connections/connectionDraft.ts` (+ test), `src/stores/workspaces.ts` (+ test), `src/features/editor/SqlEditor.tsx`, `src/features/editor/completion.ts` (+ test), `src/features/workspace/ObjectSidebar.tsx` (+ test), `src/features/editor/QueryTab.tsx` (+ test), `src/features/grid/TableDataTab.tsx` (+ test), `src/lib/strings.ts`

**Interfaces:**
- Produces (TS) :
  - `DriverKind` et `Dialect` gagnent `"sqlServer"` ; `AppFlags.sqlserver: boolean`.
  - `quoteIdent("sqlServer", "a]b")` → `[a]]b]` ; `quoteString("sqlServer", "it's")` → `N'it''s'` (pas d'échappement `\`) ; `bytesLiteral("sqlServer", "0aff")` → `0x0aff` ; `RESERVED.sqlServer` = les mots réservés de T-SQL (liste de la documentation Microsoft) ; copie `INSERT` : booléens `1` / `0`.
  - `sslModesFor("sqlServer")` → `disable`, `prefer`, `require`, `verifyFull`.
  - URL : schéma `sqlserver` à l'export ; `sqlserver` et `mssql` à l'import ; port par défaut 1433 (`connectionUrl.ts` et `connectionDraft.ts`).
  - `sqlCapabilities("sqlServer")` : comme PostgreSQL (`databaseSwitch: true`, `throughput: true`) ; `defaultSchema("sqlServer", …)` → `dbo`, sinon le premier.
  - Éditeur : `DIALECTS.sqlServer = MSSQL`, `FORMAT_LANGUAGE.sqlServer = "transactsql"`, `LANG.sqlServer = MSSQL` (complétion).
  - Barre latérale : « SELECT les 100 premières lignes » → `SELECT TOP 100 * FROM [s].[t];` sur SQL Server (fonction `firstRowsSql(dialect, schema, name, n)` dans `sqlIdent.ts`).
  - `QueryTab` : un onglet garde la base de sa session quand `capabilitiesOf(workspace).databaseSwitch` (et non plus `dialect === "postgres"`).
  - `TableDataTab` : pas de « = valeur » sur SQL Server pour `text`, `ntext`, `image`, `xml` (pas d'opérateur `=`).
  - `strings.driver.sqlServer = "SQL Server"` ; bloc `strings.sqlServer = { // Task 6 editor: {}, // Task 7 form: {} }`.

- [ ] **Step 1: Tests qui échouent** : `sql_server_shapes` (`types.shape.test.ts`) ; `quotes_sql_server_identifiers_and_literals` ; `sql_server_reserved_words_are_quoted` (`[order]`, `[user]`, `name` nu) ; `insert_copy_in_t_sql` ; `sql_server_ssl_modes` ; `parses_and_writes_sqlserver_urls` (`mssql://u@h/db` → `sqlServer`, port 1433, `sslmode` relu) ; `default_port_1433` ; `sql_server_capabilities_and_dbo_default` ; `first_rows_uses_top_on_sql_server` ; `tab_keeps_its_database_when_the_workspace_switches` (SQL Server) ; `no_equals_filter_on_ntext`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/lib src/stores src/features/editor src/features/workspace src/features/grid` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Aucun écran ne montre encore SQL Server (Task 7).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm exec tsc --noEmit` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(sqlserver): sqlServer dialect and driver kind in the frontend contract`

---

### Task 4: Contrat backend — driver `SqlServer`, capacités, drapeau, contrôles

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 5, 6, 7

**Files:**
- Create: `src-tauri/src/driver/sqlserver/mod.rs` (point d'entrée provisoire)
- Modify: `src-tauri/src/driver/mod.rs` (`DriverKind::SqlServer`, `dialect()`, `capabilities`, `pub mod sqlserver;`, bras de `connect`), `src-tauri/src/flags.rs`, `src-tauri/src/driver/tls.rs` (`ssl_modes_for`), `src-tauri/src/manager.rs`
- Test: `src-tauri/src/driver/mod.rs`, `src-tauri/src/flags.rs`, `src-tauri/src/driver/tls.rs`, `src-tauri/src/manager.rs` (modules `tests`)

**Interfaces:**
- Consumes : `Dialect::SqlServer` (Task 1).
- Produces (Rust) :
  - `DriverKind::SqlServer` (fil `"sqlServer"`), `dialect()` → `Some(Dialect::SqlServer)` ; `capabilities(SqlServer)` = celles de PostgreSQL (`database_switch: true`, `throughput: true`), toute capacité ajoutée par un autre plan à `false`.
  - `flags.rs` : `pub fn ensure_sqlserver_enabled(enabled: bool) -> AppResult<()>` (`Invalid`, « SQL Server support is experimental and switched off; set TABLEMAX_EXPERIMENTAL=sqlserver to use it ») ; `AppFlags { mongodb, sqlserver }`.
  - `connect()` : `DriverKind::SqlServer => { ensure_sqlserver_enabled(experimental("sqlserver"))?; sqlserver::connect_sqlserver(params).await }` ; `pub async fn connect_sqlserver(p: &ConnectParams) -> AppResult<Arc<dyn Session>>` rend pour l'instant `Invalid` (« the SQL Server driver is not built yet ») ; la Task 8 le remplace.
  - `ssl_modes_for(SqlServer)` = `[Disable, Prefer, Require, VerifyFull]`.
  - `manager.rs` : `check_sqlserver_config_with(cfg, enabled) -> AppResult<()>` appelé à l'enregistrement, au test et à l'ouverture (comme `check_mongo_config_with`) : drapeau, mode TLS offert, pas de certificat ni de clé client, fichier CA d'extension `.pem` / `.crt` / `.der`, hôte sans `\` (« named instances are not supported yet: give the instance's port instead »), port non nul ; `opened_database` lit `SELECT DB_NAME()` pour SQL Server ; les messages « only PostgreSQL connections switch database » deviennent « this connection does not switch database; use the schema instead ».

- [ ] **Step 1: Tests qui échouent** : `capabilities_per_kind` (SQL Server comme PostgreSQL) ; `driver_kind_wire_name` (`"sqlServer"`) ; `experimental_flag_sqlserver` (`"mongodb,sqlserver"`, `" sqlserver "`) ; `ensure_sqlserver_enabled_refuses_when_off` ; `app_flags_report_sqlserver` ; `ssl_modes_for_sql_server` ; `check_sqlserver_config_refuses` (drapeau éteint, `verifyCa`, certificat client, CA `.p12`, `srv\SQLEXPRESS`, port 0 ; chaque refus `Invalid` avec un message qui dit quoi faire) ; `sqlserver_connect_is_explained_until_built` ; les tests existants de `switch_database` avec le nouveau message.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint && pnpm test:rust` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(sqlserver): SqlServer driver kind, capabilities, experimental flag and config checks`

---

### Task 5: Safe mode — classification T-SQL

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 4, 6, 7

**Files:**
- Modify: `src-tauri/src/safety.rs` (+ tests)

**Interfaces:**
- Consumes : `Dialect::SqlServer` (Task 1).
- Produces :
  - `classify(Dialect::SqlServer, sql)` selon la spec §4 : lexique T-SQL (`--`, `/* */` imbriqués, `'…'`, `N'…'`, `"…"`, `[…]` avec `]]`, mots commençant par `@`, `@@`, `#`) ; lecture seulement pour `SELECT` / `WITH` (après les parenthèses ouvrantes) sans mot d'écriture ou de verrou existant, sans **mot d'instruction T-SQL** (liste `TSQL_STATEMENT_WORDS` de la spec, `USE` permis seulement suivi de `HINT` ou `PLAN`) et sans indication de verrou (`UPDLOCK`, `XLOCK`, `HOLDLOCK`, `TABLOCK`, `TABLOCKX`, `PAGLOCK`, `ROWLOCK`, `SERIALIZABLE`, `REPEATABLEREAD`) ; `SHOW`, `EXPLAIN`, `VALUES`, `TABLE` ne sont pas des lectures en T-SQL ; tout ce qui ne se lit pas jusqu'au bout : `Write`. Le bras provisoire de la Task 1 disparaît.
  - `pub fn sql_server_single_dml(sql: &str) -> bool` : le texte est une seule instruction (un `;` final permis) dont le premier mot est `INSERT`, `UPDATE`, `DELETE` ou `MERGE`, ou `WITH …` suivi de l'un d'eux au niveau 0, sans `OUTPUT` ni mot d'instruction T-SQL ; sert à la Task 10 pour rendre les lignes touchées.

- [ ] **Step 1: Tests qui échouent** : `sql_server_reads` (`SELECT * FROM [order]`, `WITH c AS (SELECT 1 AS x) SELECT x FROM c`, `(SELECT 1)`, `SELECT … FOR JSON PATH`, `SELECT … OPTION (USE HINT('DISABLE_OPTIMIZER_ROWGOAL'))`, `SELECT * FROM t WITH (NOLOCK)`, `SELECT N'delete from t'`, `SELECT [drop] FROM t`, `SELECT @@VERSION`) ; `sql_server_writes` (`DECLARE @x int`, `EXEC sp_who`, `SELECT * INTO #t FROM t`, `SELECT * FROM t WITH (UPDLOCK)`, `SELECT * FROM OPENQUERY(srv, 'delete …')`, `SET NOCOUNT ON`, `BEGIN TRAN`, `USE other`, `WAITFOR DELAY '00:00:01'`, `GO`) ; `sql_server_statement_words_anywhere_are_writes` (`select 1 drop table t`, `select 1 exec x`, `select 1 truncate table t`, `select 1 use other`, `select 1 shutdown`) ; `sql_server_nested_comments_and_brackets` (`/* /* */ delete */ select 1` → lecture, `/* /* */ select 1` → écriture, `select [x` → écriture, `select [a]]b] from t` → lecture, `select N'x` → écriture) ; `sql_server_single_dml` (vrai : `UPDATE t SET a = 1 WHERE id = 2`, `DELETE FROM t;`, `WITH c AS (SELECT 1 AS id) DELETE FROM t WHERE id IN (SELECT id FROM c)` ; faux : `UPDATE … OUTPUT inserted.*`, `UPDATE …; SELECT 1`, `SELECT 1`, `DECLARE …; UPDATE …`) ; les tests existants des autres dialectes inchangés.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib safety` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `🔒 security(safety): strict T-SQL read classification for safe mode`

---

### Task 6: Éditeur SQL — lots `GO`, instructions T-SQL, `TOP` automatique

**Dépend de :** Task 3 · **Taille :** M · **En parallèle de :** Tasks 4, 5, 7

**Files:**
- Modify: `src/features/editor/splitStatements.ts` (+ test), `src/features/editor/sqlLexer.ts` (+ test), `src/features/editor/autoLimit.ts` (+ test), `src/features/editor/QueryTab.tsx` (+ test), `src/lib/strings.ts` (bloc `sqlServer.editor`)

**Interfaces:**
- Consumes : `Dialect` `"sqlServer"` (Task 3).
- Produces :
  - `sqlLexer.tokenize(sql, "sqlServer")` : `[…]` (avec `]]`) en nom, `N'…'` en chaîne, `/* */` imbriqués, pas d'échappement `\`, `#` n'ouvre pas de commentaire, `@` / `#` dans les mots.
  - `splitStatements(sql, "sqlServer")` : coupe aux lignes `GO` et aux `;` de niveau 0 ; un bloc `BEGIN … END` (y compris `BEGIN TRY … END TRY BEGIN CATCH … END CATCH`, `CASE … END` à l'intérieur ; `BEGIN TRAN[SACTION]`, `BEGIN DISTRIBUTED`, `BEGIN DIALOG`, `BEGIN CONVERSATION` ne sont pas des blocs) reste entier ; `CREATE [OR ALTER] | ALTER` + `PROC[EDURE]` / `FUNCTION` / `TRIGGER` / `VIEW` va jusqu'à la fin de son lot ; une instruction qui commence par `ELSE` est recollée à la précédente.
  - `export function splitBatches(sql: string): { batches: Statement[]; error: string | null }` : lot = texte entre deux lignes `GO` (ligne : blancs, `GO` sans casse, compte facultatif, commentaire `--` facultatif ; jamais dans une chaîne, un nom entre crochets ou un commentaire de bloc) ; `GO n` répète le lot `n` fois ; `n` > 1000 → `error` (`strings.sqlServer.editor.goCountTooLarge`) et aucun lot ; lots vides retirés ; `from` / `to` dans le texte d'origine.
  - `QueryTab` sur SQL Server : « Tout exécuter » envoie `splitBatches(texte)`, « Exécuter la sélection » `splitBatches(sélection)` ; « Exécuter l'instruction » garde `statementAt(splitStatements(…))`. Les autres dialectes ne changent pas.
  - `applyAutoLimit(sql, "sqlServer", n)` : `TOP (n)` après `SELECT [ALL | DISTINCT]` du `SELECT` principal (après le `WITH`) ; texte inchangé s'il y a `TOP`, `OFFSET`, `INTO`, `UNION`, `EXCEPT` ou `INTERSECT` au niveau 0, plusieurs instructions, ou ce que le lexique ne lit pas.

- [ ] **Step 1: Tests qui échouent** : `go_separates_batches_only_on_its_own_line` (`GO`, `go`, `  GO  -- fin`, pas dans `'…GO…'` sur plusieurs lignes, pas dans `/* GO */`, pas dans `[GO]`, pas `GOTO`, pas `SELECT 1 GO`) ; `go_count_repeats_the_batch` (`GO 3` → 3 lots, `GO 1001` → erreur et aucun lot) ; `semicolons_split_inside_a_batch` ; `begin_end_block_is_one_statement` (TRY / CATCH, `CASE … END`, `BEGIN TRAN; …; COMMIT;` coupé en trois) ; `module_definition_runs_to_the_batch_end` (`CREATE PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END` puis `GO`) ; `else_glues_to_if` ; `tsql_tokens` (`[a]]b]`, `N'it''s'`, `/* a /* b */ c */`, `@x`, `@@ROWCOUNT`, `#tmp`) ; `tsql_auto_top` (`SELECT a FROM t` → `SELECT TOP (300) a FROM t`, `SELECT DISTINCT a …` → après `DISTINCT`, `WITH c AS (…) SELECT …`, inchangé avec `TOP 5`, `OFFSET`, `UNION`, `INTO`) ; `run_all_sends_batches_on_sql_server` (`DECLARE @x int = 1; SELECT @x;` envoyé en un élément) ; `run_current_statement_sends_one_statement` ; les tests des autres dialectes inchangés.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/editor` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm exec tsc --noEmit` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(editor): T-SQL batches on GO lines, statement splitting and auto TOP`

---

### Task 7: Formulaire de connexion SQL Server et tuile du moteur

**Dépend de :** Task 3 · **Taille :** S · **En parallèle de :** Tasks 4, 5, 6

**Files:**
- Create: `src/lib/appFlags.ts` (+ test) — sauf si la Task 6 MongoDB a déjà ajouté une lecture d'`ipc.appFlags()` : la réutiliser
- Modify: `src/features/connections/ConnectionForm.tsx` (+ test), `src/features/connections/DriverTile.tsx` (+ test), `src/styles/tokens.css`, `src/index.css`, `src/styles/tokens.test.ts`, `src/lib/strings.ts` (bloc `sqlServer.form`)

**Interfaces:**
- Consumes : `ipc.appFlags()` (`AppFlags.sqlserver`, Tasks 3 et 4), `sslModesFor`, `defaultSslMode`, `toConnectionUrl` (Task 3).
- Produces :
  - `useAppFlags(): AppFlags | null` (lu une fois par session de l'application, `null` pendant la lecture : la liste des moteurs n'affiche alors que les moteurs non expérimentaux).
  - Formulaire : « SQL Server » dans la liste des moteurs seulement si `sqlserver` est vrai ; port 1433 ; base facultative (texte d'aide : « the login's default database when empty ») ; un hôte contenant `\` affiche l'erreur sous le champ et bloque Test / Save / Connect ; section TLS avec les quatre modes, fichier CA seulement (pas de certificat client), avertissements `tlsRisk` existants ; « Copier l'URL » donne `sqlserver://…`.
  - Tuile : monogramme `Ms`, jetons `--driver-ms` / `--driver-ms-text` (clair et sombre, ≥ 4,5:1, vérifiés par `tokens.test.ts`), lignes `--color-driver-ms*` dans `index.css`.

- [ ] **Step 1: Tests qui échouent** : `sql_server_hidden_without_flag` ; `sql_server_shown_with_flag` (port 1433, TLS `verifyFull` pour un hôte distant, `prefer` en local) ; `named_instance_host_is_refused_with_hint` ; `sql_server_ssl_section_has_no_client_certificate` ; `driver_tile_sql_server` ; contraste des nouveaux jetons.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/connections src/styles src/lib/appFlags.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm exec tsc --noEmit` → Expected: PASS. Vérification manuelle (`TABLEMAX_EXPERIMENTAL=sqlserver pnpm dev`, pour un humain) : SQL Server apparaît, le formulaire se remplit, `srv\SQLEXPRESS` est refusé ; sans la variable il n'apparaît pas. Notes dans la PR.
- [ ] **Step 5: Commit** — `✨ feat(connections): SQL Server in the connection form behind the experimental flag`

---

### Task 8: Driver — connexion, TLS, SSH, bases, schémas, objets

**Dépend de :** Tasks 2, 4 et #151 · **Taille :** M · **En parallèle de :** Task 9

**Files:**
- Create: `src-tauri/src/driver/sqlserver/connect.rs`, `src-tauri/src/driver/sqlserver/conn.rs`, `src-tauri/src/driver/sqlserver/errors.rs`, `src-tauri/src/driver/sqlserver/browse.rs`, et les fichiers d'attente `exec.rs`, `value.rs`, `meta.rs`, `ddl.rs`, `apply.rs` (fonctions qui rendent `Invalid` « … not built yet »), `src-tauri/tests/sqlserver_driver.rs`
- Modify: `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `src-tauri/src/driver/sqlserver/mod.rs`, `src-tauri/tests/common/mod.rs` (`mssql_params`)

**Interfaces:**
- Consumes : `ConnectParams::route()`, `relay::Route::connect` (#151), `tls::install_crypto_provider`, `SslMode` (Task 4), `mssql_urls()` (Task 2).
- Produces :
  - `connect_sqlserver(p)` : flux de la route (spec décision 3) → `Config` tiberius (hôte = nom TLS, port, base, `AuthMethod::sql_server`, `application_name("TableMax")`, TLS selon les Global Constraints) → `Client::connect` borné à 15 s → `SERVERPROPERTY('ProductVersion')` et `EngineEdition` → refus sous la majeure 11 → `SqlServerSession`. Le fichier CA est lu et compté avant la connexion : plusieurs certificats → `Invalid` (« the CA file of a SQL Server connection must hold one certificate »).
  - `SqlServerSession` (`mod.rs`) implémente `SessionBase` et `Session` ; chaque méthode délègue à son fichier (`browse::list_databases`, `meta::table_info`, `exec::execute`, `exec::query`, `apply::apply`, `ddl::table_ddl`…), pour que les Tasks 10 à 13 ne touchent pas `mod.rs`.
  - `conn.rs` : `SqlServerSession::with_client(|client| …)` (accès exclusif au `Client`, marque la session perdue sur une erreur d'E/S), `rows(sql, params)` ; la Task 10 y ajoute l'annulation. `canceller()` rend pour l'instant un annuleur sans effet ; `is_lost`, `close` (`Client::close`).
  - `errors.rs` : `map_error(tiberius::error::Error) -> AppError` (décision 21 de la spec ; jamais le mot de passe).
  - `browse.rs` : `server_version` ; `list_databases` (en ligne, `HAS_DBACCESS(name) = 1`, triées) ; `list_schemas` (sans `sys`, `INFORMATION_SCHEMA`, `schema_id` 16384 à 16399) ; `list_objects(schema)` (tables `U` et vues `V`, `is_ms_shipped = 0`, `schema = None` → `SCHEMA_NAME()`).
  - `common::mssql_params(url, ssl) -> ConnectParams` (`DriverKind::SqlServer`).

- [ ] **Step 1: Tests qui échouent** (`tests/sqlserver_driver.rs`, chaque test boucle sur les URLs) : `connects_and_reports_version` ; `lists_databases_schemas_and_objects` (`tablemax_test`, `tablemax_other`, schémas `dbo` et `fixture`, `orders` en table, `paid_orders` en vue, rien de `sys`) ; `restricted_login_lists_accessible_databases` (`reader` voit `tablemax_test`, pas `tablemax_other`) ; `tls_modes` (`disable`, `prefer`, `require` vers `localhost` ; `verifyFull` avec le CA de test ; `verifyFull` sans CA → `Connection` avec un message qui cite le fichier CA et `require` ; `verifyFull` vers `127.0.0.1` → nom refusé) ; `disable_connects_with_clear_data` (connexion réussie, `encrypt_option` de `sys.dm_exec_connections` à `FALSE`) ; `ca_file_with_two_certificates_is_explained` ; `through_ssh_tunnel` (hôte `mssql`, port 1433, `verifyFull` avec le CA : le nom vérifié est `mssql`) ; `wrong_password_is_auth_error` (`ErrorKind::Auth`, message sans le mot de passe) ; `unknown_database_is_not_found` ; `session_options_match_odbc_defaults` (`SESSIONPROPERTY` de `ANSI_WARNINGS`, `ANSI_NULLS`, `QUOTED_IDENTIFIER`, `CONCAT_NULL_YIELDS_NULL` à 1). Unitaires : `version_below_2012_is_refused`, `tls_mode_to_tiberius_config` (les quatre lignes de la table), `disable_still_encrypts_the_login` (`disable` donne `EncryptionLevel::Off`, aucun mode ne donne `NotSupported`), `connect_params_never_print_the_password`.
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(TABLEMAX_TEST_SQLSERVER=1 scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test sqlserver_driver` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Ajouter les dépendances des Global Constraints. Si #151 n'est pas encore dans `main`, attendre : le driver ne doit jamais composer vers un relais local.
- [ ] **Step 4: Vérifier** — Run: `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust && pnpm lint` → Expected: PASS ; `grep -c aws-lc src-tauri/Cargo.lock` → `0` ; `cargo tree --manifest-path src-tauri/Cargo.toml -i openssl` et `-i native-tls` → rien.
- [ ] **Step 5: Commit** — `✨ feat(sqlserver): tiberius-ng driver connection over the route, TLS modes, databases and schemas`

---

### Task 9: Plusieurs jeux de résultats par exécution

**Dépend de :** Tasks 3, 4 · **Taille :** M · **En parallèle de :** Task 8

> **Amendement 2026-12-09 (#329) — livré avant cette tâche par #519 (issue #36, `CALL` MySQL / MariaDB) ; le code de `main` fait foi.** La PR de #329 n'a ajouté que deux tests et ces notes. Lire la suite du plan avec :
> - **Noms** : `StatementOutcome.more: Vec<ResultSet>` (fil `more`, et non `more_results` / `moreResults`) et `sets_dropped: u64` (fil `setsDropped`, ajouté : jeux lus au-delà de `MAX_RESULT_SETS` = 100 et non gardés), tous deux absents du fil quand vides ou nuls. `StatementOutcome` dérive `Default` : PostgreSQL, SQLite et les sessions de test écrivent `..Default::default()`.
> - **Bornes** : `MAX_RESULT_ROWS` (10 000) vaut pour l'instruction entière, tous ses jeux ensemble, et non pour chaque jeu ; au plus `MAX_RESULT_SETS` jeux, les suivants lus jusqu'au bout et comptés. Un jeu coupé est `truncated` ; un jeu suivant garde ses colonnes (`truncated` s'il avait des lignes). Une instruction ne garde donc jamais plus de lignes qu'avant #519.
> - **Échec après des jeux** : `Session::execute_with_received` (méthode par défaut, surchargée par MySQL seul) rend `ExecFailure { error, received }`, envoyé en `statementFailed { index, error, received? }` ; Message dit ce qui a été reçu avant l'erreur, Data montre ces jeux marqués « sent before the error ».
> - **Interface** : un onglet « Result N » par jeu, numérotés à la suite sur toute l'exécution (et non « libellé de l'instruction + rang du jeu ») : un libellé ne porte jamais le texte d'une instruction ni d'un lot. Le rang dans l'instruction est dans l'en-tête « Set k of n · lignes · durée de l'instruction », avec « (N more not kept) » ; Message : « Statement i: n result sets, R rows returned » et une ligne pour les jeux écartés. Copier, détails de ligne, nombre de lignes et coupe agissent sur le jeu affiché ; l'historique garde une entrée par instruction (lot) avec les lignes de tous ses jeux ; un widget de tableau de bord ne reçoit que le premier jeu (`readonly::widget_outcome`).
> - **Tests du plan → tests sur `main`** : `statement_outcome_more_results_wire` → `driver::tests::extra_result_sets_are_additive_on_the_wire` ; `more_results_shape` → `types.shape.test.ts` « StatementOutcome with several result sets, and the sets received before an error » ; `finished_statement_keeps_every_result_set` → `queryRuns.test.ts` (ajouté par #329) ; `one_tab_per_result_set` → `ResultsPanel.sets.test.tsx` « each set of a CALL has its own tab, row count and header… » et « a GO batch with three SELECTs is one statement… » (ajouté par #329) ; `single_result_set_tab_unchanged` → `QueryTab.test.tsx` « run shows the result set, the statements and the error with its index » (pas d'onglet « Result N », en-tête « 3 rows · 7 ms »).
> - Les Interfaces et Steps ci-dessous restent tels qu'écrits, pour l'historique.

**Files:**
- Modify: `src-tauri/src/driver/mod.rs` (`StatementOutcome`), `src-tauri/src/driver/postgres.rs`, `src-tauri/src/driver/mysql.rs`, `src-tauri/src/driver/sqlite.rs`, `src-tauri/src/manager.rs` (constructeurs), `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/stores/queryRuns.ts` (+ test), `src/features/editor/ResultsPanel.tsx` (+ test), `src/lib/strings.ts` (bloc `query`)

**Interfaces:**
- Produces :
  - Rust : `StatementOutcome { result, more_results: Vec<ResultSet> /* #[serde(default, skip_serializing_if = "Vec::is_empty")] */, rows_affected, elapsed_ms }` ; les trois autres drivers et le manager écrivent `Vec::new()` (aucun changement de comportement).
  - TS : `StatementOutcome.moreResults?: ResultSet[]` ; `useQueryRuns` garde, pour une instruction finie, tous ses jeux (`result` puis `moreResults`) dans l'ordre ; `ResultsPanel` montre un onglet par jeu (une instruction à un seul jeu garde son libellé actuel ; plusieurs jeux : libellé de l'instruction suivi du rang du jeu, chaînes dans `strings.query`), avec les mêmes infos de lignes, plafond et durée.

- [ ] **Step 1: Tests qui échouent** : Rust `statement_outcome_more_results_wire` (champ absent si vide, présent sinon) ; TS `more_results_shape`, `finished_statement_keeps_every_result_set`, `one_tab_per_result_set`, `single_result_set_tab_unchanged`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib driver && pnpm test src/stores/queryRuns.test.ts src/features/editor/ResultsPanel.test.tsx src/lib/types.shape.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust` → Expected: PASS, aucun test existant modifié hors types.
- [ ] **Step 5: Commit** — `✨ feat(editor): several result sets per executed statement`

---

### Task 10: Driver — valeurs, exécution et annulation par attention

**Dépend de :** Tasks 8, 9 (et Task 5 pour `sql_server_single_dml`) · **Taille :** M · **En parallèle de :** Task 11

> **Amendement 2026-12-09 (#329) — ce que la Task 9 a trouvé sur `main` (#519) :**
> - **Mémoire** : le plan disait « chacun plafonné à `MAX_RESULT_ROWS` », soit 100 jeux × 10 000 lignes = un million de lignes pour un lot. Règle de `main` (`MySession::run_on` dans `driver/mysql.rs`) : un seul budget de `MAX_RESULT_ROWS` lignes pour l'instruction (ici le lot), partagé par ses jeux dans l'ordre ; le jeu qui l'atteint est `truncated`, les suivants gardent leurs colonnes (`truncated` s'ils avaient des lignes) ; au-delà de `MAX_RESULT_SETS` jeux, lire jusqu'au bout et compter dans `sets_dropped`. Le tester comme `mysql_call_result_sets_are_bounded` (`tests/mysql_driver.rs`).
> - **Invariant** : `more` n'est jamais rempli quand `result` est `None` (l'interface lit `result` puis `more`, `setsOf` dans `ResultsPanel.tsx`).
> - **Erreur après des jeux** (`SELECT 1;\nSELECT 1/0;`) : SSMS montre le premier jeu puis l'erreur. Pour faire de même, surcharger `Session::execute_with_received` comme MySQL : `ExecFailure { error, received: Some(jeux complets reçus) }`, jamais après une annulation ni une perte de connexion ; l'interface sait déjà les montrer. Sans surcharge, l'erreur seule (méthode par défaut).
> - **`rows_affected`** : la décision 10 de la spec suffit au type `Option<u64>` : lot d'une seule instruction DML → son dernier compte ; tout autre lot → `None`, même avec des jeux. Les comptes par instruction d'un lot (`SET NOCOUNT`, jetons `DONE`) attendent l'étape 3.
> - Les commentaires de `StatementOutcome::more` (`driver/mod.rs`) et de `StatementOutcome.more` (`types.ts`) ne citent que le `CALL` MySQL : y ajouter les lots SQL Server.

**Files:**
- Modify: `src-tauri/src/driver/sqlserver/conn.rs` (appels annulables), `src-tauri/src/driver/sqlserver/exec.rs`, `src-tauri/src/driver/sqlserver/value.rs`
- Create: `src-tauri/tests/sqlserver_exec.rs`

**Interfaces:**
- Consumes : `StatementOutcome.more` et `sets_dropped` (Task 9, livrés par #519 ; le plan disait `more_results`), `safety::sql_server_single_dml` (Task 5), helpers de `value.rs` (`int_value`, `text_cell`, `bytes_value`, `float_value`).
- Produces :
  - `value::cell(column: &tiberius::Column, data: ColumnData, full: bool) -> CellValue` (spec décision 14 ; `money` / `smallmoney` reconnus par le type de colonne ; dates sous la forme de la décision 13 ; GUID en majuscules).
  - `exec::execute(session, sql)` : `sql_server_single_dml` → `Client::execute`, `rows_affected` = dernier compte ; sinon `simple_query` : premier jeu dans `result`, les suivants dans `more`, `MAX_RESULT_ROWS` pour le lot entier, tous jeux ensemble, et au plus `MAX_RESULT_SETS` jeux, les suivants comptés dans `sets_dropped` (amendement 2026-12-09, voir la note ci-dessous ; le reste est lu et jeté, jamais interrompu par une attention) ; durée.
  - `exec::query(session, stmt, full)` (`Session::query` / `query_full`) : paramètres `SqlParam::Text` → `&str`, `SqlParam::Bytes` → `&[u8]` ; avant la première instruction de grille de la session, `SET DATEFORMAT ymd`.
  - `conn.rs` : chaque appel porte un identifiant ; `canceller()` rend un `SqlServerCanceller` qui ne vise que l'appel en cours ; l'envoi de la requête n'est jamais interrompu ; pendant la lecture, l'annulation abandonne le flux, appelle `Client::cancel_query` (5 s au plus) et rend `Cancelled` ; accusé manquant ou connexion empoisonnée → session perdue (`is_lost`) ; une annulation sans appel en cours, ou une deuxième pendant l'attention, ne fait rien.

- [ ] **Step 1: Tests qui échouent** (intégration, schéma propre à chaque test) : `every_type_maps_to_a_cell` (une ligne par type de la décision 14, dont `money` 922337203685.4775, `uniqueidentifier`, `datetimeoffset`, `xml`, `sql_variant`, `geography`, `hierarchyid`, `rowversion`, `nvarchar(max)` de 20 000 caractères → `LongText`) ; `batch_returns_every_result_set` (`SELECT 1 AS a; SELECT 2 AS b;`) ; `declare_and_select_in_one_batch` ; `single_dml_reports_rows_affected` (et avec un trigger `AFTER UPDATE` qui écrit deux lignes ailleurs : compte = celui de l'`UPDATE`) ; `other_batches_report_no_count` ; `result_rows_capped_at_max` ; `server_error_names_number_and_line` (`SELECT 1;\nSELECT 1/0;` → `Query`, message avec « line 2 ») ; `temp_table_lives_in_the_session` ; `query_binds_text_and_bytes` ; `query_full_returns_whole_text` ; `iso_dates_read_the_same_under_a_french_login` (login créé avec `DEFAULT_LANGUAGE = French` : un filtre `= '2024-01-02 10:00:00'` sur `datetime` trouve le 2 janvier par `query`, alors que `execute` garde la langue du login) ; `cancel_waitfor_returns_within_a_second` (`WAITFOR DELAY '00:01:00'` → `Cancelled` en moins d'1 s, puis `SELECT 1` sur la même session) ; `cancel_while_streaming_rows` (produit croisé de 10⁷ lignes) ; `stale_cancel_is_ignored` (annuler à vide, puis une requête réussit) ; `killed_session_is_lost` (`KILL <spid>` depuis une autre session → `ConnectionLost`, `is_lost()`).
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(TABLEMAX_TEST_SQLSERVER=1 scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test sqlserver_exec` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(sqlserver): typed values, batches with several result sets and cancel by attention`

---

### Task 11: Driver — métadonnées, catalogue, routines, comptes

**Dépend de :** Task 8 · **Taille :** M · **En parallèle de :** Task 10

**Files:**
- Modify: `src-tauri/src/driver/sqlserver/meta.rs`
- Create: `src-tauri/tests/sqlserver_meta.rs`

**Interfaces:**
- Consumes : `with_client` / `rows` (Task 8), `meta::derive_row_key`, `catalog::group_rows`.
- Produces :
  - `meta::table_info(obj)` : colonnes dans l'ordre (`type_name` complet : `nvarchar(50)` = `max_length / 2`, `(max)` pour -1, `decimal(p,s)`, `datetime2(s)`, `time(s)`, `datetimeoffset(s)`, type alias par son nom ; `base_type` = type système sans modificateur ; `nullable` ; `default` sans les parenthèses ajoutées par le serveur ; `auto_increment` = identité ; `generated` = calculée, `rowversion`, période ; `binary` par `query::is_binary` et les types CLR ; `comment` = `MS_Description`) ; clé primaire ; index (clé primaire d'abord puis par nom ; colonnes de clé, `unique`, `primary`, `definition` = `CREATE [UNIQUE] [CLUSTERED | NONCLUSTERED] INDEX … [INCLUDE (…)] [WHERE …]`) ; clés étrangères (actions `NO ACTION`, `CASCADE`, `SET NULL`, `SET DEFAULT`) ; `row_key` (candidats : index uniques actifs, non filtrés, non hypothétiques) ; `NotFound` pour un objet absent.
  - `meta::catalog(schema)` (une requête), `meta::list_routines(schema)` (`P`, `PC` → procédure ; `FN`, `IF`, `TF`, `FS`, `FT` → fonction), `meta::count_rows(obj, threshold)` (table : `sys.partitions`, exact par `COUNT_BIG(*)` au-dessous du seuil ; vue : compte plafonné).

- [ ] **Step 1: Tests qui échouent** : `columns_types_defaults_identity_computed` (`nvarchar(50)`, `nvarchar(max)`, `decimal(12,2)`, `datetime2(3)`, identité, calculée, `rowversion`, défauts `0`, `getdate()`, `N'abc'`, commentaire) ; `alias_type_keeps_its_name_and_base` ; `temporal_period_columns_are_generated` ; `primary_key_indexes_and_row_key` (sans clé primaire : l'index unique `NOT NULL` ; index filtré, désactivé ou sur colonne nullable écarté ; colonnes incluses hors de la clé) ; `foreign_keys_with_actions` (plusieurs colonnes, `CASCADE`, `SET NULL`) ; `view_and_heap_are_read_only` ; `catalog_lists_tables_views_and_columns` ; `routines_procedures_and_functions` ; `counts_estimate_above_threshold_exact_below` ; `missing_table_is_not_found`.
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(TABLEMAX_TEST_SQLSERVER=1 scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test sqlserver_meta` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(sqlserver): table metadata, catalog, routines and row counts`

---

### Task 12: Driver — DDL des tables et des vues

**Dépend de :** Task 11 · **Taille :** M · **En parallèle de :** Task 13

**Files:**
- Modify: `src-tauri/src/driver/sqlserver/ddl.rs`
- Create: `src-tauri/tests/sqlserver_ddl.rs`

**Interfaces:**
- Consumes : `meta::table_info` (Task 11), `sql::quote_ident`.
- Produces : `ddl::table_ddl(obj)` : vue → `OBJECT_DEFINITION` telle quelle ; table → un `TableDefinition` lu dans le catalogue (colonnes avec type, collation si différente de celle de la base, `IDENTITY(seed, incr)`, `AS <expr> [PERSISTED]`, `NULL` / `NOT NULL`, contraintes `DEFAULT` nommées ; `PRIMARY KEY`, `UNIQUE`, `CHECK`, `FOREIGN KEY … ON DELETE … ON UPDATE …` nommées ; puis les autres index) puis `render_create_table(&TableDefinition) -> String`, fonction pure : identifiants entre crochets, une colonne par ligne, instructions séparées par `GO`.

- [ ] **Step 1: Tests qui échouent** : unitaires `render_create_table_examples` (identité, calculée persistée, défauts nommés, clé composite, `CHECK`, clé étrangère avec actions, index filtré avec `INCLUDE`, noms à crochets) ; intégration `generated_ddl_recreates_the_table` (lire le DDL d'une table riche, l'exécuter lot par lot dans un autre schéma, `table_info` des deux égaux hors nom de schéma) ; `view_ddl_is_the_stored_definition` ; `missing_object_is_not_found`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib sqlserver && eval "$(TABLEMAX_TEST_SQLSERVER=1 scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test sqlserver_ddl` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(sqlserver): CREATE TABLE rebuilt from the catalog and stored view definitions`

---

### Task 13: Édition des lignes, grille et workspace de bout en bout

**Dépend de :** Tasks 5, 10, 11 · **Taille :** M · **En parallèle de :** Task 12

> **Amendement 2026-12-09 (#329, d'après la note de la Task 6 / PR #478)** — sur SQL Server un élément de `stmts` est un lot `GO` entier :
> - `changesSchema(stmts[i], dialect)` (`src/features/editor/schemaChange.ts`) ne lit que le premier mot de l'élément : `SET NOCOUNT ON; CREATE TABLE …` ou `DECLARE …; DROP TABLE …` en un lot ne rafraîchit pas la barre latérale. À traiter ici, avec un test (par exemple, pour `sqlServer`, chercher `CREATE` / `ALTER` / `DROP` en tête de n'importe quelle instruction du lot).
> - Message nomme un lot « Statement i » (`strings.query.failed`, `statementRows`, `statementSets`…) : i est le rang du lot dans l'exécution, et le texte du lot est affiché au-dessus (coupé à 2 000 caractères). Décider ici si SQL Server dit plutôt « Batch i ». L'erreur du serveur donne déjà la ligne dans le lot (Task 10, `server_error_names_number_and_line`).
> - Les onglets de jeux restent « Result N », sur une ligne, jamais le texte du lot (test « a GO batch with three SELECTs is one statement… » de `ResultsPanel.sets.test.tsx`) ; `GO 3` donne trois instructions de même texte, chacune avec ses jeux.

**Files:**
- Modify: `src-tauri/src/driver/sqlserver/apply.rs`
- Create: `src-tauri/tests/sqlserver_grid.rs`, `src-tauri/tests/sqlserver_manager.rs`

**Interfaces:**
- Consumes : `dml::build_change`, `dml::record`, `dml::commit_failed`, `query::build_page`, `query::build_filtered_count` (Task 1) ; `exec::query`, appels annulables (Task 10) ; `meta::table_info` (Task 11) ; `safety::classify` (Task 5).
- Produces : `apply::apply(stmts, expect_one)` = le script d'écriture des Global Constraints, avec `SET DATEFORMAT ymd` déjà posé sur la connexion ; annulation ou perte pendant l'application → `IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION` quand la connexion le permet, puis `Err` ; erreur ou compte ≠ 1 → résultat en échec qui nomme le changement.

- [ ] **Step 1: Tests qui échouent** — `tests/sqlserver_grid.rs` (driver et générateurs) : `pages_follow_key_order_with_offset_fetch` ; `heap_pages_without_order` ; `filters_through_the_builders` (chaque opérateur, « contient » avec `[`, `%` et `_`, « toutes colonnes » sur une date, `IN`, `BETWEEN`, SQL brut) ; `filtered_count_is_capped` ; `edits_insert_update_delete_in_one_transaction` (dont `DEFAULT` et une identité laissée au serveur) ; `stale_row_rolls_back_everything` ; `trigger_counts_do_not_break_expect_one` ; `nocount_session_does_not_break_edits` (`SET NOCOUNT ON` exécuté avant sur la session) ; `string_too_long_is_an_error_not_truncated` ; `lock_wait_is_bounded` (verrou tenu par une autre session, `set_apply_lock_timeout_secs(1)` : échec, rien d'écrit) ; `cancel_during_apply_rolls_back` ; `cell_value_loads_whole_text_by_key` (`uniqueidentifier`, `datetime2` et `decimal` en clé). `tests/sqlserver_manager.rs` (`SessionManager`, trousseau en mémoire) : `workspace_opens_and_switches_database` (le cache de métadonnées est vidé, un onglet SQL ouvert avant garde sa base) ; `prod_grid_commit_needs_confirmation` ; `sql_tab_declare_batch_needs_confirmation_on_prod` ; `sql_tab_select_runs_without_confirmation_on_prod` ; `grid_page_blocked_by_a_lock_is_cancellable` (une transaction ouverte dans un onglet SQL bloque la page ; annulation en moins d'1 s ; la page suivante passe après le `ROLLBACK` de l'onglet) ; `cancel_through_the_manager_stops_a_batch`.
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(TABLEMAX_TEST_SQLSERVER=1 scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test sqlserver_grid --test sqlserver_manager` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust && pnpm test && pnpm lint` → Expected: PASS. Vérification manuelle (`TABLEMAX_EXPERIMENTAL=sqlserver pnpm dev`, pour un humain) : se connecter à la pile de test (`localhost:14331`, `sa`), changer de base, ouvrir `fixture.orders`, filtrer, trier, modifier une cellule, insérer une ligne, lire l'aperçu T-SQL, Commit ; tag `prod` : la confirmation apparaît ; notes et captures dans la PR.
- [ ] **Step 5: Commit** — `✨ feat(sqlserver): row edits in one transaction, grid and workspace end to end`

---

### Task 14: Démo, documentation, vérification manuelle, fin du drapeau expérimental

**Dépend de :** Tasks 1 à 13 · **Taille :** S · **En parallèle de :** aucune

**Files:**
- Create: `docs/notes/sqlserver-01-manual-check.md`, `docs/notes/sqlserver-01-followups.md`
- Modify: `scripts/demo-db.sh` (avec `TABLEMAX_DEMO_SQLSERVER=1` : base `shop` — `customers`, `orders` avec identité et clé étrangère, une vue, une procédure — et connexion « Demo · SQL Server »), `docs/DEMO.md`, `README.md` (section SQL Server : versions, modes TLS et fichier CA d'un certificat, SSH, lots `GO`, limites de l'étape 1), `CLAUDE.md` (moteurs), `src-tauri/CLAUDE.md` (module `driver/sqlserver/`, `tiberius-ng` et sa feature `rustls-no-provider`), `src-tauri/src/flags.rs`, `src-tauri/src/driver/mod.rs`, `src-tauri/src/manager.rs` (plus de garde de drapeau pour SQL Server), `src/features/connections/ConnectionForm.tsx` (+ test), `src/lib/types.ts`, `src/lib/types.shape.test.ts` (si `AppFlags.sqlserver` disparaît), `scripts/test-dbs.sh` (`TABLEMAX_EXPERIMENTAL` sans `sqlserver`)

**Interfaces:**
- Consumes : tout ce qui précède.
- Produces : SQL Server visible et utilisable sans drapeau ; `flags.rs` reste pour les fonctions encore expérimentales.

- [ ] **Step 1: Tests qui échouent** : `sql_server_visible_without_flag` (TS) ; `sql_server_connects_without_flag` (Rust, intégration) ; `TABLEMAX_DEMO_SQLSERVER=1 bash scripts/demo-db.sh --no-register` crée `shop` (vérifié par `sqlcmd` dans le conteneur : deux tables, une vue).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test && TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust && bash scripts/check-no-secrets.sh` → Expected: PASS ; parcours manuel complet dans `docs/notes/sqlserver-01-manual-check.md` (connexion directe dans les quatre modes TLS, à travers SSH, changement de base et de schéma, `Ctrl+P`, grille, filtres, édition, safe mode `prod`, script avec `GO` et `DECLARE`, plusieurs jeux de résultats, annulation d'un `WAITFOR`, structure et DDL) avec captures ; suites (étapes 2 à 4 de la spec, limites constatées) dans `docs/notes/sqlserver-01-followups.md`.
- [ ] **Step 5: Commit** — `✨ feat(sqlserver): demo data, docs, and SQL Server out of the experimental flag`
