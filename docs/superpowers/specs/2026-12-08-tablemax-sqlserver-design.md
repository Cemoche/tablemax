# TableMax — SQL Server : feuille de route et étape 1 « connecter, parcourir, requêter, éditer »

Date : 2026-12-08 · Statut : à valider · Epic : #5 · Spec parente : `2026-10-16-tablemax-design.md`
(§3 « prévu plus tard », §4 anti-objectifs, §6 choix techniques) · Modèle suivi :
`2026-10-19-tablemax-mongodb-design.md` (drapeau expérimental, pile de test, couche de capacités).
Référence fonctionnelle : TablePlus, pour tout ce que SQL Server partage avec les autres moteurs
(même formulaire, même grille, même éditeur, mêmes gestes). Pour ce qui n'existe que sur SQL
Server (lots `GO`, « faire confiance au certificat du serveur », instances nommées), les
conventions de SSMS et d'Azure Data Studio, que les utilisateurs de SQL Server connaissent : la
documentation publique de TablePlus n'a pas de page propre à SQL Server. Rien n'est repris : ni
code, ni nom, ni icône, ni texte d'interface.

## 1. Intention et pourquoi

- **Aujourd'hui** : TableMax parle PostgreSQL, MySQL, MariaDB et SQLite (MongoDB derrière un
  drapeau). SQL Server est dans la liste « prévu plus tard » de la spec v1 (§3) et TablePlus le
  gère : quelqu'un qui touche une base SQL Server (application .NET, ERP, Azure SQL) doit encore
  ouvrir un autre outil.
- **Succès de l'étape 1** : l'utilisateur crée une connexion SQL Server (directe, en TLS vérifié
  ou non, ou à travers SSH), change de base et de schéma, retrouve une table avec `Ctrl+P`, la
  parcourt, la trie et la filtre, modifie des lignes avec le panneau des modifications en attente
  et le safe mode, lance un script T-SQL avec des lots `GO`, des variables et plusieurs `SELECT`,
  annule une requête lente, et lit colonnes, index, clés étrangères et DDL — avec les mêmes gestes
  et les mêmes garanties que sur PostgreSQL.
- **Comment** : SQL Server est un driver **SQL** comme les autres. Il implémente `SessionBase` et
  `Session` (`src-tauri/src/driver/mod.rs`) et passe par le `SessionManager` tel qu'il est
  (secrets, trousseau, tunnel SSH, annulation, connexion perdue, tag d'environnement, safe mode).
  Pas de couche nouvelle : un dialecte de plus (`Dialect::SqlServer`) dans les générateurs
  partagés (`sql.rs`, `query.rs`, `dml.rs`, `safety.rs`) et dans leurs miroirs TypeScript.

## 2. Feuille de route

Chaque étape est utilisable seule et aura sa propre conception courte (sauf l'étape 1, décrite
ici), son plan et ses issues rattachées à l'epic #5.

| # | Étape | Contenu |
|---|---|---|
| 1 | **Connecter, parcourir, requêter, éditer** (ce document, §3) | Connexion par login SQL (TLS, SSH), bases et schémas, grille complète avec édition, éditeur T-SQL (lots `GO`, plusieurs jeux de résultats, annulation), structure en lecture seule avec DDL, safe mode T-SQL, pile de test et CI. |
| 2 | **Accès** | Authentification Windows (NTLM par la feature `sspi-rs` de tiberius-ng, puis Kerberos), Microsoft Entra ID (§7), instances nommées (`hôte\INSTANCE`, SQL Browser en UDP 1434), redirection de connexion Azure (`Routing`), chiffrement strict TDS 8.0 (`Encrypt=Strict`, SQL Server 2022), fichier CA à plusieurs certificats, `ApplicationIntent=ReadOnly`, collage d'une chaîne ADO.NET / JDBC, import des connexions `MicrosoftSQLServer` d'un export TablePlus. |
| 3 | **Éditeur T-SQL complet** | Onglet Messages (`PRINT`, `RAISERROR` d'information, « (n rows affected) » par instruction d'un lot), ligne d'une erreur reportée dans l'éditeur, plan d'exécution (`SHOWPLAN_XML` / `STATISTICS XML`) en arbre, `SET IDENTITY_INSERT` depuis la grille, synonymes, séquences et types de table dans la barre latérale, `money` exact au-delà de ±9·10¹¹. |
| 4 | **Fonctions des autres epics** | Liste des process (#15 : `sys.dm_exec_requests`, `KILL`), utilisateurs et rôles (#14), édition de structure (#16), import / export de fichiers (#12), sauvegarde / restauration (#13), diagrammes ER (#9). Chaque epic ajoute SQL Server à son tour ; d'ici là sa capacité reste `false` sur SQL Server. |
| — | **Exclu** | ODBC et FreeTDS (bibliothèques natives à installer) ; serveurs antérieurs à SQL Server 2012 (pas d'`OFFSET … FETCH`) ; Azure Synapse et les entrepôts Fabric (autre dialecte) ; toute donnée envoyée ailleurs que vers la base de l'utilisateur. |

## 3. Étape 1 : objectifs

### Connexion

- Driver « SQL Server » dans le formulaire, avec les réglages de toute connexion (nom, couleur,
  groupe, tag d'environnement, safe mode) : hôte, port (1433 par défaut), utilisateur, mot de
  passe (trousseau ou « demander à chaque connexion »), base (facultative : sans elle, la base par
  défaut du login), TLS, tunnel SSH.
- **Authentification SQL Server** (login et mot de passe) seulement. Un hôte écrit
  `serveur\INSTANCE` est refusé avec l'explication (donner le port de l'instance).
- **TLS** : `disable`, `prefer`, `require`, `verify-full` (pas de `verify-ca`), fichier CA d'un
  seul certificat ; pas de certificat client. Correspondance exacte au §4. Le mot de passe ne
  passe **jamais** en clair : même en `disable`, le login est chiffré. Défaut : `verify-full`
  vers un hôte distant en direct, `prefer` en local ou à travers SSH (règle existante
  `default_ssl_mode`). Une erreur de certificat dit quoi faire (donner le fichier CA, ou choisir
  `require` pour faire confiance au certificat du serveur).
- **SSH** : le tunnel existant. TLS vérifie le nom du serveur tel que le serveur SSH le joint
  (comme PostgreSQL) ; aucun port local ne relaie quoi que ce soit (#151).
- **URL** : `sqlserver://utilisateur@hôte:1433/base?sslmode=…` à l'export, jamais de mot de
  passe ; à l'import, `sqlserver://` et `mssql://`.
- **Versions** : SQL Server 2012 ou plus récent accepté (en dessous : refus expliqué), 2017 et
  plus récents visés, 2022 testé en CI ; Azure SQL Database et Azure SQL Managed Instance
  acceptés.

### Parcourir

- Sélecteur de **base** comme sur PostgreSQL : les bases en ligne auxquelles le login a accès ;
  changer de base rouvre la connexion de navigation sur cette base (ce qui marche aussi sur Azure
  SQL Database, où `USE` n'existe pas) ; un onglet SQL garde la base de sa session.
- Sélecteur de **schéma** : les schémas de la base, sans `sys`, `INFORMATION_SCHEMA` ni ceux des
  rôles fixes (`db_owner`…) ; `dbo` par défaut.
- Barre latérale (tables, vues, procédures, fonctions), palette `Ctrl+P` / `Ctrl+K`, complétion
  de l'éditeur (tables, vues, colonnes), restauration de session : comme les autres moteurs.

### Grille

- Pages côté serveur (`OFFSET … FETCH`), tri par colonne, filtres (tous les opérateurs sauf
  `ILIKE`, « toutes colonnes », SQL brut), aperçu du `WHERE`, compte (estimé au-delà du seuil des
  réglages), navigation par clé étrangère, détail de ligne, copie TSV / CSV / JSON / `INSERT`
  écrit en T-SQL.
- **Édition** comme ailleurs : cellule, insertion, duplication, suppression, `NULL`, `DEFAULT` ;
  tout dans une transaction au Commit, aperçu en T-SQL lisible. Lecture seule, avec la raison :
  vues, tables sans clé primaire ni index unique sur des colonnes `NOT NULL`. Jamais écrites :
  colonnes d'identité (`IDENTITY`), calculées, `rowversion`, colonnes de période d'une table
  temporelle. Binaires et types CLR (`geography`, `geometry`, `hierarchyid`) : aperçu
  hexadécimal, pas d'édition comme texte.

### Éditeur SQL

- Coloration et complétion T-SQL (dialecte `MSSQL` de `@codemirror/lang-sql`), formatage
  (`transactsql` de `sql-formatter`).
- **Lots `GO`** : « Tout exécuter » et « Exécuter la sélection » envoient chaque lot (le texte
  entre deux lignes `GO`) d'une pièce, comme SSMS : `DECLARE @x int = 1; SELECT @x;` marche ;
  `GO 3` envoie le lot trois fois. « Exécuter l'instruction » (curseur) envoie l'instruction
  T-SQL sous le curseur : jusqu'au `;`, un bloc `BEGIN … END` entier, ou une définition de module
  (`CREATE PROCEDURE` …) jusqu'à la fin de son lot.
- **Plusieurs jeux de résultats** pour un lot : un onglet de résultat par jeu.
- Nombre de lignes touchées pour une instruction DML seule ; durée ; plafond `MAX_RESULT_ROWS`
  par jeu.
- **Annulation** par le signal d'attention de TDS : la requête s'arrête côté serveur et l'onglet
  reste utilisable.
- `TOP` automatique (réglage « LIMIT auto ») : `SELECT TOP (n)` sur un `SELECT` seul qui n'a ni
  `TOP` ni `OFFSET`.
- Historique, requêtes sauvegardées, une connexion par onglet (transactions, tables `#temp`, `USE`
  et `SET` restent dans l'onglet) : comme les autres moteurs.

### Structure (lecture seule)

- Colonnes (type complet : `nvarchar(50)`, `nvarchar(max)`, `decimal(12,2)`, `datetime2(3)`,
  type alias ; nullabilité ; défaut ; identité ; calculée ; commentaire `MS_Description`), index
  (clé primaire, uniques, filtrés, colonnes incluses), clés étrangères et leurs actions.
- **DDL** : pour une table, un `CREATE TABLE` reconstruit à partir du catalogue (colonnes,
  identité, colonnes calculées, défauts, contraintes `PRIMARY KEY`, `UNIQUE`, `CHECK`, `FOREIGN
  KEY`, puis les autres index) ; pour une vue, sa définition stockée.

### Safe mode

- Les trois niveaux existants, avec une classification T-SQL stricte (§4) : une instruction n'est
  une lecture que si c'est un `SELECT` sans rien qui écrive, verrouille ou exécute du code. Le
  Commit de la grille passe par la même garde que les autres moteurs.

### Tests et démo

- SQL Server 2022 dans la pile de test : **à la demande** en local (`TABLEMAX_TEST_SQLSERVER=1`),
  **toujours** en CI. Sans la variable, les tests SQL Server se sautent en local (message) et
  échouent en CI.
- `pnpm demo:db` ajoute, à la demande, une base `shop` SQL Server et une connexion « Demo · SQL
  Server ».

## 4. Le T-SQL produit, les modes TLS et la classification

### Instructions de la grille (`sql.rs`, `query.rs`, `dml.rs`)

| Sujet | T-SQL |
|---|---|
| Identifiant | `[nom]`, `]` doublé ; `[schéma].[table]` |
| Paramètre | `@P1`, `@P2`… dans l'ordre du texte. Texte lié en `nvarchar`, octets en `varbinary`, convertis par le serveur (pas de `CAST`, comme MySQL et SQLite) |
| Page | `SELECT * FROM t [WHERE …] ORDER BY <tri>, <clé> OFFSET m ROWS FETCH NEXT n ROWS ONLY` ; sans tri ni clé, `ORDER BY (SELECT NULL)` (obligatoire avant `OFFSET`) |
| Compte filtré | `SELECT COUNT_BIG(*) FROM (SELECT TOP (cap) 1 AS x FROM t WHERE …) AS t` |
| Compte sans filtre | somme de `sys.partitions.rows` (index 0 ou 1) ; au-dessous du seuil, `COUNT_BIG(*)` exact ; vue : compte plafonné |
| Contient | `c LIKE N'%' + @P1 + N'%' ESCAPE '!'`, avec `!`, `%`, `_` **et `[`** échappés (`[` ouvre une classe de caractères en T-SQL) |
| Colonne lue comme texte | `CAST(c AS nvarchar(max))` ; types date et heure : `CONVERT(nvarchar(max), c, 121)` (la forme que montre la grille) |
| Insertion sans valeur | `INSERT INTO t DEFAULT VALUES` |
| Taille d'une valeur | `DATALENGTH(c)` |
| Littéraux de l'aperçu et de la copie | `N'…'` (`'` doublé, pas d'échappement par `\`), `0x…` ; booléens `1` / `0` |

### Écriture (`Session::apply`)

`SET NOCOUNT OFF; SET XACT_ABORT ON; SET LOCK_TIMEOUT <ms>; BEGIN TRANSACTION`, puis une requête
par changement, puis `COMMIT TRANSACTION`. Le nombre de lignes retenu pour un changement est le
**dernier** compte renvoyé pour sa requête (celui de l'instruction, qui suit ceux de ses
triggers). Erreur, annulation ou compte différent de 1 : `IF @@TRANCOUNT > 0 ROLLBACK
TRANSACTION`, et le résultat dit quel changement a échoué. `<ms>` = `dml::apply_lock_timeout_secs()
× 1000`.

### Dates

La connexion de navigation (grille, filtres, édition) passe `SET DATEFORMAT ymd` avant sa première
instruction de grille : `2024-01-02 10:00` se lit « 2 janvier » quelle que soit la langue du login
(`datetime` et `smalldatetime` dépendent sinon de `DATEFORMAT`). Les onglets SQL gardent les
réglages du serveur : un script écrit pour un login `dmy` marche comme dans SSMS.

### Modes TLS → tiberius-ng

| Mode | `EncryptionLevel` | Certificat | Ce qui se passe |
|---|---|---|---|
| `disable` | `Off` | `trust_cert()` | login chiffré, données en clair |
| `prefer` | `On` | `trust_cert()` | tout chiffré si le serveur sait le faire (toujours, depuis SQL Server 2005), certificat non vérifié |
| `require` | `Required` | `trust_cert()` | tout chiffré, certificat non vérifié (`Encrypt=True;TrustServerCertificate=True`) |
| `verify-full` | `Required` | racines du système, ou le seul fichier CA ; nom = hôte | tout chiffré et vérifié ; fournisseur `ring` et TLS 1.2 fixés par `Config::tls_crypto_provider` |

TDS 7.x négocie TLS 1.2 (TLS 1.3 n'existe qu'en mode strict TDS 8.0, étape 2).

### Safe mode : lecture T-SQL (`safety.rs`)

- **Lexique** : `--` et `/* … */` **imbriqués** ; `'…'` avec `''` ; `N'…'` est une chaîne ;
  `"…"` et `[…]` (avec `]]`) sont des noms ; `@`, `@@` et `#` peuvent commencer un mot. Une
  chaîne, un nom ou un commentaire non fermé : écriture.
- **Lecture** seulement si le premier mot (après les parenthèses ouvrantes) est `SELECT` ou
  `WITH`, qu'aucun mot d'écriture déjà connu n'apparaît (`INSERT`, `UPDATE`, `DELETE`, `MERGE`,
  `INTO`…) et qu'aucun **mot d'instruction T-SQL** n'apparaît nulle part : en T-SQL deux
  instructions se suivent sans `;` (`SELECT 1 DROP TABLE t` est un lot de deux instructions).
  Liste : `ALTER`, `BACKUP`, `BEGIN`, `BREAK`, `BULK`, `CHECKPOINT`, `CLOSE`, `COMMIT`,
  `CONTINUE`, `CREATE`, `DBCC`, `DEALLOCATE`, `DECLARE`, `DENY`, `DISABLE`, `DROP`, `ENABLE`,
  `EXEC`, `EXECUTE`, `GO`, `GOTO`, `GRANT`, `IF`, `KILL`, `OPEN`, `OPENDATASOURCE`, `OPENQUERY`,
  `OPENROWSET`, `PRINT`, `RAISERROR`, `READTEXT`, `RECONFIGURE`, `RESTORE`, `RETURN`, `REVERT`,
  `REVOKE`, `ROLLBACK`, `SAVE`, `SET`, `SETUSER`, `SHUTDOWN`, `THROW`, `TRUNCATE`, `UPDATETEXT`,
  `USE` (sauf `USE HINT` et `USE PLAN` dans `OPTION (…)`), `WAITFOR`, `WHILE`, `WRITETEXT`.
- **Verrous** : les indications `UPDLOCK`, `XLOCK`, `HOLDLOCK`, `TABLOCK`, `TABLOCKX`, `PAGLOCK`,
  `ROWLOCK`, `SERIALIZABLE`, `REPEATABLEREAD` font une écriture (comme `FOR UPDATE` ailleurs) ;
  `NOLOCK` reste une lecture.
- Un lot qui déclare une variable (`DECLARE`) est donc une écriture : sur une connexion `prod`, il
  demande une confirmation. C'est voulu (strict et sûr par défaut).

## 5. Non-objectifs et anti-objectifs de l'étape 1

### Non-objectifs (étapes suivantes, §2)

- Authentification Windows, Kerberos, Entra ID ; instances nommées ; redirection Azure ; TDS 8.0
  strict ; certificat client ; chaîne ADO.NET ; import TablePlus des connexions SQL Server.
- Onglet Messages, nombre de lignes par instruction d'un lot de plusieurs instructions, plan
  d'exécution, `IDENTITY_INSERT`, synonymes et séquences dans la barre latérale.
- Édition de structure, liste des process, utilisateurs, import / export, sauvegarde : les epics
  #16, #15, #14, #12, #13 ajouteront SQL Server ; leurs capacités restent `false` ici.

### Anti-objectifs (échec même si « ça marche »)

- Un mot de passe qui passe en clair sur le réseau (même en `disable`), ou qui apparaît dans
  `app.db`, une URL, un message d'erreur, un log ou l'historique.
- Une dépendance qui tire `aws-lc` ou OpenSSL (`grep -c aws-lc src-tauri/Cargo.lock` doit afficher
  `0`).
- Un port local qui relaie des connexions vers le serveur (#151).
- Une écriture sur une base `prod` sans confirmation alors que le safe mode est actif, parce
  qu'une instruction T-SQL a été prise pour une lecture.
- Une interface qui gèle : requête lente, page bloquée par le verrou d'une autre transaction,
  serveur qui ne répond plus. Tout reste annulable.
- Une écriture qui tronque ou arrondit en silence là où les autres moteurs échouent (texte trop
  long), ou qui touche une autre ligne que celle affichée.
- Une régression des autres moteurs : toutes leurs suites restent vertes, leur interface ne change
  pas (sauf les onglets de résultats multiples, qu'ils pourront aussi produire).
- Une pile de test qui impose 2 Go de RAM et une image amd64 à chaque développeur.

## 6. Décisions (prises sans le propriétaire, à contester si besoin)

1. **Crate : `tiberius-ng` 0.13.2**, importé sous le nom `tiberius`
   (`tiberius = { package = "tiberius-ng", version = "0.13.2", default-features = false, features
   = ["tds73", "rustls-no-provider"] }`). Vérifié le 2026-12-08 en résolvant les graphes de
   dépendances dans le conteneur de build :

   | Candidat | Constat | Verdict |
   |---|---|---|
   | `tiberius` 0.13.0 (organisation tiberius-rs, septembre 2026, de nouveau maintenu) | la feature `rustls` dépend de `tokio-rustls` avec ses features par défaut, donc d'`aws-lc-rs` (présent dans le graphe résolu), et retombe sur `aws_lc_rs::default_provider()` | refusé (règle `ring` seulement) |
   | `tiberius-ng` 0.13.2 (fork communautaire, novembre 2026) | feature `rustls-no-provider` : `tokio-rustls` sans features par défaut, fournisseur choisi par l'application ; graphe résolu sans `aws-lc` ni `openssl` (seulement `ring` 0.17 et `rustls` 0.23) ; prend n'importe quel flux `AsyncRead + AsyncWrite` ; annulation par attention (`Client::cancel_query`) ; `sql_variant` et types CLR décodés | **retenu** |
   | `mssql-tds` 0.5.0 (Microsoft, `mssql-rs`) | `native-tls`, et `openssl` sur Linux | refusé |
   | `mssql-client` 0.20.2 | son crate TLS dépend de `tokio-rustls` avec ses features par défaut (`aws-lc`) | refusé |
   | ODBC (`odbc-api` + pilote Microsoft) | bibliothèques natives à installer sur chaque poste | refusé |

   Risque assumé : un fork à un mainteneur (« stable, pas de nouvelle version prévue »). Comme le
   code importe `tiberius`, revenir au crate d'origine le jour où il offre une feature sans
   fournisseur se fait en une ligne de `Cargo.toml` (§7).
2. **Fournisseur TLS** : `ring`, déjà installé comme fournisseur du processus
   (`tls::install_crypto_provider`, appelé avant chaque connexion SQL Server). En `verify-full`,
   le driver le fixe aussi explicitement avec TLS 1.2 (`Config::tls_crypto_provider`, refusé par
   tiberius-ng avec `trust_cert()`) ; les autres modes prennent celui du processus, le seul que le
   graphe contienne.
3. **Flux** : le driver ne compose jamais de connexion lui-même. Il prend son flux de la route de
   la connexion (`ConnectParams::route()` puis `relay::Route::connect`, livrés par #151) : canal
   SSH à travers un tunnel, TCP compté sinon ; sans compteur (tests), une route directe avec un
   compteur neuf. Le flux tokio est adapté aux traits `futures-io` de tiberius par
   `tokio_util::compat`. Aucun écouteur local, même éphémère. L'attention (annulation) passe sur
   la même connexion : pas de connexion d'annulation à ouvrir à travers le tunnel.
4. **Modes TLS** : ceux du §4. `disable` chiffre quand même le login (`EncryptionLevel::Off`) :
   `NotSupported`, qui enverrait le mot de passe à peine masqué, n'est jamais utilisé. Pas de
   `verify-ca` : tiberius-ng ne sait pas vérifier la chaîne sans le nom. Fichier CA : un seul
   certificat, extension `.pem`, `.crt` ou `.der` (limites de tiberius-ng) ; l'extension est
   vérifiée à l'enregistrement, le nombre de certificats à la connexion, avec un message qui le
   dit. Sans fichier CA, les racines du système (pas de repli sur les racines Mozilla, écart
   assumé avec les drivers PostgreSQL et MySQL, noté dans le README).
5. **Authentification** : login SQL seulement à l'étape 1 ; c'est le cas commun hors domaine
   Windows, et le seul qui ne demande ni bibliothèque système ni service tiers. Le mot de passe va
   à tiberius-ng (`AuthMethod::sql_server`), qui le garde dans un `SecretString` effacé à la
   libération ; il ne sort jamais du backend.
6. **Un dialecte partagé** plutôt qu'un module à part : `Dialect::SqlServer` (fil : `"sqlServer"`)
   entre dans les générateurs existants de la grille, de l'aperçu et du safe mode, pour que les
   règles communes (paramètres liés, identifiants entre délimiteurs, refus des tables sans clé,
   `STALE_ROW`…) s'appliquent sans copie. Tout `match` exhaustif sur `Dialect` ajouté par un autre
   plan (import / export, édition de structure) reçoit un bras qui refuse (`Invalid`, « … is not
   available for SQL Server yet »).
7. **Paramètres sans `CAST`** : le texte lié est converti par le serveur, comme pour MySQL et
   SQLite. Une valeur invalide échoue côté serveur avec son message ; aucune troncature
   silencieuse grâce aux options de session (décision 20).
8. **Lots `GO` dans l'éditeur** : l'unité envoyée est le lot (le texte entre deux lignes `GO`),
   comme dans SSMS, sinon `DECLARE` suivi d'un `SELECT` ne marcherait pas. L'instruction sous le
   curseur reste disponible (découpage T-SQL par `;`, blocs `BEGIN … END`, définitions de module).
   Une ligne `GO` (insensible à la casse, seule sur sa ligne, avec un compte et un commentaire
   `--` facultatifs) ne compte pas dans une chaîne, un nom entre crochets ou un commentaire de
   bloc (SSMS, lui, coupe aussi dans un commentaire, ce qui casse le script). `GO n` répète le lot
   `n` fois, `n` ≤ 1000 ; au-delà, rien ne part et l'éditeur dit pourquoi.
9. **Plusieurs jeux de résultats** : `StatementOutcome` gagne `more_results: Vec<ResultSet>` (fil
   `moreResults`, absent quand il est vide) ; `result` reste le premier jeu. Le frontend montre un
   onglet par jeu. Le changement est générique : un autre moteur pourra s'en servir.

   > Amendement 2026-12-09 (#329) : livré avant le driver par #519 (issue #36, `CALL` MySQL /
   > MariaDB), sous d'autres noms : `more: Vec<ResultSet>` (fil `more`) et `sets_dropped: u64`
   > (fil `setsDropped`, les jeux lus au-delà de `MAX_RESULT_SETS` = 100 et non gardés), absents
   > du fil quand ils sont vides ou nuls. `MAX_RESULT_ROWS` (10 000) vaut pour l'instruction — ici
   > le lot — entière, tous ses jeux ensemble, pas pour chaque jeu. Les onglets s'appellent
   > « Result N », numérotés sur toute l'exécution ; le rang du jeu dans son instruction est dans
   > l'en-tête (« Set k of n », avec « (N more not kept) » quand des jeux ont été écartés).

10. **Lignes touchées** : le flux de requête de tiberius-ng n'expose pas les comptes, et
    `Client::execute` n'expose pas les lignes. Le driver envoie donc par `execute` un lot qui est
    une **seule instruction DML** sans clause `OUTPUT` (premier mot `INSERT`, `UPDATE`, `DELETE`
    ou `MERGE`, ou `WITH …` suivi de l'un d'eux) et en rend le dernier compte ; tout autre lot part
    par `simple_query` avec ses jeux de résultats, sans compte. Le compte par instruction d'un lot
    attend l'étape 3 (exposer les jetons `DONE` du flux, contribution à tiberius-ng).
11. **Annulation par attention** : chaque appel au serveur porte un identifiant ; `cancel()` ne
    vise que l'appel en cours (sans appel en cours, ou une fois l'attention partie, il ne fait
    rien : les renvois de `request_cancel` sont sans effet). Pendant la lecture du flux,
    l'annulation abandonne le flux, envoie l'attention (`Client::cancel_query`) et attend son
    accusé au plus 5 s ; au-delà, ou si la connexion est empoisonnée (écriture interrompue), la
    session est perdue (`is_lost`) et l'appel rend `Cancelled`. L'envoi de la requête elle-même
    n'est jamais interrompu (il est court) : une annulation arrivée pendant l'envoi agit dès le
    début de la lecture. Au pire une annulation rend la main en 10,1 s environ : 5 s pour finir
    l'envoi (au-delà, pas d'attention, session perdue), 0,1 s de grâce, 5 s pour l'accusé.
    tiberius-ng est vendorisé (#330) pour lire l'accusé au-delà de la fin de la réponse
    interrompue (SQL Server l'envoie dans un message à lui après un `WAITFOR`), en décodant
    tout ce qui précède (un ENVCHANGE de rollback doit atteindre le descripteur de
    transaction).
12. **Écriture** : le script du §4. `NOCOUNT OFF` protège des serveurs dont l'option `user options`
    coupe les comptes ; `XACT_ABORT ON` annule toute la transaction à la première erreur et à une
    attention ; `LOCK_TIMEOUT` borne l'attente d'un verrou comme `lock_timeout` (PostgreSQL) et
    `innodb_lock_wait_timeout` (MySQL). Une valeur tapée dans une colonne d'identité est refusée
    avant l'envoi (`Invalid`, « … is an identity column: SQL Server generates its value ») :
    pas d'`IDENTITY_INSERT` à l'étape 1.
13. **Dates** : `SET DATEFORMAT ymd` sur la seule connexion de navigation (§4). La grille montre
    les dates et heures sous la forme de SQL Server (`2024-01-31 10:00:00.123`, l'échelle de la
    colonne pour `datetime2` et `time`, ` +01:00` pour `datetimeoffset`), relue telle quelle.
14. **Valeurs** (vers `CellValue`) :
    - `bit` → `Bool` ; `tinyint`, `smallint`, `int`, `bigint` → `Int` (ou `BigInt` au-delà de
      2^53) ; `decimal`, `numeric` → `Decimal` exact ; `real`, `float` → `Float` ;
    - `money`, `smallmoney` → `Decimal` à 4 décimales (tiberius-ng les décode en `f64` : exact
      en dessous de ±2^39 ≈ ±5,4976·10¹¹, au-delà le dernier chiffre peut différer, par exemple
      `549755813888.0003` lu `549755813888.0002` ; étape 3) ;
    - `char`, `varchar`, `nchar`, `nvarchar`, `text`, `ntext`, `xml` → `Text` / `LongText` (même
      troncature que les autres moteurs) ; `uniqueidentifier` → texte en majuscules, comme SQL
      Server l'affiche ;
    - `date`, `time`, `datetime`, `datetime2`, `smalldatetime`, `datetimeoffset` → `Temporal`
      (décision 13) ;
    - `binary`, `varbinary`, `image`, `rowversion` et types CLR → `Bytes` ;
    - `sql_variant` → selon le type de la valeur.
15. **Colonnes** : `auto_increment` = identité ; `generated` = calculée, `rowversion`, colonne de
    période ; `binary` = types binaires et CLR ; `default` = la définition sans les parenthèses
    qu'ajoute SQL Server (`((0))` → `0`, `(getdate())` → `getdate()`) ; `comment` =
    `MS_Description`. Clé de ligne : la clé primaire, sinon le premier index unique (par nom)
    actif, non filtré, dont les colonnes de clé sont toutes `NOT NULL`.
16. **Changer de base = reconnexion** (`database_switch: true`, comme PostgreSQL), pas `USE` :
    marche sur Azure SQL Database, et le cache de métadonnées du workspace se vide comme sur
    PostgreSQL. Les messages « only PostgreSQL connections switch database » deviennent neutres.
17. **Versions** : `SERVERPROPERTY('ProductVersion')` lu à la connexion ; majeure < 11 → refus
    (« SQL Server 2012 or newer is required »). `server_version()` rend cette version, précédée
    de `Azure SQL ` quand `SERVERPROPERTY('EngineEdition') = 5`.
18. **Drapeau expérimental** comme MongoDB : tant que l'étape 1 n'est pas finie, SQL Server
    n'existe que si `TABLEMAX_EXPERIMENTAL` contient `sqlserver` (formulaire, enregistrement,
    ouverture). La dernière tâche le retire. Chaque tâche mergée respecte malgré tout les
    anti-objectifs.
19. **Pile de test à la demande** : service `mssql` (`mcr.microsoft.com/mssql/server:2022-latest`,
    édition Developer, environ 1,5 Go d'image et 2 Go de RAM, amd64 seulement — émulé sur un Mac
    Apple Silicon) dans un profil compose `sqlserver`, démarré par `scripts/test-dbs.sh up`
    seulement avec `TABLEMAX_TEST_SQLSERVER=1`. La CI le met toujours (le job `backend` dispose
    de 16 Go). Les tests SQL Server sont dans leurs propres fichiers (`tests/sqlserver_*.rs`) :
    sans `TABLEMAX_TEST_MSSQL_URLS`, ils se sautent avec un message, sauf si `CI` est défini
    (échec). Mot de passe `sa` de test : `Tablemax-test-1` (faux, documenté avec les autres ; SQL
    Server impose une complexité que `tablemax` n'a pas).
20. **Options de session** : tiberius-ng ouvre la session avec le drapeau ODBC du login, donc
    `ANSI_DEFAULTS` (`ANSI_WARNINGS`, `ANSI_NULLS`, `QUOTED_IDENTIFIER`…) à `ON` : un texte trop
    long échoue au lieu d'être coupé, et les écritures sur les tables à vues indexées ou index
    filtrés marchent. Un test le vérifie (`SESSIONPROPERTY`).
21. **Erreurs** : erreur serveur → `Query`, message du serveur suivi de « (error N, line L) » ;
    login refusé (18456) → `Auth` ; base introuvable à l'ouverture (4060) → `NotFound` ; réseau et
    TLS → `Connection` ; attention → `Cancelled` ; connexion tombée → `ConnectionLost`.
    `suggests_schema_change` reconnaît « Invalid column name » et « Invalid object name ».

## 7. Questions ouvertes pour le propriétaire

Le plan n'en dépend pas : il suit les décisions ci-dessus, qu'une réponse pourra changer plus tard.

1. **`tiberius-ng` ou `tiberius` corrigé ?** Le fork est sans `aws-lc` aujourd'hui ; le crate
   d'origine, de nouveau actif, ne l'est pas. Proposer en amont une feature `rustls` sans
   fournisseur (même changement de deux lignes que le fork) et y revenir ensuite ?
2. **Lots `GO`** : garder le modèle SSMS (le lot part entier, plusieurs jeux de résultats) ou
   découper aussi par `;` comme pour les autres moteurs (plus homogène, mais `DECLARE` casse) ?
3. **TLS par défaut** : `verify-full` vers un hôte distant, comme les autres moteurs et comme les
   pilotes Microsoft récents. Beaucoup de serveurs internes ont un certificat auto-signé :
   l'utilisateur passera à `require`. Préférer `require` par défaut pour SQL Server ?
4. **Entra ID** (étape 2) : l'obtention d'un jeton passe par le service d'identité de Microsoft,
   pas par la base. Est-ce une exception acceptable à « aucune donnée ne quitte la machine sauf
   vers la base de l'utilisateur » ?
5. **Pile de test** : SQL Server à la demande en local et toujours en CI ; ou toujours partout
   (plus simple, 2 Go de plus par pile locale) ?

## 8. Laissé au constructeur

- Le découpage interne de `src-tauri/src/driver/sqlserver/` (au minimum un fichier par tâche du
  plan, pour que les tâches parallèles ne se touchent pas).
- La configuration TLS du conteneur de test (`mssql.conf` monté ou écrit par un script d'entrée).
- Le libellé exact des onglets de résultats multiples et des messages d'erreur (dans
  `src/lib/strings.ts`).
- Les requêtes de catalogue exactes, tant qu'elles marchent sur SQL Server 2012 et plus et sur
  Azure SQL Database (pas de `STRING_AGG`, `TRIM`, `DROP … IF EXISTS` dans le code du driver).
- Une borne de mémoire pour les très grandes valeurs `(max)` d'une page (`SET TEXTSIZE`) si les
  mesures montrent que c'est utile ; les autres moteurs lisent aussi la valeur entière.
