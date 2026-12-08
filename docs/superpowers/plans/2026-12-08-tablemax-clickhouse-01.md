# TableMax — ClickHouse étape 1 « Lecture et éditeur SQL » — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Connecter un serveur ClickHouse (HTTP / HTTPS, direct ou par SSH), parcourir bases, tables et vues, les lire dans la grille en lecture seule (filtres, tri, pages, comptes), lire leur structure et leur DDL, et travailler dans l'éditeur SQL (session serveur par onglet, complétion, formatage, annulation réelle, gros résultats bornés) — avec le safe mode, les secrets dans le trousseau, sans port local ouvert ni écriture depuis la grille.

**Architecture:** Backend : `src-tauri/src/driver/clickhouse/` — un client HTTP/1.1 maison sur `hyper` 1 (API bas niveau `client::conn::http1`) au-dessus des flux de `relay::Route` (TCP compté ou canal SSH, #151) et de `tokio-rustls` configuré par `tls::rustls_client_config` (`http.rs`) ; un décodeur en flux de `TabSeparatedWithNamesAndTypes` et la correspondance des types (`tsv.rs`, `types.rs`) ; les métadonnées lues dans les tables `system.*` (`meta.rs`) ; `ClickHouseSession` implémente `SessionBase` + `Session` (`session.rs`). ClickHouse est une session SQL (`AnySession::Sql`) de dialecte `Dialect::ClickHouse` : la grille passe par `query::Builder` (paramètres serveur `{pN:Type}`), le safe mode par `safety::classify`, le reste du `SessionManager` ne change pas. Frontend : le dialecte `"clickHouse"` dans les modules SQL (quoting, lexer, découpage, LIMIT auto, CodeMirror, formatage), le formulaire de connexion, la grille qui explique sa lecture seule par la capacité `gridEditing`.

**Tech Stack:** Rust `hyper` 1 (`client`, `http1`), `hyper-util` 0.1 (`tokio`), `http-body-util` 0.1, `tokio-rustls` 0.26 (`default-features = false`, `ring`), `percent-encoding` 2, `bytes` 1 ; frontend : `@codemirror/lang-sql` (`SQLDialect.define`), `sql-formatter` 15.9 (langage `clickhouse`) ; image Docker `clickhouse/clickhouse-server:25.8` pour les tests.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-clickhouse-design.md` (§4 objectifs, §5 non- et anti-objectifs, §6 le comment, §7 décisions K1 à K26) · epic #8.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, couleurs par les tokens, focus ring, `tip()` et `softDisabled()`, I/O asynchrones et annulables, secrets seulement dans le trousseau, capabilities Tauri `core:default` inchangées, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`, règles « Loopback listeners » de #151).
- **Drapeau expérimental jusqu'à la Task 15** : ClickHouse n'existe pour l'utilisateur que si `TABLEMAX_EXPERIMENTAL` contient `clickhouse` (liste séparée par des virgules, comme `mongodb`). Sans lui : le formulaire ne le propose pas, le backend refuse de sauver ou d'ouvrir une connexion ClickHouse (`Invalid`, « ClickHouse support is experimental… »). `scripts/test-dbs.sh env` ajoute `clickhouse` à la liste exportée (Task 2), si bien que la CI et `pnpm test:rust` l'ont.
- **Aucune écriture depuis la grille** : `capabilities(ClickHouse).grid_editing == false` ; `Session::apply` → `Invalid` ; `changes_apply` / `changes_preview` / `cell_value` refusés par le manager avant toute instruction (Task 8). Les écritures passent par l'éditeur SQL, sous le safe mode.
- **Capacités ClickHouse** : `sqlEditor`, `ddl`, `throughput` vrais ; `gridEditing`, `routines`, `foreignKeys`, `documents`, `databaseSwitch` faux. Un champ ajouté à `Capabilities` par un autre plan (`processes`, `users`, `structureEditing`…) vaut `false` pour ClickHouse.
- **Transport** : `POST /` ; SQL dans le corps ; `query_id` (`tablemax-<uuid v4>`), `database`, session serveur, réglages et `param_pN` dans l'URL ; utilisateur et mot de passe dans `X-ClickHouse-User` / `X-ClickHouse-Key` (en-têtes sensibles), **jamais dans l'URL** ; `User-Agent: TableMax/<version du paquet>`. Chaque connexion part de `relay::Route::connect()` : aucun listener, débit compté. TLS : `tls::rustls_client_config` + nom de l'hôte du serveur, même à travers SSH. Modes TLS ClickHouse : `disable`, `require`, `verifyCa`, `verifyFull` (pas de `prefer`).
- **Réglages** (spec §6.4) selon le `readonly` de l'utilisateur lu à la connexion : `cancel_http_readonly_queries_on_client_close=1` (readonly 0 ou 2) ; `readonly=2` sur les requêtes de TableMax et les instructions classées lecture (readonly 0) ; `stream_like_engine_allow_direct_select=0` sur les requêtes de TableMax (readonly 0 ou 2) ; `default_format=TabSeparatedWithNamesAndTypes` sur les instructions de l'utilisateur (readonly 0 ou 2). **Utilisateur `readonly = 1` : aucun réglage**, `FORMAT TabSeparatedWithNamesAndTypes` écrit dans le SQL des lectures.
- **Format** : `TabSeparatedWithNamesAndTypes` partout ; correspondance des types de la spec §6.3 ; une réponse cassée ou mal formée est une erreur, jamais un résultat partiel (spec §6.2).
- **Bornes** : `MAX_RESULT_ROWS` lignes par instruction de l'onglet SQL puis réponse abandonnée ; un champ n'est gardé qu'à hauteur de son aperçu (`TEXT_PREVIEW_CHARS` caractères, `BYTES_PREVIEW` octets), sa longueur comptée ; 64 Kio au plus gardés pour chercher une exception en fin de flux ; connexions réutilisées 2 s au plus, deux au plus par session.
- **Annulation** : abandon de la requête HTTP (réponse `Cancelled` immédiate) puis `KILL QUERY WHERE query_id IN (…) ASYNC` sur une connexion neuve, sans session ni réglage `readonly`, vers l'adresse de la requête.
- **Dépendances** : `hyper = { version = "1", default-features = false, features = ["client", "http1"] }`, `hyper-util = { version = "0.1", default-features = false, features = ["tokio"] }`, `http-body-util = "0.1"`, `tokio-rustls = { version = "0.26", default-features = false, features = ["ring", "tls12", "logging"] }`, `percent-encoding = "2"`, `bytes = "1"`. `grep -c aws-lc src-tauri/Cargo.lock` doit afficher `0`, aucun `openssl` dans `cargo tree`.
- Les éléments posés par une tâche avant leur premier usage (Tasks 5 et 6) sont `pub` : pas d'`#[allow(dead_code)]`.
- **Pile de test** : service `clickhouse25` (`clickhouse/clickhouse-server:25.8`), ports hôte `${TABLEMAX_TEST_CLICKHOUSE_PORT:-18123}` (HTTP) et `${TABLEMAX_TEST_CLICKHOUSE_TLS_PORT:-18443}` (HTTPS) ; utilisateurs `tablemax` / `tablemax` (tous droits sur `tablemax_test`) et `reader` / `tablemax` (`readonly = 1`, `SELECT` sur `tablemax_test`) ; variables `TABLEMAX_TEST_CLICKHOUSE_URLS`, `TABLEMAX_TEST_CLICKHOUSE_READER_URL`, `TABLEMAX_TEST_CLICKHOUSE_TLS_PORT` ; les tests d'intégration bouclent sur les URLs (une par version de la matrice).

## Review Focus

1. **Valeurs exactes** : entiers 64 à 256 bits au-delà de 2^53, décimaux, chaînes non UTF-8, `NULL` contre le texte `\N`, `FixedString` complété de zéros, états d'agrégat → tests `every_type_maps_to_a_cell` (Task 5) et `every_type_through_a_page` (Task 8).
2. **Jamais d'écriture non voulue** : classification ClickHouse stricte, garde `readonly = 2` qui ne reste pas dans la session, grille qui ne lit pas un moteur de flux, commit de grille refusé → tests `clickhouse_reads_and_writes` (Task 4), `read_guard_refuses_a_write_sent_as_read` et `read_guard_does_not_stick_to_the_session` (Task 9), `settings_policy_by_kind_and_readonly` (Task 7), `changes_apply_refused_on_clickhouse` (Task 8).
3. **Annuler arrête vraiment** une lecture et un `INSERT … SELECT` côté serveur, et l'onglet reste utilisable → tests `cancel_aborts_and_kills_a_slow_read` (Task 7), `cancel_insert_select_is_killed` et `cancel_slow_select_frees_the_session` (Task 9).
4. **Gros résultats sans gel ni mémoire sans borne** : plafond puis abandon de la réponse, champ énorme gardé en aperçu → tests `huge_field_keeps_a_preview_only` (Task 5), `rows_capped_and_query_stopped` (Task 9).
5. **Une erreur en cours de flux n'est jamais un succès** → tests `broken_body_after_rows_is_the_server_error`, `old_style_exception_last_line` (Task 5), `mid_stream_exception_is_an_error` (Task 9).
6. **Utilisateur `readonly = 1`** : tout ce qui lit marche, sans réglage envoyé → tests `readonly_user_lists_and_counts_without_settings` (Task 7), `readonly_user_sql_tab` (Task 9).
7. **SSH sans port local, TLS au vrai nom** : `verifyFull` à travers le tunnel, aucun socket en écoute → test `through_ssh_http_and_https_verify_full` (Task 6).

## Ordre et parallélisme

| Vague | Tâches | Pourquoi |
|---|---|---|
| 1 | Task 1 ∥ Task 2 | Aucun fichier commun : Task 1 = `src-tauri/src/` (`driver/mod.rs`, `driver/clickhouse/`, `driver/tls.rs`, `flags.rs`, `manager.rs`) et `src/lib/types.ts` ; Task 2 = `docker-compose.test.yml`, `scripts/`, `tests/docker/`, `src-tauri/tests/common/mod.rs`, `src-tauri/tests/clickhouse_stack.rs`, `README.md`. |
| 2 | Task 3 ∥ Task 5 ∥ Task 6 ∥ Task 10 | Task 3 = `driver/{mod,sql,query,meta,dml,postgres,mysql,sqlite}.rs`, `safety.rs` ; Task 5 = `driver/clickhouse/{tsv,types}.rs` ; Task 6 = `driver/clickhouse/http.rs`, `Cargo.toml`, `Cargo.lock`, `tests/clickhouse_http.rs` (attend aussi Task 2 et #151) ; Task 10 = `src/` seulement. |
| 3 | Task 4 ∥ Task 7 ∥ Task 11 ∥ Task 12 ∥ Task 13 | Task 4 = `safety.rs`, `tests/safety.rs` (après 3) ; Task 7 = `driver/clickhouse/{session,meta,mod}.rs`, `manager.rs`, `tests/clickhouse_driver.rs`, `tests/manager_clickhouse.rs` (après 3, 5, 6) ; Tasks 11, 12, 13 (après 10) : `src/features/editor/`, `src/features/connections/` + `src/lib/{ssl,connectionUrl}.ts`, `src/features/grid/` + `src/features/structure/` ; 12 et 13 n'ont en commun que `src/lib/strings.ts` (clés différentes : conflit d'ajout réglé par `git merge origin/main`). |
| 4 | Task 8 | Après 7 (mêmes fichiers `driver/clickhouse/`). |
| 5 | Task 9 | Après 4 (classification) et 8. |
| 6 | Task 14 | Après 9 et la Task 2 du plan import-export (`Session::stream_rows`). |
| 7 | Task 15 | Retire le drapeau quand tout est mergé. |

Avec les autres plans du 2026-12-08 : `driver/mod.rs` (`Capabilities`), `manager.rs`, `types.ts`, `strings.ts`, `README.md` reçoivent des ajouts de plusieurs plans (conflits triviaux) ; le plan import-export touche aussi `dml.rs` (extraction de `text_literal` / `bytes_literal`) : la Task 3 réutilise ces fonctions si elles sont déjà là.

---

### Task 1: Socle backend : driver ClickHouse, capacités, drapeau, modes TLS (aucun effet visible)

**Taille :** S · **Dépend de :** — · **Parallèle avec :** Task 2

**Files:**
- Create: `src-tauri/src/driver/clickhouse/mod.rs`, `src-tauri/src/driver/clickhouse/http.rs`, `src-tauri/src/driver/clickhouse/tsv.rs`, `src-tauri/src/driver/clickhouse/types.rs`, `src-tauri/src/driver/clickhouse/meta.rs`, `src-tauri/src/driver/clickhouse/session.rs` (`mod.rs` déclare les cinq autres, vides : une ligne `//!` chacun, pour que les tâches suivantes ne touchent que leur fichier)
- Modify: `src-tauri/src/driver/mod.rs` (`pub mod clickhouse;`, `DriverKind::ClickHouse`, `capabilities()`, `connect()`), `src-tauri/src/driver/tls.rs` (`ssl_modes_for`), `src-tauri/src/flags.rs`, `src-tauri/src/manager.rs` (gardes), `src/lib/types.ts` (`AppFlags`), `src/lib/types.shape.test.ts`, et toute correspondance exhaustive sur `DriverKind` que le compilateur signale
- Test: `src-tauri/src/driver/mod.rs`, `src-tauri/src/driver/tls.rs`, `src-tauri/src/flags.rs`, `src-tauri/src/manager.rs` (tests), `src/lib/types.shape.test.ts`

**Interfaces:**
- Produces (Rust) :
  - `DriverKind::ClickHouse` (wire `"clickHouse"`) ; `DriverKind::dialect(ClickHouse)` → `None` jusqu'à la Task 3 (commentaire qui le dit).
  - `capabilities(ClickHouse)` = `Capabilities { sql_editor: true, grid_editing: false, routines: false, ddl: true, foreign_keys: false, documents: false, database_switch: false, throughput: true, .. }` (tout autre champ `false`).
  - `flags.rs` : `AppFlags { mongodb: bool, clickhouse: bool }` ; `pub fn ensure_clickhouse_enabled(enabled: bool) -> AppResult<()>` (`Invalid`, « ClickHouse support is experimental and switched off; set TABLEMAX_EXPERIMENTAL=clickhouse to use it »).
  - `tls::ssl_modes_for(ClickHouse)` = `[Disable, Require, VerifyCa, VerifyFull]`.
  - `manager.rs` : `fn check_clickhouse_config_with(cfg: &ConnectionConfig, enabled: bool) -> AppResult<()>` (drapeau, puis mode TLS parmi `ssl_modes_for` : sinon `Invalid`, « ClickHouse connections support the TLS modes disable, require, verify-ca and verify-full ») appelée partout où `check_mongo_config` l'est (sauvegarde, test, ouverture, tunnel).
  - `driver/clickhouse/mod.rs` : `pub async fn connect_clickhouse(p: &ConnectParams) -> AppResult<Arc<dyn Session>>` qui renvoie `Invalid` (« the ClickHouse driver is not complete yet ») jusqu'à la Task 7 ; `driver::connect` : bras `ClickHouse` → `ensure_clickhouse_enabled(experimental("clickhouse"))?` puis `AnySession::Sql(connect_clickhouse(params).await?)`.
- Produces (TS) : `AppFlags.clickhouse: boolean`. Les unions `DriverKind` / `Dialect` de TS ne changent pas ici (Task 10).

- [ ] **Step 1: Tests qui échouent.** Rust : `capabilities_per_kind` (cas ClickHouse et clé JSON inchangées) ; `driver_kind_clickhouse_wire` (`"clickHouse"` dans les deux sens) ; `ssl_modes_for_clickhouse` ; `clickhouse_flag` (`experimental_in(Some("mongodb,clickhouse"), "clickhouse")`, `ensure_clickhouse_enabled(false)` → `Invalid`) ; `app_flags_wire` (`{"mongodb":…,"clickhouse":…}`) ; manager `check_clickhouse_config_refuses_flag_off_and_prefer` (drapeau coupé → `Invalid` ; `prefer` → `Invalid` ; `verifyCa` accepté ; une connexion PostgreSQL passe) ; `connect_clickhouse_refused_when_flag_off`. TS : `AppFlags` épinglé dans `types.shape.test.ts`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm test src/lib/types.shape.test.ts` → Expected: FAIL sur les nouveaux tests.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS ; aucun changement visible.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): driver kind, capabilities, experimental flag and TLS modes`

---

### Task 2: Pile de test ClickHouse (HTTP, HTTPS, SSH, utilisateur en lecture seule)

**Taille :** S · **Dépend de :** — · **Parallèle avec :** Task 1

**Files:**
- Create: `tests/docker/clickhouse/config.d/tablemax.xml` (`<https_port>8443</https_port>`, `openSSL.server` : certificat et clé du serveur de test, CA de test, `verificationMode none`), `tests/docker/clickhouse/users.d/reader.xml` ou `tests/docker/clickhouse/init.sql` (au choix du constructeur : utilisateur `reader` avec `readonly = 1` et `SELECT` sur `tablemax_test.*`), `src-tauri/tests/clickhouse_stack.rs`
- Modify: `docker-compose.test.yml` (service `clickhouse25`), `scripts/test-dbs.sh` (ports, URLs, `env`, `TABLEMAX_EXPERIMENTAL` augmenté de `clickhouse`), `scripts/test-secrets.sh` (SAN `DNS:clickhouse25` ; ré-émission par la même CA si le SAN ne l'a pas, comme pour `mongo7`), `src-tauri/tests/common/mod.rs` (`clickhouse_urls()`, `clickhouse_reader_url()`, `clickhouse_tls_port()`), `README.md` (« Two worktrees side by side » : `TABLEMAX_TEST_CLICKHOUSE_PORT`, `TABLEMAX_TEST_CLICKHOUSE_TLS_PORT`), `src-tauri/CLAUDE.md` (liste des variables `TABLEMAX_TEST_*`)

**Interfaces:**
- Produces : service `clickhouse25` (`clickhouse/clickhouse-server:25.8`, `CLICKHOUSE_DB=tablemax_test`, `CLICKHOUSE_USER=tablemax`, `CLICKHOUSE_PASSWORD=tablemax`, `CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1`, `ulimits.nofile` 262144, volumes `./.test-secrets/tls:/tls:ro,z` et les fichiers de `tests/docker/clickhouse/`, ports `127.0.0.1:${TABLEMAX_TEST_CLICKHOUSE_PORT:-18123}:8123` et `127.0.0.1:${TABLEMAX_TEST_CLICKHOUSE_TLS_PORT:-18443}:8443`, healthcheck `clickhouse-client --user tablemax --password tablemax --query 'SELECT 1'`), joignable par le sshd de test en `clickhouse25:8123` / `clickhouse25:8443`.
- Produces : `TABLEMAX_TEST_CLICKHOUSE_URLS='http://tablemax:tablemax@127.0.0.1:<port>/tablemax_test'` (liste séparée par des virgules : la matrice de versions), `TABLEMAX_TEST_CLICKHOUSE_READER_URL='http://reader:tablemax@127.0.0.1:<port>/tablemax_test'`, `TABLEMAX_TEST_CLICKHOUSE_TLS_PORT`.

- [ ] **Step 1: Tests qui échouent** (`tests/clickhouse_stack.rs`, HTTP/1.1 écrit à la main sur un `TcpStream`, `Connection: close`, sans dépendance nouvelle) : `stack_answers_ping` (`GET /ping` → `Ok.`) ; `reader_is_readonly_one` (`POST` de `SELECT getSetting('readonly')` avec `X-ClickHouse-User: reader` → `1`) ; `https_port_presents_the_test_certificate` (poignée de main `rustls` bloquante avec `ca.pem` et le nom `localhost`). Run: `bash scripts/test-dbs.sh up && eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test clickhouse_stack` → Expected: FAIL (service absent).
- [ ] **Step 2: Vérifier l'échec** — même commande → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Si le conteneur ne peut pas lire la clé du serveur de test, un script d'entrée la copie avec les droits de l'utilisateur `clickhouse`, comme `pg-ssl.sh`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust` → Expected: PASS, toute la suite existante comprise ; `bash scripts/test-dbs.sh env | grep CLICKHOUSE` affiche trois variables.
- [ ] **Step 5: Commit** — `✅ test(clickhouse): ClickHouse 25.8 in the test stack, over HTTP, HTTPS and SSH`

---

### Task 3: Dialecte ClickHouse des requêtes de la grille (Rust)

**Taille :** M · **Dépend de :** Task 1 · **Parallèle avec :** Tasks 5, 6, 10

**Files:**
- Modify: `src-tauri/src/driver/mod.rs` (`Dialect::ClickHouse`, `DriverKind::dialect`), `src-tauri/src/driver/sql.rs`, `src-tauri/src/driver/query.rs`, `src-tauri/src/driver/meta.rs` (`TableInfo.order_key`), `src-tauri/src/driver/dml.rs`, `src-tauri/src/driver/postgres.rs`, `src-tauri/src/driver/mysql.rs`, `src-tauri/src/driver/sqlite.rs` (`order_key: Vec::new()`), `src-tauri/src/safety.rs` (garde provisoire), les constructions de `TableInfo` des tests que le compilateur signale
- Test: `src-tauri/src/driver/{sql,query,dml}.rs`, `src-tauri/src/safety.rs` (tests)

**Interfaces:**
- Produces :
  - `Dialect::ClickHouse` (wire `"clickHouse"`) ; `DriverKind::dialect(ClickHouse)` → `Some(Dialect::ClickHouse)`.
  - `sql::quote_ident(ClickHouse, s)` : accents graves, `\` → `\\`, `` ` `` → `` \` ``.
  - `meta::TableInfo` : `#[serde(skip)] pub order_key: Vec<String>` — colonnes qui ordonnent une page sans clé de ligne (vide partout sauf ClickHouse, rempli par la Task 8). Le fil (wire) ne change pas.
  - `query::Builder` pour ClickHouse : marque `{p<n>:<type>}`, `n` = rang 1-based du paramètre dans `Statement.params` (le type `Statement` ne change pas) ; `typed(v, base)` → `{pN:<base>}` si `clickhouse_param_type(base)` l'accepte, sinon `{pN:String}` ; `text` et octets → `{pN:String}` ; `contains_pattern` → `concat('%', {pN:String}, '%')`, valeur avec `\` → `\\`, `%` → `\%`, `_` → `\_` ; `escape_clause()` → `""` ; `as_text(q)` et `pattern_lhs(q)` → `toString(q)` ; `Ilike` → `ILIKE` ; `is_binary(ClickHouse, t)` vrai pour `AggregateFunction(…)` ; `default_order` : clé de ligne, sinon `order_key`, sinon rowid SQLite.
  - `pub(super) fn clickhouse_param_type(base: &str) -> Option<&str>` : accepte si parenthèses et apostrophes équilibrées et ni `{`, ni `}`, ni `;` hors d'une chaîne.
  - Littéraux d'affichage (`query::display_literal`, `dml::render_preview`, qui reconnaît aussi les marques `{pN:…}`) : texte `'…'` avec `\` → `\\` et `'` → `\'` ; octets `unhex('…')` ; valeur typée : nombre nu si le type de base est numérique (`Int*`, `UInt*`, `Float*`, `Decimal*`) et la valeur un nombre, sinon le texte.
  - `dml::build_change`, `build_cell_value`, `build_cell_size` pour ClickHouse → `Invalid` (« editing rows is not supported on this connection »).
  - `safety::classify(ClickHouse, _)` → `Write` pour tout texte (garde provisoire, remplacée par la Task 4).

- [ ] **Step 1: Tests qui échouent** (unitaires) : `quote_ident_clickhouse` (`` we`ird\x `` → `` `we\`ird\\x` ``) ; `clickhouse_typed_placeholders` (`=` sur `UInt64` → `` `id` = {p1:UInt64} ``, `IN` → `{p1:…}, {p2:…}`, `BETWEEN` sur `DateTime64(3, 'UTC')`) ; `clickhouse_unsafe_type_binds_as_string` (type contenant `}`) ; `clickhouse_like_without_escape_clause` ; `clickhouse_contains_escapes_backslash_percent_underscore` (`50%`, `a_b`, `c\d`) ; `clickhouse_any_column_uses_tostring_and_skips_aggregate_states` ; `clickhouse_ilike` ; `clickhouse_default_order_uses_order_key` (tri utilisateur d'abord, puis `order_key` sans doublon) ; `clickhouse_filtered_count` ; `clickhouse_where_preview_literals` ; `render_preview_clickhouse_placeholders` ; `clickhouse_build_change_is_refused` ; `clickhouse_is_write_until_lexed`. Les tests existants des autres dialectes restent inchangés.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib driver safety` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Si le plan import-export a déjà extrait `dml::text_literal` / `bytes_literal`, y ajouter le bras ClickHouse plutôt que dans `render_preview`.
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint && pnpm test:rust` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): grid statements in the ClickHouse dialect (typed server parameters)`

---

### Task 4: Safe mode ClickHouse : classification et clause FORMAT

**Taille :** M · **Dépend de :** Task 3 · **Parallèle avec :** Tasks 7, 11, 12, 13

**Files:**
- Modify: `src-tauri/src/safety.rs`, `src-tauri/tests/safety.rs`

**Interfaces:**
- Produces :
  - `safety::classify(Dialect::ClickHouse, sql)` (remplace la garde de la Task 3) : chaînes `'…'` avec échappements `\` et apostrophes doublées ; identifiants `"…"` et `` `…` `` avec échappements `\` ; commentaires `--`, `#`, `#!`, `/* … */` lus **imbriqués et non imbriqués** (deux lectures) ; heredocs `$tag$…$tag$` / `$$…$$` lus comme chaîne et comme ponctuation (deux lectures) ; `{name:Type}` = un littéral. Lecture = `SELECT`, `WITH`, `SHOW`, `DESCRIBE` / `DESC`, `EXISTS`, `EXPLAIN [AST | SYNTAX | QUERY TREE | PLAN | PIPELINE | ESTIMATE | TABLE OVERRIDE] [réglage = valeur, …]` d'une lecture ; et rien d'écrivant (`INSERT`, `INTO`… règles existantes). Tout le reste (`USE`, `SET`, `KILL`, `SYSTEM`, `OPTIMIZE`, `ALTER`, `CREATE`, `DROP`, `TRUNCATE`, `RENAME`, `EXCHANGE`, `ATTACH`, `DETACH`, `UNDROP`, `GRANT`, `REVOKE`, `BACKUP`, `RESTORE`, `CHECK`, `WATCH`, `MOVE`…) → `Write`.
  - `pub enum OutputClause { Own, Append { at: usize } }` ; `pub fn clickhouse_output(sql: &str) -> OutputClause` : `Own` si une clause `FORMAT` est écrite au niveau 0 (hors chaînes, identifiants, commentaires, parenthèses) ; sinon `Append`, `at` = octet juste après le dernier élément significatif, avant un `;` final (le driver y écrit `\nFORMAT TabSeparatedWithNamesAndTypes`, sur sa propre ligne à cause d'un commentaire `--` final).

- [ ] **Step 1: Tests qui échouent** (unitaires, et cas ClickHouse ajoutés à `tests/safety.rs`) : `clickhouse_reads_and_writes` (une liste de lectures — `SELECT … SETTINGS max_threads = 1`, `WITH … SELECT`, `SHOW CREATE TABLE`, `DESC t`, `EXISTS TABLE t`, `EXPLAIN PIPELINE SELECT …`, `EXPLAIN PLAN actions = 1 SELECT …`, `SELECT … FORMAT JSON`, `SELECT {p:UInt8}` — et d'écritures — `INSERT INTO … SELECT`, `SELECT … INTO OUTFILE 'f'`, `ALTER TABLE t UPDATE …`, `SYSTEM DROP DNS CACHE`, `KILL QUERY …`, `OPTIMIZE TABLE t FINAL`, `SET x = 1`, `USE db`, `RESTORE …`, `EXPLAIN` d'un `INSERT`) ; `clickhouse_lexing_every_way` (`'it\'s'`, `` `a\`b` ``, `# commentaire avec ; DROP`, `/* /* imbriqué */ DROP */`, `$x$ ; DROP $x$` : lecture seulement si toutes les lectures le disent) ; `clickhouse_output_clause` (`SELECT 1` → `Append` en fin ; `SELECT 1;` → avant `;` ; `SELECT 1 -- note` → en fin ; `SELECT 1 FORMAT JSON` → `Own` ; `SELECT 'FORMAT'` et `SELECT (SELECT 1 FORMAT JSON)` → `Append`).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib safety` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint && pnpm test:rust` → Expected: PASS, cas existants inchangés.
- [ ] **Step 5: Commit** — `🔒 security(safety): classify ClickHouse statements and find their FORMAT clause`

---

### Task 5: Types ClickHouse et décodeur en flux de TabSeparatedWithNamesAndTypes

**Taille :** M · **Dépend de :** Task 1 · **Parallèle avec :** Tasks 3, 6, 10

**Files:**
- Modify: `src-tauri/src/driver/clickhouse/types.rs`, `src-tauri/src/driver/clickhouse/tsv.rs` (vides depuis la Task 1)
- Test: les mêmes fichiers (tests unitaires, aucun serveur)

**Interfaces:**
- Produces (`types.rs`) :
  - `pub enum ChKind { Int { signed: bool, bits: u16 }, Float, Decimal, Bool, String, FixedString, Temporal, Plain /* UUID, IPv4, IPv6, Enum */, Json, Composite /* Array, Map, Tuple, Nested, Variant, Dynamic, géo, Interval, inconnu */, AggregateState, Nothing }` ; `pub struct ChType { pub kind: ChKind, pub nullable: bool }`.
  - `pub fn parse_type(name: &str) -> ChType` ; `pub fn base_type(name: &str) -> String` (retire `Nullable(…)`, `LowCardinality(…)`, `SimpleAggregateFunction(f, T)` → `T`) ; `pub fn is_nullable(name: &str) -> bool`.
- Produces (`tsv.rs`) :
  - `pub enum Fidelity { Preview, Full }` (`Full` : texte et JSON entiers, octets en aperçu, pour `query_full`).
  - `pub enum BodyEnd { Complete, Broken, Abandoned }` (`Abandoned` : l'appelant a cessé de lire au plafond).
  - `pub struct TsvDecoder` : `pub fn new(fidelity: Fidelity, max_rows: Option<usize>) -> Self` ; `pub fn push(&mut self, chunk: &[u8]) -> AppResult<()>` (morceaux de taille quelconque, coupés n'importe où) ; `pub fn columns(&self) -> Option<&[ColumnMeta]>` (noms et types complets) ; `pub fn take_rows(&mut self) -> Vec<Vec<CellValue>>` ; `pub fn is_full(&self) -> bool` ; `pub fn finish(self, end: BodyEnd, exception_tag: Option<&str>) -> AppResult<(Vec<ColumnMeta>, Vec<Vec<CellValue>>)>` (rangées restantes, ou l'erreur du serveur) ; `pub fn buffered_bytes(&self) -> usize`.
  - `pub fn find_exception(tail: &[u8], tag: Option<&str>) -> Option<AppError>` : `Code: <n>. DB::Exception: …` (encadré par `__exception__` et l'étiquette quand elle est donnée), message sans trace de pile ni `(version …)`, `ErrorKind` selon le code (table §6.9 de la spec).
  - Règles : correspondance de la spec §6.3 ; un champ garde au plus l'aperçu de sa cellule (`TEXT_PREVIEW_CHARS` caractères, `BYTES_PREVIEW` octets), sa longueur comptée en flux, sa validité UTF-8 suivie d'un morceau à l'autre ; au plus 64 Kio gardés après la dernière rangée complète ; une rangée au mauvais nombre de champs, une fin au milieu d'une rangée, une réponse cassée, ou (`Complete`, une seule colonne) une dernière ligne `Code: <n>. DB::Exception: … (version …)` → erreur trouvée dans ces octets, sinon `Query` « the server ended the result early ».

- [ ] **Step 1: Tests qui échouent** : `parse_and_base_types` (`LowCardinality(Nullable(String))`, `Nullable(DateTime64(3, 'UTC'))`, `SimpleAggregateFunction(sum, UInt64)`, `Map(String, Array(Nullable(UInt8)))`, `Enum8('a' = 1, 'b\'' = 2)`) ; `header_and_rows_decode` ; `escapes_decode` (`\b \f \r \n \t \0 \' \\`) ; `null_is_not_backslash_n_text` (`\N` contre `\\N`) ; `every_type_maps_to_a_cell` (un cas par ligne de la table §6.3 : `UInt64` 18446744073709551615 → `BigInt`, `Int128` minimum, `UInt256`, `Decimal(38, 10)`, `nan` / `inf` / `-inf`, `Bool`, `FixedString(4)` `ab\0\0` → `Text("ab")`, `FixedString(16)` binaire → `Bytes`, `String` `\xff\x00` → `Bytes`, `Date32`, `DateTime64(9)`, `UUID`, `IPv6`, `Enum8`, `JSON` → `Json`, `Array(Nullable(String))` → `Text("[NULL,'a']")`, `AggregateFunction(uniq, UInt64)` → `Bytes`) ; `split_chunks_anywhere` (le même flux poussé octet par octet donne le même résultat) ; `huge_field_keeps_a_preview_only` (un champ de 64 Mio poussé par morceaux de 64 Kio : `LongText` de bonne longueur, `buffered_bytes()` jamais au-delà de 1 Mio) ; `row_cap_stops_reading` (`is_full` à `max_rows`, `finish(Abandoned)` sans erreur) ; `broken_body_after_rows_is_the_server_error` ; `tagged_exception_block_is_an_error` ; `old_style_exception_last_line` (une colonne `String`, dernière ligne `Code: 395. DB::Exception: boom (version 23.8.1.1)` → `Query` « … boom ») ; `wrong_field_count_is_an_error`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib clickhouse` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Fonctions pures, aucune I/O : la Task 7 branche le décodeur sur le corps HTTP.
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): type mapping and a streaming TabSeparatedWithNamesAndTypes decoder`

---

### Task 6: Transport HTTP : hyper, TLS, SSH, paramètres, erreurs, abandon

**Taille :** M · **Dépend de :** Task 1, Task 2, #151 (`relay::Route` avec tunnel, `SshTunnel::open_stream`) · **Parallèle avec :** Tasks 3, 5, 10

**Files:**
- Modify: `src-tauri/src/driver/clickhouse/http.rs` (vide depuis la Task 1), `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`
- Create: `src-tauri/tests/clickhouse_http.rs`

**Interfaces:**
- Consumes : `relay::Route` (`connect`, `connect_again`), `tls::rustls_client_config` ; variables de test (Task 2).
- Produces (`http.rs`) :
  - `pub struct HttpTarget { pub route: Route, pub tls: Option<Arc<rustls::ClientConfig>>, pub host: String, pub port: u16, pub user: String, pub password: Option<String> }` (`Debug` écrit `<redacted>` pour le mot de passe).
  - `pub struct HttpClient` ; `pub fn HttpClient::new(t: HttpTarget) -> AppResult<HttpClient>` (utilisateur vide → `default` ; utilisateur ou mot de passe avec un caractère de contrôle → `Invalid`, message sans la valeur) ; au plus 2 connexions inactives, réutilisées 2 s au plus ; `pub fn connections_opened(&self) -> u64` (compteur pour les tests).
  - `pub struct ServerSession { pub id: String, pub timeout_secs: Option<u32>, pub check: bool }` ; `pub struct ChRequest { pub sql: String, pub params: Vec<SqlParam>, pub settings: Vec<(&'static str, String)>, pub query_id: String, pub database: Option<String>, pub session: Option<ServerSession>, pub retry_safe: bool }`.
  - `pub fn abort_pair() -> (AbortHandle, AbortSignal)` ; `AbortHandle::abort(&self)` (idempotent, `Clone`).
  - `pub async fn HttpClient::send(&self, req: &ChRequest, signal: &AbortSignal) -> AppResult<ChResponse>` : `POST /?query_id=…&database=…&session_id=…&<réglages>&param_p1=…` ; en-têtes `Host`, `X-ClickHouse-User`, `X-ClickHouse-Key` (`set_sensitive(true)`), `User-Agent`, `Content-Type: text/plain; charset=UTF-8` ; statut ≠ 200 → corps lu (64 Kio au plus) et `server_error` ; requête rejouée une fois sur une connexion neuve si `retry_safe` et que la connexion réutilisée a échoué avant toute réponse ; abandon → `Cancelled` aussitôt, connexion lâchée.
  - `pub struct ChResponse { pub format: Option<String>, pub summary: Option<Summary>, pub exception_tag: Option<String>, pub peer: Option<SocketAddr>, … }` ; `pub async fn next_chunk(&mut self, signal: &AbortSignal) -> AppResult<Chunk>` avec `pub enum Chunk { Data(Bytes), End, Broken }` ; la connexion retourne au pool seulement après `End`.
  - `pub struct Summary { pub read_rows: u64, pub written_rows: u64, pub result_rows: u64 }` (JSON de `X-ClickHouse-Summary`, nombres en chaînes).
  - `pub async fn HttpClient::send_on(&self, addr: Option<SocketAddr>, req: &ChRequest) -> AppResult<()>` (connexion neuve vers `Route::connect_again(addr)`, corps lu et jeté : pour `KILL QUERY`).
  - `pub fn encode_param(p: &SqlParam) -> String` (format « escaped » : `\` → `\\`, tabulation → `\t`, retour → `\n`, `\r` → `\r`, `\0` → `\0` ; puis encodage d'URL de chaque octet hors non-réservés) ; `pub fn server_error(status: u16, code: Option<&str>, body: &[u8]) -> AppError` (table §6.9 de la spec).

- [ ] **Step 1: Tests qui échouent.** Unitaires : `encode_param_escapes_then_percent_encodes` (tabulation, retour, `\`, texte `\N`, emoji, octets 0x00 à 0xFF) ; `uri_carries_settings_session_and_params_never_secrets` ; `debug_redacts_password` ; `control_characters_in_credentials_refused` ; `server_error_kinds` (192, 193, 194, 516 et HTTP 401 → `Auth` ; 497 → `Query` ; 394 → `Cancelled` ; 372 → `ConnectionLost` ; autre → `Query`) ; `server_error_message_trimmed` (pas de trace de pile ni de `(version …)`) ; `summary_parses`. Intégration (`tests/clickhouse_http.rs`, chaque URL) : `post_select_returns_body` (`SELECT 1 FORMAT TabSeparatedWithNamesAndTypes` → `1\nUInt8\n1\n`, `X-ClickHouse-Format` lu) ; `params_round_trip_every_byte` (`SELECT hex({p1:String})` égale l'hexadécimal des 256 octets) ; `wrong_password_is_auth_without_secret` ; `tls_modes_against_the_https_port` (`require` passe ; `verifyCa` avec `ca.pem` passe, avec `foreign-ca.pem` échoue ; `verifyFull` vers `localhost` passe, vers `127.0.0.1` échoue — pas de SAN IP) ; `through_ssh_http_and_https_verify_full` (route par le tunnel du sshd de test vers `clickhouse25:8123` et `clickhouse25:8443`, `verifyFull` au nom `clickhouse25` ; pendant les requêtes, aucun socket en écoute du processus, avec l'aide des tests de #151) ; `abort_drops_the_request_fast` (`SELECT sleepEachRow(0.5) FROM numbers(100) SETTINGS max_block_size = 1` abandonnée → `Cancelled` en moins de 200 ms) ; `idle_connection_is_reused_then_replaced` (deux requêtes à moins de 2 s : une connexion ; après 2,5 s : une de plus) ; `server_session_keeps_state` (`SET max_threads = 3` puis `SELECT getSetting('max_threads')` dans la même session → `3`).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib clickhouse && eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test clickhouse_http` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Dépendances des Global Constraints ; la tâche de connexion hyper (`Connection`) tourne dans un `tokio::spawn` lâché avec elle.
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS ; `grep -c aws-lc src-tauri/Cargo.lock` → `0` ; `cargo tree --manifest-path src-tauri/Cargo.toml | grep -ci openssl` → `0`.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): HTTP transport over the app's routes, TLS and SSH`

---

### Task 7: Session ClickHouse : connexion, bases, objets, catalogue, comptes, annulation

**Taille :** M · **Dépend de :** Task 3, Task 5, Task 6 · **Parallèle avec :** Tasks 4, 11, 12, 13

**Files:**
- Modify: `src-tauri/src/driver/clickhouse/mod.rs` (`connect_clickhouse`), `src-tauri/src/driver/clickhouse/session.rs`, `src-tauri/src/driver/clickhouse/meta.rs`, `src-tauri/src/manager.rs` (`opened_database` pour ClickHouse)
- Create: `src-tauri/tests/clickhouse_driver.rs`, `src-tauri/tests/manager_clickhouse.rs`

**Interfaces:**
- Consumes : `HttpClient`, `ChRequest`, `abort_pair` (Task 6) ; `TsvDecoder`, `Fidelity` (Task 5) ; `Dialect::ClickHouse`, `query::build_filtered_count`, `read_count` (Task 3) ; `ConnectParams::route()` (#151 ; sans route, une `Route` neuve vers `host:port` avec son propre compteur).
- Produces (`session.rs`) :
  - `pub(crate) enum RequestKind { Internal, UserRead, UserWrite, Kill }` ; `pub(crate) fn settings_for(kind: RequestKind, server_readonly: u8) -> Vec<(&'static str, String)>` (table §6.4 de la spec ; `Kill` : `cancel_http…` seulement) ; `pub(crate) fn with_format(sql: &str) -> String` (`sql` + `\nFORMAT TabSeparatedWithNamesAndTypes`).
  - `pub struct ClickHouseSession` : `SessionBase` complet et, de `Session`, `dialect()` (`ClickHouse`), `query` / `query_full` (requête `Internal`, décodage `Preview` / `Full`, plafond `MAX_RESULT_ROWS`), `apply` → `Invalid`, `list_routines` → `Ok(vec![])` ; `table_info` / `table_ddl` → `Invalid` jusqu'à la Task 8, `execute` → `Invalid` jusqu'à la Task 9.
  - Connexion : sonde sans aucun réglage `SELECT version(), currentUser(), currentDatabase(), toUInt8(getSetting('readonly')) FORMAT TabSeparatedWithNamesAndTypes` ; garde la version (`server_version()` → `ClickHouse <version>`), le niveau `readonly`, la base courante.
  - `meta.rs` : `list_schemas` = `system.databases` ; `list_objects(schema)` = `system.tables` (`View`, `MaterializedView`, `LiveView`, `WindowView`, `Dictionary` → `ObjectKind::View`, le reste → `Table` ; `is_temporary = 0` ; noms `.inner…` exclus ; `None` = base courante) ; `list_databases` = `list_schemas` ; `catalog(schema)` en une requête sur `system.columns` (ordre `position`) ; `count_rows` = `system.tables.total_rows` s'il n'est pas `NULL` → `Exact`, sinon compte plafonné.
  - Annulation : chaque requête en cours est inscrite (`query_id`, `AbortHandle`, adresse) ; `canceller().cancel()` abandonne toutes celles de la session, puis `send_on(adresse, KILL QUERY WHERE query_id IN ('…') ASYNC)` (identifiants vérifiés `[a-z0-9-]`) ; `close()` abandonne tout et vide le pool ; `is_lost()` vrai après `close`.
  - `manager::opened_database` : ClickHouse → base configurée, sinon `SELECT currentDatabase()` par `query`.

- [ ] **Step 1: Tests qui échouent.** Unitaires : `settings_policy_by_kind_and_readonly` (les 4 sortes × readonly 0, 1, 2 ; readonly 1 → aucun réglage) ; `object_kind_by_engine`. Intégration (`tests/clickhouse_driver.rs`, chaque URL ; jeux de données créés par le test dans une base `tmx_ch_<n>` supprimée à la fin) : `connects_and_reports_version_and_readonly_level` ; `lists_databases_tables_and_views` (table MergeTree, vue, vue matérialisée avec table interne cachée, dictionnaire, table `Log`, bases système présentes) ; `catalog_lists_columns_in_order` ; `counts_exact_from_total_rows_and_capped_for_views` (seuil abaissé : une MergeTree au-delà reste `Exact`, une vue au-delà → `Estimate`) ; `readonly_user_lists_and_counts_without_settings` (`reader` ; une requête qui porterait un réglage serait refusée par le serveur) ; `through_ssh_tunnel` ; `tls_verify_full` (port HTTPS, `localhost`, `ca.pem`) ; `wrong_password_is_auth` ; `query_binds_typed_params` (`SELECT {p1:UInt64} + 1` avec `9007199254740993` → `BigInt("9007199254740994")`) ; `cancel_aborts_and_kills_a_slow_read` (`query` d'un `sleepEachRow` : `Cancelled` en moins d'1 s, puis le `query_id` absent de `system.processes` en moins de 2 s, puis une autre requête réussit). Manager (`tests/manager_clickhouse.rs`) : `open_workspace_reports_clickhouse_capabilities_and_database` (dialecte `clickHouse`, `gridEditing` faux, `throughput` vrai, base `tablemax_test`) et `sidebar_and_page_through_the_manager` (liste des objets, `table_count`).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib clickhouse && eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test clickhouse_driver --test manager_clickhouse` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint && pnpm test` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): session, databases, objects, catalog, counts and cancel`

---

### Task 8: Grille et structure ClickHouse : table_info, DDL, pages, filtres

**Taille :** M · **Dépend de :** Task 7 · **Parallèle avec :** —

**Files:**
- Modify: `src-tauri/src/driver/clickhouse/meta.rs`, `src-tauri/src/driver/clickhouse/session.rs`, `src-tauri/src/manager.rs` (refus des chemins d'édition), `src-tauri/tests/clickhouse_driver.rs`, `src-tauri/tests/manager_clickhouse.rs`

**Interfaces:**
- Consumes : `types::base_type`, `is_nullable` (Task 5) ; `TableInfo.order_key`, `query::build_page` (Task 3).
- Produces :
  - `table_info(obj)` : colonnes de `system.columns` (`type_name` = type complet, `base_type` = `types::base_type`, `nullable`, `default` = expression d'un `DEFAULT`, `generated` pour `MATERIALIZED` / `ALIAS`, `binary` pour un état d'agrégat, `comment`) ; `primary_key` vide, `row_key` `None`, `has_rowid` faux ; `indexes` = l'entrée primaire `{ name: "primary key", columns: <expressions de system.tables.primary_key>, unique: false, primary: true, definition: Some("PRIMARY KEY (…)") }` (absente sans clé) puis les index de saut `{ name, columns: [expr], unique: false, primary: false, definition: Some("INDEX <name> <expr> TYPE <type> GRANULARITY <g>") }` ; `foreign_keys` vide ; `order_key` = premières colonnes simples de `sorting_key` (arrêt au premier élément qui n'est pas un nom de colonne) ; `kind` selon le moteur ; `NotFound` si absent.
  - `table_ddl(obj)` : `SHOW CREATE TABLE`, ou `SHOW CREATE DICTIONARY` pour le moteur `Dictionary`.
  - Requêtes de TableMax : `settings_for(Internal, …)` porte `stream_like_engine_allow_direct_select=0`.
  - `manager` : `changes_apply`, `changes_preview` et `cell_value` refusent (`Invalid`, « not supported by this connection ») quand `capabilities(kind).grid_editing` est faux, avant toute instruction et avant de prendre le verrou de commit.

- [ ] **Step 1: Tests qui échouent** (intégration) : `table_info_columns_keys_and_indexes` (`LowCardinality(Nullable(String))` nullable de base `String`, `DEFAULT`, `MATERIALIZED`, `ALIAS`, commentaire, clé primaire non unique, index de saut `bloom_filter`, `row_key` absent, `order_key` = préfixe simple de `ORDER BY (event_date, user_id, toStartOfHour(ts))`) ; `ddl_of_table_view_materialized_view_and_dictionary` ; `page_orders_by_sorting_key_then_user_sort` ; `every_type_through_a_page` (table `types_zoo` d'une rangée par famille, lue par `table_page` : mêmes cellules que `every_type_maps_to_a_cell`) ; `filters_bind_typed_parameters` (chaque opérateur sur `UInt64` au-delà de 2^53, `DateTime64(3)`, `LowCardinality(Nullable(String))`, `Enum8`, `Decimal(18, 4)`) ; `contains_escapes_like_metacharacters` (`50%`, `a_b`, `c\d` trouvent exactement leurs lignes) ; `any_column_contains_skips_aggregate_states` ; `odd_identifiers_round_trip` (base, table et colonnes nommées avec `` ` ``, `\`, `'`, `"`, espace, emoji : page, tri, filtre, DDL) ; `filtered_count_capped` ; manager `changes_apply_refused_on_clickhouse` (rien n'est envoyé : le compte de lignes de la table ne bouge pas).
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test clickhouse_driver --test manager_clickhouse` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): table structure, DDL, grid pages and typed filters`

---

### Task 9: Éditeur SQL ClickHouse (backend) : execute, session serveur, garde readonly, plafond, historique

**Taille :** M · **Dépend de :** Task 4, Task 8 · **Parallèle avec :** —

**Files:**
- Modify: `src-tauri/src/driver/clickhouse/session.rs`, `src-tauri/src/history.rs` (`has_credentials`), `src-tauri/tests/clickhouse_driver.rs`, `src-tauri/tests/manager_clickhouse.rs`

**Interfaces:**
- Consumes : `safety::classify(ClickHouse, …)`, `safety::clickhouse_output` (Task 4) ; `settings_for`, annulation (Task 7).
- Produces :
  - `execute(sql)` : session serveur née à la première instruction (`session_id = tablemax-<uuid>`, `session_timeout = 3600` ; si le serveur refuse cette durée, une seule nouvelle tentative sans elle, retenue) ; `session_check = 1` ensuite ; la base de la connexion envoyée à la première requête seulement ; une instruction classée lecture → `UserRead` (rejouable), sinon `UserWrite` ; `readonly = 1` : `FORMAT` ajouté à une lecture en `Append` ; réponse au format `TabSeparatedWithNamesAndTypes` (en-tête `X-ClickHouse-Format`, ou en-tête absent et format demandé) → `ResultSet` plafonné à `MAX_RESULT_ROWS` (`truncated`, réponse abandonnée) ; autre format avec un corps → `ResultSet` d'une colonne `result` (`String`), une rangée par ligne, même plafond ; corps vide → pas de résultat ; `rows_affected` = `written_rows` d'une écriture s'il est non nul.
  - Session expirée (code 372) → `ConnectionLost` et `is_lost()` vrai ; « session verrouillée » (code 373) → nouvel essai toutes les 100 ms pendant `CANCEL_TIMEOUT`, puis `Query` « the previous query is still stopping ».
  - `pub(crate) async fn execute_as(&self, sql: &str, kind: RequestKind) -> AppResult<StatementOutcome>` (utilisée par `execute` ; exposée aux tests de la garde).
  - `history::has_credentials` : vrai aussi pour un appel (mot suivi de `(`) à `remote`, `remoteSecure`, `mysql`, `postgresql`, `mongodb`, `redis`, `s3`, `s3Cluster`, `gcs`, `azureBlobStorage`, `url`, `hdfs`, `odbc`, `jdbc`, `iceberg*`, `deltaLake`, `hudi` (insensible à la casse).

- [ ] **Step 1: Tests qui échouent.** Unitaire : `has_credentials_clickhouse_table_functions` (`SELECT * FROM s3('…', 'KEY', 'SECRET')` exclu ; `SELECT url FROM t` gardé). Intégration (chaque URL) : `execute_select_names_types_rows` ; `execute_insert_reports_written_rows` ; `server_session_keeps_use_set_and_temporary_tables` ; `own_format_clause_is_shown_as_text` (`SELECT number FROM numbers(3) FORMAT JSONEachRow` → colonne `result`, 3 rangées) ; `rows_capped_and_query_stopped` (`SELECT number FROM numbers(1000000000)` → 10 000 rangées, `truncated`, rendu en moins de 2 s, `query_id` absent de `system.processes` en moins de 2 s) ; `mid_stream_exception_is_an_error` (`SELECT number, repeat('x', 1000) AS pad, throwIf(number = 5000, 'boom') FROM numbers(10000) SETTINGS max_block_size = 100, max_threads = 1` : quelques Mo partent avant l'exception, sous le plafond de 10 000 rangées → `Query` contenant `boom`, aucun résultat partiel) ; `read_guard_refuses_a_write_sent_as_read` (`execute_as("INSERT …", UserRead)` → erreur du serveur, table inchangée) ; `read_guard_does_not_stick_to_the_session` (une lecture puis un `INSERT` dans la même session réussit) ; `readonly_user_sql_tab` (`reader` : `SELECT` → noms et types, `USE` accepté, `INSERT` refusé avec le message du serveur) ; `cancel_slow_select_frees_the_session` (moins d'1 s, puis `SELECT 1` dans la même session) ; `cancel_insert_select_is_killed` (`INSERT INTO t SELECT sleepEachRow(0.5), number FROM numbers(100) SETTINGS max_block_size = 1` : après annulation, le `query_id` disparaît de `system.processes` en moins de 2 s et la table a moins de 100 lignes) ; `expired_server_session_is_connection_lost` (durée de session de test 1 s, attente 3 s) ; `two_statements_are_refused`. Manager : `execute_batch_on_prod_confirms_clickhouse_writes_only` (safe mode `confirmWrites` : `SELECT` passe, `ALTER … DELETE` → `ConfirmationRequired`).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib history && eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test clickhouse_driver --test manager_clickhouse` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Si `read_guard_does_not_stick_to_the_session` montre qu'un réglage d'URL reste dans la session serveur, la garde `readonly = 2` n'est envoyée que hors session (requêtes de TableMax) et le PR le dit.
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint && pnpm test` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): SQL tabs with a server session, read guard, row cap and real cancel`

---

### Task 10: Interface : types, dialecte et capacités ClickHouse

**Taille :** M · **Dépend de :** Task 1 · **Parallèle avec :** Tasks 3, 5, 6

**Files:**
- Create: `src/features/editor/clickhouseDialect.ts` (+ `clickhouseDialect.test.ts`)
- Modify: `src/lib/types.ts` (`DriverKind` et `Dialect` : `"clickHouse"`), `src/lib/sqlIdent.ts` (+ test), `src/lib/copyFormats.ts` (+ test), `src/stores/workspaces.ts` (`sqlCapabilities`, `defaultSchema`) (+ test), `src/stores/session.ts` (`dialectOf`), `src/features/editor/SqlEditor.tsx` (`DIALECTS`, `FORMAT_LANGUAGE`), `src/features/editor/completion.ts` (`LANG`), `src/features/connections/connectionDraft.ts` et `src/lib/connectionUrl.ts` (entrées minimales que `tsc` exige : port 8123, schéma `clickhouse` ; comportement complet à la Task 12), `src/features/connections/DriverTile.tsx` (monogramme `CH`, tuile neutre), `src/lib/strings.ts` (`driver.clickHouse = "ClickHouse"`), et tout enregistrement par `DriverKind` / `Dialect` que `tsc` signale

**Interfaces:**
- Produces :
  - `clickhouseDialect.ts` : `export const ClickHouse: SQLDialect` (`SQLDialect.define` : mots-clés dont `PREWHERE SAMPLE FINAL ARRAY JOIN GLOBAL ANY ASOF SETTINGS FORMAT TTL PARTITION ENGINE CODEC MATERIALIZED ALIAS EPHEMERAL OPTIMIZE SYSTEM KILL`, types de la spec §6.3, fonctions courantes (`count`, `uniq`, `uniqExact`, `quantile`, `groupArray`, `arrayJoin`, `toDate`, `toStartOfHour`, `toDateTime64`, `formatReadableSize`, `if`, `multiIf`…), `backslashEscapes: true`, `hashComments: true`, `identifierQuotes: "`\""`, pas de chaînes entre guillemets doubles) ; `export const CLICKHOUSE_RESERVED: Set<string>`.
  - `sqlIdent.ts` : `quoteIdent("clickHouse", s)` (accents graves, `\` et `` ` `` échappés par `\`) ; `quoteString("clickHouse", s)` (`\` → `\\`, `'` → `\'`) ; `bytesLiteral("clickHouse", hex)` → `unhex('…')` ; `RESERVED.clickHouse`. Miroir exact de `sql.rs` / des littéraux de la Task 3.
  - `copyFormats.ts` : `INSERT INTO `db`.`t` (…) VALUES (…)` en littéraux ClickHouse.
  - `workspaces.ts` : `sqlCapabilities("clickHouse")` = la valeur Rust de la Task 1 (`gridEditing`, `routines`, `foreignKeys`, `databaseSwitch` faux) ; `defaultSchema("clickHouse", schemas, database)` = la base si elle est listée, sinon `default`.
  - `SqlEditor.tsx` : `DIALECTS.clickHouse = ClickHouse`, `FORMAT_LANGUAGE.clickHouse = "clickhouse"`.

- [ ] **Step 1: Tests qui échouent** : `quote_ident_and_literals_clickhouse` (mêmes exemples que les tests Rust de la Task 3) ; `reserved_words_clickhouse` ; `insert_copy_clickhouse` (`Text` avec `\` et `'`, `BigInt` nu, `Bytes` → `unhex`, `Null`, `Temporal` entre apostrophes) ; `clickhouse_capabilities_mirror_rust` (objet attendu écrit en dur, identique au JSON Rust) ; `default_schema_clickhouse` ; `clickhouse_dialect_highlights_hash_comments_and_backslash_strings` ; `format_uses_clickhouse_language`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/lib src/stores src/features/editor` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; ClickHouse reste invisible (le formulaire ne le propose pas avant la Task 12).
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): ClickHouse dialect, quoting and capabilities in the interface`

---

### Task 11: Éditeur SQL ClickHouse (interface) : lexer, découpage, LIMIT automatique, complétion

**Taille :** M · **Dépend de :** Task 10 · **Parallèle avec :** Tasks 4, 7, 12, 13

**Files:**
- Modify: `src/features/editor/sqlLexer.ts`, `src/features/editor/splitStatements.ts`, `src/features/editor/autoLimit.ts`, `src/features/editor/completion.ts` (+ les tests voisins de chacun)

**Interfaces:**
- Produces :
  - `tokenize(sql, "clickHouse")` : chaînes `'…'` avec échappements `\` et apostrophes doublées, identifiants `"…"` et `` `…` `` avec échappements `\`, commentaires `--`, `#`, `#!`, `/* */` imbriqués, heredocs `$tag$…$tag$`, paramètres `{name:Type}` en un seul jeton.
  - `splitStatements(sql, "clickHouse")` : découpe aux `;` hors de ces formes.
  - `applyAutoLimit(sql, "clickHouse", n)` : `LIMIT n` inséré avant une clause `SETTINGS` ou `FORMAT` de niveau 0, sinon en fin ; un `LIMIT k BY …` ne compte pas comme limite ; rien si un `LIMIT` de niveau 0 existe ou si l'instruction n'est pas un `SELECT` / `WITH`.
  - Complétion : mots-clés, types et fonctions de `clickhouseDialect.ts` ; identifiants insérés entre accents graves seulement quand il le faut.

- [ ] **Step 1: Tests qui échouent** : `lexes_clickhouse_strings_comments_heredocs_params` ; `splits_clickhouse_statements` (`;` dans `'a\';b'`, dans `# …`, dans `$x$…$x$`) ; `auto_limit_before_settings_and_format` (`SELECT * FROM t SETTINGS max_threads = 1` → `SELECT * FROM t LIMIT 300 SETTINGS max_threads = 1`) ; `auto_limit_ignores_limit_by` ; `auto_limit_keeps_existing_limit_and_skips_writes` ; `completion_offers_clickhouse_functions_and_types` (`uniqEx` → `uniqExact`, `LowCard` → `LowCardinality`) ; `current_statement_highlight_clickhouse`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/editor` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS, cas des autres dialectes inchangés.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): SQL editor lexing, statement split, auto LIMIT and completion`

---

### Task 12: Formulaire de connexion et URL ClickHouse

**Taille :** M · **Dépend de :** Task 10 · **Parallèle avec :** Tasks 4, 7, 11, 13 (avec 13, seul `strings.ts` est commun)

**Files:**
- Modify: `src/features/connections/ConnectionForm.tsx` (+ test), `src/features/connections/connectionDraft.ts` (+ test), `src/features/connections/SslSection.tsx`, `src/features/connections/UrlImportDialog.tsx`, `src/lib/ssl.ts` (+ test), `src/lib/connectionUrl.ts` (+ test), `src/lib/strings.ts`, et la lecture de `ipc.appFlags()` (dans le formulaire, ou le crochet partagé si la Task 6 du plan MongoDB l'a déjà créé)

**Interfaces:**
- Consumes : `AppFlags.clickhouse` (Task 1), `DriverKind` `"clickHouse"` (Task 10).
- Produces :
  - Le formulaire propose « ClickHouse » seulement si `appFlags.clickhouse` ; champs : hôte, port, utilisateur (indication `default`), mot de passe (trousseau / demander / vide), base, TLS, SSH.
  - `sslModesFor("clickHouse")` = `disable`, `require`, `verifyCa`, `verifyFull` ; `withSslMode` / `normalize` : un `prefer` devient `disable`, et un mode par défaut ClickHouse vaut `verifyFull` pour un hôte distant direct, `disable` en local ou derrière SSH.
  - Port : 8123 en `disable`, 8443 sinon ; il suit le mode TLS tant qu'il vaut l'autre défaut ; un port saisi n'est jamais changé.
  - Avertissement sous le port pour 9000 et 9440 : « TableMax uses the HTTP interface (8123, or 8443 with TLS) ».
  - `connectionUrl.ts` : `toConnectionUrl` → `clickhouse://user@host:port/db?sslmode=…&ssh=…` (jamais de mot de passe ; `sslmode=disable` omis en local / SSH) ; `parseConnectionUrl("clickhouse://…")` → `kind: "clickHouse"`, port par défaut selon `sslmode` (8123 / 8443), `prefer` → `disable`, mot de passe proposé au trousseau et jamais gardé dans l'URL, port natif signalé dans les avertissements.

- [ ] **Step 1: Tests qui échouent** : `clickhouse_hidden_without_flag` ; `clickhouse_shown_with_flag` ; `default_port_follows_tls_until_edited` ; `ssl_modes_without_prefer` ; `prefer_becomes_disable` ; `native_port_warns` ; `clickhouse_url_round_trip` (avec SSH, TLS, base) ; `clickhouse_url_never_keeps_password` ; `tls_risk_warning_for_remote_http` (avertissement « en clair » existant en `disable` vers un hôte distant).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/connections src/lib` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. Vérification manuelle (`TABLEMAX_EXPERIMENTAL=clickhouse pnpm dev`, pile de test lancée) : créer « ClickHouse local » vers `127.0.0.1:18123` (`tablemax` / `tablemax`), Test puis Connect, voir les bases et les tables ; passer en `verifyFull` : le port devient 8443 ; notes et capture dans la PR.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): connection form, TLS defaults and clickhouse:// URLs`

---

### Task 13: Grille et structure côté interface : lecture seule expliquée, ILIKE, index de saut

**Taille :** S · **Dépend de :** Task 10 · **Parallèle avec :** Tasks 4, 7, 11, 12 (avec 12, seul `strings.ts` est commun)

**Files:**
- Modify: `src/features/grid/editing.ts` (+ test), `src/features/grid/useTableEditing.ts`, `src/features/grid/TableDataTab.tsx` (+ test), `src/features/grid/filterDrafts.ts` (+ test), `src/features/structure/indexDetails.ts` (+ test), `src/lib/strings.ts`

**Interfaces:**
- Produces :
  - `readOnlyReason(info, caps)` : `!caps.gridEditing` → `strings.grid.readOnlyEngine` (« Read-only: rows of this database cannot be edited in the grid yet. Use the SQL editor to change data. »), avant les raisons « vue » et « pas de clé » ; `rowKeyIssue` et l'éditabilité d'une cellule suivent ; `useTableEditing` reçoit les capacités du workspace (`capabilitiesOf`).
  - `opsFor("clickHouse", column)` inclut `ilike`.
  - `indexDetails(definition)` : `type` lu après un mot `TYPE` de niveau 0 (définition ClickHouse `INDEX … TYPE bloom_filter(0.01) GRANULARITY 4` → `bloom_filter(0.01)`) ; les définitions PostgreSQL / SQLite donnent le même résultat qu'avant.

- [ ] **Step 1: Tests qui échouent** : `engine_read_only_reason_wins` (table ClickHouse sans clé : message moteur, pas celui de la clé) ; `sql_capabilities_keep_existing_reasons` ; `no_add_row_nor_pending_panel_without_grid_editing` ; `ilike_offered_for_clickhouse` ; `index_type_from_clickhouse_definition` ; `index_details_unchanged_for_postgres_and_sqlite`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/grid src/features/structure` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): read-only grid explained by capability, ILIKE filters, skip index types`

---

### Task 14: Export de fichiers depuis ClickHouse (`Session::stream_rows`)

**Taille :** S · **Dépend de :** Task 9, Task 2 du plan import-export (`2026-12-08-tablemax-import-export-01.md`, « Lecture en flux des drivers SQL, valeurs entières ») · **Parallèle avec :** —

**Files:**
- Modify: `src-tauri/src/driver/clickhouse/tsv.rs` (`Fidelity::Whole`), `src-tauri/src/driver/clickhouse/session.rs` (`stream_rows`), `src-tauri/tests/stream_rows.rs` (cas ClickHouse)

**Interfaces:**
- Consumes : `RowBatch`, `RowSender`, `STREAM_BATCH_ROWS`, `value::bytes_whole` (plan import-export, Task 2).
- Produces : `Fidelity::Whole` (texte, JSON et octets entiers) ; `ClickHouseSession::stream_rows(stmt, out)` selon le contrat du plan import-export : `Columns` une fois, puis des `Rows` d'au plus `STREAM_BATCH_ROWS` ; pas de plafond ; requête `Internal` ; récepteur fermé → requête abandonnée, `Cancelled`, session utilisable ; annulation par `canceller()` → `Cancelled` ; plus d'une instruction (`safety`, code après un `;`) → `Invalid` avant tout envoi.

- [ ] **Step 1: Tests qui échouent** : dans `tests/stream_rows.rs`, ClickHouse ajouté à la boucle de `streams_every_row_without_cap`, `values_are_whole`, `stream_with_params`, `stream_is_incremental`, `cancel_stops_the_stream`, `dropped_receiver_stops_and_session_survives`, `stream_refuses_two_statements` ; unitaire `whole_fidelity_keeps_every_byte`.
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test stream_rows` → Expected: FAIL sur les cas ClickHouse.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS ; manuel : exporter une table ClickHouse d'un million de lignes en CSV depuis la barre latérale (progression, annulation, fichier complet).
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): stream rows for file export`

---

### Task 15: Démo, documentation, vérification manuelle, fin du drapeau expérimental

**Taille :** M · **Dépend de :** Tasks 1 à 14 · **Parallèle avec :** —

**Files:**
- Create: `scripts/demo/clickhouse.sql`, `docs/notes/clickhouse-01-manual-check.md`, `docs/notes/clickhouse-01-followups.md`
- Modify: `scripts/demo-db.sh` (base `tablemax_demo` : table `events` MergeTree `ORDER BY (event_date, user_id)` d'un million de lignes générées par `numbers()`, vue matérialisée `daily_events` en `SummingMergeTree`, dictionnaire `country_names`, vue `recent_events` ; connexion « Demo · ClickHouse », mot de passe « demander », comme les autres connexions de démo), `docs/DEMO.md` (étape ClickHouse), `README.md` (section ClickHouse : interface HTTP, ports, TLS, SSH, utilisateurs en lecture seule, versions testées, grille en lecture seule), `CLAUDE.md` (moteurs gérés), `src-tauri/CLAUDE.md` (module `driver/clickhouse/`, réglages envoyés, `TABLEMAX_TEST_CLICKHOUSE_*`), `src-tauri/src/flags.rs` (retrait de `clickhouse` : plus de `ensure_clickhouse_enabled` ni d'`AppFlags.clickhouse`) et ses usages, `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/features/connections/ConnectionForm.tsx`, `scripts/test-dbs.sh` (`clickhouse` retiré de `TABLEMAX_EXPERIMENTAL`)

**Interfaces:**
- Consumes : tout ce qui précède.
- Produces : ClickHouse visible et utilisable sans drapeau ; `flags.rs` garde les autres fonctions expérimentales.

- [ ] **Step 1: Tests qui échouent** : `clickhouse_visible_without_flag` (TS) ; `clickhouse_connects_without_flag` (Rust) ; `bash scripts/demo-db.sh --no-register` crée la base (vérifié par `clickhouse-client` dans le conteneur : `events` a 1 000 000 lignes, la vue matérialisée et le dictionnaire existent).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test && pnpm test:rust` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust && bash scripts/check-no-secrets.sh` → Expected: PASS ; parcours manuel complet consigné dans `docs/notes/clickhouse-01-manual-check.md` avec captures : connexion directe HTTP, HTTPS `verifyFull`, par SSH ; barre latérale (tables, vues, vue matérialisée, dictionnaire) ; grille avec tri, filtres (dont `ILIKE` et « contient » avec `%`), comptes ; structure et DDL ; éditeur SQL (complétion, formatage, LIMIT auto, `USE` qui tient, annulation d'une requête longue, résultat tronqué à 10 000 lignes) ; safe mode sur une connexion `prod` ; utilisateur `reader`.
- [ ] **Step 5: Commit** — `✨ feat(clickhouse): demo data, docs, and ClickHouse out of the experimental flag`
