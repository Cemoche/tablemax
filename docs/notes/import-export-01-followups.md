# Import / export étape 1 « CSV, JSON, SQL » — suites

Plan : `docs/superpowers/plans/2026-12-08-tablemax-import-export-01.md` ; spec
`docs/superpowers/specs/2026-12-08-tablemax-import-export-design.md` ; épic #12. L'issue est
la source de vérité de chaque point ; cette liste dit pourquoi il compte.

## Étape 2 de la spec (plus de formats, plusieurs tables)

- Export Excel `.xlsx` (écriture ligne après ligne, limites Excel : 1 048 576 lignes par
  feuille, 32 767 caractères par cellule).
- Export de plusieurs tables à la fois (un dossier ou un fichier SQL).
- Export / import MongoDB (épic #7) : l'étape 1 refuse une connexion de documents.

## Étape 3 de la spec (import avancé)

- Conflits de clé (arrêt, mise à jour, `REPLACE` MySQL), commit tous les N lignes et lignes
  rejetées dans un fichier à part.
- Séparateur décimal `,`, formats de date, autres encodages (macOS Roman, UTF-16 : refusé
  aujourd'hui avec un message), import Excel, voie rapide `COPY FROM STDIN` PostgreSQL.

## Écarté ou limité pendant la construction

- **Export d'un résultat SQL sur MySQL / MariaDB** : refusé dans une transaction ouverte ou
  avec autocommit désactivé (l'export relit l'instruction dans une transaction en lecture
  seule, impossible à imbriquer) ; un export annulé ferme la connexion de l'onglet.
- **Résultat SQL** : seules les instructions que l'onglet a lancées et qui sont des lectures ;
  ni SQL Server, ni les moteurs sans flux (seuls PostgreSQL, MySQL / MariaDB et SQLite).
- **Lignes sélectionnées** : au plus 1 000 (`MAX_EXPORT_KEYS`), pas sur une vue ni sans clé de
  ligne ; les lignes nouvelles non validées sont ignorées.
- **Import** : seulement PostgreSQL, MySQL / MariaDB et SQLite ; pas de vue, de séquence, de
  moteur sans transaction, ni de table MySQL / MariaDB avec déclencheur `INSERT`. Une
  nouvelle table MySQL / MariaDB est supprimée par un `DROP` si l'import échoue (le `CREATE`
  ne se défait pas) ; si le `DROP` échoue ou si l'issue du `COMMIT` est inconnue, la table
  reste et le message le dit.
- **Valeurs** : MySQL / MariaDB refuse les valeurs que la base changerait sans le dire
  (entier non strictement `[+-]chiffres`, décimales au-delà de l'échelle, `BIT` autre que
  `0x<hex>`) ; `TIMESTAMP` n'est pas proposé pour une nouvelle table MySQL.
- **Types détectés** : sur les 1 000 premiers enregistrements (16 Mio au plus) ; SQLite
  `NUMERIC` seulement jusqu'à 15 chiffres significatifs.
- **Mise en page** : la correspondance des colonnes est une liste verticale, pas une rangée
  de sélecteurs au-dessus de chaque colonne comme dans le plan (la suite de contrôle de mise
  en page refuse ce qui déborde) ; l'entrée « Import » du menu de la grille s'ajoute à celles
  du plan.
- **Amendement de la spec** : écrit à la fin de la spec (2026-12-18), pour le résultat SQL et la mise en page.
