# TableMax — Redis : feuille de route et étape 1 « Clés et console »

Date : 2026-12-08 · Statut : à valider · Epic : #6 · Spec parente : `2026-10-16-tablemax-design.md`
(§3 « prévu plus tard » : autres drivers ; §4 règles de sécurité) · Modèle suivi : la spec MongoDB
`2026-10-19-tablemax-mongodb-design.md` (couche de capacités).
Plan : `docs/superpowers/plans/2026-12-08-tablemax-redis-01.md`.
Référence fonctionnelle : la documentation publique de TablePlus (tableplus.com/docs), lue le
2026-12-08 — elle ne décrit presque rien de Redis au-delà des gestes communs (⌘K pour changer de
base, onglets aperçu, éditeur de requêtes) ; `docs/research/2026-10-16-tableplus-linux-analysis.md`
(TablePlus a un driver « Redis (+Sentinel) »). Les gestes communs suivent TablePlus ; le
comportement propre à Redis est décidé ici (§6). Rien n'est repris de TablePlus (code, textes,
icônes, assets).

## 1. Intention et pourquoi

Ajouter Redis à TableMax : parcourir les clés d'un serveur Redis (ou compatible : Valkey…), lire
leurs valeurs quel que soit leur type, et taper des commandes dans une console — avec les mêmes
garanties que pour PostgreSQL ou MySQL (trousseau, tunnel SSH, TLS, safe mode, rien qui gèle).

- **Pourquoi** : Redis est le deuxième moteur le plus présent à côté des bases SQL du
  propriétaire (caches et sessions Magento, files de jobs, compteurs). Aujourd'hui il faut
  `redis-cli` ou un autre outil pour regarder une clé de cache, vérifier un TTL ou vider une clé.
- **Redis n'est pas relationnel** : ni schémas, ni tables, ni SQL. C'est la troisième famille de
  la couche de capacités posée par MongoDB (SQL, documents, **clé-valeur**).
- **Succès de l'étape 1** : quelqu'un qui a un Redis (local, sur un serveur via SSH, ou hébergé
  avec `rediss://`) le connecte, choisit sa base avec `Ctrl+K`, retrouve une clé dans l'arbre des
  espaces de noms (`shop:cart:42`) en tapant un bout de son nom, voit son type, son TTL et sa
  valeur (chaîne en texte, JSON indenté ou hexadécimal ; hash, liste, set, sorted set, stream en
  grille), supprime une clé de cache après confirmation, et tape `TTL`, `HGETALL` ou `EXPIRE` dans
  une console — `FLUSHDB` étant confirmé partout et refusé sur une connexion `prod` en safe mode.
  Sans jamais envoyer `KEYS`.

## 2. Constats sur le code existant (les points d'appui)

- **Couche de capacités** (MongoDB, Task 1, #65, mergée) : `driver/mod.rs` sépare
  `SessionBase` (lister, compter, annuler, fermer, `is_lost`, `catalog`, `list_databases`) de
  `Session` (SQL) et de `DocumentSession` ; `connect()` renvoie une `AnySession { Sql, Documents }`
  avec `base()`, `sql()`, `documents()` (mauvaise famille → `Invalid`, « not supported by this
  connection »). `Capabilities` (`sql_editor`, `grid_editing`, `routines`, `ddl`,
  `foreign_keys`, `documents`, `database_switch`, `throughput`) est calculée par
  `driver::capabilities(kind)` et envoyée dans `WorkspaceInfo.capabilities` ; l'interface la lit
  par `capabilitiesOf(workspace)` (jamais par le dialecte). Redis ajoute une famille au même
  endroit.
- **Cycle de vie commun** (`manager.rs`) : secrets résolus juste avant chaque connexion (trousseau
  ou secret tenu en mémoire pour le mode « demander »), tunnel SSH du workspace, connexion de
  navigation reconstruite après une perte (`browse_any`, `on_browse_any` rejoue une lecture une
  fois sur `ConnectionLost`, jamais une écriture), **sessions dédiées** (`open_sql_session`,
  `open_sql_session_on`, `close_sql_session`) avec exclusivité de lot (`BatchCtl`, `EndBatch`)
  et annulation (`cancel`, renvoi tant que l'instruction tourne). Aujourd'hui ces sessions sont
  SQL seulement (`SqlSession.session: Arc<dyn Session>`, `sql_only`).
- **Safe mode** : `workspace_safe_mode` (le plus strict du mode enregistré et du mode
  d'ouverture, échec fermé sur `ConfirmAll`), `safety::needs_confirmation`,
  `ErrorKind::ConfirmationRequired` (indices à confirmer) avant tout envoi ; toute nouvelle
  écriture doit passer par là (`src-tauri/CLAUDE.md`).
- **Historique** (`history.rs`) : par connexion, plafonné, effaçable ; `has_credentials` écarte
  ce qui peut porter un mot de passe. Les commandes Redis ont leurs propres formes à écarter.
- **TLS** (`driver/tls.rs`) : `rustls_client_config(&SslConfig)` construit la configuration
  rustls (ring) de chaque mode, avec fichier CA, certificat et clé client. Redis fait du TLS
  direct (pas de négociation dans le protocole) : il suffit de la poser sur un flux avec
  `tokio-rustls`, déjà dans l'arbre de dépendances (0.26.6, via `tokio-postgres-rustls`).
- **Réseau** : connexion directe comptée par `relay::connect_server` + `traffic::Counted` (#112) ;
  tunnel SSH sur `main` = un écouteur local (`SshTunnel::local_addr`, `ConnectParams.dial`).
  L'issue #151 (branche `issue-151-ssh-tunnel-no-open-forwarder`, PR pas encore ouverte) le
  remplace par un canal par connexion (`SshTunnel::open_stream`, `ConnectParams::route()` /
  `Route::connect()`), donné au driver comme flux. Le client Redis retenu (§6, R1) prend un flux
  fourni par l'appelant : il s'adapte aux deux, par une seule fonction.
- **Drapeau expérimental** (`flags.rs`) : `TABLEMAX_EXPERIMENTAL` (liste séparée par des
  virgules), commande `app_flags`, `scripts/test-dbs.sh env` qui exporte `mongodb`.
- **Interface** : deux sortes d'onglets, `table` et `query` (une cinquantaine de branchements
  sur `tab.kind`), aperçu / épinglé, MRU, restauration de session (`stores/session.ts`,
  `dialectOf`). `WorkspaceView.TabContent` rend `TableDataTab` (avec `sqlDialect`, qui lève une
  erreur sans dialecte) ou `QueryTab`. La barre latérale a trois segments (Items, Queries,
  History) ; Items = `ObjectSidebar`, arbre virtualisé maison. `Ctrl+K` (`database.open`) ouvre
  la liste des bases si `databaseSwitch`, sinon **la liste des schémas** du workspace, et
  `setSchema` change le schéma courant. `DataGrid` sait s'afficher en lecture seule (résultats
  SQL) avec le panneau de détail en lecture seule (#142). `ConfirmRunDialog` montre les
  instructions à confirmer et le bandeau du safe mode. `features/grid/prettyJson.ts` indente du
  JSON.
- **Pièges relevés** :
  - `capabilitiesOf` traite tout workspace sans dialecte comme « documents » tant qu'il ne s'est
    pas connecté (workspace restauré) : un workspace Redis restauré aurait les capacités de
    MongoDB jusqu'à sa connexion.
  - `defaultSchema` prend le premier schéma pour un workspace sans dialecte : la base
    configurée (`redis://…/3`) serait ignorée.
  - Le plan import / export (#12) conditionne ses entrées d'export par `!capabilities.documents` :
    une condition « réservé au SQL » doit lire `sqlEditor`, sinon elle vaut aussi pour Redis.
  - Les tâches d'interface MongoDB restantes (#70 formulaire, #71 onglet de collection) ne sont
    pas faites ; elles toucheront les mêmes fichiers (`ConnectionForm.tsx`,
    `WorkspaceView.tsx`) : conflits d'ajout, aucune dépendance.
- **Faits vérifiés sur les bibliothèques** (crates.io et documentation, 2026-12-08) : `redis`
  (redis-rs) 1.8.4 publié le 2026-12-06 (2.0.0-rc.5 en préparation), MSRV 1.88 ; fonctions par
  défaut `acl`, `streams`, `geospatial`, `script`, `num-bigint` ; avec
  `default-features = false` et `tokio-comp`, aucune dépendance TLS.
  `aio::MultiplexedConnection::new_with_config(&RedisConnectionInfo, stream, AsyncConnectionConfig)`
  accepte tout `AsyncRead + AsyncWrite + Unpin + Send` et renvoie la connexion et la tâche qui la
  pilote (à lancer soi-même). `AsyncConnectionConfig` a par défaut un délai de réponse de
  **500 ms** (à remplacer). `fred` : dernière version 10.1.0 du 2025-02-27. `tokio-rustls` 0.26 :
  fonctions par défaut `logging`, `tls12`, **`aws_lc_rs`** (à désactiver).

## 3. Feuille de route

Chaque étape est utilisable seule et aura sa propre courte conception, son plan et ses issues
rattachées à l'epic #6.

| # | Étape | Contenu principal |
|---|---|---|
| 1 | **Clés et console** (ce plan) | Connexion (hôte, port, utilisateur ACL, mot de passe, base, TLS dont `rediss://`, SSH, import / copie d'URL) ; bases `db0`…`dbN` avec leur nombre de clés, `Ctrl+K` ; arbre des clés par espaces de noms, chargé par `SCAN` (jamais `KEYS`), recherche, filtre de type ; onglet de clé : type, TTL, taille, encodage, mémoire, lecteur par type (chaîne texte / JSON / hexa, hash, liste, set, sorted set, stream) ; suppression d'une clé confirmée ; console de commandes avec classes de commandes, safe mode et historique. |
| 2 | **Édition** | Créer une clé (choix du type), renommer, poser / retirer un TTL, éditer une chaîne (texte, JSON), ajouter / modifier / supprimer un champ de hash, un élément de liste, de set, de sorted set (score), ajouter / supprimer une entrée de stream ; supprimer plusieurs clés ou tout un espace de noms (`SCAN` + `UNLINK` par lots, progression, annulation) ; chaque écriture confirmée et sous le safe mode ; recherche de clés dans la palette (`Ctrl+P`). |
| 3 | **Topologies** | Redis Cluster (slots, `SCAN` agrégé par nœud, redirections `MOVED` / `ASK`) ; Sentinel (découverte du maître par son nom, comme le driver « Redis Sentinel » de TablePlus) ; socket Unix ; lecture sur réplique. |
| 4 | **Observation** | Tableau `INFO` (mémoire, clients, opérations, hits / misses), `SLOWLOG`, `CLIENT LIST` dans la liste des process (#15, `CLIENT KILL` sous le safe mode), analyse mémoire et grosses clés (échantillonnage `SCAN` + `MEMORY USAGE`), latence ; Pub/Sub (abonnement dans une session dédiée, messages en flux) ; `MONITOR` confirmé. |
| 5 | **Compléments** | Types des modules (RedisJSON, TimeSeries, Bloom, Search `FT.*`, vector sets ; intégrés à Redis 8), TTL de champs de hash (Redis 7.4+), RESP3, groupes de consommateurs des streams, import / export (JSON, socle de l'epic #12), import des connexions Redis d'un export TablePlus, scripts de console enregistrés, classification dynamique des commandes (`COMMAND INFO`), Valkey dans la matrice de tests. |
| — | **Exclu** | APIs de gestion des offres hébergées (Redis Cloud, ElastiCache…), toute fonction qui envoie des données ailleurs que vers le serveur de l'utilisateur. |

## 4. Étape 1 « Clés et console » : objectifs

### Connexion
- Nouveau driver **Redis** dans le formulaire (réglages habituels : nom, couleur, groupe, tag
  d'environnement, safe mode), visible seulement avec le drapeau expérimental `redis` tant que
  l'étape n'est pas finie.
- Champs : hôte, port (**6379**), utilisateur (facultatif ; vide = l'utilisateur `default` de
  Redis), mot de passe (trousseau, « demander à chaque fois » ou aucun), **base** (index, défaut
  0), **séparateur de clés** (défaut `:`, vide = liste plate), TLS, SSH.
- **TLS** : `Disable`, `Require` (chiffré sans vérifier le certificat), `VerifyCa`, `VerifyFull`,
  avec fichier CA et certificat / clé client facultatifs. Défaut : `VerifyFull` pour un hôte
  distant en direct, `Disable` en local ou à travers SSH. À travers SSH, tous les modes marchent
  (le nom vérifié est l'hôte tel que le serveur SSH le voit).
- **URL** : l'import d'URL et « Copy URL » existants gèrent `redis://` et `rediss://`
  (`[user[:password]@]host[:port][/db]`, `?sslmode=` et `ssh=` comme les autres URLs de
  TableMax). Un mot de passe trouvé dans une URL n'est jamais enregistré dans l'URL ni dans
  `app.db` (il est proposé pour le trousseau) ; `unix://` est refusé avec un message.
- **Serveurs** : Redis autonome (et réplique, en lecture), versions visées ≥ 5, testé sur Redis 7 ;
  compatibles par le protocole (Valkey…) sans garantie de test. Un serveur en mode cluster ou une
  sentinelle est **refusé à la connexion** avec un message qui l'explique (étape 3).

### Parcourir
- Les **bases logiques** sont les schémas du workspace : `db0` … `dbN` (N d'après
  `CONFIG GET databases`, sinon d'après `INFO keyspace`, sinon 16), chacune avec son nombre de
  clés ; la base de la connexion est choisie à l'ouverture ; `Ctrl+K` (comme TablePlus) et le
  sélecteur en tête de la barre latérale changent de base.
- **Arbre des clés** (segment Items de la barre latérale) : clés regroupées par espaces de noms
  selon le séparateur de la connexion (dossiers d'abord, puis clés, par ordre alphabétique),
  chaque clé avec une marque de type et une marque « expire » ; un dossier montre le nombre de
  clés chargées dessous. Virtualisé : 100 000 clés restent fluides.
- **Chargement par `SCAN`**, jamais `KEYS` : un premier lot à l'ouverture, puis « Load more » et
  « Load all » (jusqu'à 100 000 clés, au-delà un message invite à affiner la recherche), avec le
  total de la base (`DBSIZE`) affiché ; « Refresh » recommence.
- **Recherche** : texte simple = « contient », sans tenir compte de la casse ; texte avec `*`, `?`
  ou `[` = motif glob de Redis tel quel ; **filtre de type** (tous, string, hash, list, set,
  zset, stream). La recherche part au serveur (`SCAN … MATCH … TYPE`), pas seulement sur les clés
  déjà chargées.
- Clic sur une clé = onglet aperçu ; double clic ou `Entrée` = onglet épinglé ; menu : « Copy Key
  Name », « Open in New Tab », « Delete Key… ».
- Les clés binaires (octets non UTF-8, caractères de contrôle) s'affichent échappées
  (`\x00`) et restent utilisables (ouverture, suppression).

### Onglet de clé
- **En-tête** : nom (copiable), type, **TTL** (compte à rebours vivant, « No expiry »),
  taille (octets d'une chaîne, nombre d'éléments sinon), encodage, mémoire (`MEMORY USAGE`, masquée
  si le serveur la refuse), « Refresh » (`tab.reload`), « Delete… ». Une clé disparue (expirée)
  affiche « Key not found » et « Refresh ».
- **Lecteur par type** (lecture seule) :
  - **string** : vue **Text**, **JSON** (indenté, si la valeur en est un) ou **Hex** ; choix
    automatique (JSON valide → JSON, UTF-8 → Text, sinon Hex), modifiable ; le premier Mio est
    chargé, « Load whole value » charge le reste jusqu'à 16 Mio ;
  - **hash** : grille `field`, `value` (avec recherche sur les champs) ;
  - **list** : grille `index`, `value` ;
  - **set** : grille `member` (avec recherche) ;
  - **zset** : grille `member`, `score`, par score croissant ;
  - **stream** : grille `id`, `fields` (objet JSON des champs de l'entrée) ;
  - autres types (modules : `ReJSON-RL`, `TSDB-TYPE`…) : « No viewer for this type yet » avec
    l'en-tête complet.
- Les grilles sont la `DataGrid` en lecture seule (copie, sélection, clavier) avec le panneau de
  détail (`Ctrl+I`) en lecture seule ; chargement par pages (« Load more ») ; une valeur JSON
  (objet ou tableau) s'affiche comme une cellule JSON.

### Supprimer une clé
- « Delete Key… » (en-tête de l'onglet, menu de l'arbre) : une confirmation montre toujours la
  commande exacte (`UNLINK "shop:cart:42"`) et, sur une connexion protégée, le bandeau du safe
  mode ; après la suppression l'onglet de la clé se ferme et l'arbre la retire. Une seule clé à
  la fois à cette étape.

### Console
- `Ctrl+T` (et le bouton de la barre d'outils, et la palette) ouvre une **console** dans un
  onglet de requête : une commande par ligne en syntaxe `redis-cli` (mots séparés par des
  espaces, guillemets doubles avec `\n`, `\t`, `\xHH`…, guillemets simples), lignes vides et
  lignes `#…` ignorées. `Ctrl+Entrée` exécute la ligne courante ou les lignes sélectionnées,
  `Ctrl+Maj+Entrée` tout ; complétion des noms de commandes.
- **Sortie** dans le style de `redis-cli` (`(integer) 1`, `(nil)`, `1) "a"`, `(error) …`), avec
  la durée de chaque commande ; une réponse énorme est coupée (10 000 éléments, 10 000
  caractères par chaîne) avec une mention.
- La console a **sa propre connexion** ; elle s'ouvre sur la base courante du workspace, et
  `SELECT n` y change la base (affichée dans l'en-tête de la console). Les commandes bloquantes
  (`BLPOP … 0`) sont permises ; « Cancel » ferme la connexion de la console (la suivante en rouvre
  une).
- **Classes de commandes et safe mode** (détail en R11) : lectures, écritures, commandes
  d'administration dangereuses (`FLUSHALL`, `FLUSHDB`, `KEYS`, `CONFIG`, `SHUTDOWN`, `DEBUG`…) et
  commandes refusées (`AUTH`, `SUBSCRIBE`, `MONITOR`…). Une commande dangereuse est **toujours**
  confirmée et **refusée** sur une connexion `prod` quand le safe mode y est actif ; lectures et
  écritures suivent le mode de la connexion comme le SQL. La confirmation montre les lignes
  exactes et signale les dangereuses.
- Les commandes exécutées vont dans l'**historique** de la connexion (segment History de la barre
  latérale), sauf celles qui portent un secret.

### Tests et démo
- Redis 7 (`redis:7-alpine`) dans la pile de test, avec mot de passe, un utilisateur ACL en
  lecture seule, un port TLS et un accès par le sshd de test ; testé en CI comme les autres
  moteurs.
- `pnpm demo:db` ajoute des clés de démonstration dans `db0` (espaces de noms `shop:…`, chaque
  type, des TTL, une valeur JSON, une valeur binaire) et une connexion « Demo · Redis ».

## 5. Non-objectifs et anti-objectifs de l'étape 1

### Non-objectifs (étapes suivantes, §3)
- Toute écriture depuis l'arbre ou l'onglet de clé **autre que la suppression d'une clé** :
  création, renommage, TTL, édition des valeurs, suppression multiple ou par espace de noms
  (étape 2). La console, elle, peut écrire (sous le safe mode).
- Cluster, Sentinel, socket Unix (étape 3) ; Pub/Sub, `MONITOR`, `INFO` en tableau, liste des
  clients (étape 4) ; types des modules, RESP3, groupes de consommateurs, import / export,
  recherche de clés dans la palette, scripts enregistrés (étape 5).
- Import des connexions Redis d'un export TablePlus (toujours ignorées avec un avertissement).

### Anti-objectifs (échec même si « ça marche »)
- TableMax envoie **`KEYS`** ailleurs que dans une ligne tapée par l'utilisateur et confirmée.
- Une commande dangereuse part **sans confirmation**, ou part sur une connexion `prod` dont le
  safe mode est actif ; une commande refusée (`AUTH`, `MONITOR`…) part tout court.
- Un mot de passe se retrouve dans `app.db`, une URL affichée ou copiée, l'historique, un message
  d'erreur, les logs ou la sortie `Debug` d'un type.
- L'interface gèle (base de 10 millions de clés, liste de 1 million d'éléments, chaîne de
  100 Mio) : tout est paginé, borné et asynchrone.
- Une dépendance tire `aws-lc` ou OpenSSL.
- Les autres moteurs régressent : suites existantes vertes, interface SQL et MongoDB inchangées.
- Une donnée part ailleurs que vers le serveur de l'utilisateur.

## 6. Décisions

- **R1 — Client : `redis` (redis-rs) 1.8, pas `fred`.**
  `redis = { version = "1.8", default-features = false, features = ["tokio-comp"] }`.
  1. **Maintenance** : redis-rs publie tous les mois (1.8.4 le 2026-12-06, 2.0 en RC), sous
     l'organisation du projet ; `fred` n'a rien publié depuis février 2025.
  2. **Flux fourni par l'appelant** : `MultiplexedConnection::new_with_config` prend n'importe
     quel flux. TableMax ouvre donc lui-même la connexion — TCP compté (#112), canal du tunnel
     SSH (et, après #151, sans aucun écouteur local) — et pose TLS dessus. `fred` ouvre ses
     connexions lui-même (il faudrait un relais local, ce que #151 cherche à supprimer).
  3. **TLS** : sans aucune fonction TLS de redis-rs, TLS est fait par `tokio-rustls`
     (`default-features = false`, `ring`, `tls12`, `logging`) avec `rustls_client_config` :
     mêmes modes, mêmes racines, même certificat client que PostgreSQL, et ni `aws-lc` ni
     OpenSSL par construction.
  Pas de `ConnectionManager` (il compose lui-même ses connexions) : la reconnexion est celle du
  `SessionManager`. Passage à 2.0 : une issue à part quand elle sera stable.
- **R2 — Protocole RESP2.** Compris par tous les serveurs (y compris Redis 5, les offres
  hébergées anciennes, Valkey) ; `HELLO 3` n'apporterait que des types de réponse plus riches.
  RESP3 → étape 5.
- **R3 — Modèle : base logique = schéma, clé = objet, onglet de clé = onglet de table.** Les
  schémas s'appellent `db0`…`dbN` (le nom que Redis donne dans `INFO keyspace`) ; une clé ouverte
  est un onglet `table` d'`ObjectRef { schema: "db3", name: <clé échappée> }`. Tout le reste vient
  gratuitement : aperçu / épinglé, MRU, navigation arrière / avant, restauration de session,
  `Ctrl+K` (sélecteur de schéma). La base enregistrée dans la connexion reste l'index décimal
  (`database: "3"`, comme `redis://h/3`) ; l'ouverture choisit le schéma `db3`.
- **R4 — Une connexion de navigation pour toutes les bases, `SELECT` en tête de chaque appel.**
  La connexion de navigation est une `MultiplexedConnection` ; chaque appel du navigateur est un
  pipeline qui commence par `SELECT n`. Redis exécute les commandes d'une connexion dans l'ordre et
  un pipeline part d'un bloc : aucun autre appel ne s'intercale, aucun état à suivre, pas de
  connexion par base, et le driver ne garde aucun secret pour ouvrir d'autres connexions (une
  perte est reconstruite par le `SessionManager`, qui relit le trousseau). Coût : une commande de
  plus par appel.
- **R5 — Clés et valeurs binaires.** Une clé voyage sous une **forme échappée réversible** : le
  texte UTF-8 tel quel, `\` écrit `\\`, chaque octet de contrôle ou non UTF-8 écrit `\xHH`. Le
  backend la retransforme en octets exacts ; l'interface l'affiche telle quelle (comme
  `redis-cli`). Une valeur de chaîne voyage en **base64** (octets exacts : l'interface choisit
  Text, JSON ou Hex). Dans les grilles : texte UTF-8 → cellule texte (troncature habituelle),
  objet ou tableau JSON → cellule JSON, sinon → cellule octets.
- **R6 — `SCAN` seulement, borné.** `SCAN cursor MATCH … COUNT 1000 [TYPE …]` en boucle jusqu'à
  1 000 clés, la fin du curseur ou **250 ms**, puis `TYPE` et `PTTL` en pipeline pour les clés du
  lot ; le curseur (chaîne : il peut dépasser 2^53) revient à l'interface, qui demande la suite.
  Les doublons de `SCAN` sont retirés côté interface ; au plus 100 000 clés tenues. Recherche
  « contient » insensible à la casse par des classes (`*[uU][sS][eE][rR]*`, lettres ASCII), les
  caractères spéciaux du glob échappés ; `TYPE` envoyé au serveur (Redis ≥ 6), filtré après coup
  sur un serveur plus ancien. Le navigateur n'envoie jamais `KEYS` (vérifié par un test sur
  `INFO commandstats`).
- **R7 — Séparateur par connexion.** `RedisSettings { separator }` dans la connexion (défaut `:`,
  vide = liste plate, pas de `\`, 8 caractères au plus), modifiable dans le formulaire. Une clé
  qui est aussi un préfixe (`a:b` et `a:b:c`) donne un dossier et une clé de même nom ; un segment
  vide s'affiche « (empty) ». Les dossiers sont construits côté interface à partir des clés
  chargées (leur compte = clés chargées, pas le total).
- **R8 — Lecteurs et bornes.** Chaîne : `STRLEN` puis `GETRANGE` du premier Mio ; « Load whole
  value » jusqu'à `MAX_EDIT_BYTES` (16 Mio), au-delà seulement l'aperçu. Hash et set : `HSCAN` /
  `SSCAN` (curseur, `MATCH` pour la recherche) ; liste : `LRANGE` par pages ; sorted set :
  `ZRANGE … WITHSCORES` par rang ; stream : `XRANGE` à partir de l'identifiant suivant le dernier
  lu. Taille de page = réglage existant (300) ; total = `HLEN` / `LLEN` / `SCARD` / `ZCARD` /
  `XLEN`.
- **R9 — Étape 1 : navigateur en lecture, plus la suppression d'une clé, plus la console.**
  1. Le besoin quotidien est de **regarder** (une clé de cache, un TTL, une session) et de
     **supprimer une clé** (invalider un cache) : ces deux gestes font l'étape 1.
  2. L'édition par type (champ de hash, élément de liste, score…) est une interface entière par
     type, avec ses confirmations : c'est l'étape 2, pas une case à cocher.
  3. La console couvre le reste dès l'étape 1 (`EXPIRE`, `SET`, `HSET`…), sous le safe mode : un
     expert n'est jamais bloqué, et la suppression pose la garde d'écriture que l'étape 2
     réutilisera.
- **R10 — Console.** Analyse des lignes **dans le backend** (une seule source de vérité pour la
  classification) ; une ligne mal formée (guillemet non fermé) → `Invalid` « line N: … » avant
  tout envoi. Exécution dans l'ordre, **arrêt à la première erreur** (comme les lots SQL ; un
  script qui suppose le succès de la ligne précédente ne continue pas). Session dédiée : les
  sessions dédiées du manager deviennent toutes familles (une `AnySession`), si bien que
  `sql_session_open` / `sql_session_close` / `sql_cancel` servent la console telle quelle. Délai de
  réponse : aucun (seule l'annulation arrête). Annuler = fermer la connexion de la console (R19).
  `SELECT n` réussi (hors `MULTI`) met à jour la base affichée. Le texte de la console est
  restauré avec la session comme celui d'un onglet SQL ; pas de requêtes enregistrées (segment
  Queries masqué) à cette étape.
  - **Amendement 2026-12-08 (Task 11, issue #306) — texte et sortie de la console.** Le texte
    de la console n'est **pas** enregistré avec la session (l'onglet revient vide) et la sortie
    nomme chaque commande par son numéro de ligne dans l'éditeur, sans reprendre son texte. Une
    ligne peut porter un mot de passe (`ACL SETUSER`, `CONFIG SET requirepass`, `MIGRATE … AUTH`),
    seul le backend sait laquelle (R12, `command::has_credentials`) et le fil ne donne par ligne
    ni ce drapeau ni la forme masquée (`command::redacted`) : l'interface, qui ne classe jamais
    une commande, ne garde donc aucun texte tapé hors de l'éditeur. À revoir quand
    `console_check` rendra les deux. Cet amendement remplace la phrase ci-dessus.
- **R11 — Classes de commandes, table statique, et règles du safe mode.**
  - Classes : `Read`, `Write`, `Admin` (dangereuse), `Refused`. Table statique par commande et
    sous-commande dans le driver (déterministe, testable sans serveur) ; **commande inconnue →
    `Write`** (échec fermé, comme `safety::classify`).
  - `Admin` : `FLUSHALL`, `FLUSHDB`, `SWAPDB`, `KEYS`, `CONFIG` (toutes sous-commandes : `CONFIG
    GET requirepass` montre un mot de passe), `SHUTDOWN`, `DEBUG`, `SAVE`, `BGSAVE`,
    `BGREWRITEAOF`, `REPLICAOF` / `SLAVEOF`, `FAILOVER`, `MIGRATE`, `MODULE LOAD|UNLOAD`, `ACL`
    sauf `WHOAMI` / `CAT`, `CLIENT KILL|PAUSE|UNPAUSE|NO-EVICT|NO-TOUCH`, `SCRIPT FLUSH|KILL`,
    `FUNCTION FLUSH|DELETE|RESTORE|KILL`, `MEMORY PURGE`, `LATENCY RESET`, `SLOWLOG RESET`,
    `CLUSTER` hors lectures.
  - `Refused` (jamais envoyées, message qui dit pourquoi) : `AUTH`, `HELLO` avec des arguments,
    `RESET`, `QUIT` (l'état d'authentification de la connexion appartient à TableMax) ;
    `SUBSCRIBE`, `PSUBSCRIBE`, `SSUBSCRIBE` et leurs `UNSUBSCRIBE`, `MONITOR`, `SYNC`, `PSYNC`,
    `REPLCONF`, `CLIENT REPLY` (elles changent le dialogue question / réponse ; Pub/Sub et
    `MONITOR` → étape 4).
  - `Read` : les commandes en lecture (`GET`, `HGETALL`, `LRANGE`, `SCAN`, `TYPE`, `TTL`, `INFO`,
    `DBSIZE`, `PING`, `MEMORY USAGE`, `OBJECT …`, `XRANGE`, `EVAL_RO`, `FCALL_RO`, `SORT_RO`…),
    `SELECT`, `HELLO` sans argument ; `SORT` et `GEORADIUS*` sans `STORE` / `STOREDIST`.
  - `Write` : le reste, dont `EVAL`, `EVALSHA`, `FCALL` (un script peut tout faire), `MULTI` /
    `EXEC`, `XREADGROUP`, les `…STORE`.
  - Règles (garde du backend, `safety::redis_verdict`) : 1) une `Refused` → refus du lot entier,
    rien n'est envoyé ; 2) une `Admin` sur une connexion `prod` (tag d'ouverture ou tag
    enregistré) dont le mode effectif n'est pas `Off` → refus du lot entier ; 3) sinon, sans
    `confirmed`, `ConfirmationRequired` avec les indices des `Admin` (toujours) et de ce que
    `needs_confirmation(mode, …)` demande (`Admin` compté comme `Write`). Pour lancer `FLUSHDB`
    sur une base `prod`, il faut donc passer explicitement le safe mode de la connexion à `Off`,
    puis confirmer.
  - **Amendement 2026-12-08 (revue de sécurité de la PR #475, issue #301) — scripts.** `EVAL`,
    `EVALSHA`, `FCALL` et `FUNCTION LOAD` (avec ou sans `REPLACE`) sont `Admin` ; `EVAL_RO`,
    `EVALSHA_RO`, `FCALL_RO` sont `Write` ; `SCRIPT KILL` et `FUNCTION KILL` sont `Write`. Raison :
    un script peut appeler toute commande sans le drapeau `noscript` (`FLUSHALL`, `FLUSHDB`,
    `SWAPDB`, `KEYS`, `MIGRATE`, `RESTORE`, `SLOWLOG RESET`, `MEMORY PURGE`, l'administration de
    `CLUSTER`) : classé `Write`, il contournait le refus des `Admin` sur `prod` derrière une simple
    confirmation d'écriture, et pour `EVALSHA` / `FCALL` la confirmation ne peut même pas montrer
    le code. Les variantes `_RO` n'écrivent pas mais lancent `KEYS` ou une boucle sans fin (`BUSY`
    pour tous les clients) : jamais des lectures. `SCRIPT KILL` / `FUNCTION KILL` n'arrêtent qu'un
    script qui n'a pas encore écrit et sont le remède à un script emballé : ils ne doivent pas
    être refusés sur `prod`. Cet amendement remplace les mentions contraires ci-dessus (`EVAL_RO`,
    `FCALL_RO` en `Read` ; `EVAL`, `EVALSHA`, `FCALL` en `Write` ; `SCRIPT KILL`, `FUNCTION KILL`
    en `Admin`).
- **R12 — Historique sans secret.** Les commandes de la console et les suppressions de clé
  (`UNLINK "…"`) vont dans `query_history` ; jamais `AUTH`, `HELLO … AUTH`, `ACL SETUSER`,
  `CONFIG SET` de `requirepass` / `masterauth` / `masteruser` / `tls-key-file-pass` /
  `tls-client-key-file-pass`, `MIGRATE … AUTH|AUTH2` (`command::has_credentials` sur les arguments
  analysés, en plus de `history::has_credentials`). Les lectures du navigateur n'y vont pas.
- **R13 — TLS : pas de `Prefer`.** Redis n'a pas de négociation TLS dans son protocole : « essayer
  TLS puis retomber en clair » serait une rétrogradation silencieuse. Modes `Disable`, `Require`,
  `VerifyCa`, `VerifyFull` (`ssl_modes_for(Redis)`), défaut selon l'hôte (§4). `rediss://` ↔ TLS
  (`VerifyFull` sans `sslmode`), `redis://` ↔ `Disable` ; le fragment `#insecure` de redis-rs est
  lu comme `Require`. Messages d'erreur qui orientent : client TLS vers un port en clair (« the
  server did not answer TLS: is TLS enabled on it? ») et l'inverse (« the server closed the
  connection: does it require TLS? »).
- **R14 — Authentification.** Mot de passe seul (`AUTH password`) ou utilisateur ACL et mot de
  passe (Redis 6+) ; utilisateur `default` = champ vide ; sans mot de passe, rien n'est envoyé.
  `WRONGPASS`, `NOAUTH`, « AUTH called without any password configured » → `ErrorKind::Auth`
  avec un message clair ; même défense que MongoDB contre un message qui contiendrait le mot de
  passe par hasard (`withhold_if_password`, partagé).
- **R15 — Topologies hors étape 1 refusées tôt.** Après la connexion, `HELLO` (sans argument,
  Redis ≥ 6) donne version, `mode` et `role` ; sinon `INFO server`. `mode` `cluster` ou
  `sentinel` → `ErrorKind::Connection` avec un message (« Redis Cluster is not supported yet… »).
  Une réplique est acceptée (lecture ; les écritures de la console reçoivent l'erreur `READONLY`
  du serveur).
- **R16 — Version et bases.** Version affichée « Redis 7.2.5 » ou « Valkey 8.0.1 » (champ
  `server` de `HELLO`, sinon `redis_version` / `valkey_version` d'`INFO`), « unknown » si tout
  est refusé. Nombre de bases : `CONFIG GET databases`, sinon la plus haute de `INFO keyspace`
  et 16, sinon 16. Compte par base : `INFO keyspace`, sinon `DBSIZE` par base (un pipeline).
- **R17 — Nom de client.** Chaque connexion s'annonce `CLIENT SETINFO LIB-NAME TableMax` (Redis
  ≥ 7.2, ignoré sinon), comme `application_name = TableMax` du plan process list : on reconnaît
  TableMax dans `CLIENT LIST`.
- **R18 — Délais.** Le défaut de 500 ms de redis-rs est remplacé : 60 s pour la navigation (ses
  appels sont bornés par construction), aucun pour la console. Ouverture : 10 s
  (`relay::CONNECT_TIMEOUT`) pour le flux, 10 s pour TLS et la poignée de main Redis.
- **R19 — Annulation.** Redis exécute une commande à la fois et ne sait pas en interrompre une
  (sauf un script, par `SCRIPT KILL`, hors étape 1). « Cancel » ferme donc la connexion : la
  tâche qui pilote la `MultiplexedConnection` est arrêtée, l'appel en cours renvoie `Cancelled`,
  la session se déclare perdue et la suivante est rouverte. Une commande bloquante s'arrête côté
  serveur à la déconnexion ; une autre finit son travail côté serveur. La navigation n'a pas de
  bouton Annuler : ses appels sont bornés (R6, R8) et un balayage s'arrête en ne demandant pas la
  suite.
- **R20 — Capacité `keyValue` et onglet de requête = console.** `Capabilities.key_value` (fil
  `keyValue`) : vrai pour Redis seulement ; tous les autres drapeaux de Redis à faux sauf
  `throughput` (TableMax ouvre lui-même les flux, donc les compte). Un helper
  `canOpenQueryTab(caps) = caps.sqlEditor || caps.keyValue` remplace `sqlEditor` partout où l'on
  ouvre un onglet de requête ; `TabContent` rend la console pour un onglet `query` d'un workspace
  `keyValue` (le champ `sql` de l'onglet porte les commandes). Pas de troisième sorte d'onglet :
  restauration, barre d'onglets, MRU et fermeture marchent tels quels. Toute nouvelle entrée
  réservée au SQL se conditionne par `sqlEditor`, jamais par `!documents`.
- **R21 — Le workspace connaît son driver.** `Workspace.kind` (le `DriverKind` de sa connexion,
  posé à l'ouverture et à la restauration) ; `capabilitiesOf` l'utilise avant la première
  connexion (`keyValueCapabilities` pour Redis), au lieu de supposer « documents » sans dialecte.
- **R22 — Drapeau expérimental `redis`** jusqu'à la dernière tâche, comme MongoDB : sans
  `TABLEMAX_EXPERIMENTAL=redis`, le formulaire ne propose pas Redis et le backend refuse
  d'enregistrer ou d'ouvrir une connexion Redis. `scripts/test-dbs.sh env` exporte
  `mongodb,redis` ; chaque epic retire son seul nom en sortant.
- **R23 — Tests.** Service `redis7` (`redis:7-alpine`) : mot de passe `tablemax` pour
  l'utilisateur `default`, utilisateur ACL `reader` / `tablemax` (lecture seule :
  `+@read +@connection -@dangerous`, toutes clés), port en clair et port TLS (certificats de
  `scripts/test-secrets.sh`, SAN `redis7` ajouté), joignable par le sshd de test sous `redis7`.
  Chaque test crée ses clés sous un préfixe unique (`tmx:<uuid>:`) et les supprime ; les gros
  volumes (200 000 clés) vont dans une base à part.

## 7. Questions ouvertes pour le propriétaire

Aucune ne bloque le plan ; chaque réponse deviendrait une petite issue de suivi.

1. **Étape 1 sans édition** (R9) : faut-il avancer « poser / retirer un TTL » ou l'édition d'une
   chaîne avant le reste de l'étape 2 ?
2. **Commandes dangereuses sur `prod`** (R11) : refusées tant que le safe mode est actif (il faut
   le passer à `Off`), ou seulement confirmées avec un avertissement renforcé ?
3. **`CONFIG GET`** classé dangereux (confirmé à chaque fois, refusé sur `prod`) : trop strict
   pour un usage courant (`CONFIG GET maxmemory`) ?
4. **Console : arrêt à la première erreur** (R10) ou continuer comme `redis-cli` ?
5. **TLS `VerifyFull` par défaut pour un hôte distant** : beaucoup de Redis auto-hébergés n'ont
   pas TLS ; garder ce défaut sûr (comme le SQL) ou proposer `Disable` ?
6. **Séparateur dans la connexion** (R7) ou sélecteur dans la barre latérale ?
7. **`CLIENT SETINFO LIB-NAME TableMax`** (R17) : d'accord pour que les serveurs voient ce nom ?
8. **Valkey 8 dans la matrice de CI** dès maintenant (une ligne de plus, quelques secondes) ?

## 8. Laissé au constructeur

- La forme exacte des modules Rust sous `driver/redis/` et des hooks React, dans le respect des
  interfaces du plan et de la règle « une commande = `commands.rs` + `lib.rs` + `ipc.ts` +
  `types.ts` + `types.shape.test.ts` ».
- La table exacte des commandes (au-delà des listes de R11 et des tests nommés), les libellés hors
  ceux nommés, les icônes de type (`lucide-react`), la tuile du driver (couleurs par les jetons,
  aucun logo).
- La représentation exacte des réponses de la console dans le DOM (une liste virtualisée si la
  sortie devient longue), le format des durées.
- Le détail des droits de lecture de la clé TLS dans le conteneur (`tests/docker/pg-ssl.sh` montre
  comment s'y prendre).
