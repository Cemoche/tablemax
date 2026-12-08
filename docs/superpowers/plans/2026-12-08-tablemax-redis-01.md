# TableMax — Redis étape 1 « Clés et console » — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Connecter un serveur Redis (direct, SSH, TLS / `rediss://`, ACL), parcourir ses bases `db0`…`dbN` et ses clés en arbre d'espaces de noms par `SCAN` (jamais `KEYS`), lire chaque clé (type, TTL, taille, valeur chaîne / hash / liste / set / sorted set / stream), supprimer une clé après confirmation, et taper des commandes dans une console sous le safe mode — sans gel ni secret exposé.

**Architecture:** Backend : troisième famille de la couche de capacités, `KeyValueSession: SessionBase` (`driver/keyvalue.rs`), `AnySession::KeyValue`, `Capabilities.key_value`. Le driver `driver/redis/` s'appuie sur `redis` (redis-rs) 1.8 sans aucune fonction TLS : TableMax ouvre lui-même le flux (TCP compté ou tunnel SSH), pose TLS par `tokio-rustls` avec `tls::rustls_client_config`, et le donne à `MultiplexedConnection::new_with_config`. La navigation partage une connexion, chaque appel étant un pipeline qui commence par `SELECT n` ; la console a une session dédiée (les sessions dédiées du manager deviennent toutes familles). Frontend : base = schéma `dbN`, clé = onglet `table` (`ObjectRef { schema: "db3", name: <clé échappée> }`) rendu par `KeyTab` ; segment Items = `KeySidebar` ; onglet `query` d'un workspace `keyValue` = `RedisConsoleTab`.

**Tech Stack:** Rust `redis` 1.8 (`default-features = false`, `tokio-comp`), `tokio-rustls` 0.26 (`ring`), `base64` 0.22 ; React 19, Zustand, `DataGrid` (Glide) en lecture seule, CodeMirror 6 ; image Docker `redis:7-alpine` pour les tests.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-redis-design.md` (§4 objectifs, §5 non- et anti-objectifs, §6 décisions R1 à R23) · modèle : `docs/superpowers/plans/2026-10-19-tablemax-mongodb-01-read.md` · epic #6.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, couleurs par les jetons, focus ring, `tip()` et `softDisabled()`, I/O asynchrones et annulables, secrets seulement dans le trousseau, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`, capabilities Tauri `core:default` inchangées).
- **Drapeau expérimental `redis` jusqu'à la Task 12** : Redis n'existe pour l'utilisateur que si `TABLEMAX_EXPERIMENTAL` contient `redis`. Sans lui, le formulaire ne propose pas Redis et le backend refuse d'enregistrer ou d'ouvrir une connexion Redis (`Invalid`, « Redis support is experimental… »). `scripts/test-dbs.sh env` exporte `TABLEMAX_EXPERIMENTAL=mongodb,redis` (chaque epic retire son seul nom en sortant).
- **Dépendances** : `redis = { version = "1.8", default-features = false, features = ["tokio-comp"] }`, `tokio-rustls = { version = "0.26", default-features = false, features = ["ring", "tls12", "logging"] }`, `base64 = "0.22"`. Après chaque ajout : `grep -c aws-lc src-tauri/Cargo.lock` → `0` et `cargo tree --manifest-path src-tauri/Cargo.toml | grep -c -E "openssl|aws-lc"` → `0`. Pas de `ConnectionManager`, pas de fonction TLS de redis-rs.
- **Flux** : une seule fonction, `driver::redis::stream::open(p)`, ouvre le flux : direct = `relay::connect_server` (+ `traffic::Counted` quand `p.counted_route()` existe) ; SSH = `TcpStream` vers `p.dial`. **Si #151 est mergé quand la tâche démarre**, elle prend `p.route()` / `Route::connect()` à la place (aucun écouteur local). TLS par `tokio_rustls::TlsConnector` avec `tls::rustls_client_config(&p.ssl)` et le nom `p.host`.
- **Protocole et poignée de main** : RESP2 ; `RedisConnectionInfo` avec la base, l'utilisateur (vide = aucun), le mot de passe, et le nom de bibliothèque `TableMax` (`CLIENT SETINFO`, ignoré par les serveurs < 7.2). Le délai de réponse par défaut de redis-rs (500 ms) est désactivé ; la navigation borne chaque appel à **60 s** elle-même, la console ne borne rien. Ouverture : 10 s pour le flux (`relay::CONNECT_TIMEOUT`), 10 s pour TLS + poignée de main.
- **Navigation** : une `MultiplexedConnection` par workspace ; chaque appel est un pipeline `SELECT <db>` + ses commandes. La tâche qui pilote la connexion est gardée (`JoinHandle`) : l'annuler ferme la connexion (`canceller`), sa fin rend `is_lost()` vrai.
- **Jamais `KEYS`** depuis le code de TableMax. Balayage : `SCAN <cursor> MATCH <motif> COUNT 1000 [TYPE <t>]` en boucle jusqu'à **1 000 clés**, curseur `0` ou **250 ms**, puis `TYPE` + `PTTL` en pipeline ; curseur en chaîne sur le fil. Interface : doublons retirés, au plus **100 000** clés tenues.
- **Noms** : schéma = `db<N>` (`^db(0|[1-9][0-9]*)$`, `u32`), autre forme → `Invalid` ; clé sur le fil = forme échappée réversible (`\\` pour `\`, `\xHH` pour un octet de contrôle ou non UTF-8, le reste tel quel) ; valeur de chaîne en base64 ; cellule d'une valeur : UTF-8 → texte (troncature `TEXT_PREVIEW_CHARS`), objet ou tableau JSON → JSON, sinon octets.
- **Recherche de clés** : texte sans `*`, `?`, `[` → « contient » insensible à la casse (`*[uU][sS][eE][rR]*`, lettres ASCII, `\` échappé) ; sinon motif glob tel quel. Même règle pour la recherche des champs de hash et des membres de set.
- **TLS** : `ssl_modes_for(Redis)` = `Disable`, `Require`, `VerifyCa`, `VerifyFull` (pas de `Prefer`) ; défaut `VerifyFull` pour un hôte distant en direct, `Disable` en local ou derrière SSH ; `rediss://` ↔ TLS (`VerifyFull` sans `sslmode`), `redis://` ↔ `Disable`, `#insecure` → `Require`.
- **Topologies** : `HELLO` sans argument (sinon `INFO server`) donne version, `mode`, `role` ; `mode` `cluster` ou `sentinel` → `Connection` avec un message ; une réplique est acceptée.
- **Console** : syntaxe `redis-cli`, une commande par ligne ; lignes vides et `#…` ignorées ; erreurs et refus au format `Invalid` `"<index>: <détail>"` (`index` = position dans la liste envoyée, comme les indices de `ConfirmationRequired`) ; arrêt à la première erreur ; classes `Read`, `Write`, `Admin`, `Refused` (spec R11, commande inconnue → `Write`). Garde, dans cet ordre et avant tout envoi : une `Refused` → refus ; une `Admin` sur une connexion `prod` (tag d'ouverture ou enregistré) dont le mode effectif n'est pas `Off` → refus ; sans `confirmed` → `ConfirmationRequired` avec les `Admin` (toujours) et ce que `needs_confirmation(workspace_safe_mode, …)` demande (`Admin` compté `Write`).
- **Suppression d'une clé** : `UNLINK` (repli `DEL` si la commande est inconnue), confirmée par l'interface **toujours** ; backend : sans `confirmed`, `needs_confirmation(mode, &[Write])` → `ConfirmationRequired` `"0"` ; jamais rejouée après une perte de connexion.
- **Historique** : commandes de la console et suppressions (`UNLINK "<clé>"`, citée comme `redis-cli`) dans `query_history`, sauf ce que `command::has_credentials` ou `history::has_credentials` signalent ; jamais les lectures du navigateur.
- **Interface** : `Capabilities.keyValue` décide (jamais `dialect === null`) ; `canOpenQueryTab(caps) = caps.sqlEditor || caps.keyValue` partout où l'on ouvre un onglet de requête ; toute entrée réservée au SQL se conditionne par `sqlEditor`, jamais par `!documents`.
- **Pile de test** : service `redis7` (`redis:7-alpine`), ports hôte `${TABLEMAX_TEST_REDIS_PORT:-63791}` (clair, 6379) et `${TABLEMAX_TEST_REDIS_TLS_PORT:-63792}` (TLS, 6380) ; `default` / `tablemax`, ACL `reader` / `tablemax` (`~* &* +@read +@connection -@dangerous`) ; variables `TABLEMAX_TEST_REDIS_URLS`, `TABLEMAX_TEST_REDIS_READER_URL`, `TABLEMAX_TEST_REDIS_TLS_URL`. Chaque test crée ses clés sous `tmx:<uuid>:` et les supprime ; les gros volumes (200 000 clés) et les `FLUSHDB` vont dans des bases à eux (9 et plus), vidées par le test.

## Review Focus

1. **Jamais `KEYS`, balayages bornés sur une grosse base** : le navigateur n'envoie que `SCAN`, chaque appel rend la main vite même sur un motif rare, l'arbre reste fluide à 100 000 clés → tests `scan_never_sends_keys`, `scan_loop_stops_on_want_budget_or_end`, `scan_respects_want_and_budget` (Task 4), `virtualized_100k_keys` (Task 8).
2. **Octets exacts** : une clé ou une valeur binaire (`\x00`, `\xff`, `\`) s'ouvre, s'affiche et se supprime sans perte → tests `escape_round_trips_any_bytes` (Task 1), `binary_keys_round_trip` (Task 4), `binary_string_is_exact` (Task 5).
3. **Safe mode de la console et de la suppression** : `FLUSHDB` confirmé même safe mode désactivé, refusé sur `prod` même confirmé, `AUTH` / `MONITOR` jamais envoyés, la suppression d'une clé `prod` exige la confirmation → tests `verdict_rules` (Task 6), `flushdb_needs_confirmation_even_when_off`, `admin_refused_on_prod_with_safe_mode`, `refused_commands_never_sent` (Task 7), `delete_on_prod_needs_confirmation` (Task 4).
4. **Secrets** : mot de passe absent des messages, de l'historique, des URLs → tests `wrong_password_is_auth_error` (Task 3), `history_skips_credentials` (Task 7), `password_never_in_output` (Task 2).
5. **Bases isolées** : un `SELECT` de la console ne déplace pas la navigation, deux balayages simultanés sur deux bases ne se mélangent pas → tests `select_switches_the_console_db_only` (Task 7), `pipelines_select_their_db` (Task 4).
6. **Rien ne gèle, tout s'annule** : `BLPOP … 0` annulé rend la main en moins d'une seconde et la console repart ; une réponse d'un million d'éléments est coupée ; une chaîne de 20 Mio arrive par morceaux bornés → tests `cancel_returns_and_marks_lost` (Task 3), `cancel_blocking_command_then_next_run_works`, `huge_reply_is_capped` (Task 7), `string_capped_then_whole` (Task 5).

## Ordre et parallélisme

| Vague | Tâches | Pourquoi |
|---|---|---|
| 1 | Task 1 | Le contrat (trait, types Rust et TS, wrappers IPC, réglages, drapeau, codec des clés) dont tout dépend. |
| 2 | Task 2 ∥ Task 3 ∥ Task 6 ∥ Task 8 ∥ Task 9 ∥ Task 11 | Backend : Task 3 (driver, pile de test) et Task 6 (console, pur Rust) n'ont en commun que les lignes `pub mod` de `driver/redis/mod.rs`. Frontend : Tasks 2, 8, 9, 11 testent avec l'IPC simulé ; en commun : `src/lib/strings.ts` (clés différentes) et, pour 9 et 11, le `TabContent` de `WorkspaceView.tsx` (deux branches distinctes). Conflits d'ajout, résolus par `git merge origin/main`. |
| 3 | Task 4 ∥ Task 5 (après 3) ∥ Task 7 (après 3 et 6) ∥ Task 10 (après 8 et 9) | Tasks 4, 5, 7 ajoutent chacune leurs méthodes au même `impl KeyValueSession` (une ligne de délégation par méthode, code dans `keys.rs`, `values.rs`, `reply.rs`) et leurs commandes à `commands.rs` / `lib.rs` / `manager.rs` : ajouts seulement. |
| 4 | Task 12 | Démo, documentation, sortie du drapeau quand tout est mergé. |

Avec les autres plans : les plans process list (#15), utilisateurs (#14), édition de structure (#16) ajoutent eux aussi des champs à `Capabilities` (`processes`, `users`, `structure_editing`) : chacun vaut `false` pour Redis (bras `DriverKind::Redis` de `capabilities()`, `keyValueCapabilities`), conflits d'ajout. Les tâches MongoDB #70 et #71 touchent `ConnectionForm.tsx` et `WorkspaceView.tsx` : aucune dépendance, conflits d'ajout. L'issue #151 change `ConnectParams.dial` en `tunnel` : voir « Flux » ci-dessus.

---

### Task 1: Contrat de la famille clé-valeur (types, réglages, drapeau, IPC, codec des clés)

**Taille :** M · **Dépend de :** —

**Files:**
- Create: `src-tauri/src/driver/keyvalue.rs`, `src-tauri/src/driver/redis/mod.rs`, `src-tauri/src/driver/redis/key.rs`
- Modify: `src-tauri/src/driver/mod.rs` (`pub mod keyvalue; pub mod redis;`, `DriverKind::Redis`, `dialect()`, `AnySession::KeyValue`, `key_value()`, `Capabilities.key_value`, `capabilities()`, `connect()`), `src-tauri/src/driver/tls.rs` (`ssl_modes_for`, `default_ssl_mode_for`), `src-tauri/src/store.rs` (`RedisSettings`, `ConnectionConfig.redis`), `src-tauri/src/flags.rs` (drapeau `redis`, `AppFlags.redis`), `src-tauri/src/manager.rs` (`check_redis_config_with`, appelée là où l'est `check_mongo_config`), `scripts/test-dbs.sh` (`TABLEMAX_EXPERIMENTAL=mongodb,redis`), `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`, `src/stores/workspaces.ts` (+ `workspaces.test.ts`), `src/stores/session.ts` (+ `session.test.ts`), `src/lib/connectionUrl.ts` et `src/features/connections/connectionDraft.ts` (entrées `redis` des tables par driver que `tsc` exige : port 6379, schéma d'URL), `src/lib/strings.ts` (libellé du driver « Redis »), et les objets `Capabilities` écrits en dur dans les tests TS que `tsc` signale
- Test: `src-tauri/src/driver/keyvalue.rs`, `src-tauri/src/driver/redis/key.rs`, `src-tauri/src/driver/mod.rs`, `src-tauri/src/store.rs`, `src-tauri/src/flags.rs`, `src-tauri/src/manager.rs` (tests), `src/lib/types.shape.test.ts`, `src/stores/workspaces.test.ts`, `src/stores/session.test.ts`

**Interfaces:**
- Produces (Rust, `driver/keyvalue.rs`, tous `#[serde(rename_all = "camelCase")]`) :
  - `pub struct DbKeyspace { pub schema: String, pub keys: u64, pub expires: u64 }` ;
  - `pub struct KeyScan { pub cursor: String /* "0" au départ */, pub search: String /* texte tapé, "" = tout */, pub kind: Option<String> /* type Redis */ }` (désérialisé) ;
  - `pub struct KeyEntry { pub key: String /* échappée */, pub kind: String, pub ttl_ms: Option<i64> /* None = pas d'expiration */ }` ; `pub struct KeyScanPage { pub keys: Vec<KeyEntry>, pub cursor: String /* "0" = fini */ }` ;
  - `pub struct KeyInfo { pub key: String, pub kind: String, pub ttl_ms: Option<i64>, pub length: Option<u64>, pub encoding: Option<String>, pub memory_bytes: Option<u64> }` ;
  - `pub struct ValueRequest { pub from: String /* "" = début ; curseur (hash, set), rang (list, zset), dernier id (stream) */, pub count: u32, pub search: String }` (désérialisé) ; `pub struct ValuePage { pub result: ResultSet, pub next: Option<String> /* None = fini */, pub total: Option<u64> }` ;
  - `pub struct StringValue { pub len: u64, pub base64: String, pub truncated: bool }` ;
  - `#[serde(tag = "t", content = "v")] pub enum RespReply { Nil, Int(i64), BigInt(String), Simple(String), Bulk { text: String, len: u64, binary: bool, truncated: bool }, Error(String), Array { items: Vec<RespReply>, len: u64, truncated: bool } }` ;
  - `pub enum CommandClass { Read, Write, Admin, Refused }` (fil `"read"` …) ; `pub struct CommandCheck { pub class: CommandClass, pub reason: Option<String> }` ;
  - `#[serde(tag = "event", content = "data", rename_all = "camelCase", rename_all_fields = "camelCase")] pub enum ConsoleEvent { CommandStarted { index: usize }, CommandFinished { index: usize, reply: RespReply, elapsed_ms: u64, db: u32 }, CommandFailed { index: usize, error: AppError }, BatchFinished { cancelled: bool } }` ;
  - `#[async_trait] pub trait KeyValueSession: SessionBase` avec, chacune avec un corps par défaut `Err(Invalid « not available yet »)` (les Tasks 4, 5, 7 les remplacent, la Task 12 retire les corps par défaut) : `keyspace(&self) -> AppResult<Vec<DbKeyspace>>`, `scan_keys(&self, db: u32, scan: &KeyScan) -> AppResult<KeyScanPage>`, `key_info(&self, db: u32, key: &[u8]) -> AppResult<KeyInfo>` (`NotFound` si absente), `value_page(&self, db: u32, key: &[u8], req: &ValueRequest) -> AppResult<ValuePage>`, `string_value(&self, db: u32, key: &[u8], max_bytes: u64) -> AppResult<StringValue>`, `delete_key(&self, db: u32, key: &[u8]) -> AppResult<bool>`, `run(&self, args: &[Vec<u8>]) -> AppResult<RespReply>`, `fn current_db(&self) -> u32`.
- Produces (Rust, `driver/redis/key.rs`) : `pub fn escape(bytes: &[u8]) -> String`, `pub fn unescape(s: &str) -> AppResult<Vec<u8>>` (séquence inconnue → `Invalid`), `pub fn schema_db(schema: &str) -> AppResult<u32>`, `pub fn schema_name(db: u32) -> String`.
- Produces (Rust, ailleurs) :
  - `DriverKind::Redis` (fil `"redis"`), `dialect()` → `None` ; `AnySession::KeyValue(Arc<dyn KeyValueSession>)`, `fn key_value(&self) -> AppResult<&Arc<dyn KeyValueSession>>` (mauvaise famille → `Invalid`, « not supported by this connection ») ; `base()` couvre la nouvelle variante ;
  - `Capabilities.key_value: bool` (fil `keyValue`) ; `capabilities(Redis)` : `key_value` et `throughput` vrais, tout le reste faux ; les autres drivers `key_value: false` ;
  - `connect()` : `Redis` → `flags::ensure_redis_enabled(flags::experimental("redis"))?` puis `Invalid` « the Redis driver is not built yet » (la Task 3 branche le driver) ;
  - `ssl_modes_for(Redis)` = `[Disable, Require, VerifyCa, VerifyFull]` ; `pub fn default_ssl_mode_for(kind, host, over_ssh) -> SslMode` (Redis : `Disable` en local / SSH, `VerifyFull` sinon ; autres drivers : `default_ssl_mode`) ;
  - `store.rs` : `#[serde(rename_all = "camelCase", default)] pub struct RedisSettings { pub separator: String }` (défaut `":"`) ; `ConnectionConfig` gagne `#[serde(default)] pub redis: Option<RedisSettings>` ;
  - `flags.rs` : `pub fn ensure_redis_enabled(enabled: bool) -> AppResult<()>` ; `AppFlags { mongodb, redis }` ;
  - `manager.rs` : `fn check_redis_config_with(cfg, enabled) -> AppResult<()>` (drapeau ; mode TLS dans `ssl_modes_for` ; `database` vide ou entier `u32` ; séparateur sans `\`, 8 caractères au plus), appelée à l'enregistrement, au test et à l'ouverture comme `check_mongo_config`.
- Produces (TS) : `DriverKind` + `"redis"` ; `Capabilities.keyValue` ; `RedisSettings`, `ConnectionConfig.redis?: RedisSettings | null` ; `AppFlags.redis` ; les types du fil ci-dessus (`DbKeyspace`, `KeyScan`, `KeyEntry`, `KeyScanPage`, `KeyInfo`, `ValueRequest`, `ValuePage`, `StringValue`, `RespReply`, `CommandClass`, `CommandCheck`, `ConsoleEvent`) ; `ipc.ts` : `keyspaceList(workspaceId)`, `keysScan(workspaceId, schema, scan)`, `keyInfo(workspaceId, object)`, `keyValuePage(workspaceId, object, request)`, `keyStringValue(workspaceId, object, full)`, `keyDelete(workspaceId, object, confirmed)`, `consoleCheck(workspaceId, lines)`, `consoleRun(sessionId, lines, confirmed, onEvent)` (commandes `keyspace_list`, `keys_scan`, `key_info`, `key_value_page`, `key_string_value`, `key_delete`, `console_check`, `console_run`, livrées par les Tasks 4, 5 et 7) ; `workspaces.ts` : `keyValueCapabilities`, `Workspace.kind?: DriverKind` (posé à l'ouverture et à la restauration), `capabilitiesOf` → `keyValueCapabilities` pour `kind === "redis"` avant la première connexion, `export function canOpenQueryTab(c: Capabilities): boolean` ; `session.ts` : `dialectOf("redis")` → `null`, le `kind` restauré depuis la connexion.

- [ ] **Step 1: Tests qui échouent.** Rust : `escape_round_trips_any_bytes` (10 000 suites d'octets aléatoires, `rand`) ; `escape_examples` (`a:b` inchangé, `é` inchangé, `\` → `\\`, octet `0x00` → `\x00`, `\n` → `\x0a`, `0xff` → `\xff`) ; `unescape_rejects_bad_sequences` (`\q`, `\x4`, `\` final) ; `schema_names` (`db0`, `db15`, `db123` acceptés ; `db`, `db01`, `3`, `DB3`, `db-1`, `db4294967296` → `Invalid`) ; `key_value_wire_shapes` (une valeur de chaque type sérialisée : clés camelCase, `RespReply` imbriqué, `ConsoleEvent::CommandFinished`, `KeyScan` et `ValueRequest` désérialisés) ; `capabilities_per_kind` complété (Redis : `key_value` et `throughput` seuls vrais ; ailleurs `key_value` faux ; clé `"keyValue"` dans le JSON) ; `any_session_family_errors` complété (`sql()` et `documents()` sur `KeyValue` → `Invalid`, `key_value()` sur `Sql` → `Invalid`) ; `old_config_has_no_redis_settings` ; `redis_flag_parsing_and_refusal` ; `redis_config_checks` (flag éteint, `Prefer`, `database` `"x"`, séparateur `"\\"` → `Invalid` ; config valide → `Ok`) ; `ssl_modes_and_defaults_for_redis`. TS : `types.shape.test.ts` épingle chaque forme sur le JSON Rust ; `capabilities_of_uses_kind_before_connect` ; `can_open_query_tab` ; `restored_redis_workspace_has_key_value_capabilities`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm test src/lib src/stores` → Expected: FAIL sur les nouveaux tests.
- [ ] **Step 3: Implémenter.** Aucune connexion ni commande Tauri ici : types, trait, réglages, drapeau, codec, wrappers IPC.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS ; aucun changement visible sans le drapeau.
- [ ] **Step 5: Commit** — `✨ feat(redis): key-value session family, Redis settings, experimental flag and wire types`

---

### Task 2: Formulaire de connexion Redis et URLs `redis://` / `rediss://`

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Create: `src/lib/redisUrl.ts` (+ `redisUrl.test.ts`), `src/features/connections/RedisSection.tsx` (+ `RedisSection.test.tsx`)
- Modify: `src/lib/connectionUrl.ts` (+ test : délègue `redis:` / `rediss:`, refuse `unix:`), `src/lib/ssl.ts` (+ test : `sslModesFor("redis")`, `defaultSslModeFor`), `src/features/connections/ConnectionForm.tsx` (+ test), `src/features/connections/connectionDraft.ts` (+ test), `src/features/connections/DriverTile.tsx` (+ test), `src/features/connections/UrlImportDialog.tsx` (+ test), `src/App.tsx` (lecture d'`appFlags` si personne ne la lit encore), `src/lib/strings.ts`

**Interfaces:**
- Consumes : `ConnectionConfig.redis`, `RedisSettings`, `AppFlags.redis`, `ipc.appFlags()` (Task 1).
- Produces :
  - `redisUrl.ts` : `parseRedisUrl(url: string): { patch: Partial<ConnectionConfig>; password: string | null; warnings: string[] }` (`redis[s]://[user[:password]@]host[:port][/db]` ; port 6379 ; utilisateur `default` → vide ; `/db` entier sinon erreur ; `rediss` → `verifyFull`, `#insecure` → `require`, `?sslmode=` gagne, `rediss` avec `sslmode=disable` → erreur ; `ssh=` comme `connectionUrl.ts` ; autres paramètres → avertissement) ; `toRedisUrl(cfg): string` (jamais de mot de passe ; schéma selon TLS ; `sslmode` seulement s'il diffère du défaut du schéma ; `/db` si la base n'est pas 0 ; `ssh=`).
  - `ssl.ts` : `sslModesFor("redis")` = `disable`, `require`, `verifyCa`, `verifyFull` ; `defaultSslModeFor(kind, host, overSsh)` (miroir de `tls::default_ssl_mode_for`).
  - Formulaire, pour `kind === "redis"` (tuile proposée seulement si `appFlags.redis`) : hôte, port (6379), utilisateur (indication « default »), mot de passe (aucun par défaut, trousseau, demander), base (entier ≥ 0, défaut 0), séparateur de clés (défaut `:`, vide autorisé, `\` refusé), TLS (4 modes, fichiers CA / certificat / clé), SSH ; changer d'hôte ou de SSH recalcule le TLS par défaut tant que l'utilisateur n'y a pas touché ; « Copy URL » utilise `toRedisUrl`. Tuile Redis : lettres et couleur par les jetons, aucun logo.

- [ ] **Step 1: Tests qui échouent** : `redisUrl.test.ts` : `parses_redis_and_rediss`, `default_user_becomes_empty`, `db_path_must_be_an_index`, `tls_from_scheme_fragment_and_sslmode`, `conflicting_tls_is_refused`, `unknown_params_warned`, `password_never_in_output` (`toRedisUrl` après un `parseRedisUrl` avec mot de passe ne contient ni le mot de passe ni `:@`), `round_trip` ; `connectionUrl.test.ts` : `unix_scheme_refused`, `redis_delegated_both_ways` ; `ssl.test.ts` : `redis_modes_have_no_prefer`, `redis_default_by_host_and_ssh` ; `ConnectionForm.test.tsx` : `redis_hidden_without_flag`, `redis_defaults` (port 6379, base 0, séparateur `:`, mot de passe « aucun », TLS selon l'hôte), `database_index_validated`, `separator_rejects_backslash`, `pasted_url_fills_fields_and_password`, `copy_url_has_no_password`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/lib src/features/connections` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. Vérification manuelle pour un humain (`TABLEMAX_EXPERIMENTAL=redis pnpm dev`) : créer « Redis local » vers `127.0.0.1:63791` (mot de passe `tablemax`), « Test » réussit une fois la Task 3 mergée ; coller `rediss://default:x@h.example:6380/2` remplit les champs et propose le mot de passe ; notes et capture dans la PR.
- [ ] **Step 5: Commit** — `✨ feat(redis): connection form and redis:// / rediss:// URLs`

---

### Task 3: Driver Redis — connexion, TLS, SSH, bases (pile de test incluse)

**Taille :** L (la pile de test n'a de sens qu'avec la connexion qu'elle teste) · **Dépend de :** Task 1

**Files:**
- Create: `src-tauri/src/driver/redis/stream.rs`, `src-tauri/src/driver/redis/server.rs`, `src-tauri/tests/redis_driver.rs`, `tests/docker/redis.conf`
- Modify: `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock` (`redis`, `tokio-rustls`), `src-tauri/src/driver/redis/mod.rs`, `src-tauri/src/driver/mod.rs` (`connect()` → `redis::connect_redis`), `src-tauri/src/driver/mongo/mod.rs` et `src-tauri/src/error.rs` (`withhold_if_password` déplacée dans `error.rs`, partagée), `src-tauri/src/manager.rs` (`on_key_value`, `opened_database` pour Redis), `docker-compose.test.yml` (service `redis7`), `scripts/test-dbs.sh` (ports, URLs, `env`), `scripts/test-secrets.sh` (SAN `redis7` ; certificat serveur ré-émis s'il ne l'a pas, comme pour `mongo7`), `src-tauri/tests/common/mod.rs` (`redis_urls()`, `redis_reader_url()`, `redis_tls_url()`, `redis_params(url)`), `.github/workflows/ci.yml` (ports `TABLEMAX_TEST_REDIS_PORT`, `TABLEMAX_TEST_REDIS_TLS_PORT`), `README.md` (« Two worktrees side by side » : les deux ports), `src-tauri/CLAUDE.md` (carte des modules : `driver/keyvalue.rs`, `driver/redis/` ; variables de test)

**Interfaces:**
- Consumes : `ConnectParams`, `KeyValueSession`, `AnySession::KeyValue`, `key::{schema_name, schema_db, unescape}`, `flags` (Task 1) ; `tls::rustls_client_config`, `relay::connect_server`, `traffic::Counted`.
- Produces :
  - `stream.rs` : `pub trait RedisIo: AsyncRead + AsyncWrite + Send + Unpin {}` (impl générique) ; `pub async fn open(p: &ConnectParams) -> AppResult<Box<dyn RedisIo>>` (voir « Flux » des Global Constraints ; TLS borné à 10 s ; erreurs : client TLS vers un port en clair → `Connection` « the server did not answer TLS: is TLS enabled on it? », fermeture pendant la poignée de main d'un client en clair → `Connection` « the server closed the connection: does it require TLS? »).
  - `server.rs` : `pub struct ServerInfo { pub version: String /* "Redis 7.4.1" */, pub mode: String, pub role: String }` ; `pub fn parse_hello(v: &redis::Value) -> Option<ServerInfo>`, `pub fn parse_info_server(text: &str) -> Option<ServerInfo>`, `pub fn parse_info_keyspace(text: &str) -> Vec<(u32, u64, u64)>`, `pub fn check_mode(info: &ServerInfo) -> AppResult<()>` (`cluster`, `sentinel` → `Connection` avec message), `pub fn database_count(config_get: Option<u32>, keyspace: &[(u32, u64, u64)]) -> u32`.
  - `mod.rs` : `pub async fn connect_redis(p: &ConnectParams) -> AppResult<AnySession>` (flux, `MultiplexedConnection::new_with_config` avec `RedisConnectionInfo` — base de `p.database` (vide = 0), utilisateur, mot de passe, nom `TableMax` — et délai de réponse désactivé ; tâche pilote lancée et gardée ; `HELLO` puis repli `INFO server` ; `check_mode` ; nombre de bases par `CONFIG GET databases` / `INFO keyspace` / 16) ; `RedisSession` : `SessionBase` — `server_version`, `list_schemas` (`db0`…), `list_objects` (vide : les clés passent par `scan_keys`), `count_rows` (éléments de la clé : `TYPE` puis `STRLEN` / `HLEN` / `LLEN` / `SCARD` / `ZCARD` / `XLEN`, `Exact` ; `NotFound` si absente), `catalog` (vide), `list_databases` (= `list_schemas`), `canceller` (arrête la tâche pilote : l'appel en cours rend `Cancelled`), `close`, `is_lost` (fermée ou tâche pilote finie) ; `impl KeyValueSession for RedisSession {}` (corps par défaut) ; une méthode interne `pipeline(db, cmds)` (`SELECT db` en tête, borne 60 s, course avec l'annulation) que les Tasks 4 et 5 utilisent. Erreurs : `WRONGPASS`, `NOAUTH`, « without any password configured » → `Auth` (message clair, passé par `withhold_if_password`) ; base hors limites → `Invalid` ; réseau pendant la session → `ConnectionLost`.
  - `manager.rs` : `pub async fn on_key_value<T, F, Fut>(&self, workspace_id: &str, read: F) -> AppResult<T>` (comme `on_browse`, sur `key_value()`) ; `opened_database` renvoie `db<N>` pour Redis (`WorkspaceInfo.database`).
  - Pile de test : service `redis7` (`redis:7-alpine`, `tests/docker/redis.conf` : `requirepass tablemax`, `user reader on >tablemax ~* &* +@read +@connection -@dangerous`, `port 6379`, `tls-port 6380`, `tls-cert-file` / `tls-key-file` / `tls-ca-cert-file` depuis `/tls`, `tls-auth-clients optional`), healthcheck `REDISCLI_AUTH=tablemax redis-cli -h redis7 ping` ; joignable par le sshd sous `redis7:6379` / `redis7:6380`.

- [ ] **Step 1: Pile de test.** Service, configuration, ports, SAN ; la clé TLS lisible par l'utilisateur `redis` du conteneur (copie par un petit script d'entrée comme `tests/docker/pg-ssl.sh` si besoin). Run: `bash scripts/test-dbs.sh up && bash scripts/test-dbs.sh env | grep REDIS` → Expected: services sains, trois variables `TABLEMAX_TEST_REDIS_*`.
- [ ] **Step 2: Tests qui échouent.** Unitaires (`server.rs`, `stream.rs`, `error.rs`) : `hello_and_info_parsing` (Redis 7, Valkey 8, Redis 5 sans `HELLO`) ; `cluster_and_sentinel_are_refused` ; `keyspace_and_database_count` ; `a_message_containing_the_password_is_withheld_whole` (déplacé de Mongo, toujours vert). Intégration (`tests/redis_driver.rs`, chaque test boucle sur les URLs) : `connects_and_reports_version` (« Redis 7 ») ; `lists_databases_as_schemas` (`db0`…`db15`) ; `count_rows_per_type` ; `wrong_password_is_auth_error` (`Auth`, message sans le mot de passe) ; `no_password_when_required_is_auth_error` ; `acl_reader_connects_and_degrades` (`reader` : version par `HELLO`, 16 bases sans `CONFIG`, aucune erreur) ; `tls_verify_full_with_ca_file` ; `tls_verify_full_without_ca_fails` ; `tls_require_accepts_unknown_ca` ; `tls_verify_ca_ignores_the_name` (`127.0.0.1`, absent du SAN : `VerifyCa` passe, `VerifyFull` échoue) ; `tls_client_to_plain_port_is_explained` ; `plain_client_to_tls_port_is_explained` ; `through_ssh_tunnel` (en clair, puis TLS `VerifyFull` sur le nom `redis7`) ; `lib_name_is_tablemax` (`CLIENT LIST` contient `lib-name=TableMax`) ; `cancel_returns_and_marks_lost` (une connexion `default` ouverte par le test envoie `CLIENT PAUSE 3000 ALL` ; un `count_rows` de la session est annulé : `Cancelled` en moins de 500 ms, `is_lost()` vrai ; une nouvelle session marche après la pause ; la pause reste courte, les autres tests du fichier tolèrent ce délai) ; `server_mode_check_runs_at_connect` (unitaire sur la fonction appelée par `connect_redis`). Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test redis_driver` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Dépendances des Global Constraints, puis les vérifications `aws-lc` / `openssl`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS, suites des autres moteurs vertes ; `grep -c aws-lc src-tauri/Cargo.lock` → `0`.
- [ ] **Step 5: Commit** — `✨ feat(redis): driver connection over our own stream (TLS, SSH, ACL) and logical databases`

---

### Task 4: Clés — bases, balayage `SCAN`, infos d'une clé, suppression (backend)

**Taille :** M · **Dépend de :** Task 3

**Files:**
- Create: `src-tauri/src/driver/redis/keys.rs`, `src-tauri/tests/redis_keys.rs`
- Modify: `src-tauri/src/driver/redis/mod.rs` (délégations `keyspace`, `scan_keys`, `key_info`, `delete_key`), `src-tauri/src/driver/redis/key.rs` (`match_pattern`, `quote_arg`), `src-tauri/src/manager.rs` (+ tests), `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs` (`generate_handler!`)

**Interfaces:**
- Consumes : `pipeline` et `RedisSession` (Task 3) ; `key::{escape, unescape, schema_db, schema_name}`, types du fil (Task 1) ; `workspace_safe_mode`, `safety::needs_confirmation`, `flush_history` du manager.
- Produces :
  - `key.rs` : `pub fn match_pattern(search: &str) -> Option<Vec<u8>>` (`None` pour `""` ; règle « contient » / glob des Global Constraints) ; `pub fn quote_arg(bytes: &[u8]) -> String` (forme `redis-cli` : nu si sûr, sinon `"…"` avec `\"`, `\\`, `\n`, `\r`, `\t`, `\xHH`).
  - `keys.rs` : `keyspace` (`INFO keyspace`, sinon `SELECT n` + `DBSIZE` pour chaque base dans un pipeline ; une entrée par base, même vide) ; `async fn scan_loop<F, Fut>(start: &str, step: F) -> AppResult<(Vec<Vec<u8>>, String)>` où `step(cursor)` fait un `SCAN` (boucle et bornes des Global Constraints, testable sans serveur) ; `scan_keys` (`scan_loop` puis `TYPE` / `PTTL` ; `TYPE` envoyé à `SCAN` si le serveur est ≥ 6, filtré après coup sinon ; clé disparue entre `SCAN` et `TYPE` (`none`) retirée ; `PTTL` `-1` → `None`) ; `key_info` (`TYPE`, `PTTL`, longueur selon le type, `OBJECT ENCODING`, `MEMORY USAGE` — une commande refusée par les droits → champ `None`, sans échec) ; `delete_key` (`UNLINK`, repli `DEL` sur « unknown command » ; `Ok(false)` si la clé n'existait pas).
  - Manager : `keyspace_list(ws)`, `keys_scan(ws, schema, scan)`, `key_info(ws, object)` (lectures par `on_key_value`, schéma et clé décodés) ; `key_delete(ws, object, confirmed) -> AppResult<bool>` (garde des Global Constraints avant tout envoi, connexion de navigation sans rejeu, une entrée d'historique `UNLINK <quote_arg(clé)>` avec l'erreur éventuelle).
  - Commandes `keyspace_list(workspace_id)`, `keys_scan(workspace_id, schema, scan)`, `key_info(workspace_id, object)`, `key_delete(workspace_id, object, confirmed)`.

- [ ] **Step 1: Tests qui échouent.** Unitaires : `contains_pattern_is_case_insensitive_and_escaped` (`user` → `*[uU][sS][eE][rR]*`, `a\b` échappé, `a*b` et `x?` et `[ab]` gardés en glob, `""` → `None`) ; `quote_arg_cases` (`abc`, `a b`, `"`, `\`, `\x00`, `é`, `""` vide) ; `scan_loop_stops_on_want_budget_or_end` (temps de tokio en pause : un `step` qui rend 0 clé et dure 50 ms s'arrête après 250 ms avec son curseur ; un `step` qui rend 600 clés s'arrête au deuxième appel ; curseur `"0"` → fin) ; `key_delete_on_sqlite_is_not_supported` (manager, session SQLite → `Invalid`). Intégration (`tests/redis_keys.rs`) : `keyspace_counts_per_database` ; `scan_pages_cover_every_key_once_after_dedup` (200 000 clés dans la base 9, union des pages jusqu'au curseur `"0"` = toutes les clés) ; `scan_respects_want_and_budget` (une page ≤ 1 000 + 1 000 clés ; un motif qui ne correspond à rien sur 200 000 clés rend la main en moins de 1 s, finie ou avec un curseur à reprendre) ; `scan_never_sends_keys` (`INFO commandstats` : `cmdstat_keys` inchangé après un balayage complet) ; `pattern_and_type_filters` ; `contains_search_ignores_case` ; `binary_keys_round_trip` (clé `b"\x00\xff:a\\b"` : trouvée par `scan_keys`, ouverte par `key_info` sous sa forme échappée, supprimée par `key_delete`) ; `type_and_ttl_in_pages` ; `key_info_fields` (longueur par type, encodage, mémoire) ; `missing_key_is_not_found` ; `pipelines_select_their_db` (deux balayages simultanés sur les bases 1 et 2 ne rendent que leurs clés) ; `reader_can_scan_but_not_delete` (`reader` : `key_delete` → `Query` « NOPERM… », la clé reste) ; `delete_on_prod_needs_confirmation` (connexion enregistrée `prod` puis `open_workspace` : sans confirmation → `ConfirmationRequired` `"0"` et la clé existe ; confirmée → supprimée, l'historique contient `UNLINK "…"`). Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test redis_keys` → Expected: FAIL.
- [ ] **Step 2: Vérifier l'échec des unitaires** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib redis` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(redis): keyspace, SCAN-only key pages, key info and key delete under safe mode`

---

### Task 5: Valeurs — lecteurs par type (backend)

**Taille :** M · **Dépend de :** Task 3

**Files:**
- Create: `src-tauri/src/driver/redis/values.rs`, `src-tauri/tests/redis_values.rs`
- Modify: `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock` (`base64`), `src-tauri/src/driver/redis/mod.rs` (délégations `value_page`, `string_value`), `src-tauri/src/manager.rs`, `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`

**Interfaces:**
- Consumes : `pipeline`, `on_key_value` (Task 3) ; `key::{unescape, escape}` (Task 1) ; `key::match_pattern` (Task 4 — si la Task 4 n'est pas mergée, la Task 5 l'ajoute à `key.rs` avec son test, la seconde à merger garde une seule copie) ; `value::{text_value, json_value, bytes_value, float_value, MAX_EDIT_BYTES}`.
- Produces :
  - `values.rs` : `pub fn value_cell(bytes: &[u8]) -> CellValue` (UTF-8 → texte ; objet ou tableau JSON → JSON ; sinon octets) ; `value_page` par type — hash : `HSCAN from MATCH COUNT`, colonnes `field`, `value` ; list : `LRANGE from from+count-1`, colonnes `index`, `value` ; set : `SSCAN`, colonne `member` ; zset : `ZRANGE from from+count-1 WITHSCORES`, colonnes `member`, `score` (nombre → `Float`, `inf` / `-inf` → texte) ; stream : `XRANGE (<from> + COUNT` (`-` au début), colonnes `id`, `fields` (objet JSON des champs, octets non UTF-8 sous forme échappée) ; `total` par `HLEN` / `LLEN` / `SCARD` / `ZCARD` / `XLEN` ; chaîne ou type sans lecteur → `Invalid` « no viewer for type <t> » ; clé absente → `NotFound` ; type changé entre deux pages (`WRONGTYPE`) → `Query` « the key changed type; refresh it » ; `string_value` (`STRLEN` puis `GETRANGE 0 max-1`, base64, `truncated`).
  - Manager et commandes : `key_value_page(workspace_id, object, request)`, `key_string_value(workspace_id, object, full)` (`full` → `MAX_EDIT_BYTES`, sinon 1 Mio).

- [ ] **Step 1: Tests qui échouent.** Unitaires : `value_cells_text_json_bytes` (texte, `{"a":1}` → JSON, `42` reste texte, `\xff` → octets, texte > `TEXT_PREVIEW_CHARS` → texte long). Intégration (`tests/redis_values.rs`, utilisateur `reader` pour les lectures) : `hash_pages_with_cursor_and_search` ; `list_pages_by_offset` ; `set_pages_and_search` ; `zset_pages_by_rank_with_scores` (dont `+inf`) ; `stream_pages_after_last_id` (trois pages de 2 entrées, sans doublon ni trou) ; `string_capped_then_whole` (chaîne de 2 Mio : 1 Mio `truncated` ; `full` → entière ; 20 Mio `full` → 16 Mio `truncated`) ; `binary_string_is_exact` (base64 décodé = octets d'origine) ; `totals_per_type` ; `missing_key_and_viewerless_types` (`NotFound` ; chaîne en `value_page` → `Invalid`) ; `key_changed_type_is_reported`. Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test redis_values` → Expected: FAIL.
- [ ] **Step 2: Vérifier l'échec des unitaires** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib redis` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS ; `grep -c aws-lc src-tauri/Cargo.lock` → `0`.
- [ ] **Step 5: Commit** — `✨ feat(redis): paged value readers for hash, list, set, zset, stream and strings`

---

### Task 6: Console — analyse des lignes, classes de commandes, règles du safe mode (pur Rust)

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Create: `src-tauri/src/driver/redis/command.rs`
- Modify: `src-tauri/src/driver/redis/mod.rs` (`pub mod command;`), `src-tauri/src/safety.rs` (`RedisVerdict`, `redis_verdict`)
- Test: `src-tauri/src/driver/redis/command.rs`, `src-tauri/src/safety.rs` (tests)

**Interfaces:**
- Consumes : `CommandClass` (Task 1), `SafeMode`, `needs_confirmation`, `StatementClass`.
- Produces :
  - `command.rs` : `pub fn parse_line(line: &str) -> Result<Option<Vec<Vec<u8>>>, String>` (`None` pour une ligne vide ou `#…` ; mots séparés par des blancs ; `"…"` avec `\"`, `\\`, `\n`, `\r`, `\t`, `\b`, `\a`, `\xHH` ; `'…'` avec `\'` seulement ; guillemet non fermé ou suivi d'un caractère non blanc → erreur, comme `redis-cli`) ; `pub fn parse_lines(lines: &[String]) -> AppResult<Vec<Option<Vec<Vec<u8>>>>>` (`Invalid` `"<index>: <détail>"`) ; `pub fn classify(args: &[Vec<u8>]) -> CommandClass` (table statique de la spec R11, noms sans casse, sous-commandes, options `STORE` / `STOREDIST`, inconnu → `Write`) ; `pub fn refusal_reason(args: &[Vec<u8>]) -> Option<&'static str>` (texte affiché pour une `Refused`) ; `pub fn has_credentials(args: &[Vec<u8>]) -> bool` (spec R12) ; `pub fn checks(lines: &[String]) -> AppResult<Vec<CommandCheck>>`.
  - `safety.rs` : `#[derive(Debug, PartialEq)] pub enum RedisVerdict { Run, Confirm(Vec<usize>), Refuse { index: usize, reason: String } }` ; `pub fn redis_verdict(mode: SafeMode, prod: bool, classes: &[CommandClass], reasons: &[Option<String>], confirmed: bool) -> RedisVerdict` (règles et ordre des Global Constraints).

- [ ] **Step 1: Tests qui échouent** : `tokenizer_follows_redis_cli` (espaces multiples, `"a b"`, `"\x41\n"`, `'it\'s'`, argument vide `""`, `"a"b` → erreur, guillemet ouvert → erreur) ; `comments_and_blank_lines_skipped` ; `errors_carry_the_index` ; `classification_table` (une assertion par exemple de la spec R11 : `GET` Read, `SET` Write, `FLUSHDB` Admin, `KEYS` Admin, `EVAL` Write, `EVAL_RO` Read, `SELECT` Read, `hello` Read, `get` en minuscules) ; `subcommands_split_admin_and_read` (`CONFIG GET` Admin, `CLIENT LIST` Read, `CLIENT KILL` Admin, `ACL WHOAMI` Read, `ACL LIST` Admin, `SCRIPT EXISTS` Read, `SCRIPT FLUSH` Admin, `MEMORY USAGE` Read, `MEMORY PURGE` Admin, `CLUSTER INFO` Read, `CLUSTER RESET` Admin) ; `store_options_make_writes` (`SORT k` Read, `SORT k STORE d` Write, `GEORADIUS … STOREDIST d` Write) ; `unknown_is_write` ; `refused_commands` (`AUTH p`, `AUTH u p`, `HELLO 3`, `HELLO 3 AUTH u p`, `RESET`, `QUIT`, `SUBSCRIBE c`, `PSUBSCRIBE *`, `MONITOR`, `CLIENT REPLY OFF` refusées avec une raison ; `HELLO` nu → Read) ; `credentials_detected` (`AUTH`, `HELLO 3 AUTH`, `ACL SETUSER u >p`, `CONFIG SET requirepass x`, `CONFIG SET masterauth x`, `MIGRATE h 6379 k 0 5000 AUTH p`, `… AUTH2 u p` ; `GET password` → faux) ; `quote_arg_round_trips_through_parse_line` (si la Task 4 est mergée ; sinon ajouté par la seconde) ; `verdict_rules` (refus quel que soit `confirmed` ; `Admin` + `prod` + `ConfirmWrites` → refus ; `Admin` + `prod` + `Off` → `Confirm([i])` puis `Run` confirmé ; `Admin` en local `Off` → `Confirm` ; `Write` + `ConfirmWrites` → `Confirm` ; `Read` + `ConfirmAll` → `Confirm` ; `Read` + `ConfirmWrites` → `Run` ; plusieurs indices dans l'ordre).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib command safety` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Aucune dépendance au crate `redis` ici (la tâche peut avancer en parallèle de la Task 3).
- [ ] **Step 4: Vérifier** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(redis): console line parsing, command classes and safe mode verdict`

---

### Task 7: Console — sessions dédiées toutes familles, exécution, annulation, historique (backend)

**Taille :** M · **Dépend de :** Task 3, Task 6

**Files:**
- Create: `src-tauri/src/driver/redis/reply.rs`, `src-tauri/tests/redis_console.rs`
- Modify: `src-tauri/src/driver/redis/mod.rs` (`run`, `current_db`), `src-tauri/src/manager.rs` (+ tests), `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`

**Interfaces:**
- Consumes : `command::{parse_lines, classify, refusal_reason, has_credentials, checks}`, `safety::redis_verdict` (Task 6) ; `RedisSession`, tâche pilote, `canceller` (Task 3) ; `BatchCtl`, `EndBatch`, `request_cancel`, `workspace_safe_mode`, `flush_history` du manager.
- Produces :
  - `reply.rs` : `pub fn to_wire(v: redis::Value) -> RespReply` (au plus `MAX_RESULT_ROWS` nœuds au total, chaînes coupées à `TEXT_PREVIEW_CHARS` caractères, octets non UTF-8 sous forme échappée avec `binary: true`, entier hors de ±(2^53 − 1) → `BigInt`, `Okay` → `Simple("OK")`, erreur dans un tableau (`EXEC`) → `Error`).
  - `RedisSession::run` : la commande telle quelle (pas de `SELECT` ajouté, pas de borne de temps), course avec l'annulation ; `current_db` suit un `SELECT n` réussi hors `MULTI` (base de départ : celle de l'ouverture).
  - Manager : `SqlSession.session` devient une `AnySession` (`execute_batch` passe par `sql()?`, les autres chemins inchangés) ; `open_sql_session` ouvre aussi une session clé-valeur ; `open_sql_session_on(ws, Some("db3"))` accepté pour une connexion clé-valeur (base de départ) ; `console_check(ws, lines) -> AppResult<Vec<CommandCheck>>` (sans serveur) ; `console_run(session_id, lines, confirmed, sink: impl Fn(ConsoleEvent))` : analyse (`Invalid`), classes, verdict (`prod` = tag d'ouverture ou tag enregistré, mode = `workspace_safe_mode`) — refus → `Invalid` `"<index>: <raison>"`, confirmation → `ConfirmationRequired` — puis exclusivité `BatchCtl` (« a query is already running »), exécution ligne à ligne avec événements, arrêt à la première erreur ou à l'annulation, historique (sauf secrets), `BatchFinished`. `execute_batch` sur une session clé-valeur et `console_run` sur une session SQL → `Invalid`.
  - Commandes `console_check(workspace_id, lines: Vec<String>)`, `console_run(session_id, lines: Vec<String>, confirmed, on_event: Channel<ConsoleEvent>)` ; `sql_session_open` / `sql_session_close` / `sql_cancel` servent la console sans changement de nom.

- [ ] **Step 1: Tests qui échouent.** Unitaires : `reply_to_wire_caps_and_escapes` (tableau de 20 000 éléments → 10 000 et `truncated`, `len` exact ; tableaux imbriqués comptés ensemble ; octets `\xff` → échappés ; `i64::MAX` → `BigInt`) ; `key_value_sessions_in_the_session_map` (manager : `execute_batch` sur une session clé-valeur simulée → `Invalid`). Intégration (`tests/redis_console.rs`, connexions enregistrées puis `open_workspace`, comme `tests/manager_processes.rs`) : `runs_lines_and_reports_replies` (`SET`, `GET`, `HGETALL`, `DEL`) ; `parse_error_runs_nothing` (index 1 mal formé → `Invalid` `"1: …"`, le `SET` de l'index 0 n'a pas eu lieu) ; `stops_at_first_error` (`WRONGTYPE` à l'index 1, l'index 2 ne tourne pas) ; `select_switches_the_console_db_only` (`SELECT 5` → `db: 5` dans l'événement ; `keys_scan` du navigateur sur `db0` inchangé) ; `flushdb_needs_confirmation_even_when_off` (connexion `local`, safe mode `Off`, base 10 : sans confirmation → `ConfirmationRequired` `"0"`, la clé témoin existe ; confirmé → base vidée) ; `admin_refused_on_prod_with_safe_mode` (`prod`, `ConfirmWrites`, base 11 : `FLUSHDB` → `Invalid` même avec `confirmed`, la clé témoin existe) ; `writes_confirmed_on_prod` ; `refused_commands_never_sent` (`AUTH x`, `MONITOR`, `SUBSCRIBE c` → `Invalid` ; `cmdstat_auth`, `cmdstat_monitor`, `cmdstat_subscribe` d'`INFO commandstats` inchangés entre avant et après l'appel) ; `cancel_blocking_command_then_next_run_works` (`BLPOP tmx:<uuid>:none 0` ; `cancel` → `BatchFinished { cancelled: true }` en moins de 1 s ; une session rouverte exécute `PING`) ; `history_skips_credentials` (`ACL SETUSER tmx_<n> on >pw` puis `ACL DELUSER tmx_<n>`, confirmés : l'historique contient le `DELUSER`, aucune ligne avec `>pw`) ; `huge_reply_is_capped` (`LRANGE` d'une liste de 50 000 éléments → 10 000, `truncated`, `len` 50 000) ; `console_sessions_close_with_the_workspace`. Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test redis_console` → Expected: FAIL.
- [ ] **Step 2: Vérifier l'échec des unitaires** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib manager redis` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Comme `execute_batch` : la garde passe avant toute exclusivité et tout envoi.
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS, tests SQL des sessions dédiées inchangés et verts.
- [ ] **Step 5: Commit** — `✨ feat(redis): console runs on a dedicated session with safe mode, cancel and history`

---

### Task 8: Barre latérale — bases et arbre des clés (frontend)

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Create: `src/features/keys/KeySidebar.tsx`, `src/features/keys/keyTree.ts`, `src/features/keys/useKeyScan.ts`, `src/stores/keyBrowser.ts` (+ `KeySidebar.test.tsx`, `keyTree.test.ts`, `useKeyScan.test.ts`, `keyBrowser.test.ts`)
- Modify: `src/features/sidebar/Sidebar.tsx` (+ test : segment Items → `KeySidebar` quand `keyValue` ; segment Queries masqué pour `keyValue`), `src/stores/workspaces.ts` (+ test : schéma par défaut d'un workspace `keyValue` = `info.database`, sinon `db0`), `src/lib/strings.ts`

**Interfaces:**
- Consumes : `keyspaceList`, `keysScan` (Task 1, simulés) ; `openTableTab`, `setSchema`, `Workspace.kind`, la connexion du workspace (séparateur) ; les techniques de l'arbre virtualisé d'`ObjectSidebar` (lignes de hauteur fixe, fenêtre visible, `aria-level` / `aria-setsize` / `aria-posinset`), `ContextMenu`, `SidebarSearch` et l'action `sidebar.search`.
- Produces :
  - `keyTree.ts` : `interface KeyNode { name: string; path: string; key: KeyEntry | null; children: KeyNode[]; count: number }` ; `buildKeyTree(keys: KeyEntry[], separator: string): KeyNode` (dossiers d'abord puis clés, ordre alphabétique ; une clé qui est aussi un préfixe donne un dossier et une clé ; segment vide → nom « (empty) » des chaînes ; séparateur vide → liste plate) ; `flattenTree(root: KeyNode, expanded: Set<string>): TreeRow[]`.
  - `stores/keyBrowser.ts` : par workspace et schéma, les clés chargées (`Map` clé → `KeyEntry`), le curseur, `done`, la recherche et le type ; `removeKey(wsId, schema, key)`.
  - `useKeyScan(workspaceId, schema)` → `{ keys, loaded, total, loading, done, error, loadMore, loadAll, refresh, stop, search, setSearch, kind, setKind }` (premier lot à l'ouverture ; `loadAll` enchaîne jusqu'à la fin ou 100 000 clés ; une nouvelle recherche, un autre type ou une autre base repart de zéro et ignore les réponses en retard ; `stop` n'enchaîne plus).
  - `KeySidebar({ workspace })` : sélecteur de base (`db3 · 1,234 keys`, `setSchema`) ; recherche (`sidebar.search`) et filtre de type (All, string, hash, list, set, zset, stream) ; arbre ; pied « n of m keys loaded » avec « Load more », « Load all », « Stop », « Refresh » ; message au plafond ; clic → `openTableTab(ws, { schema, name: key }, { preview: true })`, double clic / `Entrée` → onglet épinglé ; menu « Copy Key Name », « Open in New Tab ».

- [ ] **Step 1: Tests qui échouent** : `keyTree.test.ts` : `groups_by_separator_folders_first`, `key_that_is_also_a_prefix`, `empty_segment_named`, `flat_without_separator`, `counts_loaded_keys`, `flatten_respects_expanded` ; `useKeyScan.test.ts` : `loads_first_page_then_more`, `dedupes_scan_duplicates`, `load_all_stops_at_cap`, `new_search_ignores_late_pages`, `stop_stops` ; `keyBrowser.test.ts` : `remove_key_updates_counts` ; `KeySidebar.test.tsx` : `shows_databases_with_counts_and_switches`, `search_and_type_are_sent`, `click_previews_double_click_pins`, `virtualized_100k_keys` (100 000 clés simulées → quelques dizaines de lignes dans le DOM), `copy_key_name`, `keyboard_navigation` ; `Sidebar.test.tsx` : `key_value_items_and_no_queries_segment` ; `workspaces.test.ts` : `default_schema_is_the_connection_db` ; palette : `ctrl_k_lists_redis_databases` (sélecteur de schéma avec `db0`…).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/keys src/features/sidebar src/stores` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS (`focusRing.test.ts`, `textColor.test.ts` compris).
- [ ] **Step 5: Commit** — `✨ feat(redis): database picker and namespace tree of keys loaded with SCAN`

---

### Task 9: Onglet de clé — en-tête, chaîne, suppression (frontend)

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Create: `src/features/keys/KeyTab.tsx`, `src/features/keys/KeyHeader.tsx`, `src/features/keys/StringViewer.tsx`, `src/features/keys/stringFormat.ts`, `src/features/keys/KeyDeleteDialog.tsx` (+ `KeyTab.test.tsx`, `KeyHeader.test.tsx`, `StringViewer.test.tsx`, `stringFormat.test.ts`, `KeyDeleteDialog.test.tsx`)
- Modify: `src/features/workspace/WorkspaceView.tsx` (+ test : `TabContent` rend `KeyTab` pour un onglet `table` d'un workspace `keyValue`, avant tout `sqlDialect`), `src/lib/strings.ts`

**Interfaces:**
- Consumes : `keyInfo`, `keyStringValue`, `keyDelete` (Task 1, simulés) ; `tab.reload` ; `useLiveEnv` (tag et mode effectif, comme `QueryTab`) ; `prettyJson` de `features/grid` ; `tip`, `softDisabled`, `useRestoreFocus`.
- Produces :
  - `stringFormat.ts` : `decodeBase64(s): Uint8Array`, `detectFormat(bytes): "json" | "text" | "hex"`, `asText(bytes): string` (UTF-8 strict, sinon forme échappée `\xHH`), `asJson(text): string | null` (indenté), `hexDump(bytes): string[]` (décalage, 16 octets, ASCII) ; `quoteArg(key: string): string` (forme `redis-cli` de la clé échappée ; mêmes cas que `quote_arg` de la Task 4).
  - `KeyHeader` : nom (copier), type, TTL (compte à rebours à la seconde, « No expiry », rechargement des infos à 0), taille (octets ou éléments), encodage, mémoire (masquée si `null`), « Refresh », « Delete… ».
  - `StringViewer` : vues Text / JSON / Hex (choix automatique, modifiable), CodeMirror en lecture seule pour Text et JSON (sans nouvelle dépendance ; coloration JSON si `@codemirror/lang-json` est déjà installé), mention « first 1 MiB of N » et « Load whole value » (`keyStringValue(…, true)`), au-delà de 16 Mio une note.
  - `KeyTab({ workspaceId, tabId, object })` : `keyInfo` au montage et sur `tab.reload` ; `NotFound` → « Key not found » + « Refresh » ; `string` → `StringViewer` ; autre type → « No viewer for this type yet » (la Task 10 branche les collections).
  - `KeyDeleteDialog({ workspace, object, onDone, onCancel })` : `UNLINK <quoteArg(clé)>` en `<pre>`, bandeau du safe mode quand le mode effectif n'est pas `off`, « Cancel » focalisé, bouton destructeur `bg-danger-strong text-danger-contrast` → `keyDelete(ws, object, true)` → ferme l'onglet de la clé ; erreur en `role="alert"`.

- [ ] **Step 1: Tests qui échouent** : `stringFormat.test.ts` : `detects_json_text_hex`, `escapes_invalid_utf8`, `hex_dump_lines`, `quote_arg_cases` ; `StringViewer.test.tsx` : `switches_text_json_hex`, `load_whole_value`, `truncated_note` ; `KeyHeader.test.tsx` (faux minuteurs) : `ttl_counts_down_and_refreshes_at_zero`, `no_expiry`, `memory_hidden_when_absent` ; `KeyTab.test.tsx` : `missing_key_shows_not_found_and_refresh`, `reload_action_refreshes`, `other_types_show_no_viewer_yet` ; `KeyDeleteDialog.test.tsx` : `shows_exact_command`, `banner_on_protected_connection`, `confirm_deletes_and_closes_the_tab`, `cancel_deletes_nothing` ; `WorkspaceView.test.tsx` : `key_value_table_tab_renders_key_tab`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/keys src/features/workspace` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS (`focusRing.test.ts`, `textColor.test.ts`, `accentText.test.ts` compris).
- [ ] **Step 5: Commit** — `✨ feat(redis): key tab with header, live TTL, string viewer and key delete`

---

### Task 10: Onglet de clé — hash, liste, set, sorted set, stream ; suppression depuis l'arbre (frontend)

**Taille :** M · **Dépend de :** Task 8, Task 9

**Files:**
- Create: `src/features/keys/CollectionViewer.tsx`, `src/features/keys/useValuePages.ts` (+ `CollectionViewer.test.tsx`, `useValuePages.test.ts`)
- Modify: `src/features/keys/KeyTab.tsx` (+ test), `src/features/keys/KeySidebar.tsx` (+ test : menu « Delete Key… »), `src/lib/strings.ts`

**Interfaces:**
- Consumes : `keyValuePage` (Task 1, simulé) ; `KeyDeleteDialog` (Task 9) ; `useKeyBrowser.removeKey` (Task 8) ; `DataGrid` en lecture seule et son panneau de détail en lecture seule (`grid.rowDetails`), la taille de page des réglages.
- Produces :
  - `useValuePages(workspaceId, object, kind, search)` → `{ result, total, loading, done, error, loadMore, refresh }` (pages ajoutées à la suite ; une autre recherche ou un rafraîchissement repart de zéro et ignore les réponses en retard).
  - `CollectionViewer` : grille selon le type (colonnes renvoyées par le backend), recherche pour hash et set, pied « n of total » et « Load more », copie et `Ctrl+I` comme les résultats SQL.
  - `KeyTab` : `hash`, `list`, `set`, `zset`, `stream` → `CollectionViewer` ; types de modules → « No viewer for this type yet ».
  - `KeySidebar` : menu « Delete Key… » → `KeyDeleteDialog` → `removeKey` et fermeture de l'onglet de la clé s'il est ouvert.

- [ ] **Step 1: Tests qui échouent** : `useValuePages.test.ts` : `loads_pages_and_appends`, `search_resets_and_ignores_late_pages` ; `CollectionViewer.test.tsx` : `columns_per_type`, `hash_search_sends_text`, `zset_scores_shown`, `stream_fields_as_json_cells`, `row_details_read_only`, `load_more_until_done` ; `KeyTab.test.tsx` : `collections_use_the_viewer` ; `KeySidebar.test.tsx` : `delete_from_tree_removes_the_key_and_closes_its_tab`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/keys` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(redis): hash, list, set, sorted set and stream viewers, delete from the tree`

---

### Task 11: Console — onglet, sortie, confirmations (frontend)

**Taille :** M · **Dépend de :** Task 1

**Files:**
- Create: `src/features/console/RedisConsoleTab.tsx`, `src/features/console/formatReply.ts`, `src/features/console/redisCommands.ts`, `src/features/console/useConsoleRun.ts` (+ `RedisConsoleTab.test.tsx`, `formatReply.test.ts`, `useConsoleRun.test.ts`)
- Modify: `src/features/workspace/WorkspaceView.tsx` (+ test : `TabContent` rend la console pour un onglet `query` d'un workspace `keyValue` ; `query.new` et `editor.open` par `canOpenQueryTab`), `src/features/palette/actions.ts` (+ `actions.test.ts`), `src/features/workspace/TabBar.tsx` (+ test), `src/features/sidebar/SidebarFooter.tsx` (+ test), `src/features/chrome/AppToolbar.tsx` (+ test), `src/features/safety/ConfirmRunDialog.tsx` (+ test : prop `dangerous?: number[]`), `src/lib/strings.ts`

**Interfaces:**
- Consumes : `consoleCheck`, `consoleRun`, `sqlSessionOpen`, `sqlSessionClose`, `sqlCancel` (Task 1, simulés) ; `canOpenQueryTab` ; actions `editor.run`, `editor.runAll`, `editor.complete` ; `useLiveEnv`, `ConfirmRunDialog`.
- Produces :
  - `formatReply(r: RespReply): string[]` dans le style de `redis-cli` (`(nil)`, `(integer) 5`, `"texte"` entre guillemets, `(error) …`, tableaux numérotés `1) …` avec l'indentation des imbrications, `(empty array)`, mention de troncature « … N more »).
  - `redisCommands.ts` : liste des noms de commandes (complétion), sans texte d'aide repris d'ailleurs.
  - `useConsoleRun(workspace, tab)` : session ouverte à la première exécution sur le schéma courant (`sqlSessionOpen(ws, currentSchema)`), rouverte après une annulation ou une perte ; `run(lines)` = lignes non vides et non `#` → `consoleCheck` (une ligne refusée : message « Line N: … » avec le numéro de ligne de l'éditeur, rien n'est envoyé) → `consoleRun(…, false)` → sur `confirmationRequired`, `ConfirmRunDialog` avec `flagged` et `dangerous` (indices des `admin`) → `consoleRun(…, true)` ; événements → entrées de sortie ; `cancel()` → `sqlCancel` ; base courante (événement `commandFinished.db`).
  - `RedisConsoleTab({ workspace, tab })` : éditeur CodeMirror (le texte reste dans `tab.sql`, restauré avec la session), `editor.run` = ligne courante ou lignes de la sélection, `editor.runAll` = tout ; sortie défilante (commande, réponse formatée, durée ; erreurs en `text-danger-text`) ; « Cancel » pendant l'exécution, « Clear output » ; pastille de base (`db3`) ; répond aux requêtes `requestRun` / `requestInsert` du store `chrome` comme `QueryTab`, si bien que « Run » et « Insert » du segment History (`sidebar/sqlActions.ts`) marchent sur la console.
  - `canOpenQueryTab` remplace `sqlEditor` dans `WorkspaceView`, la palette (`query.new`), `TabBar` (« New tab »), `SidebarFooter`, `AppToolbar` ; le titre de l'onglet reste « Query n ».

- [ ] **Step 1: Tests qui échouent** : `formatReply.test.ts` : `nil_int_bulk_error`, `nested_arrays_like_redis_cli`, `empty_array`, `binary_bulk_escaped`, `truncated_note` ; `useConsoleRun.test.ts` : `opens_session_on_current_db`, `reopens_after_cancel`, `confirmation_flow_sends_confirmed`, `refused_line_shows_error_and_sends_nothing` ; `RedisConsoleTab.test.tsx` : `run_current_line`, `run_selection_lines`, `run_all_skips_blank_and_comments`, `cancel_button_cancels`, `select_updates_db_badge`, `completion_offers_commands`, `admin_command_dialog_marks_it_dangerous`, `history_run_and_insert_reach_the_console` ; `ConfirmRunDialog.test.tsx` : `dangerous_lines_are_marked` ; `WorkspaceView.test.tsx` : `ctrl_t_opens_a_console_on_key_value`, `query_tab_renders_console_on_key_value` ; `actions.test.ts` : `new_query_offered_on_key_value`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/console src/features/workspace src/features/palette src/features/safety` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS (tests de l'éditeur SQL inchangés).
- [ ] **Step 5: Commit** — `✨ feat(redis): command console tab with redis-cli output and safe mode confirmations`

---

### Task 12: Démo, documentation, fin du drapeau expérimental

**Taille :** S · **Dépend de :** Task 2, Task 4, Task 5, Task 7, Task 10, Task 11

**Files:**
- Create: `scripts/demo/redis.txt` (commandes de démonstration), `docs/notes/redis-01-manual-check.md`, `docs/notes/redis-01-followups.md`
- Modify: `scripts/demo-db.sh` (clés de `db0` par `redis-cli` dans le conteneur, connexion « Demo · Redis »), `docs/DEMO.md`, `README.md` (section Redis : fonctions, TLS et SSH, ACL, versions, cluster et sentinel pas encore, `KEYS` jamais envoyé, console et safe mode), `CLAUDE.md` (moteurs : Redis), `src/CLAUDE.md` (features `keys`, `console`), `src-tauri/CLAUDE.md` (familles de sessions, `driver/redis/`), `src-tauri/src/driver/keyvalue.rs` (corps par défaut retirés), `src-tauri/src/flags.rs` et ses usages (drapeau `redis` retiré), `src-tauri/src/driver/mod.rs`, `src-tauri/src/manager.rs`, `src/features/connections/ConnectionForm.tsx` (+ test), `src/lib/types.ts` / `src/lib/types.shape.test.ts` (`AppFlags` sans `redis`), `scripts/test-dbs.sh` (`redis` retiré de `TABLEMAX_EXPERIMENTAL`)

**Interfaces:**
- Consumes : tout ce qui précède.
- Produces : Redis visible sans drapeau ; chaque méthode de `KeyValueSession` implémentée par le driver (plus de corps par défaut).

- [ ] **Step 1: Tests qui échouent** : `redis_visible_without_flag` (TS) et `redis_connects_without_flag` (Rust) ; démo : `bash scripts/demo-db.sh --no-register` crée les clés (`docker exec … redis-cli --scan --pattern 'shop:*' | wc -l` donne le nombre attendu — `--scan`, jamais `KEYS`).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test && pnpm test:rust` → Expected: FAIL.
- [ ] **Step 3: Implémenter**, puis écrire `redis-01-manual-check.md` (pour un humain, avec `pnpm demo:db` ou la pile de test) : connexion directe, `rediss://` collé, TLS `VerifyFull` avec fichier CA, SSH ; utilisateur ACL `reader` ; `Ctrl+K` entre `db0` et `db1` ; recherche « cart » sans casse, motif `shop:*:42`, filtre de type ; « Load all » sur la base de 200 000 clés des tests (l'arbre reste fluide) ; chaque lecteur (chaîne JSON, binaire en Hex, hash avec recherche, liste, set, sorted set, stream) ; TTL qui expire sous les yeux ; suppression d'une clé (confirmation, onglet fermé, clé retirée de l'arbre) ; console : `HGETALL`, `SELECT 1`, `BLPOP x 0` puis Cancel, `FLUSHDB` confirmé en local, refusé sur une connexion `prod` ; `AUTH` refusé ; historique sans la ligne `ACL SETUSER`. `redis-01-followups.md` : étapes 2 à 5 de la spec et réponses aux questions ouvertes.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust && bash scripts/check-no-secrets.sh` → Expected: PASS ; `grep -c aws-lc src-tauri/Cargo.lock` → `0` ; la PR liste la vérification manuelle « pour un humain ».
- [ ] **Step 5: Commit** — `✨ feat(redis): demo data, docs, and Redis out of the experimental flag`
