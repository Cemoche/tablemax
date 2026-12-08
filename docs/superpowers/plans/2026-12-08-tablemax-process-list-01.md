# TableMax — Process list étape 1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Voir les sessions et requêtes du serveur (PostgreSQL, MySQL, MariaDB) dans un dialogue « Process List » ouvert par `Ctrl+.` ou la palette, les filtrer, les trier, les rafraîchir, et arrêter une requête ou une connexion — toujours après confirmation, sous le safe mode d'une base `prod`.

**Architecture:** Backend : `driver/processes.rs` lit et arrête les process par des fonctions sur `&dyn Session` (SQL propre à chaque moteur, aucun changement des traits) ; le `SessionManager` les exécute sur une **session SQL dédiée** (celle des onglets SQL, ouverte par le dialogue), avec la garde commune du safe mode et l'historique. Frontend : `features/processes/` (dialogue modal monté par `WorkspaceView`, grille `DataGrid` en lecture seule, tri et filtres côté interface), ouvert par une requête du store `chrome` ; la capacité `processes` l'allume (dernière tâche).

**Tech Stack:** rien de nouveau : `tokio-postgres` (`Config::application_name`), `mysql_async`, React 19, Zustand, `DataGrid` (Glide), Vitest.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-server-admin-design.md`, partie A (§A.2 objectifs, §A.3 non- et anti-objectifs, §A.4 décisions P1 à P10) et §3 (décisions communes C1 à C5) · epic #15.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, couleurs par les tokens, focus ring, `tip()` et `softDisabled()`, I/O asynchrones et annulables, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`, capabilities Tauri `core:default` inchangées).
- **Capacité éteinte jusqu'à la Task 7** : `Capabilities.processes` existe dès la Task 1 mais vaut `false` partout ; la Task 7 la met à `true` pour PostgreSQL, MySQL et MariaDB. Le backend ne lit pas ce drapeau : il refuse d'après le dialecte de la session (SQLite → `Invalid`, « SQLite has no server processes »), si bien que les commandes marchent et sont testées avant.
- **Session dédiée** : la liste et les arrêts passent par une session ouverte avec `sql_session_open(workspaceId, null)` à l'ouverture du dialogue et fermée par `sql_session_close` à sa fermeture. Jamais par la connexion de navigation (`browse`). La session de la liste est exclue de la liste (PostgreSQL `pid <> pg_backend_pid()`, MySQL / MariaDB `CONNECTION_ID()`) et un arrêt qui la viserait est refusé pour cette cible.
- **Arrêts** : deux actions, `KillAction::Query` (`SELECT pg_cancel_backend(<id>)`, `KILL QUERY <id>`) et `KillAction::Connection` (`SELECT pg_terminate_backend(<id>)`, `KILL CONNECTION <id>`). Le texte est construit par le backend depuis l'entier typé, et c'est ce texte exact que la confirmation affiche (`processes_kill_sql`) puis qu'exécute `processes_kill`. Identifiant refusé (`Invalid`) au-delà de `i32::MAX` pour PostgreSQL et de 2^53 − 1 partout.
- **Safe mode** : chaque cible compte comme `StatementClass::Write` (jamais `safety::classify`, qui lit `SELECT pg_cancel_backend(…)` comme une lecture) ; `processes_kill` non confirmé sur une connexion dont le mode effectif (`workspace_safe_mode`) le demande → `ConfirmationRequired` (message : indices `"0,1"`) avant toute instruction. L'interface montre **toujours** une confirmation, même safe mode désactivé, puis envoie `confirmed: true`.
- **Historique** : chaque instruction d'arrêt (succès ou erreur) va dans l'historique de la connexion ; la lecture de la liste n'y va pas.
- MySQL / MariaDB : `SHOW FULL PROCESSLIST`, colonnes lues par leur nom sans tenir compte de la casse (MariaDB ajoute `Progress`). PostgreSQL : `pg_stat_activity`, colonnes présentes depuis PostgreSQL 10 seulement.
- Liste plafonnée à `MAX_RESULT_ROWS` (10 000) avec `truncated` ; texte des requêtes coupé comme une cellule (`TEXT_PREVIEW_CHARS`).
- Interface : dialogue `role="dialog"`, `aria-modal="true"` (les raccourcis des onglets se taisent dessous), `Escape` ferme, `useRestoreFocus` ; aucune couleur hors tokens ; bouton destructeur `bg-danger-strong` + `text-danger-contrast`.
- Tests d'intégration : boucle sur `common::pg_urls()` et `common::mysql_urls()` (MySQL 8.4 puis MariaDB 11.4) ; comptes de test créés et supprimés par le test (noms `tmx_proc_<n>`, mot de passe documenté `tablemax`) ; une session « victime » ouverte par `driver::connect` exécute `SELECT pg_sleep(30)` / `SELECT SLEEP(30)` dans une tâche tokio, et le test attend (≤ 5 s, en sondant la liste) qu'elle apparaisse.

## Review Focus

1. **Le bon process est arrêté, et seulement lui** : identifiants entiers typés jusqu'au texte SQL, id disparu entre la lecture et l'arrêt signalé proprement, session de la liste jamais visée → tests `kill_sql_per_dialect_and_action`, `kill_sql_refuses_out_of_range_ids` (Task 2), `kill_of_a_gone_process_is_reported`, `own_connection_cannot_be_killed` (Task 2).
2. **Safe mode** : sur une connexion `prod`, un arrêt non confirmé est refusé avant tout envoi, les victimes tournent toujours → test `kill_on_prod_needs_confirmation` (Task 3) ; l'interface confirme toujours → `confirm_shows_backend_statements`, `cancel_kills_nothing` (Task 6).
3. **La liste répond quand le workspace est bloqué** (commit de la grille qui attend un verrou de ligne) : on liste la session qui tient le verrou, on ferme sa connexion, le commit aboutit → test `list_answers_while_browse_is_blocked` (Task 3).
4. **Comptes aux droits restreints** : MySQL sans `PROCESS` ne voit que ses sessions, PostgreSQL voit `<insufficient privilege>` à la place du texte ; arrêter la session d'un autre compte donne une erreur par ligne, sans faire échouer les autres → test `restricted_account_lists_and_is_refused` (Task 2).
5. **Pas de gel, pas de chevauchement** : le rafraîchissement automatique n'empile jamais deux lectures ; la fermeture du dialogue annule une lecture en cours et ferme la session → tests `auto_refresh_never_overlaps`, `closing_cancels_and_closes_the_session` (Task 4).

## Ordre et parallélisme

| Vague | Tâches | Pourquoi |
|---|---|---|
| 1 | Task 1 | Le contrat (types Rust et TS, wrappers IPC, capacité éteinte) dont tout dépend. |
| 2 | Task 2 ∥ Task 4 | Aucun fichier commun : Task 2 = `src-tauri/src/driver/`, `src-tauri/tests/processes.rs` ; Task 4 = `src/features/processes/`, `src/lib/strings.ts`. Task 4 teste avec l'IPC simulé. |
| 3 | Task 3 (après 2) ∥ Task 5 (après 4) ∥ Task 6 (après 4) | Task 3 = `manager.rs`, `commands.rs`, `lib.rs`, `tests/manager_processes.rs`. Task 5 et Task 6 n'ont en commun que `src/lib/strings.ts` (clés différentes : conflit d'ajout à résoudre par `git merge origin/main`). |
| 4 | Task 7 | Allume la capacité quand le backend (3) et l'interface (5, 6) sont mergés. |

Avec le plan « User management étape 1 » (#14), qui peut avancer en même temps : modules distincts, mais mêmes fichiers d'enregistrement (`driver/mod.rs` `Capabilities`, `commands.rs`, `lib.rs`, `manager.rs`, `ipc.ts`, `types.ts`, `types.shape.test.ts`, `strings.ts`, `stores/chrome.ts`, `stores/workspaces.ts`, `WorkspaceView.tsx`, `palette/actions.ts`, `README.md`) : uniquement des ajouts, conflits triviaux.

---

### Task 1: Contrat de la liste des process (types, capacité éteinte, IPC)

**Taille :** S · **Dépend de :** —

**Files:**
- Create: `src-tauri/src/driver/processes.rs`
- Modify: `src-tauri/src/driver/mod.rs` (`pub mod processes;`, champ `processes` de `Capabilities`, `capabilities()`, test `capabilities_per_kind`), `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`, `src/stores/workspaces.ts` (`sqlCapabilities`, `documentCapabilities`), `src/stores/workspaces.test.ts`, et les objets `Capabilities` écrits en dur dans les tests TS que `tsc` signale
- Test: `src-tauri/src/driver/processes.rs` (tests), `src-tauri/src/driver/mod.rs` (tests), `src/lib/types.shape.test.ts`

**Interfaces:**
- Produces (Rust, `driver/processes.rs`, tous `#[serde(rename_all = "camelCase")]`) :
  - `#[derive(Debug, Clone, Serialize, PartialEq)] pub struct ProcessInfo { pub id: u64, pub user: Option<String>, pub host: Option<String>, pub database: Option<String>, pub application: Option<String>, pub state: Option<String>, pub wait: Option<String>, pub seconds: Option<u64>, pub transaction_seconds: Option<u64>, pub query: Option<String>, pub idle: bool, pub background: bool }` — `state` : PostgreSQL `state`, MySQL `Command` ; `wait` : PostgreSQL `wait_event_type: wait_event`, MySQL `State` ; `seconds` : temps dans l'état courant ; `transaction_seconds` : PostgreSQL seulement.
  - `#[derive(Debug, Clone, Serialize, PartialEq)] pub struct ProcessList { pub processes: Vec<ProcessInfo>, pub truncated: bool }`.
  - `#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)] pub enum KillAction { Query, Connection }` (wire `"query"`, `"connection"`).
  - `#[derive(Debug, Clone, Serialize, PartialEq)] pub struct KillOutcome { pub id: u64, pub sql: String, pub error: Option<String> }` (`error: None` = signal envoyé / thread arrêté).
  - `pub const NO_PROCESSES: &str = "SQLite has no server processes";`
- Produces (Rust, `driver/mod.rs`) : `Capabilities.processes: bool`, `false` pour tous les moteurs (Task 7 l'allume).
- Produces (TS) : `ProcessInfo`, `ProcessList`, `KillAction = "query" | "connection"`, `KillOutcome` dans `types.ts` ; `Capabilities.processes: boolean` ; `ipc.ts` : `processesList(sessionId: string): Promise<ProcessList>`, `processesKillSql(sessionId: string, ids: number[], action: KillAction): Promise<string[]>`, `processesKill(sessionId: string, ids: number[], action: KillAction, confirmed: boolean): Promise<KillOutcome[]>` (commandes `processes_list`, `processes_kill_sql`, `processes_kill`, ajoutées côté Rust par la Task 3) ; `sqlCapabilities` et `documentCapabilities` : `processes: false`.

- [ ] **Step 1: Tests qui échouent.** Rust : `process_types_wire_shape` (un `ProcessInfo` complet, un `ProcessList`, `KillAction::Connection`, un `KillOutcome` avec erreur, sérialisés : clés camelCase attendues, `KillAction` désérialisé depuis `"query"`) ; `capabilities_per_kind` attend `processes: false` partout et la clé `"processes"` dans le JSON. TS (`types.shape.test.ts`) : les quatre formes et `Capabilities.processes` épinglées sur le JSON Rust.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib driver && pnpm test src/lib/types.shape.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Aucune requête ni commande ici : types, champ de capacité, wrappers IPC.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS ; aucun changement visible dans l'application.
- [ ] **Step 5: Commit** — `✨ feat(processes): wire types, IPC wrappers and the processes capability (off)`

---

### Task 2: Lire et arrêter les process (PostgreSQL, MySQL, MariaDB)

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Modify: `src-tauri/src/driver/processes.rs`, `src-tauri/src/driver/postgres.rs` (`application_name`), `src-tauri/CLAUDE.md` (ligne `driver/processes.rs` dans la carte des modules)
- Create: `src-tauri/tests/processes.rs`

**Interfaces:**
- Consumes : types de la Task 1 ; `Session::execute`, `Session::dialect`.
- Produces (`driver/processes.rs`) :
  - `pub async fn list(s: &dyn Session) -> AppResult<ProcessList>` — PostgreSQL : `pg_stat_activity` sans `pg_backend_pid()` ; `seconds` = maintenant − `query_start` si `state = 'active'`, sinon − `state_change` ; `transaction_seconds` depuis `xact_start` ; `host` = `client_addr:client_port` (`None` pour un socket local ou un process de fond) ; `idle` = `state = 'idle'` ; `background` = `backend_type <> 'client backend'`. MySQL / MariaDB : `SELECT CONNECTION_ID()` puis `SHOW FULL PROCESSLIST`, ligne de la session exclue ; `idle` = `Command = 'Sleep'` ; `background` = `is_mysql_background(user, command)`. SQLite → `Invalid` (`NO_PROCESSES`).
  - `pub fn kill_sql(dialect: Dialect, id: u64, action: KillAction) -> AppResult<String>` (les quatre formes des Global Constraints ; bornes des identifiants ; SQLite → `Invalid`).
  - `pub async fn kill(s: &dyn Session, ids: &[u64], action: KillAction) -> AppResult<Vec<KillOutcome>>` — lit l'identifiant de la session une fois ; pour chaque id : propre session → `error: Some("this is the process list's own connection")` sans rien envoyer ; sinon `execute(kill_sql(..))` ; PostgreSQL qui renvoie `false` → `error: Some("no such process (it may have ended)")` ; MySQL 1094 (« Unknown thread id ») → même message ; toute autre erreur du serveur → son message. `Err` seulement si la session de la liste elle-même est perdue (`ConnectionLost`) ou le dialecte non pris en charge. Chaque arrêt est indépendant.
  - `fn parse_mysql(rs: &ResultSet, own_id: u64) -> Vec<ProcessInfo>` et `fn is_mysql_background(user: Option<&str>, command: Option<&str>) -> bool` (utilisateurs `system user`, `event_scheduler` ; commandes `Daemon`, `Binlog Dump`, `Binlog Dump GTID`).
- Produces (`postgres.rs`) : chaque connexion PostgreSQL porte `application_name = "TableMax"` (`Config::application_name`).

- [ ] **Step 1: Tests unitaires qui échouent** : `kill_sql_per_dialect_and_action` (les quatre textes exacts pour l'id 1234) ; `kill_sql_refuses_out_of_range_ids` (PostgreSQL `i32::MAX + 1`, MySQL 2^53) ; `sqlite_has_no_processes` (`list` et `kill` sur une session SQLite → `Invalid`, message `NO_PROCESSES`) ; `mysql_rows_parse_with_and_without_progress` (deux `ResultSet` synthétiques, en-têtes en casse variable, la ligne `own_id` retirée, `Info` NULL → `query: None`) ; `mysql_background_threads`.
- [ ] **Step 2: Tests d'intégration qui échouent** (`tests/processes.rs`, chaque test boucle sur les URLs PostgreSQL puis MySQL / MariaDB) : `lists_other_sessions_not_its_own` (la victime apparaît avec son utilisateur, sa base, son texte de requête et `seconds` ≥ 1 ; l'id de la session de la liste est absent) ; `idle_sessions_are_marked` (une session connectée sans rien faire → `idle`) ; `background_processes_are_marked` (PostgreSQL : au moins un process de fond, par exemple le checkpointer) ; `kill_query_keeps_the_session` (la victime reçoit une erreur d'annulation, puis `SELECT 1` réussit sur elle) ; `kill_connection_ends_it` (la victime voit `ConnectionLost` ou `is_lost()`) ; `kill_of_a_gone_process_is_reported` (id d'une session fermée → `error` « no such process ») ; `own_connection_cannot_be_killed` ; `restricted_account_lists_and_is_refused` (compte `tmx_proc_<n>` sans `PROCESS` / rôle simple : MySQL ne liste que ses sessions, PostgreSQL voit les autres avec `<insufficient privilege>` ; tuer la victime du superutilisateur → `error` non vide, la cible suivante est quand même traitée ; compte supprimé à la fin) ; `tablemax_sessions_are_named` (PostgreSQL : la victime ouverte par `driver::connect` a `application: Some("TableMax")`). Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test processes` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Requêtes en texte fixe (aucun paramètre venant de l'interface, hormis les ids entiers) ; colonnes lues par leur nom.
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS, suites existantes vertes (le nom d'application ne change rien d'autre).
- [ ] **Step 5: Commit** — `✨ feat(processes): list and kill server processes on PostgreSQL, MySQL and MariaDB`

---

### Task 3: Commandes, session dédiée, garde du safe mode, historique

**Taille :** M · **Dépend de :** Task 2

**Files:**
- Modify: `src-tauri/src/manager.rs` (+ tests), `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs` (`generate_handler!`)
- Create: `src-tauri/tests/manager_processes.rs`

**Interfaces:**
- Consumes : `processes::{list, kill, kill_sql}` (Task 2) ; `sql_entry`, `workspace_safe_mode`, `safety::needs_confirmation`, `flush_history` du manager ; wrappers IPC de la Task 1 (noms de commandes).
- Produces (`SessionManager`) :
  - `pub async fn processes_list(&self, session_id: &str) -> AppResult<ProcessList>` ;
  - `pub async fn processes_kill_sql(&self, session_id: &str, ids: &[u64], action: KillAction) -> AppResult<Vec<String>>` (affichage seulement, rien n'est envoyé) ;
  - `pub async fn processes_kill(&self, session_id: &str, ids: &[u64], action: KillAction, confirmed: bool) -> AppResult<Vec<KillOutcome>>` — ordre : liste vide → `Ok(vec![])` ; dialecte SQLite → `Invalid` ; puis, si `!confirmed`, `workspace_safe_mode` + `needs_confirmation(mode, &[Write; n])` → `ConfirmationRequired` ; puis les arrêts ; une entrée d'historique par instruction (`sql`, erreur éventuelle).
  - Les deux appels qui parlent au serveur s'exécutent comme un lot sur la session (un `BatchCtl` installé : un appel concurrent est refusé avec `Invalid` « a query is already running », et `cancel(session_id)` interrompt une lecture).
- Produces (commandes) : `processes_list(session_id)`, `processes_kill_sql(session_id, ids: Vec<u64>, action)`, `processes_kill(session_id, ids: Vec<u64>, action, confirmed)` ; enregistrées dans `generate_handler!`.

- [ ] **Step 1: Tests qui échouent.** Unitaires (`manager.rs`, SQLite) : `processes_on_sqlite_are_not_supported` (session SQL ouverte sur le fixture SQLite : `processes_list` et `processes_kill` → `Invalid`, historique vide) ; `empty_kill_is_a_no_op`. Intégration (`tests/manager_processes.rs`, PostgreSQL et MySQL / MariaDB, connexion enregistrée puis `open_workspace`) : `list_and_kill_through_a_dedicated_session` (`open_sql_session` → la victime est listée → `processes_kill(.., Query, false)` sur une connexion `local` réussit) ; `kill_on_prod_needs_confirmation` (`EnvTag::Prod`, deux victimes : non confirmé → `ConfirmationRequired` « 0,1 » et les deux tournent toujours ; confirmé → les deux arrêtées) ; `list_answers_while_browse_is_blocked` (table unique avec clé primaire ; une session SQL ouvre une transaction et met à jour la ligne 1 ; `changes_apply` sur la même ligne part dans une tâche et attend le verrou ; `processes_list` sur la session dédiée répond en moins de 2 s et montre la session qui tient le verrou ; `processes_kill(.., Connection, true)` sur elle ; le commit aboutit) ; `kill_statements_go_to_history` (`history_list` de la connexion contient l'instruction exacte, avec l'erreur pour un id disparu). Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test manager_processes` → Expected: FAIL.
- [ ] **Step 2: Vérifier l'échec des unitaires** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib manager` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Comme `changes_apply` : la garde du safe mode passe avant tout ; comme `execute_batch` : l'exclusivité par `BatchCtl` et `EndBatch`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(processes): process list commands on a dedicated session, with safe mode and history`

---

### Task 4: Dialogue « Process List » — lecture, filtres, tri, rafraîchissement

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Create: `src/features/processes/ProcessListDialog.tsx`, `src/features/processes/useProcessList.ts`, `src/features/processes/processRows.ts` (+ `ProcessListDialog.test.tsx`, `useProcessList.test.ts`, `processRows.test.ts`)
- Modify: `src/lib/strings.ts` (`strings.processes`)

**Interfaces:**
- Consumes : `sqlSessionOpen`, `sqlSessionClose`, `sqlCancel`, `processesList` (Task 1, simulés dans les tests) ; `DataGrid` en lecture seule (`sortable`, `sort`, `onSort`) ; `toAppError`.
- Produces :
  - `processRows.ts` : `interface ProcessFilter { text: string; database: string | null; hideIdle: boolean; hideBackground: boolean }` ; `filterProcesses(list: ProcessInfo[], f: ProcessFilter): ProcessInfo[]` (texte sur utilisateur, hôte, base, application, état, attente, requête, sans casse) ; `sortProcesses(list, sort: [keyof ProcessInfo, SortDir])` (défaut `["seconds", "desc"]`, valeurs absentes en dernier) ; `processesResultSet(list, dialect: Dialect): ResultSet` (colonnes `ID`, `User`, `Host`, `Database`, `Application` et `Transaction` pour PostgreSQL seulement, `State`, `Waiting`, `Time`, `Query`) ; `databasesOf(list): string[]`.
  - `useProcessList(workspaceId: string)` → `{ list, loading, error, refresh, autoRefresh, setAutoRefresh, sessionId }` : ouvre la session au montage (`sqlSessionOpen(workspaceId)`), lit, rouvre la session une fois sur `connectionLost` ; `autoRefresh` ∈ `0 | 2 | 5 | 10` (secondes, `0` = Off, défaut), le prochain tour part seulement après la fin du précédent ; au démontage : `sqlCancel` puis `sqlSessionClose`.
  - `ProcessListDialog({ workspace, onClose })` : titre « Process List » et nom de la connexion ; barre : recherche (« Filter processes »), sélecteur de base (« All databases » + `databasesOf`), cases « Hide idle » et « Hide background » (cochées), « Auto refresh » (Off, 2 s, 5 s, 10 s), « Refresh » ; compteur « n of m processes » ; grille ; note fixe sur les droits ; « liste tronquée » si `truncated` ; erreur en `role="alert"` ; `Escape` et « Close » ferment. Pas d'action d'arrêt (Task 6).

- [ ] **Step 1: Tests qui échouent.** `processRows.test.ts` : `filters_idle_background_text_and_database`, `sorts_longest_first_by_default`, `columns_per_dialect` (PostgreSQL avec `Application` et `Transaction`, MySQL sans), `missing_values_sort_last`. `useProcessList.test.ts` (faux minuteurs) : `opens_a_session_and_lists`, `auto_refresh_never_overlaps` (une lecture lente : aucun deuxième appel avant sa fin), `connection_lost_reopens_once`, `closing_cancels_and_closes_the_session`. `ProcessListDialog.test.tsx` : `shows_rows_and_count`, `search_and_toggles_filter_rows`, `header_click_sorts`, `refresh_reloads`, `error_is_announced`, `escape_closes`, `rights_note_is_shown`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/processes` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Le dialogue occupe presque toute la fenêtre (`max-w-[95vw]`, `h-[85vh]`) ; contrôles avec le focus ring de `src/CLAUDE.md`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(processes): Process List dialog with filters, sorting and refresh`

---

### Task 5: Points d'entrée — palette et `Ctrl+.`

**Taille :** S · **Dépend de :** Task 4

**Files:**
- Modify: `src/lib/keymapRegistry.ts`, `src/lib/keymap-actions.json`, `src-tauri/src/settings.rs` (`KEYMAP_ACTION_IDS`), `src/lib/strings.ts` (`keymap["processes.open"]`, `palette.action.processList`), `src/features/palette/actions.ts` (+ `actions.test.ts`), `src/stores/chrome.ts` (`processListRequest`, `requestProcessList`), `src/features/workspace/WorkspaceView.tsx` (+ `WorkspaceView.test.tsx`), `README.md` (ligne du tableau des raccourcis)

**Interfaces:**
- Consumes : `ProcessListDialog` (Task 4), `capabilitiesOf`, `useAction`, `useOnRequest`.
- Produces : action `processes.open` (portée `global`, défaut `Mod+.`, à la fin de `keymap-actions.json` **et** de `KEYMAP_ACTION_IDS`) ; action de palette `processes.open` (« Process List »), visible quand le workspace actif est connecté et `capabilitiesOf(ws).processes`, qui appelle `useChrome.getState().requestProcessList()` ; `WorkspaceView` ouvre le dialogue sur ce raccourci ou cette requête, avec les mêmes conditions, et le rend pour son workspace.

- [ ] **Step 1: Tests qui échouent** : `palette_shows_process_list_only_with_the_capability` (capacités simulées avec `processes: true` / SQLite) ; `shortcut_opens_the_dialog` (Ctrl+. → dialogue, `sqlSessionOpen` appelé) ; `shortcut_does_nothing_without_the_capability` ; `shortcut_ignored_while_disconnected` ; `palette_request_opens_the_dialog`. Les tests existants `readmeShortcuts.test.ts`, `keymap.test.ts` et `keymap_action_ids_match_the_shared_fixture` (Rust) doivent rester verts.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/palette src/features/workspace` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib settings` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(processes): open the process list from the palette and with Ctrl+.`

---

### Task 6: Arrêter des process — sélection, confirmation, résultats

**Taille :** M · **Dépend de :** Task 4

**Files:**
- Create: `src/features/processes/KillConfirmDialog.tsx` (+ `KillConfirmDialog.test.tsx`)
- Modify: `src/features/processes/ProcessListDialog.tsx` (+ test), `src/features/grid/DataGrid.tsx` (+ `DataGrid.test.tsx`), `src/lib/strings.ts`

**Interfaces:**
- Consumes : `processesKillSql`, `processesKill` (Task 1, simulés) ; `useLiveEnv` (mode effectif et tag, comme `QueryTab`) ; `safeModeBannerText`, `ENV_BG` ; `softDisabled`, `tip`.
- Produces :
  - `DataGrid` : prop optionnelle `onSelectedRowIndices?: (rows: number[]) => void`, appelée avec les lignes de `highlighted` (même règle que `onSelectedRows`), sans changer le comportement existant.
  - Boutons « Kill Query » et « Kill Connection » dans la barre du dialogue, `softDisabled` sans sélection (avec leur infobulle) ; la sélection est gardée par id de process, pas par indice, et suit le tri et les filtres.
  - Flux : ids sélectionnés → `processesKillSql` → `KillConfirmDialog({ action, statements, connectionName, envTag, mode, onConfirm, onCancel })` : titre « Kill query? » / « Kill connection? », conséquence (« The running statement stops; the session stays connected. » / « The session is closed and its open transaction is rolled back. »), les instructions en `<pre>`, bandeau d'environnement et de mode quand `mode !== "off"`, « Cancel » focalisé, bouton destructeur `bg-danger-strong text-danger-contrast` → `processesKill(sessionId, ids, action, true)` → résultats : erreurs par id en `role="alert"` (« 1234: no such process (it may have ended) »), succès en `role="status"` → `refresh()`.

- [ ] **Step 1: Tests qui échouent** : `DataGrid.test.tsx` `reports_selected_row_indices` ; `KillConfirmDialog.test.tsx` `shows_statements_and_consequence`, `protected_mode_shows_the_banner`, `escape_and_cancel_do_nothing_else` ; `ProcessListDialog.test.tsx` `kill_buttons_off_without_selection`, `confirm_shows_backend_statements`, `confirm_kills_with_confirmed_and_refreshes`, `cancel_kills_nothing`, `per_process_errors_are_listed`, `selection_follows_ids_across_refresh`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/processes src/features/grid/DataGrid.test.tsx` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS (les tests de focus ring et de couleurs, `focusRing.test.ts`, `textColor.test.ts`, `accentText.test.ts`, inclus).
- [ ] **Step 5: Commit** — `✨ feat(processes): kill queries and connections with a confirmation`

---

### Task 7: Activation, documentation, vérification manuelle

**Taille :** S · **Dépend de :** Task 3, Task 5, Task 6

**Files:**
- Modify: `src-tauri/src/driver/mod.rs` (`processes: true` pour PostgreSQL, MySQL, MariaDB ; test), `src/stores/workspaces.ts` (`sqlCapabilities` : `processes: dialect !== "sqlite"`) (+ `workspaces.test.ts`), `src/lib/types.shape.test.ts` (valeur de l'exemple), `README.md` (section « Process list » : ouverture, colonnes, filtres, arrêts, confirmation et safe mode, droits nécessaires `PROCESS` / `CONNECTION_ADMIN` / `pg_signal_backend` / `pg_read_all_stats`), `src/CLAUDE.md` (dossier `processes` dans la liste des features)
- Create: `docs/notes/process-list-01-manual-check.md`, `docs/notes/process-list-01-followups.md`

**Interfaces:**
- Consumes : tout ce qui précède.
- Produces : la liste des process visible pour l'utilisateur sur PostgreSQL, MySQL et MariaDB.

- [ ] **Step 1: Tests qui échouent** : `capabilities_per_kind` (Rust) attend `processes` vrai pour PostgreSQL, MySQL, MariaDB et faux pour SQLite et MongoDB ; `workspaces.test.ts` « capability mirrors » idem pour `sqlCapabilities` / `documentCapabilities`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib driver && pnpm test src/stores` → Expected: FAIL.
- [ ] **Step 3: Implémenter**, puis écrire `process-list-01-manual-check.md` (pour un humain, avec `pnpm demo:db` ou la pile de test) : PostgreSQL et MySQL, en direct et par SSH ; `Ctrl+.` depuis un onglet de table et depuis l'éditeur SQL (vérifier que le sélecteur d'emoji de WebKitGTK ne s'ouvre pas à la place, question ouverte 1 de la spec) ; une requête `SELECT pg_sleep(60)` / `SELECT SLEEP(60)` lancée dans un onglet SQL apparaît en tête ; filtres et tri ; « Kill Query » (l'onglet affiche l'annulation, reste utilisable) ; « Kill Connection » (l'onglet signale la connexion perdue et se reconnecte à la demande) ; connexion `prod` : bandeau du safe mode dans la confirmation ; SQLite et MongoDB : ni action de palette ni raccourci ; un compte sans droits : note et erreurs par ligne. `process-list-01-followups.md` : ce qui reste (étapes 2 et 3 de la spec, réponses aux questions ouvertes).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust && bash scripts/check-no-secrets.sh` → Expected: PASS ; la PR liste la vérification manuelle « pour un humain ».
- [ ] **Step 5: Commit** — `✨ feat(processes): turn the process list on for PostgreSQL, MySQL and MariaDB`
