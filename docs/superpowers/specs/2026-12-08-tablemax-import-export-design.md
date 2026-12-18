# TableMax — Import et export de fichiers : feuille de route, et étape 1 « CSV, JSON, SQL »

Date : 2026-12-08 · Statut : à valider · Epic : #12 · Spec parente : `2026-10-16-tablemax-design.md`
(§3 « prévu plus tard » : import/export de fichiers CSV/JSON/SQL/Excel ; §4 anti-objectifs).
Référence fonctionnelle : TablePlus macOS, pages publiques « Import & Export » et « Working With
Query Results » de docs.tableplus.com (lues le 2026-12-08) ; rien n'en est repris (code, textes,
icônes).

## 1. Intention et pourquoi

Sortir des données de la base vers un fichier, et en faire entrer, sans quitter TableMax.

- **Pourquoi** : c'est le geste quotidien qui manque le plus depuis la v1 : envoyer « les commandes
  payées de la semaine » en CSV, garder le résultat d'une requête de plus de 10 000 lignes (le
  plafond de l'onglet SQL), recharger un CSV reçu dans une table. Aujourd'hui il faut repasser par
  TablePlus, ou par la copie (limitée aux lignes chargées, valeurs longues tronquées).
- **Référence** : TablePlus (règle du propriétaire : « tout faire comme TablePlus »). On reprend
  ses gestes et ses emplacements : Export depuis la barre latérale et la barre de résultat,
  Import « From CSV… » depuis la barre latérale, fenêtre d'options par format, progression avec
  « en arrière-plan », suivi des transferts dans la barre d'outils.
- **Succès de l'étape 1** : sur PostgreSQL, MySQL/MariaDB ou SQLite, en direct ou via SSH,
  l'utilisateur exporte une table entière (des millions de lignes), une grille filtrée et triée,
  la page affichée, des lignes sélectionnées ou le résultat complet d'une requête, en CSV, JSON ou
  `INSERT` SQL, sans gel ni explosion de mémoire, et peut annuler ; il importe un CSV (UTF-8 ou
  Windows-1252, `,` `;` ou tabulation) dans une table existante ou nouvelle, avec correspondance
  des colonnes, dans une seule transaction, avec la ligne fautive en cas d'erreur, et la
  confirmation du safe mode sur une connexion prod.

## 2. Feuille de route

Chaque étape est utilisable seule et aura son plan ; seule l'étape 1 est planifiée
(`docs/superpowers/plans/2026-12-08-tablemax-import-export-01.md`).

| # | Étape | Contenu |
|---|---|---|
| 1 | **CSV, JSON, SQL** (ce document) | Export d'une table / vue, d'une grille filtrée et triée, de la page affichée, de lignes sélectionnées, du résultat d'une instruction SQL ; formats CSV (options), JSON, `INSERT` SQL (avec `DROP` / `CREATE` optionnels) ; en flux, annulable, en arrière-plan, centre des transferts. Import CSV dans une table existante ou nouvelle (types détectés), une transaction, safe mode. Détails §3. |
| 2 | **Plus de formats, plusieurs tables** | Export Excel `.xlsx` (crate candidat `rust_xlsxwriter`, mode `constant_memory` : écriture ligne après ligne via des fichiers temporaires ; limites Excel 1 048 576 lignes par feuille et 32 767 caractères par cellule à gérer ; arbre de dépendances à vérifier sans `aws-lc` ni OpenSSL) ; export de plusieurs tables (cases à cocher, un dossier avec un fichier par table en CSV / JSON / Excel, un seul `.sql`), compression gzip du `.sql` ; motifs de nom de fichier ; « Export Results from All Tabs » d'un onglet SQL ; JSON Lines en export ; import JSON (tableau d'objets) et JSON Lines ; raccourci clavier d'export ; « Open Folder » à la fin d'un export (depuis Rust). |
| 3 | **Import avancé** | Conflits de clé (arrêt, mise à jour, `REPLACE` MySQL), commit tous les N lignes et lignes rejetées dans un fichier à part, séparateur décimal `,` et formats de date, autres encodages (macOS Roman, UTF-16), import Excel (crate candidat `calamine`), voie rapide `COPY FROM STDIN` pour PostgreSQL. |
| — | **Hors de cet epic** | Sauvegarde / restauration d'une base entière (#13), qui réutilisera le socle `transfer` et l'écrivain `INSERT` ; export / import MongoDB (epic #7 : Task 11 « Explain et export » de l'étape 1 Mongo, import à l'étape 2 Mongo), qui réutilise le socle (§7). `LOAD DATA LOCAL INFILE` MySQL : écarté (option côté serveur souvent désactivée, et elle laisse le serveur demander un fichier au client). |

## 3. Étape 1 : objectifs

### Export : ce qu'on exporte
- **Une table ou une vue entière** depuis la barre latérale (clic droit → **Export…**) : toutes
  les lignes, toutes les colonnes dans l'ordre de définition, ordre de la grille (clé de ligne,
  sinon `rowid` SQLite, sinon ordre naturel).
- **La grille d'un onglet de table** avec ses filtres (AND / OR) et son tri : bouton **Export**
  du pied de la barre de filtres (déjà dessiné, désactivé aujourd'hui), ou menu de la grille,
  rubrique **Export** → **All rows…** ; colonnes par défaut : celles que la grille montre, dans
  son ordre.
- **La page affichée** : menu de la grille → **Current page…** (exactement la requête de la page :
  filtres, tri, limite, décalage).
- **Les lignes sélectionnées** : menu de la grille → **Selected rows…** ; relues dans la base par
  leur clé de ligne (valeurs complètes, pas celles de la grille), au plus 1 000 lignes ; absent
  (désactivé, avec la raison en infobulle) sur une table sans clé de ligne ou une vue. Les
  modifications en attente ne sont pas exportées (la fenêtre le dit) ; une ligne supprimée entre
  temps est signalée à la fin.
- **Le résultat d'une instruction d'un onglet SQL** : bouton **Export…** de la barre du résultat
  (comme TablePlus). L'instruction est **réexécutée** en flux sur la session de l'onglet (même
  transaction, mêmes tables temporaires, même `search_path` / `USE`), sans le LIMIT automatique :
  on obtient toutes les lignes, pas seulement les 10 000 gardées à l'écran. Seule une lecture
  (classée `Read` par le safe mode : `SELECT`, `WITH`, `VALUES`, `TABLE`, `SHOW`, `EXPLAIN` sans
  `ANALYZE`…) peut être réexécutée ; une autre instruction est refusée avec un message qui
  l'explique. Pendant l'export, l'onglet est occupé comme pendant une requête (son bouton Cancel
  arrête aussi l'export).
- **Palette** (Open Anything) : « Export table… » (onglet de table actif), « Export result… »
  (onglet SQL avec un résultat), « Import CSV… ».
- Pas de raccourci clavier à l'étape 1 (TablePlus a `⌘⇧E` pour l'export de plusieurs tables,
  qui arrive à l'étape 2).

### Export : formats
- **CSV** — mêmes règles que « Copy rows as CSV » (`src/lib/copyFormats.ts`), avec des options :
  délimiteur (`,` par défaut, `;`, tabulation, `|`) ; noms de colonnes en première ligne (oui par
  défaut) ; fin de ligne CRLF (défaut, RFC 4180) ou LF ; texte écrit pour NULL (vide par défaut,
  comme la copie ; `NULL` ou `\N` au choix) ; BOM UTF-8 « pour Excel » (non par défaut). Un champ
  est entre guillemets quand il contient le délimiteur, `"`, CR ou LF (guillemets doublés).
  Différences avec la copie, voulues : une fin de ligne après le dernier enregistrement (fichier
  texte), et un enregistrement fait d'un seul champ vide s'écrit `""` (sinon la ligne serait vide
  et les lecteurs CSV la sauteraient). Pas de neutralisation des formules (`=`, `+`, `-`, `@`) :
  un client de base de données exporte les données telles quelles, comme la copie.
- **JSON** — tableau d'objets indenté de 2 espaces, exactement « Copy rows as JSON » : un JSON
  stocké est recopié tel quel (compacté, nombres intacts), entiers au-delà de 2^53 et décimaux en
  chaînes, NaN / Infinity en chaînes, NULL → `null`, nom de colonne en double : la dernière valeur
  gagne, à la place de la première.
- **SQL** — `INSERT INTO <table> (<colonnes>) VALUES (…);`, une ligne par `INSERT` (défaut,
  identique à « Copy rows as SQL INSERT ») ou N lignes par `INSERT` (1 à 1 000), littéraux du
  dialecte de la connexion (ceux de l'aperçu SQL et de la copie) ; options **DROP TABLE IF
  EXISTS** et **CREATE TABLE** (le DDL de l'onglet Structure) pour une table ou une vue
  exportée ; pour un résultat SQL, le nom de la table cible est à saisir (pré-rempli `result`).
- **Fidélité** : les valeurs partent **entières** : texte et JSON jamais coupés, octets complets
  (`0x<hex>` en CSV / JSON, littéral binaire en SQL), entiers et décimaux exacts, dates telles
  que le serveur les écrit. Un nombre à virgule flottante s'écrit comme JavaScript l'écrit
  (même texte que la copie). Le fichier est en UTF-8.
- **Colonnes** : liste cochable et réordonnable dans la fenêtre d'export.
- **Nom proposé** : `<table>.<ext>` (`result.<ext>` pour un résultat SQL), choisi dans la boîte
  d'enregistrement native ; si le fichier existe, c'est la boîte native qui demande de le
  remplacer.

### Import CSV
- Depuis la barre latérale (clic droit sur une table → **Import from CSV…**, table présélectionnée)
  ou la palette (« Import CSV… »). La boîte d'ouverture native s'ouvre d'abord, puis la fenêtre
  d'import montre les **100 premières lignes** du fichier.
- **Options de lecture**, détectées puis modifiables : délimiteur (`,` `;` tabulation `|` ou un
  autre caractère), guillemet (`"` ou `'`), encodage (UTF-8 — BOM ignoré —, ou Windows-1252 quand
  le début du fichier n'est pas de l'UTF-8 valide), première ligne = noms de colonnes (oui par
  défaut).
- **Cible** : une table existante du schéma courant, ou **une nouvelle table** (nom proposé : le
  nom du fichier ; colonnes nommées d'après l'en-tête ; types détectés sur les 1 000 premières
  lignes — entier, grand entier, décimal, date, horodatage, texte — ou « tout en texte » ; chaque
  nom et type modifiable ; option « ajouter une colonne `id` clé primaire auto-incrémentée »).
- **Correspondance** : au-dessus de chaque colonne du fichier, la colonne cible ou **Do not
  import** ; stratégie de départ **By name** (sans tenir compte de la casse ni des espaces autour)
  ou **By position**. Une colonne de la table qui ne reçoit rien prend sa valeur par défaut. Une
  colonne générée ne peut pas être cible.
- **NULL** : un champ égal au « texte de NULL » (vide par défaut ; `NULL` ou `\N` au choix) devient
  NULL. Une colonne binaire reçoit les octets d'un champ `0x<hex>` (ce qu'écrit l'export), sinon
  les octets UTF-8 du texte.
- **Types** : chaque valeur part en texte et c'est la base qui la convertit, comme une édition de
  la grille : PostgreSQL la convertit vers le type de la colonne (sans son modificateur, donc une
  valeur trop longue pour un `varchar(n)` est une erreur, jamais une troncature) ; MySQL/MariaDB
  avec `STRICT_ALL_TABLES` sur la connexion d'import (pas de conversion silencieuse en 0 ni de
  troncature) ; SQLite selon son affinité de type, comme partout dans SQLite.
- **Une seule transaction** : tout le fichier ou rien. Une ligne qui n'a pas le même nombre de
  champs que l'en-tête, un texte non décodable ou une valeur refusée par la base arrête l'import,
  tout est annulé, et le message donne **la ligne du fichier** et l'erreur de la base.
- **Safe mode** : importer est une écriture. Sur une connexion dont le mode demande de confirmer
  les écritures (prod par défaut), la confirmation habituelle s'affiche avant que quoi que ce
  soit ne parte, avec le SQL : le `CREATE TABLE` éventuel, le premier `INSERT` (première ligne du
  fichier, valeurs en littéraux) et « puis les autres lignes de <fichier> dans la même
  transaction ».
- Après un import réussi, les onglets ouverts sur la table la rechargent ; une nouvelle table
  apparaît dans la barre latérale.

### Progression, arrière-plan, annulation
- Après **Export…** (et le choix du fichier) ou **Import**, la fenêtre montre la progression
  (lignes, octets écrits ou lus, pourcentage pour un import), avec **Run in Background** (ferme la
  fenêtre, le transfert continue) et **Cancel**. À la fin : nombre de lignes, taille, chemin
  (**Copy path**), ou l'erreur.
- **Centre des transferts** : un bouton de la barre d'outils, présent dès qu'un transfert existe
  dans la session (comme le bouton Notifications de TablePlus), ouvre la liste des transferts de
  la fenêtre avec leur progression, **Cancel**, **Copy path**, **Dismiss**.
- Annuler un export supprime le fichier en cours : **un fichier final n'existe que complet**.
  Annuler un import annule la transaction : rien n'est écrit. Fermer le workspace ou quitter
  l'application annule ses transferts de la même façon.

## 4. Non-objectifs et anti-objectifs de l'étape 1

### Non-objectifs (étapes suivantes, §2)
Excel, JSON en import, JSON Lines, plusieurs tables à la fois, gzip, motifs de nom de fichier,
« Export Results from All Tabs », gestion des conflits de clé et lignes rejetées, commit
intermédiaire, séparateur décimal et formats de date à l'import, autres encodages, `COPY`,
ouverture du dossier exporté, raccourci clavier, MongoDB (epic #7).

### Anti-objectifs (échec même si « ça marche »)
- **Un chemin de fichier venu du webview** : aucune commande ne reçoit de chemin à lire ou à
  écrire ; les fichiers sont choisis dans la boîte native ouverte depuis Rust et le frontend n'en
  garde qu'un identifiant opaque. **Aucune permission Tauri ajoutée** : `capabilities/default.json`
  reste `core:default`.
- **Un fichier exporté incomplet** sous le nom choisi (annulation, erreur, disque plein, crash) :
  écriture dans un fichier caché voisin, renommé seulement à la fin.
- **Une table chargée entièrement en mémoire**, une UI qui gèle, un transfert qu'on ne peut pas
  annuler.
- **Une écriture sur une base prod sans confirmation** quand le safe mode est actif ; un import à
  moitié appliqué.
- **Une valeur tronquée ou arrondie** dans un fichier exporté (texte coupé, octets partiels,
  nombre arrondi), une valeur convertie en silence à l'import.
- Un secret dans un fichier, un événement de progression, un message d'erreur ou un log.
- Une donnée envoyée ailleurs que vers la base de l'utilisateur et le fichier qu'il a choisi.
- Une régression de la copie (« Copy rows as »), de la grille ou de l'onglet SQL.

## 5. Architecture

### Flux d'un export
```text
fenêtre d'export ─ ipc.exportStart(workspaceId, request, onEvent)
  commands::export_start : boîte d'enregistrement native (Rust) → chemin gardé côté Rust
  transfer::export::start_export
    ├─ valide la demande, lit TableInfo, construit l'instruction (query::build_export …)
    ├─ ouvre une connexion dédiée (SessionManager::open_job_session) — ou, pour un résultat
    │  SQL, prend la session de l'onglet (créneau de batch, annulable par sql_cancel)
    └─ tâche tokio du job (Transfers) :
         Session::stream_rows ──(lots de 256 lignes, canal borné)──▶ formateur
         (transfer::formats : CSV / JSON / INSERT, valeurs entières)
           ──(morceaux de 64 Kio, canal borné)──▶ thread d'écriture (spawn_blocking)
           ──▶ .<nom>.<uuid>.tablemax-part ──rename──▶ fichier choisi
         événements TransferEvent (progress ≤ 5/s, puis finished | failed | cancelled)
```

### Flux d'un import
```text
ipc.importCsvPick → boîte d'ouverture native (Rust) → identifiant opaque + aperçu (csv_in)
ipc.importCsvPreview(options) → nouvel aperçu · ipc.importCsvSqlPreview → SQL à confirmer
ipc.importCsvStart(workspaceId, importId, request, confirmed, onEvent)
  safe mode d'abord (ConfirmationRequired, rien d'ouvert) → connexion dédiée → job :
    thread de lecture (spawn_blocking, csv_in) : enregistrements → valeurs mappées → lots
      ──(canal borné)──▶ Session::insert_batches (driver/bulk) :
        BEGIN · [CREATE TABLE] · INSERT multi-lignes … · COMMIT
        erreur → ROLLBACK, puis diagnostic du lot dans une transaction jetable → « line N: … »
```

### Modules (étape 1)
- `src-tauri/src/transfer/` (nouveau) : `mod.rs` (`TransferEvent`, `TransferStart`), `jobs.rs`
  (registre des jobs, annulation, cadence de la progression, fichiers choisis en attente),
  `file.rs` (fichier partiel, thread d'écriture), `dialog.rs` (boîtes natives depuis Rust),
  `formats.rs` (valeurs → CSV / JSON / SQL), `csv_in.rs` (lecture, détection, Windows-1252),
  `export.rs`, `import.rs`, `infer.rs` et `ddl.rs` (nouvelle table).
- `driver/` : `Session::stream_rows` (lecture en flux, valeurs entières) et
  `Session::insert_batches` (`driver/bulk.rs` : INSERT multi-lignes, transaction, diagnostic),
  implémentées par les trois drivers SQL ; `query::build_export`, `query::build_rows_by_keys`.
- `manager.rs` : `Transfers` dans le `SessionManager`, `open_job_session`, annulation des jobs à
  la fermeture du workspace, créneau de batch de la session SQL pour l'export d'un résultat.
- Frontend : `src/features/transfer/` (fenêtres d'export et d'import, progression, centre des
  transferts), `src/stores/transfers.ts`, points d'entrée dans `ObjectSidebar`, `FilterBar`,
  `TableDataTab`, `ResultsPanel`, `palette/actions.ts`.

## 6. Décisions (prises par l'architecte, à contester au besoin)

1. **Fichiers lus et écrits par Rust seulement, boîtes natives ouvertes depuis Rust, aucune
   permission Tauri ajoutée.** Le plugin dialog appelé depuis Rust (comme `commands::file_pick`)
   n'a besoin d'aucune permission du webview ; donner `dialog:*` ou `fs:*` au webview laisserait
   un webview compromis lire ou écrire où il veut. Le chemin d'enregistrement ne quitte pas Rust ;
   le chemin d'un fichier ouvert non plus (identifiant opaque, durée de vie 10 min comme l'import
   TablePlus). Les demandes refusent les champs inconnus (`deny_unknown_fields`) : un `path`
   glissé dans une requête est une erreur. Un test garde `capabilities/default.json` à
   `["core:default"]`.
2. **Flux borné de bout en bout.** Le driver envoie des lots de 256 lignes dans un canal de 4
   lots ; le formateur produit des morceaux de 64 Kio dans un canal de 8 ; un thread bloquant
   écrit le fichier. Mémoire bornée quelle que soit la table ; aucune I/O de fichier sur le
   runtime async (règle du backend). Les drivers lisent déjà en flux (`simple_query_raw` /
   `query_raw`, `query_iter`, itération rusqlite) : on retire seulement le plafond et la troncature.
3. **Une connexion dédiée par export ou import de table** (`open_job_session`, même tunnel, mêmes
   règles de trousseau, fermée à la fin), pas la connexion de navigation : un export de dix
   minutes ne doit pas bloquer la grille et la barre latérale (MySQL et SQLite sérialisent les
   appels d'une connexion). Au plus 4 transferts par workspace.
4. **Le résultat d'un onglet SQL est réexécuté**, sur la session de l'onglet, sans LIMIT
   automatique, et seulement si c'est une lecture (`safety::classify`) : les lignes à l'écran sont
   plafonnées à 10 000 et leurs valeurs longues tronquées, donc un export fidèle doit relire. La
   session de l'onglet garde la transaction et les tables temporaires de l'utilisateur. Sous
   `ConfirmAll`, la réexécution est confirmée comme toute instruction ; sous `ConfirmWrites`, une
   lecture passe. L'export n'entre pas dans l'historique.
5. **Les fichiers suivent les formats de la copie**, implémentés une seconde fois en Rust (le
   fichier est écrit par le backend) ; un fichier de cas commun (`src-tauri/tests/fixtures/
   transfer/formats.json`) est lu par les tests Rust et par les tests de `copyFormats.ts` :
   toute divergence casse un des deux. Les deux différences voulues (fin de ligne finale, `""`
   pour un enregistrement d'un seul champ vide) sont dans ce fichier.
6. **Valeurs entières dans les fichiers** : un troisième niveau de lecture des drivers (après
   « aperçu » et « édition ») garde aussi les octets complets ; dans ce mode,
   `CellValue::Bytes { hex_preview }` contient tous les octets (`len * 2` chiffres), ce que la
   copie appelle déjà une valeur binaire « complète ». Le format du fil (`CellValue`) ne change
   pas. Un flottant est écrit comme `Number#toString` de JavaScript, pour que fichier et copie
   donnent le même texte.
7. **Import CSV seulement à l'étape 1**, UTF-8 ou Windows-1252 (table de 32 caractères écrite à
   la main pour 0x80–0x9F, pas de crate d'encodage), lecture par le crate `csv` (BurntSushi),
   nombre de champs strict. Le CSV est le format qu'on reçoit au quotidien ; Windows-1252 couvre
   les CSV d'Excel en français.
8. **Valeurs liées en texte, la base convertit** (même chemin que la grille : `CAST($n::text AS
   <type de base>)` sur PostgreSQL), MySQL en `STRICT_ALL_TABLES` sur la connexion d'import.
   Pas de conversion côté TableMax (dates, décimaux) à l'étape 1 : la base est l'arbitre et
   l'erreur dit la ligne.
9. **INSERT multi-lignes, une transaction, pas de savepoint.** Lots de 500 lignes au plus et
   30 000 paramètres au plus (sous les limites de PostgreSQL, MySQL et SQLite). Pas de savepoint
   par lot : sur PostgreSQL, des milliers de sous-transactions dans une transaction dégradent tout
   le serveur (débordement du cache de sous-transactions), un risque inacceptable sur une base
   prod. En cas d'erreur, tout est annulé, puis un **diagnostic** rejoue les lignes du lot fautif
   une par une dans une transaction jetable (toujours annulée) pour trouver la ligne ; si aucune
   n'échoue seule (conflit avec une ligne d'un lot précédent), le message donne la plage de
   lignes du lot. Attentes de verrou bornées comme le commit de la grille.
10. **Safe mode** : import = écritures → `ConfirmationRequired` (message `0`) sans `confirmed`,
    vérifié avant d'ouvrir une connexion ou de lire le fichier au-delà de l'aperçu ; exports de
    table : lectures de navigation, jamais confirmés (comme la grille).
11. **Nouvelle table** : PostgreSQL et SQLite créent la table dans la transaction d'import (tout
    ou rien). MySQL valide un `CREATE TABLE` implicitement : la table est créée d'abord, puis
    supprimée (`DROP TABLE`) si l'import échoue ou est annulé — seulement celle que ce job a
    créée. Une table qui existe déjà est refusée avant tout. Les types saisis ne passent que par
    une liste de caractères sûre (lettres, chiffres, `_`, espaces, `(`, `)`, `,`, `.`, `[`, `]`)
    et le DDL passe par `Session::execute` (une seule instruction garantie par chaque driver).
    Types détectés : PostgreSQL `integer` / `bigint` / `numeric` / `date` / `timestamp` /
    `text` ; MySQL `INT` / `BIGINT` / `DECIMAL(p,s)` / `DATE` / `DATETIME[(6)]` / `LONGTEXT` ;
    SQLite `INTEGER` / `NUMERIC` / `TEXT`. Colonne `id` : non cochée par défaut (fidèle au
    fichier), mais sans elle la table n'est pas modifiable dans la grille (la fenêtre le dit).
12. **Arrière-plan et centre des transferts** comme TablePlus (« … in Background », bouton
    Notifications) ; pas de « Open Folder » à l'étape 1 (il faudrait un plugin d'ouverture).
13. **Pas de nouveau drapeau de capacités** : les entrées d'export s'affichent quand
    `capabilities.documents` est faux (familles SQL), celles d'import quand
    `capabilities.gridEditing` est vrai (on écrit des lignes dans une table, comme la grille).
    Côté Rust, une session de documents est refusée par `AnySession::sql()` (`Invalid`).
14. **Ordre des lignes exportées** = celui de la grille (tri explicite puis clé de ligne) : un
    export de page et un export complet concordent. Un seul `SELECT` : instantané cohérent.
15. **Événements de progression** : un job émet des `progress` au plus toutes les 200 ms, puis
    exactement un événement final (`finished`, `failed` ou `cancelled`).

## 7. Relations avec les autres chantiers

- **Copie de la grille (Plan 3, `src/lib/copyFormats.ts`)** : inchangée ; elle reste la
  référence des formats, et le fichier de cas commun (décision 5) garde l'export aligné.
- **MongoDB, étape 1, Task 11 « Explain et export » (#75)** : son export doit réutiliser le socle
  de cette étape au lieu de créer le sien : `transfer::dialog` (boîte d'enregistrement depuis
  Rust, au lieu de nouveaux `FilePurpose::ExportJson` / `ExportCsv`), `transfer::file` (fichier
  partiel + thread d'écriture, au lieu d'un `&mut dyn std::io::Write` appelé depuis l'async, qui
  serait une I/O bloquante sur le runtime), `transfer::jobs` + `TransferEvent` + `TransferStart`
  (au lieu d'un `ExportEvent` propre), l'encodeur de champs CSV de `transfer::formats` (mêmes
  options), et côté interface la progression, l'arrière-plan et le centre des transferts. Seuls
  restent propres à Mongo : la source (curseur du `find`), l'aplatissement `a.b.c` et l'Extended
  JSON. Ordre conseillé : Tasks 1 et 3 de ce plan avant la Task 11 Mongo ; si la Task 11 est
  faite avant, la Task 1 de ce plan déplace ses morceaux dans `transfer/` au lieu de les
  recréer. L'import Mongo (étape 2 Mongo) réutilisera `csv_in` et les jobs.
- **Sauvegarde / restauration (#13)** : une base entière, pas une table ; réutilisera les jobs,
  le fichier partiel et l'écrivain `INSERT` / DDL.
- **Édition de structure (#16)** : le `CREATE TABLE` de l'import est minimal (noms, types, `id`
  optionnel) ; l'édition de structure viendra de #16.

## 8. Questions ouvertes pour le propriétaire

Le plan ne dépend d'aucune réponse ; chaque point a un choix par défaut (§6).
1. Progression **dans la fenêtre** avec « Run in Background » (choix fait, comme TablePlus), ou
   directement en arrière-plan dès le démarrage ?
2. Nouvelle table : ajouter une colonne `id` clé primaire **par défaut** ?
3. Un champ vide doit-il être NULL (choix fait) ou une chaîne vide pour les colonnes texte ?
4. Raccourci `Ctrl+Shift+E` pour l'export dès l'étape 1 ?
5. Export d'un résultat SQL par réexécution (choix fait) — ou proposer aussi « les lignes
   affichées seulement » sans réexécuter ?
6. Excel `.xlsx` en tête de l'étape 2, avant l'export de plusieurs tables ?
7. Garder les CSV « bruts » (pas de neutralisation `=`/`+`/`-`/`@`) ou ajouter une option
   « sûr pour un tableur » ?

## 9. Laissé au constructeur

- La mise en page exacte des fenêtres (onglets de format, liste des colonnes, aperçu), l'icône
  du centre des transferts, les textes exacts (dans `src/lib/strings.ts`).
- Les tailles exactes des lots et canaux tant que les bornes des Global Constraints du plan
  tiennent ; la façon de préparer une seule fois l'INSERT d'un lot plein dans chaque driver.
- Le rechargement des onglets après un import (mécanisme existant de rechargement).

## Amendement du 2026-12-18 : ce qui a été construit (PR #888, #889, #904, #909, #913, #916)

- **Résultat SQL (§3)** : l'instruction n'est pas relue « dans la même transaction » telle
  quelle. Hors transaction, elle est relue dans une transaction en lecture seule propre,
  toujours annulée ; dans une transaction PostgreSQL / SQLite, sous un `SAVEPOINT` toujours
  défait. MySQL / MariaDB refusent l'export dans une transaction ouverte ou avec autocommit
  désactivé. Seule une instruction que l'onglet a lancée (ou la même sans son LIMIT
  automatique) et classée `Read` est acceptée ; un export arrêté sur MySQL / MariaDB ferme la
  connexion de l'onglet, qui se rouvre au lancement suivant.
- **Fenêtre d'import (§3)** : la correspondance des colonnes est une liste verticale (champ,
  première valeur, colonne cible) et non une rangée de sélecteurs au-dessus du fichier ; le menu
  de la grille d'une table a aussi **Import → From CSV…**.
- **Valeurs et types** : MySQL / MariaDB refusent les valeurs que la base changerait sans le
  dire ; le type d'une nouvelle table est un texte libre limité au vocabulaire du moteur ;
  `TIMESTAMP` n'est pas proposé sur MySQL ; la nouvelle table MySQL / MariaDB est supprimée
  si l'import échoue (voir `docs/notes/import-export-01-followups.md`).
