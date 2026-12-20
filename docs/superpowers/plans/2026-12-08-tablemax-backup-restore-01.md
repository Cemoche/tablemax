# TableMax — Sauvegarde étape 1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Sauvegarder une base PostgreSQL, MySQL ou MariaDB (en direct ou à travers le tunnel SSH de l'app) avec les outils natifs du poste choisis selon la version du serveur, et une base SQLite par une copie intégrée — dans une fenêtre « Back Up Database… » avec contenu, tables, format, gzip et options, confirmation sur une connexion protégée, progression, arrière-plan et annulation — sans que le mot de passe apparaisse jamais dans une ligne de commande, un environnement de processus, un log ou un message, et sans aucune permission Tauri ajoutée.

**Architecture:** Backend : un module `src-tauri/src/backup/` — `tools.rs` (découverte des outils, versions, choix), `child.rs` (dossier privé d'exécution, fichier de mot de passe 0600, lancement d'un processus à l'environnement vidé, journal borné), `args.rs` (arguments par outil, correspondance TLS), `preview.rs` (validation et aperçu), `job.rs` (orchestration), `sqlite.rs` (`VACUUM INTO`) — branché sur le socle `transfer/` du plan import / export (jobs annulables, fichier partiel renommé à la fin, boîtes natives depuis Rust, `TransferEvent`, centre des transferts) et, à travers SSH, sur `relay::OneShot` de #151. Frontend : `src/features/backup/` (fenêtre, préférences par connexion), section « Backup tools » des réglages, entrées de palette et du menu « More » de la barre latérale, capacité `backup`.

**Tech Stack:** `tokio::process` (aucun plugin), `tauri-plugin-dialog` côté Rust (déjà présent), `flate2` 1 (déjà dans l'arbre par russh, ajouté en dépendance directe), `sha2` (déjà présent) ; outils de test : paquets Ubuntu 24.04 `postgresql-client-16`, `mysql-client-core-8.0`, `mariadb-client` extraits dans `.test-tools/` ; aucune nouvelle dépendance frontend.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-backup-restore-design.md` (§4 objectifs, §5 non- et anti-objectifs, §6 architecture, §7 décisions D1 à D20, §8 règles de l'étape 2, §9 Windows et macOS) · epic #13 · socle : `docs/superpowers/plans/2026-12-08-tablemax-import-export-01.md` (Tasks 1 et 6) · tunnel : #151.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, couleurs par jetons, focus ring, `tip()`, `softDisabled()`, I/O asynchrones et annulables, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`).
- **Préalables hors plan** : Tasks 1 et 6 du plan import / export mergées (`transfer::{jobs, file, dialog}`, `TransferEvent`, `TransferStart`, `stores/transfers.ts`, `TransferProgress`, `TransferCenter`) ; #151 mergé avant la Task 8. Si le socle a changé de forme, s'y adapter sans le dupliquer.
- **Aucune capacité Tauri, aucun plugin `shell`** : `src-tauri/capabilities/default.json` reste `["core:default"]` (test `capabilities_stay_core_default` du socle) et `src-tauri/Cargo.toml` ne contient pas `tauri-plugin-shell` (test `no_shell_plugin`, Task 1). Les processus sont lancés par `tokio::process::Command` depuis Rust.
- **Aucun chemin venu du webview** : l'outil est désigné par `tool_id` (identifiant opaque calculé par Rust) ; les dossiers d'outils sont ajoutés par `transfer::dialog::pick_folder` et retirés par index ; le fichier de sortie vient de `transfer::dialog::pick_save`. Les requêtes ont `#[serde(deny_unknown_fields)]`.
- **Mot de passe** : jamais dans argv, l'environnement, stdin, un log, un message, un événement ou l'aperçu. PostgreSQL : `passfile=<fichier>` dans la chaîne de connexion, fichier d'une ligne `*:*:*:*:<mdp>` (`\` → `\\`, `:` → `\:`). MySQL / MariaDB : `--defaults-file=<fichier>` **premier argument**, contenu `[client]\npassword="<mdp>"\n` (`\` → `\\`, `"` → `\"`) ; `MYSQL_TEST_LOGIN_FILE=<dossier privé>/none` (inexistant). Mot de passe avec `\n`, `\r` ou `\0` → `Invalid` (« this password cannot be passed to the dump tool safely »). Fichier : `<dossier privé>/backup-<16 hex>.cred`, `create_new`, 0600 (Unix), supprimé quand le job finit (réussite, échec, annulation, panique : `Drop`), et au démarrage (`child::sweep`). Types qui le portent : `Debug` sans le mot de passe, test à l'appui.
- **Dossier privé d'exécution** (`child::run_dir`) : Linux `$XDG_RUNTIME_DIR/tablemax` quand la variable existe, sinon `<app_local_data_dir>/run` ; créé par `store::create_private_dir_all` (0700 Unix, vérifié et corrigé s'il existe plus ouvert).
- **Processus enfant** : `env_clear()` puis seulement `PATH` (dossier de l'outil + `/usr/bin:/bin` ; Windows : dossier de l'outil + `%SystemRoot%\System32`), `LC_ALL=C`, `LANG=C`, `HOME=<dossier privé>`, `MYSQL_TEST_LOGIN_FILE` ; Windows en plus `SystemRoot`, `SystemDrive`, `TEMP`, `TMP` (= dossier privé) et `CREATE_NO_WINDOW`. stdin `null`, stdout `null` (le dump va dans le fichier), stderr lu ligne à ligne, dossier courant = dossier privé, `kill_on_drop(true)`. Annuler = `start_kill()`.
- **Journal** : 200 dernières lignes de stderr, 64 Kio au plus, chaque occurrence du mot de passe remplacée par `<redacted>` ; joint à `Finished.log` / `Failed.log`.
- **Outils** : noms `pg_dump`, `mysqldump`, `mariadb-dump` (`.exe` sous Windows). Ordre : dossiers ajoutés, puis `PATH` (entrées absolues), puis emplacements connus (spec §4 et §9). Retenu : fichier ordinaire, exécutable (Unix), non modifiable par le groupe ni les autres (Unix), `.exe` sous Windows ; `/usr/bin/pg_dump` dont le chemin canonique finit par `pg_wrapper` écarté ; doublons par chemin canonique. Version lue par `<outil> --version` (5 s, 4 Kio de sortie, même environnement vidé), mise en cache par (chemin canonique, taille, date de modification). `tool_id` = 16 premiers hex du SHA-256 du chemin canonique.
- **Choix** : PostgreSQL — `pg_dump` ≥ 10 et ≥ majeure du serveur, la plus petite majeure, puis la plus grande mineure ; aucun → `Missing`. MySQL / MariaDB — famille du serveur (lue dans sa version) : même série (`major.minor`), sinon la plus petite série plus récente, sinon la plus grande plus ancienne (avertissement « older than the server »), sinon l'autre famille (avertissement « … from MariaDB on a MySQL server » ou l'inverse). Un `tool_id` demandé doit être un outil utilisable (sinon `Invalid`).
- **Options fixes** : `pg_dump --verbose --no-password --lock-wait-timeout=30s --dbname=<conninfo> --file=<part>` ; conninfo `host='…' port=… user='…' dbname='…' sslmode=… passfile='…' gssencmode=disable connect_timeout=10 application_name='TableMax backup'` (+ `hostaddr=127.0.0.1` et `port=<relais>` à travers SSH ; valeurs entre `'`, `\` et `'` échappés). `mysqldump` / `mariadb-dump` : `--defaults-file=… --host=… --port=… --user=… --protocol=TCP --default-character-set=utf8mb4 --hex-blob --no-tablespaces --verbose --result-file=<part>` ; MySQL seulement `--set-gtid-purged=OFF|AUTO` ; outil MySQL ≥ 8.0 sur un serveur MariaDB ou MySQL < 8.0 : `--column-statistics=0` ; noms (base, tables) après `--`.
- **Options de la requête** → arguments : contenu `SchemaOnly` → `--schema-only` / `--no-data` ; `DataOnly` → `--data-only` / `--no-create-info` ; PostgreSQL `--format=custom|plain`, `--no-owner`, `--no-privileges`, `--create`, `--clean --if-exists` (*Plain* seulement), tables `--table=<"schéma"."nom">` (`"` doublés) ; MySQL `--routines --triggers` (ou `--skip-triggers` sans eux), `--events`, `--single-transaction`, `--databases` (incompatible avec des tables : `Invalid`).
- **TLS** (jamais plus faible ; plus strict au besoin ; sinon refus `Invalid` avec la raison) :

  | Mode | `pg_dump` | `mysqldump` (MySQL) | outil MariaDB |
  |---|---|---|---|
  | Disable | `sslmode=disable` | `--ssl-mode=DISABLED` | `--skip-ssl` |
  | Prefer | `sslmode=prefer` | `--ssl-mode=PREFERRED` | `--ssl --skip-ssl-verify-server-cert` |
  | Require | `sslmode=require` | `--ssl-mode=REQUIRED` | `--ssl --ssl-verify-server-cert` (+ `--ssl-ca=<CA>` si présent ; `--ssl` seul retombe en clair, #960) ; outil < 11.4 : CA requis et pas de SSH ; outil ≥ 11.4 sans CA ni SSH : serveur MariaDB ≥ 11.4 requis (TLS « zéro configuration » : TLS imposé, mais sans CA ni chaîne ni nom vérifiés, seule la preuve du serveur liée au hash du mot de passe ; par SSH aucune vérification du certificat, #977) ; sinon refus (#974, docs de `backup/args.rs`) |
  | VerifyCa | `sslmode=verify-ca sslrootcert=<CA>` ; sans CA : refus | (mode absent pour MySQL) | (absent) |
  | VerifyFull | `sslmode=verify-full sslrootcert=<CA>`, sans CA `sslrootcert=system` | `--ssl-mode=VERIFY_IDENTITY --ssl-ca=<CA>` ; sans CA ou à travers SSH : refus | `--ssl --ssl-verify-server-cert --ssl-ca=<CA>` ; sans CA ou à travers SSH : refus |

  Certificat client : `sslcert=` / `sslkey=` ; `--ssl-cert=` / `--ssl-key=`. `sslrootcert` n'est passé que pour `VerifyCa` / `VerifyFull`.
- **Connexion** : en direct, l'outil joint `host:port` lui-même ; à travers SSH (Task 8), un `relay::OneShot::open(&route)` par job, gardé **non confirmé** jusqu'à la fin de l'outil puis lâché (une seconde connexion coupe tout). Hôte PostgreSQL en socket Unix (commence par `/`) : passé tel quel, sans relais.
- **Fichier** : `transfer::file::PartFile` réservée vide (`create_new`, 0600 Unix) à côté de la cible, passée à l'outil ; réussite → (gzip éventuel dans une seconde `PartFile`, la première supprimée) → `sync_all` → `rename` ; sinon suppression. Fichier final 0600 sous Unix. Nom proposé `<base>-<stamp>.<ext>` (`stamp` = `^\d{8}-\d{6}$`, heure locale fournie par l'interface, refusée sinon) ; extensions `dump` (PostgreSQL *Custom*), `sql`, `sql.gz`, `sqlite`.
- **Événements** (`TransferEvent` du socle) : `Progress { rows: 0, bytes, total_bytes, step }` au plus toutes les 200 ms (taille de la part sondée ; `total_bytes` connu pour SQLite — pages × taille de page — et pour la phase gzip), puis **exactement un** final ; `Finished.notes` = avertissements, `Finished.log` / `Failed.log` = journal.
- **Safe mode** : `backup_start` sans `confirmed` sur un workspace dont `workspace_safe_mode` ≠ `Off` → `ConfirmationRequired` (message `"0"`) **avant** la boîte d'enregistrement, toute lecture du trousseau et tout processus. Rien dans l'historique.
- **Capacité** `Capabilities.backup` : `false` partout jusqu'à la Task 12, puis vraie pour PostgreSQL, MySQL, MariaDB, SQLite. Le backend ne la lit pas : il refuse une session de documents (`Invalid`, « not supported by this connection »).
- Pas de nouveau raccourci clavier. Aucune donnée ne part ailleurs que vers la base de l'utilisateur et le fichier qu'il a choisi.
- Tests d'intégration : outils de `TABLEMAX_TEST_TOOLS_DIR` (Task 5) ajoutés comme dossiers ; serveurs de `common::pg_urls()` / `common::mysql_urls()` ; comptes créés et supprimés par le test (`tmx_bk_<n>`, mot de passe documenté et volontairement hostile `p:a\ss"w'o#rd ;$x`, fictif) ; bases de restauration `tmx_bk_restore_<n>` restaurées par les clients de test (`pg_restore`, `psql`, `mysql`, `mariadb`), jamais par le code de l'app.

## Review Focus

1. **Le mot de passe ne fuit nulle part** : ni `/proc/<pid>/cmdline`, ni `/proc/<pid>/environ` pendant un vrai dump, ni l'aperçu, ni le journal ; le fichier est 0600 dans un dossier 0700 et disparaît dans tous les cas → `password_never_in_cmdline_or_environ`, `secret_file_removed_after_success_failure_cancel` (Task 7), `env_is_whitelist_only`, `secret_file_is_0600_in_0700_dir`, `stderr_ring_and_scrub` (Task 3), `display_command_uses_placeholders` (Task 4).
2. **Le bon serveur, le bon outil, le bon TLS** : l'environnement de l'utilisateur (`PGHOST`, `PGSERVICE`, `~/.my.cnf`, `.mylogin.cnf`) ne détourne rien ; la version choisie suit la règle ; aucune combinaison TLS plus faible → `env_is_whitelist_only` (Task 3), `choose_*` (Task 2), `ssl_mapping_*`, `verify_full_through_relay_mysql_refused` (Task 4), `pg_verify_full_through_ssh_checks_the_real_name` (Task 8).
3. **Fichiers et annulation** : annuler tue l'outil en moins d'une seconde, ne laisse ni part ni fichier final, un fichier existant au même nom survit ; un échec de l'outil ne laisse rien → `cancel_kills_and_leaves_no_file`, `wrong_password_is_auth_and_leaves_no_file` (Task 7), `cancel_interrupts_and_leaves_no_file` (Task 9).
4. **Fidélité** : un aller-retour (dump TableMax → restauration par l'outil standard) redonne tables, lignes, emoji (UTF-8 sur 4 octets), binaires, numériques, séquences, fonctions et déclencheurs, sur PostgreSQL, MySQL et MariaDB → `pg_custom_round_trips`, `pg_plain_gzip_round_trips`, `mysql_round_trips` (Task 7), `vacuum_into_copy_is_identical` (Task 9).
5. **SSH sans relais ouvert** : une seule connexion passe, une seconde fait échouer la sauvegarde avec un message clair, plus rien n'écoute après → `intruder_on_relay_fails_the_backup`, `relay_closed_after_job` (Task 8).
6. **Safe mode** : sur une connexion `prod`, rien ne se lance (ni trousseau, ni processus, ni boîte) sans confirmation → `prod_needs_confirmation` (Task 7), `protected_connection_confirms_then_retries_confirmed` (Task 11).

## Ordre et parallélisme

| Vague | Tasks | Fichiers partagés |
|---|---|---|
| 1 | **1** ∥ **5** | aucun (5 = scripts, CI, `tests/common`, README) |
| 2 | **2** ∥ **3** ∥ **4** (après 1) ∥ **10** (après 1) ∥ **11** (après 1 et la Task 6 du plan import / export) | aucun entre 2, 3, 4 (chacune son fichier de `backup/`, créé vide par la Task 1) ; 10 et 11 n'ont en commun que `src/lib/strings.ts` (clés différentes : conflit d'ajout, `git merge origin/main`) |
| 3 | **6** (après 2, 3, 4, 5) | séquentielle |
| 4 | **7** (après 6) | séquentielle |
| 5 | **8** (après 7 et #151) ∥ **9** (après 7) | `backup/job.rs` (8 : la route ; 9 : la branche SQLite) — ajouts dans des fonctions différentes, `git merge origin/main` |
| 6 | **12** (après toutes) | séquentielle |

---

### Task 1: Contrat de la sauvegarde (types, capacité éteinte, IPC, extensions du socle)

**Files:**
- Create: `src-tauri/src/backup/mod.rs`, `src-tauri/src/backup/tools.rs` (`//! Dump tools: filled by Task 2.`), `src-tauri/src/backup/child.rs` (`//! Child processes and secrets: filled by Task 3.`), `src-tauri/src/backup/args.rs` (`//! Tool arguments: filled by Task 4.`), `src-tauri/src/backup/preview.rs` (`//! Filled by Task 6.`), `src-tauri/src/backup/job.rs` (`//! Filled by Task 7.`), `src-tauri/src/backup/sqlite.rs` (`//! Filled by Task 9.`)
- Modify: `src-tauri/src/lib.rs` (`pub mod backup;`), `src-tauri/src/driver/mod.rs` (`Capabilities.backup`, test `capabilities_per_kind`), `src-tauri/src/transfer/mod.rs` (`Progress.step`, `Finished.log`, `Failed.log`), `src-tauri/src/transfer/jobs.rs` (`JobKind::Backup`), `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`, `src/stores/workspaces.ts`, `src/stores/workspaces.test.ts`, `src/stores/transfers.ts`, `src/stores/transfers.test.ts`, et les objets `Capabilities` écrits en dur dans les tests TS que `tsc` signale

**Dépend de :** Tasks 1 et 6 du plan import / export. **Parallèle avec :** Task 5. **Taille :** S.

**Interfaces:**
- Produces (Rust, `backup/mod.rs`, tous `#[serde(rename_all = "camelCase")]`) :
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Platform { Linux, MacOs, Windows }` et `Platform::current()`.
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)] pub struct Version { pub major: u32, pub minor: u32, pub patch: u32 }` (avec `Display` `16.4.0` → `16.4`) ; `#[derive(Debug, Clone, PartialEq)] pub struct ServerVersion { pub flavor: Flavor, pub version: Version, pub text: String }` (définitions seulement : l'analyse est à la Task 2).
  - `pub enum ToolKind { PgDump, MysqlDump, MariadbDump }` ; `pub enum Flavor { Postgres, Mysql, Mariadb }` ; `pub enum ToolSource { Folder, Path, Known }` ; `#[derive(Debug, Clone, Serialize, PartialEq)] pub struct DumpTool { pub id: String, pub kind: ToolKind, pub flavor: Flavor, pub version: String, pub path: String, pub source: ToolSource }` ; `pub struct BackupToolsState { pub folders: Vec<String>, pub tools: Vec<DumpTool> }`.
  - `pub enum BackupContent { Full, SchemaOnly, DataOnly }` ; `pub enum BackupFormat { Custom, Plain, SqliteFile }` ; `#[serde(default, deny_unknown_fields)] pub struct PgBackupOptions { pub no_owner: bool, pub no_privileges: bool, pub create: bool, pub clean: bool }` ; `#[serde(default, deny_unknown_fields)] pub struct MySqlBackupOptions { pub routines: bool /* défaut true, + triggers */, pub events: bool, pub single_transaction: bool /* défaut true */, pub gtid: bool, pub create_database: bool }`.
  - `#[derive(Deserialize)] #[serde(deny_unknown_fields)] pub struct BackupRequest { pub database: Option<String>, #[serde(default)] pub tables: Vec<ObjectRef>, pub content: BackupContent, pub format: BackupFormat, #[serde(default)] pub gzip: bool, pub tool_id: Option<String>, #[serde(default)] pub pg: PgBackupOptions, #[serde(default)] pub mysql: MySqlBackupOptions, pub stamp: String }`.
  - `#[derive(Serialize)] pub struct MissingTool { pub kind: ToolKind, pub min_version: String, pub server_version: String }` ; `#[derive(Serialize)] pub struct BackupPreview { pub server_version: String, pub flavor: Option<Flavor> /* None pour SQLite */, pub tool: Option<DumpTool>, pub alternatives: Vec<DumpTool>, pub warnings: Vec<String>, pub command: Option<String>, pub file_name: String, pub missing: Option<MissingTool> }`.
- Produces (`driver/mod.rs`) : `Capabilities.backup: bool`, `false` pour tous les moteurs (Task 12 l'allume).
- Produces (socle) : `JobKind::Backup` (wire `"backup"`) ; `TransferEvent::Progress` gagne `#[serde(default, skip_serializing_if = "Option::is_none")] step: Option<String>` ; `Finished` et `Failed` gagnent `#[serde(default, skip_serializing_if = "Vec::is_empty")] log: Vec<String>` (les constructeurs existants passent `None` / `vec![]`, sortie inchangée pour l'export et l'import).
- Produces (TS) : les types ci-dessus dans `types.ts` ; `Capabilities.backup` ; `TransferEvent` avec `step?: string` et `log?: string[]` ; `Transfer.kind` accepte `"backup"`, `Transfer.step: string | null`, `Transfer.log: string[]` ; dans `ipc.ts` : `backupTools(): Promise<BackupToolsState>`, `backupToolsAddFolder(): Promise<BackupToolsState | null>`, `backupToolsRemoveFolder(index: number): Promise<BackupToolsState>`, `backupPreview(workspaceId, request): Promise<BackupPreview>`, `backupStart(workspaceId, request, onEvent, confirmed = false): Promise<TransferStart | null>` (commandes enregistrées par les Tasks 6 et 7).

- [ ] **Step 1: Tests qui échouent.** Rust : `backup_request_rejects_unknown_fields` (`{"…","path":"/tmp/x"}` → erreur) ; `backup_request_defaults` (options MySQL `routines` et `single_transaction` vraies, le reste faux) ; `dump_tool_serde_shape` ; `no_shell_plugin` (`include_str!("../../Cargo.toml")` ne contient pas `tauri-plugin-shell`) ; `capabilities_per_kind` (`backup` faux partout) ; `transfer_event_serde_shape` du socle étendu (`step` et `log` absents quand vides, présents sinon) ; `job_kind_backup_wire`. TS : formes de `BackupRequest`, `BackupPreview`, `DumpTool`, `BackupToolsState`, `TransferEvent` étendu dans `types.shape.test.ts` ; `transfers.test.ts` : `progress_step_and_final_log_are_kept`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib -- backup transfer && pnpm test src/lib/types.shape.test.ts src/stores` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Types seulement, aucune logique ; les fichiers vides de `backup/` sont déclarés dans `mod.rs` pour que les Tasks 2 à 4 ne touchent ni `mod.rs` ni `lib.rs`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS, aucun test existant de l'export / import modifié hors leurs formes.
- [ ] **Step 5: Commit** — `🏗️ refactor(backup): backup wire types, the dark backup capability, transfer event step and log`

---

### Task 2: Découverte des outils, versions et choix

**Files:**
- Modify: `src-tauri/src/backup/tools.rs` (vide depuis la Task 1)

**Dépend de :** Task 1. **Parallèle avec :** Tasks 3, 4, 5, 10, 11. **Taille :** M.

**Interfaces:**
- Produces :
  - `pub fn parse_server(kind: DriverKind, text: &str) -> AppResult<ServerVersion>` (PostgreSQL `16.4 (Debian …)`, `9.6.24`, `17beta1` ; MySQL `8.4.3` ; MariaDB `11.4.2-MariaDB-ubu2404` et `5.5.5-10.11.6-MariaDB` ; famille lue dans le texte, pas dans `kind`).
  - `pub fn parse_tool_version(output: &str) -> Option<(ToolKind, Flavor, Version)>` (`pg_dump (PostgreSQL) 16.2 (Ubuntu 16.2-1ubuntu4)`, `pg_dump (PostgreSQL) 17beta1`, `mysqldump  Ver 8.4.3 for Linux on x86_64 (MySQL Community Server - GPL)`, `mysqldump  Ver 8.0.36-2ubuntu3 for Linux on x86_64 ((Ubuntu))`, `mysqldump  Ver 10.19 Distrib 10.11.7-MariaDB, for debian-linux-gnu (x86_64)`, `mariadb-dump from 11.4.2-MariaDB, client 10.19 for debian-linux-gnu (x86_64)`).
  - `pub fn tool_names(p: Platform) -> &'static [(&'static str, ToolKind)]` ; `pub fn known_dir_patterns(p: Platform) -> &'static [&'static str]` (Linux : `/usr/lib/postgresql/*/bin`, `/usr/pgsql-*/bin`, `/usr/local/pgsql/bin`, `/usr/local/bin`, `/usr/bin` ; macOS et Windows : spec §9, Windows avec `%ProgramFiles%` et `%ProgramFiles(x86)%`) ; `pub fn candidate_dirs(p: Platform, root: &Path, folders: &[PathBuf], path_var: Option<&OsStr>, env: &dyn Fn(&str) -> Option<String>) -> Vec<(PathBuf, ToolSource)>` (`root` = `/` en production, une arborescence factice en test ; `*` développé par lecture du dossier parent, ordre décroissant de version ; entrées relatives du `PATH` ignorées).
  - `pub fn eligible(path: &Path, p: Platform) -> bool` (règles des Global Constraints, `pg_wrapper` écarté) ; `pub fn tool_id(canonical: &Path) -> String`.
  - `pub struct ToolRegistry` : `new(folders_file: PathBuf)`, `folders(&self) -> Vec<PathBuf>`, `add_folder(&self, dir: PathBuf, found: &[DumpTool]) -> AppResult<()>` (`Invalid`, « no pg_dump, mysqldump or mariadb-dump in this folder » si `found` ne contient aucun outil de ce dossier ; doublon ignoré), `remove_folder(&self, index: usize) -> AppResult<()>` (`NotFound` hors limites), `async fn scan<P, F>(&self, p: Platform, root: &Path, path_var, env, probe: P) -> Vec<DumpTool>` où `P: Fn(PathBuf) -> F`, `F: Future<Output = AppResult<String>>` (sonde injectée : la vraie, `child::probe_version`, est branchée par la Task 6) ; cache par (chemin canonique, taille, date) ; `fn find(&self, id: &str) -> Option<DumpTool>` (dernier scan). Fichier `backup-tools.json` : `{ "version": 1, "folders": [...] }`, écrit atomiquement (fichier temporaire + `rename`, comme `settings.rs`), illisible ou d'une version inconnue → liste vide.
  - `pub enum Choice { Picked { tool: DumpTool, alternatives: Vec<DumpTool>, warnings: Vec<String> }, Missing(MissingTool) }` ; `pub fn choose(server: &ServerVersion, tools: &[DumpTool], wanted: Option<&str>) -> AppResult<Choice>` (règle des Global Constraints ; `alternatives` = les autres outils utilisables, triés comme la règle).

- [ ] **Step 1: Tests qui échouent** (unitaires, arborescences temporaires, outils factices = scripts `#!/bin/sh` qui écrivent une version, tests marqués `#[cfg(unix)]` quand ils exécutent) : `parses_tool_versions` (les six sorties ci-dessus, plus une sortie inconnue → `None`) ; `parses_server_versions` ; `choose_pg_smallest_major_at_least_server` (outils 14, 16, 17 ; serveur 16 → 16 ; serveur 15 → 16) ; `choose_pg_refuses_older` (outil 14, serveur 16 → `Missing { min_version: "16" }`) ; `choose_pg_minimum_ten` ; `choose_mysql_same_series_then_newer_then_older_with_warning` ; `choose_cross_flavor_warns` ; `wanted_tool_must_be_eligible` (`pg_dump` 14 demandé pour un serveur 16 → `Invalid`) ; `scan_orders_and_dedupes` (même outil par un lien symbolique dans le `PATH` et un dossier ajouté → une entrée, origine `Folder`) ; `relative_path_entries_ignored` ; `debian_layout_skips_pg_wrapper` (`/usr/bin/pg_dump` → `…/pg_wrapper` écarté, `/usr/lib/postgresql/{14,16}/bin/pg_dump` gardés) ; `known_dirs_per_platform` (arborescences factices macOS : Homebrew `opt/libpq`, `opt/postgresql@16`, `opt/mysql-client`, Postgres.app `Versions/16` ; Windows : `Program Files/PostgreSQL/16/bin/pg_dump.exe`, `MySQL/MySQL Server 8.4/bin/mysqldump.exe`) ; `ineligible_files_skipped` (non exécutable, modifiable par les autres, dossier, `.bat` / `.cmd` sous Windows) ; `probe_results_are_cached` (sonde factice qui compte) ; `folders_store_roundtrip_and_corrupt_file_gives_empty` ; `add_folder_requires_a_tool` ; `remove_folder_by_index` ; `tool_id_stable_and_opaque` (16 hex, ne contient pas le chemin).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib backup::tools` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Aucune I/O bloquante sur le runtime : lecture des dossiers et `canonicalize` dans `spawn_blocking`.
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(backup): find the dump tools, read their versions and pick one for the server`

---

### Task 3: Processus enfant, dossier privé et fichier de mot de passe

**Files:**
- Modify: `src-tauri/src/backup/child.rs` (vide depuis la Task 1)

**Dépend de :** Task 1. **Parallèle avec :** Tasks 2, 4, 5, 10, 11. **Taille :** M.

**Interfaces:**
- Produces :
  - `pub fn run_dir(runtime: Option<PathBuf>, local_data: &Path) -> AppResult<PathBuf>` ; `pub fn sweep(run_dir: &Path)` (supprime les `backup-*.cred` restants ; erreurs ignorées).
  - `pub enum SecretFormat { PgPass, MySqlOptions }` ; `pub fn pgpass_line(password: &str) -> AppResult<String>` ; `pub fn mysql_option_file(password: &str) -> AppResult<String>` ; `pub struct SecretFile` : `pub fn write(dir: &Path, format: SecretFormat, password: &str) -> AppResult<SecretFile>` (bloquant : appelé dans `spawn_blocking`), `pub fn path(&self) -> &Path`, `Drop` supprime le fichier, `Debug` n'imprime que le chemin.
  - `#[derive(Debug, Clone)] pub struct ChildSpec { pub program: PathBuf, pub args: Vec<OsString>, pub env: Vec<(String, OsString)>, pub cwd: PathBuf }` ; `pub fn child_env(p: Platform, tool_dir: &Path, run_dir: &Path, sys: &dyn Fn(&str) -> Option<OsString>) -> Vec<(String, OsString)>` (liste blanche des Global Constraints).
  - `pub struct Scrubber` (`new(secret: Option<&str>)`, `fn clean(&self, line: &str) -> String`) ; `pub struct LogRing` (200 lignes, 64 Kio ; `push`, `lines()`).
  - `pub struct Running` : `pub fn spawn(spec: &ChildSpec) -> AppResult<Running>` (`Io` si le lancement échoue, message avec le chemin de l'outil, jamais les arguments), `pub fn id(&self) -> Option<u32>`, `pub fn killer(&self) -> Arc<dyn Canceller>` (idempotent, utilisable depuis `Job::set_canceller`), `pub async fn wait(self, scrub: &Scrubber, on_line: &mut (dyn FnMut(&str) + Send)) -> AppResult<ChildExit>` ; `pub struct ChildExit { pub success: bool, pub code: Option<i32>, pub killed: bool, pub log: Vec<String> }`.
  - `pub async fn probe_version(program: &Path, run_dir: &Path) -> AppResult<String>` (`--version`, même environnement, 5 s puis kill, stdout + stderr tronqués à 4 Kio).

- [ ] **Step 1: Tests qui échouent** (unitaires ; outils factices `#!/bin/sh` en `#[cfg(unix)]`) : `pgpass_escapes_colon_and_backslash` ; `mysql_option_value_escapes_quotes_and_backslash` (`p:a\ss"w'o#rd ;$x` → `password="p:a\\ss\"w'o#rd ;$x"`) ; `newline_or_nul_refused` ; `secret_file_is_0600_in_0700_dir` (et un dossier existant en 0755 est ramené à 0700) ; `secret_file_removed_on_drop_and_by_sweep` ; `secret_file_debug_has_no_password` ; `run_dir_prefers_xdg_runtime` ; `env_is_whitelist_only` (le test pose `PGHOST`, `PGPASSWORD`, `PGSERVICE`, `MYSQL_PWD`, `LD_PRELOAD`, `HOME` dans son propre environnement ; l'outil factice écrit `env` : seules les variables de la liste blanche, `HOME` = dossier privé) ; `windows_env_keeps_system_root` (unitaire sur `child_env(Platform::Windows, …)`) ; `stdin_is_null_and_cwd_private` ; `stderr_ring_and_scrub` (1 000 lignes dont le mot de passe → 200 lignes, aucune occurrence) ; `kill_stops_within_a_second` (`sleep 30`, `killed` vrai) ; `drop_kills_the_child` (le pid n'existe plus) ; `probe_version_reads_output_and_times_out`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib backup::child` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** `tokio::process::Command` ; Windows : `creation_flags(0x0800_0000)` sous `#[cfg(windows)]`. Lecture de stderr en tâche tokio ; `wait` attend la fin du processus **et** de stderr.
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` → Expected: PASS.
- [ ] **Step 5: Commit** — `🔒 security(backup): child processes with a cleared environment and an owner-only password file`

---

### Task 4: Arguments des outils et correspondance TLS

**Files:**
- Modify: `src-tauri/src/backup/args.rs` (vide depuis la Task 1)

**Dépend de :** Task 1. **Parallèle avec :** Tasks 2, 3, 5, 10, 11. **Taille :** M.

**Interfaces:**
- Produces (fonctions pures, aucune ne reçoit de mot de passe) :
  - `pub struct Endpoint { pub host: String, pub port: u16, pub relay: Option<SocketAddr> }`.
  - `pub struct ArgsInput<'a> { pub tool: ToolKind, pub tool_flavor: Flavor, pub tool_version: Version, pub server: &'a ServerVersion, pub endpoint: &'a Endpoint, pub user: &'a str, pub database: &'a str, pub ssl: &'a SslConfig, pub request: &'a BackupRequest, pub secret_file: &'a Path, pub output: &'a Path }` (`Version`, `ServerVersion` de `backup/mod.rs`, Task 1).
  - `pub fn check_request(kind: DriverKind, r: &BackupRequest) -> AppResult<()>` (format selon le moteur, `clean` seulement en *Plain*, `gzip` refusé en *Custom* et SQLite, tables refusées pour SQLite et avec `create_database`, `stamp` au bon format, nom de table vide refusé).
  - `pub fn pg_conninfo(i: &ArgsInput) -> AppResult<String>` ; `pub fn pg_dump_args(i: &ArgsInput) -> AppResult<Vec<OsString>>` ; `pub fn mysqldump_args(i: &ArgsInput) -> AppResult<Vec<OsString>>` (MySQL ou MariaDB selon `tool_flavor`) ; `pub fn pg_table_pattern(o: &ObjectRef) -> String` ; `pub fn display_command(program: &Path, args: &[OsString]) -> String` (arguments cités pour la lecture ; l'appelant passe `<password file>` et `<output file>` comme chemins).
  - `pub const PASSWORD_FILE_PLACEHOLDER: &str = "<password file>"; pub const OUTPUT_FILE_PLACEHOLDER: &str = "<output file>";`.

- [ ] **Step 1: Tests qui échouent** (unitaires, comparaison de vecteurs d'arguments) : `pg_defaults` (*Custom*, contenu complet : arguments fixes + `--format=custom`) ; `pg_options_map` (chaque case et chaque contenu) ; `pg_plain_clean_and_create` ; `conninfo_quotes_values` (hôte, utilisateur, base et chemin avec `'`, `\`, espace) ; `pg_relay_uses_hostaddr` (`host='db.example' hostaddr=127.0.0.1 port=<relais>`) ; `pg_unix_socket_host_passes_through` ; `pg_table_patterns_are_literal` (`a.b`, `x*`, `Mixed"Q`, schéma absent) ; `mysql_defaults_file_is_first` ; `mysql_options_map` ; `mysql_names_after_double_dash` (table `-x`) ; `gtid_only_for_mysql_flavor` ; `column_statistics_for_mysql_tool_on_mariadb` ; `ssl_mapping_pg`, `ssl_mapping_mysql`, `ssl_mapping_mariadb` (chaque ligne du tableau des Global Constraints) ; `pg_verify_ca_without_ca_refused` ; `verify_full_without_ca_mysql_refused` ; `verify_full_through_relay_mysql_refused` ; `client_cert_and_key_passed` ; `check_request_refuses_bad_combinations` ; `display_command_uses_placeholders` (aucun chemin réel du dossier privé, chaîne stable).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib backup::args` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Arguments en forme `--option=valeur` (jamais une valeur dans l'argument suivant qui pourrait commencer par `-`), aucun shell.
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(backup): pg_dump and mysqldump arguments with a never-weaker TLS mapping`

---

### Task 5: Outils natifs dans la pile de test

**Files:**
- Create: `scripts/test-tools.sh`, `src-tauri/tests/test_tools.rs`
- Modify: `scripts/test-dbs.sh` (`up` appelle `test-tools.sh` ; `env` exporte `TABLEMAX_TEST_TOOLS_DIR`), `.gitignore` (`.test-tools/`), `.github/workflows/ci.yml` (job `backend` : cache de `.test-tools` par empreinte du script), `src-tauri/tests/common/mod.rs` (`tools_dir() -> PathBuf`, `tool_folders() -> Vec<PathBuf>`, panique avec l'indication habituelle si la variable manque), `README.md` (pile de test : outils de sauvegarde, `.test-tools/`)

**Dépend de :** aucune. **Parallèle avec :** Tasks 1 à 4, 10, 11. **Taille :** S.

**Interfaces:**
- Produces : `.test-tools/pg16/bin/{pg_dump,pg_restore,psql}`, `.test-tools/mysql80/bin/{mysqldump,mysql}`, `.test-tools/mariadb1011/bin/{mariadb-dump,mariadb}` : des scripts `#!/bin/sh` qui posent `LD_LIBRARY_PATH` vers les bibliothèques extraites et lancent le binaire extrait (`exec … "$@"`). Sources : paquets Ubuntu 24.04 de la publication `noble` (jamais retirés du pool) `postgresql-client-16` + `libpq5`, `mysql-client-core-8.0`, `mariadb-client` + `mariadb-client-core` + `libmariadb3` (+ leurs dépendances absentes du runner, à constater par `ldd`), téléchargés par URL exacte, vérifiés par SHA-256 écrit dans le script, extraits par `dpkg-deb -x` (aucun droit root, aucun `apt` : les clients MySQL et MariaDB, en conflit dans apt, cohabitent). Idempotent (fichier témoin), `ldd` sans « not found » vérifié à la fin.
- Versions obtenues : `pg_dump` 16 (= serveur 16 : chemin « même version »), `mysqldump` 8.0 (serveur 8.4 : chemin « plus ancien, avertissement »), `mariadb-dump` 10.11 (serveur 11.4 : idem). Le chemin exact MySQL / MariaDB est couvert par les tests unitaires de la Task 2.

- [ ] **Step 1: Tests qui échouent** : `tests/test_tools.rs` : `tools_are_runnable` (chaque script répond à `--version` avec la famille et la version attendues, environnement vidé comme le fera l'app : `env -i PATH=/usr/bin:/bin`) ; `restore_clients_present` (`pg_restore`, `psql`, `mysql`, `mariadb`). Run: `bash scripts/test-dbs.sh up && eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test test_tools` → Expected: FAIL (pas de `.test-tools/`).
- [ ] **Step 2: Vérifier l'échec** — même commande → Expected: FAIL, message qui nomme `scripts/test-tools.sh`.
- [ ] **Step 3: Implémenter.** Le script refuse une empreinte différente (arrêt, pas d'avertissement).
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust` → Expected: PASS ; deuxième `bash scripts/test-dbs.sh up` sans téléchargement ; `bash scripts/check-no-secrets.sh` → PASS.
- [ ] **Step 5: Commit** — `🔥 chore(test): pinned pg_dump, mysqldump and mariadb-dump for the backup tests`

---

### Task 6: Commandes des outils et aperçu de la sauvegarde

**Files:**
- Create: `src-tauri/tests/backup_preview.rs`
- Modify: `src-tauri/src/backup/preview.rs` (vide depuis la Task 1), `src-tauri/src/backup/mod.rs` (`BackupState`), `src-tauri/src/manager.rs` (`backup_target`), `src-tauri/src/transfer/dialog.rs` (`pick_folder`), `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs` (commandes, `ToolRegistry` en état Tauri, `child::sweep` au démarrage)

**Dépend de :** Tasks 2, 3, 4, 5. **Parallèle avec :** aucune. **Taille :** M.

**Interfaces:**
- Consumes : `ToolRegistry`, `choose`, `parse_server` (Task 2) ; `probe_version`, `run_dir`, `sweep` (Task 3) ; `check_request`, `pg_dump_args`, `mysqldump_args`, `display_command` (Task 4).
- Produces (manager) : `pub struct BackupTarget { pub config: ConnectionConfig /* base de la requête appliquée */, pub server: ServerVersion, pub endpoint_host: String, pub endpoint_port: u16, pub through_ssh: bool, pub sqlite_path: Option<PathBuf> }` ; `pub async fn backup_target(&self, workspace_id: &str, database: Option<&str>) -> AppResult<BackupTarget>` (version lue sur la session de navigation, aucune lecture du trousseau ; session de documents → `Invalid` ; base PostgreSQL inconnue → `NotFound`).
- Produces (`preview.rs`) : `pub async fn preview(mgr: &SessionManager, tools: &ToolRegistry, run_dir: &Path, workspace_id: &str, req: &BackupRequest) -> AppResult<BackupPreview>` (`check_request`, cible, scan, `choose`, arguments avec les deux marqueurs, nom proposé via `transfer::dialog::suggested_name` ; aucun outil → `missing`, `command: None`) ; SQLite : `tool: None`, `command: None`, `flavor: None`, `server_version` = version de SQLite.
- Produces (`backup/mod.rs`) : `pub struct BackupState { pub tools: ToolRegistry, pub run_dir: PathBuf }`, géré par Tauri (`app.manage`).
- Produces (`transfer/dialog.rs`) : `pub async fn pick_folder(app: &AppHandle) -> AppResult<Option<PathBuf>>` (`blocking_pick_folder` dans `spawn_blocking`, fenêtre principale en parent).
- Produces (commandes) : `backup_tools() -> BackupToolsState` ; `backup_tools_add_folder() -> Option<BackupToolsState>` (`None` si la boîte est annulée) ; `backup_tools_remove_folder(index) -> BackupToolsState` ; `backup_preview(workspace_id, request) -> BackupPreview`. `lib.rs` : dans `setup`, `run_dir` (`app.path().runtime_dir().ok()`, `app_local_data_dir`), `child::sweep(&run_dir)`, puis `app.manage(BackupState { tools: ToolRegistry::new(<app_data_dir>/backup-tools.json), run_dir })`.

- [ ] **Step 1: Tests qui échouent.** Intégration (`tests/backup_preview.rs`, `SessionManager` + registre dont les dossiers sont `common::tool_folders()`, `PATH` injecté vide et `root` temporaire pour que seuls les outils de test comptent) : `preview_picks_pg16_for_pg16` ; `preview_mysql_older_series_warns` (MySQL 8.4 → `mysqldump` 8.0, avertissement ; MariaDB 11.4 → `mariadb-dump` 10.11, avertissement) ; `preview_without_tools_reports_missing` ; `preview_command_has_placeholders_and_no_secret` (connexion dont le mot de passe est au trousseau factice : ni lui, ni le dossier privé dans `command`) ; `preview_refuses_bad_combinations` (*Custom* sur MySQL, tables sur SQLite, `create_database` + tables, `tool_id` inconnu, `stamp` invalide) ; `preview_on_documents_refused` (unitaire, session factice) ; `preview_never_reads_the_keyring` (store de secrets qui compte les lectures : 0) ; `sqlite_preview_has_no_tool`. (`pick_folder` ouvre une boîte native : pas de test sans écran ; l'ajout d'un dossier est testé par le registre, Task 2.)
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test backup_preview` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Scan relancé par `backup_tools`, `backup_tools_add_folder`, `backup_tools_remove_folder` ; `backup_preview` réutilise le dernier scan (le premier appel le lance).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust` → Expected: PASS ; `git diff --stat origin/main -- src-tauri/capabilities` vide.
- [ ] **Step 5: Commit** — `✨ feat(backup): backup tools commands and a backend-built preview of the dump command`

---

### Task 7: Job de sauvegarde PostgreSQL et MySQL / MariaDB (connexion directe)

**Files:**
- Create: `src-tauri/tests/backup_dump.rs`
- Modify: `src-tauri/src/backup/job.rs` (vide depuis la Task 1), `src-tauri/src/transfer/file.rs` (`PartFile`), `src-tauri/src/transfer/dialog.rs` (types de fichiers de sauvegarde), `src-tauri/src/manager.rs` (`backup_password`), `src-tauri/src/commands.rs` (`backup_start`), `src-tauri/src/lib.rs`, `src-tauri/Cargo.toml` (`flate2 = "1"`), `src-tauri/Cargo.lock`

**Dépend de :** Task 6. **Parallèle avec :** aucune. **Taille :** M.

**Interfaces:**
- Produces (`transfer/file.rs`) : `pub struct PartFile` : `pub fn reserve(target: &Path, job: &Job) -> AppResult<PartFile>` (bloquant ; `create_new`, 0600 Unix, enregistrée sur le job pour `shutdown`), `pub fn path(&self) -> &Path`, `pub fn size(&self) -> u64`, `pub fn commit(self) -> AppResult<u64>` (`sync_all`, 0600, `rename`), `Drop` sans `commit` supprime le fichier.
- Produces (`transfer/dialog.rs`) : `SaveKind::{PgDump /* .dump */, Sql /* existant */, SqlGz /* .sql.gz */, Sqlite /* .sqlite, .db */}` et leurs filtres.
- Produces (manager) : `pub async fn backup_guard(&self, workspace_id: &str, confirmed: bool) -> AppResult<()>` (`workspace_safe_mode` ≠ `Off` et `!confirmed` → `ConfirmationRequired`, message `"0"`) ; `pub async fn backup_password(&self, workspace_id: &str) -> AppResult<Option<String>>` (`resolve_password` sur la config du workspace, mêmes règles que `open_sql_session` : secret tenu, trousseau, `unbind_stale_keyring`).
- Produces (`job.rs`) : `pub async fn start(mgr: &SessionManager, tools: &ToolRegistry, run_dir: &Path, workspace_id: &str, req: BackupRequest, target: PathBuf, sink: EventSink) -> AppResult<TransferStart>` : `Transfers::begin(JobKind::Backup)`, puis tâche tokio : `PartFile::reserve`, mot de passe → `SecretFile` (puis la chaîne est lâchée), arguments réels, `Running::spawn`, `job.set_canceller(running.killer())`, sonde de taille + étape (`step`) cadencées par `Throttle`, fin : succès → gzip éventuel (lecture de la part en flux, `flate2::write::GzEncoder` dans `spawn_blocking`, seconde `PartFile`, `Progress { step: "Compressing", total_bytes }`) → `commit` → `Finished { bytes, notes: warnings, log }` ; code non nul → `Failed { error, log }` (cause reconnue : `Auth` mot de passe refusé, `Connection` serveur injoignable, `Invalid` version refusée, `Query` verrou non obtenu à temps ou droit manquant ; sinon `Query` avec les dernières lignes) ; annulation → `Cancelled`. `SecretFile`, `PartFile` non validée et processus lâchés dans tous les cas. Prévu pour l'injection de la route (Task 8) et de la branche SQLite (Task 9) : `fn endpoint(target) -> AppResult<(Endpoint, Option<OneShotHold>)>` retourne ici la connexion directe.
- Produces (commande) : `backup_start(app, workspace_id, request, confirmed, on_event: Channel<TransferEvent>) -> Option<TransferStart>` : `backup_guard` (avant tout le reste) → `check_request` + aperçu (outil disponible, sinon `NotFound` avec l'outil manquant) → `pick_save` (`None` si annulée) → `job::start`.

- [ ] **Step 1: Tests qui échouent** (intégration `tests/backup_dump.rs`, `job::start` appelé avec un chemin cible de dossier temporaire, chaque moteur de la matrice, compte `tmx_bk_<n>` au mot de passe hostile, base de test peuplée par le test : tables avec texte UTF-8 sur 4 octets, binaire 1 000 octets, `numeric(38,10)`, séquence avancée, fonction / procédure, déclencheur, vue ; 20 000 lignes) : `pg_custom_round_trips` (`pg_restore` de test dans `tmx_bk_restore_<n>` : mêmes tables, comptes, valeurs, séquence, fonction, déclencheur) ; `pg_plain_gzip_round_trips` (`gunzip` puis `psql -v ON_ERROR_STOP=1` de test) ; `mysql_round_trips` (MySQL 8.4 et MariaDB 11.4, client de test : lignes, emoji, binaire, routine, déclencheur) ; `schema_only_and_data_only` ; `selected_tables_only` (dont `a.b` et `x*` en PostgreSQL, `-x` en MySQL) ; `password_never_in_cmdline_or_environ` (Linux : pendant le dump, `/proc/<pid>/cmdline` et `/proc/<pid>/environ` de l'outil ne contiennent pas le mot de passe) ; `secret_file_removed_after_success_failure_cancel` (dossier privé vide de `*.cred` après chacun) ; `wrong_password_is_auth_and_leaves_no_file` ; `unreachable_server_is_connection_error` ; `cancel_kills_and_leaves_no_file` (200 000 lignes, annulation au premier `progress` → `Cancelled` en < 1 s, ni part ni cible ; une cible existante « old » intacte) ; `final_file_is_owner_only` (Unix) ; `progress_reports_bytes_and_step` ; `exactly_one_final_event` ; `prod_needs_confirmation` (manager, connexion `prod` : `backup_start` logique sans `confirmed` → `ConfirmationRequired`, aucun processus lancé — outil factice qui écrirait un témoin —, aucune lecture du trousseau) ; `older_tool_warning_in_notes` (MySQL 8.0 sur 8.4).
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test backup_dump` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** `prod_needs_confirmation` appelle `backup_guard` puis vérifie que rien d'autre n'a eu lieu (la commande l'appelle en premier).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust` → Expected: PASS ; `grep -c aws-lc src-tauri/Cargo.lock` → `0`.
- [ ] **Step 5: Commit** — `✨ feat(backup): back up PostgreSQL, MySQL and MariaDB with the native dump tools`

---

### Task 8: Sauvegarde à travers le tunnel SSH

**Files:**
- Create: `src-tauri/tests/backup_ssh.rs`
- Modify: `src-tauri/src/backup/job.rs` (`endpoint` : relais), `src-tauri/src/backup/preview.rs` (relais dans l'aperçu et refus TLS), `src-tauri/src/manager.rs` (`backup_target` gagne `route: relay::Route`)

**Dépend de :** Task 7 et #151 mergé. **Parallèle avec :** Task 9. **Taille :** S.

**Interfaces:**
- Consumes : `relay::Route { tunnel }`, `relay::OneShot::open`, `OneShot::take_failure` (#151).
- Produces : à travers SSH, `endpoint` ouvre un `OneShot` sur la route du workspace (tunnel vivant ou relevé par `live_tunnel`), donne `Endpoint { host: <hôte vu du serveur SSH>, port, relay: Some(local_addr) }`, et le job garde le `OneShot` **sans `confirm`** jusqu'à la fin de l'outil, puis le lâche ; un échec de l'outil précédé d'un `take_failure()` du relais donne ce message (seconde connexion, serveur injoignable depuis SSH). L'aperçu montre `hostaddr=127.0.0.1 port=<relay port>` pour PostgreSQL et `--host=127.0.0.1 --port=<relay port>` pour MySQL (marqueur textuel, aucun port ouvert par l'aperçu).

- [ ] **Step 1: Tests qui échouent** (sshd de test, hôtes `pg16`, `mysql8`, `mariadb11` vus du sshd) : `pg_backup_through_ssh_round_trips` ; `mysql_backup_through_ssh_round_trips` (MySQL et MariaDB) ; `pg_verify_full_through_ssh_checks_the_real_name` (CA de test, `VerifyFull` : réussite ; certificat d'un autre nom : échec TLS) ; `mysql_verify_full_through_ssh_refused` (`Invalid` avant tout processus) ; `intruder_on_relay_fails_the_backup` (unitaire de job : route de test et outil factice qui ouvre deux connexions vers son `--port` → `Failed` dont le message est celui du relais) ; `relay_closed_after_job` (après `Finished`, le port du relais refuse la connexion) ; `nothing_listens_while_idle` (aucun port de bouclage ouvert par une sauvegarde avant `start`).
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test backup_ssh` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(backup): back up through the workspace's SSH tunnel with a one-connection relay`

---

### Task 9: Copie d'une base SQLite par VACUUM INTO

**Files:**
- Create: `src-tauri/tests/backup_sqlite.rs`
- Modify: `src-tauri/src/backup/sqlite.rs` (vide depuis la Task 1), `src-tauri/src/backup/job.rs` (branche SQLite)

**Dépend de :** Task 7. **Parallèle avec :** Task 8. **Taille :** S.

**Interfaces:**
- Produces : `pub fn estimate_bytes(conn: &rusqlite::Connection) -> AppResult<u64>` (`page_count` × `page_size`) ; `pub fn vacuum_into(source: &Path, part: &Path, interrupt: &dyn Fn(rusqlite::InterruptHandle)) -> AppResult<()>` (bloquant : connexion `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` au fichier du workspace, la poignée d'interruption remise à l'appelant avant `VACUUM INTO ?1` avec le chemin de la part en paramètre ; si l'ouverture en lecture seule échoue, connexion ordinaire sans écriture, et le test le dit). Le job lance `vacuum_into` dans `spawn_blocking`, sonde la taille de la part (`total_bytes` = estimation), annule par `InterruptHandle::interrupt` (canceller du job), puis `PartFile::commit`. Pas de gzip, pas de tables, contenu `Full` seulement (refus de `check_request`).

- [ ] **Step 1: Tests qui échouent** : `vacuum_into_copy_is_identical` (mêmes tables, index, déclencheurs, lignes ; `PRAGMA integrity_check` = `ok`) ; `source_untouched` (octets et date de modification du fichier source inchangés) ; `wal_database_is_copied` (source en WAL avec des pages encore dans le `-wal`) ; `copy_is_a_snapshot` (une autre connexion écrit pendant la copie : la copie est cohérente) ; `cancel_interrupts_and_leaves_no_file` (500 000 lignes, annulation → `Cancelled`, ni part ni cible) ; `progress_estimate_bounded` (`bytes` ≤ `total_bytes` à chaque `progress`).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --test backup_sqlite` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(backup): copy a SQLite database with VACUUM INTO`

---

### Task 10: Réglages « Backup tools »

**Files:**
- Create: `src/features/settings/BackupToolsSection.tsx`, `src/features/settings/BackupToolsSection.test.tsx`
- Modify: `src/features/settings/SettingsDialog.tsx` (section `backupTools` dans `SECTIONS`), `src/features/settings/SettingsDialog.test.tsx`, `src/lib/strings.ts` (`strings.settings.sections.backupTools`, `strings.backupTools`)

**Dépend de :** Task 1. **Parallèle avec :** Tasks 2, 3, 4, 5, 11. **Taille :** S.

**Interfaces:**
- Consumes : `ipc.backupTools`, `ipc.backupToolsAddFolder`, `ipc.backupToolsRemoveFolder`, `DumpTool`, `BackupToolsState` (Task 1 ; IPC simulé dans les tests).
- Produces : section « Backup Tools » : tableau des outils (outil, famille, version, chemin coupé avec `tipIfCut`, origine : *Added folder* / *PATH* / *System*) ; liste des dossiers ajoutés avec **Remove** (par index) ; **Add Folder…** (la boîte native s'ouvre côté Rust ; `null` = rien ne change) ; **Rescan** ; état vide : quels paquets installer par système (Debian / Ubuntu `postgresql-client`, `default-mysql-client` ou `mariadb-client` ; Fedora ; Homebrew `libpq`, `mysql-client` ; Windows : installateurs officiels) ; une erreur (dossier sans outil) affichée sous le bouton.

- [ ] **Step 1: Tests qui échouent** : `lists_tools_with_version_path_and_origin` ; `add_folder_calls_backend_and_refreshes` ; `cancelled_picker_changes_nothing` ; `folder_without_tool_shows_the_error` ; `remove_only_added_folders` ; `rescan_reloads` ; `empty_state_explains_how_to_install` ; `SettingsDialog.test.tsx` : la section est listée et atteignable au clavier.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/settings` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Jetons de couleur, focus ring, `tip()`, textes dans `strings.ts`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; « Manual check (for a human) » dans la PR : ouvrir Réglages → Backup Tools, ajouter `/usr/lib/postgresql/16/bin`, voir `pg_dump 16`, le retirer.
- [ ] **Step 5: Commit** — `✨ feat(backup): Backup Tools settings to see the found tools and add a folder`

---

### Task 11: Fenêtre de sauvegarde

**Files:**
- Create: `src/features/backup/BackupDialog.tsx`, `src/features/backup/BackupDialog.test.tsx`, `src/features/backup/backupForm.ts`, `src/features/backup/backupForm.test.ts`, `src/features/backup/backupPrefs.ts`, `src/features/backup/backupPrefs.test.ts`
- Modify: `src/features/transfer/TransferProgress.tsx` (étape, pas de lignes pour une sauvegarde, journal repliable), `src/features/transfer/TransferProgress.test.tsx`, `src/stores/chrome.ts` (`backupRequest`, `requestBackup(workspaceId)`), `src/features/workspace/WorkspaceView.tsx` (monte `BackupDialog` à la requête), `src/features/workspace/WorkspaceView.test.tsx`, `src/lib/strings.ts` (`strings.backup`), `src/CLAUDE.md` (dossier `backup` dans la liste des features)

**Dépend de :** Task 1 et la Task 6 du plan import / export. **Parallèle avec :** Tasks 2, 3, 4, 5, 10. **Taille :** M.

**Interfaces:**
- Consumes : `ipc.backupPreview`, `ipc.backupStart`, `ipc.transferCancel`, `ipc.databasesList`, le catalogue (`useCatalog`) pour les tables, `useTransfers` (`started`, `applyEvent`, `transferListener`), `TransferProgress`, `ConfirmDialog`, `capabilitiesOf`.
- Produces :
  - `backupForm.ts` : `export interface BackupFormState { database: string | null; content: BackupContent; tablesMode: "all" | "selected"; tables: ObjectRef[]; format: BackupFormat; gzip: boolean; toolId: string | null; pg: PgBackupOptions; mysql: MySqlBackupOptions }` ; `defaultForm(dialect, currentDatabase)` ; `toRequest(state, now: Date): BackupRequest` (`stamp` en heure locale `AAAAMMJJ-HHMMSS`) ; `formRules(state, ctx)` (ce qui est caché ou désactivé et pourquoi : gzip absent en *Custom* / SQLite, *Selected* désactivé pour une autre base PostgreSQL, `createDatabase` ↔ tables, GTID seulement si `preview.flavor === "mysql"`).
  - `backupPrefs.ts` : `loadBackupPrefs(connectionId)` / `saveBackupPrefs(connectionId, p)` (clé `tablemax.backup.v1`, `try/catch`, valeurs inconnues ignorées ; jamais la sélection de tables).
  - `BackupDialog` (`{ workspace, onClose }`, `role="dialog"`, `aria-modal="true"`, `useRestoreFocus`, Échap) : base, outil (choisi, raison, autres outils utilisables, avertissements, aide d'installation et lien vers les réglages si `missing`), contenu, tables (liste cochable, Tout / Rien), format, gzip, options du moteur, commande (texte en lecture seule), **Back Up…**. L'aperçu se recalcule 200 ms après le dernier changement. `backupStart` rejeté en `ConfirmationRequired` → `ConfirmDialog` (connexion, tag, base, outil, commande, phrase de la spec §4) → nouvel appel avec `confirmed: true` ; `null` (boîte d'enregistrement annulée) → la fenêtre reste ; ensuite `TransferProgress` dans la fenêtre, **Run in Background**, **Cancel**.
  - `TransferProgress` : pour `kind === "backup"`, pas de nombre de lignes ; `step` affiché ; `log` repliable (« Show log ») à la fin ou en échec.

- [ ] **Step 1: Tests qui échouent.** `backupForm.test.ts` : `defaults_per_dialect` ; `to_request_local_stamp` ; `rules_hide_and_disable_with_reasons`. `backupPrefs.test.ts` : `per_connection_without_tables`, `broken_storage_gives_defaults`. `BackupDialog.test.tsx` : `opens_on_current_database` ; `options_per_engine` (PostgreSQL, MySQL, MariaDB, SQLite) ; `preview_refreshes_after_changes` (horloge simulée, un appel) ; `missing_tool_shows_install_help_and_disables` ; `warnings_shown` ; `selected_tables_disabled_for_other_pg_database` ; `create_database_disables_table_selection` ; `prefs_remembered_per_connection` ; `protected_connection_confirms_then_retries_confirmed` ; `cancelled_save_dialog_keeps_window` ; `progress_then_finished_shows_path_and_log` ; `run_in_background_closes_and_keeps_the_job` ; `cancel_calls_transfer_cancel` ; `failure_shows_cause_and_log` ; `escape_and_focus_trap`. `TransferProgress.test.tsx` : `backup_shows_step_not_rows`, `log_disclosure`. `WorkspaceView.test.tsx` : `backup_request_mounts_the_dialog_for_its_workspace`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/backup src/features/transfer src/features/workspace/WorkspaceView.test.tsx` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Bouton destructeur absent (une sauvegarde n'est pas destructive) ; bouton principal `bg-accent-strong` + `text-accent-contrast`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(backup): Back Up Database window with tool, content, tables, format and progress`

---

### Task 12: Entrées, capacité allumée, documentation

**Files:**
- Create: `docs/notes/backup-01-manual-check.md`, `docs/notes/backup-01-followups.md`
- Modify: `src-tauri/src/driver/mod.rs` (`capabilities()` : `backup` vrai sauf MongoDB ; test), `src/stores/workspaces.ts` (`sqlCapabilities`), `src/stores/workspaces.test.ts`, `src/features/palette/actions.ts` (`backup.database`), `src/features/palette/actions.test.ts`, `src/features/sidebar/SidebarFooter.tsx` (menu « More »), `src/features/sidebar/SidebarFooter.test.tsx`, `src/lib/strings.ts`, `README.md` (section « Backup » : outils et versions, où ils sont cherchés, réglage, mot de passe jamais en ligne de commande, SSH, correspondance TLS et refus, fichier 0600, gzip, SQLite, restauration avec les outils standard en attendant l'étape 2), `CLAUDE.md` (`docs/notes/` : les deux notes), `src-tauri/CLAUDE.md` (module `backup/` ; règle « processus enfants » : `tokio::process` depuis Rust seulement, environnement vidé, secret par fichier 0600, jamais de plugin `shell`), `docs/notes/distribution-01-manual-check.md` (s'il existe : lignes Windows / macOS de la sauvegarde ; sinon une section du manual check de la sauvegarde), `docs/superpowers/specs/2026-12-08-tablemax-backup-restore-design.md` (amendement daté de ce qui diffère)

**Dépend de :** Tasks 1 à 11. **Parallèle avec :** aucune. **Taille :** S.

**Interfaces:**
- Produces : `capabilities(kind).backup` vrai pour PostgreSQL, MySQL, MariaDB, SQLite ; action de palette « Back Up Database… » (`when` : workspace connecté et `capabilitiesOf(w).backup`) qui appelle `requestBackup` ; même entrée dans le menu « More » du pied de la barre latérale.

- [ ] **Step 1: Tests qui échouent** : Rust `capabilities_per_kind` (`backup` vrai sauf MongoDB) ; TS `backup_action_only_when_capable` (absente pour MongoDB et sans connexion), `sidebar_more_menu_has_backup`, `sql_capabilities_include_backup`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/palette src/features/sidebar src/stores && cargo test --manifest-path src-tauri/Cargo.toml --lib driver` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** `backup-01-manual-check.md` : parcours complet avec captures (PostgreSQL *Custom* et *Plain* + gzip, MySQL, MariaDB, SQLite, à travers SSH, connexion `prod` → confirmation, outil manquant → aide, dossier ajouté, annulation, arrière-plan, restauration du fichier avec `pg_restore` / `mysql` à la main, `ps -ef` pendant un dump sans mot de passe) ; `backup-01-followups.md` : ce qui reste et les questions de la spec §10.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust && bash scripts/check-no-secrets.sh` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(backup): Back Up Database in the palette and the sidebar, docs and manual check`
