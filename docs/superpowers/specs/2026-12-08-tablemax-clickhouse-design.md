# TableMax — ClickHouse : feuille de route, et étape 1 « Lecture et éditeur SQL »

Date : 2026-12-08 · Statut : à valider · Epic : #8 · Spec parente : `2026-10-16-tablemax-design.md`
(§3 « prévu plus tard » : autres drivers ; §4 anti-objectifs).
Plan : `docs/superpowers/plans/2026-12-08-tablemax-clickhouse-01.md`.
Références, lues le 2026-12-08 : la documentation publique de ClickHouse (interface HTTP, formats
`TabSeparatedWithNamesAndTypes` / `RowBinary` / JSON, réglage `readonly`, requêtes paramétrées) ;
la documentation publique de TablePlus (« ClickHouse (over HTTP) work over SSH too », « TablePlus
keeps the server's real host name, so HTTPS certificate checks still pass », schéma d'URL
`clickhouse`) ; `docs/research/2026-10-16-tableplus-linux-analysis.md` (TablePlus Linux embarque
curl et aucun client natif ClickHouse). Rien de TablePlus n'est repris (code, textes, icônes).

## 1. Intention et pourquoi

ClickHouse est une base analytique en colonnes très répandue (journaux, événements, métriques).
TablePlus la gère ; l'epic #8 la demande. On s'en sert surtout pour **lire et interroger** :
parcourir des tables énormes, écrire des requêtes d'agrégation, comprendre une structure (clé de
tri, partitions, index de saut), arrêter une requête trop longue. Les écritures sont rares et se
font en SQL.

- **Succès de l'étape 1** : quelqu'un qui a un serveur ClickHouse (local, derrière un bastion SSH,
  ou ClickHouse Cloud en HTTPS sur 8443) le connecte, retrouve une table avec `Ctrl+P`, l'ouvre
  dans la grille (lecture seule, filtres, tri, pagination, comptes), lit sa structure (colonnes,
  clé primaire, clé de tri, index de saut, DDL), écrit ses requêtes dans l'éditeur SQL avec
  complétion et formatage, en arrête une vraiment (côté serveur), reçoit un gros résultat sans
  gel, avec les mêmes garanties que pour PostgreSQL ou MySQL (secrets dans le trousseau, safe mode,
  tunnel sans port ouvert, rien ne quitte la machine sauf vers sa base).
- C'est le premier moteur SQL **sans transaction ni clé unique** : il utilise la couche de
  capacités de MongoDB (#7) côté SQL (`gridEditing: false`).

## 2. Constats sur le code existant (les points d'appui)

- **Couche de capacités** (`driver::Capabilities`, `capabilitiesOf`) : l'interface décide d'après
  des drapeaux, jamais d'après le dialecte. ClickHouse est une session SQL
  (`AnySession::Sql(Arc<dyn Session>)`) : éditeur SQL, grille, structure, palette, catalogue,
  restauration de session, historique et safe mode servent tels quels. `Session::apply` (commit de
  la grille dans une transaction) n'a pas de sens ici ; `capabilities().grid_editing` sera faux.
  L'interface ne lit pas encore `gridEditing` pour expliquer une grille en lecture seule
  (`readOnlyReason(info)` ne connaît que « vue » et « pas de clé ») : à faire.
- **Requêtes de la grille** (`driver/query.rs`, `Builder`) : déjà paramétrées par dialecte.
  PostgreSQL lie chaque valeur en texte et la convertit au type de base de la colonne
  (`CAST($n::text AS numeric)`) ; ClickHouse a l'équivalent côté serveur, les paramètres typés
  `{p1:UInt64}` envoyés en `param_p1=…`. L'ordre par défaut d'une page vient de la clé de ligne
  (`TableInfo.row_key`), qu'une table ClickHouse n'a pas.
- **Accès au serveur** (`relay::Route`, issue #151, en cours) : un flux par connexion, en TCP
  compté ou sur un canal du tunnel SSH, sans port d'écoute. Un client HTTP qui prend un flux
  quelconque s'y branche comme PostgreSQL : **aucun listener**, débit compté (`throughput`).
- **TLS** (`driver/tls.rs`, `rustls_client_config`) : rustls + ring, modes `require`,
  `verify-ca`, `verify-full`, fichier CA, certificat client. Réutilisable tel quel au-dessus du flux.
- **Safe mode** (`safety.rs`) : classification stricte par dialecte, plusieurs lectures du texte
  quand la syntaxe dépend de réglages, `Write` au moindre doute.
- **Manager** : connexion de navigation (lectures réessayées une fois sur `ConnectionLost`),
  sessions SQL dédiées par onglet, boucle d'annulation (renvoi toutes les 100 ms pendant 5 s),
  fermeture ; drapeau expérimental (`flags.rs`, modèle MongoDB).
- **Valeurs** (`value.rs`) : `BigInt` au-delà de 2^53, `Decimal` en texte, `Bytes` en aperçu
  hexadécimal, `LongText` coupé à `TEXT_PREVIEW_CHARS`, plafond `MAX_RESULT_ROWS` (10 000).
- **Import / export** (#12, plan mergé) : `Session::stream_rows` (défaut : `Invalid`) ; les
  entrées d'export s'affichent pour toute connexion dont `documents` est faux, donc ClickHouse.
- **Interface** : enregistrements indexés par dialecte (`sqlIdent.ts` `RESERVED`, `SqlEditor.tsx`
  `DIALECTS` / `FORMAT_LANGUAGE`, `completion.ts` `LANG`), lexer, découpage et LIMIT automatique
  par dialecte. `@codemirror/lang-sql` n'a pas de dialecte ClickHouse (il se définit par
  `SQLDialect.define`) ; `sql-formatter` 15.9 a un langage `clickhouse`.
- **Pile HTTP** : aucun client HTTP n'est compilé aujourd'hui (`hyper` figure dans `Cargo.lock`
  par Tauri, sans être construit sur Linux). `rustls` 0.23 et `tokio-rustls` 0.26 le sont ;
  `tokio-rustls` tire `aws-lc` par défaut, d'où `default-features = false`.

## 3. Feuille de route

Chaque étape est utilisable seule ; seule l'étape 1 est planifiée ici.

| # | Étape | Contenu |
|---|---|---|
| 1 | **Lecture et éditeur SQL** | Connexion HTTP / HTTPS, SSH, TLS ; bases, tables, vues ; grille en lecture seule (filtres, tri, pages, comptes) ; structure et DDL ; éditeur SQL (session serveur, complétion, formatage, LIMIT auto) ; annulation réelle ; gros résultats ; tous les types ; safe mode ; export (#12). Détails §4. |
| 2 | **Écriture** | Insertion de lignes depuis la grille (un `INSERT` multi-lignes par commit, sans transaction, dit à l'écran) ; suppression et modification par correspondance de toutes les colonnes avec vérification préalable « exactement une ligne », par `DELETE` léger et `UPDATE` léger quand le serveur les a, sinon mutation `ALTER TABLE … UPDATE/DELETE` avec `mutations_sync` et avertissement de coût ; import CSV (`insert_batches` en `INSERT … FORMAT`). |
| 3 | **Confort analytique** | Progression en direct (lignes et octets lus, mémoire) ; liste des process ClickHouse (`system.processes`, `KILL QUERY`, capacité `processes` de #15) ; compression HTTP des gros résultats ; option `FINAL` pour les moteurs Replacing / Collapsing ; sections « Materialized views » et « Dictionaries » dans la barre latérale (partagées avec les vues matérialisées PostgreSQL) ; types imbriqués affichés en JSON ; complétion des fonctions lues dans `system.functions` ; fonctions SQL de l'utilisateur comme routines. |
| 4 | **Compléments** | Chemin HTTP et proxy (CHProxy, préfixe d'URL) ; requêtes longues derrière un répartiteur de charge (en-têtes de progression comme maintien de la connexion) ; conscience des clusters (`ON CLUSTER`, choix du nœud) ; import des connexions ClickHouse d'un export TablePlus ; authentification par certificat ou JWT. |
| — | **Exclu** | Le protocole natif (ports 9000 / 9440) ; l'API de gestion de ClickHouse Cloud ; toute fonction qui enverrait des données ailleurs que vers le serveur de l'utilisateur. |

## 4. Étape 1 : objectifs

### Connexion
- Nouveau driver « ClickHouse » dans le formulaire (réglages habituels : nom, couleur, groupe,
  tag, safe mode). Champs : hôte, port, utilisateur (vide = `default`), mot de passe (trousseau,
  « demander à chaque fois » ou vide), base (vide = la base par défaut de l'utilisateur), TLS,
  tunnel SSH.
- **Port** : 8123 en HTTP, 8443 en HTTPS ; il suit le mode TLS tant que l'utilisateur ne l'a pas
  changé. Un port 9000 ou 9440 (protocole natif) est signalé : « TableMax uses the HTTP interface
  (8123, or 8443 with TLS) ».
- **TLS** : `disable`, `require`, `verify-ca`, `verify-full`, fichier CA, certificat client. Pas de
  `prefer` (§7 K16). Défaut : `verify-full` pour un hôte distant en direct, `disable` en local ou
  derrière SSH.
- **SSH** : le tunnel du workspace, sans port local ; le nom vérifié par TLS reste l'hôte du
  serveur (un `verify-full` passe à travers SSH, comme dans TablePlus).
- **URL** : `clickhouse://user@host:port/db?sslmode=…&ssh=…` en export et en import, jamais de mot
  de passe.

### Parcourir
- Les **bases ClickHouse jouent le rôle des schémas** (même sélecteur que MySQL), bases système
  comprises. Sous la base choisie : « Tables » (tous les moteurs de stockage, `Distributed`,
  `Merge`, `Buffer`, moteurs de flux…) et « Views » (vues, vues matérialisées, dictionnaires) ;
  les tables internes des vues matérialisées (`.inner…`) sont cachées. Colonnes dépliables, palette,
  catalogue de complétion, restauration de session : comme les autres moteurs.

### Grille (lecture seule)
- Ouvrir une table ou une vue : pages (`LIMIT` / `OFFSET`, taille des réglages), tri par colonne,
  filtres (tous les opérateurs existants, `ILIKE` compris, « toutes colonnes », SQL brut), barre
  de filtre rapide, aperçu SQL du filtre, comptes, copie (TSV, CSV, JSON, `INSERT` ClickHouse),
  détail de ligne en lecture seule.
- La grille dit pourquoi elle est en lecture seule : « Read-only: rows of this database cannot be
  edited in the grid yet. Use the SQL editor to change data. » ; pas de panneau de modifications,
  `Ctrl+S` inactif.
- La grille **ne lit jamais un moteur de flux** (Kafka, RabbitMQ, NATS, FileLog…) : ouvrir une
  telle table affiche l'erreur du serveur, aucun message n'est consommé (§7 K7).

### Structure
- Colonnes : nom, type complet (`LowCardinality(Nullable(String))`), nullable, défaut (`DEFAULT`),
  colonnes `MATERIALIZED` / `ALIAS` marquées générées, commentaire.
- Index : la **clé primaire** (marquée primaire, non unique), les **index de saut** (nom,
  expression, type, granularité). Pas de clés étrangères.
- DDL : `SHOW CREATE TABLE` (moteur, `ORDER BY`, `PARTITION BY`, TTL, codecs, réglages),
  `SHOW CREATE DICTIONARY` pour un dictionnaire ; « Copy CREATE » de la barre latérale.

### Éditeur SQL
- Chaque onglet SQL a sa **session serveur** : `USE`, `SET` et tables temporaires durent le temps
  de l'onglet, comme une connexion dédiée PostgreSQL ou MySQL.
- Coloration, complétion (mots-clés, types et fonctions courantes de ClickHouse, tables et
  colonnes), formatage (`sql-formatter`, langage `clickhouse`), commentaire, historique, requêtes
  sauvegardées, LIMIT automatique (placé avant `SETTINGS` / `FORMAT`, et sans compter `LIMIT n BY`).
- Résultats : noms et types des colonnes ; une instruction avec sa propre clause `FORMAT` (JSON,
  CSV…) montre la sortie brute du serveur en texte, une ligne par ligne de sortie ; une écriture
  indique les lignes écrites quand le serveur les compte.

### Annulation, gros résultats, erreurs
- **Annuler** rend la main en moins d'une seconde et **arrête la requête sur le serveur**, lecture
  ou écriture (`INSERT … SELECT`) ; l'onglet reste utilisable.
- **Gros résultats** : l'onglet SQL garde les 10 000 premières lignes (bandeau « tronqué ») et
  arrête la lecture ; une valeur énorme (texte de centaines de Mo) n'est gardée qu'en aperçu, sa
  longueur est comptée ; la mémoire reste bornée.
- **Erreur au milieu d'un résultat** (le serveur échoue après avoir envoyé des lignes) : c'est une
  erreur, avec le message du serveur, jamais un résultat partiel présenté comme complet.

### Safe mode
- Classification propre à ClickHouse : lectures = `SELECT`, `WITH`, `SHOW`, `DESCRIBE`/`DESC`,
  `EXISTS`, `EXPLAIN` (toutes ses sortes) d'une lecture ; tout le reste est une écriture.
- En plus, chaque lecture part avec le **garde serveur `readonly = 2`** : si la classification se
  trompait, le serveur refuserait l'écriture au lieu de l'exécuter sans confirmation (§7 K5).

### Types
- Tous les types ClickHouse s'affichent fidèlement (table §6.3), y compris les entiers 64 à 256
  bits au-delà de 2^53, les décimaux exacts, les chaînes binaires (aperçu hexadécimal), `NULL`
  distinct du texte `\N`, les états d'agrégat.

### Tests et démo
- Un service `clickhouse/clickhouse-server` (LTS) dans la pile de test, en HTTP et HTTPS (CA de
  test), joignable par le sshd de test, avec un utilisateur en lecture seule (`readonly = 1`) ;
  testé en CI comme les autres moteurs.
- `pnpm demo:db` ajoute une base `tablemax_demo` ClickHouse (table d'événements d'un million de
  lignes, vue matérialisée, dictionnaire, vue) et une connexion « Demo · ClickHouse ».

## 5. Non-objectifs et anti-objectifs de l'étape 1

### Non-objectifs (étapes suivantes, §3)
- Toute écriture depuis la grille (insertion, modification, suppression), l'import de fichiers.
- Progression en direct, liste des process, compression HTTP, `FINAL`, sections dédiées aux vues
  matérialisées et dictionnaires, types imbriqués en JSON, fonctions de l'utilisateur.
- Chemin HTTP personnalisé, proxys, clusters, import TablePlus, authentification par certificat
  (au sens ClickHouse) ou JWT. Le protocole natif, jamais.

### Anti-objectifs (échec même si « ça marche »)
- Une écriture sur une base `prod` sans confirmation quand le safe mode est actif ; une lecture de
  la grille qui consomme les messages d'un moteur de flux.
- Un mot de passe dans une URL, un log, un message d'erreur, l'historique (y compris les
  identifiants passés en argument à une fonction de table, §7 K19) ou l'interface.
- Un port local ouvert pour joindre le serveur à travers SSH (#151).
- Une interface qui gèle, ou une mémoire qui grossit sans borne, sur une table de milliards de
  lignes, une requête de dix minutes ou une valeur de 500 Mo.
- Un nombre arrondi (entier au-delà de 2^53, décimal) ou des octets altérés à l'affichage.
- Un résultat tronqué par une erreur du serveur montré comme complet.
- Une dépendance qui tire `aws-lc` ou OpenSSL.
- Une régression des drivers existants : toute la suite reste verte.

## 6. Le comment

### 6.1 Transport
- **Interface HTTP de ClickHouse**, client maison au-dessus de `hyper` 1 (API bas niveau
  `client::conn::http1`, HTTP/1.1) : chaque connexion part d'un flux `relay::Route` (TCP compté,
  ou canal SSH), enveloppé par `tokio-rustls` avec la configuration de `tls::rustls_client_config`
  et le nom de l'hôte du serveur. Pas de `Prefer` : HTTP et HTTPS sont deux ports.
- **Requête** : `POST /` ; le SQL dans le corps ; dans l'URL, `query_id`, la base (`database`), la
  session serveur, les réglages et les paramètres `param_pN` (valeur au format « escaped » de
  ClickHouse — `\`, tabulation, retour à la ligne échappés —, puis encodée pour l'URL).
  Authentification par `X-ClickHouse-User` / `X-ClickHouse-Key` (en-têtes marqués sensibles),
  jamais dans l'URL ; `User-Agent: TableMax/<version>`.
- **Connexions** : gardées ouvertes et réutilisées pendant 2 s au plus (sous le `keep_alive_timeout`
  du serveur, 3 s avant 23.11 et 10 s après), deux au plus par session ; une requête qui échoue
  sur une connexion réutilisée avant toute réponse est rejouée une fois sur une connexion neuve,
  seulement si c'est une lecture.
- **Durées** : ouverture bornée par `relay::CONNECT_TIMEOUT` ; pas de délai de lecture (une requête
  longue est légitime ; on l'annule).

### 6.2 Format des résultats
- `TabSeparatedWithNamesAndTypes` : une ligne de noms, une ligne de types, puis une ligne par
  rangée, champs séparés par des tabulations, échappements `\b \f \r \n \t \0 \' \\`, `\N` pour
  `NULL`. Décodeur en flux : il lit les octets au fil de l'eau, ne garde d'un champ que ce dont la
  cellule a besoin (aperçu) et compte le reste.
- Requêtes de TableMax (grille, métadonnées, comptes) : `FORMAT TabSeparatedWithNamesAndTypes`
  écrit à la fin du SQL. Instructions de l'utilisateur : réglage `default_format` (une clause
  `FORMAT` écrite par l'utilisateur garde la priorité) ; pour un utilisateur `readonly = 1`, qui
  ne peut changer aucun réglage, la clause est ajoutée aux lectures qui n'en ont pas.
- L'en-tête de réponse `X-ClickHouse-Format` dit ce qui arrive : notre format → décodé ; un autre →
  texte brut, une ligne par ligne.
- **Erreur en cours de flux** : selon la version, le serveur casse la réponse HTTP après le texte
  de l'exception (depuis 2024), l'encadre d'une étiquette annoncée par `X-ClickHouse-Exception-Tag`,
  ou l'ajoute comme une dernière ligne. Règle : une réponse cassée, une ligne qui ne se décode pas
  (nombre de champs, fin au milieu d'une ligne), ou une dernière ligne d'une seule colonne de la
  forme `Code: <n>. DB::Exception: … (version …)` → erreur `Query` avec le message trouvé dans les
  derniers octets reçus (64 Kio au plus), sinon « the server ended the result early ».

### 6.3 Correspondance des types (valeurs de cellule)

| Type ClickHouse | Cellule |
|---|---|
| `\N` d'une colonne `Nullable(…)` | `Null` |
| `LowCardinality(T)`, `Nullable(T)`, `SimpleAggregateFunction(f, T)` | comme `T` |
| `Int8` à `Int64`, `UInt8` à `UInt32` | `Int` (`int_value` : `BigInt` au-delà de ±(2^53 − 1)) |
| `UInt64`, `Int128`, `UInt128`, `Int256`, `UInt256` | `Int` si dans ±(2^53 − 1), sinon `BigInt` (chiffres exacts) |
| `Float32`, `Float64`, `BFloat16` | `Float` ; `nan`, `inf`, `-inf` → `float_value` |
| `Decimal(P, S)` et alias | `Decimal` (texte exact) |
| `Bool` | `Bool` |
| `String` | `Text` / `LongText` si UTF-8 valide, sinon `Bytes` |
| `FixedString(N)` | zéros de fin retirés ; `Text` si le reste est de l'UTF-8 sans `\0`, sinon `Bytes` (tous les octets) |
| `Date`, `Date32`, `DateTime[(tz)]`, `DateTime64(p[, tz])`, `Time`, `Time64` | `Temporal`, texte du serveur (`2026-12-08 10:30:00.123`, fuseau de la colonne) |
| `UUID`, `IPv4`, `IPv6`, `Enum8`, `Enum16` | `Text` |
| `JSON`, `Object('json')` | `Json` |
| `Array`, `Map`, `Tuple`, `Nested`, `Variant`, `Dynamic`, types géographiques, `Interval…`, tout type inconnu | `Text` (littéral ClickHouse : `[1,2]`, `{'a':1}`, `(1,'x')`) |
| `AggregateFunction(…)` | `Bytes` (état binaire) |

`ColumnMeta.type_name` porte le type complet de la ligne des types.

### 6.4 Réglages envoyés

Lus une fois à la connexion : la version, l'utilisateur, la base courante et le niveau `readonly`
de l'utilisateur (`getSetting('readonly')`, requête sans aucun réglage).

| Réglage | Quand | `readonly` serveur 0 | 2 | 1 |
|---|---|---|---|---|
| `cancel_http_readonly_queries_on_client_close=1` | toujours | oui | oui | non |
| `readonly=2` | requêtes de TableMax, instructions classées lecture | oui | (déjà) | non |
| `stream_like_engine_allow_direct_select=0` | requêtes de TableMax | oui | oui | non (défaut serveur) |
| `default_format=TabSeparatedWithNamesAndTypes` | instructions de l'utilisateur | oui | oui | non : `FORMAT` ajouté aux lectures |

Ne sont pas des réglages, donc toujours envoyés : `query_id` (`tablemax-<uuid>`), `database`,
`session_id` / `session_timeout` / `session_check`, `param_pN`.

### 6.5 Métadonnées
- Bases : `system.databases`. Objets : `system.tables` (`engine` → table ou vue, §7 K14 ;
  `is_temporary = 0` ; noms `.inner…` exclus). Colonnes : `system.columns` (`type`, `position`,
  `default_kind`, `default_expression`, `comment`). Index de saut : `system.data_skipping_indices`.
  Clés : `system.tables.primary_key`, `sorting_key`. Toutes ces requêtes sont paramétrées
  (`{db:String}`, `{t:String}`).
- `TableInfo` : `primary_key` vide et `row_key` absent (rien n'identifie une ligne) ; la clé
  primaire apparaît comme index primaire non unique ; nouveau champ interne `order_key` (non
  sérialisé) = les premières colonnes simples de la clé de tri, pour ordonner les pages.
- Comptes : `system.tables.total_rows` quand le moteur le tient (famille MergeTree : exact et
  gratuit) → `Exact`, même au-delà du seuil ; sinon le compte plafonné existant
  (`build_filtered_count`).

### 6.6 Pages de la grille
- `SELECT * FROM `db`.`t` [WHERE …] [ORDER BY …] LIMIT n OFFSET m FORMAT …` : tri de
  l'utilisateur, sinon `order_key` (lecture dans l'ordre de la clé, peu coûteuse), sinon pas
  d'ordre. Ordre stable aux égalités près, comme un tri utilisateur MongoDB.
- Valeurs liées : `{pN:<type de base>}` (type sans `Nullable` / `LowCardinality`, accepté seulement
  si son texte est sûr : parenthèses et apostrophes équilibrées, ni `{`, `}` ni `;` hors d'une
  chaîne ; sinon `{pN:String}`) ; texte et motifs en `{pN:String}`.
- `LIKE` sans clause `ESCAPE` (ClickHouse n'en a pas) : « contient » échappe `\`, `%`, `_` par `\`.
  Colonne non textuelle en `LIKE` ou « toutes colonnes » : `toString(col)` ; les états d'agrégat
  sont exclus de « toutes colonnes ».
- Identifiants entre accents graves, `\` et `` ` `` échappés par `\` ; littéraux d'affichage
  `'…'` avec `\\` et `\'`, octets `unhex('…')`.

### 6.7 Éditeur SQL et session serveur
- La session serveur d'un onglet naît à sa première instruction (`session_id = tablemax-<uuid>`,
  `session_timeout = 3600`, ou le défaut du serveur s'il refuse cette durée) ; ensuite
  `session_check = 1` : une session expirée devient `ConnectionLost` (l'onglet se reconnecte, comme
  après une coupure PostgreSQL) au lieu de perdre `USE` / `SET` en silence. La base de la
  connexion n'est envoyée qu'à la première requête (elle écraserait un `USE`).
- La navigation (grille, barre latérale, catalogue) n'a pas de session serveur : chaque requête
  est indépendante et peut tourner en parallèle.
- Une instruction par requête (le serveur refuse le multi-instructions) ; l'éditeur découpe déjà.
- Plafond : `MAX_RESULT_ROWS` lignes, puis la réponse est abandonnée (le serveur arrête la lecture).
- Lignes écrites : `written_rows` de `X-ClickHouse-Summary` pour une écriture, s'il est non nul.

### 6.8 Annulation
- Le `Canceller` d'une session abandonne ses requêtes en cours (la future HTTP est lâchée, hyper
  ferme la connexion : réponse immédiate `Cancelled`), puis envoie, sur une connexion neuve, sans
  session ni `readonly`, vers l'adresse de la requête (`Route::connect_again`),
  `KILL QUERY WHERE query_id IN ('…') ASYNC` (identifiants générés par TableMax, seuls caractères
  `[a-z0-9-]`). Le `KILL` ne vise que les requêtes de l'utilisateur de la session (`AND user = currentUser()`).
  Vérifié sur 25.8 : ce `KILL QUERY … WHERE` exige `SELECT(query_id, user, query) ON
  system.processes`, même pour ses propres requêtes, `readonly = 1` compris (code 497 sans ce
  droit). Quand le `KILL` est refusé, l'appel répond tout de même `Cancelled` aussitôt, mais la
  requête continue sur le serveur jusqu'à sa fin (aux niveaux 0 et 2, une lecture s'arrête quand
  le client part, grâce à `readonly=2` et `cancel_http_readonly_queries_on_client_close=1` ;
  pas au niveau 1, ni pour une écriture).
- Après une annulation, la requête suivante de la même session serveur réessaie pendant
  `CANCEL_TIMEOUT` si le serveur répond « session verrouillée » (code 373).

### 6.9 Erreurs

| Cas | `ErrorKind` |
|---|---|
| Serveur injoignable, TLS refusé, SSH en échec à l'ouverture | `Connection` |
| HTTP 401 / 403 ; codes 192, 193, 194, 516 (utilisateur, mot de passe) | `Auth` |
| Code 497 (droits insuffisants) et toute autre exception | `Query` |
| Requête abandonnée, code 394 | `Cancelled` |
| Code 372 (session expirée), connexion perdue en cours de requête sans exception lisible | `ConnectionLost` |

Message : `Code: <n>. DB::Exception: <texte>`, sans la trace de pile ni le suffixe de version.

## 7. Décisions (prises sans le propriétaire, à contester si besoin)

- **K1 — Interface HTTP (8123 / 8443), jamais le protocole natif.** *Pourquoi* : TablePlus fait
  de même ; un flux TCP ou TLS par requête s'insère tel quel dans `relay::Route` (TCP compté, SSH
  sans listener) et dans notre TLS ; ClickHouse Cloud et les pare-feux exposent HTTPS ; le natif
  demanderait le format `Native` complet, sa compression et son propre port TLS.
- **K2 — Client maison sur `hyper` 1 (bas niveau) et `tokio-rustls` (ring), pas le crate officiel
  `clickhouse`.** *Pourquoi* : (a) le flux doit venir de `relay::Route`, alors que le crate veut
  un pool `hyper-util` avec son connecteur ; (b) le TLS doit être celui de `tls.rs` (verify-ca,
  CA, certificat client), le crate configure son propre rustls (`aws-lc` par sa feature
  `rustls-tls`) ; (c) son atout, des lignes typées par serde, ne sert pas un client générique, qui
  lirait de toute façon des octets bruts ; (d) moins de dépendances, ring garanti.
- **K3 — Format `TabSeparatedWithNamesAndTypes`.** *Pourquoi* : chaque type ClickHouse, présent et
  futur, a une forme texte ; les octets d'une `String` arrivent intacts ; `NULL` (`\N`) se
  distingue du texte ; le décodeur en flux est simple et borne chaque champ. Écartés :
  `RowBinaryWithNamesAndTypes` (un décodeur binaire par type ; un état `AggregateFunction` ou un
  type nouveau, impossible à sauter, rend toute la réponse illisible) et
  `JSONCompactEachRowWithNamesAndTypes` (une chaîne binaire y devient du JSON invalide, ou est
  remplacée par U+FFFD : octets perdus). Coût accepté : tableaux, maps et tuples s'affichent en
  littéral ClickHouse, pas en JSON (étape 3).
- **K4 — Aucune écriture depuis la grille à l'étape 1, pas même l'insertion.** *Pourquoi* : rien
  n'identifie une ligne (clé primaire non unique, doublons des moteurs Replacing) ; pas de
  transaction, alors que le panneau des modifications promet « tout ou rien » ; `UPDATE` /
  `DELETE` sont des mutations lourdes et asynchrones, ou des variantes légères qui dépendent de la
  version ; insérer ligne à ligne est un anti-modèle ClickHouse (une part par insertion) et rare
  au quotidien. L'éditeur SQL couvre les écritures occasionnelles, sous le safe mode.
- **K5 — Garde serveur `readonly = 2` sur toutes les lectures** (requêtes de TableMax et
  instructions classées lecture), quand l'utilisateur est à `readonly = 0`. *Pourquoi* : une erreur
  du classifieur ne peut plus devenir une écriture sans confirmation ; coût nul (`readonly = 2`
  permet `SET`, les fonctions de table et les tables temporaires). Jamais envoyé à un utilisateur
  déjà en lecture seule (le serveur refuse de changer `readonly`). Un test vérifie que le réglage
  d'une requête ne reste pas dans la session serveur.
- **K6 — Utilisateurs `readonly = 1` pris en charge** : aucun réglage envoyé, `FORMAT` écrit dans
  la requête. *Pourquoi* : profil courant des comptes d'analyse ; le serveur refuse tout
  changement de réglage pour eux.
- **K7 — La grille ne consomme jamais un flux** : `stream_like_engine_allow_direct_select = 0` sur
  les requêtes de TableMax. *Pourquoi* : un `SELECT` sur une table Kafka, RabbitMQ, NATS ou FileLog
  consomme ses messages (perte pour le pipeline). L'éditeur SQL garde le défaut du serveur : c'est
  alors le geste explicite de l'utilisateur.
- **K8 — Session serveur seulement pour l'éditeur SQL**, née à la première instruction de l'onglet ;
  navigation sans état. *Pourquoi* : `USE`, `SET` et tables temporaires durent par onglet comme
  ailleurs ; la navigation n'en a pas besoin et peut paralléliser ; `session_check` rend une
  expiration visible (`ConnectionLost`) au lieu de silencieuse.
- **K9 — Annulation = abandon de la requête HTTP + `KILL QUERY` par `query_id`.** *Pourquoi* :
  fermer la connexion n'arrête que les lectures (et seulement avec
  `cancel_http_readonly_queries_on_client_close`) ; un `INSERT … SELECT` ou une mutation
  continueraient ; le `query_id` est connu avant l'envoi.
- **K10 — Pas de progression en direct à l'étape 1.** *Pourquoi* : `hyper` ne rend une réponse
  qu'avec tous ses en-têtes (les `X-ClickHouse-Progress` arriveraient d'un bloc, et plus de 100
  feraient échouer la réponse) ; TablePlus n'en montre pas ; l'étape 3 la fera par
  `system.processes` ou par un format à progression intégrée.
- **K11 — Gros résultats** : plafond de l'onglet SQL puis réponse abandonnée ; champ énorme gardé en
  aperçu seulement ; jamais `wait_end_of_query` (il ferait tout tamponner au serveur).
- **K12 — Une erreur en cours de flux est une erreur** (règle §6.2), le message du serveur à
  l'appui.
- **K13 — Ordre des pages** : tri de l'utilisateur, sinon préfixe de colonnes simples de la clé de
  tri. *Pourquoi* : `OFFSET` à peu près stable pour un coût nul ; un `ORDER BY` sur toutes les
  colonnes serait ruineux sur une grosse table.
- **K14 — Objets** : « Views » = `View`, `MaterializedView`, `LiveView`, `WindowView`,
  `Dictionary` ; « Tables » = tous les autres moteurs ; tables `.inner…` cachées ; bases système
  listées. *Pourquoi* : pas de nouveau `ObjectKind` à l'étape 1 (il toucherait toute l'interface) ;
  ces objets se lisent comme des vues et ne s'éditent pas ; sections dédiées à l'étape 3.
- **K15 — Comptes exacts par `total_rows`** quand le moteur le tient, compte plafonné sinon.
- **K16 — TLS sans `prefer`** ; nom vérifié = hôte du serveur, même à travers SSH. *Pourquoi* :
  HTTP n'a pas de TLS opportuniste (deux ports) ; parité TablePlus pour `verify-full` derrière
  un bastion.
- **K17 — Accents graves pour les identifiants**, échappement par `\` (ce qu'écrit
  `SHOW CREATE TABLE`) ; chaînes `'…'` avec `\\` et `\'` ; octets `unhex('…')` (accepté par toutes
  les versions).
- **K18 — Paramètres serveur typés `{pN:Type}`** par le type de base de la colonne, comme le
  `CAST` PostgreSQL : l'index de la clé et la comparaison exacte des grands entiers sont
  préservés ; jamais de valeur de l'utilisateur dans le texte SQL.
- **K19 — Historique** : une instruction qui appelle une fonction de table capable de porter des
  identifiants en argument (`remote`, `remoteSecure`, `mysql`, `postgresql`, `mongodb`, `redis`,
  `s3`, `s3Cluster`, `gcs`, `azureBlobStorage`, `url`, `hdfs`, `odbc`, `jdbc`, `iceberg…`,
  `deltaLake`, `hudi`) ne va pas dans l'historique, comme celles qui contiennent `IDENTIFIED` ou
  `PASSWORD`. *Pourquoi* : ces secrets sont positionnels, aucun mot-clé ne les signale.
- **K20 — Drapeau expérimental `clickhouse`** (`TABLEMAX_EXPERIMENTAL`) jusqu'à la dernière tâche,
  comme MongoDB : chaque tâche mergée respecte malgré tout les anti-objectifs.
- **K21 — Versions** : testé sur la LTS 25.8 ; visé à partir de 23.8 ; pas de refus des versions
  plus anciennes (la version est lue, les requêtes de métadonnées qui diffèrent sont isolées).
- **K22 — Dates telles que le serveur les écrit** (fuseau de la colonne), sans conversion ISO / UTC.
  *Pourquoi* : c'est ce que montre `clickhouse-client` ; une conversion cacherait le fuseau.
- **K23 — Mot de passe dans un en-tête sensible**, jamais dans l'URL ; un mot de passe ou un nom
  d'utilisateur contenant des caractères de contrôle est refusé avec un message clair. En HTTP
  sans TLS vers un hôte distant, l'avertissement « en clair » existant du formulaire s'applique.
- **K24 — Identité visible côté serveur** : `User-Agent: TableMax/<version>` et `query_id`
  préfixé `tablemax-` (dans `system.query_log`). *Pourquoi* : un administrateur reconnaît les
  requêtes de l'outil ; même question que `application_name` pour PostgreSQL (#15).
- **K25 — Capacités ClickHouse** : `sqlEditor`, `ddl`, `throughput` vrais ; `gridEditing`,
  `routines`, `foreignKeys`, `documents`, `databaseSwitch` faux ; toute capacité ajoutée par un
  autre plan (`processes`, `users`, `structureEditing`…) fausse pour ClickHouse.
- **K26 — L'export de fichiers (#12) passe par `Session::stream_rows`**, implémenté par ClickHouse
  avec le même décodeur en valeurs entières ; la tâche attend celle du plan import-export.

## 8. Questions ouvertes pour le propriétaire

Le plan ne dépend d'aucune réponse ; chacune changerait une tâche précise.

1. Insérer des lignes depuis la grille dès l'étape 1 (K4) ?
2. Tableaux, maps et tuples en littéral ClickHouse (K3) plutôt qu'en JSON ?
3. Vues matérialisées et dictionnaires rangés dans « Views » (K14) ?
4. Forcer `readonly = 2` sur les lectures (K5) : d'accord pour que TableMax pose ce réglage ?
5. `User-Agent` et `query_id` qui nomment TableMax côté serveur (K24) ?
6. Dates sans conversion de fuseau (K22) ?
7. Progression en direct dès l'étape 1 (K10) ?
8. Jamais le protocole natif (K1) ?

## 9. Laissé au constructeur

- Les requêtes exactes sur les tables système, dans le respect du §6.5 et de K21.
- La liste des mots-clés, types et fonctions du dialecte CodeMirror ClickHouse (au minimum ceux
  de la documentation du langage : clauses `PREWHERE`, `SAMPLE`, `FINAL`, `ARRAY JOIN`,
  `LIMIT … BY`, `SETTINGS`, `FORMAT` ; types §6.3 ; fonctions d'agrégat et de date courantes).
- Le texte exact des messages d'erreur du backend (anglais) hors ceux nommés ici ; les codes
  d'exception du §6.9 sont à confirmer contre `ErrorCodes.cpp` de la version testée.
- La forme interne du décodeur et du client HTTP, dans le respect des interfaces du plan.
- Le découpage fin des tests au-delà de ceux que le plan nomme.
