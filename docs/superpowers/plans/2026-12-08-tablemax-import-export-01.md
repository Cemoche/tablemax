# TableMax — Import / export étape 1 « CSV, JSON, SQL » — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Exporter une table, une grille filtrée, la page affichée, des lignes sélectionnées ou le résultat complet d'une requête en CSV, JSON ou `INSERT` SQL, en flux et annulable ; importer un CSV dans une table existante ou nouvelle, dans une transaction, avec la ligne fautive en cas d'erreur et le safe mode respecté — sans aucune permission Tauri ajoutée.

**Architecture:** Backend : un socle `src-tauri/src/transfer/` (jobs annulables, fichier partiel renommé à la fin, boîtes natives ouvertes depuis Rust, événements `TransferEvent`) ; deux capacités nouvelles des sessions SQL, `Session::stream_rows` (lecture en flux, valeurs entières, sans plafond) et `Session::insert_batches` (`driver/bulk.rs` : INSERT multi-lignes dans une transaction, diagnostic de la ligne fautive) ; les formats d'écriture (`transfer/formats.rs`) alignés sur la copie par un fichier de cas commun ; la lecture CSV (`transfer/csv_in.rs`, crate `csv`). Les exports et imports de table tournent sur une connexion dédiée (`SessionManager::open_job_session`), l'export d'un résultat SQL sur la session de l'onglet. Frontend : `src/features/transfer/` (fenêtres d'export et d'import, progression, centre des transferts) et `src/stores/transfers.ts`.

**Tech Stack:** Rust `csv` 1.3 (lecture seulement), `tauri-plugin-dialog` 2.8 côté Rust (déjà présent), tokio `mpsc` bornés + `spawn_blocking` ; aucune nouvelle dépendance frontend.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-import-export-design.md` (§3 objectifs, §4 non- et anti-objectifs, §5 architecture, §6 décisions, §7 relations) · epic #12.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, I/O asynchrones et annulables, secrets seulement dans le trousseau, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`, couleurs par jetons, focus ring, infobulles `tip()`, `softDisabled`).
- **Aucun chemin venu du webview** : aucune commande ne prend de chemin ; la boîte d'enregistrement ou d'ouverture est ouverte par Rust (`transfer::dialog`, `blocking_*` dans `spawn_blocking`) ; le chemin d'un fichier ouvert reste côté Rust derrière un identifiant opaque (durée de vie `PICK_TTL` = 10 min). Les structures de requête ont `#[serde(deny_unknown_fields)]`. `src-tauri/capabilities/default.json` reste `["core:default"]` (test `capabilities_stay_core_default`).
- **Fichier final jamais partiel** : écriture dans `<dossier>/.<nom>.<8 hex>.tablemax-part` (même dossier, `create_new`), `sync_all` puis `rename` vers le nom choisi ; annulation, erreur, abandon du job ou sortie de l'app suppriment le fichier partiel ; un fichier existant au nom choisi n'est remplacé qu'au `rename`.
- **Mémoire bornée** : lots de lecture `STREAM_BATCH_ROWS` = 256 lignes dans un canal de `STREAM_QUEUE` = 4 lots ; morceaux d'écriture `CHUNK_BYTES` = 64 Kio dans un canal de `CHUNK_QUEUE` = 8 ; import : lots de `bulk::rows_per_batch(n)` = `clamp(30 000 / n, 1, 500)` lignes dans un canal de 4 lots. Jamais de résultat ou de fichier entier en mémoire.
- **Pas d'I/O bloquante sur le runtime async** : écriture et lecture de fichiers, analyse CSV et appels rusqlite dans des threads `spawn_blocking`, reliés à l'async par des canaux tokio bornés (`blocking_send` / `blocking_recv`).
- **Annulable** : `transfer_cancel(jobId)` pose le drapeau du job et renvoie l'annulation du driver toutes les `CANCEL_RESEND_INTERVAL` jusqu'à la fin du job ou `CANCEL_TIMEOUT` (comme `changes_cancel`) ; la fermeture d'un workspace annule ses jobs ; la sortie de l'app (`RunEvent::Exit`) supprime les fichiers partiels.
- **Jobs** : au plus `MAX_JOBS_PER_WORKSPACE` = 4 par workspace (`Invalid`, « too many transfers running in this workspace »). Un job émet des `progress` au plus toutes les `PROGRESS_EVERY` = 200 ms, puis **exactement un** événement final (`finished`, `failed` ou `cancelled`).
- **Connexions** : export ou import d'une table = connexion dédiée (`open_job_session` : paramètres du workspace, même tunnel, même règle de trousseau, base choisie par `switch_database`, fermée à la fin du job) ; export d'un résultat SQL = session de l'onglet, dans son créneau de batch. Une session de documents (MongoDB) est refusée (`Invalid`, « not supported by this connection »).
- **Valeurs entières à l'export** : lecture `Fidelity::Whole` (texte, JSON et octets complets ; `CellValue::Bytes.hex_preview` porte alors `len * 2` chiffres) ; un `LongText` ou des octets partiels arrivant au formateur font échouer le job (`Invalid`), jamais une valeur coupée dans un fichier.
- **Formats = copie** (`src/lib/copyFormats.ts`) ; différences voulues, toutes dans `src-tauri/tests/fixtures/transfer/formats.json` : une fin de ligne après le dernier enregistrement (CSV, SQL) ou après `]` (JSON), et `""` pour un enregistrement CSV d'un seul champ vide. Flottants : texte de `Number#toString` de JavaScript.
- **Import** : une transaction, tout ou rien ; pas de savepoint ; attentes de verrou bornées par `dml::apply_lock_timeout_secs()` ; MySQL avec `STRICT_ALL_TABLES` sur la connexion d'import ; valeurs liées en texte (PostgreSQL `CAST($n::text AS <type de base>)`), binaire : champ `0x<hex>` → octets ; erreur → `failed` avec `line` (ligne physique du début de l'enregistrement, 1 = première ligne du fichier) ou la plage du lot.
- **Safe mode** : import = écritures → sans `confirmed`, `ConfirmationRequired` (message `"0"`) sur un mode qui confirme les écritures, **avant** d'ouvrir une connexion ou de lire le fichier au-delà de l'aperçu ; export d'un résultat SQL = `needs_confirmation(mode, [Read])` (seul `ConfirmAll` demande) ; export de table : jamais.
- **Capacités** : pas de nouveau drapeau ; entrées d'export si `!capabilities.documents`, d'import si `capabilities.gridEditing`.
- Pas de nouveau raccourci clavier (actions de palette sans raccourci).
- Dépendance ajoutée : `csv = "1.3"` (Task 4) ; aucune crate d'encodage (Windows-1252 écrit à la main) ; `grep -c aws-lc src-tauri/Cargo.lock` reste `0`.
- Aucun secret dans un événement, un message, un log ou un fichier ; aucune donnée ailleurs que vers la base et le fichier choisi par l'utilisateur.

## Review Focus

1. **Gros volumes sans mémoire qui gonfle ni gel** : 25 000 lignes et plus passent au-delà de `MAX_RESULT_ROWS`, le driver envoie au fil de la lecture (le premier lot arrive avant la fin de la requête), l'interface reste fluide → tests `streams_every_row_without_cap`, `stream_is_incremental` (Task 2), `export_table_csv_streams_all_rows` (Task 7), `reads_a_large_file_incrementally` (Task 4).
2. **Annulation et fichiers** : annuler un export ne laisse ni fichier final ni fichier partiel, un fichier existant au même nom survit ; annuler un import n'écrit aucune ligne ; la session reste utilisable → `export_cancel_leaves_no_file`, `existing_file_survives_a_cancelled_export` (Task 7), `import_cancel_rolls_back` (Task 10), `cancel_stops_the_stream` (Task 2).
3. **Fidélité** : texte de 20 000 caractères, JSON, octets, entiers > 2^53, décimaux, flottants, NULL contre chaîne vide ; un aller-retour export CSV → import redonne les mêmes lignes sur chaque moteur ; les fichiers et la copie donnent le même texte → `values_are_whole` (Task 2), `formats_match_the_shared_fixture` et `copy_formats_match_the_shared_fixture` (Task 3), `csv_round_trip_is_identical` (Task 10), `export_sql_round_trips` (Task 7).
4. **Safe mode et écritures** : import sur une connexion prod refusé sans confirmation avant toute connexion ; résultat SQL qui n'est pas une lecture refusé avant tout ; nouvelle table annulée avec l'import (supprimée sur MySQL) → `import_needs_confirmation_on_prod` (Task 10), `export_result_refuses_writes` (Task 11), `new_table_rolled_back_on_error` (Task 13).
5. **Ligne fautive** : une valeur refusée par la base au milieu d'un fichier de 10 000 lignes avec des champs multi-lignes avant elle donne la bonne ligne, et rien n'est écrit ; un conflit avec une ligne d'un lot précédent donne la plage du lot → `type_error_reports_line_and_writes_nothing` (Task 10), `failure_rolls_back_then_diagnoses_line`, `diagnosis_without_single_failure_reports_range` (Task 5).
6. **Surface d'attaque** : aucune commande ne lit ni n'écrit un chemin fourni par le webview, un champ `path` glissé dans une requête est refusé, les permissions Tauri ne bougent pas → `requests_reject_unknown_fields` (Tasks 7 et 10), `capabilities_stay_core_default` (Task 1).

## Ordre et parallélisme

| Vague | Tasks | Fichiers partagés |
|---|---|---|
| 1 | **1** ∥ **2** | aucun |
| 2 | **3** ∥ **4** ∥ **5** ∥ **6** (3, 4, 6 après 1 ; 5 après 2) | aucun entre elles |
| 3 | **7** (après 1, 2, 3 ; peut démarrer pendant 4, 5, 6) | aucun avec 4, 5, 6 |
| 4 | **8** (après 6, 7) ∥ **10** (après 4, 5, 7) | aucun entre elles |
| 5 | **9** (après 8) ∥ 10 si elle tourne encore | aucun entre elles |
| 6 | **11** (après 9, 10) → **12** → **13** → **14** | séquentielles (`strings.ts`, `types.ts`, `transfer/export.rs`, `ObjectSidebar.tsx`) |

Les fichiers `transfer/formats.rs` et `transfer/csv_in.rs` sont créés vides par la Task 1 pour que les Tasks 3 et 4 n'aient pas à toucher `transfer/mod.rs` ni `lib.rs`.

---

### Task 1: Socle « transfer » : jobs, fichier partiel, boîtes natives, connexion dédiée (backend)

**Files:**
- Create: `src-tauri/src/transfer/mod.rs`, `src-tauri/src/transfer/jobs.rs`, `src-tauri/src/transfer/file.rs`, `src-tauri/src/transfer/dialog.rs`, `src-tauri/src/transfer/formats.rs` (vide : `//! Export formats: filled by Task 3.`), `src-tauri/src/transfer/csv_in.rs` (vide : `//! CSV reading: filled by Task 4.`)
- Modify: `src-tauri/src/lib.rs` (`pub mod transfer;`, commande, sortie de l'app), `src-tauri/src/commands.rs` (`transfer_cancel`), `src-tauri/src/manager.rs` (`Transfers`, `open_job_session`, fermeture du workspace), `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`, `src-tauri/CLAUDE.md` (module `transfer/`)

**Dépend de :** aucune. **Parallèle avec :** Task 2. **Taille :** M.

**Interfaces:**
- Produces (`transfer/mod.rs`) :
  - `pub const MAX_JOBS_PER_WORKSPACE: usize = 4; pub const PROGRESS_EVERY: Duration = 200 ms;`
  - `#[derive(Debug, Clone, Serialize)] #[serde(tag = "event", content = "data", rename_all = "camelCase", rename_all_fields = "camelCase")] pub enum TransferEvent { Progress { rows: u64, bytes: u64, total_bytes: Option<u64> }, Finished { rows: u64, bytes: u64, notes: Vec<String> }, Failed { rows: u64, line: Option<u64>, error: AppError }, Cancelled { rows: u64 } }`
  - `#[derive(Debug, Clone, Serialize)] #[serde(rename_all = "camelCase")] pub struct TransferStart { pub job_id: String, pub file_name: String, pub path: String }` ; `pub type EventSink = Arc<dyn Fn(TransferEvent) + Send + Sync>`.
- Produces (`jobs.rs`) : `#[derive(Serialize, Clone, Copy)] pub enum JobKind { Export, Import }` ; `pub struct Transfers` avec `begin(&self, workspace_id: &str, kind: JobKind) -> AppResult<JobGuard>` (`Invalid` au-delà de la limite), `async fn cancel(&self, job_id: &str) -> AppResult<()>` (inconnu ou fini : `Ok`), `async fn cancel_workspace(&self, workspace_id: &str)` (annule et attend la fin, au plus `CANCEL_TIMEOUT`), `fn shutdown(&self)` (synchrone : drapeaux posés, fichiers partiels supprimés), `fn remember_pick(&self, path: PathBuf) -> String`, `fn pick(&self, id: &str) -> AppResult<PathBuf>` (`NotFound`, « the picked file expired, pick it again »), `fn forget_pick(&self, id: &str)` ; `pub struct Job` (`id`, `workspace_id`, `kind`, `is_cancelled()`, `set_canceller(Arc<dyn Canceller>)`, `set_part_path(Option<PathBuf>)`) ; `JobGuard` (`Deref<Target = Arc<Job>>`, son `Drop` marque le job fini et le retire) ; `pub struct Throttle` (`fn due(&mut self) -> bool`, vrai au plus une fois par `PROGRESS_EVERY`).
- Produces (`file.rs`) : `pub const CHUNK_BYTES: usize = 64 * 1024; pub const CHUNK_QUEUE: usize = 8;` ; `pub fn part_path(target: &Path) -> AppResult<PathBuf>` ; `pub struct FileSink` : `async fn create(target: PathBuf, job: &Job) -> AppResult<FileSink>` (thread d'écriture `spawn_blocking`, `BufWriter`, part enregistrée sur le job), `async fn write(&self, chunk: Vec<u8>) -> AppResult<()>` (canal borné ; l'erreur du thread remonte en `Io`), `async fn commit(self) -> AppResult<u64>` (flush, `sync_all`, `rename`, octets écrits), `async fn abort(self)` ; `Drop` sans `commit` supprime la part.
- Produces (`dialog.rs`) : `pub enum SaveKind { Csv, Tsv, Json, Sql }` ; `pub fn save_filters(kind) -> &'static [(&'static str, &'static [&'static str])]` ; `pub fn open_filters() -> …` (« CSV files » `csv`, `tsv`, `txt` puis « All files » `*`) ; `pub fn suggested_name(stem: &str, kind: SaveKind) -> String` (caractères `/ \ : * ? " < > |`, contrôles et point initial remplacés par `_`, 120 caractères au plus, extension ajoutée) ; `pub async fn pick_save(app: &AppHandle, stem: &str, kind: SaveKind) -> AppResult<Option<PathBuf>>` ; `pub async fn pick_open(app: &AppHandle) -> AppResult<Option<PathBuf>>`.
- Produces (manager) : `SessionManager::transfers(&self) -> Arc<Transfers>` ; `pub async fn open_job_session(&self, workspace_id: &str) -> AppResult<Arc<dyn Session>>` (comme `open_sql_session` mais non enregistrée comme onglet ; `Invalid` pour une connexion de documents) ; `workspace_safe_mode` devient `pub(crate)` ; `close_workspace` appelle d'abord `transfers.cancel_workspace`.
- Produces (commande) : `transfer_cancel(job_id: String) -> ()` ; `lib.rs` : `.build(…)?.run(|app, e| if let RunEvent::Exit = e { app.state::<SessionManager>().transfers().shutdown() })`.
- Produces (TS) : `TransferEvent`, `TransferStart` dans `types.ts` ; `ipc.transferCancel(jobId)`.

- [ ] **Step 1: Tests qui échouent.** Unitaires Rust : `part_file_is_renamed_on_commit` ; `part_file_is_removed_on_abort_and_drop` ; `existing_target_is_replaced_only_at_commit` (cible « old » : intacte après `abort`, remplacée après `commit`) ; `writer_error_surfaces_as_io` (dossier supprimé pendant l'écriture) ; `jobs_limit_per_workspace` (5e `begin` → `Invalid`, un autre workspace passe) ; `cancel_resends_until_finished` (canceller factice qui compte, job fini au 3e envoi) ; `cancel_workspace_cancels_only_its_jobs` ; `shutdown_removes_part_files` ; `pick_ids_expire` ; `throttle_limits_progress` (horloge tokio en pause) ; `suggested_name_is_safe` ; `save_filters_per_kind` ; `transfer_event_serde_shape` (`{"event":"failed","data":{"rows":3,"line":7,"error":{…}}}`) ; `capabilities_stay_core_default` (lit `capabilities/default.json` par `include_str!`). Manager (SQLite) : `job_session_is_dedicated` (la session du job répond pendant qu'une page est lue sur la navigation ; workspace inconnu → `NotFound`) ; `close_workspace_cancels_its_transfers`. TS : formes de `TransferEvent` et `TransferStart` dans `types.shape.test.ts`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib transfer && pnpm test src/lib/types.shape.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Reprendre la boucle de `changes_cancel` (constantes de `manager.rs`) pour `Transfers::cancel`. `pick_save` / `pick_open` : `app.dialog().file()`, `set_parent` de la fenêtre principale, filtres, `set_file_name`, `blocking_save_file` / `blocking_pick_file` dans `spawn_blocking` (le remplacement d'un fichier existant est demandé par la boîte native). Si la Task 11 MongoDB (#75) a déjà livré un export, déplacer ses morceaux (boîte d'enregistrement, fichier temporaire) ici au lieu de les recréer (spec §7).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust` → Expected: PASS ; `git diff --stat src-tauri/capabilities` vide.
- [ ] **Step 5: Commit** — `🏗️ refactor(transfer): job registry, part files and native dialogs for file transfers`

---

### Task 2: Lecture en flux des drivers SQL, valeurs entières

**Files:**
- Create: `src-tauri/tests/stream_rows.rs`
- Modify: `src-tauri/src/driver/mod.rs` (`RowBatch`, `Session::stream_rows`), `src-tauri/src/driver/postgres.rs`, `src-tauri/src/driver/mysql.rs`, `src-tauri/src/driver/sqlite.rs`, `src-tauri/src/value.rs` (`bytes_whole`)

**Dépend de :** aucune. **Parallèle avec :** Tasks 1, 3, 4, 6. **Taille :** M.

**Interfaces:**
- Produces (`driver/mod.rs`) : `pub enum RowBatch { Columns(Vec<ColumnMeta>), Rows(Vec<Vec<CellValue>>) }` ; `pub type RowSender = tokio::sync::mpsc::Sender<RowBatch>` ; `pub const STREAM_BATCH_ROWS: usize = 256; pub const STREAM_QUEUE: usize = 4;` ; dans `Session` : `async fn stream_rows(&self, stmt: &Statement, out: RowSender) -> AppResult<u64>` avec une implémentation par défaut qui renvoie `Invalid` (« not supported by this connection ») — les sessions factices des tests du manager n'ont donc pas à changer. Contrat : `Columns` une fois, puis des `Rows` d'au plus `STREAM_BATCH_ROWS` lignes ; aucune limite de lignes ; valeurs entières ; renvoie le nombre de lignes ; une annulation par `canceller()` → `Cancelled` ; récepteur fermé → arrêt de la lecture et `Cancelled`, la session reste utilisable ; plus d'une instruction → `Invalid`.
- Produces (`value.rs`) : `pub fn bytes_whole(b: &[u8]) -> CellValue` (`Bytes { len, hex_preview }` avec tous les octets).
- Interne à chaque driver : `enum Fidelity { Preview, Edit, Whole }` remplace le `full: bool` des décodeurs (`query` = `Preview`, `query_full` = `Edit`, `stream_rows` = `Whole` : texte, JSON **et** octets entiers). PostgreSQL : sans paramètre, `prepare` (types, refus des commandes multiples) puis `simple_query_raw` ; avec paramètres, `query_raw` sur l'enveloppe texte existante ; sous `gate` en lecture. MySQL : sans paramètre, le même garde « une seule instruction » que `execute` (sql_mode courant), puis `query_iter` ; avec paramètres, le chemin variables de session + `EXECUTE` lu par `query_iter` ; verrou de connexion tenu pendant le flux. SQLite : dans `with_conn`, `prepare` (refus d'un reste après la première instruction), itération des lignes et `blocking_send`.

- [ ] **Step 1: Tests qui échouent** (`tests/stream_rows.rs`, chaque test boucle sur PostgreSQL, MySQL/MariaDB et SQLite) : `streams_every_row_without_cap` (25 000 lignes, plus que `MAX_RESULT_ROWS`, toutes reçues, compte renvoyé) ; `values_are_whole` (texte de 20 000 caractères, JSON de 20 000 caractères, 1 000 octets → 2 000 chiffres hex, entier > 2^53, décimal `12345678901234567890.123456789`) ; `stream_with_params` (instruction filtrée de `query::build_page` sans `LIMIT`) ; `stream_is_incremental` (canal de capacité 1 jamais lu après le premier lot : la future `stream_rows` n'est pas terminée) ; `cancel_stops_the_stream` (`Cancelled`, puis `query("SELECT 1")` réussit) ; `dropped_receiver_stops_and_session_survives` ; `stream_refuses_two_statements`. Unitaire : `bytes_whole_keeps_every_byte`. Les tests existants de `query` / `query_full` restent inchangés.
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test stream_rows` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS, aucun test existant modifié.
- [ ] **Step 5: Commit** — `✨ feat(driver): stream every row of a statement with whole values`

---

### Task 3: Formats d'écriture CSV, JSON, INSERT et parité avec la copie

**Files:**
- Create: `src-tauri/tests/fixtures/transfer/formats.json`
- Modify: `src-tauri/src/transfer/formats.rs` (vide depuis la Task 1), `src-tauri/src/driver/dml.rs` (littéraux extraits de `render_preview`), `src/lib/copyFormats.test.ts`

**Dépend de :** Task 1. **Parallèle avec :** Tasks 2, 4, 5, 6. **Taille :** M.

**Interfaces:**
- Produces (`driver/dml.rs`) : `pub fn text_literal(d: Dialect, s: &str) -> String` et `pub fn bytes_literal(d: Dialect, b: &[u8]) -> String`, extraits de `render_preview` qui les utilise (aucun changement de sortie).
- Produces (`transfer/formats.rs`) :
  - `pub enum LineBreak { Crlf, Lf }` (serde camelCase : `"crlf"`, `"lf"`) ; `pub struct CsvOptions { pub delimiter: char, pub header: bool, pub null_text: String, pub line_break: LineBreak, pub bom: bool }` (`Default` : `,`, en-tête, `""`, CRLF, sans BOM) ; `pub fn check_delimiter(c: char) -> AppResult<()>` (un caractère, ni `"`, ni CR, ni LF).
  - `pub struct CsvEncoder` (`new(CsvOptions)`, `fn start(&self) -> String` = BOM éventuel, `fn header(&self, names: &[String]) -> String`, `fn record(&self, fields: &[String]) -> String` : guillemets si le champ contient le délimiteur, `"`, CR ou LF ; un enregistrement d'un seul champ vide → `""` ; fin de ligne incluse) — public pour l'export MongoDB (spec §7).
  - `pub fn csv_text(v: &CellValue, null_text: &str) -> AppResult<String>` ; `pub fn json_text(v: &CellValue) -> AppResult<String>` (JSON stocké validé par `serde_json::from_str::<serde::de::IgnoredAny>` puis compacté hors chaînes, sinon chaîne JSON) ; `pub fn sql_literal(d: Dialect, v: &CellValue) -> AppResult<String>` (booléens `1`/`0` sur SQLite, `TRUE`/`FALSE` ailleurs ; textes par `dml::text_literal`, octets par `dml::bytes_literal`) ; les trois refusent `LongText` et les octets partiels (`Invalid`, « a value was cut before export »).
  - `pub fn js_number_text(f: f64) -> String` (algorithme `Number::toString` d'ECMAScript : chiffres les plus courts, exposant au-delà de 1e21 et sous 1e-6, `-0` → `0`).
  - `pub struct JsonArrayWriter` (`fn start() -> String`, `fn object(&mut self, names: &[String], row: &[CellValue]) -> AppResult<String>`, `fn end(&self) -> String` : `[\n  {\n    "k": v\n  },\n  …\n]\n`, `[]\n` sans ligne ; nom en double : dernière valeur à la place de la première).
  - `pub struct InsertWriter` (`new(d, table: &ObjectRef, names: &[String], rows_per_statement: u32)`, `fn prelude(&self, drop_table: bool, ddl: Option<&str>) -> String` (`DROP TABLE IF EXISTS <t>;` et le DDL terminé par `;`), `fn row(&mut self, row: &[CellValue]) -> AppResult<Option<String>>` (renvoie un `INSERT` complet quand `rows_per_statement` lignes sont réunies), `fn finish(&mut self) -> Option<String>`).
- Produces (fixture) : `formats.json` = liste de cas `{ name, dialect, object, columns, rows, copy: { csv, csvHeader, json, insert }, file: { csv, json, insert, insert3 } }` couvrant virgules, guillemets, CR/LF, NULL, chaîne vide, booléens, flottants (`0.1`, `1e21`, `1e-7`, `-0`), entier > 2^53, décimal, JSON valide et invalide, octets, `\` (MySQL et PostgreSQL), noms en double, enregistrement d'un seul champ vide.

- [ ] **Step 1: Tests qui échouent.** Rust : `csv_quotes_delimiter_quote_and_line_breaks` ; `csv_options_semicolon_tab_null_text_lf_bom` ; `single_empty_field_record_is_quoted` ; `json_splices_stored_json_and_keeps_numbers` ; `json_duplicate_names_last_wins_first_place` ; `sql_literals_per_dialect` ; `multi_row_insert_groups_rows` ; `cut_values_are_refused` ; `js_number_text_matches_ecmascript` (`0.1+0.2`, `1e21` → `1e+21`, `1.5e20`, `1e-7`, `5e-324`, `f64::MAX`, `-0.0`) ; `render_preview_unchanged` (tests existants de `dml.rs`) ; `formats_match_the_shared_fixture` (`include_str!`). TS : `copy_formats_match_the_shared_fixture` dans `copyFormats.test.ts` (import JSON du même fichier : `toCsv`, `toJson`, `toInsert` égaux à `copy.*`, et `file.*` = `copy.*` + les différences listées).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib formats && pnpm test src/lib/copyFormats.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Ne pas modifier `copyFormats.ts` : si un cas du fichier commun révèle une différence de la copie, c'est la copie qui fait foi, sauf les différences voulues.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(transfer): CSV, JSON and INSERT writers aligned with the copy formats`

---

### Task 4: Lecture CSV : détection, encodages, flux

**Files:**
- Modify: `src-tauri/src/transfer/csv_in.rs` (vide depuis la Task 1), `src-tauri/Cargo.toml` (`csv = "1.3"`), `src-tauri/Cargo.lock`

**Dépend de :** Task 1. **Parallèle avec :** Tasks 2, 3, 5, 6, 7. **Taille :** M.

**Interfaces:**
- Produces :
  - `#[derive(Serialize, Deserialize, Clone)] #[serde(rename_all = "camelCase", deny_unknown_fields)] pub struct CsvReadOptions { pub delimiter: char, pub quote: char, pub encoding: CsvEncoding, pub header: bool }` ; `pub enum CsvEncoding { Utf8, Windows1252 }` (wire `"utf8"`, `"windows1252"`) ; `pub fn check(&self) -> AppResult<()>` (délimiteur ASCII autre que le guillemet, CR, LF ; guillemet `"` ou `'`).
  - `pub fn sniff(head: &[u8]) -> CsvReadOptions` (début du fichier, 64 Kio : UTF-8 valide — un caractère coupé à la fin toléré, BOM ignoré — sinon Windows-1252 ; délimiteur parmi `,` `;` tabulation `|` donnant le même nombre de champs (> 1) sur le plus d'enregistrements parmi les 20 premiers, égalités dans cet ordre ; guillemet `"` ; en-tête oui).
  - `#[derive(Serialize)] #[serde(rename_all = "camelCase")] pub struct CsvPreview { pub options: CsvReadOptions, pub headers: Vec<String>, pub rows: Vec<Vec<String>>, pub lines: Vec<u64>, pub size_bytes: u64 }` ; `pub fn preview(path: &Path, opts: &CsvReadOptions, max_rows: usize) -> AppResult<CsvPreview>` (bloquant ; noms vides ou en double → `column_<n>` pour l'affichage ; sans en-tête : `column_1…` ; champs coupés à 1 000 caractères pour l'affichage seulement).
  - `pub struct CsvRecords` : `pub fn open(path: &Path, opts: &CsvReadOptions) -> AppResult<CsvRecords>`, `pub fn headers(&self) -> &[String]`, `pub fn next_record(&mut self) -> AppResult<Option<Record>>`, `pub fn bytes_read(&self) -> u64` ; `pub struct Record { pub line: u64, pub fields: Vec<String> }` (ligne physique du début de l'enregistrement). Erreurs `Invalid` avec la ligne : `"line 12: 3 fields, expected 5"`, `"line 12: not valid UTF-8 (try Windows-1252)"`, guillemet non fermé. Lignes entièrement vides ignorées.
  - `pub fn decode_windows_1252(b: &[u8]) -> String` (0x80–0x9F selon la table WHATWG, le reste = Latin-1).

- [ ] **Step 1: Tests qui échouent** (unitaires, fichiers temporaires) : `sniff_detects_comma_semicolon_tab_pipe` ; `sniff_detects_windows_1252` ; `bom_is_stripped` ; `quoted_fields_with_delimiters_and_newlines` ; `line_numbers_follow_physical_lines` (champ sur trois lignes avant) ; `field_count_mismatch_reports_line` ; `invalid_utf8_reports_line` ; `windows_1252_table_matches_whatwg` (0x80 → €, 0x8A → Š, 0x9F → Ÿ, 0x81 → U+0081, 0xE9 → é) ; `single_quote_option` ; `no_header_names_columns` ; `blank_lines_are_skipped` ; `preview_caps_rows_and_field_length` ; `reads_a_large_file_incrementally` (200 000 lignes, `bytes_read` croissant, jamais tout le fichier en mémoire : lecture par `read_byte_record` réutilisé).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib csv_in` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Lecture d'octets (`ByteRecord`, `flexible(true)` puis contrôle du nombre de champs par nous, pour un message avec la ligne), décodage champ par champ (le délimiteur et le guillemet sont ASCII : couper avant de décoder est sûr pour UTF-8 et Windows-1252).
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS ; `grep -c aws-lc src-tauri/Cargo.lock` → `0`.
- [ ] **Step 5: Commit** — `✨ feat(transfer): streamed CSV reading with delimiter and encoding detection`

---

### Task 5: Insertion en masse dans une transaction (drivers)

**Files:**
- Create: `src-tauri/src/driver/bulk.rs`, `src-tauri/tests/bulk_insert.rs`
- Modify: `src-tauri/src/driver/mod.rs` (`pub mod bulk;`, `Session::insert_batches`), `src-tauri/src/driver/postgres.rs`, `src-tauri/src/driver/mysql.rs`, `src-tauri/src/driver/sqlite.rs`

**Dépend de :** Task 2 (mêmes fichiers de drivers). **Parallèle avec :** Tasks 3, 4, 6, 7. **Taille :** M.

**Interfaces:**
- Produces (`driver/bulk.rs`) :
  - `pub struct BulkColumn { pub name: String, pub base_type: String, pub binary: bool }` ; `pub struct BulkTarget { pub object: ObjectRef, pub columns: Vec<BulkColumn> }` ; `pub struct BulkRow { pub line: u64, pub values: Vec<Option<String>> }` (`None` = NULL) ; `#[derive(Debug, Clone)] pub struct BulkFailure { pub line: Option<u64>, pub lines: Option<(u64, u64)>, pub error: AppError }` ; `pub type BulkItem = Result<Vec<BulkRow>, BulkFailure>` ; `pub type BulkReceiver = tokio::sync::mpsc::Receiver<BulkItem>` ; `pub struct BulkOutcome { pub inserted: u64, pub failure: Option<BulkFailure> }` (validé ⇔ `failure` vide).
  - `pub const MAX_BATCH_ROWS: usize = 500; pub const MAX_BATCH_PARAMS: usize = 30_000; pub fn rows_per_batch(ncols: usize) -> usize`.
  - `pub fn build_insert(d: Dialect, t: &BulkTarget, rows: &[BulkRow]) -> AppResult<Statement>` (`INSERT INTO <t> (<cols>) VALUES (…), (…)` ; PostgreSQL `CAST($n::text AS <base_type>)` via `query::Builder::typed` ; colonne binaire : `0x<hex pair>` → `SqlParam::Bytes`, sinon les octets UTF-8).
  - `#[async_trait] pub trait TxExec: Send { async fn batch(&mut self, sql: &str) -> AppResult<()>; async fn run(&mut self, stmt: &Statement) -> AppResult<u64>; }` ; `pub fn tx_script(d: Dialect) -> TxScript { begin: Vec<String>, commit, rollback }` (PostgreSQL : `BEGIN`, `SET LOCAL lock_timeout = '<n>s'` ; MySQL : `SET SESSION innodb_lock_wait_timeout = <n>`, `SET SESSION sql_mode = CONCAT_WS(',', @@SESSION.sql_mode, 'STRICT_ALL_TABLES')`, `START TRANSACTION` ; SQLite : `BEGIN IMMEDIATE` ; `<n>` = `dml::apply_lock_timeout_secs()`).
  - `pub async fn run_bulk<E: TxExec>(exec: &mut E, d: Dialect, prelude: &[String], target: &BulkTarget, rx: &mut BulkReceiver, cancelled: &(dyn Fn() -> bool + Sync), progress: &(dyn Fn(u64) + Sync)) -> AppResult<BulkOutcome>` : `begin`, `prelude`, un `INSERT` par lot reçu, `commit`. Échec d'un lot → `rollback`, puis **diagnostic** : `begin`, `prelude`, les lignes du lot une par une jusqu'à la première erreur, `rollback` ; échec trouvé → `failure.line`, sinon `failure.lines` = plage du lot avec l'erreur d'origine. `Err(BulkFailure)` reçu du lecteur → `rollback`, `failure` = celle du lecteur. Annulé entre deux lots ou erreur `Cancelled` / `ConnectionLost` → `rollback` puis `Err`. Pas de savepoint.
- Produces (`Session`) : `async fn insert_batches(&self, prelude: &[String], target: &BulkTarget, rx: BulkReceiver, cancelled: &(dyn Fn() -> bool + Send + Sync), progress: &(dyn Fn(u64) + Send + Sync)) -> AppResult<BulkOutcome>` (défaut : `Invalid`). Chaque driver implémente `TxExec` sur sa connexion, sous son verrou pour toute la durée (PostgreSQL : `gate` exclusif comme `apply`), prépare une seule fois chaque forme d'`INSERT` (lot plein, dernier lot, ligne seule ; MySQL : `exec_drop`, protocole binaire sans lignes à décoder ; SQLite : `prepare_cached`) ; annulation par `canceller()` ; une transaction qui ne peut pas être annulée marque la session perdue (comme `apply`).

- [ ] **Step 1: Tests qui échouent.** Unitaires (`bulk.rs`, `TxExec` factice qui enregistre le SQL et échoue sur commande) : `batch_size_respects_param_limit` ; `build_insert_multi_row_per_dialect` ; `binary_hex_fields_become_bytes` ; `commit_after_all_batches` ; `failure_rolls_back_then_diagnoses_line` ; `diagnosis_without_single_failure_reports_range` ; `reader_failure_rolls_back` ; `cancel_between_batches_rolls_back` ; `prelude_runs_in_the_diagnosis_too`. Intégration (`tests/bulk_insert.rs`, chaque moteur) : `inserts_50k_rows_in_one_transaction` ; `type_error_reports_line_and_leaves_table_empty` ; `unique_conflict_across_batches_reports_range` ; `cancel_rolls_back` (verrou tenu par une autre connexion, annulation, table vide, session utilisable) ; `mysql_strict_refuses_bad_integer` (session mise à `sql_mode = ''` avant : l'import échoue quand même) ; `prelude_create_table_is_rolled_back` (PostgreSQL et SQLite).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib bulk && eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test bulk_insert` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(driver): bulk INSERT in one transaction with the failing line diagnosed`

---

### Task 6: Progression et centre des transferts (frontend)

**Files:**
- Create: `src/stores/transfers.ts`, `src/stores/transfers.test.ts`, `src/features/transfer/TransferProgress.tsx`, `src/features/transfer/TransferProgress.test.tsx`, `src/features/transfer/TransferCenter.tsx`, `src/features/transfer/TransferCenter.test.tsx`
- Modify: `src/features/chrome/AppToolbar.tsx`, `src/features/chrome/AppToolbar.test.tsx`, `src/lib/strings.ts` (section `transfer`), `src/CLAUDE.md` (dossier `transfer`)

**Dépend de :** Task 1 (`TransferEvent`, `TransferStart`, `ipc.transferCancel`). **Parallèle avec :** Tasks 2, 3, 4, 5, 7. **Taille :** S.

**Interfaces:**
- Produces (`stores/transfers.ts`) : `export interface Transfer { jobId: string; workspaceId: string; kind: "export" | "import"; title: string; fileName: string; path: string; status: "running" | "finished" | "failed" | "cancelled"; rows: number; bytes: number; totalBytes: number | null; line: number | null; error: AppError | null; notes: string[]; startedAt: number; endedAt: number | null }` ; `useTransfers` : `transfers: Transfer[]`, `started(meta: { workspaceId; kind; title }, start: TransferStart)`, `applyEvent(jobId, e: TransferEvent)` (un événement final fige le transfert ; un événement après lui est ignoré), `cancel(jobId)` (→ `ipc.transferCancel`), `dismiss(jobId)` (seulement un transfert terminé) ; `export function transferListener(): { onEvent: (e: TransferEvent) => void; bind: (jobId: string) => void }` : créé avant l'appel de la commande, il garde les événements arrivés avant que le `jobId` soit connu et les rejoue dans `applyEvent` au `bind`.
- Produces (UI) : `TransferProgress` (`{ transfer, onBackground?, onClose }` : barre (déterminée si `totalBytes`), lignes, taille lisible, durée, **Run in Background**, **Cancel** ; terminé : résumé, notes, **Copy path**, **Close** ; échec : message, « Line N » quand `line` est connue) ; `TransferCenter` (bouton de la barre d'outils, visible dès qu'un transfert existe, pastille du nombre en cours, `tip(strings.transfer.center)`, popover : un `TransferProgress` compact par transfert, du plus récent au plus ancien, **Cancel** / **Copy path** / **Dismiss**).

- [ ] **Step 1: Tests qui échouent.** `transfers.test.ts` : `events_update_rows_and_status` ; `terminal_event_once` ; `events_before_started_are_kept` ; `dismiss_only_ended`. `TransferProgress.test.tsx` : `running_shows_rows_bytes_and_cancel` ; `percent_when_total_known` ; `finished_shows_path_and_copy` ; `failed_shows_line`. `TransferCenter.test.tsx` : `hidden_without_transfers` ; `badge_counts_running` ; `cancel_and_dismiss` ; `keyboard_and_focus` (Échap ferme, focus rendu au bouton). `AppToolbar.test.tsx` : le bouton apparaît avec un transfert, sans changer les groupes existants.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/stores/transfers.test.ts src/features/transfer src/features/chrome` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Couleurs par jetons, focus ring, `tip()`, textes dans `strings.transfer`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(transfer): transfer progress and the toolbar's transfer center`

---

### Task 7: Export backend : table, grille filtrée, page, lignes sélectionnées

**Files:**
- Create: `src-tauri/src/transfer/export.rs`, `src-tauri/tests/transfer_export.rs`
- Modify: `src-tauri/src/transfer/mod.rs` (`pub mod export;`), `src-tauri/src/driver/query.rs` (`build_export`, `build_rows_by_keys`), `src-tauri/src/driver/dml.rs` (condition de clé réutilisable), `src-tauri/src/commands.rs` (`export_start`), `src-tauri/src/lib.rs`, `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`

**Dépend de :** Tasks 1, 2, 3. **Parallèle avec :** Tasks 4, 5, 6. **Taille :** M.

**Interfaces:**
- Consumes : `Transfers`, `FileSink`, `pick_save`, `open_job_session` (Task 1) ; `stream_rows`, `RowBatch` (Task 2) ; `CsvEncoder`, `JsonArrayWriter`, `InsertWriter`, `csv_text` (Task 3).
- Produces (`driver/query.rs`) : `pub fn build_export(d: Dialect, info: &TableInfo, columns: &[String], filters: &[Filter], combine: FilterCombine, sort: Option<&(String, SortDir)>, page: Option<(u32, u64)>) -> AppResult<Statement>` (le `SELECT` de `build_page` avec les colonnes choisies dans l'ordre, même ordre de lignes, `LIMIT` seulement avec `page`) ; `pub const MAX_EXPORT_KEYS: usize = 1000;` `pub fn build_rows_by_keys(d, info, columns, keys: &[RowKey]) -> AppResult<Statement>` (`WHERE (k1 = ? AND k2 = ?) OR (…)`, ordre par défaut ; `Invalid` sans clé de ligne, au-delà de `MAX_EXPORT_KEYS`, clé incomplète ou tronquée).
- Produces (`transfer/export.rs`) :
  - `#[derive(Deserialize)] #[serde(rename_all = "camelCase", deny_unknown_fields)] pub struct ExportRequest { pub source: ExportSource, pub format: ExportFormat }`.
  - `#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)] pub enum ExportSource { Table { object: ObjectRef, columns: Vec<String>, #[serde(default)] filters: Vec<Filter>, #[serde(default)] combine: FilterCombine, sort: Option<(String, SortDir)> }, Page { request: PageRequest, columns: Vec<String> }, Rows { object: ObjectRef, columns: Vec<String>, keys: Vec<RowKey> } }` (`columns` vide = toutes, ordre de définition).
  - `#[serde(tag = "kind", …)] pub enum ExportFormat { Csv { delimiter: char, header: bool, null_text: String, line_break: LineBreak, bom: bool }, Json {}, Sql { table: Option<ObjectRef>, rows_per_statement: u32, drop_table: bool, create_table: bool } }` (`table` absent : l'objet exporté ; `rows_per_statement` dans 1..=1000).
  - `pub async fn check(mgr: &SessionManager, workspace_id: &str, req: &ExportRequest, confirmed: bool) -> AppResult<()>` (tout ce qui peut être refusé l'est ici, avant la boîte d'enregistrement : colonnes inconnues, clés, options, documents) ; `pub fn suggested(req: &ExportRequest) -> (String, SaveKind)` (`<objet>` ; tabulation → `Tsv`) ; `pub async fn start_export(mgr: &SessionManager, workspace_id: &str, req: ExportRequest, target: PathBuf, sink: EventSink) -> AppResult<TransferStart>` : `begin` du job, connexion dédiée, puis tâche tokio : `FileSink::create`, prélude SQL (`table_ddl` si `create_table`), `stream_rows` dans un canal de `STREAM_QUEUE`, formatage par morceaux de `CHUNK_BYTES`, progression bornée, `commit` → `finished` (notes : « N selected rows no longer exist » pour `Rows`) ; erreur → `abort` → `failed` ; annulation → `cancelled`. La connexion du job est fermée dans tous les cas.
- Produces (commande) : `export_start(app, workspace_id, request: ExportRequest, confirmed: bool, on_event: Channel<TransferEvent>) -> Option<TransferStart>` (`check`, puis `pick_save`, `None` si la boîte est annulée, puis `start_export`). `confirmed` ne sert qu'à l'export d'un résultat SQL (Task 11), présent dès maintenant pour ne pas changer la commande.
- Produces (TS) : `ExportRequest`, `ExportSource`, `ExportFormat`, `LineBreak` ; `ipc.exportStart(workspaceId, request, onEvent, confirmed = false): Promise<TransferStart | null>`.

- [ ] **Step 1: Tests qui échouent.** Unitaires : `build_export_selects_columns_in_order` ; `build_export_page_matches_build_page` ; `build_rows_by_keys_or_of_keys` ; `rows_by_keys_refuses_without_key_and_over_limit` ; `requests_reject_unknown_fields` (`{"source":…,"format":…,"path":"/tmp/x"}` → erreur) ; `suggested_names`. Intégration (`tests/transfer_export.rs`, chaque moteur, `SessionManager` et dossier temporaire) : `export_table_csv_streams_all_rows` (60 000 lignes → 60 001 lignes de fichier, un seul fichier dans le dossier) ; `export_respects_filters_sort_and_columns` ; `export_page_matches_the_grid_page` (même contenu que `table_page`) ; `export_rows_by_keys_reports_missing` ; `export_values_are_whole` ; `export_json_is_the_copy_format` ; `export_sql_round_trips` (fichier avec `DROP` + `CREATE` rejoué sur un schéma neuf : mêmes lignes) ; `export_cancel_leaves_no_file` ; `existing_file_survives_a_cancelled_export` ; `export_refuses_documents` (unitaire, session de documents factice). TS : formes dans `types.shape.test.ts`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib export && eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test transfer_export` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(transfer): streamed export of a table, a filtered grid, a page or selected rows`

---

### Task 8: Fenêtre d'export et export depuis la barre latérale

**Files:**
- Create: `src/features/transfer/ExportDialog.tsx`, `src/features/transfer/ExportDialog.test.tsx`, `src/features/transfer/ExportOptions.tsx`, `src/features/transfer/ColumnPicker.tsx`, `src/features/transfer/ColumnPicker.test.tsx`, `src/features/transfer/exportPrefs.ts`, `src/features/transfer/exportPrefs.test.ts`, `src/features/transfer/TransferDialogs.tsx`
- Modify: `src/stores/transfers.ts` (+ test : demande de fenêtre), `src/App.tsx` (monte `TransferDialogs`), `src/features/workspace/ObjectSidebar.tsx`, `src/features/workspace/ObjectSidebar.test.tsx`, `src/lib/strings.ts`

**Dépend de :** Tasks 6, 7. **Parallèle avec :** Task 10. **Taille :** M.

**Interfaces:**
- Consumes : `useTransfers`, `TransferProgress` (Task 6) ; `ipc.exportStart`, types d'export (Task 7).
- Produces : dans `useTransfers`, `dialog: ExportDialogRequest | null` et `openExport(req)`, `closeDialog()`, avec `export interface ExportDialogRequest { workspaceId: string; title: string; source: ExportSource; columns: string[] /* toutes, dans l'ordre proposé */; checked: string[] /* cochées au départ */; tableSource: boolean /* DROP / CREATE possibles */ }` ; `exportPrefs.ts` : `loadExportPrefs(): ExportPrefs` et `saveExportPrefs(p)` (dernier format et ses options, clé `localStorage` `tablemax.export.v1`, lecture et écriture dans `try/catch`, valeurs inconnues ignorées) ; `ExportDialog` : onglets **CSV / JSON / SQL**, options du format (CSV : délimiteur `,` `;` Tab `|`, en-tête, texte de NULL vide / `NULL` / `\N`, fin de ligne CRLF / LF, BOM ; SQL : lignes par INSERT, DROP TABLE IF EXISTS, CREATE TABLE si `tableSource`, nom de table s'il n'y a pas d'objet), `ColumnPicker` (cases, Tout / Rien, monter / descendre au clavier), résumé de la portée, **Export…** → `ipc.exportStart` (`null` : la fenêtre reste ouverte) → `TransferProgress` dans la fenêtre, **Run in Background** ferme la fenêtre et laisse le transfert au centre ; `TransferDialogs` (hôte unique, monté dans `App.tsx`).
- Produces (barre latérale) : entrée **Export…** dans le menu d'une table ou d'une vue quand `!capabilities.documents` (source `table` sans filtre, toutes les colonnes de `table_info`).

- [ ] **Step 1: Tests qui échouent.** `ExportDialog.test.tsx` : `defaults_to_csv_with_checked_columns` ; `remembers_last_options` ; `csv_options_reach_the_request` ; `sql_offers_drop_and_create_for_tables_only` ; `cancelled_picker_keeps_the_dialog` ; `progress_then_finished_shows_path_and_copy` ; `run_in_background_closes_and_keeps_the_job` ; `cancel_calls_transfer_cancel` ; `refused_request_shows_the_error` ; `escape_and_focus_trap`. `ColumnPicker.test.tsx` : `toggle_all_none_and_reorder`. `exportPrefs.test.ts` : `broken_storage_gives_defaults`. `ObjectSidebar.test.tsx` : `export_entry_for_tables_and_views` ; `no_export_entry_on_documents`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/transfer src/features/workspace/ObjectSidebar.test.tsx` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; manuel (liste dans la PR) : exporter une table de la démo en CSV `;` avec BOM et l'ouvrir dans un tableur, en JSON, en SQL avec CREATE ; annuler un export ; passer un export en arrière-plan et le suivre dans le centre des transferts.
- [ ] **Step 5: Commit** — `✨ feat(transfer): export window, from the sidebar's table menu`

---

### Task 9: Export depuis l'onglet de table et la palette

**Files:**
- Create: `src/features/grid/exportSources.ts`, `src/features/grid/exportSources.test.ts`
- Modify: `src/features/grid/FilterBar.tsx`, `src/features/grid/FilterBar.test.tsx`, `src/features/grid/TableDataTab.tsx`, `src/features/grid/TableDataTab.test.tsx`, `src/features/palette/actions.ts`, `src/features/palette/actions.test.ts`, `src/lib/strings.ts`

**Dépend de :** Task 8. **Parallèle avec :** Task 10. **Taille :** S.

**Interfaces:**
- Produces (`exportSources.ts`) : `tableExport(tab, shownColumns): ExportDialogRequest` (filtres et AND / OR appliqués, tri, colonnes montrées dans leur ordre) ; `pageExport(tab, pageRequest, shownColumns)` ; `selectedRowsExport(tab, model, rows, shownColumns): ExportDialogRequest | { reason: string }` (lignes insérées non validées ignorées ; raison si pas de clé de ligne, vue, ou plus de 1 000 lignes).
- Produces (UI) : `FilterBar` prend `onExport?: () => void` ; avec lui, **Export** est un bouton actif (export des lignes filtrées) ; sans lui, il reste désactivé avec son infobulle. Menu de la grille : rubrique **Export** avec **All rows…**, **Current page…**, **Selected rows…** (désactivée avec la raison). Palette : action `transfer.exportTable` (« Export table… ») quand l'onglet actif est un onglet de table d'un workspace SQL.

- [ ] **Step 1: Tests qui échouent.** `exportSources.test.ts` : `table_export_keeps_filters_sort_and_shown_columns` ; `page_export_is_the_page_request` ; `selected_rows_by_key_skip_inserts` ; `selected_rows_reasons`. `FilterBar.test.tsx` : `export_opens_the_dialog_with_filters` (le test `export_is_disabled_with_a_tooltip` reste vrai sans `onExport`). `TableDataTab.test.tsx` : `grid_menu_export_entries`. `actions.test.ts` : `export_table_action_only_on_sql_table_tabs`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/grid src/features/palette` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; manuel : grille filtrée (2 filtres en OR, tri décroissant) exportée en CSV, même contenu que la grille ; page affichée ; 3 lignes sélectionnées.
- [ ] **Step 5: Commit** — `✨ feat(grid): export the filtered rows, the page or the selected rows`

---

### Task 10: Import CSV backend : fichier choisi, aperçu, job, safe mode

**Files:**
- Create: `src-tauri/src/transfer/import.rs`, `src-tauri/tests/transfer_import.rs`
- Modify: `src-tauri/src/transfer/mod.rs` (`pub mod import;`), `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`

**Dépend de :** Tasks 4, 5, 7. **Parallèle avec :** Tasks 8, 9. **Taille :** M.

**Interfaces:**
- Consumes : `CsvReadOptions`, `sniff`, `preview`, `CsvRecords` (Task 4) ; `insert_batches`, `BulkTarget`, `rows_per_batch`, `build_insert` (Task 5) ; `Transfers` (picks, jobs), `pick_open`, `open_job_session`, `workspace_safe_mode` (Task 1) ; l'export (Task 7) pour le test d'aller-retour.
- Produces (`transfer/import.rs`) :
  - `#[serde(rename_all = "camelCase", deny_unknown_fields)] pub struct ImportRequest { pub options: CsvReadOptions, pub null_text: String, pub target: ImportTarget, pub mapping: Vec<ColumnMapping> }` ; `#[serde(tag = "kind", …)] pub enum ImportTarget { Existing { object: ObjectRef } }` (la Task 13 ajoute `New`) ; `pub struct ColumnMapping { pub column: String, pub field: usize }`.
  - `#[derive(Serialize)] #[serde(rename_all = "camelCase")] pub struct CsvPick { pub import_id: String, pub file_name: String, pub preview: CsvPreview }`.
  - `pub async fn pick_preview(transfers: &Transfers, path: PathBuf) -> AppResult<CsvPick>` (lecture de la tête, `sniff`, `preview` 100 lignes, chemin mémorisé par `remember_pick`) ; `pub async fn preview_again(transfers, import_id, options) -> AppResult<CsvPreview>` ; `pub async fn sql_preview(mgr, workspace_id, import_id, req) -> AppResult<Vec<String>>` (le premier `INSERT` avec la première ligne du fichier, rendu par `render_preview`, puis `-- and the other rows of <file> in the same transaction`) ; `pub async fn start_import(mgr, workspace_id, import_id, req, confirmed: bool, sink: EventSink) -> AppResult<TransferStart>`.
  - Refusé avant tout (`Invalid`, ou `NotFound` pour la table) : vue ou table inconnue ; correspondance vide ; colonne inconnue, générée ou en double ; champ hors de l'en-tête ; options invalides. Puis safe mode : `needs_confirmation(workspace_safe_mode, [Write])` non vide et pas `confirmed` → `ConfirmationRequired` (`"0"`), sans connexion ouverte. Puis job : connexion dédiée ; thread de lecture (`spawn_blocking`) : `CsvRecords` → valeurs des champs mappés (texte de NULL → `None`) → lots de `rows_per_batch` → `blocking_send(Ok(lot))`, erreur de lecture → `Err(BulkFailure { line, … })` ; `insert_batches(&[], …)` ; progression : lignes insérées, octets lus / taille ; `finished` (lignes) ou `failed` (`line` ou plage dans le message) ou `cancelled`. Le choix de fichier reste valable après un échec (nouvel essai) et est oublié après un succès.
- Produces (commandes) : `import_csv_pick(app, workspace_id) -> Option<CsvPick>` ; `import_csv_preview(workspace_id, import_id, options) -> CsvPreview` ; `import_csv_sql_preview(workspace_id, import_id, request) -> Vec<String>` ; `import_csv_start(workspace_id, import_id, request, confirmed, on_event: Channel<TransferEvent>) -> TransferStart` ; `import_csv_discard(import_id)`. (`workspace_id` sert aux types détectés de la Task 13.)
- Produces (TS) : `CsvReadOptions`, `CsvEncoding`, `CsvPreview`, `CsvPick`, `ImportRequest`, `ImportTarget`, `ColumnMapping` ; fonctions `ipc.importCsvPick`, `importCsvPreview`, `importCsvSqlPreview`, `importCsvStart`, `importCsvDiscard`.

- [ ] **Step 1: Tests qui échouent.** Unitaires : `requests_reject_unknown_fields` ; `mapping_validation_errors`. Intégration (`tests/transfer_import.rs`, chaque moteur, CSV temporaires) : `imports_csv_into_existing_table` (entier, décimal, date, texte, JSON, octets `0x…`, NULL `\N`, colonne non mappée → défaut) ; `semicolon_windows_1252_file` ; `type_error_reports_line_and_writes_nothing` (valeur refusée ligne 7 431 d'un fichier de 10 000 lignes avec des champs multi-lignes avant) ; `field_count_error_reports_line` ; `import_needs_confirmation_on_prod` (tag prod : `ConfirmationRequired`, aucune ligne, aucun job enregistré) ; `confirmed_import_runs_on_prod` ; `import_cancel_rolls_back` ; `csv_round_trip_is_identical` (export CSV avec `\N` puis import dans une copie vide : mêmes lignes) ; `sql_preview_shows_first_insert` ; `expired_pick_is_not_found`. TS : formes dans `types.shape.test.ts`.
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test transfer_import` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(transfer): CSV import into an existing table in one transaction`

---

### Task 11: Export du résultat d'un onglet SQL

**Files:**
- Modify: `src-tauri/src/transfer/export.rs`, `src-tauri/src/manager.rs` (créneau de batch d'une session SQL), `src-tauri/tests/transfer_export.rs`, `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/stores/queryRuns.ts`, `src/stores/queryRuns.test.ts`, `src/features/editor/QueryTab.tsx`, `src/features/editor/QueryTab.test.tsx`, `src/features/editor/ResultsPanel.tsx`, `src/features/editor/ResultsPanel.test.tsx`, `src/features/transfer/ExportDialog.tsx`, `src/features/transfer/ExportDialog.test.tsx`, `src/features/palette/actions.ts`, `src/features/palette/actions.test.ts`, `src/lib/strings.ts`

**Dépend de :** Tasks 9 (`strings.ts`, `actions.ts`), 10 (`types.ts`). **Parallèle avec :** aucune. **Taille :** M.

**Interfaces:**
- Produces (Rust) : `ExportSource::SqlResult { session_id: String, sql: String, columns: Vec<usize> }` (`columns` vide = toutes, par position) ; `SessionManager::claim_sql_session(&self, session_id: &str) -> AppResult<SqlClaim>` (`pub(crate)` ; installe un `BatchCtl` dans le créneau de la session — refus `Invalid` « a query is already running » —, donne la session, son workspace et son dialecte ; `Drop` libère le créneau ; `sql_cancel(sessionId)` et `transfer_cancel(jobId)` annulent tous deux). `check` : `safety::classify(dialect, sql) == Read` sinon `Invalid` (« only a read statement can be exported: it is run again ») ; `needs_confirmation(mode, [Read])` non vide sans `confirmed` → `ConfirmationRequired` (`"0"`) ; format SQL sans `table` → `Invalid` (« a table name is needed for SQL INSERT »). L'export ne va pas dans l'historique.
- Produces (TS) : `QueryRun.statements: string[]` (textes tels qu'écrits, LIMIT automatique **non** appliqué) et `start(tabId, statements)` ; bouton **Export…** dans la barre du résultat (vue Data, un jeu de résultats) → `openExport` avec la source `sqlResult` de l'instruction du jeu affiché ; `ExportDialog` : `ConfirmationRequired` → `ConfirmRunDialog` (l'instruction), puis nouvel appel avec `confirmed` ; palette : `transfer.exportResult` (« Export result… »).

- [ ] **Step 1: Tests qui échouent.** Intégration Rust : `export_result_reruns_on_the_tab_session` (table temporaire créée dans l'onglet, exportée) ; `export_result_without_cap` (25 000 lignes) ; `export_result_refuses_writes` (`DELETE …` → `Invalid`, rien d'exécuté) ; `export_result_asks_under_confirm_all` ; `tab_is_busy_during_export` (`execute_batch` pendant l'export → « a query is already running ») ; `sql_cancel_stops_the_export`. TS : `run_keeps_statements_as_written` (`queryRuns`) ; `export_result_skips_auto_limit` (`QueryTab` garde les textes sans le LIMIT automatique) ; `export_button_in_result_bar` ; `confirmation_then_export` ; `sql_format_needs_a_table_name` ; `export_result_action_when_a_result_is_shown`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/stores/queryRuns.test.ts src/features/editor src/features/transfer && eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test transfer_export` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust` → Expected: PASS ; manuel : requête de 50 000 lignes (10 000 à l'écran) exportée entière ; export sous `ConfirmAll` confirmé ; `UPDATE` refusé avec le message.
- [ ] **Step 5: Commit** — `✨ feat(editor): export a statement's whole result from the result bar`

---

### Task 12: Fenêtre d'import CSV (table existante)

**Files:**
- Create: `src/features/transfer/ImportCsvDialog.tsx`, `src/features/transfer/ImportCsvDialog.test.tsx`, `src/features/transfer/columnMatch.ts`, `src/features/transfer/columnMatch.test.ts`
- Modify: `src/stores/transfers.ts` (+ test : demande d'import), `src/features/transfer/TransferDialogs.tsx`, `src/features/workspace/ObjectSidebar.tsx`, `src/features/workspace/ObjectSidebar.test.tsx`, `src/features/palette/actions.ts`, `src/features/palette/actions.test.ts`, `src/lib/strings.ts`

**Dépend de :** Tasks 10, 11. **Parallèle avec :** aucune. **Taille :** M.

**Interfaces:**
- Consumes : commandes et types d'import (Task 10) ; `TransferProgress`, `useTransfers` (Task 6) ; `ConfirmRunDialog`.
- Produces : `columnMatch.ts` : `matchByName(headers, columns): (string | null)[]` (sans casse ni espaces autour ; colonnes générées exclues), `matchByPosition(headers, columns)` ; `useTransfers.openImport({ workspaceId, object? })` ; `ImportCsvDialog` : `ipc.importCsvPick` d'abord (annulé → rien), puis aperçu (100 lignes, grille en lecture seule) ; options (délimiteur `,` `;` Tab `|` autre, guillemet, encodage, en-tête) → `importCsvPreview` ; cible (tables du schéma courant, celle du menu présélectionnée) ; au-dessus de chaque colonne du fichier, la colonne cible ou **Do not import** ; **Match: By name / By position** ; texte de NULL ; **Import** → `importCsvStart` ; `ConfirmationRequired` → `importCsvSqlPreview` dans `ConfirmRunDialog` puis `confirmed` ; progression dans la fenêtre (Run in Background, Cancel) ; succès : les onglets ouverts sur la table la rechargent (`useChrome.requestReload`) ; fermeture sans import → `importCsvDiscard`.
- Produces (entrées) : **Import from CSV…** dans le menu d'une table quand `capabilities.gridEditing` ; palette `transfer.importCsv` (« Import CSV… »).

- [ ] **Step 1: Tests qui échouent.** `columnMatch.test.ts` : `by_name_ignores_case_and_spaces` ; `by_position_stops_at_shorter` ; `generated_columns_are_not_targets`. `ImportCsvDialog.test.tsx` : `cancelled_pick_opens_nothing` ; `preview_and_detected_options` ; `changing_options_rereads_preview` ; `mapping_reaches_the_request` ; `do_not_import_drops_the_field` ; `confirmation_shows_sql_then_imports` ; `failure_shows_the_line` ; `success_reloads_open_tabs` ; `close_discards_the_pick`. `ObjectSidebar.test.tsx` : `import_entry_for_editable_tables_only`. `actions.test.ts` : `import_csv_action_when_grid_editing`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/transfer src/features/workspace src/features/palette` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; manuel : CSV `;` Windows-1252 d'Excel importé ; erreur de type au milieu (ligne affichée, table inchangée) ; import sur une connexion prod (confirmation avec le SQL) ; import en arrière-plan.
- [ ] **Step 5: Commit** — `✨ feat(transfer): CSV import window with column mapping`

---

### Task 13: Import dans une nouvelle table

**Files:**
- Create: `src-tauri/src/transfer/infer.rs`, `src-tauri/src/transfer/ddl.rs`
- Modify: `src-tauri/src/transfer/mod.rs`, `src-tauri/src/transfer/import.rs`, `src-tauri/src/transfer/csv_in.rs` (`CsvPreview.inferred`), `src-tauri/tests/transfer_import.rs`, `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/features/transfer/ImportCsvDialog.tsx`, `src/features/transfer/ImportCsvDialog.test.tsx`, `src/lib/strings.ts`

**Dépend de :** Task 12. **Parallèle avec :** aucune. **Taille :** M.

**Interfaces:**
- Produces (`infer.rs`) : `pub enum InferredKind { Integer, BigInt, Decimal { precision: u32, scale: u32 }, Date, Timestamp { fraction: bool }, Text }` ; `pub fn infer_kinds(rows: &[Vec<String>], null_text: &str) -> Vec<InferredKind>` (1 000 premiers enregistrements ; valeurs NULL ignorées ; entier `^[+-]?\d+$` dans i32 → `Integer`, dans i64 → `BigInt` ; décimal `^[+-]?\d+\.\d+$` ; date `YYYY-MM-DD` ; horodatage `YYYY-MM-DD[ T]HH:MM:SS[.f+]` ; sinon ou tout NULL → `Text`) ; `pub fn type_sql(d: Dialect, k: &InferredKind) -> String` (table de la décision 11 de la spec ; MySQL `DECIMAL(p,s)` avec p ≤ 65 et s ≤ 30, au-delà `LONGTEXT`).
- Produces (`ddl.rs`) : `#[serde(rename_all = "camelCase", deny_unknown_fields)] pub struct NewColumn { pub name: String, pub type_sql: String }` ; `pub fn create_table(d: Dialect, object: &ObjectRef, columns: &[NewColumn], id_column: bool) -> AppResult<String>` (noms non vides et uniques sans casse, `id` réservé avec `id_column` ; type non vide, 100 caractères au plus, caractères `[A-Za-z0-9_ (),.\[\]]` seulement ; `id` : PostgreSQL `bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY`, MySQL `BIGINT AUTO_INCREMENT PRIMARY KEY`, SQLite `INTEGER PRIMARY KEY`) ; `pub fn base_type(d: Dialect, type_sql: &str) -> String` (PostgreSQL : modificateurs entre parenthèses retirés).
- Produces (import) : `ImportTarget::New { object: ObjectRef, columns: Vec<NewColumn>, id_column: bool }` (la correspondance vise les noms de `columns`) ; table existante → `Invalid` (« table <x> already exists ») avant tout ; PostgreSQL et SQLite : le DDL est le `prelude` d'`insert_batches` ; MySQL : `execute(ddl)` sur la connexion du job, puis l'import, puis `DROP TABLE` si l'import échoue ou est annulé ; le DDL fait partie de `import_csv_sql_preview` et de la confirmation. `CsvPreview.inferred: Vec<String>` (type proposé par champ pour le dialecte du workspace).
- Produces (UI) : cible **New table…** : nom (le nom du fichier sans extension), pour chaque champ le nom de colonne et le type (proposé, modifiable, suggestions du dialecte) ou **Do not import**, **Detect types / All text**, case **Add an id column** avec la note « sans clé primaire, la table ne sera pas modifiable dans la grille » ; après un succès, le catalogue et la barre latérale sont rechargés.

- [ ] **Step 1: Tests qui échouent.** Unitaires : `infer_kinds_integers_decimals_dates_timestamps` ; `infer_mixed_or_null_is_text` ; `type_sql_per_dialect` ; `create_table_validates_names_and_types` ; `pg_base_type_strips_modifiers`. Intégration (chaque moteur) : `import_into_new_table_creates_and_fills` ; `new_table_rolled_back_on_error` (PostgreSQL / SQLite : table absente ; MySQL : supprimée) ; `existing_name_is_refused` ; `id_column_makes_the_table_editable` (`TableInfo.row_key` = `id`). TS : `new_table_columns_from_header_and_types` ; `all_text_toggle` ; `id_column_note` ; `new_table_request_shape`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib transfer:: && pnpm test src/features/transfer` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust` → Expected: PASS ; manuel : CSV importé dans une nouvelle table sur chaque moteur, types vérifiés dans l'onglet Structure.
- [ ] **Step 5: Commit** — `✨ feat(transfer): import a CSV file into a new table with detected types`

---

### Task 14: Documentation et vérification manuelle de l'étape

**Files:**
- Create: `docs/notes/import-export-01-manual-check.md`, `docs/notes/import-export-01-followups.md`
- Modify: `README.md` (section « Import and export » : formats, options, limites, safe mode, fichiers partiels), `CLAUDE.md` (`docs/notes/` : les deux notes), `docs/superpowers/specs/2026-12-08-tablemax-import-export-design.md` (amendement daté de ce qui a été construit, s'il diffère)

**Dépend de :** Task 13. **Parallèle avec :** aucune. **Taille :** S.

**Interfaces:**
- Consumes : tout ce qui précède.
- Produces : la liste de vérification manuelle (export d'un million de lignes PostgreSQL à travers SSH avec annulation à mi-chemin, CSV `;` + BOM ouvert dans un tableur, JSON et SQL rejoués, résultat SQL de plus de 10 000 lignes, lignes sélectionnées, import Windows-1252, erreur avec la ligne, confirmation prod, nouvelle table sur MySQL annulée, arrière-plan et centre des transferts, sortie de l'app pendant un export : aucun fichier final, fichier partiel supprimé) ; les suites notées (étapes 2 et 3 de la spec, ce qui a été écarté pendant la construction).

- [ ] **Step 1: Écrire** la section du README et les deux notes ; relire la spec contre le code livré.
- [ ] **Step 2: Vérifier** — Run: `bash scripts/check-no-secrets.sh && pnpm test src/lib/readmeShortcuts.test.ts` → Expected: PASS.
- [ ] **Step 3: Parcours manuel** de `docs/notes/import-export-01-manual-check.md` par un humain (cases cochées, captures), noté dans la PR.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `📝 docs(transfer): import and export guide, manual check and follow-ups`
