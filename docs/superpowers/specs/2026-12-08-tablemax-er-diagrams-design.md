# TableMax — Diagrammes ER : feuille de route, et étape 1 « Lire un schéma »

Date : 2026-12-08 · Statut : à valider · Epic : #9 · Spec parente : `2026-10-16-tablemax-design.md`
(§3 « prévu plus tard » : diagrammes ER ; §4 anti-objectifs) · Interface :
`2026-10-19-tablemax-ui-redesign-design.md` (onglets, jetons, anneau de focus).
Références fonctionnelles : TablePlus (module `diagram` et action `open_diagram` de la version
Linux, `docs/research/2026-10-16-tableplus-linux-analysis.md` ; sous macOS, le greffon officiel
« Diagram Generator » du dépôt public `TablePlus/diagram-plugin`, lu le 2026-12-08 pour son
comportement seulement). Rien n'en est repris : ni code, ni nom, ni icône, ni texte d'interface.

## 1. Intention et pourquoi

- **Aujourd'hui** : les clés étrangères se lisent table par table (section Foreign keys de la vue
  Structure, liens de la grille). Comprendre une base inconnue (Magento : plus de 300 tables) ou
  retrouver « qui pointe sur `sales_order` » oblige à ouvrir des dizaines d'onglets ou à écrire
  des requêtes sur le catalogue.
- **Référence** : TablePlus ouvre un diagramme dans un onglet, depuis le menu d'un élément de la
  barre latérale : tout le schéma (« Generate Diagram ») ou les éléments choisis (« … selected
  Items »), rendu localement (une page embarquée, sans service distant). On reprend ces gestes et
  cet emplacement, avec nos propres choix de rendu (§5).
- **Succès de l'étape 1** : sur PostgreSQL, MySQL, MariaDB et SQLite, en direct ou via SSH,
  l'utilisateur ouvre le diagramme d'un schéma de plusieurs centaines de tables en quelques
  secondes (annulable), le voit disposé automatiquement, le parcourt (déplacer, zoomer, glisser
  les tables) sans saccade, retrouve une table, n'affiche qu'elle et ses voisines, saute à ses
  données, retrouve ses positions au prochain lancement, exporte une image PNG ou SVG — au clavier
  comme à la souris, avec une alternative en liste pour les lecteurs d'écran. Rien n'est écrit en
  base.

## 2. Feuille de route

Chaque étape est utilisable seule et a son propre plan ; seule l'étape 1 est planifiée
(`docs/superpowers/plans/2026-12-08-tablemax-er-diagrams-01.md`).

| # | Étape | Contenu |
|---|---|---|
| 1 | **Lire un schéma** (ce document, §3) | Onglet diagramme par schéma (tables, colonnes, clés primaires, clés étrangères, cardinalités) ; lecture groupée et annulable du catalogue ; mise en page automatique ; déplacer, zoomer, glisser ; positions gardées par connexion + base + schéma ; rechercher et centrer une table ; « voisines seulement » ; ouvrir les données ou la structure d'une table ; export PNG et SVG ; clavier, annonces et liste accessible ; jetons de thème. |
| 2 | **Confort et grands schémas** | Mini-carte ; vues (et leurs dépendances : `pg_depend`, `VIEW_TABLE_USAGE`) ; plusieurs schémas dans un diagramme ; diagrammes nommés d'un sous-ensemble de tables (enregistrés, comme le « Empty Diagram » du greffon) ; regroupement et couleur par préfixe (`catalog_*`, `sales_*`) ; routage orthogonal des liens qui évite les tables ; chemin entre deux tables ; copie de l'image dans le presse-papiers ; lecture par voisinage pour les schémas au-delà du plafond (§5.2) ; rafraîchissement automatique après un commit de structure. |
| 3 | **Modélisation** (avec l'epic #16, étape 2 « Clés et création ») | Tirer un lien d'une colonne vers une table pour créer une clé étrangère, supprimer un lien, créer une table sur le diagramme : tout passe par les modifications en attente et l'aperçu SQL de l'édition de structure, jamais par un DDL direct ; export DBML / Mermaid. |
| 4 | **Documents** (avec l'epic #7, étape 5 « Compléments ») | Relations déduites pour MongoDB (champs `*_id` indexés, échantillon), sur le modèle « Data Modeling » de Compass (`docs/research/2026-10-19-mongodb-compass-analysis.md`, Z1). |
| — | **Exclu** | Toute écriture en base depuis le diagramme à l'étape 1 ; tout service distant de rendu ou de partage (le greffon macOS de TablePlus n'en utilise pas non plus) ; l'édition libre de formes ou de notes sans lien avec la base. |

## 3. Étape 1 : objectifs

### Ouvrir un diagramme
- **Palette** (Open Anything) : « Open ER Diagram » ouvre le diagramme du schéma courant du
  workspace ; « Show Table in Diagram » (onglet de table actif) l'ouvre centré sur cette table, en
  vue « voisines seulement ».
- **Barre latérale** : le menu d'une table gagne « Show in Diagram » (même effet que l'action
  précédente pour cette table), comme le « Generate Diagram » du menu d'élément de TablePlus.
- Un diagramme = **un onglet** (`kind: "diagram"`) par workspace et par schéma : le rouvrir
  active l'onglet existant. Titre « Diagram: <schéma> », renommable comme les autres onglets.
  L'onglet suit les règles communes : MRU, liste et recherche d'onglets, fermeture, restauration de
  session (il revient vide et relit le schéma à son activation, après la reconnexion).
- Disponible sur les connexions SQL (PostgreSQL, MySQL, MariaDB, SQLite), pas sur MongoDB
  (capacité `diagrams`).

### Lire le schéma
- À l'ouverture (et à `Ctrl+R`, l'action existante `workspace.reload`, ou au bouton Refresh),
  l'onglet lit en une fois, sur une **connexion dédiée** ouverte pour l'occasion et refermée
  ensuite, les tables du schéma, leurs colonnes (ordre de définition, type, nullabilité), leur
  clé primaire, leurs clés uniques et toutes leurs clés étrangères (§5.1). Pendant la lecture :
  « Reading schema… » et **Cancel** ; fermer l'onglet annule aussi. La navigation (barre latérale,
  grilles) n'attend jamais cette lecture.
- **Tables seulement** : les vues et vues matérialisées ne sont pas dessinées ; sur PostgreSQL, une
  table partitionnée est **une** table (ses partitions n'apparaissent pas, leurs copies de clés
  étrangères non plus).
- **Références hors du schéma** : une clé étrangère vers une table d'un autre schéma (PostgreSQL,
  MySQL / MariaDB entre bases) dessine cette table en **fantôme** (cadre en pointillés, nom
  qualifié, sans colonnes) ; une référence vers une table absente (SQLite le permet) donne un
  fantôme « not found ». Les clés étrangères d'autres schémas vers celui-ci ne sont pas lues.
- **Plafond** : au-delà de 2 000 tables, l'onglet affiche « This schema has N tables; diagrams
  show up to 2,000. » sans rien lire d'autre (§5.2).

### Voir
- Chaque table est une boîte : en-tête avec son nom, puis une ligne par colonne (nom, type en texte
  secondaire, badges `PK` et `FK` comme la vue Structure). Au-delà de 40 colonnes, les 40 premières
  plus les colonnes de clé suivantes, puis « + N more columns ». Option **Keys only** de la barre
  d'outils : seulement les colonnes de clé primaire et de clé étrangère.
- Chaque clé étrangère est un lien de la colonne (première colonne d'une clé composée) vers la
  colonne référencée, en **notation « patte d'oie »** : côté table référencée « un » (barre), avec
  un cercle « zéro ou un » quand une colonne de la clé accepte NULL ; côté table qui référence
  « plusieurs » (patte d'oie), ou « un » quand les colonnes de la clé forment la clé primaire ou une
  clé unique (relation 1:1). Une auto-référence fait une boucle sur le côté droit de la table.
- **Mise en page automatique** à la première ouverture (§5.3) : tables référencées à gauche, tables
  qui les référencent à droite, groupes de tables liées côte à côte, tables isolées rangées en
  grille par nom à la fin. Elle se calcule hors du fil de l'interface.
- **Niveaux de détail** selon le zoom : texte des colonnes à partir de 50 % ; entre 20 et 50 %,
  noms des tables seulement ; en dessous, des cadres (le nom reste écrit pour la table choisie,
  survolée ou trouvée par la recherche). Seules les tables visibles sont dessinées.
- Sélection : un clic choisit une table ; ses liens passent en couleur active, les autres
  s'estompent. Survol : mêmes liens soulignés.

### Se déplacer
- Molette : défilement (Maj : horizontal) ; `Ctrl` + molette ou pincement du pavé tactile : zoom
  autour du pointeur (10 % à 200 %). Glisser sur le fond (ou bouton du milieu) : déplacement.
  Glisser une table : la déplace ; ses liens suivent.
- Barre d'outils : zoom arrière, pourcentage (clic : 100 %), zoom avant, **Fit** (tout le diagramme
  dans la vue), **Reset layout** (oublie les positions enregistrées et refait la mise en page).

### Trouver, voisines, ouvrir
- Champ **Find table** de la barre d'outils : filtre la liste du panneau, surligne les tables
  trouvées ; `Enter` centre la première et la choisit. Taper une lettre quand le diagramme a le
  focus commence une recherche dans ce champ.
- **Neighbours** : n'affiche que la table choisie et ses voisines (tables qu'elle référence et qui
  la référencent), profondeur 1 ou 2, disposées à part autour d'elle (§5.3, décision D11).
  Revenir à « All tables » retrouve la disposition enregistrée.
- **Ouvrir** : double-clic sur une table, `Enter` sur la table qui a le focus, ou bouton
  « Open Data » du panneau → onglet de table (épinglé) de cette table ; « Open Structure » →
  même onglet en vue Structure. Un fantôme ouvre la table de l'autre schéma.

### Panneau « Tables » (et alternative accessible)
- Panneau latéral repliable (bouton de la barre d'outils, état gardé sur la machine) : la liste
  des tables du diagramme (filtrée par la recherche, virtualisée), et pour la table choisie : ses
  colonnes (nom, type, clé, nullabilité) dans un vrai tableau, « References » et « Referenced by »
  (boutons qui choisissent et centrent l'autre table, avec le nom de la clé et ses colonnes), les
  boutons Open Data / Open Structure / Show neighbours.
- Ce panneau porte **toute** l'information du dessin sous forme de texte : un lecteur d'écran ou un
  utilisateur au clavier peut tout parcourir sans le canvas.

### Clavier et lecteurs d'écran
- Le diagramme est une zone focalisable (`Tab`), décrite (« Diagram of schema public: 312 tables,
  455 relationships »). Le canvas lui-même est caché aux technologies d'assistance.
- Touches **de la zone** (touches de widget fixes, comme les flèches de la grille ; pas d'action du
  registre des raccourcis) : flèches = table voisine dans cette direction ; `Home` / `End` =
  première / dernière table par nom ; `Enter` = ouvrir les données ; `Space` = choisir ;
  `Shift` + flèches = déplacer la table de 16 px (enregistré comme un glisser) ; `+` / `-` = zoom ;
  `0` = Fit ; `Escape` = désélectionner ; une lettre = recherche. La table qui a le focus porte
  l'anneau de focus à deux tons et la vue la suit.
- Une région `aria-live="polite"` annonce la table atteinte : nom, nombre de colonnes, tables
  référencées et référençantes (« orders, 12 columns, references customers, referenced by
  order_items and 2 more »).
- Couleurs uniquement par jetons ; les liens et bords de tables ont un contraste d'au moins 3:1
  sur le fond, les textes 4,5:1 ; le centrage animé respecte `prefers-reduced-motion`.

### Positions
- Dès que l'utilisateur déplace une table, les positions de **toutes** les tables du diagramme
  sont gardées sur la machine, par connexion + base + schéma (comme les colonnes de la grille,
  #155), avec la vue (zoom, déplacement). Au retour, le diagramme reprend ces positions ; une table
  nouvelle est posée à droite de l'ensemble, une table disparue est oubliée, et une ligne le dit
  (« 3 new tables placed on the right. Reset layout to rearrange. »).
- La vue « Neighbours » n'enregistre pas ses positions (elle est recalculée à chaque fois).

### Export
- Bouton **Export** : « PNG image… » ou « SVG image… ». On exporte **ce qui est affiché** (toutes
  les tables, ou les voisines ; « Keys only » respecté) en entier, au détail maximal, quel que soit
  le zoom, dans le thème courant, sans sélection ni surlignage.
- La boîte d'enregistrement native s'ouvre (depuis Rust) avec le nom `<schéma>-diagram.png`
  (`<table>-neighbours.svg` en vue voisines) ; à la fin, « Saved <nom> » et **Copy path**.
- PNG : 2 × la taille du diagramme, réduite pour tenir dans 16 384 px de côté et 64 millions de
  pixels ; en dessous de 0,5 × : refus avec « Too large for PNG; export as SVG ». SVG : vectoriel,
  texte en clair, sans script, sans lien, sans police embarquée.

## 4. Non-objectifs et anti-objectifs de l'étape 1

### Non-objectifs (étapes suivantes, §2)
Vues, plusieurs schémas, diagrammes nommés, mini-carte, groupes et couleurs, routage orthogonal,
copie dans le presse-papiers, PDF ou impression, toute édition (clé étrangère, table, colonne),
notes, DBML / Mermaid, MongoDB, raccourci clavier d'ouverture, rafraîchissement automatique.

### Anti-objectifs (échec même si « ça marche »)
- **Une écriture en base** depuis le diagramme ; une instruction qui n'est pas une lecture du
  catalogue.
- **Une interface qui gèle** : lecture du schéma bloquante ou impossible à annuler, mise en page
  sur le fil de l'interface, rendu qui redessine des milliers de textes hors de la vue, une
  lecture du diagramme qui fait attendre la grille ou la barre latérale.
- **N + 1 requêtes** : une requête par table sur PostgreSQL ou MySQL (300 tables via SSH = des
  centaines d'allers-retours).
- **Un chemin de fichier venu du webview**, une permission Tauri ajoutée, un fichier exporté
  incomplet sous le nom choisi.
- Du **contenu distant** (police, script, image, service de rendu) ou un SVG exporté qui en
  appelle ; un SVG qui contient un script, un lien ou du HTML.
- Une **clé étrangère fausse** : colonnes inversées d'une clé composée, lien en double (partitions
  PostgreSQL), lien perdu (référence à une autre casse sur MySQL ou SQLite).
- Un diagramme qu'on ne peut pas parcourir au clavier, ni lire avec un lecteur d'écran.
- Une régression des onglets, de la restauration de session, de la barre latérale ou des drivers.

## 5. Le comment

### 5.1 La lecture du schéma, moteur par moteur
Une méthode nouvelle du trait `Session`, `schema_graph(schema)`, renvoie un `SchemaGraph`
(tables triées par nom, avec colonnes, clé primaire, clés uniques ; liens triés par table puis
nom). Un assembleur commun (`driver/graph.rs`) range les lignes lues ; chaque driver n'écrit que
ses requêtes. Nombre de requêtes **fixe**, quel que soit le nombre de tables :

| Moteur | Requêtes |
|---|---|
| PostgreSQL | (1) le schéma existe (`pg_namespace`) et nombre de tables `relkind IN ('r','p') AND NOT relispartition` ; (2) colonnes de ces tables (`pg_attribute`, `format_type`, `attnotnull`, ordre `attnum`) ; (3) clés : `pg_index` uniques, valides, non partiels, sans partie en expression, colonnes dans l'ordre de l'index, `indisprimary` ; (4) clés étrangères `pg_constraint contype = 'f'` des tables du schéma, colonnes dans l'ordre de `conkey` / `confkey`, schéma et nom de la table référencée, actions — en gardant seulement les contraintes propres (`PG_OWN_CONSTRAINT` déjà utilisé par `table_info`) et hors partitions. |
| MySQL / MariaDB | (1) la base existe (`SCHEMATA`) et nombre de `BASE TABLE` ; (2) `TABLES` ⋈ `COLUMNS` (`COLUMN_TYPE`, `IS_NULLABLE`, `ORDINAL_POSITION`) ; (3) `STATISTICS` `NON_UNIQUE = 0` (une partie fonctionnelle sans `COLUMN_NAME` écarte la clé ; un index unique à préfixe compte) ; (4) `KEY_COLUMN_USAGE` ⋈ `REFERENTIAL_CONSTRAINTS` `REFERENCED_TABLE_NAME IS NOT NULL`, ordre `ORDINAL_POSITION`. Toujours `TABLE_SCHEMA = ?` (égalité simple, qui permet au serveur de ne pas ouvrir les autres bases) doublée de la comparaison `BINARY` déjà utilisée par `catalog`. |
| SQLite | Deux appels bloquants (`with_conn`) : le premier vérifie le schéma et compte ses tables (plafond vérifié entre les deux) ; le second lit la liste des tables de `<schéma>.sqlite_schema`, puis par table `pragma_table_info`, `pragma_index_list` / `pragma_index_info` (uniques, non partiels) et `pragma_foreign_key_list` — en mémoire, sans réseau : la lecture par table est sûre et isole une table illisible (module de table virtuelle absent), listée sans colonnes avec une note. |

L'assembleur : garde l'ordre de définition des colonnes ; écarte une clé qui nomme une colonne
inconnue ; complète les colonnes cibles d'une clé SQLite écrite sans colonnes (`REFERENCES p`)
par la clé primaire de `p` ; quand la table référencée n'existe pas sous son nom exact mais
existe à une casse près (MySQL avec `lower_case_table_names` 1 ou 2, SQLite), la relie à cette
table ; nomme les clés SQLite comme `table_info` (`<table>_<colonnes>_fkey`).

### 5.2 Où et comment la lecture tourne
- L'onglet ouvre une **session SQL dédiée** (`sql_session_open`, la même que celle d'un onglet SQL
  ou de la liste des process), appelle `schema_graph(sessionId, schema)`, puis ferme la session.
  Le manager exécute la lecture **comme un lot** de cette session : un second appel concurrent est
  refusé, et `sql_cancel(sessionId)` l'interrompt (annulation PostgreSQL, `KILL QUERY`, interruption
  SQLite, renvoyées jusqu'à la fin comme pour un lot). La connexion de navigation n'est jamais
  utilisée : une lecture lente du catalogue MariaDB n'attend pas derrière une page de grille, et
  l'annuler ne touche pas les autres lectures.
- Lecture seulement : pas de confirmation du safe mode, pas d'entrée d'historique (comme la barre
  latérale).
- Plafond `MAX_GRAPH_TABLES` = 2 000, vérifié par la première requête, avant de lire les colonnes :
  `Invalid` « schema <s> has <n> tables; diagrams show up to 2000 ».

### 5.3 Mise en page (maison, dans un Web Worker)
- Algorithme en couches simple et déterministe : auto-liens ignorés ; composantes connexes ;
  cycles cassés par un parcours en profondeur ordonné par nom ; couches par plus long chemin
  (tables référencées en couche 0, à gauche) ; nœuds intermédiaires pour les liens qui sautent
  jusqu'à 8 couches ; ordre dans chaque couche par barycentres (4 allers-retours, égalités
  départagées par nom) ; abscisses par couche (largeur de la plus large table + 96 px), ordonnées
  empilées (32 px) puis rapprochées de la moyenne des voisines sans chevauchement ; composantes
  rangées en étagères vers un rapport largeur / hauteur de 1,6, les plus grandes d'abord ; tables
  isolées en grille par nom à la fin.
- Mêmes entrées → même résultat (l'ordre des entrées n'y change rien).
- Calcul dans un **Web Worker** (fichier du bundle, même origine : la CSP `default-src 'self'` ne
  change pas ; jamais de worker `blob:`), abandonné quand le graphe change ou que l'onglet se ferme ;
  calcul sur le fil principal seulement si `Worker` n'existe pas (tests).

### 5.4 Rendu (canvas 2D maison)
- Un `<canvas>` dessiné par le code de l'onglet, comme la grille (Glide) : jetons lus à
  l'exécution, redessin à la demande (`requestAnimationFrame` seulement quand quelque chose a
  changé), aucune mise à jour React par image. Coordonnées « monde » (positions de la mise en page)
  et une vue `{x, y, zoom}`. Seules les tables et les liens qui touchent la vue sont dessinés ; le
  niveau de détail (§3 « Voir ») borne le nombre de textes dessinés quand on voit tout.
- Jetons nouveaux : `--diagram-line` (bords de tables et liens, ≥ 3:1 sur `--content` et
  `--grid-head`) et `--diagram-match` (fond de l'en-tête d'une table trouvée, texte ≥ 4,5:1) ;
  le reste vient des jetons existants (`--content`, `--grid-head`, `--text`, `--text-2`,
  `--accent-control` pour les liens actifs, `--accent` + `--focus-ring-inner` pour l'anneau de
  focus, via `drawFocusInnerBand` de la grille).
- Le même modèle de scène sert l'écran, le PNG (dessiné hors écran, par morceaux, sans culling) et
  le SVG (sérialisé depuis la scène).

### 5.5 Positions enregistrées
- `localStorage`, clé `tablemax.diagramLayouts`, forme `{ v: 1, layouts: [[clé, entrée], …] }`,
  clé = identifiant de connexion + base + schéma ; entrée = `{ positions?: {table: [x, y]},
  viewport: {x, y, zoom} }` (`positions` absent tant que rien n'a été déplacé). Écrit 400 ms après
  le dernier changement et à `pagehide`, relu avec contrôle de forme, 50 entrées au plus (la moins
  récemment changée part). Mêmes règles que les dispositions de colonnes de #155.

### 5.6 Export
- Le webview produit les octets (PNG par `canvas.toBlob`, SVG en texte) et les envoie en **corps
  brut** (`tauri::ipc::Request`, en-têtes : format et nom proposé) à une commande
  `diagram_export_save` ; Rust ouvre la boîte d'enregistrement (`transfer::dialog::pick_save` de
  l'import / export, types `Png` et `Svg` ajoutés), vérifie le contenu (signature PNG ; SVG en
  UTF-8 avec une racine `<svg`), écrit dans un fichier partiel voisin puis le renomme
  (`transfer::file`), et renvoie le nom et le chemin. Aucun chemin ne vient du webview ;
  `capabilities/default.json` reste `["core:default"]`.

## 6. Décisions (prises sans le propriétaire, à contester si besoin)

- **D1 — Étape 1 en lecture seule, un schéma, tables seulement.** *Pourquoi* : c'est l'usage
  quotidien (comprendre, retrouver) ; les vues n'ont pas de clés étrangères et encombrent ; la
  modélisation dépend de l'édition de structure (#16).
- **D2 — Ouverture comme TablePlus** : un onglet, depuis le menu d'une table (« Show in Diagram »,
  centré sur elle) et la palette ; pas de raccourci par défaut (le greffon macOS n'en a pas ;
  `open_diagram` existe sous Linux mais sa touche n'est pas documentée).
- **D3 — Une lecture groupée `Session::schema_graph`** plutôt que `table_info` par table.
  *Pourquoi* : nombre de requêtes fixe (4) ; via SSH, 300 tables × 4 requêtes de `table_info`
  coûteraient plus d'un millier d'allers-retours.
- **D4 — Session dédiée, ouverte le temps de la lecture**, comme la liste des process.
  *Pourquoi* : annulable sans toucher la navigation ; MySQL et SQLite sérialisent les appels d'une
  connexion, la grille n'attend donc pas ; aucune connexion inactive gardée par un onglet ouvert.
- **D5 — Partitions repliées, vues et vues matérialisées absentes, fantômes pour les autres
  schémas, références entrantes d'autres schémas ignorées.**
- **D6 — Plafond de 2 000 tables.** *Pourquoi* : au-delà, ni la lecture ni le dessin ne restent
  confortables ; l'étape 2 prévoit une lecture par voisinage.
- **D7 — Mise en page maison** (≈ 400 lignes, testée, déterministe, sans dépendance). Écartés,
  vérifiés le 2026-12-08 : `elkjs` 0.12.2 (licence EPL-2.0 OR GPL-3.0-or-later, compatible, mais
  1,6 Mo pour `elk.bundled.js`) ; `@dagrejs/dagre` 3.1.4 (MIT, 49 Ko minifié + `@dagrejs/graphlib`)
  — **solution de repli** si la mise en page maison déçoit, dans le même worker ; `d3-force` 3.0.1
  (ISC) — une disposition par forces range mal des boîtes rectangulaires de tailles variées.
- **D8 — Rendu canvas 2D maison.** Écartés : `@xyflow/react` 13 (MIT) — une table = des nœuds DOM
  (300 tables × leurs colonnes), export PNG par sérialisation du DOM en `foreignObject` (fragile sous
  WebKit), thème par feuilles de style à aligner sur nos jetons ; SVG dans le DOM — des milliers de
  textes à repeindre à chaque déplacement sous WebKitGTK. Le canvas suit le modèle de la grille et
  donne le PNG sans détour.
- **D9 — Accessibilité par trois moyens** : zone focalisable avec touches de widget, annonces
  `aria-live`, et le panneau « Tables » comme alternative textuelle complète. *Pourquoi* : un
  canvas est muet ; une liste et un tableau HTML sont ce que les lecteurs d'écran lisent le mieux.
- **D10 — Positions dans `localStorage`, comme #155**, et seulement après un premier déplacement.
  *Pourquoi* : état d'interface propre à la machine, pas un réglage ; tant que rien n'a bougé, la
  mise en page automatique suit les changements du schéma.
- **D11 — Vue « Neighbours » recalculée et non enregistrée.** *Pourquoi* : autour d'une table très
  référencée, ses voisines sont éparpillées dans la disposition globale ; une petite mise en page à
  part est lisible tout de suite.
- **D12 — Nouvelles tables posées à droite de la disposition enregistrée**, avec un avis ; tables
  disparues oubliées. *Pourquoi* : ne jamais bouger ce que l'utilisateur a placé.
- **D13 — Export par Rust, en réutilisant le socle de l'import / export** (#12, Task 1 :
  `transfer::dialog`, `transfer::file`), octets produits dans le webview, une seule commande à
  corps brut. *Pourquoi* : aucune permission Tauri ni chemin venant du webview ; pas de code de
  fichier en double.
- **D14 — On exporte ce qui est affiché, en entier, au détail maximal, dans le thème courant.**
- **D15 — Notation « patte d'oie »** avec cardinalités déduites des clés uniques et de la
  nullabilité. *Pourquoi* : notation ER la plus répandue ; une flèche simple ne dit pas 1:1 / 1:N
  ni l'optionnalité.
- **D16 — Touches de widget fixes, hors registre** (flèches, `Enter`, `Space`, `+`, `-`, `0`,
  `Escape`, `Home`, `End`, lettres), sans modificateur sauf `Shift` pour déplacer ; le
  rechargement réutilise `workspace.reload`. *Pourquoi* : comme les flèches de la grille ; aucune
  touche avec `Ctrl` ou `Alt`, qui appartiennent aux raccourcis globaux (`Ctrl+=` agrandit déjà
  l'interface, `Alt+←` revient en arrière).
- **D17 — Drapeau expérimental `TABLEMAX_EXPERIMENTAL=diagrams`** jusqu'à la dernière tâche : la
  capacité `diagrams` reste fausse sans lui, donc aucune entrée visible pendant la construction ;
  les tâches intermédiaires se vérifient à la main avec le drapeau.
- **D18 — 40 colonnes par boîte, plus les clés au-delà, et « Keys only ».** *Pourquoi* : des tables
  Magento de 60 colonnes rendent le diagramme illisible ; les clés portent les liens.
- **D19 — Pas d'historique, pas de safe mode** pour la lecture : ce sont des lectures du catalogue,
  comme la barre latérale.

## 7. Relations avec les autres chantiers

- **Import / export (#12, PR #165)** : sa Task 1 fournit `transfer::dialog` et `transfer::file`,
  que l'export du diagramme réutilise (Task 13 du plan) en y ajoutant les types `Png` et `Svg` et
  une écriture d'un bloc d'octets (`write_whole`). Si elle n'est pas mergée quand la Task 13
  démarre, la Task 13 attend : elle ne recrée pas ce socle.
- **Liste des process (#15, plan `2026-12-08-tablemax-process-list-01.md`, Task 3)** : même
  modèle de session dédiée et de lecture exclusive annulable. Le premier des deux qui arrive crée
  l'utilitaire du manager (`read_on_session`) ; l'autre le réutilise.
- **Édition de structure (#16)** : après un commit de structure, le diagramme ne se relit pas seul
  (`Ctrl+R` ou Refresh) ; l'étape 3 du présent epic passera par ses `AlterOp` et ses modifications
  en attente pour créer des clés étrangères.
- **Dispositions de colonnes (#155, PR #184)** : même stockage local et mêmes règles (clé
  connexion + base + schéma, contrôle de forme, plafond, écriture différée).
- **MongoDB (#7)** : l'étape 5 Mongo (« modélisation ») est l'étape 4 de cet epic.

## 8. Questions ouvertes pour le propriétaire

Le plan ne dépend d'aucune réponse ; chacune changerait une tâche précise.
1. Montrer les vues dès l'étape 1 (sans liens, ou avec leurs tables sources) (D1, D5) ?
2. Un raccourci par défaut pour ouvrir le diagramme (D2) ? Lequel ?
3. Export dans le thème courant (choix fait) ou toujours en clair, pour la documentation (D14) ?
4. Vue « Neighbours » recalculée (choix fait) ou simple filtre de la disposition enregistrée (D11) ?
5. Plafond de 2 000 tables (D6) ?
6. Notation « patte d'oie » (choix fait) ou flèches simples (D15) ?
7. Garder les positions dans `localStorage` (par machine, D10) ou dans `app.db` ?

## 9. Laissé au constructeur

- Les dimensions exactes (hauteur de ligne, marges, rayons), les seuils précis de niveau de détail
  tant que le §3 tient, la forme des pattes d'oie, l'icône de l'onglet (lucide `Network`) et des
  boutons, les textes exacts (dans `src/lib/strings.ts`).
- Les améliorations de la mise en page (réduction des croisements, alignements) tant qu'elle reste
  déterministe et bornée (tests du plan).
- La structure exacte des composants de `src/features/diagram/` au-delà des fichiers que le plan
  nomme.

## 10. Amendement du 2026-12-20 : ce qui a été construit (étape 1, Task 15, #349)

L'étape 1 est entièrement fusionnée (liste des pull requests dans
`docs/notes/er-diagrams-01-followups.md`). Ce qui diffère du texte ci-dessus :

- **Export, « Copy path »** (§3 « Export », §5.6) : la commande `diagram_export_save` ne renvoie
  que le nom du fichier et sa taille (`SavedFile { fileName, bytes }`), jamais le chemin complet
  (revue de sécurité de #562). Le bouton « Copy path » n'existe donc pas ; l'export dit
  « Saved <nom> », sans le dossier.
- **Export, SVG** : chaque texte de table est dans son propre `<svg>` imbriqué de la taille de la
  boîte, avec `overflow="hidden"` (#712), pour qu'un visionneur sans la police de l'application ne
  déborde pas ; seuls `svg`, `title`, `g`, `rect`, `path` et `text` sont émis, avec une liste fixe
  de noms d'attributs.
- **Export, PNG** : dessiné par morceaux de 100 tables, avec une ligne « Rendering… n / N » et
  Cancel ; l'échelle est de 2 pixels image par pixel CSS quel que soit `devicePixelRatio`.
- **Positions** (§5.5) : chaque entrée garde aussi la taille de chaque boîte ; une boîte dont la
  taille a changé (Keys Only, colonnes ajoutées) est déplacée à droite si elle chevauche une autre,
  avec une ligne qui le dit (#559). Plafonds de taille des entrées (4 000 positions, 1 M de
  caractères par entrée, 1,5 M au total).
- **Lecture** (§5.1, §5.2) : les lecteurs des trois moteurs partagent des limites communes
  (`GraphLimits` : 2 000 tables, 200 000 colonnes, 50 000 liens, 32 Mio de noms, 30 s pour la
  lecture entière) et un seul crochet de test (`Session::schema_graph_limited`, #570).
- **Clavier et lecteurs d'écran** (§3) : la zone est un `listbox` dont la seule option rendue est
  la table qui a le focus (`aria-activedescendant`), pas un `role="img"` ; la région `aria-live`
  répète un message identique en ajoutant une espace insécable (#726).
- **Performance** : le modèle est construit par tranches qui rendent la main à l'interface et les
  liens sont indexés en grille (#836, #805).
- **Activation** : `diagrams` suit le pilote (vrai pour PostgreSQL, MySQL, MariaDB et SQLite,
  faux pour MongoDB) sans `TABLEMAX_EXPERIMENTAL`. Le drapeau n'était pas lu seulement par le
  manager (`diagrams_on`) : les commandes `schema_graph` et `diagram_export_save` le lisaient aussi
  (`ensure_diagrams_enabled`) ; les deux garde-fous partent avec lui. `flags.rs` ne change pas.
