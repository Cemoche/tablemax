# TableMax — Distribution : Windows, macOS et mises à jour automatiques

Date : 2026-12-08 · Statut : **construit** (étape 1, plan `…-distribution-01.md`, Tasks 1 à 16 ; voir « Ce qui a été construit » à la fin ; vérifications manuelles : `docs/notes/distribution-01-manual-check.md`) · Epics : #21 (Windows), #20 (macOS), #19 (mises à jour) ·
Spec parente : `2026-10-16-tablemax-design.md` (§3 « mise à jour automatique, packaging
macOS/Windows » prévus plus tard, §4 anti-objectifs, §5 « code portable ») · Liés : #48 (AppImage
portable, outillage épinglé), #158 (finitions macOS), #153 (chrome de fenêtre) · Plan :
`docs/superpowers/plans/2026-12-08-tablemax-distribution-01.md`.

## 1. Intention et pourquoi

TableMax n'existe aujourd'hui que pour Linux x86_64 (`.deb` et AppImage, construits sur Ubuntu
22.04 par `.github/workflows/release.yml`). Le code a été écrit pour rester portable
(`#[cfg(unix)]` / `#[cfg(windows)]` dans `ssh/tunnel.rs`, `store.rs`, `saved_queries.rs` ;
`src/lib/platform.ts`, raccourcis `Mod` = ⌘ ou Ctrl, valeurs macOS du registre des raccourcis,
boutons de fenêtre Windows de #104 ; crate `keyring` 4 qui choisit le trousseau Keychain, Credential
Manager ou Secret Service), mais il n'a jamais été compilé ni lancé ailleurs que sous Linux.

- **Pourquoi** : la règle du propriétaire est « tout faire comme TablePlus (macOS) » ; TablePlus
  existe sur macOS, Windows et Linux et se met à jour tout seul. Un outil choisi pour ne plus
  dépendre de mises à jour payantes doit lui-même se mettre à jour sans effort, sinon les
  utilisateurs restent sur de vieilles versions — exactement le risque que le projet voulait
  éviter (spec v1 §1).
- **Contraintes de départ** (données par le propriétaire, non négociables dans cette étape) :
  dépôt public sur GitHub, donc runners GitHub Actions macOS et Windows gratuits ; **pas de compte
  Apple Developer, pas de certificat de signature Windows** ; **personne n'a de Mac ni de PC
  Windows** : tout se construit et se teste en CI (builds non signés ou signés « ad hoc »), et le
  README explique honnêtement Gatekeeper et SmartScreen.
- **Succès de l'étape 1** : un utilisateur Windows 10/11 ou macOS 13.3+ (Apple Silicon ou Intel)
  télécharge TableMax depuis la page Releases, l'installe en suivant le README malgré les
  avertissements attendus, se connecte à ses bases (mots de passe dans le trousseau de son OS,
  tunnel SSH avec son agent), et reçoit ensuite les versions suivantes par une mise à jour signée
  qu'il a acceptée — comme sous Linux avec l'AppImage. Chaque étape intermédiaire (CI verte, paquet
  Windows, paquet macOS) est publiable seule.

## 2. Feuille de route

| # | Étape | Contenu |
|---|---|---|
| 1 | **Windows, macOS, mises à jour** (ce document, plan `…-distribution-01.md`) | A. CI de portabilité verte (Rust et frontend sur runners Windows et macOS, trousseaux réels, agent SSH) ; B. installateur Windows NSIS x64, non signé, testé et publié ; C. app macOS universelle (arm64 + x86_64) en DMG, signature ad hoc, menu et fenêtre natifs, testée et publiée ; D. mises à jour signées depuis GitHub Releases (AppImage, Windows, macOS ; `.deb` : avis seulement), réglage pour les couper, test de bout en bout en CI. Détails §3. |
| 2 | **Signé et distribué** (quand le propriétaire a les comptes) | Developer ID Apple + notarisation (plus de blocage Gatekeeper, plus de nouvelle demande d'accès au trousseau à chaque mise à jour) ; signature Authenticode Windows (SignPath Foundation, gratuit pour l'open source, ou Azure Trusted Signing) ; manifestes winget, Homebrew cask, Scoop. |
| 3 | **Plus de plateformes et de canaux** | Windows ARM64, Linux arm64 ; dépôt apt signé (le `.deb` se met alors à jour par apt) et/ou Flatpak, `.rpm` ; canal bêta (`latest-beta.json`, réglage « Recevoir les bêtas ») ; MSI pour les déploiements gérés. |
| 4 | **Finitions natives** | Barre de menus macOS complète façon TablePlus, raccourcis du menu tirés du keymap en direct ; Dock et fenêtre fermée ≠ application quittée, avec plusieurs fenêtres (#18) ; Snap Layouts de Windows 11 sur notre bouton Agrandir ; Pageant testé en CI ; agents SSH tiers (1Password, Bitwarden) via `IdentityAgent`. |

## 3. Étape 1 : objectifs

### A. CI de portabilité (avant tout paquet)
- Nouveau workflow `Portability` sur les pull requests : **clippy `--all-targets -D warnings`
  et les tests Rust qui n'ont pas besoin de serveur** (`--lib`, `sqlite_driver`, `persistence`,
  `tableplus_import`, `safety`) sur `windows-latest` et `macos-latest` ; **vitest et `tsc`** sur
  `windows-latest`. Les tests d'intégration qui demandent la pile Docker (PostgreSQL, MySQL,
  MariaDB, MongoDB, sshd) restent sur Linux : les runners macOS n'ont pas Docker et ceux de
  Windows n'exécutent pas de conteneurs Linux.
- **Trousseaux réels** : le test ignoré `secrets::tests::keyring_roundtrip_real_os_store` tourne
  sous Windows (Credential Manager) et macOS (Keychain).
- **Fichiers et chemins** : fins de ligne LF partout (`.gitattributes`), chemins Windows
  (`\`, lettres de lecteur, `\\?\` de `canonicalize`), APFS insensible à la casse et
  `/var` → `/private/var` sous macOS, droits de fichiers (`#[cfg(unix)]` gardés, contrepartie
  Windows quand un test protège un comportement).
- **Agent SSH** : Windows essaie `SSH_AUTH_SOCK` (s'il désigne un tube nommé), puis l'agent
  OpenSSH (`\\.\pipe\openssh-ssh-agent`), puis Pageant ; macOS garde `SSH_AUTH_SOCK` (fourni par
  launchd). Testé en CI avec un vrai agent sur les deux systèmes.
- **Règle** : aucun test n'est supprimé ou désactivé pour rendre une plateforme verte sans test
  équivalent pour elle ; la CI Linux (`ci.yml`) ne change pas.

### B. Windows
- **Installateur NSIS** `TableMax_<version>_x64-setup.exe`, installation **par utilisateur**
  (`%LOCALAPPDATA%\TableMax`, sans droits administrateur), raccourci du menu Démarrer,
  désinstallation par « Applications installées ». WebView2 : déjà présent sur Windows 10 à jour
  et 11 ; sinon l'installateur télécharge l'amorce de Microsoft.
- **Non signé** : SmartScreen affiche « Windows a protégé votre ordinateur » ; le README montre
  « Informations complémentaires → Exécuter quand même ».
- Données : `%APPDATA%\io.github.cemoche.tablemax\` (connexions, `settings.json`, `known_hosts`,
  requêtes) ; mots de passe dans le Gestionnaire d'identification Windows (service
  `dev.tablemax.app`, inchangé).
- **Testé en CI** sur `windows-2022` et `windows-2025` : installation silencieuse, lancement,
  fenêtre « TableMax » présente, toujours vivante après 20 s, capture d'écran en artefact,
  fermeture propre (session écrite), `app.db` créé, désinstallation silencieuse ; l'exécutable
  ne dépend pas du redistribuable Visual C++.
- Publié dans la GitHub Release avec les paquets Linux.

### C. macOS
- **App universelle** (arm64 + x86_64) `TableMax.app` dans `TableMax_<version>_universal.dmg`,
  **signature ad hoc** (`signingIdentity: "-"`, sans laquelle Apple Silicon la déclare
  « endommagée »), macOS **13.3** minimum.
- **Gatekeeper** : sans notarisation, macOS 15 refuse la première ouverture ; le README montre
  « Réglages Système → Confidentialité et sécurité → Ouvrir quand même », ou
  `xattr -dr com.apple.quarantine /Applications/TableMax.app`.
- **Menu de l'application** (le nôtre, minimal) : TableMax (À propos, Réglages…, Masquer,
  Masquer les autres, Tout afficher, Quitter), Édition (Annuler, Rétablir, Couper, Copier,
  Coller, Tout sélectionner — sans lui, ⌘C / ⌘V ne marchent pas dans une WKWebView), Fenêtre
  (Réduire, Zoom). **Pas d'élément « Fermer la fenêtre » sur ⌘W** : ⌘W ferme l'onglet, comme
  dans TablePlus et comme le dit le keymap. **⌘Q passe par la sauvegarde de la session**, comme
  la fermeture de la fenêtre.
- **Fenêtre** (#158) : feux tricolores natifs à gauche (`titleBarStyle: Overlay`), la barre
  d'outils réserve leur place, nos boutons de fenêtre disparaissent sur macOS ; le réglage
  « Use system title bar » donne la barre de titre standard.
- Données : `~/Library/Application Support/io.github.cemoche.tablemax/` ; mots de passe dans le
  trousseau de session (Keychain). Avec une signature ad hoc, **macOS redemande l'accès à chaque
  mot de passe enregistré après chaque mise à jour** (« Toujours autoriser ») : dit dans le
  README, résolu à l'étape 2.
- **Testé en CI** sur `macos-latest` (arm64) et `macos-15-intel` (x86_64) : DMG monté, app
  copiée, signature ad hoc valide, deux architectures (`lipo`), `minos` 13.3, aucune bibliothèque
  hors du système, lancement, toujours vivante après 20 s, capture, **⌘Q simulé par AppleScript
  → sortie propre en moins de 10 s**, `app.db` créé.

### D. Mises à jour
- **Réglage** (Réglages → General → « Updates ») : « Check for updates automatically » (au plus
  une fois par 24 h, 15 s après le lancement) et un bouton « Check Now » avec la date de la
  dernière vérification. Valeur par défaut **« ask »** : au **deuxième lancement**, TableMax
  demande une fois « Check for updates automatically? » (« Check Automatically » / « Don't
  Check »), comme TablePlus (Sparkle) ; tant que l'utilisateur n'a pas répondu, aucune requête
  automatique ne part. La vérification manuelle (réglages, palette « Check for Updates… », menu
  macOS) marche toujours.
- **Mise à jour disponible** : dialogue « A new version of TableMax is available » — version
  nouvelle et actuelle, notes en **texte brut**, boutons « Skip This Version », « Remind Me
  Later », « Install Update ». Le téléchargement se fait en arrière-plan avec progression et
  annulation ; puis « Restart to Update » : si des modifications de grille sont en attente, une
  transaction est ouverte ou une requête tourne, un avertissement le dit avant ; la session est
  sauvée, la mise à jour s'installe, l'app redémarre (sous Windows l'installateur en mode
  « passive » ferme l'app et la relance).
- **Paquets qui se mettent à jour en place** : AppImage, installation Windows NSIS, app macOS.
  **`.deb`** : le dialogue annonce la version et dit de télécharger le nouveau `.deb` (bouton
  « Copy Download Link ») ; apt reste maître du paquet (dépôt apt à l'étape 3).
- **Sécurité** : chaque fichier de mise à jour est signé (minisign, via `tauri signer`) avec une
  clé dont la partie privée n'est ni dans le dépôt ni accessible aux jobs de pull request ; l'app
  ne l'installe que si la signature correspond à la clé publique compilée dedans. Pas de
  rétrogradation. Détails §6 et §7.
- **Testé de bout en bout en CI** : sur Linux (AppImage), Windows (NSIS) et macOS (app), une
  version 0.0.1 de test se met à jour vers une 0.0.2 servie localement, et refuse une 0.0.2
  signée par une autre clé.

## 4. Non-objectifs et anti-objectifs de l'étape 1

### Non-objectifs (étapes suivantes, §2)
- Signature Developer ID / notarisation Apple, Authenticode Windows, Mac App Store, Microsoft
  Store, winget / Homebrew / Scoop.
- MSI, Windows ARM64, Linux arm64, `.rpm`, Flatpak, dépôt apt ; mise à jour en place du `.deb`.
- Canal bêta, mises à jour différentielles, retour arrière d'une mise à jour, installation
  silencieuse sans clic de l'utilisateur.
- Notes de version en Markdown ou HTML rendus dans l'app.
- Barre de menus macOS complète, comportement du Dock, plusieurs fenêtres.

### Anti-objectifs (échec même si « ça marche »)
- La clé privée de mise à jour (ou son mot de passe) se retrouve dans le dépôt, un log, un
  artefact, ou devient lisible par un job de pull request.
- Une requête réseau part sans que l'utilisateur l'ait voulue (réglage « automatique » ou clic),
  ou contient autre chose qu'un `GET` d'un fichier public : pas d'identifiant de machine, pas de
  version dans l'URL, rien sur ses connexions ou ses données.
- Une mise à jour s'installe sans signature valide, ou fait descendre de version.
- Une mise à jour ou un redémarrage perd sans avertissement des modifications de grille en
  attente, une requête non sauvegardée ou la session.
- Une permission Tauri est ajoutée au webview, ou la CSP est assouplie, pour les mises à jour ou
  le menu.
- Une régression Linux : `ci.yml`, les paquets Linux et leurs tests restent identiques en
  comportement.
- Une étape du plan exige un Mac, un PC Windows, un compte Apple ou un certificat.
- Le README promet ce qui n'est pas vrai (« signé », « vérifié par Apple », « testé sur un vrai
  Mac »).

## 5. Décisions (prises sans le propriétaire, avec leur raison)

1. **Un seul document pour les trois epics, dans l'ordre CI → Windows → macOS → mises à jour.**
   Les trois partagent le workflow de release et ses scripts ; l'ordre donne de la valeur tôt :
   chaque phase se publie seule, Windows d'abord parce qu'il demande le moins de travail dans
   l'app (#104 a déjà fait ses boutons), les mises à jour en dernier parce qu'elles ont besoin des
   trois paquets.
2. **CI de portabilité sur les pull requests seulement, filtrée par chemins** (pas à chaque
   push de branche), frontend sur Windows seulement. Raison : les runners macOS gratuits sont
   limités à 5 en parallèle et l'orchestrateur ouvre beaucoup de PR ; les tests jsdom ne dépendent
   de l'OS que par les chemins et les fins de ligne, où macOS se comporte comme Linux.
3. **`.gitattributes` : LF partout.** Des tests lisent des sources (`focusRing.test.ts`,
   `readmeShortcuts.test.ts`…) et Rust inclut `keymap-actions.json` ; un checkout Windows en
   CRLF les casserait pour rien.
4. **Windows : NSIS seul, par utilisateur, x64, non signé ; WebView2 par l'amorce
   téléchargée.** NSIS installe sans droits administrateur et se met à jour en mode « passive »
   sans demande UAC ; c'est la forme que publie TablePlus pour Windows (un `.exe`). MSI
   (déploiement par GPO) attendra l'étape 3. L'amorce garde l'installateur petit ; Windows 11 et
   les Windows 10 à jour ont déjà WebView2.
5. **Droits des fichiers sous Windows : ceux du profil.** `%APPDATA%` est déjà réservé à
   l'utilisateur par ses ACL ; écrire du code d'ACL ajouterait du risque pour rien. Le code
   `#[cfg(unix)]` (0600 / 0700) reste ; le README le dit.
6. **Agent SSH sous Windows : `SSH_AUTH_SOCK` (tube nommé) → agent OpenSSH → Pageant.** russh
   sait parler aux trois ; l'agent OpenSSH est celui de Windows 10/11, Pageant celui des
   utilisateurs de PuTTY (cité par l'epic #21). Un `SSH_AUTH_SOCK` de style Unix (Git Bash,
   Cygwin) est ignoré sous Windows.
7. **macOS : binaire universel, app + DMG, signature ad hoc, minimum 13.3.** TablePlus publie
   une app universelle ; les Mac Intel sont encore nombreux. 13.3 parce que Tailwind 4 demande
   Safari 16.4 (livré avec macOS 13.3) et que la WKWebView suit le Safari du système. L'ad hoc
   évite le message « endommagée » sur Apple Silicon sans compte Apple.
8. **macOS : notre menu minimal, sans raccourci pour les actions de l'app.** Le menu par défaut
   de Tauri met « Fermer la fenêtre » sur ⌘W et prendrait la touche à notre « Close tab » ; il
   faut en revanche le menu Édition pour le copier-coller. Les éléments propres à TableMax
   (« Settings… », « Check for Updates… ») n'ont pas d'accélérateur : le keymap reste la seule
   source des raccourcis (on peut les réassigner). Les libellés du menu sont dans
   `src/lib/macos-menu.json`, lu par `strings.ts` et par Rust (même principe que
   `keymap-actions.json`).
9. **macOS : ⌘Q et « Quitter » du Dock passent par la fermeture de la fenêtre** (donc par
   `close_gate` et la sauvegarde de la session) ; une sortie programmée (`exit`, `restart`) n'est
   jamais retenue. **Fermer la fenêtre quitte l'app** (une seule fenêtre jusqu'à #18).
10. **macOS : feux tricolores natifs** (#158), comme TablePlus, via `tauri.macos.conf.json`.
    Les fichiers de configuration par plateforme de Tauri (`tauri.windows.conf.json`,
    `tauri.macos.conf.json`) remplacent les tableaux entiers : la fenêtre macOS répète tous les
    champs de la fenêtre de base, et un test le vérifie.
11. **Trousseau macOS : celui de session, par le store « keychain » du crate `keyring` 4 (sa
    feature par défaut `v1`).** Le trousseau « protégé » demanderait un Team ID Apple. Revers
    assumé et documenté : la signature ad hoc change à chaque build, donc macOS redemande l'accès
    après chaque mise à jour.
12. **Pas de `tauri-action` ni d'autre action tierce nouvelle** : les workflows appellent `pnpm
    tauri build` et nos scripts, comme `release.yml` aujourd'hui. Moins de code tiers dans un job
    qui peut écrire une release, et des scripts testés dans le job `hygiene`.
13. **Les tests de fumée vérifient ce qu'une CI peut voir** : processus vivant, fenêtre créée,
    répertoire de données écrit, sortie propre, dépendances binaires (VC++ absent, dylibs du
    système, `minos`), capture d'écran en artefact pour un humain. Le reste (raccourcis, rendu,
    copier-coller) va dans une liste de vérification « pour un humain qui a un Mac / un PC
    Windows » (`docs/notes/distribution-01-manual-check.md`). Chaque script de fumée est aussi
    lancé sur un faux paquet en CI et doit échouer (on teste le test).
14. **Mises à jour : `tauri-plugin-updater` appelé depuis Rust seulement**, aucune API JS
    (`@tauri-apps/plugin-updater` n'est pas ajouté), aucune permission pour le webview. Même
    modèle que `commands::file_pick`.
15. **Flux : un `latest.json` statique, fichier d'une release fixe `update-feed`**, lu à
    `https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json` (amendement
    2026-12-16, #871 : l'adresse « latest » de GitHub exclut les prereleases, une bêta n'y aurait
    jamais été proposée). Chaque release, bêta ou stable, y dépose son `latest.json` après sa
    publication, dans un job à part qu'on peut relancer, jamais pour une version plus basse que
    celle du flux ; les paquets restent dans la release `v<version>` et signés par la clé du
    propriétaire (voir 16).
16. **La signature des mises à jour se fait dans le seul job `sign`, sur un tag, dans
    l'environnement GitHub `release`** (règle : tags `v*`), avec le `cargo-tauri` précompilé,
    épinglé par version et SHA-256 (amendement 2026-12-17, #859 : avant, le job `publish`
    avec `pnpm tauri signer sign` ; `publish` n'a plus ni environnement ni clé et vérifie
    les signatures). Les
    jobs de build n'ont jamais la clé (`createUpdaterArtifacts` reste `false` ; l'archive
    `.app.tar.gz` de macOS est faite par notre script, celui que le test de bout en bout utilise
    aussi). Avant publication, chaque signature est vérifiée avec `minisign` contre la clé
    publique de `tauri.conf.json` : une clé privée qui ne correspond pas fait échouer la release
    au lieu de publier une mise à jour que personne ne pourrait installer.
17. **`.deb` : avis seulement**, avec un lien à copier. Le plugin saurait lancer
    `pkexec dpkg -i`, mais `dpkg` hors d'apt ne résout pas les dépendances et peut laisser le
    paquet à moitié configuré ; un dépôt apt (étape 3) fera mieux. Pas de nouveau plugin pour
    ouvrir le navigateur.
18. **Politique de vérification « ask » au deuxième lancement, puis « auto » ou « off »**, comme
    Sparkle dans TablePlus. Raison : le §4 de la spec v1 (« aucune donnée ne quitte la machine
    sauf vers la base de l'utilisateur ») ne peut tolérer une requête qu'avec l'accord de
    l'utilisateur ; demander au premier lancement serait de trop, ne jamais demander serait
    décider à sa place.
19. **Notes de version = titres des changements visibles** (types `feat`, `fix`, `perf`,
    `security` hors scopes internes, mêmes règles que le skill `/release`), en texte brut.
20. **Test de bout en bout avec des builds `--debug`** et un crochet compilé seulement en debug
    (`TABLEMAX_UPDATE_E2E`), sur le modèle de l'app de test du plugin lui-même
    (`plugins/updater/tests/app-updater`). Aucun code de test dans les binaires de release ; le
    workflow de release vérifie que la chaîne n'y est pas.

## 6. Le réseau : l'unique exception à « pas de contenu distant », et la capacité Tauri

- **Ce qui part** : (1) un `GET https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json`
  (redirigé par GitHub vers son CDN de fichiers) ; (2) seulement si l'utilisateur clique
  « Install Update », un `GET` du fichier de mise à jour de sa plateforme, dans la release `v<version>` qu'il annonce.
- **Quand** : (1) au plus une fois par 24 h si l'utilisateur a choisi « automatique », ou à
  chaque clic sur « Check Now » / « Check for Updates… ». Jamais avant sa réponse à la question
  du deuxième lancement, jamais en « off ».
- **Ce que GitHub apprend** : l'adresse IP et l'en-tête User-Agent du client HTTP du plugin.
  Pas de cookie, pas de paramètre, pas de version, pas d'identifiant : l'URL est la même pour
  tout le monde et la comparaison de versions se fait sur la machine. Rien sur les connexions,
  les bases ou les requêtes.
- **Qui fait l'appel** : le backend Rust (client HTTP du plugin, rustls avec `ring` ; pas
  d'`aws-lc`, pas d'OpenSSL, vérifié par `grep -c aws-lc src-tauri/Cargo.lock` = 0). Jamais le
  webview : la CSP (`connect-src ipc: http://ipc.localhost`) ne change pas, aucune ressource
  distante n'est chargée ni affichée ; les notes sont du texte brut, la version est validée comme
  semver.
- **Capacité Tauri : aucune ajoutée.** `src-tauri/capabilities/default.json` reste
  `["core:default"]`. Le plugin est enregistré côté Rust ; sans permission `updater:*`, le
  webview ne peut pas appeler `plugin:updater|*`. Le frontend passe par nos commandes
  (`update_status`, `update_check`, `update_download`, `update_cancel`, `update_install`,
  `update_skip`), comme `file_pick`. Des tests figent la liste des permissions et la
  configuration du plugin (un seul endpoint, `https`, aucune option `dangerous*`).
- **Intégrité** : la clé publique est compilée dans l'app ; le plugin vérifie la signature
  minisign du fichier téléchargé avant de l'installer. `latest.json` lui-même n'est pas signé :
  au pire, un manifeste falsifié annonce une version ou un texte — il ne peut pas faire installer
  un fichier non signé.
- **Amendement de la spec v1 §4** (fait par la dernière tâche du plan) : l'anti-objectif « une
  app qui charge du contenu distant » reste ; il gagne une exception unique et nommée, la
  vérification et le téléchargement des mises à jour décrits ici.

## 7. La clé de mise à jour, les secrets, et ce que le propriétaire doit faire

Prérequis de la Task 11 du plan (une fois, ~10 minutes, sur la machine Linux du propriétaire) :

1. **Créer la paire de clés** (le mot de passe est demandé, choisir un mot de passe fort) :
   `pnpm tauri signer generate -w ~/.tauri/tablemax-updater.key` → écrit
   `~/.tauri/tablemax-updater.key` (privée, chiffrée par le mot de passe) et
   `~/.tauri/tablemax-updater.key.pub` (publique).
2. **La sauvegarder** (les deux fichiers et le mot de passe) dans un gestionnaire de mots de
   passe. Perdre la clé privée = plus aucune mise à jour possible pour les installations
   existantes (il faudrait réinstaller à la main).
3. **Créer l'environnement GitHub `release`, réservé aux tags `v*`** :
   ```bash
   gh api -X PUT repos/Cemoche/tablemax/environments/release \
     -F 'deployment_branch_policy[protected_branches]=false' \
     -F 'deployment_branch_policy[custom_branch_policies]=true'
   gh api -X POST repos/Cemoche/tablemax/environments/release/deployment-branch-policies \
     -f name='v*' -f type=tag
   ```
   (ou dans l'interface : Settings → Environments → New environment `release` → Deployment
   branches and tags → Selected branches and tags → Add rule → Tag → `v*`).
4. **Ajouter les deux secrets à cet environnement — pas au dépôt** (un secret de dépôt serait
   lisible par tout workflow, y compris ceux des pull requests) :
   ```bash
   gh secret set TAURI_SIGNING_PRIVATE_KEY --env release --repo Cemoche/tablemax < ~/.tauri/tablemax-updater.key
   gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD --env release --repo Cemoche/tablemax
   ```
   (la seconde commande demande la valeur sans l'afficher ni l'écrire dans l'historique).
   Vérifier : `gh secret list --env release --repo Cemoche/tablemax` liste les deux noms.
5. **Donner la clé publique** : coller le contenu de `~/.tauri/tablemax-updater.key.pub` en
   commentaire de l'issue de la Task 11 (elle est publique ; l'agent la met dans
   `src-tauri/tauri.conf.json`, `plugins.updater.pubkey`).
6. **Recommandé** : Settings → Environments → `release` → Required reviewers → `Cemoche`. Chaque
   publication attend alors un clic d'approbation dans l'onglet Actions ; un collaborateur qui
   pousserait un tag ne pourrait pas faire signer une release sans lui.

Rotation (si la clé fuit) : nouvelle paire ; une release signée par l'ancienne clé embarque la
nouvelle clé publique ; on change ensuite les secrets. Les installations qui sautent cette
release devront réinstaller à la main. Les versions publiées avant l'arrivée du plugin ne se
mettent pas à jour seules : il faut installer une fois la première version qui l'a (le README
le dit).

## 8. Questions ouvertes pour le propriétaire

Le plan ne dépend pas des réponses ; chaque point se change par une petite PR.

1. **Vérification automatique** : « demander au deuxième lancement » (choisi) ou « activée par
   défaut » ?
2. **Environnement `release`** : ajouter le relecteur obligatoire (§7, point 6) ?
3. **Comptes de signature** : prendre un compte Apple Developer (99 $/an) et une signature
   Windows (SignPath Foundation, gratuit pour l'open source) pour lancer l'étape 2 ? Ils
   suppriment les avertissements Gatekeeper / SmartScreen et la nouvelle demande d'accès au
   trousseau après chaque mise à jour macOS.
4. **Installateur Windows** : NSIS par utilisateur (choisi) ; un MSI par machine est-il utile
   (postes gérés) ?
5. **macOS minimum 13.3 et binaire universel** : garder Intel (choisi), ou Apple Silicon seul
   pour des builds deux fois plus rapides ?
6. **`.deb`** : se contenter de l'avis (choisi), ou lancer `pkexec dpkg -i` comme le permet le
   plugin, ou viser vite un dépôt apt ?
7. **Fermer la fenêtre sur macOS** quitte l'app (choisi) ; préféré : rester dans le Dock ?
8. **Un testeur humain** : un ami avec un Mac ou un PC Windows pour la liste de vérification
   manuelle, ou une machine louée (Mac mini en ligne) une fois par release majeure ?

## 9. Laissé au constructeur

- Les libellés exacts (dans `strings.ts` / `macos-menu.json`), la mise en page du dialogue de
  mise à jour et de la question du deuxième lancement, la position exacte des feux tricolores.
- Le détail des scripts de fumée (délais, captures), tant qu'ils vérifient ce que dit le plan et
  échouent sur un faux paquet.
- Le découpage interne de `updates.rs` (état, planification, source), tant que la vérification
  automatique se teste avec une source factice qui compte les appels.
- Les corrections de portabilité au cas par cas, dans les règles du §3 A (pas de test perdu).

## 10. Ce qui a été construit (état au 2026-12-16)

Écarts et précisions par rapport au texte ci-dessus, relevés dans le code et les pull requests de
l'étape (aucun n'élargit ce que l'app envoie) :

- **Version signée** : les paquets sont signés avec la version (`tauri signer sign --app-version`)
  et la configuration du plugin porte `requireSignedVersion: true` : un ancien paquet signé, rejoué
  derrière un manifeste qui annonce une version plus récente, est refusé (en plus de « pas de
  rétrogradation » : une version qui n'est pas plus récente que celle qui tourne n'est jamais
  proposée).
- **Adresse du paquet** : avant tout téléchargement, l'adresse que donne le manifeste doit être
  `https://github.com/Cemoche/tablemax/releases/download/v<version annoncée>/<fichier>` ; le client
  HTTP n'accepte que `https` (redirections comprises). Le téléchargement est limité à 200 Mio et à
  30 minutes, annulable ; la requête du manifeste à 30 s.
- **Cadence** : le « au plus une fois par 24 h » se compte depuis la dernière tentative, échouée
  comprise (un manifeste illisible n'est pas redemandé toutes les heures).
- **Notes** : `latest.json` porte `docs/release-notes/<version>.md` (les notes écrites à la main),
  pas une liste de titres de commits ; le dialogue les montre en texte brut.
- **Windows** : l'installateur NSIS en mode `passive` ferme l'app et la relance lui-même (vu par le
  test de bout en bout) ; `update_install` arrête d'abord les transferts, car le plugin termine le
  processus sans passer par la sortie normale. **macOS** : relance par LaunchServices, avec
  l'environnement de launchd.
- **Publication** : le job `sign` (amendement #859 : avant, `publish`) tourne dans l'environnement `release` (relecteur obligatoire
  sans contournement par les administrateurs ; tags `v*` couverts par un ensemble de règles) et
  attend l'approbation du propriétaire (Actions → le run → Review deployments) ; la release est créée
  en brouillon puis rendue publique quand tous les fichiers sont déposés.
- **Tests de bout en bout** (`update-e2e.yml`) : build de débogage 0.0.1 → 0.0.2 d'un flux local signé
  par une clé jetable, avec un crochet compilé en débogage seulement ; la chaîne du crochet est
  absente du binaire de release (vérifié par `release.yml`). Linux et macOS vérifient aussi le refus
  d'un flux signé par une autre clé ; Windows ne fait que le scénario positif.
- **Reste à faire** : `docs/notes/distribution-01-followups.md` ; à vérifier à la main :
  `docs/notes/distribution-01-manual-check.md`.
