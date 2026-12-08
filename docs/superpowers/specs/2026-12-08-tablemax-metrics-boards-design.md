# TableMax — Metrics boards : feuille de route, et étape 1 « Valeur, tableau, barres, lignes »

Date : 2026-12-08 · Statut : à valider · Epic : #10 · Spec parente : `2026-10-16-tablemax-design.md`
(§3 « prévu plus tard » : metrics boards ; §4 règles de sécurité).
Plan : `docs/superpowers/plans/2026-12-08-tablemax-metrics-boards-01.md`.
Référence fonctionnelle : la page publique « Metrics Board » de la documentation de TablePlus, lue le
2026-12-08 (tableplus.com/docs/gui-tools/metrics-board). Rien n'en est repris (code, textes,
icônes) ; ce qui en diffère est dit et justifié au §7.

## 1. Intention et pourquoi

Un **board** est une page de widgets alimentés chacun par une requête SQL de lecture et
rafraîchis à leur rythme : un nombre (commandes du jour, connexions actives), un tableau (les dix
dernières erreurs), un histogramme (ventes par pays), une courbe (inscriptions par heure, ou le
nombre de connexions relevé toutes les 5 s).

- **Pourquoi** : aujourd'hui, suivre un chiffre veut dire garder un onglet SQL ouvert et relancer
  `Ctrl+Enter` à la main ; les mêmes cinq requêtes de surveillance (Magento : commandes en
  attente, file des index, tâches cron en échec) sont retapées chaque matin. TablePlus a ce
  « Metrics Board » ; l'epic #10 le demande, avec une bibliothèque de graphiques choisie pour son
  poids.
- **Succès de l'étape 1** : sur une connexion PostgreSQL, MySQL, MariaDB ou SQLite, la palette
  ouvre l'onglet « Metrics Board » ; on crée un board « Magento », on y ajoute un nombre, un
  tableau, des barres et une courbe, chacun avec sa requête et son rythme ; on les place et les
  dimensionne à la souris ou au clavier ; le board se rafraîchit seul sans jamais empiler les
  requêtes, s'arrête quand on ne le regarde pas, et se retrouve à l'identique au redémarrage.
  Aucune requête d'un widget ne peut écrire dans la base, même par une fonction.

## 2. Constats sur le code existant (les points d'appui)

- **Sessions SQL dédiées** (`SessionManager::open_sql_session[_on]`, commandes
  `sql_session_open` / `sql_session_close` / `sql_cancel`) : une connexion à part, à travers le
  tunnel du workspace, avec les règles du trousseau, comptée dans le trafic, fermée avec le
  workspace, annulable (`BatchCtl`, `request_cancel`, boucle de renvoi). La liste des process
  (plan `2026-12-08-tablemax-process-list-01.md`, décision P1) s'en sert pour répondre quand la
  connexion de navigation est occupée ; les boards font de même (décision M3).
- **Connexion de navigation** (`browse`, `on_browse`) : une seule connexion par workspace pour la
  grille, la barre latérale et la complétion, occupée en exclusivité pendant un commit. Y faire
  tourner des widgets toutes les secondes ralentirait tout le reste.
- **Classement des instructions** (`safety::classify`) : strict et prudent (une instruction est
  une lecture seulement si elle commence par `SELECT`, `WITH`, `VALUES`, `TABLE`, `SHOW`,
  `EXPLAIN` sans `ANALYZE`… et ne contient ni écriture, ni verrou, ni code après un `;`), mais
  **les fonctions ne sont pas inspectées** : `SELECT f()` est une lecture même si `f` écrit, et
  `SELECT set_config(…)` change un réglage de session. D'où une deuxième barrière côté base
  (décision M4).
- **Safe mode** (`workspace_safe_mode`, `needs_confirmation`) : `ConfirmWrites` ne demande rien
  pour une lecture, `ConfirmAll` demande pour toute instruction ; le backend refuse un appel non
  confirmé (`ConfirmationRequired`) avant d'envoyer quoi que ce soit.
- **Résultats** : `Session::execute` décode et plafonne à `MAX_RESULT_ROWS` (10 000) lignes
  gardées, le reste est lu et jeté ; `ResultSet.truncated` le dit. `CellValue` garde les entiers
  au-delà de 2^53 et les décimaux en texte exact.
- **Stockage** : `app.db` (`ConnectionStore`, migrations par `PRAGMA user_version`, fichier
  0600, `secure_delete`), où vivent déjà l'historique et la session restaurable ; l'historique
  part avec sa connexion (`ConnectionStore::delete`), les requêtes sauvegardées aussi
  (`saved_queries::remove_connection_dir`).
- **Onglets** : `Tab` est une union (`table`, `query`) dans `stores/workspaces.ts` ; seul
  l'onglet actif est monté (`TabContent key={active.id}`) ; l'état qui doit survivre au
  changement d'onglet vit dans un store (`queryRuns`) ; la session restaurable saute les types
  d'onglet inconnus (`KNOWN_TAB_KINDS`), ce qui rend un nouveau type compatible avec une version
  plus ancienne.
- **Interface réutilisable** : `DataGrid` en lecture seule (résultats SQL), `SqlEditor`
  (CodeMirror, complétion du catalogue, `Mod+Enter`), `ConfirmRunDialog` (liste d'instructions,
  bandeau d'environnement), `ConfirmDialog`, `MenuButton`, `ResizeEdge` (le bord de la barre
  latérale : glisser, ou flèches une fois focalisé — le modèle du clavier pour la disposition),
  `useLiveEnv` (mode effectif), `softDisabled`, `tip`.
- **Couleurs** : seulement par les tokens de `src/styles/tokens.css`, contrastes vérifiés par
  `tokens.test.ts` ; aucun token « graphique » n'existe encore.
- **Couche de capacités** (`driver::Capabilities`, `capabilitiesOf`) : l'interface décide
  d'après des drapeaux ; les plans du jour éteignent un nouveau drapeau jusqu'à la dernière tâche
  (décision C1 de la spec server-admin).
- **Aucune bibliothèque de graphiques** dans `package.json`.

## 3. Feuille de route

| # | Étape | Contenu |
|---|---|---|
| 1 | **Valeur, tableau, barres, lignes** (ce plan) | Onglet « Metrics Board » par workspace, boards enregistrés par connexion dans `app.db` (créer, renommer, dupliquer, supprimer) ; widgets **Value**, **Table**, **Bar**, **Line** (courbe tirée du résultat, ou série construite par les rafraîchissements successifs) ; une requête de lecture et un rythme par widget (Off, 1 s … 30 min) ; grille de 12 colonnes, glisser / redimensionner à la souris et au clavier, verrou ; session dédiée en lecture seule, une requête à la fois, pause quand le board n'est pas visible, recul après erreur, délai maximal ; plafonds ; PostgreSQL, MySQL, MariaDB, SQLite. |
| 2 | **Entrées, paramètres, partage** | Widgets d'entrée (champ texte, liste fixe ou alimentée par une requête, bouton) reliés aux widgets par des **paramètres liés** (`:pays`, jamais remplacés dans le texte, décision M15) ; rafraîchissement « sur événement » ; camembert ; valeur avec écart à la précédente ; **export / import d'un board en fichier** `.tablemaxboard` (JSON, boîte d'enregistrement de l'epic #12 `transfer::dialog`), avec à l'import la liste des requêtes montrée avant la première exécution ; dupliquer un board vers une autre connexion. |
| 3 | **Confort et volume** | Barres empilées / horizontales, aires, deuxième axe ; délai maximal et nombre de lignes réglables par widget ; deuxième session pour les widgets lents ; séries longues (uPlot, décision M9) ; mode présentation (plein écran, sans chrome) ; échantillonnage en arrière-plan en option ; base PostgreSQL choisie par board ; raccourci clavier et entrée dans la barre d'outils si le propriétaire le veut. |
| 4 | **Autres moteurs** | Widgets MongoDB (pipelines d'agrégation, après l'étape 3 de l'epic #7), Redis (#6) avec leurs propres règles de lecture seule. |
| — | **Exclu** | Widgets qui écrivent (l'« Importer » et l'« Exporter » de TablePlus : l'import et l'export de fichiers sont l'affaire de l'epic #12, dans ses dialogues) ; assistant IA (aucune donnée ne quitte la machine) ; contenu distant (polices, tuiles, scripts) ; envoi des résultats ailleurs que vers l'écran. |

## 4. Étape 1 : objectifs

### Ouvrir et organiser
- **Point d'entrée** : action de palette « Metrics Board » sur un workspace connecté qui a la
  capacité `boards` (PostgreSQL, MySQL, MariaDB, SQLite ; pas MongoDB). Elle ouvre, ou active,
  **l'onglet board du workspace** (un seul par workspace, décision M2). Pas de raccourci à
  l'étape 1 (M16).
- **Liste des boards** à gauche de l'onglet (comme la liste de la fenêtre de TablePlus) : les
  boards de la connexion, triés par nom ; « New Board » (nom libre unique, « Board 1 »,
  « Board 2 »… par défaut), « Rename », « Duplicate » (« <nom> copy », widgets copiés avec de
  nouveaux identifiants), « Delete » (confirmé). Un clic affiche le board ; le titre de l'onglet
  est le nom du board.
- **Persistance** : chaque modification (widget ajouté, modifié, déplacé, verrou, nom) est
  enregistrée tout de suite ; l'onglet est restauré avec la session (le board affiché) ; un board
  supprimé ou disparu laisse place au premier de la liste, ou à l'état vide.

### Widgets
Chaque widget a un **titre**, un **type**, une **requête**, un **rythme**, une **place** sur la
grille et des **options de colonnes** (`labelColumn`, `valueColumns`, `xAxis`).

- **Value** : la valeur de la colonne de valeur (la première colonne numérique de la première
  ligne par défaut, sinon la première colonne), en grand ; la colonne d'étiquette, si elle est
  choisie, en ligne de détail. Nombres groupés par milliers ; décimaux et grands entiers gardés
  exacts (jamais arrondis par un `Number`).
- **Table** : le résultat dans la grille en lecture seule (`DataGrid` : virtualisée, copie,
  clavier).
- **Bar** : une barre par ligne ; la colonne d'étiquette donne les catégories (la première
  colonne non numérique par défaut), chaque colonne de valeur une série (toutes les colonnes
  numériques restantes par défaut, six au plus), barres groupées, zéro toujours sur l'axe,
  valeurs négatives sous l'axe.
- **Line**, deux modes d'axe X :
  - **Column** (comme TablePlus) : la colonne d'étiquette donne l'axe X — échelle de temps pour
    une colonne date / heure, numérique pour une colonne de nombres, catégories sinon ; une
    courbe par colonne de valeur ;
  - **Time of refresh** : la requête renvoie une ligne ; à chaque rafraîchissement, chaque
    colonne de valeur ajoute un point (heure de fin de la requête, valeur) à sa série. Les points
    vivent en mémoire tant que l'onglet est ouvert (500 au plus par widget), jamais sur disque ;
    une pause du board laisse un trou visible dans la courbe.
- **Nombres** : une valeur est numérique si c'est un entier, un flottant, un décimal, ou un texte
  qui s'écrit entièrement comme un nombre (`SHOW GLOBAL STATUS` de MySQL renvoie ses valeurs en
  texte) ; `NULL` fait un trou ; le reste est ignoré par les graphiques avec une note.
- **États d'un widget** : en cours (indicateur discret), à jour (« Updated 12 s ago », durée de
  la requête en infobulle), en erreur (message dans le widget, en `role="alert"`, bouton
  « Retry » ; **les dernières données restent affichées**, marquées périmées), à confirmer
  (safe mode `ConfirmAll`, §M5), « No rows », résultat tronqué (note « Showing the first 1,000
  rows »), colonnes nommées introuvables (note qui les nomme).
- **Accessibilité des graphiques** : un graphique est une image SVG nommée (`role="img"`,
  `aria-label` du type « Bar chart, 12 categories, 2 series ») suivie d'une légende en texte ;
  « Show data » le remplace par un vrai tableau HTML (en-têtes, toutes les valeurs) ; les séries
  se distinguent sans la couleur (marqueurs et tirets différents pour les courbes, ordre et
  légende pour les barres) ; aucune animation.
- **Éditeur de widget** (dialogue) : titre, type, requête (l'éditeur SQL de l'application, avec
  complétion ; `Mod+Enter` lance l'aperçu), rythme, et après un aperçu les colonnes (étiquette,
  valeurs, axe X des courbes) ; l'aperçu montre le widget tel qu'il sera ; « Save » enregistre ;
  une requête qui n'est pas une lecture est refusée avec un message clair (à l'aperçu comme à
  l'enregistrement).

### Requêtes : lecture seule, une à la fois, bornées
- **Une seule instruction de lecture** par widget (`safety::classify` = `Read`), vérifiée à
  l'enregistrement du board **et** à chaque exécution, côté backend.
- **Session dédiée par onglet board**, ouverte au premier besoin et gardée tant que l'onglet est
  ouvert (y compris quand on passe sur un autre onglet), fermée avec l'onglet ; préparée à
  l'ouverture (délai maximal côté serveur, SQLite en `query_only`) et réservée aux widgets.
- **Transaction en lecture seule à chaque exécution** (PostgreSQL `BEGIN READ ONLY`, MySQL /
  MariaDB `START TRANSACTION READ ONLY`), toujours terminée par `ROLLBACK` : une fonction qui
  écrit échoue, un réglage changé par `set_config` est annulé (décision M4).
- **Une requête à la fois** sur la session du board : jamais deux requêtes en vol, ni pour un
  widget ni pour le board.
- **Plafonds** : 1 000 lignes par widget (tronqué et signalé), 100 barres par graphique, six
  séries, 500 points par série « Time of refresh », 50 widgets par board, requête de 64 Kio au
  plus, nom et titre de 120 caractères.
- **Délai maximal** de 30 s par requête : posé côté serveur (PostgreSQL `statement_timeout`,
  MySQL `max_execution_time`, MariaDB `max_statement_time`) et doublé côté TableMax (annulation à
  35 s, pour SQLite et pour une requête qui contournerait le réglage du serveur) ; un dépassement
  est une erreur du widget (« The query took longer than 30 s »).
- **Hors historique** : les requêtes des widgets ne vont pas dans l'historique de la connexion
  (M11).

### Rafraîchissement
- **Rythmes** : Off (chargé à l'ouverture du board, puis seulement à la demande), 1 s, 2 s, 5 s,
  10 s, 30 s, 1 min, 5 min, 15 min, 30 min ; Off par défaut pour un nouveau widget.
- **Délai fixe après la fin** : le prochain tour d'un widget part `rythme` après la fin du
  précédent, jamais pendant ; un retard ne se rattrape pas en rafale.
- **Ordre** : quand plusieurs widgets sont dus, le plus en retard passe d'abord, un à la fois.
- **Pause** : quand l'onglet board n'est pas l'onglet actif du workspace actif, quand la fenêtre
  est cachée (`document.visibilityState`), ou par le bouton « Pause » ; à la reprise, chaque
  widget en retard tourne une fois.
- **Erreurs** : erreur SQL ou délai dépassé → nouvel essai après un recul (5 s, 10 s, 20 s… au
  plus 5 min, jamais plus tôt que le rythme), remis à zéro par un succès ; requête refusée
  (`Invalid` : pas une lecture) → le widget s'arrête jusqu'à sa modification ; connexion perdue →
  la session est rouverte une fois, sinon un bandeau « Connection lost » avec « Retry » met le
  board en pause ; confirmation exigée → board en pause (§M5).
- **À la demande** : « Refresh » d'un widget (menu), « Refresh All » du board ; un clic répété
  pendant qu'un tour attend ne l'ajoute pas deux fois.
- **Fermeture** : fermer l'onglet annule la requête en cours puis ferme la session ; fermer le
  workspace ferme tout.

### Disposition
- **Grille de 12 colonnes**, lignes de hauteur fixe (80 px à 100 %), largeur suivant l'onglet ;
  taille d'un widget de 2 à 12 colonnes et de 2 à 12 lignes ; tailles par défaut : Value 3 × 2,
  Table / Bar / Line 6 × 4 ; un nouveau widget prend la première place libre.
- **Souris** : glisser l'en-tête déplace, glisser le coin bas-droit redimensionne, par cases ;
  l'emplacement visé est dessiné pendant le geste ; les widgets touchés sont poussés vers le bas,
  puis tout remonte (pas de trou, jamais de chevauchement).
- **Clavier** (même modèle que le bord de la barre latérale) : chaque widget a un bouton
  « Move <titre> » et un bouton « Resize <titre> » ; une fois focalisés, les flèches déplacent
  d'une case ou changent la taille d'une case ; chaque pas est annoncé par une région
  `aria-live` (« Sales: column 4, row 2 », « Sales: 6 columns by 4 rows »).
- **Verrou** (« Lock ») : enregistré avec le board ; verrouillé, ni poignées ni gestes.

### Couleurs
- Six tokens de série `--chart-1` … `--chart-6`, plus `--chart-grid` et `--chart-axis`, définis
  pour les deux thèmes ; chaque couleur de série atteint 3:1 sur `--content` (objet graphique,
  WCAG 1.4.11), vérifié par `tokens.test.ts` ; textes des axes et légendes en `--text-2`
  (4,5:1) ; aucune couleur en dur dans les composants.

## 5. Non-objectifs et anti-objectifs de l'étape 1

**Non-objectifs** (étapes suivantes, §3) : entrées et paramètres, camembert, export / import de
board, boards partagés entre connexions, réglages par widget du délai ou du plafond, plusieurs
sessions par board, échantillonnage en arrière-plan, mode présentation, MongoDB et Redis,
raccourci clavier d'ouverture, annuler / rétablir dans l'édition du board.

**Anti-objectifs** (échec même si « ça marche ») :
- Une requête de widget écrit dans la base, ou change durablement un réglage de la session
  (directement, par une fonction, ou par plusieurs instructions).
- Deux requêtes d'un même board en vol en même temps, ou des tours qui s'empilent après une
  lenteur ; un board caché qui continue d'interroger la base.
- La grille, la barre latérale ou un commit attend à cause d'un widget (les widgets ne passent
  jamais par `browse`).
- Un widget tourne sans confirmation sur une connexion en `ConfirmAll`.
- L'interface gèle sur un gros résultat (plafond appliqué côté backend) ou sur une requête lente
  (tout est asynchrone et annulable).
- Des données de la base écrites sur disque par les boards (seules les définitions le sont ; les
  séries « Time of refresh » restent en mémoire), ou envoyées ailleurs qu'à l'écran.
- Une couleur hors tokens, un graphique sans équivalent textuel, une information portée par la
  couleur seule.
- Une dépendance de graphiques lourde ou sous une licence incompatible avec la GPL-3.0.

## 6. Architecture

### Flux
1. La palette ouvre l'onglet board (`openBoardTab`) ; `BoardTab` lit `boards_list(connectionId)`
   puis `board_get(boardId)`.
2. `useBoardRunner` ouvre la session du board (`board_session_open(workspaceId)` : connexion
   dédiée + préparation en lecture seule) et règle l'ordonnanceur avec les widgets.
3. À chaque tour, l'ordonnanceur choisit un widget dû ; le runner appelle
   `board_query(sessionId, sql, confirmed)` ; le backend vérifie (session de board, lecture,
   safe mode), prend l'exclusivité de la session, exécute dans une transaction en lecture seule
   annulée, plafonne, renvoie un `StatementOutcome` ; le runner range le résultat dans le store
   `boardRuns` (qui survit au changement d'onglet), puis replanifie.
4. Une modification (éditeur, disposition, verrou, nom) appelle `board_save(board)` ; le backend
   valide tout le board (formes, bornes, chaque requête lue comme une lecture dans le dialecte de
   la connexion) et l'enregistre, ou renvoie la version enregistrée si elle a changé entre-temps.
5. Fermer l'onglet : `sql_cancel` puis `sql_session_close`.

### Modules
- Backend : `src-tauri/src/boards.rs` (types, validation, stockage dans `app.db`) ;
  `src-tauri/src/driver/readonly.rs` (préparation de session et exécution en lecture seule, par
  dialecte, sur `&dyn Session` : aucun changement des traits) ; `manager.rs` (sessions de board,
  `board_query`, CRUD), `commands.rs`, `store.rs` (migration, suppression avec la connexion).
- Frontend : `src/features/boards/` — `charts/` (échelles, barres, courbes, tableau de repli),
  `layout.ts` + `BoardGrid.tsx` (grille), `scheduler.ts` + `useBoardRunner.ts` (rafraîchissement),
  `widgetData.ts` + `widgets/` (corps des widgets), `BoardTab.tsx`, `BoardList.tsx`,
  `WidgetFrame.tsx`, `WidgetEditor.tsx` ; `src/stores/boardRuns.ts`.

### Modèle (JSON dans `app.db`, `version` 1)

```json
{
  "id": "7f0c…", "connectionId": "c41a…", "name": "Magento", "version": 1,
  "locked": false, "updatedAt": 1765190000000,
  "widgets": [
    { "id": "a1…", "title": "Pending orders", "kind": "value",
      "sql": "SELECT count(*) FROM sales_order WHERE state = 'pending'",
      "refreshSecs": 60, "layout": { "x": 0, "y": 0, "w": 3, "h": 2 },
      "options": { "labelColumn": null, "valueColumns": [], "xAxis": "column" } },
    { "id": "b2…", "title": "Connections", "kind": "line",
      "sql": "SHOW GLOBAL STATUS LIKE 'Threads_connected'",
      "refreshSecs": 5, "layout": { "x": 3, "y": 0, "w": 6, "h": 4 },
      "options": { "labelColumn": null, "valueColumns": ["Value"], "xAxis": "refreshTime" } }
  ]
}
```

Table `boards(id TEXT PRIMARY KEY, connection_id TEXT NOT NULL, name TEXT NOT NULL, json TEXT
NOT NULL, updated_at INTEGER NOT NULL, UNIQUE(connection_id, name))`, migration `user_version`
suivante.

### Commandes
`boards_list(connection_id)`, `board_get(board_id)`, `board_save(board)` →
`BoardSaveOutcome::{Saved, Changed}`, `board_delete(board_id)`,
`board_session_open(workspace_id)`, `board_query(session_id, sql, confirmed)` ; fermeture et
annulation par les commandes existantes `sql_session_close`, `sql_cancel`.

## 7. Décisions (prises par l'architecte, à contester au besoin)

- **M1 — Boards rangés par connexion dans `app.db`, validés par le backend.** La requête d'un
  widget dépend du dialecte, des schémas et des tables d'une base : un board n'a de sens que sur
  sa connexion. TablePlus garde des boards globaux qui tournent sur la connexion du workspace qui
  les ouvre ; c'est la question ouverte 1. `app.db` plutôt que des fichiers (comme les requêtes
  sauvegardées) : transactionnel, déjà privé (0600, `secure_delete`), à côté de la session qui
  désigne le board ; l'export en fichier vient à l'étape 2. Le document est **typé et validé par
  le backend** (pas opaque comme `session_state`) : chaque requête y est lue comme une lecture à
  l'enregistrement, et l'import de l'étape 2 passera par la même validation. Les boards partent
  avec leur connexion, comme l'historique et les requêtes sauvegardées (leurs requêtes peuvent
  contenir des valeurs).
- **M2 — Un onglet « Metrics Board » par workspace, avec la liste des boards à sa gauche.**
  TablePlus ouvre une fenêtre à part avec sa liste ; TableMax n'a qu'une fenêtre (spec v1 §3),
  l'onglet en tient lieu, avec la même liste. Un seul onglet board par workspace : une seule
  session de board à la fois, des tours qui ne se concurrencent pas, et un geste simple (la
  palette l'active s'il existe). Restauré avec la session (`{ kind: "board", boardId }`) ; une
  version plus ancienne le saute (`KNOWN_TAB_KINDS`).
- **M3 — Une session dédiée en lecture seule par onglet board.** Mêmes raisons que P1 de la
  liste des process : la connexion de navigation sert la grille et la barre latérale, un widget
  lent ne doit pas les bloquer, et un commit qui attend un verrou ne doit pas figer le board. On
  réutilise les sessions SQL (tunnel, trousseau, trafic, fermeture, annulation) avec un drapeau
  « board » : `execute_batch` la refuse, `board_query` refuse les autres. Coût : une connexion de
  plus tant que l'onglet est ouvert (comme un onglet SQL). La session reste ouverte quand on
  change d'onglet (pas de reconnexion à chaque retour) ; elle suit la base courante du workspace
  PostgreSQL (rouverte après un changement de base).
- **M4 — Lecture seule en quatre barrières.**
  1. `safety::classify` doit dire `Read`, à l'enregistrement et à chaque exécution (une seule
     instruction ; pas d'écriture, de verrou ni de `SET`) ;
  2. chaque exécution est entourée d'une **transaction en lecture seule terminée par `ROLLBACK`**
     (PostgreSQL `BEGIN READ ONLY`, MySQL / MariaDB `START TRANSACTION READ ONLY`) : une fonction
     qui écrit échoue dans la base ; un `SET` ou `set_config` fait pendant la transaction est
     annulé par le `ROLLBACK` (documentation PostgreSQL de `SET`), donc la préparation de la
     session ne peut pas être défaite ;
  3. SQLite : la session est ouverte avec `PRAGMA query_only = ON` (un pragma à effet de bord
     n'est pas appelable dans un `SELECT`) ;
  4. la session est réservée aux widgets (M3).
  **Limite assumée et écrite dans l'aide** : une lecture peut encore avoir des effets qui ne sont
  pas des écritures de données (`pg_cancel_backend`, `pg_terminate_backend`, verrous consultatifs,
  `GET_LOCK()`, `SLEEP()`) ; les boards de l'étape 1 sont écrits par l'utilisateur lui-même, qui
  peut lancer les mêmes requêtes dans l'éditeur SQL. L'import de l'étape 2 montrera les requêtes
  avant leur première exécution.
- **M5 — Safe mode.** Les widgets ne lisent que : `ConfirmWrites` (défaut d'une base `prod`) ne
  demande rien. `ConfirmAll` (« confirmer toute requête ») est respecté sans rendre le board
  inutilisable : le board s'ouvre en pause avec un bandeau « This connection confirms every
  query » et un bouton « Start » qui montre `ConfirmRunDialog` avec **toutes** les requêtes et
  leurs rythmes ; la confirmation vaut pour ces textes exacts tant que l'onglet est ouvert ; un
  widget dont la requête change (édition) redemande la sienne, l'aperçu de l'éditeur aussi. Le
  backend applique la garde commune : `board_query` non confirmé sur une connexion `ConfirmAll`
  → `ConfirmationRequired` (message `"0"`) avant tout envoi ; un mode resserré pendant que le
  board tourne le remet en pause.
- **M6 — Ordonnanceur dans l'interface, délai fixe, une requête à la fois.** Comme le
  rafraîchissement de la liste des process : l'interface sait ce qui est visible (onglet actif,
  fenêtre cachée), ce qui est confirmé, et où afficher ; le backend reste sans état de
  planification. Un module pur (`scheduler.ts`, horloge injectée) décide ; un hook l'exécute.
  Délai fixe après la fin (pas de cadence fixe) : une requête lente espace les tours au lieu de
  les empiler. Une seule file par board, le plus en retard d'abord : avec une seule connexion,
  c'est le seul ordre honnête. Recul exponentiel après erreur (5 s → 5 min) pour ne pas marteler
  une base en difficulté.
- **M7 — Délai maximal de 30 s, côté serveur et côté TableMax.** Le réglage du serveur arrête la
  requête là où elle coûte (PostgreSQL `statement_timeout` ; MySQL `max_execution_time`, qui ne
  vise que les `SELECT` en lecture, exactement nos requêtes ; MariaDB `max_statement_time`) ; le
  délai de secours de TableMax (35 s, annulation par le chemin existant) couvre SQLite et une
  requête qui contournerait le réglage (indice `MAX_EXECUTION_TIME` de MySQL). Un `Cancelled`
  que personne n'a demandé est rapporté comme dépassement de délai (`Query`). Non réglable à
  l'étape 1 (question ouverte 4).
- **M8 — Plafonds fixes** (§4). 1 000 lignes : un widget affiche un résumé, pas une table entière
  (et la grille d'un onglet SQL reste là pour ça) ; le pilote lit encore jusqu'à 10 000 lignes
  avant de couper, d'où la note qui invite à agréger ou à ajouter un `LIMIT`. Six séries : six
  couleurs distinctes et contrastées dans les deux thèmes, au-delà les courbes ne se lisent plus.
  Rythmes dans une liste fixe (1 s à 30 min, comme TablePlus), pas une saisie libre.
- **M9 — Graphiques en SVG, écrits dans TableMax ; pas de bibliothèque à l'étape 1.** Besoin :
  barres groupées et courbes, ≤ 1 000 points, axes simples. Mesures du 2026-12-08 (npm) :
  - **uPlot** 1.6.32, MIT, sans dépendance, 51 Ko minifié / 22 Ko gzip, canvas : le meilleur
    candidat si une étape demande des séries longues (milliers de points), mais un canvas ne lit
    pas les tokens CSS sans pont, ne se teste pas dans jsdom et n'offre rien à un lecteur
    d'écran ;
  - **Chart.js** 4.6.3, MIT, 222 Ko / 75 Ko gzip, canvas : trop lourd pour deux types de
    graphiques ;
  - **Recharts** 3.11.3, MIT, SVG, mais tire Redux Toolkit, Immer, reselect et d'autres : poids et
    surface hors de proportion ;
  - **ECharts** 6.1.0, Apache-2.0 (compatible GPL-3.0), 60 Mo décompressé : hors sujet.
  Toutes ces licences sont compatibles avec la GPL-3.0-or-later du projet. Le SVG maison (quelques
  centaines de lignes : échelles linéaire, temps et catégories, ticks « ronds », barres, chemins,
  marqueurs) lit les tokens par des classes (`fill-chart-1`), se teste dans jsdom, porte
  `role="img"` et son tableau de repli, et ne coûte aucune dépendance. Si l'étape 3 a besoin de
  séries longues, uPlot sera ajouté pour les courbes seulement, derrière la même interface
  (`ChartData`).
- **M10 — Grille maison de 12 colonnes, poussée vers le bas puis remontée.** Le comportement le
  plus prévisible (celui des tableaux de bord courants) : on ne perd jamais un widget sous un
  autre, aucun trou ne reste. Le clavier reprend le modèle de `ResizeEdge` (focaliser, puis
  flèches) plutôt qu'un « mode déplacement » ou des raccourcis du registre : les flèches n'y
  agissent que sur le bouton focalisé, ce ne sont pas des raccourcis réassignables, et aucun
  nouveau scope de raccourcis n'est nécessaire. Annonces `aria-live` à chaque pas. Verrou comme
  TablePlus. Pas de bibliothèque de grille (react-grid-layout et consorts n'offrent pas de
  clavier accessible et ne lisent pas nos tokens).
- **M11 — Requêtes des widgets hors historique.** Un widget à 5 s remplirait les 1 000 entrées de
  l'historique en une heure et en chasserait tout le reste ; la requête est visible dans le
  widget, son éditeur, et sur le serveur.
- **M12 — Deux modes pour l'axe X des courbes.** « Column » est le comportement de TablePlus
  (choisir la colonne X) ; « Time of refresh » répond au besoin « suivre un chiffre dans le
  temps » sans table d'historique côté serveur. Les points restent en mémoire : aucune donnée de
  la base n'est écrite sur disque par les boards.
- **M13 — Enregistrement optimiste.** Le même board peut être ouvert dans deux workspaces de la
  même connexion : `board_save` compare `updatedAt` avec la version enregistrée et renvoie
  `Changed(stored)` au lieu d'écraser ; l'interface recharge le board et l'annonce. Résultat typé
  plutôt qu'un message d'erreur à reconnaître.
- **M14 — Capacité `boards` éteinte jusqu'à la dernière tâche** (même règle que C1 de la spec
  server-admin) : les commandes marchent et sont testées avant que l'interface ne s'allume ; le
  backend décide d'après le dialecte (MongoDB → `Invalid`), pas d'après le drapeau.
- **M15 — Paramètres de l'étape 2 : liés, jamais remplacés dans le texte.** TablePlus insère le
  texte d'une entrée dans la requête (`'$country'`, guillemets à la charge de l'utilisateur) :
  une apostrophe tapée change la requête. TableMax liera les paramètres (`:pays` réécrit en `$1`
  ou `?` par un lexer qui ignore chaînes et commentaires, valeurs passées comme `SqlParam`). Écrit
  dès maintenant pour que le modèle de l'étape 1 n'ait rien à défaire.
- **M16 — Pas de raccourci d'ouverture à l'étape 1.** La palette suffit à un geste quotidien ; un
  raccourci global prend une combinaison à tout le monde (et TablePlus n'en a pas par défaut) ;
  « Refresh All » est un bouton, pas une reprise de `tab.reload` (raccourci du scope `tableTab`,
  qui changerait de sens).
- **M17 — Pas d'annuler / rétablir pour l'édition du board à l'étape 1.** Chaque suppression de
  widget ou de board est confirmée ; un déplacement se défait aux flèches.

## 8. Questions ouvertes pour le propriétaire

Aucune ne bloque le plan ; chaque réponse serait une petite issue de suivi.

1. **Boards par connexion** (M1) ou **globaux comme TablePlus** (exécutés sur la connexion du
   workspace qui les ouvre) ?
2. **Rythme par défaut** d'un nouveau widget : Off (choix) ou 30 s ?
3. **Pause quand le board n'est pas visible** (choix, trous dans les courbes « Time of
   refresh ») ou rafraîchissement en arrière-plan ?
4. **Délai maximal** de 30 s fixe, ou réglable par widget dès maintenant ?
5. **Points d'entrée** : un bouton dans la barre d'outils, ou un raccourci, en plus de la
   palette ?
6. **`ConfirmAll`** : une confirmation par démarrage du board (choix M5) ou une par
   rafraîchissement (le board devient manuel) ?
7. **Onglet unique** par workspace (M2) ou un onglet par board ?

## 9. Laissé au constructeur

- Les instructions exactes de préparation et de transaction par version de serveur, dans le
  respect de M4 et M7, prouvées par les tests d'intégration.
- L'algorithme des ticks (pas « ronds » 1-2-5, pas de temps de la seconde au mois), le format des
  libellés de dates (une date sans fuseau s'affiche telle qu'écrite, jamais décalée), la largeur
  des marges et de la légende.
- Les icônes (`lucide-react`), la mise en page exacte des barres d'outils et de l'éditeur, les
  libellés hors ceux nommés ici.
- La forme du délai de secours dans le manager (minuterie qui appelle l'annulation existante sans
  abandonner l'exécution en cours, pour que `ROLLBACK` passe toujours).
