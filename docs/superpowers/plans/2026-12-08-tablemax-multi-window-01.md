# TableMax — Multiple windows étape 1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Plusieurs fenêtres TableMax : « New Window » (`Mod+Shift+N`) et « Open in New Window » sur une connexion ; chaque fenêtre a ses workspaces, se ferme sans toucher aux autres (avec une question si des modifications sont en attente) et ferme ses connexions ; une connexion n'est ouverte que dans une fenêtre ; réglages et liste des connexions suivent partout ; « Quit » ferme toutes les fenêtres et toutes reviennent au démarrage.

**Architecture:** Rust : `windows.rs` (registre : fenêtres ouvertes dans l'ordre, dernière focalisée, connexion à ouvrir, document de session de chaque fenêtre, sortie en cours) ; `close_gate.rs` devient une table `label → phase` avec `hold` / `cancel` ; le `SessionManager` note le label propriétaire de chaque workspace, refuse une connexion tenue par une autre fenêtre (`ErrorKind::OpenInOtherWindow`) et ferme les workspaces d'une fenêtre détruite ; `window_open` construit une fenêtre depuis la config de `main` (#153) ; `session_save` / `session_load` portent sur la fenêtre appelante (première fenêtre dans `session_state`, les autres dans `session_windows`). Chaque événement nomme sa cible (`emit_to` vers une fenêtre, `emit` + origine vers toutes). Frontend : chaque webview garde ses stores ; `windowClose.ts` et `appEvents.ts` écoutent sur la fenêtre courante ou filtrent l'origine ; le document de session ne change pas.

**Tech Stack:** Tauri 2 (`WebviewWindowBuilder::from_config`, `Emitter::emit_to`, `EventTarget::webview_window`, `WindowEvent::{CloseRequested, Focused, Destroyed}`, `RunEvent::ExitRequested`), `@tauri-apps/api/webviewWindow` (`getCurrentWebviewWindow().listen`, `.label`) ; aucune dépendance nouvelle.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-windowing-design.md`, partie B (§B.2 objectifs, §B.3 non- et anti-objectifs, §B.4 décisions W1 à W13), §2 (hypothèses « une seule fenêtre »), §3 (ordre : après le split view) et §4 · epic #18 · liés : #153 (construction de `main`), #191 (distribution Task 7 : menu macOS et sortie), #192 (Task 8 : feux tricolores).

## Global Constraints

- Règles du dépôt : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, IPC par `src/lib/ipc.ts`, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`, I/O bloquantes en `spawn_blocking`, jamais de verrou `std` tenu à travers un `.await`, aucun secret dans un `Debug`, un log, une erreur ou un événement).
- **Capacités** : `src-tauri/capabilities/default.json` → `"windows": ["main", "window-*"]`, `"permissions": ["core:default"]` inchangées. Aucune permission `core:webview:allow-create-webview-window` ni `core:window:allow-*` : les fenêtres sont créées par Rust seulement.
- **Labels** : `main` pour la première fenêtre construite par `setup` (#153), puis `window-1`, `window-2`… (compteur du processus, jamais réutilisé). Une fenêtre se crée dans une commande `async` ou dans `setup` (WebView2 se bloque dans une commande synchrone).
- **Événements** (cible, charge camelCase) :
  - `session-flush-requested` → la fenêtre qui ferme (`emit_to`), `{ quitting: boolean }` ;
  - `workspace-show` → la fenêtre propriétaire, `{ connectionId: string }` ;
  - `settings-changed` → toutes (`emit`), `{ origin: string, settings: Settings }` ;
  - `connections-changed` → toutes, `{ origin: string }` (jamais de configuration ni de secret dans la charge : les fenêtres relisent `connections_list`) ;
  - `menu-action` (#191) → la dernière fenêtre focalisée.
  Côté page : un événement ciblé s'écoute par `getCurrentWebviewWindow().listen` (le `listen` de `@tauri-apps/api/event` reçoit **tous** les événements quelle que soit leur cible) ; un événement diffusé par `listen` en ignorant sa propre origine (`getCurrentWebviewWindow().label`). Wrappers dans `src/lib/windowClose.ts` et `src/lib/appEvents.ts`, simulés dans les tests (comme `windowClose.ts` aujourd'hui).
- `ErrorKind::OpenInOtherWindow` (wire `"openInOtherWindow"`), aussi dans `ErrorKind` de `src/lib/types.ts`.
- **Porte de fermeture** : phases `Idle → Pending → (Asking) → Allowed` par label ; repli `CLOSE_FALLBACK` (2 s) seulement en `Pending` ; `hold` (`Pending → Asking`) le suspend ; `cancel` (`Pending | Asking → Idle`) ; `confirm` n'agit qu'en `Pending` ou `Asking` (corrige M6 de `docs/notes/plan-04-followups.md`).
- **Session** : le document v1 ne change pas ; première fenêtre (ordre d'ouverture) dans `session_state` (id 1, lisible par une version antérieure), les suivantes dans `session_windows(position ≥ 1)` ; chaque sauvegarde réécrit tout dans une transaction, sous un verrou qui sérialise les écritures ; chaque document ≤ `MAX_SESSION_BYTES` (5 Mo). Rien ne se connecte au démarrage (inchangé).
- Une connexion n'est ouverte que dans une fenêtre (W2), garanti par le backend.
- Tests : la logique (registre, porte, lignes de session, décisions de sortie) est en fonctions pures testées ; la colle Tauri de `lib.rs` (handlers d'événements de fenêtre) va dans la vérification manuelle (Task 9), le projet n'a pas de runtime Tauri de test.

## Review Focus

1. **Une fenêtre n'agit jamais sur une autre** : l'événement de fermeture va à sa fenêtre, la page l'écoute sur sa fenêtre, chaque fenêtre a sa porte → tests `gates_are_per_window`, `confirm_from_idle_does_nothing` (Task 1), `flush_listens_on_current_window_only` (Task 1).
2. **Aucune connexion orpheline** : fermer ou recharger une fenêtre ferme ses workspaces, sessions SQL et tunnels, et seulement les siens → tests `close_owned_by_closes_only_that_window`, `window_ready_closes_orphans` (Task 2).
3. **Aucune perte silencieuse** : question avant de fermer une fenêtre ou de quitter avec des modifications en attente ; une page figée ferme quand même après 2 s ; `hold` suspend le repli → tests `hold_suspends_the_fallback` (Task 1), `close_with_pending_holds_and_asks`, `cancel_cancels_the_close` (Task 6), `cancel_during_quit_stops_it` (Task 8).
4. **La bonne session à la bonne fenêtre, compatible avec une version antérieure** → tests `first_window_stays_in_session_state`, `old_database_restores_one_window`, `closing_a_non_last_window_forgets_it`, `last_window_close_keeps_it` (Task 4), `windows_closed_during_quit_stay_in_session` (Task 8).
5. **Capacités minimales** : un glob pour les labels, `core:default` seulement → test `capabilities_cover_every_window_label` (Task 3).
6. **Une connexion, une fenêtre** → tests `open_in_other_window_is_refused` (Task 2), `window_open_on_a_held_connection_shows_its_window` (Task 3), `open_elsewhere_shows_the_other_window` (Task 5).

## Ordre et parallélisme

| Vague | Tâches | Pourquoi |
|---|---|---|
| 1 | Task 1 | Registre et porte par fenêtre : tout le reste s'appuie dessus. |
| 2 | Task 2 ∥ Task 6 | Task 2 = Rust (`manager.rs`, `commands.rs`, `lib.rs`, `error.rs`) + `types.ts` / `ipc.ts` ; Task 6 = `session.ts`, `stores/windowClose.ts`, `CloseConfirm.tsx`, `strings.ts`. |
| 3 | Task 3 (après 2 et #153) ∥ Task 6 | Task 3 = `commands.rs`, `windows.rs`, `lib.rs`, `capabilities/default.json`, `ipc.ts`. |
| 4 | Task 4 ∥ Task 5 | Task 4 = `store.rs`, `session_state.rs`, `windows.rs`, `commands.rs`, `lib.rs`, `tests/persistence.rs` ; Task 5 = `App.tsx`, `appEvents.ts`, `ConnectionList.tsx`, palette, keymap (dont `settings.rs`, seul fichier Rust, absent de la Task 4), `strings.ts`, `README.md`. |
| 5 | Task 7 | Après 4 et 5 (`commands.rs`, `appEvents.ts`). |
| 6 | Task 8 | Après 4, 6, 7 et #191 mergée (`close_gate.rs`, `lib.rs`, `menu.rs` de #191). |
| 7 | Task 9 | Documentation et vérification manuelle. |

Chaîne Rust séquentielle 1 → 2 → 3 → 4 → 7 → 8 : mêmes `commands.rs` et `lib.rs`. La Task 6 corrige aussi le cas d'une seule fenêtre (suivi v1) : elle peut être livrée dès la Task 1 mergée. Rien de visible avant la Task 5 (une seule fenêtre existe jusque-là) ; l'étape est complète après la Task 8.

---

### Task 1: Registre des fenêtres et porte de fermeture par fenêtre

**Taille :** M · **Dépend de :** — · **Parallèle :** —

**Files:**
- Create: `src-tauri/src/windows.rs`, `src/lib/windowClose.test.ts`
- Modify: `src-tauri/src/close_gate.rs`, `src-tauri/src/lib.rs` (`pub mod windows;`, `app.manage(WindowRegistry)` et `opened(MAIN)` quand `main` est construite, `on_window_event` pour **toute** fenêtre : `CloseRequested` → porte du label + `emit_to` ; `Focused(true)` → registre ; `Destroyed` → registre et porte oubliés ; enregistrement des commandes), `src-tauri/src/commands.rs` (`window_close_confirmed` par label, `window_close_hold`, `window_close_cancelled`), `src/lib/windowClose.ts`, `src/lib/ipc.ts`, `src/stores/session.ts` (le gestionnaire reçoit la charge ; comportement inchangé)
- Test: `src-tauri/src/windows.rs` (tests), `src-tauri/src/close_gate.rs` (tests), `src/lib/windowClose.test.ts`, `src/stores/session.close.test.ts`

**Interfaces:**
- Produces (Rust, `windows.rs`) : `pub const MAIN: &str = "main";` ; `pub struct WindowRegistry` (état derrière un `std::sync::Mutex`, jamais tenu à travers un `.await`) avec `opened(&self, label: &str)`, `focused(&self, label: &str)`, `destroyed(&self, label: &str) -> Destroyed` (`pub struct Destroyed { pub others_open: usize, pub quitting: bool }`), `open_labels(&self) -> Vec<String>` (ordre d'ouverture), `last_focused(&self) -> Option<String>`, `next_label(&self) -> String` (`"window-<n>"`, n = 1, 2…).
- Produces (Rust, `close_gate.rs`) : `CloseGate` indexé par label : `on_close_requested(&self, label) -> CloseDecision` (inchangé : `Allow` | `Defer { first }`), `hold(&self, label) -> bool`, `cancel(&self, label) -> bool`, `confirm(&self, label) -> bool`, `fallback(&self, label) -> bool` (le minuteur de repli : ferme seulement depuis `Pending`), `forget(&self, label)`.
- Produces (commandes) : `window_close_confirmed(window)`, `window_close_hold(window)`, `window_close_cancelled(window)` ; `ipc.windowCloseHold()`, `ipc.windowCloseCancelled()`.
- Produces (TS) : `onFlushRequested(handler: (p: { quitting: boolean }) => void): Promise<() => void>` écoute par `getCurrentWebviewWindow().listen` ; charge absente ou invalide → `{ quitting: false }`.

- [ ] **Step 1: Tests qui échouent.** Rust : `gates_are_per_window` (fermeture en cours sur `main`, `window-1` reste `Idle` ; confirmer `window-1` ne libère pas `main`) ; `hold_suspends_the_fallback` (`hold` puis `fallback` → false) ; `cancel_returns_to_idle_and_rearms` (après `cancel`, une nouvelle demande renvoie `Defer { first: true }`) ; `confirm_from_idle_does_nothing` (M6) ; les tests existants de la porte, réécrits avec un label ; `registry_tracks_order_focus_and_destroy` ; `next_label_is_unique`. TS : `flush_listens_on_current_window_only` (mock de `@tauri-apps/api/webviewWindow` : `listen` de la fenêtre courante appelé, `listen` global de `@tauri-apps/api/event` jamais) ; `flush_payload_defaults_to_not_quitting` ; `session.close.test.ts` vert avec la nouvelle signature.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib close_gate windows && pnpm test src/lib/windowClose src/stores/session` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Le minuteur de repli appelle `fallback(label)` puis ferme la fenêtre de ce label ; l'événement part par `emit_to(EventTarget::webview_window(label), FLUSH_EVENT, FlushPayload { quitting })` (`quitting` faux jusqu'à la Task 8).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && ~/.cache/tablemax/bin/tmx-rust-test` (= `pnpm test:rust`) → Expected: PASS ; avec une seule fenêtre, la fermeture se comporte comme avant (liste « Manual check (for a human) » de la PR : fermer avec un onglet SQL tapé, relancer, l'onglet revient).
- [ ] **Step 5: Commit** — `🏗️ refactor(window): per-window close gate and a targeted flush event`

---

### Task 2: Propriété des workspaces par fenêtre

**Taille :** M · **Dépend de :** Task 1 · **Parallèle :** Task 6

**Files:**
- Modify: `src-tauri/src/manager.rs`, `src-tauri/src/commands.rs` (`workspace_open` reçoit `window: tauri::Window` ; nouvelles `window_ready`, `window_show_connection`), `src-tauri/src/lib.rs` (`Destroyed` → `close_owned_by` en tâche ; enregistrement), `src-tauri/src/error.rs` (`OpenInOtherWindow`), `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`
- Test: `src-tauri/src/manager.rs` (tests, SQLite en fichier temporaire, sans Docker), `src-tauri/src/error.rs` (tests), `src/lib/types.shape.test.ts`

**Interfaces:**
- Produces (manager) : le `Workspace` interne gagne `owner: String` ; `open_workspace(&self, connection_id, password, ssh_secret, accept_fingerprint, owner: &str)` refuse avant tout secret, tunnel ou connexion (`AppError { kind: OpenInOtherWindow, message: "This connection is open in another window." }`) quand un workspace de la même connexion appartient à un autre label (même label : permis, comme aujourd'hui) ; `close_owned_by(&self, label: &str) -> AppResult<()>` (ferme ses workspaces comme `close_workspace`, chaque fermeture tentée) ; `owner_of_connection(&self, connection_id: &str) -> Option<String>`.
- Produces (commandes) :
  - `window_ready(window) -> WindowReady` (`#[serde(rename_all = "camelCase")] pub struct WindowReady { pub label: String, pub open_connection: Option<String> }`) : ferme d'abord les workspaces encore tenus pour ce label (page rechargée) ; `open_connection` vaut `None` jusqu'à la Task 3.
  - `window_show_connection(app, connection_id) -> bool` : fenêtre propriétaire dé-minimisée et focalisée, `emit_to(owner, "workspace-show", { connectionId })` ; `false` quand personne ne la tient.
- Produces (TS) : `ErrorKind` gagne `"openInOtherWindow"` ; `WindowReady { label: string; openConnection: string | null }` ; `ipc.windowReady()`, `ipc.windowShowConnection(connectionId)`.

- [ ] **Step 1: Tests qui échouent.** Rust : `open_in_other_window_is_refused` (connexion SQLite ouverte par `main`, rouverte par `window-1` → `OpenInOtherWindow`, aucun secret lu (`MemorySecretStore` vide d'appels) ; rouverte par `main` → permis) ; `close_owned_by_closes_only_that_window` (deux labels, une session SQL chacun : après `close_owned_by("window-1")`, ses workspaces et sessions ont disparu, ceux de `main` répondent) ; `window_ready_closes_orphans` (fonction du manager appelée par la commande) ; `owner_of_connection` ; `open_in_other_window_kind_serde` (`"openInOtherWindow"`). TS : formes de `WindowReady` et du nouveau `ErrorKind` épinglées.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib manager error && pnpm test src/lib/types.shape` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Le contrôle de propriétaire et l'insertion du workspace se font sous le même verrou de la map (pas de fenêtre entre la vérification et l'insertion pour une seconde ouverture concurrente).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && ~/.cache/tablemax/bin/tmx-rust-test` → Expected: PASS ; une seule fenêtre : aucun changement visible.
- [ ] **Step 5: Commit** — `✨ feat(manager): workspaces owned by their window, closed with it`

---

### Task 3: Ouvrir une fenêtre (backend)

**Taille :** M · **Dépend de :** Task 2, #153 mergée · **Parallèle :** Task 6

**Files:**
- Modify: `src-tauri/src/commands.rs` (`window_open` ; `main_window_config` de #153 généralisée en `window_config`), `src-tauri/src/windows.rs` (connexion à ouvrir par label), `src-tauri/src/lib.rs` (enregistrement ; `setup` utilise `window_config(…, MAIN)`), `src-tauri/capabilities/default.json`, `src/lib/ipc.ts`
- Test: `src-tauri/src/commands.rs` (tests), `src-tauri/src/windows.rs` (tests)

**Interfaces:**
- Consumes : `WindowRegistry` (Task 1), `owner_of_connection`, `window_show_connection`, `window_ready` (Task 2), `main_window_config` et `apply_window_zoom` (#153).
- Produces :
  - `pub fn window_config(windows: &[WindowConfig], settings: &Settings, label: &str) -> Option<WindowConfig>` : la config de `main` avec `label` et `decorations = settings.use_system_title_bar` (`main_window_config(w, s)` = `window_config(w, s, MAIN)`).
  - `#[tauri::command] pub async fn window_open(app: AppHandle, window: tauri::Window, connection_id: Option<String>) -> AppResult<String>` : si la connexion est tenue par une fenêtre, la montre (comme `window_show_connection`) et renvoie son label sans rien créer ; sinon `next_label()`, réglages lus hors du runtime (`spawn_blocking(settings::load)`), `WebviewWindowBuilder::from_config(&app, &window_config(&app.config().app.windows, &saved, &label))`, position = celle de `window` + 32 px logiques quand elle est connue (sinon le gestionnaire de fenêtres place), `apply_window_zoom`, `opened(label)`, `request_open(label, connection_id)` ; renvoie le label.
  - Registre : `request_open(&self, label, connection_id: Option<String>)`, `take_open(&self, label) -> Option<String>` (une seule fois) ; `window_ready` renvoie `take_open(label)` dans `open_connection`.
  - `capabilities/default.json` : `"windows": ["main", "window-*"]`, permissions inchangées.
  - `ipc.windowOpen(connectionId: string | null): Promise<string>`.

- [ ] **Step 1: Tests qui échouent.** `window_config_sets_label_and_title_bar` (`window-3`, décorations selon les réglages, tout le reste égal à `main`, tailles minimales 960 × 600) ; `capabilities_cover_every_window_label` (lit `capabilities/default.json` : `windows == ["main", "window-*"]`, `permissions == ["core:default"]` ; `MAIN` et dix `next_label()` correspondent à un des motifs) ; `open_request_is_taken_once` ; `window_open_on_a_held_connection_shows_its_window` (la fonction de décision pure : connexion tenue → `Show(label)`, sinon `Create`).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib commands windows` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && ~/.cache/tablemax/bin/tmx-rust-test` → Expected: PASS. La PR dit pourquoi le glob de capacités est nécessaire et qu'aucune permission n'est ajoutée.
- [ ] **Step 5: Commit** — `✨ feat(window): open more windows from Rust, built like the main window`

---

### Task 4: Session par fenêtre et restauration de plusieurs fenêtres

**Taille :** M · **Dépend de :** Task 3 · **Parallèle :** Task 5

**Files:**
- Modify: `src-tauri/src/store.rs` (migration `user_version` suivante : table `session_windows`), `src-tauri/src/session_state.rs`, `src-tauri/src/windows.rs` (documents par label, oubli, sortie en cours), `src-tauri/src/manager.rs` (`session_save_all`, `session_load_all`), `src-tauri/src/commands.rs` (`session_save(window, …)`, `session_load(window)`), `src-tauri/src/lib.rs` (`setup` : fenêtres supplémentaires ; `Destroyed` : oubli), `src-tauri/tests/persistence.rs`
- Test: `src-tauri/src/session_state.rs` (tests), `src-tauri/src/windows.rs` (tests), `src-tauri/src/store.rs` (test de migration), `src-tauri/tests/persistence.rs`

**Interfaces:**
- Produces (schéma) : `CREATE TABLE IF NOT EXISTS session_windows(position INTEGER PRIMARY KEY CHECK (position >= 1), json TEXT NOT NULL, saved_at INTEGER NOT NULL)` ; `session_state` inchangée.
- Produces (`session_state.rs`) : `pub fn save_windows(store: &ConnectionStore, docs: &[String]) -> AppResult<()>` (une transaction : `docs[0]` → `session_state` id 1, `docs[i]` → position `i`, positions `≥ docs.len()` supprimées ; un document > `MAX_SESSION_BYTES` → `Invalid` et rien d'écrit ; liste vide → rien) ; `pub fn load_windows(store) -> AppResult<Vec<String>>` (ligne 1 puis positions croissantes ; table absente → seulement la ligne 1). `save_session` / `load_session` restent (première fenêtre).
- Produces (registre) : `set_document(&self, label, json)`, `document(&self, label) -> Option<String>`, `documents(&self) -> Vec<String>` (ordre d'ouverture, fenêtres sans document sautées), `forget(&self, label)`, `begin_quit(&self)`, `end_quit(&self)`, `quitting(&self) -> bool` ; décision pure `pub fn on_destroyed(d: Destroyed) -> Keep | Forget` (`Forget` seulement si `others_open > 0` et pas `quitting`).
- Produces (commandes) : `session_save(window, json)` → `set_document(label, json)` puis `save_windows(documents())` sous un verrou async qui sérialise les écritures ; `session_load(window)` → `document(label)` (une page rechargée retrouve son dernier document ; une fenêtre neuve n'en a pas). Le frontend ne change pas.
- Produces (`setup`) : `load_windows` ; `docs[0]` → `main` ; pour chaque document suivant, une fenêtre `next_label()` construite comme à la Task 3 (cascade), `set_document` avant que sa page ne le demande.
- `Destroyed` : `Forget` → `forget(label)` puis `save_windows(documents())` en tâche.

- [ ] **Step 1: Tests qui échouent.** `first_window_stays_in_session_state` ; `extra_windows_in_session_windows_by_position` ; `fewer_windows_delete_extra_rows` ; `oversized_document_is_refused_and_nothing_written` ; `old_database_restores_one_window` (base de schéma 2 avec une ligne `session_state` → migration → `load_windows` = `[doc]`) ; `closing_a_non_last_window_forgets_it`, `last_window_close_keeps_it`, `quitting_keeps_every_window` (décision `on_destroyed`) ; `new_window_gets_no_document` ; `reloaded_page_gets_its_last_document` ; intégration `persistence.rs` : `session_of_three_windows_round_trip` (ouvrir le store, écrire trois documents, rouvrir, relire dans l'ordre).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib session_state windows store` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && ~/.cache/tablemax/bin/tmx-rust-test` → Expected: PASS ; la PR liste la vérification manuelle (deux fenêtres ouvertes par la Task 5 si elle est mergée, sinon une : fermer, relancer, retrouver ses onglets).
- [ ] **Step 5: Commit** — `✨ feat(session): one session document per window, every window restored`

---

### Task 5: New Window, Open in New Window, une connexion par fenêtre (interface)

**Taille :** M · **Dépend de :** Task 3 · **Parallèle :** Task 4

**Files:**
- Create: `src/lib/appEvents.ts`, `src/App.windows.test.tsx`
- Modify: `src/App.tsx` (`windowReady` au démarrage, connexion demandée, `openInOtherWindow`, `workspace-show`, action `window.new`), `src/features/connections/ConnectionList.tsx` (menu « Open in New Window »), `src/features/palette/actions.ts` (« New Window »), `src/lib/keymapRegistry.ts`, `src/lib/keymap-actions.json`, `src-tauri/src/settings.rs` (`KEYMAP_ACTION_IDS`), `src/lib/strings.ts`, `README.md` (table des raccourcis)
- Test: `src/App.windows.test.tsx`, `src/features/connections/ConnectionList.test.tsx`, `src/features/palette/actions.test.ts`, `src/lib/keymap.test.ts`, `src/lib/readmeShortcuts.test.ts`

**Interfaces:**
- Consumes : `ipc.windowReady`, `ipc.windowShowConnection` (Task 2), `ipc.windowOpen` (Task 3).
- Produces :
  - Action `"window.new": { scope: "global", defaultShortcut: "Mod+Shift+N" }`, libellé « New window », id en fin de `keymap-actions.json` et de `KEYMAP_ACTION_IDS` ; palette « New Window » (même id) → `ipc.windowOpen(null)`.
  - `appEvents.ts` : `onWorkspaceShow(handler: (connectionId: string) => void): Promise<() => void>` (fenêtre courante) ; hors Tauri, ne fait rien.
  - `App` : au montage, `windowReady()` **avant** le chargement des connexions et la restauration ; après la restauration, `openConnection` → le flux d'ouverture habituel (`open(cfg)`, invites comprises, dans cette fenêtre). Une ouverture rejetée par `openInOtherWindow` → `windowShowConnection(cfg.id)`, aucun message dans la liste ; un workspace restauré (déconnecté) garde sa place avec le message « Open in another window ». `workspace-show` → active le workspace de cette connexion et affiche la vue workspace.
  - `ConnectionList` : prop `onOpenInNewWindow(cfg)` ; l'élément « Open in New Window » du menu est absent quand la connexion a un workspace dans cette fenêtre ; `App` le relie à `ipc.windowOpen(cfg.id)`.

- [ ] **Step 1: Tests qui échouent.** `App.windows.test.tsx` (IPC simulé, `appEvents` simulé) : `new_window_shortcut_calls_window_open` ; `ready_runs_before_restore` (ordre des appels `windowReady` < `sessionLoad`) ; `ready_opens_the_requested_connection` ; `open_elsewhere_shows_the_other_window` (rejet `openInOtherWindow` → `windowShowConnection`, aucune erreur affichée) ; `restored_workspace_open_elsewhere_says_so` ; `workspace_show_activates_the_workspace`. `ConnectionList.test.tsx` : `menu_open_in_new_window`, `menu_hides_open_in_new_window_when_open_here`. `actions.test.ts` : `palette_new_window`. `keymap.test.ts` : `window_new_has_no_conflict`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/App.windows src/features/connections/ConnectionList src/features/palette src/lib/keymap src/lib/readmeShortcuts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib settings` → Expected: PASS. « Manual check (for a human) » dans la PR : `Ctrl+Shift+N`, « Open in New Window », rouvrir depuis l'autre fenêtre la connexion déjà ouverte (l'autre fenêtre vient devant sur le bon workspace), fermer la nouvelle fenêtre (la première reste, ses connexions répondent).
- [ ] **Step 5: Commit** — `✨ feat(window): New Window, Open in New Window, one window per connection`

---

### Task 6: Question avant de fermer une fenêtre avec des modifications en attente

**Taille :** M · **Dépend de :** Task 1 · **Parallèle :** Tasks 2 à 5

**Files:**
- Create: `src/stores/windowClose.ts`, `src/features/workspace/CloseConfirm.test.tsx`
- Modify: `src/stores/session.ts` (gestionnaire de fermeture), `src/features/workspace/CloseConfirm.tsx` (rend aussi la question de fenêtre ; déjà monté dans `App`), `src/lib/strings.ts`
- Test: `src/stores/session.close.test.ts`, `src/features/workspace/CloseConfirm.test.tsx`

**Interfaces:**
- Consumes : `onFlushRequested` avec `{ quitting }`, `ipc.windowCloseHold`, `ipc.windowCloseCancelled`, `ipc.windowCloseConfirmed` (Task 1).
- Produces :
  - `useWindowClose` (`stores/windowClose.ts`) : `request: { quitting: boolean; count: number; tabs: number } | null`, `ask(req)`, `discard()` (→ `windowCloseConfirmed`), `cancel()` (→ `windowCloseCancelled`).
  - Gestionnaire (`session.ts`) : `flushPending()`, session enregistrée et attendue (comme aujourd'hui), puis somme des modifications en attente des onglets de table de tous les workspaces (`usePendingChanges.count`, un commit en cours compte comme en attente) ; 0 → `windowCloseConfirmed` (comme aujourd'hui) ; sinon `windowCloseHold()` puis `ask(…)`. Échec de `hold` → on confirme (la fermeture passe avant).
  - Dialogue (`ConfirmDialog`) : titre « Close this window? » ou « Quit TableMax? », message `strings.grid.discardConfirmWorkspace(count, tabs)`, boutons « Discard and Close » / « Discard and Quit » et « Cancel » ; `Escape` = Cancel.

- [ ] **Step 1: Tests qui échouent.** `session.close.test.ts` : `close_with_pending_holds_and_asks` ; `discard_confirms_the_close` ; `cancel_cancels_the_close` (et les modifications sont toujours là) ; `no_pending_closes_at_once` ; `session_is_saved_before_the_question` ; `hold_failure_still_closes`. `CloseConfirm.test.tsx` : `close_wording_otherwise`, `quit_wording_when_quitting`, `escape_cancels`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/stores/session src/features/workspace/CloseConfirm` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. « Manual check (for a human) » : modifier une cellule, fermer la fenêtre → question ; Cancel → la fenêtre reste avec la modification ; Discard and Close → fermeture ; relancer → session revenue sans la modification.
- [ ] **Step 5: Commit** — `🐛 fix(window): ask before closing a window with pending changes`

---

### Task 7: Réglages et connexions synchronisés entre fenêtres

**Taille :** S · **Dépend de :** Task 4, Task 5 · **Parallèle :** —

**Files:**
- Modify: `src-tauri/src/commands.rs` (`settings_set`, `connection_save`, `connection_delete`, `import_tableplus_commit` reçoivent `window` et émettent), `src/lib/appEvents.ts`, `src/stores/settings.ts`, `src/stores/connections.ts`, `src/App.tsx` (abonnement au démarrage)
- Test: `src-tauri/src/commands.rs` (tests), `src/lib/appEvents.test.ts`, `src/stores/settings.test.ts`, `src/stores/connections.test.ts`

**Interfaces:**
- Produces (Rust) : `#[derive(Serialize, Clone)] #[serde(rename_all = "camelCase")] pub struct SettingsChanged { pub origin: String, pub settings: Settings }` émis par `settings_set` après l'écriture (la valeur bornée) ; `ConnectionsChanged { origin: String }` émis après une sauvegarde, une suppression ou un import réussis. Aucune configuration ni aucun secret dans les charges.
- Produces (TS) : `onSettingsChanged(handler)`, `onConnectionsChanged(handler)` (`listen` global, origine = fenêtre courante ignorée) ; `useSettings.applyExternal(settings)` (réglages et `confirmed` remplacés, thème et taille d'interface appliqués à cette fenêtre, `systemTitleBar` inchangé) ; `startWindowSync(): () => void` appelé par `App` au démarrage → `applyExternal` et `useConnections.getState().load()`.

- [ ] **Step 1: Tests qui échouent.** Rust : `settings_changed_payload_shape`, `connections_changed_payload_has_no_config`. TS : `own_echo_is_ignored`, `external_settings_apply_theme_scale_and_keymap` (un raccourci réassigné ailleurs agit ici), `system_title_bar_stays_as_loaded`, `reload_on_connections_changed`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib commands && pnpm test src/lib/appEvents src/stores/settings src/stores/connections` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && ~/.cache/tablemax/bin/tmx-rust-test` → Expected: PASS. « Manual check » : changer le thème, la taille d'interface et un raccourci dans une fenêtre, les voir dans l'autre ; créer et supprimer une connexion.
- [ ] **Step 5: Commit** — `✨ feat(window): settings and connection list follow in every window`

---

### Task 8: Quitter — toutes les fenêtres, et le menu macOS

**Taille :** M · **Dépend de :** Task 4, Task 6, Task 7, #191 mergée · **Parallèle :** —

**Files:**
- Modify: `src-tauri/src/close_gate.rs` (`ExitDecision` de #191), `src-tauri/src/windows.rs`, `src-tauri/src/lib.rs` (`RunEvent::ExitRequested`, `menu-action` ciblé), `src-tauri/src/commands.rs` (`app_quit`), `src-tauri/src/menu.rs` (#191 : Window → « New Window »), `src/lib/macos-menu.json` (libellé `newWindow`), `src/lib/ipc.ts`, `src/App.tsx` (écoute de `menu-action` sur la fenêtre courante, action `window.new`), `src/features/palette/actions.ts` (« Quit TableMax »), `src/lib/strings.ts`
- Test: `src-tauri/src/close_gate.rs` (tests), `src-tauri/src/windows.rs` (tests), `src-tauri/src/menu.rs` (tests), `src/lib/macosMenu.test.ts`, `src/features/palette/actions.test.ts`, `src/App.windows.test.tsx`

**Interfaces:**
- Consumes : `ExitDecision`, `on_exit_requested`, `macos_menu_spec`, `menu-action` (#191) ; `begin_quit`, `end_quit`, `on_destroyed` (Task 4) ; question de la Task 6 (`quitting: true`).
- Produces :
  - `ExitDecision { Allow, QuitAll }` (remplace `CloseWindowFirst`) : `on_exit_requested(code, windows_open)` → `Allow` pour une sortie programmée (`code` présent) ou sans fenêtre ouverte, sinon `QuitAll`.
  - `QuitAll` (et la commande `app_quit`) : `prevent_exit`, `begin_quit()`, puis `close()` de chaque fenêtre ouverte ; chaque fermeture passe par sa porte avec `{ quitting: true }` ; `window_close_cancelled` pendant une sortie → `end_quit()` (la sortie s'arrête, les fenêtres encore ouvertes restent) ; les fenêtres détruites pendant la sortie gardent leur document (`on_destroyed` → `Keep`).
  - Menu macOS : Window → `Custom { id: "window.new", label: "New Window" }` sans accélérateur ; `menu-action` part vers `last_focused()` (`emit_to`), la page l'écoute sur sa fenêtre et exécute l'action du même id.
  - Palette « Quit TableMax » (sans raccourci) → `ipc.appQuit()`.

- [ ] **Step 1: Tests qui échouent.** Rust : `exit_with_windows_quits_all`, `exit_without_windows_is_allowed`, `programmatic_exit_is_never_deferred` (gardé de #191), `cancel_during_quit_stops_it`, `windows_closed_during_quit_stay_in_session`, `menu_spec_has_new_window_without_accelerator`, `menu_action_goes_to_last_focused_window` ; les tests de #191 qui supposaient `CloseWindowFirst` réécrits pour `QuitAll`. TS : `palette_quit_calls_app_quit`, `menu_action_new_window_opens_a_window`, `menu_action_listens_on_current_window`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib close_gate windows menu && pnpm test src/lib/macosMenu src/features/palette src/App.windows` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** `clippy (macos-latest)` du workflow `Portability` compile le code `cfg(target_os = "macos")`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && ~/.cache/tablemax/bin/tmx-rust-test`, puis `gh pr checks <pr> --watch` → Expected: PASS, `Portability` vert. « Manual check » (Linux, et pour un humain avec un Mac) : trois fenêtres, Quit par la palette (et ⌘Q), relancer → trois fenêtres ; Quit avec une modification en attente dans la deuxième → question, Cancel → la sortie s'arrête ; fermer une fenêtre au milieu puis la dernière, relancer → seule la dernière revient.
- [ ] **Step 5: Commit** — `✨ feat(window): Quit closes every window and keeps them all for the next start`

---

### Task 9: Documentation et vérification manuelle

**Taille :** S · **Dépend de :** Task 7, Task 8 · **Parallèle :** —

**Files:**
- Create: `docs/notes/multi-window-01-manual-check.md`
- Modify: `README.md` (paragraphe « Windows » : ouvrir, une connexion par fenêtre, fermer, quitter, restauration), `docs/superpowers/specs/2026-10-16-tablemax-design.md` (§3 : plusieurs fenêtres faites à l'étape 1, renvoi vers la spec de fenêtrage), `docs/superpowers/specs/2026-12-08-tablemax-distribution-design.md` (décision 9 amendée : « fermer la **dernière** fenêtre quitte l'app »), `docs/notes/integration-v1.md` (le suivi « nothing asks before quitting » est fait)
- Test: `src/lib/readmeShortcuts.test.ts` (existant)

**Interfaces:**
- Produces : `multi-window-01-manual-check.md`, liste à cocher pour un humain (Linux Wayland et X11 ; colonne macOS pour un humain avec un Mac) : nouvelle fenêtre (raccourci, palette), position en cascade, barre de titre système selon le réglage du moment, taille d'interface ; « Open in New Window » avec mot de passe demandé et hôte SSH inconnu ; même connexion depuis l'autre fenêtre ; fermer une fenêtre (connexions fermées côté serveur : `pg_stat_activity` / `SHOW PROCESSLIST` ne montrent plus ses sessions) ; recharger une page (`Ctrl+R` des outils de développement en `pnpm dev`) → aucune session orpheline ; question des modifications en attente (fermer, quitter, Cancel) ; réglages et connexions propagés ; Quit et restauration de plusieurs fenêtres ; fermer une fenêtre au milieu puis relancer ; base de la version précédente (une fenêtre revient) ; menu macOS « New Window » et ⌘Q.

- [ ] **Step 1: Écrire** le README, la liste et les amendements.
- [ ] **Step 2: Vérifier** — Run: `pnpm test src/lib/readmeShortcuts && bash scripts/check-no-secrets.sh` → Expected: PASS.
- [ ] **Step 3: Commit** — `📝 docs(window): multiple windows in the README, manual check list, spec amendments`
