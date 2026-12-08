# TableMax — Sauvegarde et restauration : feuille de route, et étape 1 « Sauvegarde »

Date : 2026-12-08 · Statut : à valider · Epic : #13 · Spec parente : `2026-10-16-tablemax-design.md`
(§3 « prévu plus tard » : backup/restore ; §4 anti-objectifs) · Liés : #12 import / export
(`2026-12-08-tablemax-import-export-design.md`, PR #165 : socle `transfer/`), #151 (tunnel SSH
sans relais ouvert), #20 / #21 (distribution macOS / Windows,
`2026-12-08-tablemax-distribution-design.md`) · Plan :
`docs/superpowers/plans/2026-12-08-tablemax-backup-restore-01.md`.
Référence fonctionnelle : TablePlus macOS, page publique « Backup and Restore » de
docs.tableplus.com (lue le 2026-12-08). Rien n'en est repris : ni code, ni nom, ni icône, ni texte.

## 1. Intention et pourquoi

- **Aujourd'hui** : pour sauvegarder une base avant une migration, un déploiement Magento ou un
  `UPDATE` risqué, ou pour envoyer une copie de la base de prod à un collègue, il faut ouvrir un
  terminal, retrouver le bon `pg_dump` ou `mysqldump`, retaper hôte, port, utilisateur, ouvrir le
  tunnel SSH à la main, et taper le mot de passe. TablePlus le fait en trois clics ; c'est un des
  gestes qui renvoie encore vers lui.
- **Référence** (règle du propriétaire : « faire comme TablePlus ») : TablePlus ouvre « Backup
  database… » depuis l'écran d'accueil, le menu Tools ou Open Anything ; on choisit la connexion et
  la base, **la version de l'outil de dump qui correspond au serveur**, des options (`--format=custom`
  par défaut pour PostgreSQL, `--schema-only`, `--data-only`, `--no-owner`…), le nom du fichier,
  « compresser en gzip », puis le dossier ; la sortie de l'outil s'affiche pendant le travail, on
  peut annuler ; **avec le safe mode, il demande une confirmation avant de commencer** ; il retient
  la version et les options par connexion. La restauration est la même fenêtre à l'envers
  (`pg_restore` pour les archives, l'import SQL pour un `.sql`). TablePlus **embarque** ses propres
  binaires de dump ; il ne gère pas SQLite (« copiez le fichier »). (TablePlus pousse désormais
  « Sync database », une autre fonction — comparaison et synchronisation de schémas — hors de cet
  epic.)
- **Succès de l'étape 1** : sur une connexion PostgreSQL, MySQL, MariaDB (en direct ou à travers le
  tunnel SSH de l'app) ou SQLite, l'utilisateur ouvre « Back Up Database… », voit quel outil de
  son poste va servir (et pourquoi), choisit le contenu, les tables, le format et la compression,
  confirme si la connexion est protégée, choisit le fichier, suit la progression, peut annuler,
  et obtient un fichier complet, restaurable par `pg_restore` / `psql` / `mysql` — sans que son mot
  de passe apparaisse jamais dans une ligne de commande, un environnement de processus, un log ou
  un message.

## 2. Constats sur le code existant (les points d'appui)

- **Aucun processus n'est lancé aujourd'hui** ; `src-tauri/capabilities/default.json` vaut
  `["core:default"]` ; les boîtes natives sont ouvertes depuis Rust (`commands::file_pick`), et
  le plan import / export généralise ce modèle (`transfer::dialog`).
- **Socle `transfer/` du plan import / export** (#12, Tasks 1 et 6 de son plan) : registre de
  jobs annulables par workspace (`Transfers`, `Job`, `JobGuard`, au plus 4 par workspace),
  fichier partiel `.<nom>.<hex>.tablemax-part` renommé seulement à la fin, nettoyage à la
  fermeture du workspace et à la sortie de l'app, événements `TransferEvent` (progression ≤ 5/s,
  un seul événement final), centre des transferts dans la barre d'outils. Une sauvegarde est un
  transfert de plus : elle s'y range au lieu de recréer tout cela.
- **`SessionManager`** : `reconnect_material` (config du workspace, secrets tenus, base courante),
  `resolve_password` (trousseau ou mot de passe tenu, règles de `unbind_stale_keyring`),
  `live_tunnel`, `workspace_safe_mode` (le plus strict de l'enregistré et de l'ouvert, `ConfirmAll`
  en cas d'erreur), `databases_list`, `catalog`.
- **Tunnel SSH** : depuis #151 (en cours), le tunnel n'écoute plus sur un port local ; chaque
  connexion de l'app est un canal `direct-tcpip`, et un programme qui ne sait que composer un
  numéro de port (mysql_async aujourd'hui, un outil de dump demain) passe par un
  `relay::OneShot` sur `relay::Route { tunnel }` : un port de bouclage qui ne transmet **que la
  première** connexion et coupe tout si une seconde arrive avant la confirmation. C'est la seule
  façon légitime de faire passer un outil externe par le tunnel ; l'ancien écouteur ouvert
  (`SshTunnel::local_addr`) disparaît.
- **TLS** : `SslConfig { mode, ca_file, cert_file, key_file }` ; modes `Disable`, `Prefer`,
  `Require`, `VerifyCa` (PostgreSQL seulement), `VerifyFull`. À travers un relais, le driver
  MySQL vérifie le nom du serveur grâce à `with_danger_tls_hostname_override` ; un outil en ligne
  de commande n'a pas cet équivalent (libpq, si : `host` + `hostaddr`).
- **Version du serveur** : chaque session donne `server_version()` ; la session MySQL sait déjà
  si le serveur est MariaDB (« MariaDB » dans la version).
- **Réglages** : `settings_set` reçoit l'objet `Settings` entier du webview ; un dossier d'outils
  exécutables ne peut donc pas y vivre (un webview compromis y écrirait un chemin à exécuter).
- **Pile de test** : PostgreSQL 16, MySQL 8.4, MariaDB 11.4, sshd ; ni le runner CI
  (`ubuntu-24.04`) ni le conteneur de développement n'ont `pg_dump` ou `mysqldump`.
- `store::create_private_dir_all` crée des dossiers 0700 (Unix).

## 3. Feuille de route

Chaque étape est utilisable seule et aura son plan ; seule l'étape 1 est planifiée.

| # | Étape | Contenu |
|---|---|---|
| 1 | **Sauvegarde** (ce document) | PostgreSQL, MySQL, MariaDB par les outils natifs du poste (`pg_dump`, `mysqldump`, `mariadb-dump`) choisis selon la version du serveur, en direct ou à travers le tunnel SSH ; SQLite par une copie intégrée (`VACUUM INTO`). Une base par sauvegarde, toutes les tables ou une sélection ; structure et données, structure seule, données seules ; PostgreSQL au format custom ou SQL ; gzip ; options courantes en cases à cocher ; aperçu de la commande ; confirmation sur une connexion protégée ; progression, arrière-plan, annulation ; réglage « Backup tools ». Détails §4. |
| 2 | **Restauration** | Archives PostgreSQL par `pg_restore` ; fichiers SQL (PostgreSQL texte, MySQL / MariaDB) **exécutés par TableMax**, jamais par `psql` ou `mysql` (§8) ; copie SQLite par l'API de sauvegarde vers la base cible. Base cible existante vide ou nouvelle (créée et confirmée), jamais d'écrasement silencieux ; règles de confirmation fixées dès maintenant au §8. Partage l'exécution de scripts SQL avec l'« import d'un dump SQL » de TablePlus (à ajouter à l'epic #12). |
| 3 | **Plus large** | Plusieurs bases d'un coup et objets globaux (`pg_dumpall --globals-only`, rôles : superutilisateur requis) ; sélection de schémas PostgreSQL ; format répertoire et dump parallèle `-j` (relais pour N connexions) ; motifs de nom de fichier ; options supplémentaires par une liste autorisée ; entrée depuis l'écran d'accueil sans ouvrir de workspace ; export SQL texte d'une base SQLite ; MongoDB (`mongodump` / `mongorestore`, avec l'epic #7). |
| 4 | **Confort** | Sauvegardes planifiées tant que l'app est ouverte (TablePlus : « Schedule Tasks ») ; notification système de fin ; option « outils fournis avec l'app » si le propriétaire la veut (Q2). |
| — | **Exclu** | Envoi d'une sauvegarde ailleurs que sur le disque de l'utilisateur (stockage en ligne, S3…) ; un mot de passe dans une ligne de commande ou un environnement de processus, même « juste une fois » ; une option tapée librement passée telle quelle à l'outil. |

## 4. Étape 1 : objectifs

### Ouvrir la sauvegarde
- Palette (Open Anything) : **Back Up Database…** ; menu « More » du pied de la barre latérale :
  **Back Up Database…**. Sur un workspace connecté dont la capacité `backup` est vraie
  (PostgreSQL, MySQL, MariaDB, SQLite ; pas MongoDB). Pas de raccourci clavier.
- La fenêtre s'ouvre sur la **base courante** du workspace (PostgreSQL : la base ouverte ; MySQL /
  MariaDB : le schéma courant ; SQLite : le fichier).

### La fenêtre
- **Base** : liste des bases (PostgreSQL : `databases_list`) ou des schémas (MySQL / MariaDB) ;
  SQLite : le nom du fichier, sans choix.
- **Outil** (PostgreSQL, MySQL, MariaDB) : l'outil retenu, ex. « pg_dump 16.4 —
  /usr/lib/postgresql/16/bin/pg_dump », la raison du choix, et une liste des autres outils
  utilisables ; les avertissements (outil plus ancien que le serveur, autre famille MySQL /
  MariaDB) s'affichent sous la liste. Aucun outil utilisable : la fenêtre dit lequel installer,
  avec la commande du système (Debian / Ubuntu, Fedora, Homebrew, Windows) et un lien vers le
  réglage « Backup tools » ; le bouton de sauvegarde est désactivé.
- **Contenu** : *Structure and data* (défaut), *Structure only*, *Data only*.
- **Tables** : *All* (défaut) ou *Selected* : cases à cocher des tables et vues du schéma courant
  (PostgreSQL : seulement quand la base choisie est celle du workspace ; ailleurs, l'option est
  désactivée avec la raison). PostgreSQL : la fenêtre rappelle qu'avec une sélection, `pg_dump`
  n'ajoute pas les objets dont les tables dépendent (fonctions, types, autres schémas).
- **Format** : PostgreSQL *Custom (pg_restore)* (défaut, déjà compressé) ou *Plain SQL* ;
  MySQL / MariaDB : SQL ; SQLite : fichier SQLite.
- **Compress with gzip** (non par défaut) : pour un fichier SQL (PostgreSQL *Plain*, MySQL /
  MariaDB) ; absent pour *Custom* (déjà compressé, comme le conseille TablePlus) et SQLite.
- **Options** (cases, valeurs par défaut entre parenthèses) :
  - PostgreSQL : *Skip owner* `--no-owner` (non), *Skip privileges* `--no-privileges` (non),
    *Include CREATE DATABASE* `--create` (non), *Plain* seulement : *Add DROP statements*
    `--clean --if-exists` (non).
  - MySQL / MariaDB : *Routines and triggers* `--routines --triggers` (oui), *Events* `--events`
    (non : droit `EVENT`), *Consistent snapshot* `--single-transaction` (oui ; la fenêtre dit que
    les tables MyISAM n'y sont pas cohérentes), *Include CREATE DATABASE* `--databases` (non ;
    incompatible avec une sélection de tables), MySQL seulement : *GTID information*
    `--set-gtid-purged=AUTO` au lieu de `OFF` (non).
- **Commande** : la ligne de commande exacte qui va partir, construite par le backend, le chemin
  du fichier de mot de passe et du fichier de sortie remplacés par `<password file>` et
  `<output file>` (lecture seule ; pour comprendre et pour un ticket, pas pour être rejouée).
- Les choix (format, contenu, options, gzip, outil choisi à la main) sont **retenus par
  connexion** sur ce poste (comme TablePlus), jamais la sélection de tables.
- **Back Up…** : la confirmation éventuelle (ci-dessous), puis la boîte d'enregistrement native
  (nom proposé `<base>-<AAAAMMJJ-HHMMSS>.<ext>` en heure locale ; extensions `.dump`, `.sql`,
  `.sql.gz`, `.sqlite`), puis la progression dans la fenêtre.

### Confirmation
- Sur une connexion dont le safe mode effectif n'est pas *Off* (donc toute connexion `prod` par
  défaut), une confirmation s'affiche avant le choix du fichier : connexion et tag, base, outil,
  commande, et la phrase « A backup reads the whole database and holds a long transaction on the
  server ». Le backend refuse une sauvegarde non confirmée sur une telle connexion
  (`ConfirmationRequired`, avant tout processus ou toute lecture).

### Pendant et après
- Progression : octets écrits, durée, **étape courante** lue dans la sortie de l'outil (table en
  cours), puis « Compressing… » pour gzip ; **Run in Background** (le transfert continue dans le
  centre des transferts), **Cancel**.
- Fin : taille, chemin (**Copy path**), avertissements (outil plus ancien, autre famille, tables
  MyISAM), et le **journal de l'outil** (les 200 dernières lignes, sans secret) repliable.
- Échec : le message de l'outil traduit en cause claire quand on la reconnaît (mot de passe
  refusé, serveur injoignable, verrou non obtenu à temps, droit manquant), le journal, et rien
  sous le nom choisi.
- Annuler arrête le processus, supprime le fichier partiel, et un fichier existant au même nom
  reste intact. Fermer le workspace ou quitter l'app annule de même.

### Les outils (« Backup tools »)
- TableMax cherche `pg_dump`, `mysqldump` et `mariadb-dump` : dans les **dossiers ajoutés** par
  l'utilisateur, puis dans le `PATH` de l'app (entrées absolues seulement), puis aux **emplacements
  connus** du système (Linux : `/usr/lib/postgresql/<N>/bin`, `/usr/pgsql-<N>/bin`, `/usr/bin`,
  `/usr/local/bin`, `/usr/local/pgsql/bin` ; macOS et Windows : §9). La version de chacun est lue
  par `--version`.
- Réglages → **Backup tools** : la liste des outils trouvés (outil, famille, version, chemin,
  origine), **Add Folder…** (boîte native de choix de dossier, ouverte par Rust), **Remove** pour un
  dossier ajouté, **Rescan**.
- Règle de choix (D8) : PostgreSQL — la plus petite version majeure **≥** celle du serveur
  (`pg_dump` refuse un serveur plus récent que lui) ; MySQL / MariaDB — même famille, même série
  (8.4, 11.4…) de préférence, sinon une série plus récente, sinon plus ancienne ou de l'autre
  famille **avec un avertissement**.

### SQLite
- Copie cohérente de la base par `VACUUM INTO` sur une connexion à part, en lecture seule, dans le
  fichier partiel puis renommée : un fichier SQLite compact qu'on ouvre directement. Progression
  en octets (estimation : nombre de pages × taille de page), annulation par `interrupt`.

## 5. Non-objectifs et anti-objectifs de l'étape 1

### Non-objectifs (étapes suivantes, §3)
Toute restauration ; plusieurs bases d'un coup, rôles et objets globaux ; sélection de schémas ;
format répertoire, tar, dump parallèle ; options libres ; motifs de nom ; entrée depuis l'écran
d'accueil ; planification ; MongoDB ; outils embarqués dans l'app ; export SQL texte d'une base
SQLite.

### Anti-objectifs (échec même si « ça marche »)
- **Un mot de passe** dans les arguments d'un processus (`ps`, `/proc/<pid>/cmdline`), dans son
  environnement (`/proc/<pid>/environ`, `PGPASSWORD`, `MYSQL_PWD`), dans un log, un message
  d'erreur, un événement, l'aperçu de la commande ou le journal affiché ; un fichier de mot de
  passe lisible par un autre utilisateur, ou laissé après la fin du job.
- **Une permission Tauri ajoutée** ou le plugin `shell` : le webview ne lance aucun processus ;
  `capabilities/default.json` reste `["core:default"]`.
- **Un chemin venu du webview** : ni l'outil exécuté, ni son dossier, ni le fichier de sortie ;
  le webview ne connaît un outil que par un identifiant opaque.
- **Un fichier de sauvegarde incomplet** sous le nom choisi (annulation, erreur, outil qui
  échoue, disque plein, crash) ; un fichier existant remplacé avant la fin.
- **Une sauvegarde qui part vers un autre serveur** que celui de la connexion (variables
  `PGHOST`, `PGSERVICE`, `~/.my.cnf`, `.mylogin.cnf` de l'utilisateur qui l'emporteraient) ; une
  connexion TLS **plus faible** que celle de la connexion sans que l'utilisateur le voie.
- **Un port de bouclage qui relaie n'importe qui** vers le réseau du serveur SSH.
- Une UI qui gèle, un processus qu'on ne peut pas arrêter, un processus orphelin après la sortie
  de l'app.
- Une écriture dans la base (une sauvegarde ne fait que lire) ; une sauvegarde sur une connexion
  protégée sans confirmation.
- Un dump qui perd des caractères (UTF-8 sur 4 octets, binaires).

## 6. Architecture

```text
BackupDialog ─ ipc.backupPreview(workspaceId, request) → BackupPreview
             ─ ipc.backupStart(workspaceId, request, confirmed, onEvent)
commands::backup_start
  ├─ backup::check : requête, outil (id opaque → outil scanné), options, TLS
  ├─ safe mode : mode effectif ≠ Off et non confirmé → ConfirmationRequired (rien lancé)
  ├─ transfer::dialog::pick_save (Rust) → None si annulé
  └─ backup::job::start → Transfers::begin(JobKind::Backup) → tâche tokio
       SQLite : rusqlite lecture seule → VACUUM INTO <part> (spawn_blocking), interrupt = annuler
       PostgreSQL / MySQL / MariaDB :
         mot de passe (trousseau ou tenu) → SecretFile 0600 dans le dossier privé d'exécution
         route : directe (l'outil joint l'hôte) | SSH : relay::OneShot tenu jusqu'à la fin de l'enfant
         tools::choose → args::build → child::spawn (env vidé, stdin nul, cwd privé, kill_on_drop)
         outil ──écrit──▶ <dossier>/.<nom>.<hex>.tablemax-part ; stderr → étape + journal borné
         sonde de taille toutes les 200 ms → Progress { bytes, step }
         code 0 → [gzip en Rust vers une 2e part] → sync_all → rename → Finished
         sinon Failed ; annulation → kill → Cancelled ; SecretFile et OneShot lâchés dans tous les cas
```

Modules :
- `src-tauri/src/backup/` (nouveau) : `mod.rs` (types du fil), `tools.rs` (découverte, versions,
  choix, dossiers ajoutés dans `<app_data_dir>/backup-tools.json`), `args.rs` (arguments par outil,
  correspondance TLS), `child.rs` (dossier privé, fichier de mot de passe, lancement, journal),
  `job.rs` (orchestration), `sqlite.rs`.
- `transfer/` (plan import / export) : `JobKind::Backup`, champs `step` et `log` des événements,
  `PartFile` (part réservée pour un écrivain externe), `pick_folder` et types de fichiers de
  sauvegarde dans `dialog.rs`.
- `manager.rs` : `SessionManager::backup_target` (config, mot de passe, route, version du
  serveur) ; `workspace_safe_mode` réutilisé.
- Frontend : `src/features/backup/` (fenêtre, préférences par connexion), section « Backup
  tools » des réglages, entrée de palette et du menu « More » de la barre latérale, capacité
  `backup`.

## 7. Décisions (prises sans le propriétaire, avec leur raison)

1. **Outils natifs pour PostgreSQL, MySQL, MariaDB ; copie intégrée pour SQLite.** Un dump
   logique écrit en Rust sur nos drivers serait portable, mais incomplet et sans fin : fonctions,
   procédures, déclencheurs, séquences et leur position, types, extensions, partitions,
   publications, collations, commentaires, privilèges, `DEFINER`, événements — pour chaque
   version de chaque serveur — et ses fichiers ne seraient restaurables que par TableMax. Les
   outils natifs sont la référence, à jour avec le serveur, et produisent des fichiers que tout le
   monde sait restaurer. Le besoin « une table en SQL » est déjà couvert par l'export SQL de
   l'epic #12. SQLite, lui, est dans l'app (rusqlite `bundled`) : `VACUUM INTO` donne une copie
   exacte et cohérente sans outil externe, alors que `sqlite3` n'est pas garanti sous Windows ou
   macOS.
2. **Pas d'outils embarqués** (TablePlus en embarque). Il faudrait livrer et tenir à jour un
   client par version majeure de PostgreSQL (12 à 18), MySQL et MariaDB, pour trois systèmes et
   plusieurs architectures, avec leur OpenSSL : taille du paquet multipliée, licence GPL-2.0-only
   du client MySQL à distribuer à côté d'une app GPL-3.0, et surtout **leurs failles de sécurité
   deviendraient les nôtres** — l'inverse de la raison d'être du projet (spec v1 §1). Les
   utilisateurs d'un client de base ont presque toujours les outils, sinon le paquet du système
   les donne ; la fenêtre dit lequel installer. Réversible plus tard (Q2).
3. **Restauration à l'étape 2, pas à l'étape 1.** Décision honnête, pas une prudence de principe :
   (a) la moitié des restaurations (un `.sql`) ne doit pas passer par `psql` ou `mysql` : leurs
   méta-commandes (`\!`) exécutent des commandes sur le poste, et le correctif de PostgreSQL
   (`\restrict`, CVE-2025-8714) a lui-même été contourné (CVE-2026-18408) ; il faut donc d'abord
   un exécuteur de scripts SQL dans TableMax (`COPY … FROM stdin`, `DELIMITER` des routines
   MySQL), qui manque aussi à l'import « SQL dump » de l'epic #12 ; (b) la restauration a besoin
   de son propre modèle de confirmation (base cible, création, écrasement, prod) ; (c) livrer
   `pg_restore` seul pour les archives PostgreSQL laisserait MySQL sans rien. La sauvegarde seule
   sert déjà chaque jour (avant une migration, copie à transmettre), et ses fichiers se
   restaurent avec les outils standard en attendant. Les règles de l'étape 2 sont fixées au §8
   pour que l'étape 1 produise des fichiers qu'elle saura relire.
4. **Aucune capacité Tauri, pas de plugin `shell`.** Les permissions Tauri ne gardent que ce que
   le webview peut appeler ; le code Rust lance un processus avec `tokio::process::Command` sans
   aucune permission. Le plugin `shell` n'apporterait qu'une API pour le webview — précisément ce
   qu'il ne faut pas. Le webview demande « sauvegarde de telle base avec telles options » ; Rust
   décide de l'exécutable (parmi ceux qu'il a trouvés), des arguments et de l'environnement. Des
   tests figent `capabilities/default.json` et l'absence de `tauri-plugin-shell` dans
   `Cargo.toml`.
5. **Le mot de passe passe par un fichier 0600 éphémère, jamais par argv, l'environnement ou
   stdin.** `PGPASSWORD` et `MYSQL_PWD` sont lisibles dans `/proc/<pid>/environ` (et dépréciés
   pour MySQL) ; aucun des outils ne lit son mot de passe sur stdin (ils ouvrent le terminal).
   PostgreSQL : paramètre `passfile=` de la chaîne de connexion, fichier d'une ligne
   `*:*:*:*:<mot de passe>` (`\` et `:` échappés ; libpq ignore un fichier lisible par le groupe
   ou les autres). MySQL / MariaDB : `--defaults-file=<fichier>` **en premier argument**, fichier
   `[client]` + `password="…"` ; `MYSQL_TEST_LOGIN_FILE` pointe vers un chemin inexistant pour
   que `.mylogin.cnf` (lu même avec `--defaults-file`) ne s'en mêle pas. Un mot de passe avec un
   retour à la ligne ou un octet nul est refusé (« cannot be passed to the dump tool safely »)
   plutôt que passé autrement. Le fichier vit dans un **dossier privé d'exécution** : Linux
   `$XDG_RUNTIME_DIR/tablemax/` (tmpfs, jamais sur disque), sinon
   `<app_local_data_dir>/run/` (0700) ; créé `create_new`, 0600 ; supprimé à la fin du job quelle
   qu'elle soit, et au démarrage suivant après un crash. Risque restant, assumé et documenté : le
   fichier existe tant que l'outil tourne (libpq ne lit le fichier qu'au moment où le serveur
   demande le mot de passe, on ne peut pas savoir quand l'effacer plus tôt).
6. **Environnement vidé puis liste blanche.** `env_clear()`, puis seulement : `PATH` (le dossier
   de l'outil + `/usr/bin:/bin` ; Windows : le dossier de l'outil + `System32`), `LC_ALL=C` et
   `LANG=C` (messages anglais, analysables), `HOME` = le dossier privé (ni `~/.pgpass`, ni
   `~/.my.cnf`, ni `~/.postgresql/` de l'utilisateur), `MYSQL_TEST_LOGIN_FILE` ; Windows en plus
   `SystemRoot`, `SystemDrive`, `TEMP` et `TMP` (= le dossier privé). Ainsi `PGHOST`, `PGSERVICE`,
   `PGOPTIONS`, `PGSSLMODE`, `MYSQL_HOST`, `LD_PRELOAD`, `DYLD_*`… de l'environnement de l'app ne
   changent rien. stdin = nul (aucune invite ne peut bloquer), dossier courant = le dossier
   privé, `kill_on_drop`, et `--no-password` pour `pg_dump`.
7. **SSH : un `relay::OneShot` par sauvegarde, tenu non confirmé jusqu'à la fin de l'outil.**
   L'outil compose `127.0.0.1:<port>` ; seule la première connexion est transmise ; une seconde
   (un autre programme du poste) coupe tout et l'erreur le dit. `pg_dump` (sans `-j`),
   `mysqldump` et `mariadb-dump` n'ouvrent qu'une connexion. PostgreSQL garde la vérification
   TLS complète : `host=<nom du serveur> hostaddr=127.0.0.1 port=<port>` (libpq vérifie `host`,
   compose `hostaddr`). En direct, l'outil joint lui-même l'hôte (pas de relais : TLS vérifié
   nativement ; ses octets ne comptent pas dans le débit du workspace, documenté). Dépend de #151.
8. **Choix de l'outil par la version du serveur** (D8 cité au §4). PostgreSQL : `pg_dump` ≥ la
   majeure du serveur, la plus proche (un `pg_dump` beaucoup plus récent écrit des fichiers que
   les anciens `pg_restore` ne lisent pas, et un SQL que l'ancien serveur peut refuser) ;
   `pg_dump` 10 au minimum (`passfile`). MySQL / MariaDB : famille lue dans la version du
   serveur, pas dans le type de connexion ; même famille et même série, sinon série plus récente,
   sinon plus ancienne avec avertissement, sinon l'autre famille avec avertissement (MySQL 8 sur
   MariaDB reçoit `--column-statistics=0`). L'utilisateur peut prendre un autre outil
   **utilisable** dans la liste (jamais un `pg_dump` trop ancien). Le `/usr/bin/pg_dump` de
   Debian (`pg_wrapper`, un script qui choisit lui-même la version) est écarté au profit des
   `/usr/lib/postgresql/<N>/bin/pg_dump` qu'il cache.
9. **Options en cases à cocher, pas de champ libre** (TablePlus en a un). Un champ libre
   permettrait `--file`, `--dbname`, `--host`, `-W`, `--defaults-extra-file`… : il défait les
   garanties du §5 (fichier partiel, serveur, mot de passe). Une liste autorisée d'options
   supplémentaires viendra à l'étape 3 si le besoin apparaît.
10. **Options fixes, toujours passées** : PostgreSQL `--verbose`, `--no-password`,
    `--lock-wait-timeout=30s` (une sauvegarde ne doit pas attendre indéfiniment un verrou en
    bloquant les autres derrière elle) ; MySQL / MariaDB `--protocol=TCP`,
    `--default-character-set=utf8mb4` (le défaut `utf8` / `utf8mb3` de certains outils change
    les emoji en `?`), `--hex-blob`, `--no-tablespaces` (évite le droit `PROCESS`, rarement
    utile), `--verbose`, `--result-file` (évite la conversion des fins de ligne de la sortie
    standard sous Windows), et MySQL `--set-gtid-purged=OFF` par défaut (un fichier qu'on peut
    charger sur un autre serveur ; évite le droit `RELOAD`). Les noms de tables passent en
    arguments séparés (aucun shell) : PostgreSQL en motif `--table="schéma"."nom"` (guillemets
    doublés, caractères de motif littéraux), MySQL après `--`.
11. **TLS jamais plus faible, au besoin plus strict, sinon refus expliqué.** Correspondance
    complète dans le plan (Global Constraints). Points notables : `Prefer` reste opportuniste
    pour PostgreSQL et MySQL, mais devient « TLS exigé sans vérification » pour un outil MariaDB
    (qui n'a pas d'équivalent) ; `VerifyFull` sans fichier CA → PostgreSQL `sslrootcert=system`
    (racines du système, libpq ≥ 16, sinon message), MySQL / MariaDB refusé (« add the CA file to
    the connection ») ; MySQL / MariaDB `VerifyFull` **à travers SSH** refusé (l'outil vérifierait
    le nom `127.0.0.1`), comme pour MongoDB.
12. **Le fichier est écrit par l'outil dans la part réservée, puis renommé.** Une `PartFile`
    (`transfer::file`) est créée vide (`create_new`, 0600) dans le dossier choisi ; l'outil l'ouvre
    par `--file` / `--result-file` ; à la réussite : `sync_all`, `rename`. Le fichier final est
    **0600 sous Unix** : une sauvegarde contient toute la base. La progression lit la taille de
    la part (l'outil ne dit pas combien il reste).
13. **gzip fait par TableMax après l'outil**, pour PostgreSQL *Plain* comme pour MySQL : l'option
    `-Z` de `pg_dump` change de forme et de comportement selon les versions, `mysqldump` n'en a
    pas, et la sortie standard est exclue (D10). Le dump terminé est relu et compressé en flux
    (crate `flate2`, déjà dans l'arbre via russh, moteur Rust) dans une seconde part ; la
    première est supprimée. Coût assumé : l'espace du dump non compressé pendant la compression
    (la fenêtre le dit).
14. **Confirmation dès que le safe mode effectif n'est pas Off**, comme TablePlus, même si une
    sauvegarde ne fait que lire : sur une base de prod, elle charge le serveur et tient une longue
    transaction (`--single-transaction`, verrous `ACCESS SHARE` qui bloquent un `ALTER`). La
    garde est dans le backend (`ConfirmationRequired`, message `"0"`), avant tout processus.
15. **Une base par sauvegarde, lancée depuis un workspace ouvert.** Le workspace fournit le
    tunnel, les secrets tenus et la version du serveur. Plusieurs bases et l'écran d'accueil
    viennent à l'étape 3.
16. **Dossiers d'outils écrits seulement par Rust** dans `<app_data_dir>/backup-tools.json` :
    ajoutés par la boîte native de choix de dossier (`pick_folder`, ouverte par Rust), retirés par
    leur index. Le webview les voit, ne les envoie jamais. Un outil retenu doit être un fichier
    ordinaire, exécutable, non modifiable par les autres (Unix), un `.exe` sous Windows (jamais un
    `.bat` / `.cmd`, que Windows ferait passer par `cmd.exe`). Les entrées relatives du `PATH`
    sont ignorées.
17. **Journal de l'outil borné et nettoyé** : 200 dernières lignes, 64 Kio au plus, toute
    occurrence du mot de passe remplacée par `<redacted>` (défense en profondeur : les outils ne
    l'écrivent pas). L'étape courante vient des lignes `--verbose` (`dumping contents of table
    "…"`, `Retrieving table structure for table …`), en mode tolérant.
18. **Annuler = tuer le processus** (`start_kill` : SIGKILL / `TerminateProcess`), sans politesse :
    le fichier partiel part de toute façon, et le serveur termine la requête quand la connexion
    tombe. Le job reste l'unique propriétaire du processus ; la sortie de l'app le tue
    (`kill_on_drop` et `Transfers::shutdown`).
19. **Capacité `backup`** dans `Capabilities`, fausse jusqu'à la dernière tâche du plan (comme
    `processes`), vraie pour PostgreSQL, MySQL, MariaDB et SQLite, fausse pour MongoDB.
20. **Choix retenus par connexion dans `localStorage`** (`tablemax.backup.v1`, lu et écrit dans
    un `try/catch`), comme les préférences d'export : rien de secret, propre au poste.

## 8. Règles fixées dès maintenant pour l'étape 2 (restauration)

Pour que l'étape 2 ne parte pas de zéro et que l'étape 1 produise ce qu'elle saura relire :
1. **Jamais `psql` ni `mysql` pour rejouer un fichier texte** : ses méta-commandes exécutent du
   code sur le poste (§7 D3). Un fichier SQL est exécuté par TableMax lui-même (découpage par
   dialecte, `DELIMITER` MySQL, `COPY … FROM stdin` PostgreSQL) ; les méta-commandes qu'un dump
   produit (`\connect`, `\restrict`, `\unrestrict`) sont interprétées par TableMax (changer de
   base) ou ignorées, et un fichier qui en contient une autre est refusé avant toute instruction.
2. **Archives PostgreSQL par `pg_restore`**, avec le même modèle que l'étape 1 (outil ≥ version
   de l'archive, fichier de mot de passe, environnement vidé, relais SSH). `pg_restore` n'exécute
   rien sur le poste.
3. **Base cible** : choisie explicitement ; une nouvelle base est créée par TableMax
   (`CREATE DATABASE`, confirmée) ; une base qui contient déjà des objets demande l'option
   *Replace existing objects* (`--clean --if-exists`), jamais implicite : **pas d'écrasement
   silencieux**.
4. **Toujours une confirmation** (une restauration est irréversible), quel que soit le safe mode,
   avec la connexion, son tag, la base cible et la commande.
5. **Connexion protégée** (safe mode effectif ≠ Off) : double confirmation — la confirmation
   puis la **saisie du nom de la base cible**. Connexion taguée `prod` : en plus, la restauration
   dans une base qui contient déjà des objets est refusée tant que le safe mode n'a pas été
   baissé pour ce workspace (geste volontaire et visible, menu du safe mode).
6. Une transaction quand le moteur le permet (`pg_restore --single-transaction` par défaut,
   comme TablePlus ; script SQL dans une transaction sur PostgreSQL), arrêt à la première erreur,
   et le message dit l'objet ou la ligne fautifs.
7. SQLite : restauration par l'API de sauvegarde vers la base du workspace, après confirmation,
   avec le même refus d'écrasement implicite.

## 9. Windows et macOS (distribution, epics #20 et #21)

- **Noms et emplacements** : Windows `pg_dump.exe`, `mysqldump.exe`, `mariadb-dump.exe` dans
  `%ProgramFiles%\PostgreSQL\<N>\bin`, `%ProgramFiles%\MySQL\MySQL Server <V>\bin`,
  `%ProgramFiles%\MariaDB <V>\bin` (aucun n'est dans le `PATH` par défaut) ; macOS
  `/opt/homebrew/opt/libpq/bin` et `/opt/homebrew/opt/postgresql@<N>/bin` (paquets « keg-only »,
  hors du `PATH`), `/opt/homebrew/opt/mysql-client/bin`, `/opt/homebrew/opt/mysql-client@<V>/bin`,
  `/opt/homebrew/bin`, les mêmes sous `/usr/local` (Mac Intel),
  `/Applications/Postgres.app/Contents/Versions/*/bin`, `/Library/PostgreSQL/<N>/bin`,
  `/usr/local/mysql/bin`. Sur macOS, une app lancée depuis le Finder n'hérite pas du `PATH` du
  shell : les emplacements connus et les dossiers ajoutés comptent plus que le `PATH`. On ne
  lance pas le shell de connexion de l'utilisateur pour lire son `PATH` (effets de bord, lenteur).
- **Processus** : Windows `CREATE_NO_WINDOW` (pas de console qui clignote), `TerminateProcess`
  pour annuler, refus des `.bat` / `.cmd` ; macOS comme Linux. Pas de bac à sable App Store (qui
  interdirait de lancer un outil) : TableMax n'y est pas distribué.
- **Fichier de mot de passe** : Windows `<app_local_data_dir>\run\`, protégé par les ACL du
  profil (libpq ne vérifie pas les droits sous Windows) ; macOS `<app_local_data_dir>/run/` 0700.
- **Tests** : la découverte prend la plateforme en paramètre et ses listes sont testées sous
  Linux sur des arborescences factices ; le workflow « Portability » (#185) compile et lance ces
  tests unitaires sous Windows et macOS ; une vraie sauvegarde Windows / macOS entre dans la liste
  de vérification manuelle de la distribution (`docs/notes/distribution-01-manual-check.md`).

## 10. Questions ouvertes pour le propriétaire

Le plan ne dépend d'aucune réponse ; chaque point a un choix par défaut (§7).
1. **Restauration** à l'étape 2 (choix fait) — ou faut-il avancer au moins `pg_restore` pour les
   archives PostgreSQL dans l'étape 1 ?
2. **Outils embarqués** comme TablePlus (refusé, D2), au moins pour Windows et macOS ?
3. **Confirmation d'une sauvegarde** sur une connexion protégée (choix fait, comme TablePlus),
   ou seulement sous `ConfirmAll` comme une simple lecture ?
4. **Fichier final 0600** (choix fait) ou droits par défaut du système ?
5. **MySQL `VerifyFull` à travers SSH** : refus (choix fait) ou `VERIFY_CA` avec une note visible ?
6. **Format par défaut** PostgreSQL *Custom* (choix fait, comme TablePlus) ou *Plain SQL* ?
7. Un **champ d'options libres** limité à une liste autorisée dès l'étape 1 ?

## 11. Laissé au constructeur

- La mise en page exacte de la fenêtre et de la section des réglages, les textes exacts (dans
  `src/lib/strings.ts`), la commande d'installation affichée par système.
- Les expressions qui lisent l'étape courante dans la sortie de chaque outil, tant qu'une ligne
  inconnue ne casse rien.
- Le détail de la sonde de taille et de la compression (tailles de tampon), tant que la mémoire
  reste bornée et que la progression respecte la cadence du socle `transfer`.
- Les causes d'échec reconnues dans la sortie des outils (au minimum : mot de passe refusé,
  serveur injoignable, version refusée, verrou non obtenu, droit manquant).
