# TableMax — User management étape 1 « Lecture » — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Lire les comptes, rôles et privilèges d'un serveur PostgreSQL, MySQL ou MariaDB dans un dialogue « Users and Privileges » ouvert par la palette : liste des comptes, attributs, privilèges par portée, rôles et membres — sans aucune écriture, et sans qu'un mot de passe ou une empreinte ne quitte le serveur.

**Architecture:** Backend : `driver/accounts/` (types communs dans `mod.rs`, une implémentation par famille dans `postgres.rs` et `mysql.rs`, des fonctions sur `&dyn Session` qui ne lancent que des lectures de catalogues) ; le `SessionManager` les exécute sur la connexion de navigation (`on_browse`), comme les métadonnées. Frontend : `features/users/` (dialogue modal à deux volets monté par `WorkspaceView`, ouvert par une action de palette via le store `chrome`) ; la capacité `users` l'allume (dernière tâche).

**Tech Stack:** rien de nouveau : `tokio-postgres`, `mysql_async`, `Statement` / `SqlParam` de `driver/query.rs`, React 19, Zustand, `DataGrid` (Glide), Vitest.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-server-admin-design.md`, partie B (§B.2 objectifs, §B.3 non- et anti-objectifs, §B.4 décisions U1 à U9) et §3 (décisions communes C1 à C5) · epic #14.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, tokens de couleur, focus ring, I/O asynchrones, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`, capabilities Tauri inchangées).
- **Lecture seule** : chaque instruction de `driver/accounts/` est une constante listée dans un tableau `ALL_SQL` de son fichier, et un test vérifie que `safety::classify(dialect, sql)` les classe toutes `Read`. Aucune commande d'écriture n'existe ; l'interface n'a aucun champ éditable hors recherche et filtres.
- **Aucun secret** : jamais `pg_authid`, `rolpassword`, `pg_shadow`, `pg_user`, `passwd` (PostgreSQL) ; jamais `authentication_string`, la colonne `Password`, `Priv` entier de `mysql.global_priv` (seulement `JSON_VALUE(Priv, '$.<clé>')`), `SHOW GRANTS`, `SHOW CREATE USER`, ni `SELECT *` (MySQL / MariaDB). Un test par fichier vérifie ces mots dans `ALL_SQL` ; un test d'intégration par moteur relit l'empreinte du compte de test en superutilisateur et vérifie qu'elle n'apparaît nulle part dans le JSON de la liste et du détail.
- **Paramètres liés** : un nom de compte, de rôle ou d'hôte n'entre jamais dans le texte SQL ; toujours un `SqlParam::Text` (`$n` / `?`). Exception documentée : le `GRANTEE` de `information_schema` (MySQL / MariaDB) se compare à un paramètre construit `'<nom>'@'<hôte>'`, sans concaténation dans le SQL.
- **Capacité éteinte jusqu'à la Task 7** : `Capabilities.users` existe dès la Task 1 mais vaut `false` partout ; la Task 7 l'allume pour PostgreSQL, MySQL et MariaDB. Le backend refuse d'après le dialecte (SQLite → `Invalid`, « SQLite has no users »), pas d'après le drapeau.
- **MariaDB** reconnu par `server_version()` qui contient `MariaDB` (sans casse), quel que soit le driver choisi.
- **Plafond** : `MAX_PRIVILEGE_ROWS = 5000` lignes de privilèges par détail, puis `truncated: true`.
- **Clés d'attributs** (stables, libellés par clé dans `strings.users.attribute`) — PostgreSQL : `superuser`, `inherit`, `createRole`, `createDb`, `canLogin`, `replication`, `bypassRls`, `connectionLimit`, `validUntil` ; MySQL / MariaDB : `authPlugin`, `locked`, `passwordExpired`, `passwordLastChanged`, `passwordLifetime`, `maxQueriesPerHour`, `maxUpdatesPerHour`, `maxConnectionsPerHour`, `maxUserConnections`, `ssl`, `defaultRole`, `maxStatementTime`. Valeur `None` = sans objet ou illimité ; booléens en `"true"` / `"false"`.
- **Comptes système** (`system: true`, masqués par défaut) : rôles `pg_*` ; `mysql.sys`, `mysql.session`, `mysql.infoschema`, `mariadb.sys`, et le rôle `PUBLIC` de MariaDB.
- Interface : dialogue `role="dialog"`, `aria-modal="true"`, `Escape` ferme, `useRestoreFocus` ; tableaux en `DataGrid` lecture seule.
- Tests d'intégration : boucle sur `common::pg_urls()` / `common::mysql_urls()` (MySQL 8.4 puis MariaDB 11.4), connexion superutilisateur de la pile ; comptes et rôles de test nommés `tmx_acc_<suffixe unique>` (suffixe de `common::unique_schema()`), mot de passe documenté `tablemax`, supprimés au début (reste d'un échec) et à la fin du test.

## Review Focus

1. **Rien de secret ne sort** : constantes SQL contrôlées et empreinte absente du JSON → tests `sql_never_reads_secrets` et `no_password_hash_in_output` (Tasks 2 et 3).
2. **Rien n'écrit** : `every_statement_is_a_read` (Tasks 2 et 3), `no_editable_controls` (Task 5).
3. **Compte MySQL / MariaDB restreint** (sans lecture de `mysql.user`) : son seul compte, une note, aucune erreur globale ; rôles ou routines illisibles signalés → test `restricted_account_sees_itself_only` (Task 3).
4. **Noms bizarres** (apostrophe, espace, unicode, hôte `%` et `localhost` pour le même nom) : tout passe par des paramètres, le bon compte est détaillé → tests `odd_role_names` (Task 2), `odd_names_and_hosts` (Task 3 ; vérifier sur les deux serveurs comment `GRANTEE` écrit une apostrophe).
5. **Gros catalogues** : plafond et note de troncature → test `privileges_are_capped` (Task 2) et `truncated_note` (Task 6).
6. **Rôles MySQL 8 contre MariaDB** (arêtes `role_edges` contre `roles_mapping` et `is_role`) → test `roles_on_mysql_and_mariadb` (Task 3).

## Ordre et parallélisme

| Vague | Tâches | Pourquoi |
|---|---|---|
| 1 | Task 1 | Le contrat : types, aiguillage par dialecte avec deux implémentations vides, wrappers IPC, capacité éteinte. |
| 2 | Task 2 ∥ Task 3 ∥ Task 5 | Aucun fichier commun : Task 2 = `driver/accounts/postgres.rs` + `tests/accounts_pg.rs` ; Task 3 = `driver/accounts/mysql.rs` + `tests/accounts_mysql.rs` ; Task 5 = `src/` seulement (IPC simulé). |
| 3 | Task 4 (après 2) ∥ Task 6 (après 5) | Task 4 = `manager.rs`, `commands.rs`, `lib.rs`, `tests/manager_users.rs` ; Task 6 = `src/features/users/`, `strings.ts`. |
| 4 | Task 7 | Allume la capacité quand 3, 4 et 6 sont mergées. |

Avec le plan « Process list étape 1 » (#15), qui peut avancer en même temps : modules distincts, mais mêmes fichiers d'enregistrement (`driver/mod.rs` `Capabilities`, `commands.rs`, `lib.rs`, `manager.rs`, `ipc.ts`, `types.ts`, `types.shape.test.ts`, `strings.ts`, `stores/chrome.ts`, `stores/workspaces.ts`, `WorkspaceView.tsx`, `palette/actions.ts`, `README.md`, `src-tauri/CLAUDE.md`) : uniquement des ajouts, conflits triviaux à résoudre par `git merge origin/main`.

---

### Task 1: Contrat des comptes (types, capacité éteinte, IPC)

**Taille :** S · **Dépend de :** —

**Files:**
- Create: `src-tauri/src/driver/accounts/mod.rs`, `src-tauri/src/driver/accounts/postgres.rs`, `src-tauri/src/driver/accounts/mysql.rs`
- Modify: `src-tauri/src/driver/mod.rs` (`pub mod accounts;`, champ `users` de `Capabilities`, `capabilities()`, test `capabilities_per_kind`), `src-tauri/CLAUDE.md` (ligne `driver/accounts/` dans la carte des modules), `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`, `src/stores/workspaces.ts` (`sqlCapabilities`, `documentCapabilities`), `src/stores/workspaces.test.ts`, et les objets `Capabilities` écrits en dur dans les tests TS que `tsc` signale
- Test: `src-tauri/src/driver/accounts/mod.rs` (tests), `src-tauri/src/driver/mod.rs` (tests), `src/lib/types.shape.test.ts`

**Interfaces:**
- Produces (Rust, `accounts/mod.rs`, tous `#[serde(rename_all = "camelCase")]`) :
  - `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)] pub struct AccountRef { pub name: String, pub host: Option<String> }` (`host` : MySQL / MariaDB ; `None` pour PostgreSQL et pour un rôle MariaDB).
  - `pub enum AccountKind { User, Role }` ; `pub enum Limitation { OwnAccountOnly, RolesHidden, RoutinesHidden }` ; `pub enum PrivilegeScope { Global, Database, Schema, Table, Column, Routine, Sequence }` ; `pub enum Via { Owner, Public }` (wire camelCase).
  - `pub struct AccountSummary { pub account: AccountRef, pub kind: AccountKind, pub system: bool, pub locked: bool }` ; `pub struct AccountList { pub accounts: Vec<AccountSummary>, pub limitations: Vec<Limitation> }`.
  - `pub struct AccountAttribute { pub key: String, pub value: Option<String> }` ; `pub struct RoleGrant { pub role: AccountRef, pub admin: bool }` ; `pub struct PrivilegeRow { pub scope: PrivilegeScope, pub object: Option<String> /* None pour Global ; "db", "schema", "schema.table", "db.table", "schema.func(args)" */, pub column: Option<String>, pub privilege: String, pub grantable: bool, pub via: Option<Via> }`.
  - `pub struct AccountDetail { pub account: AccountRef, pub kind: AccountKind, pub attributes: Vec<AccountAttribute>, pub member_of: Vec<RoleGrant>, pub members: Vec<RoleGrant>, pub privileges: Vec<PrivilegeRow>, pub truncated: bool, pub database: Option<String> /* PostgreSQL : base dont les objets sont lus */, pub limitations: Vec<Limitation> }`.
  - `pub const MAX_PRIVILEGE_ROWS: usize = 5000;` `pub const NO_USERS: &str = "SQLite has no users";`
  - `pub async fn list_accounts(s: &dyn Session) -> AppResult<AccountList>` et `pub async fn account_detail(s: &dyn Session, a: &AccountRef) -> AppResult<AccountDetail>` : aiguillage par `s.dialect()` vers `postgres::{list, detail}` ou `mysql::{list, detail}` ; SQLite → `Invalid` (`NO_USERS`). Les deux fichiers par moteur contiennent ces fonctions vides (`Invalid`, « not available yet ») et un `ALL_SQL: &[&str]` vide, remplis par les Tasks 2 et 3.
- Produces (Rust, `driver/mod.rs`) : `Capabilities.users: bool`, `false` partout (Task 7 l'allume).
- Produces (TS) : miroirs dans `types.ts` (`AccountRef`, `AccountKind = "user" | "role"`, `Limitation`, `PrivilegeScope`, `Via`, `AccountSummary`, `AccountList`, `AccountAttribute`, `RoleGrant`, `PrivilegeRow`, `AccountDetail`) ; `Capabilities.users: boolean` ; `ipc.ts` : `usersList(workspaceId: string): Promise<AccountList>`, `userDetail(workspaceId: string, account: AccountRef): Promise<AccountDetail>` (commandes `users_list`, `user_detail`, ajoutées par la Task 4) ; `users: false` dans `sqlCapabilities` et `documentCapabilities`.

- [ ] **Step 1: Tests qui échouent.** Rust : `account_types_wire_shape` (un `AccountList` et un `AccountDetail` complets sérialisés : clés camelCase, `kind: "role"`, `scope: "column"`, `via: "public"`, `limitations: ["ownAccountOnly"]` ; `AccountRef` désérialisé depuis `{"name":"a","host":null}`) ; `sqlite_has_no_users` (`list_accounts` sur une session SQLite → `Invalid`, `NO_USERS`) ; `capabilities_per_kind` attend `users: false` partout. TS (`types.shape.test.ts`) : les formes épinglées sur le JSON Rust.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib driver && pnpm test src/lib/types.shape.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Aucune requête ici.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS ; aucun changement visible.
- [ ] **Step 5: Commit** — `✨ feat(users): account wire types, IPC wrappers and the users capability (off)`

---

### Task 2: Comptes et privilèges PostgreSQL

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Modify: `src-tauri/src/driver/accounts/postgres.rs`
- Create: `src-tauri/tests/accounts_pg.rs`

**Interfaces:**
- Consumes : types et aiguillage de la Task 1 ; `Session::query(&Statement)`.
- Produces (`accounts/postgres.rs`) :
  - `pub async fn list(s) -> AppResult<AccountList>` : `pg_roles` (`kind` = `User` si `rolcanlogin`, sinon `Role` ; `system` = nom en `pg_` ; `locked` = `false`), triés par nom.
  - `pub async fn detail(s, a) -> AppResult<AccountDetail>` = `detail_capped(s, a, MAX_PRIVILEGE_ROWS)` ; rôle inconnu → `NotFound`. Attributs : les clés PostgreSQL des Global Constraints (`connectionLimit` `None` pour -1). `member_of` / `members` : `pg_auth_members` (`admin_option`). Privilèges (chaque source par `aclexplode(coalesce(<acl>, acldefault(<type>, <propriétaire>)))`, filtrée sur l'oid du rôle, `via: Owner` quand le bénéficiaire est le propriétaire) : bases (`pg_database`, toutes, plus les lignes `PUBLIC` avec `via: Public`), schémas de la base courante hors `pg_catalog`, `information_schema`, `pg_toast%`, `pg_temp_%` (plus les lignes `PUBLIC`), tables, vues, vues matérialisées, tables étrangères et partitionnées (`Table`) et séquences (`Sequence`) de `pg_class`, colonnes à ACL non vide de `pg_attribute` (`Column`), fonctions et procédures hors schémas système (`Routine`, sans les lignes `PUBLIC`). `database` = `current_database()`.
  - `pub(crate) async fn detail_capped(s, a, cap: usize)` (pour le test du plafond) ; `pub const ALL_SQL: &[&str]`.

- [ ] **Step 1: Tests unitaires qui échouent** : `every_statement_is_a_read` (chaque `ALL_SQL` classé `Read` par `safety::classify(Dialect::Postgres, …)`) ; `sql_never_reads_secrets` (aucun mot interdit des Global Constraints dans `ALL_SQL`, sans casse, mot entier).
- [ ] **Step 2: Tests d'intégration qui échouent** (`tests/accounts_pg.rs`, rôles créés par le test) : `lists_roles_with_kind_and_system_flag` (un rôle `LOGIN PASSWORD 'tablemax'` → `User`, un rôle `NOLOGIN` → `Role`, `pg_read_all_data` → `system`) ; `detail_attributes` (`CREATEDB`, `CONNECTION LIMIT 3`, `VALID UNTIL` → les clés et valeurs attendues) ; `memberships_both_ways` (`GRANT groupe TO login WITH ADMIN OPTION` : `member_of` du login et `members` du groupe, `admin: true`) ; `privileges_by_scope` (sur une table d'un schéma unique : `SELECT` table, `UPDATE (col)` colonne, `USAGE` schéma, `CONNECT` base, `USAGE` séquence, `EXECUTE` fonction → une ligne de chaque portée avec l'objet et la colonne attendus, `grantable` pour un `WITH GRANT OPTION`) ; `owner_and_public_rows_are_marked` (le propriétaire de la table a `via: owner` ; `CONNECT` de `PUBLIC` sur la base → `via: public` ; aucune ligne `PUBLIC` de portée `Routine`) ; `database_is_the_current_one` ; `odd_role_names` (`"we'ird role"`, `"rôle_é"` → listés et détaillés) ; `privileges_are_capped` (`detail_capped` avec `cap = 3` → 3 lignes et `truncated`) ; `unknown_role_is_not_found` ; `no_password_hash_in_output` (empreinte `rolpassword` relue dans `pg_authid` en superutilisateur, absente du JSON de `list` et `detail`, ni `SCRAM-SHA-256$`). Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test accounts_pg` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Le rôle est d'abord résolu par son nom (`$1`) en oid, comparé ensuite en paramètre (`$2::oid` depuis le texte).
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(users): PostgreSQL roles, attributes, memberships and privileges (read only)`

---

### Task 3: Comptes et privilèges MySQL / MariaDB

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Modify: `src-tauri/src/driver/accounts/mysql.rs`
- Create: `src-tauri/tests/accounts_mysql.rs`

**Interfaces:**
- Consumes : types et aiguillage de la Task 1 ; `Session::query(&Statement)`, `Session::server_version()`.
- Produces (`accounts/mysql.rs`) :
  - `pub fn is_mariadb(version: &str) -> bool` ; `fn split_current_user(s: &str) -> AccountRef` (coupe au dernier `@`).
  - `pub async fn list(s) -> AppResult<AccountList>` : `mysql.user` en colonnes nommées (`User`, `Host`, verrouillage ; MariaDB : `is_role`, et une clé absente de la vue lue par `JSON_VALUE(Priv, '$.<clé>')` sur `mysql.global_priv`) ; accès refusé → le seul compte de `CURRENT_USER()` et `limitations: [OwnAccountOnly]`. `kind` : MariaDB `is_role = 'Y'` ; MySQL : compte présent comme rôle accordé dans `mysql.role_edges` (illisible → `User` et `RolesHidden`). `system` : liste des Global Constraints. Triés par nom puis hôte.
  - `pub async fn detail(s, a) -> AppResult<AccountDetail>` = `detail_capped(s, a, MAX_PRIVILEGE_ROWS)` ; compte inconnu ou invisible → `NotFound`. Attributs : les clés MySQL / MariaDB des Global Constraints (celles qui n'existent pas sur le serveur sont absentes). Privilèges : `information_schema.USER_PRIVILEGES` (`Global`, sans la ligne `USAGE`), `SCHEMA_PRIVILEGES` (`Database`), `TABLE_PRIVILEGES` (`Table`), `COLUMN_PRIVILEGES` (`Column`), filtrés par `GRANTEE = ?` ; `mysql.procs_priv` (`Routine`, par `User = ? AND Host = ?` ; refusé → `RoutinesHidden`). Rôles : MySQL `mysql.role_edges` (`WITH_ADMIN_OPTION`), MariaDB `mysql.roles_mapping` (`Admin_option`) ; refusé → `information_schema.APPLICABLE_ROLES` pour le compte courant, sinon `RolesHidden`.
  - `pub(crate) async fn detail_capped(s, a, cap)` ; `pub const ALL_SQL: &[&str]`.

- [ ] **Step 1: Tests unitaires qui échouent** : `every_statement_is_a_read` (`safety::classify(Dialect::MySql, …)`) ; `sql_never_reads_secrets` (mots interdits des Global Constraints ; `Priv` seulement dans `JSON_VALUE(Priv,`) ; `is_mariadb_from_version` (`"11.4.4-MariaDB-ubu2404"`, `"8.4.3"`) ; `current_user_split` (`"a@b@%"` → nom `a@b`, hôte `%`).
- [ ] **Step 2: Tests d'intégration qui échouent** (`tests/accounts_mysql.rs`, chaque test sur MySQL 8.4 puis MariaDB 11.4, comptes créés par le test) : `lists_accounts_with_hosts` (`tmx_acc_x@'%'` et `tmx_acc_x@'localhost'` → deux entrées) ; `detail_attributes` (`ACCOUNT LOCK`, `PASSWORD EXPIRE`, `WITH MAX_QUERIES_PER_HOUR 10`, `REQUIRE SSL` → `locked`, `passwordExpired`, `maxQueriesPerHour`, `ssl` ; `locked: true` dans la liste) ; `privileges_by_scope` (`GRANT PROCESS ON *.*`, `SELECT ON db.*`, `INSERT ON db.t`, `UPDATE (c) ON db.t`, `EXECUTE ON PROCEDURE db.p` → une ligne de chaque portée, `grantable` pour `WITH GRANT OPTION`) ; `roles_on_mysql_and_mariadb` (`CREATE ROLE`, `GRANT rôle TO compte WITH ADMIN OPTION` → `kind: Role`, `member_of` / `members` avec `admin`) ; `restricted_account_sees_itself_only` (compte avec seulement `USAGE` : la liste = lui seul et `OwnAccountOnly` ; son détail se lit, avec `RoutinesHidden` si `procs_priv` est refusé ; le détail de `root` → `NotFound`) ; `odd_names_and_hosts` (nom avec apostrophe et espace, hôte `%` : listé, détaillé, ses privilèges retrouvés) ; `system_accounts_are_flagged` (`mysql.sys` sur MySQL, `mariadb.sys` sur MariaDB) ; `no_password_hash_in_output` (`authentication_string` relu en root, absent du JSON de `list` et `detail`). Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test accounts_mysql` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Une erreur d'accès (1142, 1143, 1044, 1227) sur une source facultative devient une `Limitation`, jamais une erreur globale ; les autres erreurs remontent.
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(users): MySQL and MariaDB accounts, roles and privileges (read only)`

---

### Task 4: Commandes sur la connexion de navigation

**Taille :** S · **Dépend de :** Task 2

**Files:**
- Modify: `src-tauri/src/manager.rs` (+ tests), `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs` (`generate_handler!`)
- Create: `src-tauri/tests/manager_users.rs`

**Interfaces:**
- Consumes : `accounts::{list_accounts, account_detail}` (Tasks 1 et 2) ; `on_browse` ; noms des commandes fixés par les wrappers de la Task 1.
- Produces : `SessionManager::users_list(&self, workspace_id: &str) -> AppResult<AccountList>` et `user_detail(&self, workspace_id: &str, account: &AccountRef) -> AppResult<AccountDetail>` par `on_browse` (lecture : un essai de plus sur une connexion reconstruite) ; commandes `users_list(workspace_id)` et `user_detail(workspace_id, account)`.

- [ ] **Step 1: Tests qui échouent.** Unitaire (`manager.rs`, fixture SQLite) : `users_on_sqlite_are_not_supported` (`Invalid`, `NO_USERS`). Intégration (`tests/manager_users.rs`, PostgreSQL) : `users_through_the_browse_connection` (la liste contient l'utilisateur de la connexion ; son détail se lit) ; `detail_follows_the_switched_database` (après `switch_database` vers une base créée par le test, `detail.database` est la nouvelle base). Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test manager_users` → Expected: FAIL.
- [ ] **Step 2: Vérifier l'échec des unitaires** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib manager` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(users): users_list and user_detail commands`

---

### Task 5: Dialogue « Users and Privileges » — liste des comptes et onglet General

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Create: `src/features/users/UsersDialog.tsx`, `src/features/users/useAccounts.ts`, `src/features/users/accountRows.ts` (+ `UsersDialog.test.tsx`, `useAccounts.test.ts`, `accountRows.test.ts`)
- Modify: `src/lib/strings.ts` (`strings.users`, dont `attribute` par clé, et `palette.action.users`), `src/features/palette/actions.ts` (+ `actions.test.ts`), `src/stores/chrome.ts` (`usersRequest`, `requestUsers`), `src/features/workspace/WorkspaceView.tsx` (+ `WorkspaceView.test.tsx`)

**Interfaces:**
- Consumes : `usersList`, `userDetail` (Task 1, simulés dans les tests) ; `capabilitiesOf`, `useOnRequest`.
- Produces :
  - `accountRows.ts` : `accountLabel(a: AccountRef): string` (`name@host` ou `name`) ; `filterAccounts(list, text, showSystem)` ; `attributeRows(attrs: AccountAttribute[]): { label: string; value: string }[]` (libellé de `strings.users.attribute[key]`, sinon la clé ; booléens en « Yes » / « No » ; `None` en « — »).
  - `useAccounts(workspaceId)` → `{ list, selected, select(a), detail, loading, error }` : liste au montage, premier compte visible sélectionné, détail chargé à chaque sélection (une réponse arrivée après une sélection plus récente est ignorée).
  - `UsersDialog({ workspace, onClose })` : volet gauche = recherche « Filter users », case « Show system accounts » (décochée), liste (`role="listbox"`, ↑ / ↓, Home / End) avec type (« User » / « Role ») et badge « Locked » ; volet droit = onglet General (attributs) ; notes de `limitations` ; pied « Read-only: editing users and privileges comes later. » ; `Escape` et « Close » ferment.
  - Action de palette `users.open` (« Users and Privileges », sans raccourci), visible quand le workspace actif est connecté et `capabilitiesOf(ws).users`, qui appelle `useChrome.getState().requestUsers()` ; `WorkspaceView` rend le dialogue sur cette requête.

- [ ] **Step 1: Tests qui échouent.** `accountRows.test.ts` : `filters_by_text_and_hides_system`, `attribute_rows_use_labels_and_fall_back_to_key`, `account_label_with_host`. `useAccounts.test.ts` : `selects_the_first_visible_account`, `ignores_a_stale_detail`. `UsersDialog.test.tsx` : `loads_and_shows_general`, `keyboard_moves_in_the_list`, `own_account_only_note`, `no_editable_controls` (seuls la recherche et la case existent comme contrôles de saisie), `error_is_announced`, `escape_closes`. `actions.test.ts` : `users_action_only_with_the_capability`. `WorkspaceView.test.tsx` : `palette_request_opens_users_dialog`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/users src/features/palette src/features/workspace` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS (dont `focusRing.test.ts`, `textColor.test.ts`).
- [ ] **Step 5: Commit** — `✨ feat(users): Users and Privileges dialog with the account list and General tab`

---

### Task 6: Onglets Privileges et Roles

**Taille :** M · **Dépend de :** Task 5

**Files:**
- Create: `src/features/users/PrivilegesPanel.tsx`, `src/features/users/RolesPanel.tsx` (+ `PrivilegesPanel.test.tsx`, `RolesPanel.test.tsx`)
- Modify: `src/features/users/UsersDialog.tsx` (+ test), `src/features/users/accountRows.ts` (+ test), `src/lib/strings.ts`

**Interfaces:**
- Consumes : `AccountDetail` (Task 1) ; `DataGrid` en lecture seule.
- Produces :
  - `accountRows.ts` : `filterPrivileges(rows, scope: PrivilegeScope | null, text)` ; `privilegesResultSet(rows): ResultSet` (colonnes `Scope`, `Object`, `Column`, `Privilege`, `Grantable`, `Via`, libellés de `strings.users`).
  - Onglets General | Privileges | Roles (`role="tablist"`, ← / →, choix gardé tant que le dialogue est ouvert).
  - `PrivilegesPanel` : liste des portées présentes (« All scopes » par défaut), filtre texte, grille, en-tête « Objects of database {db} » quand `detail.database` est donné, note « Only the first 5,000 privileges are shown. » si `truncated`.
  - `RolesPanel` : « Member of » (avec la marque « admin ») et « Members », chaque entrée est un bouton qui sélectionne ce compte (vide la recherche et coche « Show system accounts » s'il le faut) ; une ligne dit que les privilèges hérités ne sont pas dépliés.

- [ ] **Step 1: Tests qui échouent** : `privileges_grid_and_scope_filter`, `via_owner_and_public_are_labelled`, `database_named_on_postgres`, `truncated_note`, `roles_lists_and_navigation`, `tabs_keyboard`, `accountRows` `privileges_result_set_columns`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/users` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(users): Privileges and Roles tabs`

---

### Task 7: Activation, documentation, vérification manuelle

**Taille :** S · **Dépend de :** Task 3, Task 4, Task 6

**Files:**
- Modify: `src-tauri/src/driver/mod.rs` (`users: true` pour PostgreSQL, MySQL, MariaDB ; test), `src/stores/workspaces.ts` (`sqlCapabilities` : `users: dialect !== "sqlite"`) (+ `workspaces.test.ts`), `src/lib/types.shape.test.ts` (valeur de l'exemple), `README.md` (section « Users and privileges » : ouverture, ce qui est montré par moteur, lecture seule, droits utiles — `SELECT` sur `mysql.*` pour voir les autres comptes —, aucun mot de passe ni empreinte lu), `src/CLAUDE.md` (dossier `users` dans la liste des features)
- Create: `docs/notes/user-management-01-manual-check.md`, `docs/notes/user-management-01-followups.md`

**Interfaces:**
- Consumes : tout ce qui précède.
- Produces : le dialogue visible pour l'utilisateur sur PostgreSQL, MySQL et MariaDB.

- [ ] **Step 1: Tests qui échouent** : `capabilities_per_kind` (Rust) attend `users` vrai pour PostgreSQL, MySQL, MariaDB et faux pour SQLite et MongoDB ; `workspaces.test.ts` « capability mirrors » idem.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib driver && pnpm test src/stores` → Expected: FAIL.
- [ ] **Step 3: Implémenter**, puis écrire `user-management-01-manual-check.md` (pour un humain) : PostgreSQL (rôles de connexion et groupes, rôles `pg_*` masqués puis montrés, privilèges d'une table avec propriétaire et `PUBLIC`, changement de base puis détail) ; MySQL et MariaDB (même nom sur deux hôtes, compte verrouillé, rôle, privilège de colonne et de routine, compte restreint avec sa note) ; recherche et clavier ; SQLite et MongoDB : pas d'action de palette ; aucune valeur ressemblant à une empreinte (`*…`, `$A$…`, `SCRAM-SHA-256$…`) visible nulle part. `user-management-01-followups.md` : étapes 2 à 4 de la spec, réponses aux questions ouvertes.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust && bash scripts/check-no-secrets.sh` → Expected: PASS ; la PR liste la vérification manuelle « pour un humain ».
- [ ] **Step 5: Commit** — `✨ feat(users): turn Users and Privileges on for PostgreSQL, MySQL and MariaDB`
