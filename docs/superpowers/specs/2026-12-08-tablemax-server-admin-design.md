# TableMax — Administration du serveur : liste des process (#15) et utilisateurs et privilèges (#14)

Date : 2026-12-08 · Statut : à valider · Epics : #15 (process list), #14 (users and privileges) ·
Spec parente : `2026-10-16-tablemax-design.md` (§3 « prévu plus tard » : liste des process,
gestion des utilisateurs ; §4 règles de sécurité).
Plans : `docs/superpowers/plans/2026-12-08-tablemax-process-list-01.md` (partie A, #15) et
`docs/superpowers/plans/2026-12-08-tablemax-user-management-01.md` (partie B, #14).
Référence fonctionnelle : la documentation publique de TablePlus (pages « Process List » et
« User Management »), lue le 2026-12-08 ; `docs/research/2026-10-16-tableplus-linux-analysis.md`
(TablePlus a des dialogues `process list` et `user management MySQL/PG`, et des actions
`open_process_list`, `open_user_management`). Rien n'en est repris (code, textes, icônes).

## 1. Intention et pourquoi

Deux outils d'administration du serveur, rangés ensemble parce qu'ils partagent les mêmes
moteurs (PostgreSQL, MySQL, MariaDB), le même placement dans l'interface (un dialogue ouvert
depuis le workspace) et les mêmes règles (lecture d'abord, toute écriture sous le safe mode,
aucun secret qui circule).

- **Liste des process (#15)** : voir ce qui tourne sur le serveur (sessions, requêtes, temps,
  attente), retrouver la requête lente ou la transaction qui bloque, et l'arrêter — sans ouvrir
  un autre outil. Usage quotidien réel : un import Magento qui verrouille une table, un `SELECT`
  oublié sans `LIMIT`, une transaction laissée ouverte par un script.
- **Utilisateurs et privilèges (#14)** : répondre à « qui a accès à quoi » et « pourquoi ce
  compte ne peut pas faire ça » : liste des comptes et rôles, leurs attributs, leurs rôles,
  leurs privilèges par portée. La modification viendra ensuite (§B.1).
- **Succès de l'étape 1 (les deux)** : sur une connexion PostgreSQL, MySQL ou MariaDB (directe ou
  par SSH), `Ctrl+.` ouvre la liste des process, on filtre, on trie par durée, on arrête une
  requête ou une connexion après confirmation (et sous le safe mode d'une base `prod`) ; la
  palette ouvre « Users and Privileges », on parcourt les comptes et on lit leurs privilèges.
  Aucun mot de passe ni empreinte de mot de passe ne quitte le serveur vers l'interface.

## 2. Constats sur le code existant (les points d'appui)

- **Sessions SQL dédiées** (`SessionManager::open_sql_session`, commande `sql_session_open`) :
  une connexion à part, à travers le tunnel du workspace, avec les règles de trousseau, fermée
  avec le workspace, annulable (`cancel`). C'est le support naturel d'une liste des process
  qui doit répondre même quand la connexion de navigation (`browse`) est occupée.
- **Connexion de navigation** (`browse`, `on_browse`) : lectures de métadonnées avec reconnexion
  automatique ; occupée en exclusivité pendant un commit de la grille (`changes_apply` attend
  par exemple un verrou de ligne).
- **Safe mode** (`safety.rs`, `workspace_safe_mode`) : toute nouvelle écriture doit passer par
  `safety::needs_confirmation` avec le mode le plus strict (enregistré / ouvert), et refuser
  avec `ConfirmationRequired` avant d'envoyer quoi que ce soit (règle de `src-tauri/CLAUDE.md`).
  `safety::classify` classe `SELECT pg_cancel_backend(…)` comme une lecture (les fonctions ne
  sont pas inspectées) : un arrêt de process doit donc être compté comme écriture explicitement,
  comme le fait `changes_apply`.
- **Historique** (`history.rs`) : les instructions exécutées y vont, sauf celles qui peuvent
  porter un mot de passe (`has_credentials` : mots `IDENTIFIED` ou `PASSWORD`).
- **Couche de capacités** (`driver::Capabilities`, `capabilitiesOf` côté interface) : l'interface
  décide d'après des drapeaux, jamais d'après le dialecte.
- **Dialogues** : `ConfirmRunDialog` (safe mode, liste d'instructions), `ConfirmDialog`,
  `SettingsDialog` ; un dialogue `aria-modal="true"` coupe les raccourcis des onglets
  (`isModalOpen`). La grille (`DataGrid`) sait s'afficher en lecture seule (résultats SQL).
- **Constat hors périmètre** (issue candidate, non traitée ici) : le texte des onglets SQL est
  enregistré tel quel par la restauration de session (`session_state`, champ `sql`). Un
  `CREATE USER … IDENTIFIED BY '…'` tapé dans un onglet finit donc dans `app.db`, alors que
  l'historique l'écarte. Cela pèse dans la décision U1 (aucune écriture de compte à l'étape 1,
  et jamais de mot de passe à faire taper dans l'éditeur SQL).

---

## Partie A — Liste des process (#15)

### A.1 Feuille de route

| # | Étape | Contenu |
|---|---|---|
| 1 | **Liste et arrêt** (ce plan) | Dialogue « Process List » (`Ctrl+.`, palette) sur sa propre connexion ; sessions du serveur normalisées (id, utilisateur, hôte, base, application, état, attente, durée, durée de transaction, requête) ; filtre texte, filtre de base, masquer inactifs / arrière-plan ; tri ; rafraîchir et rafraîchissement automatique ; « Kill Query » et « Kill Connection » sur une ou plusieurs lignes, toujours confirmés, sous le safe mode ; PostgreSQL, MySQL, MariaDB. |
| 2 | **Diagnostic des blocages** | Colonne « bloqué par » et arbre des attentes (PostgreSQL `pg_blocking_pids()`, MySQL / MariaDB verrous InnoDB par `performance_schema` / `information_schema.INNODB_TRX`) ; âge de transaction pour MySQL ; « arrêter le bloqueur » ; `EXPLAIN FOR CONNECTION` (MySQL) ; ouvrir la requête d'un process dans un onglet SQL ; arrêter tous les process d'un utilisateur ou d'une base. |
| 3 | **Autres moteurs et confort** | MongoDB `currentOp` / `killOp` (prévu à l'étape 4 MongoDB, #7, qui réutilisera ce dialogue) ; SQL Server avec son driver ; nom de programme `TableMax` dans les attributs de connexion MySQL ; bouton dans la barre d'outils si le propriétaire le veut. |
| — | **Exclu** | Arrêt de processus au niveau du système d'exploitation ; toute action qui ne passe pas par une instruction SQL visible et confirmée. |

### A.2 Étape 1 : objectifs

- **Ouvrir** : action de palette « Process List » et raccourci `Ctrl+.` (`⌘.` sur macOS, comme
  TablePlus), sur un workspace connecté dont la connexion a la capacité `processes`
  (PostgreSQL, MySQL, MariaDB). SQLite et MongoDB : l'action n'apparaît pas et le raccourci ne
  fait rien.
- **Connexion propre** : le dialogue ouvre une session dédiée (celle des onglets SQL) à
  l'ouverture et la ferme à la fermeture ; la liste répond donc même pendant un commit bloqué
  ou une page lente. Sa propre session n'apparaît pas dans la liste et ne peut pas être arrêtée.
- **Colonnes** (normalisées par le backend) : `ID`, `User`, `Host`, `Database`, `Application`
  (PostgreSQL), `State` (PostgreSQL `state`, MySQL `Command`), `Waiting` (PostgreSQL
  `wait_event_type: wait_event`, MySQL `State`), `Time` (secondes dans l'état courant),
  `Transaction` (PostgreSQL, secondes depuis `xact_start`), `Query`. Une session de fond
  (PostgreSQL `backend_type` autre que `client backend`, threads système MySQL / MariaDB) et une
  session inactive (PostgreSQL `idle`, MySQL `Sleep`) sont marquées.
- **Filtrer et trier** : recherche texte (utilisateur, hôte, base, application, état, requête) ;
  liste « All databases » / une base ; « Hide idle » et « Hide background », cochés par défaut ;
  clic sur un en-tête pour trier ; tri par défaut : durée décroissante.
- **Rafraîchir** : bouton « Refresh » ; « Auto refresh » : Off (défaut), 2 s, 5 s, 10 s ; jamais
  deux lectures en même temps. Le compteur affiche « n of m processes ».
- **Arrêter** : sélection d'une ou plusieurs lignes (par leurs numéros, comme la grille) puis
  « Kill Query » (l'instruction en cours s'arrête, la session reste connectée :
  `pg_cancel_backend`, `KILL QUERY`) ou « Kill Connection » (la session est fermée et sa
  transaction annulée : `pg_terminate_backend`, `KILL CONNECTION`). Une confirmation montre
  toujours les instructions exactes qui partiront ; sur une connexion protégée par le safe mode
  elle porte en plus le bandeau d'environnement et de mode. Le résultat de chaque arrêt
  (succès, process introuvable, droit refusé) s'affiche, puis la liste se rafraîchit.
- **Copier** : la grille en lecture seule garde ses copies habituelles (cellules, lignes).
- **Droits** : une note fixe rappelle que seules les sessions visibles par le compte sont
  listées (MySQL sans `PROCESS` ne voit que les siennes ; PostgreSQL masque le texte des
  requêtes des autres rôles sans `pg_read_all_stats`). Les erreurs de droits à l'arrêt
  s'affichent par ligne.
- **Nom d'application** : les connexions PostgreSQL de TableMax s'annoncent
  `application_name = TableMax`, pour se reconnaître dans la liste (et dans les outils du DBA).

### A.3 Non-objectifs et anti-objectifs

**Non-objectifs** (étapes 2 et 3) : arbre des blocages, verrous, `EXPLAIN` d'un process, ouvrir
la requête dans un onglet, arrêts groupés par utilisateur ou base, MongoDB, SQL Server,
détection des droits du compte, bouton dans la barre d'outils.

**Anti-objectifs** (échec même si « ça marche ») :
- Un arrêt part sans confirmation, ou sans le safe mode d'une base `prod`, ou vise un autre
  process que celui affiché (identifiant construit autrement que depuis un entier typé).
- La liste gèle l'interface ou attend la connexion de navigation.
- La liste s'arrête elle-même ou arrête sa propre session.
- Une écriture de l'étape 1 autre que les deux arrêts (aucun `SET`, aucun `KILL` d'une autre
  forme).

### A.4 Décisions (partie A)

- **P1 — Une session dédiée, ouverte avec le dialogue.** TablePlus fait de même (« sa propre
  connexion au serveur »). La raison concrète : le cas d'usage principal est un commit ou une
  requête bloqués ; la connexion de navigation est alors justement occupée. On réutilise les
  sessions des onglets SQL (tunnel, trousseau, secrets tenus, fermeture avec le workspace,
  annulation) au lieu d'un nouveau type de connexion. Coût : une connexion de plus pendant que
  le dialogue est ouvert.
- **P2 — Un dialogue modal, pas un onglet.** Comme TablePlus (une feuille sur le workspace) ;
  pas de nouveau type d'onglet, ni de restauration de session à prévoir. Le dialogue occupe
  presque toute la fenêtre (grille confortable).
- **P3 — Deux actions d'arrêt.** TablePlus n'offre que l'arrêt de la requête ; l'epic demande
  aussi la connexion (une transaction `idle in transaction` qui tient des verrous ne s'arrête
  qu'en fermant la session).
- **P4 — Confirmation toujours, safe mode en plus.** Un arrêt est irréversible (la transaction
  de l'autre session est perdue) : la confirmation est montrée même avec le safe mode désactivé
  (TablePlus ne demande qu'en safe mode ; règle de sécurité prioritaire). Côté backend, l'arrêt
  passe par la garde commune : chaque cible compte comme une écriture
  (`StatementClass::Write`, jamais `safety::classify`), un appel non confirmé sur une connexion
  protégée est refusé (`ConfirmationRequired`) avant toute instruction.
- **P5 — Instructions affichées = instructions envoyées.** Le backend construit le texte à
  partir de l'identifiant entier typé (`SELECT pg_cancel_backend(1234)`, `KILL QUERY 1234`) ;
  la confirmation affiche ce texte, obtenu du backend (`processes_kill_sql`), pas une copie
  écrite côté interface. Un identifiant PostgreSQL au-delà de `i32::MAX`, ou au-delà de
  2^53 − 1 (limite d'un nombre JavaScript), est refusé.
- **P6 — Historique.** Les instructions d'arrêt vont dans l'historique de la connexion (trace
  de qui a été arrêté et quand), comme une exécution d'onglet SQL ; les lectures de la liste
  n'y vont pas.
- **P7 — Défauts de la liste.** Inactifs et sessions de fond masqués (TablePlus ne montre que
  les sessions actives sur PostgreSQL), tri par durée décroissante (la requête la plus longue en
  haut : c'est ce qu'on cherche), rafraîchissement automatique désactivé (pas de requêtes
  répétées sur une base `prod` sans le vouloir), choix gardé le temps de la session de l'app.
- **P8 — MySQL / MariaDB : `SHOW FULL PROCESSLIST`.** Disponible et non déprécié sur MySQL 8 /
  9 et MariaDB 10 / 11, texte complet de la requête ; colonnes lues par leur nom (MariaDB ajoute
  `Progress`). L'identifiant de la session de la liste vient de `CONNECTION_ID()`.
  PostgreSQL : `pg_stat_activity` (colonnes présentes depuis PostgreSQL 10), sauf
  `pg_backend_pid()`.
- **P9 — Pas de détection des droits du compte** à l'étape 1 : une note fixe et les erreurs par
  ligne suffisent ; détecter `PROCESS` / `pg_read_all_stats` demande des requêtes par moteur
  pour un gain faible.
- **P10 — Sélection multiple** (comme TablePlus) : la confirmation liste une instruction par
  cible ; chaque arrêt est indépendant (un échec n'empêche pas les suivants).

---

## Partie B — Utilisateurs et privilèges (#14)

### B.1 Feuille de route

| # | Étape | Contenu |
|---|---|---|
| 1 | **Lecture** (ce plan) | Dialogue « Users and Privileges » (palette) : liste des comptes et rôles (recherche, comptes système masqués), et pour le compte choisi : attributs (onglet General), privilèges par portée (onglet Privileges), rôles dont il est membre et membres (onglet Roles). PostgreSQL, MySQL, MariaDB. Aucune écriture. |
| 2 | **Rôles et privilèges, sans secret** | `GRANT` / `REVOKE` à toutes les portées, appartenance aux rôles, attributs PostgreSQL (sauf mot de passe), verrouillage MySQL / MariaDB, limites de ressources, `CREATE ROLE` / `DROP ROLE` (rôles sans connexion, donc sans mot de passe), `DROP USER`. Modifications en attente avec le SQL généré (comme le panneau de la grille, Plan 3), « Apply » sous le safe mode et confirmé, une instruction à la fois (le DDL MySQL n'est pas transactionnel), instructions dans l'historique. |
| 3 | **Comptes et mots de passe** | Création de comptes qui se connectent, changement de mot de passe, expiration : le chemin du secret, avec les règles fixées dès maintenant en B.4 (U9). |
| 4 | **Compléments** | Privilèges par défaut PostgreSQL (`ALTER DEFAULT PRIVILEGES`), privilèges effectifs (hérités par les rôles, dépliés), privilèges proxy MySQL, vue `SHOW GRANTS` (avec masquage de l'empreinte que MariaDB y écrit), copie en SQL, utilisateurs et rôles MongoDB (lecture). |
| — | **Exclu** | Garder ou proposer d'enregistrer le mot de passe d'un compte créé (TableMax ne garde que les secrets de ses propres connexions) ; afficher une empreinte de mot de passe sous quelque forme que ce soit. |

### B.2 Étape 1 : objectifs

- **Ouvrir** : action de palette « Users and Privileges » sur un workspace connecté qui a la
  capacité `users` (PostgreSQL, MySQL, MariaDB). Pas de raccourci (TablePlus n'en a pas). Un
  dialogue modal, deux volets, comme la fenêtre de TablePlus.
- **Liste (volet gauche)** : chaque compte avec son type (`User` : peut se connecter ; `Role`),
  l'hôte pour MySQL / MariaDB (`name@host`), un badge « Locked » quand il est verrouillé ;
  recherche ; « Show system accounts » (décoché par défaut) : rôles prédéfinis `pg_*`, comptes
  internes `mysql.sys`, `mysql.session`, `mysql.infoschema`, `mariadb.sys`.
- **General** : attributs du compte avec leur libellé. PostgreSQL : superuser, inherit, create
  role, create database, can login, replication, bypass RLS, limite de connexions, validité du
  mot de passe (date d'expiration, pas le mot de passe). MySQL / MariaDB : plugin
  d'authentification (son nom), verrouillé, mot de passe expiré, dernier changement et durée de
  vie du mot de passe (MySQL), limites de ressources (requêtes, mises à jour, connexions par
  heure, connexions simultanées), exigence TLS, rôle par défaut et `max_statement_time`
  (MariaDB).
- **Privileges** : un tableau `Scope` (Global, Database, Schema, Table, Column, Routine,
  Sequence), `Object`, `Privilege`, `Grantable`, `Via` (vide pour un privilège accordé
  directement ; `owner` pour un objet que le rôle possède ; `PUBLIC` pour ce que tout le monde
  reçoit), filtrable par portée et par texte. PostgreSQL : privilèges sur les bases (toutes),
  et dans la base courante du workspace (nommée en tête) sur les schémas, tables, vues,
  séquences, colonnes et fonctions. MySQL / MariaDB : global, base, table, colonne, routine.
- **Roles** : rôles dont le compte est membre (avec l'option d'administration) et, pour un rôle,
  ses membres ; un clic sélectionne ce compte dans la liste.
- **Compte aux droits restreints** : MySQL / MariaDB sans lecture de `mysql.user` → la liste ne
  contient que le compte courant, avec une note qui dit pourquoi ; une partie illisible (rôles,
  routines) est signalée par une note au lieu d'échouer. PostgreSQL : catalogues lisibles par
  tous, pas de restriction.
- **Lecture seule assumée** : une ligne en pied du dialogue dit que la modification arrive plus
  tard ; aucun champ éditable hormis la recherche et les filtres.

### B.3 Non-objectifs et anti-objectifs

**Non-objectifs** : toute écriture (étapes 2 et 3) ; `SHOW GRANTS` et `SHOW CREATE USER` ;
privilèges hérités dépliés ; privilèges par défaut ; MongoDB ; SQLite (pas d'utilisateurs).

**Anti-objectifs** (échec même si « ça marche ») :
- Une empreinte ou un mot de passe (PostgreSQL `rolpassword`, `pg_authid`, `pg_shadow` ;
  MySQL / MariaDB `authentication_string`, `Password`, `Priv` entier de `mysql.global_priv`,
  `SHOW GRANTS` de MariaDB, `SHOW CREATE USER`) est lu, renvoyé à l'interface, journalisé ou
  écrit dans un message d'erreur.
- Un nom de compte ou d'hôte entre dans le texte SQL autrement que comme paramètre lié.
- Une instruction d'écriture part du serveur depuis ce dialogue.
- Le dialogue échoue entièrement parce qu'une partie des catalogues est illisible.

### B.4 Décisions (partie B)

- **U1 — L'étape 1 n'écrit rien.** Décision honnête, pas une prudence de principe :
  1. Le besoin quotidien est la lecture (« pourquoi ce compte Magento n'a pas `TRIGGER` ? ») ;
     la modification des comptes est rare et lourde de conséquences.
  2. Les écritures sont très différentes d'un moteur à l'autre (compte `user@host` MySQL,
     rôles MariaDB contre rôles MySQL 8, attributs PostgreSQL, privilèges de colonne et de
     routine, DDL non transactionnel de MySQL) : chacune demande génération SQL, aperçu, tests
     par version ; c'est une étape entière (étape 2), pas une case à cocher de l'étape 1.
  3. Le chemin du mot de passe n'existe pas encore : un secret saisi dans l'interface qui part
     vers une commande autre que la connexion, avec ses règles (U9). Le faire à moitié serait
     pire que ne pas le faire.
  4. L'écriture reste possible aujourd'hui par l'éditeur SQL, sous le safe mode ; mais il ne faut
     pas y pousser l'utilisateur pour les mots de passe (constat du §2 sur la restauration de
     session) : le dialogue ne propose donc pas de « modèle SQL » à compléter.
  Ce qui serait sûr et petit (verrouiller un compte, révoquer un privilège) attend l'étape 2
  pour arriver avec son panneau de modifications et sa confirmation, au lieu de boutons isolés.
- **U2 — Sources.** PostgreSQL : `pg_roles` (vue publique qui masque le mot de passe ; jamais
  `pg_authid`), `pg_auth_members`, et les ACL éclatées par `aclexplode(coalesce(acl,
  acldefault(…)))` (privilèges explicites, ou par défaut quand l'ACL est vide, ce qui fait
  apparaître ceux du propriétaire). MySQL / MariaDB : `mysql.user` en colonnes nommées, jamais
  `*` (MariaDB : une clé absente de la vue se lit par `JSON_VALUE(Priv, '$.<clé>')` sur
  `mysql.global_priv`, jamais `Priv` entier) ; privilèges par `information_schema`
  (`USER_PRIVILEGES`, `SCHEMA_PRIVILEGES`, `TABLE_PRIVILEGES`, `COLUMN_PRIVILEGES`, qui montrent
  tout avec le droit de lire `mysql`, sinon les lignes du compte courant) et `mysql.procs_priv`
  pour les routines ; rôles par `mysql.role_edges` (MySQL) ou `mysql.roles_mapping` (MariaDB),
  à défaut `information_schema.APPLICABLE_ROLES`. Pas de `SHOW GRANTS` : MariaDB y écrit
  l'empreinte du mot de passe (`IDENTIFIED BY PASSWORD '*…'`).
- **U3 — MariaDB reconnu par la version du serveur** (`VERSION()` contient `MariaDB`), pas par le
  driver choisi dans le formulaire (beaucoup de connexions « MySQL » visent un MariaDB).
- **U4 — PostgreSQL : privilèges sur les objets de la base courante du workspace** (les
  catalogues `pg_class`, `pg_namespace`, `pg_proc` sont par base) ; les privilèges de base
  (`pg_database`) couvrent toutes les bases. Les lignes `PUBLIC` ne sont gardées que pour les
  bases et les schémas (sinon chaque fonction en ajoute une, `EXECUTE` par défaut). Les
  privilèges hérités par appartenance ne sont pas dépliés (étape 4) ; l'onglet Roles dit de qui
  le compte hérite.
- **U5 — Sur la connexion de navigation** (`on_browse`), comme les métadonnées : lectures
  courtes de catalogues, reconnexion automatique, pas de connexion en plus.
- **U6 — Plafond de 5 000 lignes de privilèges**, avec une note « liste tronquée » ; la liste
  des comptes n'est pas plafonnée.
- **U7 — Attributs en clé / valeur** (`key` stable, valeur texte), libellés dans
  `src/lib/strings.ts` par clé : une forme commune aux trois moteurs, sans type par moteur côté
  interface.
- **U8 — Notes de limitation typées** (`ownAccountOnly`, `rolesHidden`, `routinesHidden`),
  traduites par l'interface, plutôt que des phrases du backend.
- **U9 — Règles fixées dès maintenant pour l'étape 3 (mots de passe)**, pour qu'elle ne parte pas
  dans une mauvaise direction :
  - le mot de passe est saisi dans un champ dédié (`type="password"`, sans autocomplétion),
    gardé seulement dans l'état local du composant, envoyé une fois par la commande d'écriture,
    effacé ensuite ; jamais dans un store, `localStorage`, le document de session, l'historique,
    les logs ou un message d'erreur ;
  - l'aperçu SQL montre `'<hidden>'` à sa place ; le backend construit l'instruction réelle
    depuis la commande typée (compte, mot de passe), jamais depuis un texte SQL envoyé par
    l'interface ; le type Rust qui le porte a un `Debug` écrit à la main (`<redacted>`) et son
    test, comme `HeldSecret` ;
  - PostgreSQL : envoi d'une empreinte SCRAM-SHA-256 calculée côté client
    (`postgres_protocol::password::scram_sha_256`), pour que le mot de passe en clair
    n'atteigne ni le serveur ni ses journaux (`log_statement`) ;
  - MySQL / MariaDB : le mot de passe en littéral dans l'instruction (échappé selon le
    `sql_mode` de la session, que le driver connaît), jamais par une variable de session
    (`SET @p = …` n'est pas masqué dans les journaux du serveur) ; le masquage des mots de passe
    dans les journaux de chaque version visée est vérifié à cette étape ;
  - ces instructions ne vont jamais dans l'historique (`history::has_credentials` le fait déjà).

---

## 3. Décisions communes aux deux parties

- **C1 — Deux capacités** : `processes` et `users` dans `driver::Capabilities` (vraies pour
  PostgreSQL, MySQL, MariaDB ; fausses pour SQLite et MongoDB), mises à `false` partout par la
  première tâche de chaque plan et passées à `true` par la dernière : la fonction reste
  invisible tant qu'elle n'est pas complète (même idée que le drapeau expérimental de MongoDB).
  Le backend, lui, décide d'après le dialecte de la session (SQLite → `Invalid`), pas d'après
  le drapeau : les commandes fonctionnent et sont testées avant que l'interface ne s'allume.
- **C2 — Code SQL par moteur dans `src-tauri/src/driver/`** (`processes.rs`, `accounts/`), en
  fonctions sur `&dyn Session` (comme `catalog.rs` et `dml.rs`) : aucun changement des traits
  `Session` / `SessionBase`, les drivers ne bougent pas (sauf `application_name` PostgreSQL).
- **C3 — Dialogues de workspace** ouverts par une requête du store `chrome` (comme
  `settingsRequest`) et montés par `WorkspaceView` pour le workspace actif ; `role="dialog"`,
  `aria-modal="true"`, `Escape` ferme, focus rendu à la fermeture (`useRestoreFocus`).
- **C4 — Grille** : les tableaux (process, privilèges) utilisent `DataGrid` en lecture seule
  (virtualisée, copie, clavier) ; tri côté interface.
- **C5 — Tests** : pile de test existante (PostgreSQL 16, MySQL 8.4, MariaDB 11.4), chaque test
  d'intégration boucle sur les URLs ; les comptes de test sont créés par les tests eux-mêmes
  (noms uniques `tmx_…`, mot de passe de test documenté `tablemax`) et supprimés à la fin.

## 4. Questions ouvertes pour le propriétaire

Aucune ne bloque les plans ; chaque réponse se traduirait par une petite issue de suivi.

1. **`Ctrl+.` et le sélecteur d'emoji** : GTK (et peut-être WebKitGTK dans un champ éditable)
   associe `Ctrl+.` à son sélecteur d'emoji. La vérification manuelle le teste dans l'éditeur
   SQL et dans un champ ; en cas de conflit, quel autre raccourci (proposition :
   `Ctrl+Shift+.`) ?
2. **Dialogue ou onglet** pour la liste des process (un onglet resterait ouvert pendant qu'on
   travaille) ?
3. **Confirmer chaque arrêt même sans safe mode** (choix P4), ou seulement en safe mode comme
   TablePlus ?
4. **Étape 1 de #14 en lecture seule** (U1) : faut-il avancer verrouiller / déverrouiller un
   compte ou révoquer un privilège avant le reste de l'étape 2 ?
5. **Points d'entrée** : un bouton dans la barre d'outils ou dans le popover de connexion, en
   plus de la palette et du raccourci ?
6. **`application_name = TableMax`** sur toutes les connexions PostgreSQL : d'accord pour que les
   serveurs voient ce nom ?
7. **Défauts de la liste** (P7) : inactifs masqués, rafraîchissement automatique désactivé ?

## 5. Laissé au constructeur

- Requêtes SQL exactes par moteur et par version, dans le respect des sources (U2, P8) et des
  anti-objectifs.
- Mise en forme des durées, largeur des colonnes, icônes (`lucide-react`), libellés exacts hors
  ceux nommés ici.
- Le détail de l'exclusivité de la session de la liste (refus d'un appel concurrent, annulation
  à la fermeture du dialogue).
