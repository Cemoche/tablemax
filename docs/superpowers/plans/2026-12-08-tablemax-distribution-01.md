# TableMax — Distribution étape 1 « Windows, macOS, mises à jour » — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Construire, tester et publier TableMax pour Windows (installateur NSIS x64) et macOS (app universelle en DMG, signature ad hoc) entièrement en CI, après avoir rendu la CI verte sur ces deux systèmes, puis livrer des mises à jour signées depuis GitHub Releases (AppImage, Windows, macOS ; avis pour le `.deb`) que l'utilisateur peut couper.

**Architecture:** Phase A : un workflow `Portability` (runners `windows-latest` et `macos-latest`) compile tout avec clippy et lance les tests Rust sans serveur, les trousseaux réels et l'agent SSH réel ; vitest et `tsc` tournent sous Windows. Phase B / C : `release.yml` gagne un job de build et un job de fumée par OS (`tauri.windows.conf.json`, `tauri.macos.conf.json`, scripts `release-smoke-windows.ps1` et `release-smoke-macos.sh`) ; `publish` dépose tous les paquets. macOS reçoit son menu (`menu.rs`), une sortie qui passe par `close_gate` et ses feux tricolores. Phase D : `tauri-plugin-updater` appelé depuis Rust seulement (`updates.rs`, six commandes, aucune permission webview) ; le job `publish`, seul à avoir la clé (environnement GitHub `release`), signe les fichiers avec `tauri signer sign`, vérifie les signatures avec `minisign`, écrit `latest.json` (`scripts/release-updater.sh`) et publie la release d'un coup ; un workflow `update-e2e.yml` fait passer une 0.0.1 de test à une 0.0.2 sur les trois OS.

**Tech Stack:** GitHub Actions (`windows-2022`, `windows-latest`, `macos-latest` arm64, `macos-15-intel`), bundler Tauri 2.12 (NSIS, app, DMG, cible `universal-apple-darwin`), PowerShell 7 (`pwsh`), `tauri-plugin-updater` 2.x (features par défaut : `rustls-tls` avec `ring`, `system-proxy`, `zip` — l'archive macOS en a besoin), `minisign` (vérification en CI), `jq`.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-distribution-design.md` (§3 objectifs, §4 non- et anti-objectifs, §5 décisions, §6 réseau et capacité, §7 clé et secrets) · epics #21, #20, #19 · liés : #48, #153, #158.

## Global Constraints

- Règles du dépôt : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, IPC par `src/lib/ipc.ts`, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`, I/O bloquantes en `spawn_blocking`, aucun secret dans un `Debug`, un log ou une erreur).
- **Ni compte Apple, ni certificat Windows, ni Mac, ni PC Windows** : aucune étape n'en demande. macOS signé ad hoc (`signingIdentity: "-"`), Windows non signé. Tout ce qui se vérifie se vérifie en GitHub Actions ; ce qu'une CI ne voit pas va dans « Manual check (for a human with a Mac / Windows PC) » de la PR et dans `docs/notes/distribution-01-manual-check.md` (Task 16).
- Outils épinglés comme dans `ci.yml` / `release.yml` : `dtolnay/rust-toolchain@1.96.0`, Node 22 (`check-latest: true`), pnpm 10, `actions/checkout@v7`, `actions/setup-node@v7`, `pnpm/action-setup@v6`, `Swatinem/rust-cache@v2`, `actions/upload-artifact@v7`, `actions/download-artifact@v8`. **Aucune action tierce nouvelle** (pas de `tauri-action`).
- **Linux inchangé** : `ci.yml` garde ses jobs ; les paquets Linux, leurs noms et leurs tests de fumée ne changent pas. Aucun test n'est supprimé ni désactivé pour rendre une plateforme verte sans test équivalent pour elle ; un `#[cfg]` ajouté à un test dit pourquoi en commentaire.
- **Fichiers publiés** (noms exacts, vérifiés par `scripts/release-files.sh`) : `TableMax_<v>_amd64.deb`, `TableMax_<v>_amd64.AppImage`, `TableMax_<v>_x64-setup.exe`, `TableMax_<v>_universal.dmg`, `TableMax_<v>_universal.app.tar.gz` (Task 11), `latest.json` (Task 11), `SHA256SUMS`.
- Windows : NSIS seul, `installMode: "currentUser"`, x64, WebView2 par l'amorce téléchargée. macOS : cible `universal-apple-darwin`, `app` + `dmg`, `minimumSystemVersion: "13.3"`. Configuration par plateforme dans `src-tauri/tauri.windows.conf.json` / `src-tauri/tauri.macos.conf.json` (fusion JSON Merge Patch : un tableau, comme `app.windows`, est remplacé en entier).
- Données : identifiant `io.github.cemoche.tablemax` et service de trousseau `dev.tablemax.app` inchangés.
- **Réseau** : la seule requête hors des bases de l'utilisateur est celle des mises à jour (spec §6), faite par Rust ; CSP inchangée ; `src-tauri/capabilities/default.json` reste `["core:default"]` ; aucun paquet npm `@tauri-apps/plugin-*` nouveau ; endpoint unique `https://github.com/Cemoche/tablemax/releases/latest/download/latest.json` ; aucune option `dangerous*` dans la configuration commitée.
- **Clé de mise à jour** : jamais dans le dépôt, un log, un artefact ou un job de pull request ; secrets `TAURI_SIGNING_PRIVATE_KEY` et `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` dans l'environnement GitHub `release` seulement (règle : tags `v*`), lus par le seul job `publish`. `bundle.createUpdaterArtifacts` reste `false` dans tout fichier commité.
- rustls avec `ring` seulement : après tout ajout de crate, `grep -c aws-lc src-tauri/Cargo.lock` affiche `0` et `cargo tree --manifest-path src-tauri/Cargo.toml -i openssl-sys` ne trouve rien.
- Réglage `updateCheck` : `"ask"` (défaut) | `"auto"` | `"off"` ; un `settings.json` sans ce champ se lit `"ask"`.
- Workflows coûteux : `Portability` et `Update e2e` ne tournent que sur les pull requests qui touchent leurs chemins, et sur `workflow_dispatch`. Les runners macOS gratuits sont limités à 5 en parallèle.

## Review Focus

1. **La clé privée ne peut pas sortir** : seul `publish` (sur un tag, `environment: release`) lit les secrets ; aucun `run:` ne les affiche ; les jobs de PR signent avec une clé jetable → relecture du workflow + tests `sign_refuses_without_key`, `check_no_secrets_flags_updater_private_key` (Task 11) et le job `publish-dry-run` (Task 11).
2. **Une release ne publie jamais une mise à jour que l'app refuserait** : signatures vérifiées contre la clé publique commitée avant publication, manifeste complet, release publiée d'un coup après dépôt de tous les fichiers → tests `verify_rejects_foreign_key`, `manifest_lists_five_platform_keys`, `manifest_refuses_missing_signature` (Task 11), e2e (Tasks 14, 15).
3. **Rien ne part sans accord** : en `"ask"` et `"off"`, la vérification automatique ne fait aucun appel → tests `ask_and_off_never_check_automatically` avec une source factice qui compte les appels, `capabilities_stay_core_default`, `updater_config_is_https_only` (Task 12).
4. **Une mise à jour ne perd pas de travail** : avertissement si des modifications sont en attente, session sauvée avant l'installation, sortie programmée jamais retenue → tests `pending_changes_warned_before_restart`, `install_flushes_session_first` (Task 13), `programmatic_exit_is_never_deferred` (Task 7).
5. **macOS : ⌘W ferme l'onglet, ⌘Q sauve la session, le copier-coller marche** → tests `menu_spec_has_no_close_window_accelerator`, `menu_accelerators_never_shadow_a_mac_default`, `exit_requested_while_idle_closes_window_first` (Task 7) ; « Quitter » du Dock, un événement Apple et la fermeture de session passent par la même porte depuis #526 → tests `every_route_goes_through_the_same_gate` (`close_gate`), `tests/macos_terminate.rs` (AppKit réel, job macOS de Portability) ; la question elle-même reste une vérification manuelle (amendement du 2026-12-09, Task 9).
6. **Les corrections de portabilité n'affaiblissent pas Linux** : diff des tests relu ; chaque test gardé par `cfg` a sa contrepartie ou son commentaire (Tasks 2, 3).

## Ordre et parallélisme

| Task | Titre court | Taille | Dépend de | En parallèle avec (aucun fichier partagé) |
|---|---|---|---|---|
| 1 | CI de portabilité | M | — | — |
| 2 | Tests Rust sous Windows | M | 1 | — |
| 3 | Tests Rust sous macOS | M | 2 | 5, 6 |
| 4 | Agent SSH Windows / macOS | M | 3 | 5 à 15 |
| 5 | Build et fumée Windows | M | 2 | 3, 4, 7, 8 |
| 6 | Publication Windows | S | 5 | 3, 4, 7, 8 |
| 7 | Menu macOS et sortie | M | 3 | 4, 5, 6, 8 |
| 8 | Fenêtre macOS (#158) | M | 3, #153 mergée | 4, 5, 6, 7 |
| 9 | Build et fumée macOS | M | 6, 7, 8 | 4 |
| 10 | Publication macOS | S | 9 | 4 |
| 11 | Flux signé dans les releases | M | 10 + actions du propriétaire | 4 |
| 12 | Mises à jour : backend | M | 11 | 4 |
| 13 | Mises à jour : interface | M | 12, 7 | 4, 14, 15 |
| 14 | E2E mises à jour Linux | M | 12 | 4, 13 |
| 15 | E2E mises à jour Windows et macOS | M | 14 | 4, 13 |
| 16 | Documentation et vérifications manuelles | S | 4, 13, 15 | — |

Chaînes séquentielles et leur raison : 1 → 2 → 3 (mêmes tests Rust et même workflow) ; 5 → 6 → 9 → 10 → 11 (même `release.yml`, `release-files.sh`, README « Download ») ; 8 → 9 (même `tauri.macos.conf.json`) ; 7 → 13 (même `menu.rs`). Valeur livrée : après 6, une release a un paquet Windows ; après 10, un paquet macOS ; après 13, les mises à jour (une release qui contient 12 sans 13 est sans effet : `"ask"` sans interface ne vérifie jamais).

## Actions du propriétaire (prérequis de la Task 11)

Spec §7, à faire une fois avant la Task 11 (l'agent de la Task 11 passe l'issue en `status:blocked` tant que la clé publique n'est pas dans ses commentaires) :

1. `pnpm tauri signer generate -w ~/.tauri/tablemax-updater.key` (mot de passe fort) ; sauvegarder `~/.tauri/tablemax-updater.key`, `~/.tauri/tablemax-updater.key.pub` et le mot de passe dans un gestionnaire de mots de passe.
2. Environnement `release` réservé aux tags `v*` :
   `gh api -X PUT repos/Cemoche/tablemax/environments/release -F 'deployment_branch_policy[protected_branches]=false' -F 'deployment_branch_policy[custom_branch_policies]=true'`
   puis `gh api -X POST repos/Cemoche/tablemax/environments/release/deployment-branch-policies -f name='v*' -f type=tag`.
3. Secrets **de l'environnement** (pas du dépôt) :
   `gh secret set TAURI_SIGNING_PRIVATE_KEY --env release --repo Cemoche/tablemax < ~/.tauri/tablemax-updater.key`
   et `gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD --env release --repo Cemoche/tablemax` (valeur demandée sans écho) ; contrôle : `gh secret list --env release --repo Cemoche/tablemax`.
4. Coller le contenu de `~/.tauri/tablemax-updater.key.pub` (public) en commentaire de l'issue de la Task 11.
5. Recommandé : relecteur obligatoire `Cemoche` sur l'environnement `release`.

---

### Task 1: CI de portabilité — compilation Rust et tests frontend sous Windows et macOS

**Taille :** M · **Dépend de :** — · **Parallèle :** —

**Files:**
- Create: `.gitattributes`, `.github/workflows/portability.yml`
- Modify: `src-tauri/tests/persistence.rs` (`failed_queries_cleanup_keeps_the_connection` importe `std::os::unix::fs::PermissionsExt` sans `cfg`), tout autre fichier qu'une erreur de clippy Windows / macOS désigne, `src/lib/platform.test.ts`
- Test: `src/lib/platform.test.ts`

**Interfaces:**
- Produces : workflow `Portability`, déclenché par `pull_request` vers `main` avec filtre de chemins (`src/**`, `src-tauri/**`, `scripts/**`, `package.json`, `pnpm-lock.yaml`, `vite.config.ts`, `vitest.config.ts`, `tsconfig*.json`, `.gitattributes`, `.github/workflows/portability.yml`) et par `workflow_dispatch` ; `concurrency` comme `ci.yml` ; `permissions: contents: read`. Jobs :
  - `frontend-windows` (`windows-latest`) : `pnpm install --frozen-lockfile`, `pnpm test`, `pnpm exec tsc --noEmit` ;
  - `clippy` (matrice `windows-latest`, `macos-latest`) : toolchain 1.96.0 + clippy, `Swatinem/rust-cache@v2` (`workspaces: src-tauri`, clé par OS), `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`.
  - Les tests Rust arrivent aux Tasks 2 (job `rust-tests-windows`) et 3 (job `rust-tests-macos`), chacun dans son bloc.
- `.gitattributes` : `* text=auto eol=lf` ; `binary` pour `*.png`, `*.ico`, `*.icns`, `*.woff`, `*.woff2`, `*.tableplusconnection`.

- [ ] **Step 1: Tests qui échouent.** `platform.test.ts` : `jsdom_user_agent_is_not_an_os` — jsdom met `process.platform` dans son user agent (`Mozilla/5.0 (darwin) …`, `(win32)`) : `isMac("", ua)`, `isWindows("", ua)` et `isLinux("", ua)` restent faux pour ces chaînes, si bien qu'aucun test ne change de comportement selon l'OS du runner. Créer le workflow et le pousser : les jobs `clippy` échouent au moins sur `persistence.rs` sous Windows.
- [ ] **Step 2: Vérifier l'échec** — Run: `gh pr checks <pr>` → Expected: `clippy (windows-latest)` FAIL (`std::os::unix` introuvable) ; noter dans la PR la liste complète des erreurs des deux OS.
- [ ] **Step 3: Implémenter.** `.gitattributes`, puis `git add --renormalize .` (doit ne rien changer : l'index est déjà en LF). Corriger chaque erreur de compilation par un `#[cfg(unix)]` ou `#[cfg(windows)]` placé au plus près, ou par du code portable. Les échecs de vitest sous Windows (chemins, CRLF, lecture de fichiers dans `focusRing.test.ts`, `readmeShortcuts.test.ts`, `scripts/plan-to-issues.test.mjs`…) se corrigent ici ; un délai de 5 s dépassé est le flake connu #58 (relancer une fois).
- [ ] **Step 4: Vérifier** — Run: `gh pr checks <pr> --watch` → Expected: `Portability` vert sur les trois jobs, `CI` (Linux) vert ; en local `pnpm test && pnpm lint` PASS ; `git ls-files --eol | grep -v -e 'i/lf' -e 'i/-text'` → rien.
- [ ] **Step 5: Commit** — `🔥 chore(ci): Windows and macOS portability workflow, LF line endings`

---

### Task 2: Tests Rust sous Windows (Credential Manager, chemins, fichiers)

**Taille :** M · **Dépend de :** Task 1 · **Parallèle :** — (mêmes tests que la Task 3)

**Files:**
- Modify: `.github/workflows/portability.yml` (nouveau job `rust-tests-windows`), `src-tauri/src/secrets.rs` (tests), `src-tauri/tests/persistence.rs`, et les fichiers des tests qui échouent ; suspects connus : `src-tauri/src/migrate.rs` (chemins réécrits en chaînes), `src-tauri/src/store.rs` (`tolerate_no_chmod`, `chmod_refused_by_the_file_system_is_tolerated`), `src-tauri/src/ssh/config.rs` et `src-tauri/src/ssh/target.rs` (maison `/home/u`, `canonicalize` qui rend `\\?\C:\…`), `src-tauri/src/saved_queries.rs` (`canonicalize`), `src-tauri/src/import/mod.rs`, `src-tauri/tests/sqlite_driver.rs` (`/nonexistent/x.db`)
- Test: les mêmes

**Interfaces:**
- Produces : job `rust-tests-windows` (`windows-latest`) : `cargo test --manifest-path src-tauri/Cargo.toml --lib`, puis `--test sqlite_driver --test persistence --test tableplus_import --test safety`, puis le vrai trousseau : `cargo test --manifest-path src-tauri/Cargo.toml --lib secrets::tests -- --ignored`.
- Règle de correction : comportement portable d'abord ; un test qui protège un comportement propre à Unix (modes 0600 / 0700, `chmod` refusé) garde son `#[cfg(unix)]` et, si le comportement a un équivalent Windows, gagne un test `#[cfg(windows)]` ; sous Windows, la confidentialité des fichiers vient des ACL du profil (spec §5, décision 5), sans code d'ACL.

- [ ] **Step 1: Tests qui échouent.** Ajouter le job ; ajouter `secrets::tests::keyring_oversized_secret_is_a_clear_error` (ignoré, vrai trousseau : un secret de 4 096 caractères est soit relu à l'identique, soit refusé par une `ErrorKind::Secret` dont le message ne contient pas la valeur — le Credential Manager limite un secret à 2 560 octets) ; ajouter la variante Windows de `failed_queries_cleanup_keeps_the_connection` (un fichier du dossier `queries` tenu ouvert empêche sa suppression ; mêmes assertions que la variante Unix).
- [ ] **Step 2: Vérifier l'échec** — Run: `gh pr checks <pr>` → Expected: `rust-tests-windows` FAIL ; la liste des tests en échec et leur cause va dans la PR.
- [ ] **Step 3: Implémenter.** Corriger chaque échec selon la règle ci-dessus (chemins comparés comme `Path`, pas comme chaînes ; `\\?\` retiré avant affichage ou comparaison ; erreurs d'OS Windows reconnues par `io::ErrorKind`, pas par code `errno`).
- [ ] **Step 4: Vérifier** — Run: `gh pr checks <pr> --watch` → Expected: `rust-tests-windows` vert (dont `keyring_roundtrip_real_os_store` contre le Credential Manager), `CI` vert ; en local `pnpm lint` et `~/.cache/tablemax/bin/tmx-rust-test` (= `pnpm test:rust`) PASS.
- [ ] **Step 5: Commit** — `🐛 fix(portability): Rust tests pass on Windows, real Credential Manager round trip`

---

### Task 3: Tests Rust sous macOS (Keychain, APFS, `/private/var`)

**Taille :** M · **Dépend de :** Task 2 · **Parallèle :** Tasks 5, 6

**Files:**
- Modify: `.github/workflows/portability.yml` (nouveau job `rust-tests-macos`), les fichiers des tests qui échouent ; suspects connus : tests qui comparent un chemin de `tempfile` à un chemin canonique (`/var/…` contre `/private/var/…`) dans `src-tauri/src/ssh/config.rs` (`Include`) et `src-tauri/src/saved_queries.rs`, tests qui créent deux noms ne différant que par la casse hors du bloc déjà réservé à Linux dans `src-tauri/tests/persistence.rs`
- Test: les mêmes

**Interfaces:**
- Produces : job `rust-tests-macos` (`macos-latest`) : mêmes commandes que `rust-tests-windows` ; avant les tests ignorés du trousseau, une étape crée et déverrouille un trousseau par défaut de CI si celui de session est verrouillé (`security create-keychain -p ci tmx-ci.keychain`, `security default-keychain -s tmx-ci.keychain`, `security unlock-keychain -p ci tmx-ci.keychain`, `security set-keychain-settings -t 3600 tmx-ci.keychain`) ; le mot de passe `ci` est un faux documenté dans le workflow.
- Même règle de correction que la Task 2.

- [ ] **Step 1: Tests qui échouent.** Ajouter le job ; il lance aussi `keyring_oversized_secret_is_a_clear_error` (Task 2) contre le Keychain.
- [ ] **Step 2: Vérifier l'échec** — Run: `gh pr checks <pr>` → Expected: `rust-tests-macos` FAIL (ou vert du premier coup : le dire dans la PR) ; liste des échecs dans la PR.
- [ ] **Step 3: Implémenter.** Comparer des chemins canonicalisés des deux côtés ; les tests de casse vérifient le comportement attendu sur un système de fichiers insensible à la casse (pas d'écrasement silencieux) au lieu d'être réservés à Linux.
- [ ] **Step 4: Vérifier** — Run: `gh pr checks <pr> --watch` → Expected: `rust-tests-macos` vert (dont `keyring_roundtrip_real_os_store` contre le Keychain), `rust-tests-windows` et `CI` verts ; en local `pnpm lint` et `tmx-rust-test` PASS.
- [ ] **Step 5: Commit** — `🐛 fix(portability): Rust tests pass on macOS, real Keychain round trip`

---

### Task 4: Agent SSH sous Windows (OpenSSH, Pageant) et macOS, testé avec un vrai agent

**Taille :** M · **Dépend de :** Task 3 · **Parallèle :** Tasks 5 à 15

**Files:**
- Create: `src-tauri/src/ssh/agent.rs`, `src-tauri/tests/ssh_agent_local.rs`
- Modify: `src-tauri/src/ssh/mod.rs`, `src-tauri/src/ssh/tunnel.rs` (`connect_agent` déplacé dans `agent.rs`), `.github/workflows/portability.yml` (nouveau job `ssh-agent`)
- Test: `src-tauri/src/ssh/agent.rs` (tests), `src-tauri/tests/ssh_agent_local.rs`

**Interfaces:**
- Produces (`ssh/agent.rs`) :
  - `pub enum AgentOs { Unix, Windows }` ; `pub enum AgentEndpoint { UnixSocket(PathBuf), NamedPipe(String), Pageant }` ;
  - `pub fn agent_endpoints(os: AgentOs, ssh_auth_sock: Option<&OsStr>) -> Vec<AgentEndpoint>` — Unix : `[UnixSocket(sock)]` si la variable est non vide, sinon `[]` ; Windows : `NamedPipe(sock)` si elle commence par `\\.\pipe\` (une valeur de style Unix venue de Git Bash ou Cygwin est ignorée), puis `NamedPipe(r"\\.\pipe\openssh-ssh-agent")`, puis `Pageant` ;
  - `pub async fn connect_agent() -> AppResult<DynAgent>` : essaie dans l'ordre (`AgentClient::connect_uds`, `connect_named_pipe`, `connect_pageant`), le premier qui répond gagne ; sinon `ErrorKind::Auth`, `"ssh agent not available (tried: SSH_AUTH_SOCK, OpenSSH agent, Pageant)"` (seulement les essais de l'OS) ;
  - `pub async fn agent_identity_comments() -> AppResult<Vec<String>>` (commentaires des clés de l'agent, pour le test et une future interface).
- Produces (CI) : job `ssh-agent` (matrice `windows-latest`, `macos-latest`) : Windows `Set-Service ssh-agent -StartupType Manual; Start-Service ssh-agent`, macOS `eval "$(ssh-agent -s)"` exporté dans `$GITHUB_ENV` ; `ssh-keygen -t ed25519 -N "" -C tablemax-ci` dans `$RUNNER_TEMP`, `ssh-add`, puis `TABLEMAX_TEST_AGENT_KEY_COMMENT=tablemax-ci cargo test --manifest-path src-tauri/Cargo.toml --test ssh_agent_local -- --ignored`.

- [ ] **Step 1: Tests qui échouent.** Unitaires (tournent partout) : `unix_uses_ssh_auth_sock_only`, `windows_order_env_openssh_pageant`, `windows_ignores_unix_style_sock`, `empty_sock_is_absent`, `unavailable_message_lists_tries`. Intégration (ignoré) : `local_agent_lists_identities` (le commentaire `TABLEMAX_TEST_AGENT_KEY_COMMENT` est dans `agent_identity_comments()`).
- [ ] **Step 2: Vérifier l'échec** — Run: `~/.cache/tablemax/bin/tmx cargo test --manifest-path src-tauri/Cargo.toml --lib ssh::agent` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Le test Linux existant de l'agent (`tests/ssh_tunnel.rs`, `agent_auth_reaches_postgres`) reste inchangé et vert. Pageant n'a pas de test en CI (pas de PuTTY sur les runners) : l'ordre est couvert par `windows_order_env_openssh_pageant`, l'essai réel va dans la vérification manuelle (Task 16).
- [ ] **Step 4: Vérifier** — Run: `~/.cache/tablemax/bin/tmx cargo test --manifest-path src-tauri/Cargo.toml --lib && pnpm lint && tmx-rust-test`, puis `gh pr checks <pr> --watch` → Expected: PASS, job `ssh-agent` vert sur les deux OS.
- [ ] **Step 5: Commit** — `✨ feat(ssh): agent on Windows (OpenSSH pipe, Pageant) and macOS, tested with a real agent`

---

### Task 5: Installateur Windows (NSIS) construit et testé en CI

**Taille :** M · **Dépend de :** Task 2 · **Parallèle :** Tasks 3, 4, 7, 8

**Files:**
- Create: `src-tauri/tauri.windows.conf.json`, `scripts/release-smoke-windows.ps1`
- Modify: `.github/workflows/release.yml` (jobs `build-windows`, `smoke-windows` ; chemins du déclencheur `pull_request` : `src-tauri/tauri.*.conf.json`, `scripts/release-*`)

**Interfaces:**
- Produces :
  - `tauri.windows.conf.json` : `{"bundle": {"targets": ["nsis"], "windows": {"nsis": {"installMode": "currentUser", "languages": ["English"], "displayLanguageSelector": false}, "webviewInstallMode": {"type": "downloadBootstrapper", "silent": true}}}}`.
  - `build-windows` (`windows-latest`) : `pnpm install --frozen-lockfile`, `pnpm tauri build` (la configuration Windows est fusionnée d'elle-même) ; vérifie que `src-tauri/target/release/tablemax.exe` ne dépend pas de `VCRUNTIME140.dll` / `MSVCP140.dll` (`dumpbin /dependents`, trouvé par `vswhere`) ; artefact `tablemax-windows` = `TableMax_<v>_x64-setup.exe`.
  - `pwsh scripts/release-smoke-windows.ps1 -Installer <exe> -Version <v> [-Seconds 20] [-Screenshot <png>]` : lignes `ok` / `FAIL` comme `release-smoke.sh`, code de sortie 0 / 1. Étapes : installation silencieuse (`/S`, attendue) ; clé `HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\TableMax` avec `DisplayVersion` = `<v>` ; exécutable trouvé par `InstallLocation` de cette clé (pas de chemin écrit en dur) ; lancement ; fenêtre principale de titre `TableMax` en moins de 30 s ; processus vivant après `-Seconds` ; capture d'écran ; `CloseMainWindow()` → sortie en moins de 10 s (fermeture par `close_gate`) ; `%APPDATA%\io.github.cemoche.tablemax\app.db` existe ; désinstallation silencieuse ; exécutable disparu. Version de WebView2 notée dans le log.
  - `smoke-windows` (matrice `windows-2022`, `windows-2025`) : télécharge l'artefact, lance le script, dépose la capture en artefact (`if: always()`), puis lance le script sur un faux installateur (fichier vide renommé) avec `continue-on-error: true` et exige `steps.<id>.outcome == 'failure'` (le test de fumée sait échouer).
  - `publish` ne change pas dans cette tâche (Task 6).

- [ ] **Step 1: Tests qui échouent.** Écrire le script et l'étape « faux installateur » d'abord, sans `build-windows` : le job doit échouer sur le vrai installateur absent et réussir l'étape négative.
- [ ] **Step 2: Vérifier l'échec** — Run: `gh pr checks <pr>` → Expected: `smoke-windows` FAIL (pas d'installateur), étape négative en échec attendu.
- [ ] **Step 3: Implémenter.** Ajouter `build-windows`, brancher `smoke-windows` dessus. Une fois, dans la PR : construire avec `--config '{"version":"9.9.9-beta.1"}'` pour vérifier qu'une version de prerelease passe le bundler NSIS (noter le résultat ; ne pas garder l'étape).
- [ ] **Step 4: Vérifier** — Run: `gh pr checks <pr> --watch` → Expected: `Release` vert (Linux inchangé, `build-windows`, `smoke-windows` × 2) ; artefacts : installateur et deux captures (les regarder, les joindre à la PR) ; `bash scripts/test-release-scripts.sh` PASS.
- [ ] **Step 5: Commit** — `✨ feat(release): Windows NSIS installer built and smoke-tested in CI`

---

### Task 6: Publication Windows — release, README, skill `/release`

**Taille :** S · **Dépend de :** Task 5 · **Parallèle :** Tasks 3, 4, 7, 8

**Files:**
- Modify: `.github/workflows/release.yml` (`publish` : `needs` ajoute `smoke-windows`, télécharge `tablemax-windows`, notes de release), `scripts/release-files.sh`, `scripts/test-release-scripts.sh`, `README.md` (« Download » devient multi-OS : section Windows), `.claude/skills/release/SKILL.md` (fichiers attendus, étape 8)

**Interfaces:**
- Produces :
  - `release-files.sh` : exactement un `.deb`, un `.AppImage`, un `*_x64-setup.exe`, et `SHA256SUMS` s'il est là ; tout autre fichier refusé (comme aujourd'hui).
  - Notes de release : ligne Windows (« download `TableMax_<v>_x64-setup.exe`, SmartScreen: More info → Run anyway ») ; la phrase « Windows and macOS builds are not available yet » devient « macOS: not available yet (#20) ».
  - README « Download » : Windows 10 (1809+) / 11 x64 ; installation par utilisateur sans droits administrateur ; SmartScreen et l'avertissement possible du navigateur (« Keep ») ; où sont les données (`%APPDATA%\io.github.cemoche.tablemax`) et les mots de passe (Gestionnaire d'identification, entrées du service `dev.tablemax.app`, à supprimer à la main après désinstallation) ; vérifier le fichier (`Get-FileHash` contre `SHA256SUMS`).

- [ ] **Step 1: Tests qui échouent.** `test-release-scripts.sh` : `release-files: one setup.exe is listed`, `two setup.exe are refused`, `a stray .msi is refused`, `missing setup.exe is refused`.
- [ ] **Step 2: Vérifier l'échec** — Run: `bash scripts/test-release-scripts.sh` → Expected: FAIL sur les nouveaux cas.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `bash scripts/test-release-scripts.sh && bash scripts/check-no-secrets.sh`, puis `gh pr checks <pr> --watch` → Expected: PASS, `Release` vert (jusqu'aux tests de fumée ; `publish` ne tourne que sur un tag).
- [ ] **Step 5: Commit** — `✨ feat(release): publish the Windows installer with the Linux packages`

---

### Task 7: Menu macOS, ⌘W et ⌘Q qui sauvent la session

**Taille :** M · **Dépend de :** Task 3 · **Parallèle :** Tasks 4, 5, 6, 8

**Files:**
- Create: `src-tauri/src/menu.rs`, `src/lib/macos-menu.json`, `src/lib/macosMenu.test.ts`
- Modify: `src-tauri/src/lib.rs` (menu sous macOS, `Builder::build` + `App::run` pour traiter `RunEvent::ExitRequested`, `on_menu_event`), `src-tauri/src/close_gate.rs`, `src/App.tsx` (événement `menu-action`), `src/lib/strings.ts` (`strings.menu` lu depuis `macos-menu.json`)
- Test: `src-tauri/src/menu.rs` (tests), `src-tauri/src/close_gate.rs` (tests), `src/lib/macosMenu.test.ts`, `src/App.settings.test.tsx`

**Interfaces:**
- Produces :
  - `src/lib/macos-menu.json` : `labels` (`about`, `settings`, `hide`, `hideOthers`, `showAll`, `quit`, `edit`, `undo`, `redo`, `cut`, `copy`, `paste`, `selectAll`, `window`, `minimize`, `zoom` ; textes anglais « About TableMax », « Settings… », « Quit TableMax »…) et `accelerators` : les combinaisons prises par le menu au format du keymap (`Mod+Q`, `Mod+H`, `Mod+Alt+H`, `Mod+Z`, `Mod+Shift+Z`, `Mod+X`, `Mod+C`, `Mod+V`, `Mod+A`, `Mod+M`).
  - `menu.rs` : `pub enum MenuItemSpec { Predefined(Predefined), Custom { id: &'static str, label: String }, Separator }`, `pub struct SubmenuSpec { label: String, items: Vec<MenuItemSpec> }`, `pub fn macos_menu_spec(labels: &MenuLabels) -> Vec<SubmenuSpec>` (données, compilées et testées sur tous les OS ; libellés lus par `include_str!("../../src/lib/macos-menu.json")`) ; `#[cfg(target_os = "macos")] pub fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>>`. Menus : TableMax (About avec métadonnées, Settings… → `settings.open`, Hide, Hide Others, Show All, Quit), Edit (Undo, Redo, Cut, Copy, Paste, Select All), Window (Minimize, Zoom). Aucun « Close Window ». Les éléments `Custom` n'ont pas d'accélérateur.
  - Événement `menu-action` `{ id: string }` ; le frontend exécute l'action de la palette du même id (ici `settings.open`).
  - `close_gate.rs` : `pub enum ExitDecision { Allow, CloseWindowFirst }` et `pub fn on_exit_requested(&self, code: Option<i32>) -> ExitDecision` — `code` présent (sortie programmée, `restart`) → `Allow` ; phase `Allowed` → `Allow` ; sinon `CloseWindowFirst` : le gestionnaire appelle `api.prevent_exit()` puis ferme la fenêtre principale, ce qui passe par `CloseRequested`, la sauvegarde de la session et la fermeture ; la dernière fenêtre fermée redemande la sortie, alors permise. Linux et Windows : même code, sans effet visible.

- [ ] **Step 1: Tests qui échouent.** Rust : `menu_spec_has_no_close_window_accelerator`, `menu_spec_edit_items_present`, `menu_spec_matches_fixture` (accélérateurs des éléments prédéfinis = `accelerators` du JSON), `exit_requested_while_idle_closes_window_first`, `programmatic_exit_is_never_deferred`, `exit_after_flush_is_allowed`. TS : `menu_accelerators_never_shadow_a_mac_default` (pour chaque action du registre, `defaultShortcut(id, true)` et ses alternates macOS ne sont pas dans `accelerators`), `menu_action_settings_opens_settings`.
- [ ] **Step 2: Vérifier l'échec** — Run: `~/.cache/tablemax/bin/tmx cargo test --manifest-path src-tauri/Cargo.toml --lib menu close_gate && ~/.cache/tablemax/bin/tmx pnpm exec vitest run src/lib/macosMenu src/App.settings --maxWorkers=2` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** `clippy (macos-latest)` de `Portability` compile le code `cfg(target_os = "macos")`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && tmx-rust-test`, puis `gh pr checks <pr> --watch` → Expected: PASS, `Portability` vert. La PR liste la vérification manuelle pour un humain avec un Mac (⌘W ferme l'onglet, ⌘Q avec un onglet de requête ouvert puis relance : l'onglet revient, ⌘C / ⌘V dans un champ, l'éditeur et la grille, ⌘Z dans l'éditeur, « Settings… » du menu).
- [ ] **Step 5: Commit** — `✨ feat(macos): app menu without Close Window, Quit saves the session`

---

### Task 8: Fenêtre macOS — feux tricolores natifs et focus après un clic extérieur (#158)

**Taille :** M · **Dépend de :** Task 3, #153 mergée (chrome de fenêtre) · **Parallèle :** Tasks 4, 5, 6, 7

**Files:**
- Create: `src-tauri/tauri.macos.conf.json`
- Modify: `src-tauri/src/commands.rs` (`apply_window_settings`), `src/features/chrome/WindowControls.tsx`, `src/features/chrome/AppToolbar.tsx`, `src/features/sidebar/SidebarFooter.tsx` et/ou `src/features/sidebar/ContextMenu.tsx` (#158, point 14)
- Test: `src/features/chrome/WindowControls.test.tsx`, `src/features/chrome/AppToolbar.test.tsx`, `src/features/sidebar/SidebarFooter.test.tsx`, `src-tauri/src/commands.rs` (tests)

**Interfaces:**
- Produces :
  - `tauri.macos.conf.json` : `app.windows` = la fenêtre de `tauri.conf.json` **répétée en entier** (`title`, `width`, `height`, `minWidth`, `minHeight`) avec `decorations: true`, `titleBarStyle: "Overlay"`, `hiddenTitle: true`, `trafficLightPosition` (valeur choisie pour centrer les feux dans la barre d'outils de 38 px du §5.2 de la spec de refonte ; la noter).
  - `WindowControls` ne rend rien sur macOS ; `AppToolbar` réserve à gauche la place des feux sur macOS, sauf en plein écran ; le glisser de la barre reste `window_start_drag`.
  - `apply_window_settings` : sur macOS, `use_system_title_bar` → `set_title_bar_style(TitleBarStyle::Visible)` (barre de titre standard) au lieu de `set_decorations(true)`.
  - #158 point 14 : un clic hors du menu ⌄ de la barre latérale ne rend pas d'abord le focus à la ligne de l'arbre quand WebKit ne focalise pas le bouton cliqué ; le clic extérieur est traité explicitement.

- [ ] **Step 1: Tests qui échouent.** `no_custom_window_buttons_on_macos`, `toolbar_reserves_traffic_light_space_on_macos` (et pas en plein écran ni hors macOS), `outside_press_focus_follows_the_pressed_control` (WebKit simulé : le bouton pressé ne prend pas le focus), Rust `macos_window_config_repeats_base_fields` (lit les deux JSON, compare `title`, tailles et tailles minimales).
- [ ] **Step 2: Vérifier l'échec** — Run: `~/.cache/tablemax/bin/tmx pnpm exec vitest run src/features/chrome src/features/sidebar --maxWorkers=2 && ~/.cache/tablemax/bin/tmx cargo test --manifest-path src-tauri/Cargo.toml --lib macos_window` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint`, puis `gh pr checks <pr> --watch` → Expected: PASS, `Portability` vert. La PR ferme aussi #158 (`Closes #158` en plus de l'issue de la tâche) ; vérification manuelle pour un humain avec un Mac (feux alignés, barre déplaçable, double-clic = zoom, plein écran, réglage « Use system title bar ») ; la capture de la Task 9 la montre en CI.
- [ ] **Step 5: Commit** — `✨ feat(macos): native traffic lights in the toolbar (#158)`

---

### Task 9: App macOS universelle (DMG, signature ad hoc) construite et testée en CI

**Taille :** M · **Dépend de :** Tasks 6, 7, 8 · **Parallèle :** Task 4

> **Amendement du 2026-12-09 (PR #517, puis #526).** Avant #526, le `quit` AppleScript de ce test de fumée ne passait pas par `close_gate` : c'est un `terminate:` natif, comme « Quitter » du Dock et la fermeture ou l'extinction de la session, et tao (0.37.1, encore 0.38.0) n'a pas de `applicationShouldTerminate:` (le processus sortait par `RunEvent::Exit` sans `RunEvent::ExitRequested`). **Depuis #526** (`src-tauri/src/terminate.rs`, `terminate/macos.rs`), l'app ajoute cette méthode au délégué de tao : le `quit` AppleScript passe par la même porte que ⌘Q (chaque page reçoit `session-flush-requested` avec `quitting: true`, `NSTerminateLater` pendant ce temps, fin par `applicationWillTerminate:` quand la dernière fenêtre est fermée ; « annuler » à la première question ou après 5 s). Ce que la sortie par AppleScript du test de fumée prouve alors : l'app se termine en moins de 10 s en passant par la porte ; si le script garde le stderr du binaire, l'absence de la ligne `closed by the fallback` prouve en plus que la page a répondu. Ce qu'elle ne prouve pas : la question sur les modifications en attente (une app neuve n'en a pas) ; elle reste dans `docs/notes/distribution-01-manual-check.md` (section #526).

**Files:**
- Create: `scripts/release-smoke-macos.sh`
- Modify: `src-tauri/tauri.macos.conf.json` (ajout de `bundle`), `.github/workflows/release.yml` (jobs `build-macos`, `smoke-macos`)

**Interfaces:**
- Produces :
  - `tauri.macos.conf.json` gagne `"bundle": {"targets": ["app", "dmg"], "macOS": {"signingIdentity": "-", "minimumSystemVersion": "13.3"}}`.
  - `build-macos` (`macos-latest`) : toolchain avec `targets: aarch64-apple-darwin,x86_64-apple-darwin`, cache par cible, `pnpm tauri build --target universal-apple-darwin` ; artefact `tablemax-macos` = `src-tauri/target/universal-apple-darwin/release/bundle/dmg/TableMax_<v>_universal.dmg`.
  - `bash scripts/release-smoke-macos.sh <dmg> <version> [seconds] [screenshot.png]` (lignes `ok` / `FAIL`) : `hdiutil attach -nobrowse -readonly`, copie de `TableMax.app` dans `$RUNNER_TEMP`, détachement ; `codesign --verify --deep --strict` OK et `codesign -dv` dit `adhoc` ; `lipo -archs Contents/MacOS/tablemax` contient `x86_64` et `arm64` ; `minos` 13.3 pour les deux tranches (`vtool -show-build` ou `otool -l`) ; `otool -L` : aucune bibliothèque hors de `/System/Library` et `/usr/lib` ; `CFBundleShortVersionString` = `<version>` ; `xattr -dr com.apple.quarantine` réussit (la commande du README) ; `spctl --assess` noté (rejet attendu, pas une erreur) ; lancement, vivant après `seconds` ; `screencapture -x` ; `osascript -e 'tell application id "io.github.cemoche.tablemax" to quit'` → sortie en moins de 10 s ; `~/Library/Application Support/io.github.cemoche.tablemax/app.db` existe.
  - `smoke-macos` (matrice `macos-latest` arm64, `macos-15-intel` x86_64 ; si GitHub a retiré cette image, la remplacer par `arch -x86_64` sous Rosetta et le dire dans la PR) : script + captures en artefact + étape négative sur un faux DMG (`outcome == 'failure'` exigé).

- [ ] **Step 1: Tests qui échouent.** Script et étape négative d'abord, sans `build-macos`.
- [ ] **Step 2: Vérifier l'échec** — Run: `gh pr checks <pr>` → Expected: `smoke-macos` FAIL (pas de DMG), étape négative en échec attendu.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `gh pr checks <pr> --watch` → Expected: `Release` vert sur les trois OS ; captures arm64 et Intel jointes à la PR (feux tricolores visibles, interface rendue) ; la sortie par AppleScript prouve que l'app se termine sans blocage en passant par `close_gate` (#526), pas que la question s'affiche : voir l'amendement du 2026-12-09 en tête de la tâche.
- [ ] **Step 5: Commit** — `✨ feat(release): universal macOS app (ad-hoc signed DMG) built and smoke-tested in CI`

---

### Task 10: Publication macOS — release, README (Gatekeeper, trousseau), skill `/release`

**Taille :** S · **Dépend de :** Task 9 · **Parallèle :** Task 4

**Files:**
- Modify: `.github/workflows/release.yml` (`publish` : `needs` ajoute `smoke-macos`, télécharge `tablemax-macos`, notes de release), `scripts/release-files.sh`, `scripts/test-release-scripts.sh`, `README.md` (section macOS de « Download »), `.claude/skills/release/SKILL.md`

**Interfaces:**
- Produces :
  - `release-files.sh` : en plus, exactement un `*_universal.dmg`.
  - Notes de release : ligne macOS (DMG, ouvrir une première fois par Réglages Système), plus de mention « not available yet ».
  - README macOS : macOS 13.3+, Apple Silicon et Intel ; glisser dans Applications **avant** le premier lancement (sinon la mise à jour ne pourra pas remplacer l'app) ; premier lancement : message « Apple could not verify… » → Réglages Système → Confidentialité et sécurité → « Ouvrir quand même », ou `xattr -dr com.apple.quarantine /Applications/TableMax.app` ; « signé ad hoc, pas notarisé » dit tel quel ; mots de passe dans le trousseau, et la demande « TableMax veut utiliser… » qui revient après chaque mise à jour (« Toujours autoriser ») ; données dans `~/Library/Application Support/io.github.cemoche.tablemax/` ; `shasum -a 256 -c SHA256SUMS --ignore-missing`.

- [ ] **Step 1: Tests qui échouent.** `release-files: one universal dmg is listed`, `two dmg are refused`, `missing dmg is refused`.
- [ ] **Step 2: Vérifier l'échec** — Run: `bash scripts/test-release-scripts.sh` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `bash scripts/test-release-scripts.sh && bash scripts/check-no-secrets.sh`, puis `gh pr checks <pr> --watch` → Expected: PASS, `Release` vert.
- [ ] **Step 5: Commit** — `✨ feat(release): publish the macOS DMG with the Windows and Linux packages`

---

### Task 11: Flux de mises à jour signé dans les releases (clé, signatures, `latest.json`)

**Taille :** M · **Dépend de :** Task 10 et les « Actions du propriétaire » (clé publique postée sur l'issue) · **Parallèle :** Task 4

**Files:**
- Create: `scripts/release-updater.sh`
- Modify: `src-tauri/tauri.conf.json` (`plugins.updater`), `.github/workflows/release.yml` (`build-macos` : archive de mise à jour ; `publish` : environnement, signature, vérification, manifeste, publication en brouillon puis finale ; nouveau job `publish-dry-run` sur les PR), `.github/workflows/ci.yml` (job `hygiene` : `sudo apt-get install -y minisign`), `scripts/release-files.sh`, `scripts/test-release-scripts.sh`, `scripts/check-no-secrets.sh`, `README.md` (« Cutting a release »), `.claude/skills/release/SKILL.md`

**Interfaces:**
- Produces :
  - `tauri.conf.json` : `"plugins": {"updater": {"pubkey": "<clé publique du propriétaire>", "endpoints": ["https://github.com/Cemoche/tablemax/releases/latest/download/latest.json"], "windows": {"installMode": "passive"}}}` ; `bundle.createUpdaterArtifacts` absent (donc `false`). Le plugin n'est pas encore enregistré (Task 12) : cette section ne change rien à l'app.
  - `scripts/release-updater.sh` :
    - `app-tarball <TableMax.app> <out.tar.gz>` — archive gzip avec `TableMax.app/` à la racine, sans fichiers AppleDouble (`COPYFILE_DISABLE=1`) ;
    - `sign <file>...` — `pnpm tauri signer sign <file>` pour chacun (lit `TAURI_SIGNING_PRIVATE_KEY` et `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`), écrit `<file>.sig` ; sans clé : erreur qui nomme l'environnement `release` et le README, sans afficher aucune valeur ;
    - `verify <pubkey-base64> <file>...` — décode la clé et chaque `<file>.sig` (base64 d'une signature minisign) et lance `minisign -V` ; une ligne `ok` / `FAIL` par fichier ;
    - `notes <from-tag> <to-ref>` — texte brut, une ligne `- <titre>` par commit visible (types `feat`, `fix`, `perf`, `security`, scope hors `claude`, `ci`, `release`, `scripts`, `test`, `docs`, `deps`, `git` ; emoji et type retirés), sans tag précédent : tout `to-ref` ;
    - `manifest <version> <notes-file> <base-url> <dir>` — `latest.json` sur la sortie : `version`, `notes`, `pub_date` (RFC 3339 UTC), `platforms` = `linux-x86_64-appimage` (AppImage), `linux-x86_64-deb` (`.deb`), `windows-x86_64-nsis` (`_x64-setup.exe`), `darwin-aarch64` et `darwin-x86_64` (tous deux l'archive universelle), chacun `{ "url": "<base-url>/<nom>", "signature": "<contenu du .sig>" }` ; refuse un fichier ou un `.sig` manquant.
  - `build-macos` : `release-updater.sh app-tarball` → `TableMax_<v>_universal.app.tar.gz` dans l'artefact.
  - `publish` (tag seulement) : `environment: release` ; étape « updater signing key present » (échoue avec le lien vers README « Cutting a release » si les secrets manquent) ; `pnpm install --frozen-lockfile` ; `sign` sur l'AppImage, le `.deb`, l'installateur Windows et l'archive macOS ; `verify` avec `jq -r .plugins.updater.pubkey src-tauri/tauri.conf.json` (une clé privée qui ne correspond pas arrête tout) ; `notes` depuis le dernier tag stable ; `manifest` avec `https://github.com/Cemoche/tablemax/releases/download/v<version>` ; `SHA256SUMS` sur tous les fichiers publiés sauf lui-même ; `release-files.sh` ; `gh release create --draft …`, puis `gh release edit --draft=false` (et `--latest` pour une stable). Les `.sig` ne sont pas publiés (leur contenu est dans `latest.json`).
  - `publish-dry-run` (pull requests touchant le workflow ou les scripts de release, sans environnement) : clé jetable `pnpm tauri signer generate --ci -p "" -w "$RUNNER_TEMP/dry.key"`, signe les artefacts du run, vérifie avec la clé jetable, construit `latest.json`, **ne publie rien**.
  - `release-files.sh` : en plus, exactement un `*_universal.app.tar.gz` et au plus un `latest.json`.
  - `check-no-secrets.sh` : nouveau motif pour l'en-tête d'une clé privée de mise à jour (texte `rsign encrypted secret key`, en clair ou encodé en base64 comme dans les fichiers de `tauri signer`) ; aucun exemple littéral dans le dépôt (le test le fabrique à l'exécution).

- [ ] **Step 1: Tests qui échouent** (`test-release-scripts.sh`, clés minisign créées par le test, sans réseau) : `app_tarball_has_app_at_root`, `sign_refuses_without_key`, `verify_accepts_matching_key`, `verify_rejects_foreign_key`, `verify_rejects_tampered_file`, `manifest_lists_five_platform_keys`, `manifest_refuses_missing_signature`, `notes_keeps_user_visible_changes_only` (dépôt git de test), `release_files_accepts_tarball_and_manifest`, `check_no_secrets_flags_updater_private_key` (dépôt git de test avec une copie du script).
- [ ] **Step 2: Vérifier l'échec** — Run: `bash scripts/test-release-scripts.sh` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Clé publique : celle que le propriétaire a postée sur l'issue (jamais une clé générée par l'agent).
- [ ] **Step 4: Vérifier** — Run: `bash scripts/test-release-scripts.sh && bash scripts/check-no-secrets.sh`, puis `gh pr checks <pr> --watch` → Expected: PASS ; `Release` vert dont `publish-dry-run` (`latest.json` du run en artefact, relu dans la PR) ; `CI` vert (`hygiene` avec `minisign`). Après merge, la prochaine release publie `latest.json` : `curl -sL https://github.com/Cemoche/tablemax/releases/latest/download/latest.json | jq .version` donne sa version (étape ajoutée au skill `/release`).
- [ ] **Step 5: Commit** — `✨ feat(release): signed update feed (latest.json) published with each release`

---

### Task 12: Mises à jour — backend (plugin, politique, vérification, téléchargement, installation)

**Taille :** M · **Dépend de :** Task 11 · **Parallèle :** Task 4

**Files:**
- Create: `src-tauri/src/updates.rs`
- Modify: `src-tauri/Cargo.toml` (`tauri-plugin-updater = "2"`, features par défaut), `src-tauri/Cargo.lock`, `src-tauri/src/lib.rs` (plugin, état, tâche de vérification automatique, compteur de lancements), `src-tauri/src/settings.rs` (`update_check`), `src-tauri/src/commands.rs`, `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`, `src/stores/settings.ts` (valeur par défaut)
- Test: `src-tauri/src/updates.rs` (tests), `src-tauri/src/settings.rs` (tests), `src/lib/types.shape.test.ts`

**Interfaces:**
- Produces (Rust) :
  - `settings.rs` : `#[serde(rename_all = "camelCase")] pub enum UpdateCheck { #[default] Ask, Auto, Off }` ; `Settings.update_check: UpdateCheck` (absent du fichier → `Ask`).
  - `updates.rs` :
    - `pub struct UpdateState { launches: u32, last_check: Option<i64> /* ms */, skipped: Option<String> }` dans `<app_data_dir>/updates.json` (écriture atomique, 0600 sous Unix, fichier illisible → valeurs par défaut) ;
    - `pub fn auto_check_due(policy: UpdateCheck, last_check: Option<i64>, now: i64) -> bool` (`Auto` et plus de 24 h) ; `pub fn should_ask(policy: UpdateCheck, launches: u32) -> bool` (`Ask` et `launches >= 2`) ;
    - `#[serde(tag = "kind", rename_all = "camelCase")] pub enum InstallMode { InPlace, DownloadPage { url: String }, Unsupported { reason: String } }` et `pub fn install_mode(bundle: Option<tauri::utils::platform::BundleType>, exe: &Path, appimage: Option<&Path>, version: &str) -> InstallMode` : AppImage (fichier `$APPIMAGE` inscriptible), NSIS, app macOS hors `/AppTranslocation/` et hors `/Volumes/` → `InPlace` ; `.deb` → `DownloadPage` vers `https://github.com/Cemoche/tablemax/releases/tag/v<version>` (version validée semver, sinon `Unsupported`) ; build de développement, `.rpm`, MSI → `Unsupported` (raison lisible : « Move TableMax to the Applications folder to update it », « development build »…) ;
    - `#[async_trait] pub trait UpdateSource: Send + Sync { async fn check(&self) -> AppResult<Option<Available>>; async fn download(&self, progress: &(dyn Fn(u64, Option<u64>) + Sync)) -> AppResult<Vec<u8>>; fn install(&self, bytes: &[u8]) -> AppResult<()>; }`, `PluginSource` (au-dessus de `tauri_plugin_updater::UpdaterExt`), `FakeSource` dans les tests ;
    - `pub struct UpdateManager` (état géré) : mise à jour trouvée, octets téléchargés, tâche de téléchargement annulable.
  - Commandes : `update_status() -> UpdateStatus { policy, lastCheck: Option<i64>, askNow: bool, currentVersion: String }` ; `update_check(manual: bool) -> Option<UpdateInfo { version, currentVersion, date: Option<String>, notes: String, install: InstallMode }>` (une version sautée n'est annoncée qu'en manuel ; enregistre `last_check`) ; `update_download(onEvent: Channel<UpdateEvent>)` avec `UpdateEvent = progress { downloaded, total } | ready | failed { error: AppError } | cancelled` ; `update_cancel()` ; `update_install()` (`Invalid` sans téléchargement prêt ou hors `InPlace` ; installe puis `app.restart()` sous Linux et macOS, l'installateur ferme l'app sous Windows) ; `update_skip(version: String)`.
  - Tâche automatique : 15 s après le lancement puis toutes les heures, si `auto_check_due` → `check` → événement `update-available` (`UpdateInfo`) si la version est plus récente et pas sautée. Erreurs réseau des vérifications automatiques : journalisées (`eprintln!`), jamais affichées ; celles des vérifications manuelles : `ErrorKind::Connection`.
  - Aucun changement de `capabilities/default.json` ni de la CSP.
- Produces (TS) : types miroirs dans `types.ts` (`UpdateCheck`, `UpdateStatus`, `UpdateInfo`, `InstallMode`, `UpdateEvent`), `Settings.updateCheck`, fonctions de `ipc.ts` du même nom que les commandes.

- [ ] **Step 1: Tests qui échouent.** Rust : `due_only_when_auto_and_older_than_a_day`, `ask_and_off_never_check_automatically` (planificateur avec `FakeSource` : zéro appel en 48 h simulées avec `tokio::time::pause`), `ask_on_second_launch_only`, `skipped_version_is_not_announced_but_manual_check_shows_it`, `installability_by_bundle_type`, `translocated_or_dmg_app_cannot_update_in_place`, `deb_gets_a_semver_checked_download_page`, `state_file_round_trip_and_corrupt_file_resets`, `download_reports_progress_then_ready`, `cancel_drops_partial_download`, `install_without_download_is_invalid`, `settings_update_check_defaults_to_ask` (ancien `settings.json` sans le champ), `capabilities_stay_core_default` (lit `capabilities/default.json`), `updater_config_is_https_only` (lit `tauri.conf.json` : un endpoint, `https`, clé publique non vide, aucune clé `dangerous*`, `createUpdaterArtifacts` absent ou `false`). TS : formes dans `types.shape.test.ts`.
- [ ] **Step 2: Vérifier l'échec** — Run: `~/.cache/tablemax/bin/tmx cargo test --manifest-path src-tauri/Cargo.toml --lib updates settings && ~/.cache/tablemax/bin/tmx pnpm exec vitest run src/lib/types.shape --maxWorkers=2` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Puis `grep -c aws-lc src-tauri/Cargo.lock` → `0` et `cargo tree -i openssl-sys` vide (sinon `default-features = false` et seulement `rustls-tls`, `system-proxy`, `zip`).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && tmx-rust-test`, puis `gh pr checks <pr> --watch` → Expected: PASS ; `Portability` et `Release` verts (le `Cargo.toml` déclenche les builds des trois OS).
- [ ] **Step 5: Commit** — `✨ feat(updates): updater backend driven from Rust, opt-in automatic checks`

---

### Task 13: Mises à jour — interface (réglage, question du deuxième lancement, dialogue, palette, menu)

**Taille :** M · **Dépend de :** Tasks 12, 7 · **Parallèle :** Tasks 4, 14, 15

**Files:**
- Create: `src/features/updates/UpdateDialog.tsx`, `src/features/updates/UpdateQuestion.tsx`, `src/stores/updates.ts`
- Modify: `src/App.tsx` (montage, événements `update-available` et `menu-action` `updates.check`), `src/features/settings/SettingsDialog.tsx` (General → groupe « Updates »), `src/features/palette/actions.ts` (action `updates.check`), `src/stores/session.ts` (export d'un `flushSession()` réutilisé par la fermeture et l'installation), `src/lib/strings.ts`, `src/lib/macos-menu.json` et `src-tauri/src/menu.rs` (élément « Check for Updates… » → `updates.check`)
- Test: `src/features/updates/UpdateDialog.test.tsx`, `src/features/updates/UpdateQuestion.test.tsx`, `src/stores/updates.test.ts`, `src/features/settings/SettingsDialog.test.tsx`, `src/features/palette/actions.test.ts`, `src-tauri/src/menu.rs` (tests)

**Interfaces:**
- Consumes : commandes et types de la Task 12 ; `pendingChanges`, `queryRuns`, sessions SQL ouvertes (transactions) pour l'avertissement.
- Produces :
  - Réglages → General → « Updates » : case « Check for updates automatically » (`auto` cochée ; `off` ou `ask` décochée ; cocher ou décocher répond à la question), bouton « Check Now », « Last checked: <date> » / « Never ».
  - `UpdateQuestion` : quand `update_status().askNow`, une fois par session : « Check for updates automatically? » + une phrase sur ce qui est envoyé (un fichier public lu sur GitHub, rien sur vous ni vos bases) ; « Check Automatically » → `auto`, « Don't Check » → `off` ; Échap ferme sans répondre (redemandé au lancement suivant).
  - `UpdateDialog` : « A new version of TableMax is available », « TableMax <new> is available — you have <current>. », notes en texte brut défilables ; boutons « Skip This Version » (`update_skip`), « Remind Me Later », « Install Update » (`InPlace`) ou « Copy Download Link » (`DownloadPage`, texte du lien sélectionnable) ou la raison (`Unsupported`) ; progression avec « Cancel » ; puis « Restart to Update » : s'il y a des modifications en attente, une transaction ouverte ou une requête en cours, une confirmation (« N tabs have unsaved changes… ») ; puis `flushSession()`, puis `update_install()`. Erreur : message lisible, bouton « Try Again ».
  - Vérification manuelle (réglages, palette « Check for Updates… », menu macOS) : « TableMax <v> is the latest version. » ou le dialogue.
  - Toutes les chaînes dans `strings.ts` ; focus piégé et rendu au contrôle d'origine comme les autres dialogues (#42).

- [ ] **Step 1: Tests qui échouent** : `settings_updates_group_reflects_and_sets_policy`, `check_now_shows_up_to_date`, `question_shown_once_when_ask_now`, `question_buttons_set_policy`, `escape_keeps_ask_without_nagging`, `available_dialog_shows_versions_and_plain_text_notes` (des balises dans les notes s'affichent comme texte), `skip_and_remind_later`, `install_progress_then_restart`, `install_flushes_session_first` (ordre des appels `flushSession` puis `update_install`), `pending_changes_warned_before_restart`, `deb_offers_download_link_not_install`, `unsupported_shows_reason`, `palette_has_check_for_updates`, `update_available_event_opens_dialog` ; Rust `menu_spec_has_check_for_updates_without_accelerator`.
- [ ] **Step 2: Vérifier l'échec** — Run: `~/.cache/tablemax/bin/tmx pnpm exec vitest run src/features/updates src/stores/updates src/features/settings src/features/palette --maxWorkers=2` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && tmx-rust-test`, puis `gh pr checks <pr> --watch` → Expected: PASS. Vérification manuelle (Linux, `pnpm dev`, bundle de dev → mode `Unsupported`) : réglage, question forcée par un `updates.json` avec `launches: 2`, dialogue alimenté par une vérification manuelle ; captures sombre et clair.
- [ ] **Step 5: Commit** — `✨ feat(updates): update setting, first-run question and update dialog`

---

### Task 14: Test de bout en bout des mises à jour en CI — Linux (AppImage)

**Taille :** M · **Dépend de :** Task 12 · **Parallèle :** Tasks 4, 13

**Files:**
- Create: `.github/workflows/update-e2e.yml`, `scripts/update-e2e.sh`
- Modify: `src-tauri/src/updates.rs` (crochet `#[cfg(debug_assertions)]`), `src-tauri/src/lib.rs` (appel du crochet), `.github/workflows/release.yml` (`build-linux` : la chaîne `TABLEMAX_UPDATE_E2E` est absente du binaire de release)

**Interfaces:**
- Produces :
  - Crochet (debug seulement) : si `TABLEMAX_UPDATE_E2E=1`, au lancement : ajoute `started <version>` à `<app_data_dir>/update-e2e.log`, puis vérifie (sans tenir compte de la politique), télécharge, installe et redémarre ; chaque erreur est écrite dans le même log (`error: …`).
  - `scripts/update-e2e.sh` :
    - `key <dir>` — paire de test (`pnpm tauri signer generate --ci -p "" -w <dir>/e2e.key`) ;
    - `build <version> <bundle> <out-dir> <pubkey-file>` — `pnpm tauri build --debug --bundles <bundle> --config <overlay>` avec l'overlay `{"version": …, "plugins": {"updater": {"pubkey": …, "endpoints": ["http://127.0.0.1:8765/latest.json"], "dangerousInsecureTransportProtocol": true}}}` écrit dans `$RUNNER_TEMP` (jamais commité), copie du paquet dans `<out-dir>` ;
    - `feed <version> <dir> <key-file>` — `release-updater.sh sign` (clé de test) et `release-updater.sh manifest` avec `http://127.0.0.1:8765` (mêmes scripts que la release) ;
    - `run-appimage <old.AppImage> <expected-version> <timeout>` — dans le conteneur `ubuntu:24.04` de `release-smoke.sh` (Xvfb, `HOME` vide), serveur `python3 -m http.server 8765` sur le flux, lance l'ancienne version avec `TABLEMAX_UPDATE_E2E=1`, attend `started <expected-version>` dans le log.
  - `update-e2e.yml` : `pull_request` (chemins : `src-tauri/src/updates.rs`, `src-tauri/Cargo.toml`, `src-tauri/tauri*.conf.json`, `scripts/release-updater.sh`, `scripts/update-e2e*`, le workflow) et `workflow_dispatch` ; job `linux` (`ubuntu-22.04` pour construire comme la release) : clé, builds 0.0.1 et 0.0.2 (le second ne recompile que le crate), flux, scénario positif (0.0.1 → `started 0.0.2` en moins de 180 s), scénario négatif (flux 0.0.2 signé par une autre clé → `error:` contenant `signature`, pas de `started 0.0.2`, l'app tourne encore).
  - Modèle : l'app de test du plugin (`tauri-apps/plugins-workspace`, `plugins/updater/tests/app-updater`).

- [ ] **Step 1: Tests qui échouent.** Écrire le workflow et le script avant le crochet : le scénario positif doit échouer (aucun `started` dans le log).
- [ ] **Step 2: Vérifier l'échec** — Run: `gh pr checks <pr>` → Expected: `Update e2e / linux` FAIL.
- [ ] **Step 3: Implémenter.** Crochet compilé seulement en debug ; dans `build-linux` de `release.yml` : `! grep -a -q TABLEMAX_UPDATE_E2E src-tauri/target/release/tablemax`.
- [ ] **Step 4: Vérifier** — Run: `pnpm lint && tmx-rust-test`, puis `gh pr checks <pr> --watch` → Expected: `Update e2e / linux` vert (deux scénarios), `Release` vert (contrôle de la chaîne absente).
- [ ] **Step 5: Commit** — `✅ test(updates): end-to-end AppImage update in CI with a local signed feed`

---

### Task 15: Test de bout en bout des mises à jour en CI — Windows (NSIS) et macOS (app)

**Taille :** M · **Dépend de :** Task 14 · **Parallèle :** Tasks 4, 13

**Files:**
- Create: `scripts/update-e2e.ps1`
- Modify: `.github/workflows/update-e2e.yml` (jobs `windows`, `macos`), `scripts/update-e2e.sh` (`run-macos`)

**Interfaces:**
- Produces :
  - `pwsh scripts/update-e2e.ps1 -Installer <old-setup.exe> -Expected <version> -TimeoutSeconds <n>` : installation silencieuse de l'ancienne version, serveur local du flux, lancement avec `TABLEMAX_UPDATE_E2E=1`, attente de `started <expected>` dans `%APPDATA%\io.github.cemoche.tablemax\update-e2e.log` ; `DisplayVersion` de la clé de désinstallation = `<expected>` ; si l'installateur passif ne relance pas l'app, le script la lance lui-même et la PR le note (comportement à documenter dans la Task 16).
  - `update-e2e.sh run-macos <old.app> <expected> <timeout>` : copie de l'app dans `$RUNNER_TEMP/Applications`, lancement avec la variable, attente du log, `CFBundleShortVersionString` de l'app remplacée = `<expected>`. Archive de l'ancienne et de la nouvelle version faite par `release-updater.sh app-tarball` (comme en release).
  - Jobs `windows` (`windows-latest`, bundle `nsis`) et `macos` (`macos-latest`, bundle `app`, cible native arm64 pour la vitesse) : clé, deux builds debug, flux, scénario positif ; scénario négatif sur macOS seulement.

- [ ] **Step 1: Tests qui échouent.** Jobs ajoutés avec le script : ils échouent tant que l'installation ou la relance ne marche pas (au premier essai, noter dans la PR ce qui a échoué).
- [ ] **Step 2: Vérifier l'échec** — Run: `gh pr checks <pr>` → Expected: au moins une étape rouge expliquée, ou vert du premier coup (le dire).
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `gh pr checks <pr> --watch` → Expected: `Update e2e` vert sur Linux, Windows et macOS.
- [ ] **Step 5: Commit** — `✅ test(updates): end-to-end NSIS and macOS app updates in CI`

---

### Task 16: Documentation, amendement de la spec v1 et vérifications manuelles

**Taille :** S · **Dépend de :** Tasks 4, 13, 15 · **Parallèle :** —

**Files:**
- Create: `docs/notes/distribution-01-manual-check.md`, `docs/notes/distribution-01-followups.md`
- Modify: `README.md` (« Updates » : ce qui part, quand, le réglage, le `.deb`, la première version à installer à la main, macOS et le trousseau ; agent SSH par OS ; « Runtime notes » par OS), `CLAUDE.md` (carte du dépôt : `portability.yml`, `update-e2e.yml`, `tauri.windows.conf.json`, `tauri.macos.conf.json`, nouveaux scripts ; règle de sécurité : « No remote content in the app; the only request outside the user's databases is the update check and download from GitHub Releases, made from Rust and only with the user's consent »), `src-tauri/CLAUDE.md` (modules `updates.rs`, `menu.rs`, `ssh/agent.rs` ; le plugin updater s'appelle depuis Rust, les capabilities restent `core:default`), `src/CLAUDE.md` (`macos-menu.json`, `features/updates`), `docs/superpowers/specs/2026-10-16-tablemax-design.md` (amendement daté du §4, texte du §6 de la spec de distribution), `docs/superpowers/specs/2026-12-08-tablemax-distribution-design.md` (statut, ce qui a été construit)
- Test: `src/lib/readmeShortcuts.test.ts` (reste vert)

**Interfaces:**
- Produces : `distribution-01-manual-check.md` en trois parties — « Linux (le propriétaire) » : mise à jour d'une AppImage réelle de la version N à N+1, `.deb` qui annonce la version ; « pour un humain avec un Mac » : Gatekeeper et « Ouvrir quand même », demande d'accès au trousseau après mise à jour, ⌘W / ⌘Q / ⌘C / ⌘V / ⌘Z, feux tricolores, plein écran, agent SSH de launchd, mise à jour réelle ; « pour un humain avec un PC Windows » : SmartScreen, installation sans droits administrateur, Credential Manager, agent OpenSSH et Pageant, AltGr dans l'éditeur, mise à jour réelle en mode passif. `distribution-01-followups.md` : ce que les tâches ont noté hors périmètre.

- [ ] **Step 1: Tests qui échouent.** Aucun test nouveau : les tests qui lisent la documentation (`readmeShortcuts.test.ts`) doivent rester verts.
- [ ] **Step 2: Vérifier l'échec** — sans objet (documentation).
- [ ] **Step 3: Écrire.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && bash scripts/check-no-secrets.sh` → Expected: PASS ; relecture : chaque phrase du README sur macOS et Windows correspond à ce que les tests de fumée vérifient ou à la liste manuelle.
- [ ] **Step 5: Commit** — `📝 docs(distribution): downloads for three OSes, updates, manual checks`
