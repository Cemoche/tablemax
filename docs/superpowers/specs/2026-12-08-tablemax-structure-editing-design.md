# TableMax — Édition de structure (ALTER via l'interface) : feuille de route et étape 1

Date : 2026-12-08 · Statut : à valider · Epic : #16 · Spec parente : `2026-10-16-tablemax-design.md`
(§3 « prévu plus tard », §4 anti-objectifs) · Interface : `2026-10-19-tablemax-ui-redesign-design.md`
(barre du bas [Data | Structure | Index], amendement #103).
Référence fonctionnelle : TablePlus, d'après sa documentation publique (pages « Column », « Index »,
« Table Basics », « Commit changes », « Code Review & Safemode »). Rien n'en est repris : ni code,
ni nom, ni icône, ni texte d'interface.

## 1. Intention et pourquoi

- **Aujourd'hui** : les vues Structure (`Alt+2`) et Index (`Alt+3`) d'un onglet de table sont en
  lecture seule (`src/features/structure/`). Ajouter une colonne, élargir un `varchar`, corriger un
  défaut ou poser un index oblige à écrire l'`ALTER TABLE` à la main dans un onglet SQL, avec la
  syntaxe de chaque moteur. C'est le geste quotidien (bases Magento, bases de dev) qui renvoie
  encore vers TablePlus.
- **Référence** (règle du propriétaire : « faire comme TablePlus ») : on édite la structure comme
  les données. Double-clic sur un attribut, `+ Column` (`Ctrl+I`), `Delete` pour supprimer ; rien
  ne part avant `Ctrl+S` ; le SQL généré se relit avant ; Discard jette tout. Le nom de la table
  se change dans un champ en haut de la vue Structure ; vider ou supprimer une table passe par une
  boîte d'options (`Cascade`, `Restart identity`).
- **Succès de l'étape 1** : sur PostgreSQL, MySQL, MariaDB et SQLite, l'utilisateur ajoute,
  renomme, retype une colonne, la rend nullable ou non, change son défaut et son commentaire, la
  supprime ; ajoute ou supprime un index ; renomme, vide ou supprime une table — sans écrire de
  SQL, en voyant **exactement** le SQL qui va partir, avec la confirmation du safe mode sur une
  base prod, sans jamais perdre une donnée en silence, et en pouvant annuler une opération longue.

## 2. Feuille de route

Chaque étape est utilisable seule et a son propre plan ; les issues sont rattachées à l'epic #16.

| # | Étape | Contenu |
|---|---|---|
| 1 | **Colonnes, index, table** (ce document, §3) | Colonnes : ajouter, renommer, type, nullabilité, défaut, commentaire, supprimer. Index : ajouter (colonnes, unique), supprimer. Table : renommer (vue Structure), vider et supprimer (barre latérale). Modifications en attente, aperçu SQL, Commit / Discard, safe mode, annulation. PostgreSQL, MySQL, MariaDB, SQLite (reconstruction de table quand `ALTER TABLE` ne suffit pas). |
| 2 | **Clés et création** | Clés étrangères (ajouter, supprimer, modifier = supprimer + ajouter ; table et colonnes référencées choisies dans le catalogue ; `ON UPDATE` / `ON DELETE`) ; clé primaire (poser, changer, retirer) ; **créer une table** (onglet « nouvelle table » : nom, colonnes, clé primaire, index, clés étrangères, commité par `Ctrl+S`) ; ordre des colonnes (MySQL / MariaDB `AFTER` / `FIRST`, SQLite par reconstruction, refusé sur PostgreSQL) ; contraintes `CHECK` (lire, ajouter, supprimer) ; renommer une colonne en même temps qu'une reconstruction SQLite. |
| 3 | **Index avancés et confort** | Méthode d'index (btree, hash, gin, gist, brin), condition d'index partiel, parties en expression, longueurs de préfixe MySQL, commentaire d'index ; `CREATE INDEX CONCURRENTLY` (PostgreSQL, hors transaction) ; expression `USING` optionnelle pour un changement de type PostgreSQL ; indications `ALGORITHM` / `LOCK` MySQL ; formulaire latéral d'une colonne (comme le détail de ligne, `Space`) ; recherche dans la vue Structure ; largeurs de colonnes de la grille qui suivent un renommage ; option « ignorer les clés étrangères » pour vider / supprimer sur MySQL ; actions sur plusieurs tables sélectionnées. |
| 4 | **Autres objets** | Dupliquer une table (avec ou sans données) ; vues (`CREATE OR REPLACE VIEW`, supprimer) ; triggers ; types PostgreSQL (enum, domaines), séquences ; commentaire de table ; options de table MySQL (moteur, charset, collation, `AUTO_INCREMENT`, format de ligne). |
| — | **Exclu** | Toute exécution de DDL sans aperçu ni commit ; la génération de migrations ou la comparaison de schémas entre bases (autre sujet) ; MongoDB (son édition de structure — index, validation — relève de l'étape 2 de l'epic #7). |

## 3. Étape 1 : objectifs

### Vue Structure (`Alt+2`)
- Sur une **table** d'une connexion qui le permet (capacité `structureEditing` : PostgreSQL,
  MySQL, MariaDB, SQLite ; jamais MongoDB), la liste des colonnes devient éditable. Une **vue**
  reste en lecture seule, avec une ligne qui le dit.
- Une ligne par colonne : **Name**, **Type**, **Nullable**, **Default**, **Extra** (badges clé
  primaire, auto-incrément, généré : lecture seule), **Comment** (absent sur SQLite, qui n'a pas
  de commentaires). Les badges PK / FK du nom restent.
- **Éditer un attribut** : double-clic, `Enter` ou `F2` sur la cellule ouvre un champ sur place ;
  `Enter` valide, `Escape` annule. `Nullable` est une case à cocher (`Space`). `Alt+Enter`
  (l'action `grid.setValue` de la grille) ouvre le menu de la cellule : la liste des types du
  moteur pour **Type** ; « No default », « NULL », « Empty string », `CURRENT_TIMESTAMP` pour
  **Default**. Le type se tape librement (liste de suggestions par moteur). Le défaut s'écrit
  comme il s'affiche : une **expression SQL** (`'abc'`, `0`, `now()`).
- **Ajouter** : `+ Column` dans la barre du bas, ou `Ctrl+I` (l'action `grid.addRow`, comme
  `+ Row` dans les données) : une ligne nouvelle (`column_<n>`, type par défaut du moteur,
  nullable, sans défaut) dont le nom s'ouvre en édition.
- **Supprimer** : `Delete` ou `Ctrl+Backspace` (`grid.deleteRows`) sur la ligne, ou le menu
  contextuel ; la même touche la rétablit. Une colonne de la clé primaire ne se supprime pas à
  l'étape 1 (raison au survol). Une colonne générée ne change ni de type ni de défaut.
- Clavier : flèches entre les cellules (une seule tabulation pour entrer dans la liste), menu
  contextuel (New column, Delete column / Restore column, Copy name).
- **Nom de la table** : un champ « Table name » en tête de la vue ; `Enter` ou la sortie du champ
  enregistre le renommage en attente, `Escape` remet le nom d'origine.
- Ce qui est en attente se voit : cellule changée sur fond « modifié », ligne ajoutée sur fond
  « inséré », ligne supprimée sur fond « supprimé » et barrée (mêmes jetons que la grille).
- Les sections Foreign keys et DDL restent en lecture seule (le DDL se recharge après un commit).

### Vue Index (`Alt+3`)
- `+ Index` (barre du bas) ou `Ctrl+I` ajoute une ligne : **Name**, **Columns** (noms séparés par
  des virgules, dans l'ordre de l'index, vérifiés contre les colonnes de la table telles qu'elles
  seront après les changements en attente), **Unique** (case à cocher). Le nom se propose seul
  (`<table>_<colonnes>_idx`, `_key` si unique) tant que l'utilisateur ne l'a pas tapé.
- `Delete` / menu contextuel supprime ou rétablit un index existant. L'index primaire ne se
  supprime pas à l'étape 1 ; sur SQLite, un index créé par une contrainte `UNIQUE` de la table
  (`sqlite_autoindex_…`) non plus (raison au survol).
- Les colonnes Type et Condition existantes restent affichées (lecture seule).

### Table : renommer, vider, supprimer
- **Renommer** : champ « Table name » de la vue Structure (en attente, comme le reste).
- **Vider** et **Supprimer** : entrées « Truncate… » et « Drop… » du menu d'une table dans la
  barre latérale. Une boîte s'ouvre avec les options du moteur (PostgreSQL : `Cascade`,
  `Restart identity` ; SQLite : « Reset AUTOINCREMENT » ; MySQL / MariaDB : aucune), le **SQL
  exact** qui partira, le nom de la connexion et la couleur de son tag. `Run` (bouton de danger)
  exécute ; pendant l'exécution, `Cancel` l'interrompt. Refusé, avec la raison, tant qu'un onglet
  de cette table a des modifications en attente.
- Après une suppression, les onglets de la table se ferment ; après un vidage, ils se rechargent.
  La barre latérale et le catalogue de complétion se rafraîchissent dans les deux cas.

### Modifications en attente, aperçu, commit
- Les changements de structure d'un onglet suivent **le même modèle que les lignes** : le
  compteur du bouton Commit de la barre d'outils, `Ctrl+S` (Commit), `Ctrl+Shift+Backspace`
  (Discard, avec sa question), `Ctrl+Shift+P` (Preview), la fermeture d'onglet ou de workspace
  qui demande de jeter, l'onglet d'aperçu épinglé dès le premier changement, le verrou pendant
  le commit, l'annulation, l'état « issue inconnue » après une connexion perdue.
- Un onglet porte **soit** des changements de lignes, **soit** des changements de structure : le
  second geste est refusé avec « Commit or discard the … changes first ». Naviguer dans les
  données (page, tri, filtres) reste possible avec des changements de structure en attente.
- **Panneau des changements de structure** en bas de l'onglet (quelle que soit la vue) : une ligne
  par changement (badge Add column / Change column / Drop column / Add index / Drop index /
  Rename table, colonne ou index visé, attributs changés, bouton Undo), puis le **SQL complet**
  du commit (bouton Copy) et les notes du moteur (§4 : reconstruction SQLite, mode SQL non strict
  MySQL, index touchés par une suppression de colonne…). Un changement refusé par le backend est
  marqué sur sa ligne avec la raison. L'aperçu se recalcule 200 ms après le dernier changement,
  comme celui des lignes.
- Le SQL est **toujours produit par le backend**, à partir des changements structurés envoyés par
  l'interface ; l'aperçu et le commit utilisent la même fonction : le SQL relu est le SQL exécuté.
- **Commit** : PostgreSQL et SQLite appliquent tout dans **une transaction** (tout ou rien) ;
  MySQL et MariaDB en **une seule instruction `ALTER TABLE`** (§4). En cas d'échec, rien n'est
  appliqué, les changements restent en attente et l'erreur du serveur s'affiche.

### Après un commit
- La structure de la table est relue (vues Structure, Index, DDL, métadonnées de la grille), la
  page de données se recharge, le catalogue de complétion se reconstruit.
- Un **renommage** de table met à jour les onglets qui la montrent (titre, restauration de
  session) et la barre latérale. Le tri et les filtres de la grille qui nommaient une colonne
  renommée la suivent ; ceux d'une colonne supprimée disparaissent.

### Safe mode
- Tout changement de structure est une **écriture** : sur une connexion dont le mode effectif
  demande de confirmer les écritures (défaut d'une connexion `prod`), le commit est refusé tant
  qu'il n'est pas confirmé, avant toute lecture ; la boîte de confirmation existante
  (`ConfirmRunDialog`) montre toutes les instructions du commit.
- Vider et supprimer une table sont **toujours** confirmés dans leur boîte, quel que soit le
  safe mode (la boîte montre le SQL, la connexion et son tag).

## 4. Le SQL produit, moteur par moteur

### Règles communes
- Identifiants toujours cités par `sql::quote_ident`, textes (commentaires) par une fonction de
  littéral du moteur ; seuls le **type** et le **défaut** sont des fragments tapés par
  l'utilisateur, acceptés seulement s'ils forment **une seule expression** (lus par le lexer du
  safe mode sous toutes ses lectures : guillemets et parenthèses fermés, aucun `;`, aucun
  commentaire). Un fragment ne peut donc pas glisser une seconde instruction.
- La structure est **relue en base** (jamais le cache) à chaque aperçu et à chaque commit ; chaque
  changement est vérifié contre elle. Un changement qui ne s'applique plus (colonne supprimée
  ailleurs entre-temps) est refusé : `Invalid`, « change <i>: … ».
- Refusés à l'étape 1, avec un message clair : une vue ; un nom vide, trop long (PostgreSQL :
  63 octets, MySQL : 64 caractères — refusés plutôt que tronqués en silence par le serveur) ou
  déjà pris ; reprendre dans le même commit le nom d'une colonne supprimée ou renommée ; supprimer
  une colonne de la clé primaire ou l'index primaire ; changer le type ou le défaut d'une colonne
  générée ; un commentaire sur SQLite ; un index sans colonne ou sur une colonne inconnue.
- Attente de verrou bornée à **5 s** (`ddl::DDL_LOCK_TIMEOUT_SECS`) : au-delà, l'erreur du serveur
  (« lock timeout ») s'affiche et rien n'est appliqué. Un `ALTER` en file derrière une longue
  transaction bloque tous les autres clients de la table ; échouer vite protège la prod.
- Un commit de structure prend le même **créneau d'écriture** par workspace que les commits de la
  grille (un seul à la fois) et s'annule par la même commande (`changes_cancel`).
- Après la tentative (réussie ou non), le backend oublie les métadonnées en cache de la table (et
  de son nouveau nom) et les catalogues du workspace.

### PostgreSQL
Une transaction (`BEGIN; SET LOCAL lock_timeout = '5s'` … `COMMIT`), instructions dans cet ordre :
1. index supprimés : `DROP INDEX "s"."i"`, ou `ALTER TABLE … DROP CONSTRAINT "c"` (jamais
   `CASCADE`) quand l'index appartient à une contrainte unique ou d'exclusion `c` de la table —
   `DROP INDEX` y est refusé par le serveur ; la vue Index et la note `ConstraintDropped` disent
   que la contrainte part avec l'index. Refusés (`Invalid`, la vue Index l'explique) : l'index
   d'une clé primaire (étape 2 des contraintes), un index dont une clé étrangère a besoin, la
   copie sur une partition d'un index de la table partitionnée (`IndexInfo.owner`, issue #639) ;
2. colonnes supprimées : un `ALTER TABLE … DROP COLUMN …, DROP COLUMN …`, **sans `CASCADE`** (une
   vue qui dépend de la colonne fait échouer le commit avec le message du serveur) ;
3. renommages : un `ALTER TABLE … RENAME COLUMN a TO b` par colonne (PostgreSQL ne combine pas
   `RENAME` avec d'autres actions) ;
4. un `ALTER TABLE` avec, sous les nouveaux noms : `ALTER COLUMN … TYPE …` **sans `USING`** (le
   cast d'affectation du serveur refuse une valeur trop longue au lieu de la tronquer, ce que
   ferait un cast explicite vers `varchar(n)` ; quand aucun cast d'affectation n'existe, l'erreur
   du serveur et son indice s'affichent) ; une colonne qui a un défaut et change de type reçoit
   `DROP DEFAULT` avant et `SET DEFAULT` (ancien ou nouveau) après, comme dans l'exemple de la
   documentation de PostgreSQL ; `SET` / `DROP NOT NULL`, `SET` / `DROP DEFAULT` ; `ADD COLUMN` ;
5. `COMMENT ON COLUMN … IS '…'` (ou `IS NULL` pour effacer) ;
6. `CREATE [UNIQUE] INDEX "i" ON "s"."t" (…)` ;
7. `ALTER TABLE "s"."t" RENAME TO "t2"` en dernier.
Les index se construisent dans la transaction (les écritures sur la table attendent pendant ce
temps) ; `CONCURRENTLY` viendra à l'étape 3.

### MySQL et MariaDB : le DDL n'est pas transactionnel
- Chaque instruction DDL valide implicitement la transaction : impossible d'enchaîner plusieurs
  `ALTER` en « tout ou rien ». D'où la règle : **un commit = une seule instruction `ALTER TABLE`**
  qui porte toutes les clauses, dans cet ordre : `DROP INDEX`, `DROP COLUMN`, `CHANGE COLUMN` /
  `MODIFY COLUMN` / `RENAME COLUMN`, `ADD COLUMN`, `ADD [UNIQUE] INDEX`, `RENAME TO `db`.`t2``
  (qualifié par la même base : non qualifié, `RENAME TO` déplacerait la table vers la base
  courante). Une seule instruction échoue ou réussit en entier : DDL atomique d'InnoDB depuis
  MySQL 8.0 et MariaDB 10.6 ; avant, un `ALTER` qui échoue laisse aussi la table intacte (la copie
  est abandonnée). `KILL QUERY` (Cancel) l'interrompt de la même façon.
- Index dont une clé étrangère a besoin (issue #668) : InnoDB exige, des deux côtés de la clé,
  un index dont les premières colonnes sont celles de la clé, dans l'ordre, sans longueur de
  préfixe, et refuse `DROP INDEX` du dernier qui peut servir (erreur 1553). `table_info` lit en
  une requête bornée (300 ms, au-delà rien n'est marqué ; toute erreur autre qu'une connexion
  perdue ou une annulation : rien n'est marqué, la table s'ouvre) les clés de la table et celles
  qui la référencent : de toute base sur MySQL (dictionnaire de données), de sa propre base
  seulement sur MariaDB (sinon le serveur ouvre toutes ses tables ; une clé d'une autre base est
  laissée au refus 1553 du serveur) ; l'index qui est le seul à pouvoir servir une clé porte
  `IndexInfo.owner` (`foreignKey`, la clé et sa table) et la vue Index refuse de le supprimer.
  Deux index qui peuvent servir : aucun n'est marqué, et un commit qui supprime les deux est
  refusé par le serveur, refus montré tel quel.
- Le contrat reste honnête si un jour un plan compte plusieurs instructions : `StructureOutcome`
  dit combien d'instructions sont restées appliquées (`committed`), l'aperçu porte la note
  `nonTransactional`, et après un échec partiel l'interface recharge la structure et jette les
  changements (ce qui reste se refait sur la structure réelle). À l'étape 1, `committed` vaut
  toujours 0 en cas d'échec.
- `MODIFY` / `CHANGE` remplacent **toute** la définition de la colonne : un attribut non répété
  est perdu. La définition est donc reconstruite depuis `information_schema.COLUMNS` lu au moment
  du commit : `COLUMN_TYPE` (avec `unsigned`, `zerofill`, longueur, valeurs d'enum),
  `CHARACTER SET` et `COLLATE` (seulement si le nouveau type est textuel), `NULL` / `NOT NULL`,
  `DEFAULT` (littéral cité, ou expression entre parenthèses sauf la famille `CURRENT_TIMESTAMP`),
  `ON UPDATE …`, `AUTO_INCREMENT`, `INVISIBLE`, `COMMENT`, et sur MariaDB le
  `CHECK (json_valid(…))` d'une colonne JSON. Une colonne générée ou à SRID ne peut pas être
  modifiée à l'étape 1 (refus clair) ; elle peut être renommée ou supprimée.
- Un renommage seul utilise `RENAME COLUMN a TO b` (MySQL ≥ 8.0, MariaDB ≥ 10.5.2 : la définition
  n'est pas réécrite) ; sinon `CHANGE COLUMN a b <définition complète>`.
- Les littéraux suivent le `sql_mode` de la session (`NO_BACKSLASH_ESCAPES` : `\` non doublé).
  Si le `sql_mode` n'est pas strict (ni `STRICT_TRANS_TABLES` ni `STRICT_ALL_TABLES`) et que le
  commit change un type ou une nullabilité, l'aperçu porte la note `notStrictSqlMode` : MySQL
  peut alors tronquer ou remplacer des valeurs avec un simple avertissement.
- Attente de verrou de métadonnées bornée par `SET SESSION lock_wait_timeout = 5` (la valeur de la
  session est restaurée après, comme `innodb_lock_wait_timeout` dans `apply`).
- Une colonne supprimée est retirée des index qui la contiennent (un index dont toutes les
  colonnes disparaissent est supprimé) : règle du serveur, signalée par la note `indexesAffected`.

### SQLite : `ALTER TABLE` limité et reconstruction
- **ALTER direct** quand SQLite le permet : `RENAME TO`, `RENAME COLUMN` (qui réécrit les index,
  triggers et vues), `ADD COLUMN` (sauf `NOT NULL` sans défaut non nul, défaut
  `CURRENT_TIME` / `CURRENT_DATE` / `CURRENT_TIMESTAMP` ou entre parenthèses), `DROP COLUMN`
  (seulement pour une colonne hors clé primaire, hors index, hors clé étrangère et que rien
  d'autre ne nomme : contraintes de table, colonnes générées, triggers, vues), `CREATE INDEX`,
  `DROP INDEX`. Dans une base attachée, le schéma qualifie le nom de l'index, pas la table :
  `CREATE INDEX "aux"."i" ON "t" (…)`.
- L'index UNIQUE qui sert de clé parente à une clé étrangère (seul index UNIQUE non partiel sur
  exactement ces colonnes, la clé primaire mise à part) : SQLite accepte son `DROP INDEX`, puis
  toute écriture échoue (« foreign key mismatch ») tant que `foreign_keys` est actif. Il porte
  `IndexInfo.owner` (`foreignKey`, lu en une requête sur les tables du schéma) et n'est pas
  supprimé (issue #668).
- **Reconstruction** (procédure en 12 étapes de la documentation de SQLite) pour tout le reste :
  type, nullabilité, défaut, ajout ou suppression qu'`ALTER` refuse. Une seule transaction :
  1. si les clés étrangères sont actives sur la session (`PRAGMA foreign_keys`), elles sont
     coupées **avant** `BEGIN` (le pragma est sans effet dans une transaction) ;
  2. triggers de la table et vues qui la nomment : SQL gardé, puis `DROP` ;
  3. `CREATE TABLE "<t>__tablemax_new"` réécrit depuis le `CREATE TABLE` d'origine
     (`sqlite_schema.sql`) : seules les colonnes touchées changent ; contraintes de colonne et de
     table, `COLLATE`, `CHECK`, `AUTOINCREMENT`, `WITHOUT ROWID`, `STRICT` sont recopiés tels quels ;
  4. `INSERT INTO … SELECT …` des colonnes gardées (sans les colonnes générées ; avec `rowid` pour
     une table à rowid sans alias, pour que les rowids survivent) ;
  5. `DROP TABLE` puis `ALTER TABLE "<t>__tablemax_new" RENAME TO "<t>"` (jamais l'inverse : la
     documentation de SQLite explique que renommer d'abord l'ancienne table casse les références) ;
  6. index recréés depuis leur SQL (ceux qui nomment une colonne supprimée sont supprimés, note
     `indexesAffected`), puis triggers et vues ; compteur `AUTOINCREMENT` remis à sa valeur dans
     `sqlite_sequence` ;
  7. `PRAGMA foreign_key_check` : une violation annule tout (`ROLLBACK`), avec les premières lignes
     en cause dans le message ; sinon `COMMIT` ;
  8. les clés étrangères sont rétablies dans leur état d'origine, en cas d'échec aussi.
  L'aperçu montre les instructions de la transaction et la note `tableRebuild` (qui décrit les
  étapes 1, 7 et 8).
- À l'étape 1, un **renommage de colonne ne se combine pas avec une reconstruction** dans le même
  commit (refus : « commit the rename first ») : le renommage seul passe par `RENAME COLUMN`, qui
  réécrit toutes les références ; le combiner demanderait de réécrire des expressions.
- Le lecteur du `CREATE TABLE` refuse ce qu'il ne sait pas lire (table virtuelle, texte
  inattendu) : la reconstruction est alors refusée, jamais approximée.

### Vider et supprimer
| | Vider | Supprimer |
|---|---|---|
| PostgreSQL | `TRUNCATE TABLE "s"."t" [RESTART IDENTITY] [CASCADE]` | `DROP TABLE "s"."t" [CASCADE]` |
| MySQL / MariaDB | `TRUNCATE TABLE `db`.`t`` | `DROP TABLE `db`.`t`` |
| SQLite | `DELETE FROM "s"."t"` (+ `DELETE FROM "s"."sqlite_sequence" WHERE name = 't'` avec « Reset AUTOINCREMENT ») | `DROP TABLE "s"."t"` |

Une option que le moteur n'a pas est refusée (`Invalid`). Même créneau d'écriture, même borne de
verrou, même annulation que les commits de structure. Sans `CASCADE`, une table référencée fait
échouer l'opération avec le message du serveur.

## 5. Non-objectifs et anti-objectifs de l'étape 1

### Non-objectifs (étapes suivantes, §2)
Clés étrangères, clé primaire, création de table, ordre des colonnes, contraintes `CHECK`, options
d'index (méthode, partiel, expressions, préfixes, `CONCURRENTLY`), `USING`, duplication de table,
vues, triggers, types et séquences, options de table, actions sur plusieurs tables, formulaire
latéral et recherche dans la structure, historique SQL des commits de structure (les commits de la
grille n'y sont pas non plus).

### Anti-objectifs (échec même si « ça marche »)
- Une instruction part sans avoir été montrée, ou diffère de celle montrée dans l'aperçu ou la
  confirmation.
- Une donnée perdue ou modifiée en silence : troncature par un cast, attribut de colonne MySQL
  perdu par un `MODIFY`, lignes, rowids, index, triggers, vues ou contraintes perdus par une
  reconstruction SQLite, clés étrangères laissées coupées.
- Une écriture sur une base `prod` sans confirmation quand le safe mode est actif.
- Un fragment tapé (type, défaut) qui fait passer une seconde instruction.
- Une interface qui gèle, un `ALTER` qu'on ne peut pas annuler, une attente de verrou sans borne
  qui bloque les autres clients de la base.
- Une régression des drivers ou de la grille : toutes les suites existantes restent vertes.

## 6. Décisions (prises sans le propriétaire, à contester si besoin)

- **D1 — Périmètre de l'étape 1** : colonnes, index, renommer / vider / supprimer une table. Les
  clés étrangères et la création de table passent à l'étape 2. *Pourquoi* : ce sont les gestes
  quotidiens ; les clés étrangères demandent un sélecteur de table et de colonnes référencées et
  touchent la clé primaire, qui va avec la création de table.
- **D2 — Réutiliser le store des modifications en attente** (`src/stores/pendingChanges.ts`) avec
  un brouillon de structure par onglet, plutôt qu'un store à part. *Pourquoi* : barre d'outils,
  `Ctrl+S`, Discard, questions à la fermeture, épinglage de l'onglet d'aperçu, verrou de commit,
  confirmation et annulation marchent sans être réécrits.
- **D3 — Lignes ou structure, pas les deux dans un onglet**. *Pourquoi* : un commit mêlant DML et
  DDL n'a pas de sens atomique sur MySQL, et les clés de lignes chargées peuvent ne pas survivre au
  DDL. La navigation dans les données reste libre.
- **D4 — Changements structurés, SQL généré par le backend**. L'interface envoie des opérations
  (`AlterOp`) ; chaque moteur a son générateur pur, testé instruction par instruction. *Pourquoi* :
  un seul endroit sait écrire le SQL de chaque moteur ; l'interface n'écrit jamais de SQL.
- **D5 — L'aperçu montre le SQL de tout le commit, pas une instruction par changement**.
  *Pourquoi* : MySQL regroupe tout en un `ALTER TABLE`, PostgreSQL découpe un changement de type
  en plusieurs actions.
- **D6 — Structure relue en base à chaque aperçu et commit**. *Pourquoi* : un DDL construit sur
  des métadonnées périmées est dangereux ; une lecture de métadonnées ne coûte presque rien.
- **D7 — PostgreSQL sans `USING`**. *Pourquoi* : un cast explicite tronque un `varchar(n)` sans
  erreur ; l'erreur du serveur indique quoi faire, et l'étape 3 ajoute le champ `USING`.
- **D8 — MySQL / MariaDB : une seule instruction par commit, définitions complètes reconstruites,
  refus des colonnes générées ou à SRID**. *Pourquoi* : seule façon d'avoir du « tout ou rien »
  sans transaction DDL ; ne rien perdre à un `MODIFY`.
- **D9 — SQLite : ALTER direct quand possible, sinon reconstruction en une transaction** avec
  clés étrangères coupées puis vérifiées, triggers et vues recréés, rowids et compteur
  `AUTOINCREMENT` conservés ; pas de renommage de colonne dans une reconstruction.
- **D10 — Attente de verrou DDL bornée à 5 s**, plus court que les 30 s des commits de la grille.
  *Pourquoi* : un verrou exclusif en attente bloque tous les autres clients de la table.
- **D11 — Vider / supprimer s'exécutent depuis leur boîte, toujours confirmée**, au lieu d'entrer
  dans les modifications en attente comme dans TablePlus. *Pourquoi* : ces actions viennent de la
  barre latérale et n'appartiennent à aucun onglet ; une boîte avec le SQL et le tag est plus sûre.
- **D12 — Le défaut se saisit en expression SQL**, avec un menu pour les cas courants.
  *Pourquoi* : même forme qu'à l'affichage ; pas d'ambiguïté entre le texte `now` et la fonction
  `now()`.
- **D13 — Fragments tapés vérifiés par le lexer du safe mode** sous toutes ses lectures.
- **D14 — Pas de changement de clé primaire à l'étape 1** (colonne de la PK, index primaire).
- **D15 — Capacité `structureEditing` par driver**, allumée par la tâche qui livre ce driver : pas
  de drapeau expérimental, et l'interface n'offre jamais une édition que le backend ne sait pas
  faire.
- **D16 — Noms trop longs refusés** (PostgreSQL 63 octets, MySQL 64 caractères) plutôt que tronqués
  par le serveur.
- **D17 — Ajout / suppression via les actions existantes** `grid.addRow` (`Ctrl+I`),
  `grid.deleteRows` et `grid.setValue` (`Alt+Enter`), comme TablePlus réutilise `⌘I` et `⌥↩` :
  aucune nouvelle action dans le registre des raccourcis.

## 7. Questions ouvertes pour le propriétaire

Le plan ne dépend d'aucune réponse ; chacune changerait une tâche précise.

1. Les clés étrangères (et la création de table) doivent-elles entrer dans l'étape 1 (D1) ?
2. Vider / supprimer : garder la boîte immédiate (D11) ou passer par les modifications en attente
   et `Ctrl+S` comme TablePlus ?
3. PostgreSQL : ajouter automatiquement `USING col::type` comme le font certains outils, au prix de
   troncatures silencieuses possibles (D7) ?
4. 5 s d'attente de verrou pour le DDL (D10), ou un réglage ?
5. Faut-il une confirmation systématique pour supprimer une colonne ou un index, même safe mode
   désactivé ?
6. SQLite : accepter le refus d'un renommage combiné à une reconstruction (D9) pour l'étape 1 ?

## 8. Laissé au constructeur

- La forme exacte des composants (cellules éditables, menus), tant qu'elle respecte les règles de
  `src/CLAUDE.md` (chaînes, jetons, anneau de focus, `softDisabled`, `tip()`).
- La liste des types proposés par moteur, le nom par défaut d'une nouvelle colonne.
- Le texte exact des messages d'erreur du backend, en anglais, avec le format « change <i>: … »
  quand une opération est en cause.
- Le découpage fin des tests au-delà de ceux que le plan nomme.

## Amendement 2026-12-19 — livré, écarts, activation (#218, #560)

Livré (Tasks 1 à 16, puis les portes de #560 : PR #929, #930, #927) : tout le §3 et le §4 de
l'étape 1, sur PostgreSQL, MySQL, MariaDB et SQLite. La capacité `structureEditing` est
allumée pour ces quatre moteurs par la PR d'activation (brouillon tant que la vérification
manuelle `docs/notes/structure-editing-01-manual-check.md` n'est pas faite par le
propriétaire). Écarts et précisions par rapport au texte ci-dessus :

- **Verrou PostgreSQL** : pas toujours `ACCESS EXCLUSIVE`. Un seul `LOCK TABLE` avant la
  première instruction, dans le mode le plus faible qui couvre tout le plan
  (`ddl::postgres::lock_of`) : `SHARE` pour des créations d'index seules (les lecteurs
  continuent), `SHARE UPDATE EXCLUSIVE` pour des commentaires seuls, `SHARE ROW EXCLUSIVE` pour
  les deux, `ACCESS EXCLUSIVE` sinon. Plus `statement_timeout` de 10 min par instruction
  (`DDL_STATEMENT_TIMEOUT_SECS`, ou la limite plus courte du rôle) et
  `idle_in_transaction_session_timeout`.
- **Nouvelles notes** (toutes avec leur texte dans `strings.structureEdit.changes.notes`, une
  fixture `src-tauri/tests/fixtures/structure/ddl-notes.json` garde la liste complète) :
  `tableLocked` (qui attend), `tableRewrite` (changement de type, nullabilité, défaut calculé
  par ligne, construction d'index, suppression de colonne MySQL), `childrenAffected`
  (enfants d'héritage et partitions PostgreSQL, 20 nommés + total), `constraintsAffected`,
  `constraintDropped`, `sequenceTypeKept`, `valuesConverted` (SQLite), et pour vider /
  supprimer `cascade`, `autoIncrementReset`, `deleteTriggersSkipped`, `deleteTriggersFire`,
  `referencedBy`, `viewsBroken`.
- **MySQL / MariaDB** : aucune clause `ALGORITHM` / `LOCK` (le serveur choisit ; un `LOCK=NONE`
  explicite refuserait des `ALTER` qu'il sait faire) ; l'aperçu dit ce qui peut copier ou
  verrouiller. **Reste ouvert** (décision du propriétaire à l'activation) : entre la relecture
  du contexte et le verrou de métadonnées de l'`ALTER`, un `ALTER` d'une autre connexion déjà
  en file peut être défait en silence (`driver/mysql/structure.rs`, « What is left open »).
- **Annulation entre deux instructions** : `Session::apply_ddl_cancellable` vérifie le Cancel
  de l'utilisateur avant chaque instruction (une annulation envoyée au serveur entre deux
  instructions ne stoppait rien).
- **Aperçu approuvé obligatoire** pour tout commit de structure et toute action de table : le
  commit compare champ par champ (instructions, notes, transactionnel) l'aperçu montré et celui
  recalculé, et n'exécute rien s'ils diffèrent.
- **Objets système** refusés dans `ddl_context` sur les trois familles (PostgreSQL
  `pg_catalog`, `information_schema`, `pg_toast*`, `pg_temp_*` d'une autre session ; MySQL
  `mysql`, `information_schema`, `performance_schema`, `sys` ; SQLite `sqlite_*`), et toutes les
  lectures de catalogue PostgreSQL qualifiées par `pg_catalog.` (opérateurs et casts : #928).
- **Vider / supprimer** : la suppression demande de taper le nom de la table ; l'action vérifie
  l'identité de la table lue par l'onglet (table recréée, autre serveur ou autre fichier :
  rien ne part). `CASCADE` ne nomme pas encore ce qu'il atteint (#729).
- Suites : `docs/notes/structure-editing-01-followups.md`.
