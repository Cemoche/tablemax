# Import / export étape 1 « CSV, JSON, SQL » — vérification manuelle (pour un humain)

Plan : `docs/superpowers/plans/2026-12-08-tablemax-import-export-01.md` (Task 14). Épic #12.
PRs de l'étape : #888 (fenêtre d'export), #904 (grille), #909 (résultat SQL), #889 (backend
d'import), #913 (fenêtre d'import), #916 (nouvelle table).

**Rien de ce fichier n'a encore été vérifié dans une vraie fenêtre.** Cochez, notez ce que
vous avez vu, joignez une capture là où c'est dit. Les tests automatiques couvrent le
backend (CI, bases réelles) ; ils ne montrent ni ce qui est dessiné, ni le focus, ni les
touches, ni les boîtes de dialogue natives.

## Préparation

```bash
bash scripts/test-dbs.sh up      # PostgreSQL, MySQL, MariaDB, sshd de test
pnpm demo:db                     # base de démonstration
pnpm tauri dev
```

Pour l'export d'un million de lignes : une table `big` de 1 000 000 lignes sur PostgreSQL
(`generate_series`), jointe à travers le sshd de test (connexion avec tunnel SSH).

## Export

- [ ] **Million de lignes, SSH, annulation à mi-chemin** : Export... de `big` en CSV, **Cancel**
  quand la progression est vers la moitié. Attendu : « No file was written », ni fichier final
  ni `.…tablemax-part` dans le dossier ; l'interface est restée fluide ; un fichier du même
  nom qui existait avant est intact. Puis relancer sans annuler : toutes les lignes, mémoire de
  TableMax stable. Capture de la progression.
- [ ] **CSV `;` + BOM dans un tableur** : delimiter `;`, BOM, CRLF, export d'une table avec
  accents. Ouvrir dans LibreOffice / Excel : colonnes séparées, accents corrects.
- [ ] **JSON et SQL rejoués** : exporter la même table en JSON (tableau d'objets) et en SQL avec
  CREATE TABLE + DROP TABLE IF EXISTS ; rejouer le SQL dans un onglet SQL d'une autre base :
  mêmes lignes (NULL contre chaîne vide, grands entiers, octets, texte long).
- [ ] **Résultat SQL de plus de 10 000 lignes** : `SELECT * FROM big` dans un onglet SQL, bouton
  **Export...** de la barre du résultat : le fichier a toutes les lignes ; pendant l'export
  l'onglet est occupé et son Cancel arrête l'export. Une instruction `UPDATE` : refusée avec un
  message. Sur MySQL / MariaDB, après `BEGIN` : refusé (« commit or roll back… »).
- [ ] **Lignes sélectionnées** : sélectionner 3 lignes, menu → Selected rows... : 3 lignes
  complètes. Sur une vue, une table sans clé, 1 001 lignes sélectionnées : l'entrée est
  désactivée avec la raison.
- [ ] **Grille filtrée** : filtre appliqué + tri → **Export** : seules les lignes filtrées, dans
  l'ordre ; **Current page...** : la page affichée.
- [ ] **Arrière-plan et centre des transferts** : **Run in Background** ferme la fenêtre, le
  bouton **Transfers** de la barre d'outils montre le job, puis « Done » avec le chemin.
- [ ] **Sortie de l'app pendant un export** : lancer l'export du million de lignes, quitter
  TableMax : aucun fichier final, aucun `.tablemax-part` dans le dossier.
- [ ] **Safe mode** : connexion en **Confirm all queries** : exporter un résultat SQL demande la
  confirmation ; exporter une table non.

## Import

- [ ] **Windows-1252** : un CSV `;` en Windows-1252 avec accents dans une table existante :
  encodage proposé, accents corrects après l'import.
- [ ] **Correspondance** : By name / By position ; un champ « Do not import » ; la colonne prise
  à un autre champ quitte celui-ci.
- [ ] **Erreur avec la ligne** : un fichier de 10 000 lignes dont la ligne 7 431 a une valeur
  refusée (après des champs multi-lignes) : l'erreur donne « line 7431, column … », aucune
  ligne n'est écrite, le formulaire revient et on peut corriger et recommencer.
- [ ] **Valeurs refusées sur MySQL / MariaDB** : `1e3` ou `12abc` dans une colonne entière,
  trop de décimales : refusé avec ligne et colonne, jamais converti.
- [ ] **Confirmation prod** : connexion `prod` : la fenêtre montre les instructions (CREATE
  TABLE pour une nouvelle table) et rien n'est écrit avant la confirmation.
- [ ] **Nouvelle table** : types détectés (`007` reste du texte, dates, décimaux), nom par
  défaut, **Add an id column** (la table s'édite dans la grille ; sans, la note le dit) ;
  le nom d'une table existante est refusé ; la barre latérale se recharge.
- [ ] **Nouvelle table annulée, MySQL** : importer dans une nouvelle table, **Cancel** (ou un
  fichier dont une ligne échoue) : la table n'existe plus (le message dit « dropped »).
  Même vérification sur PostgreSQL et SQLite.
- [ ] **Annulation d'un import dans une table existante** : aucune ligne écrite.
- [ ] **Aller-retour** : exporter une table en CSV, l'importer dans une nouvelle table : mêmes
  lignes.
- [ ] **Arrière-plan** : un gros import envoyé en arrière-plan : visible dans **Transfers**,
  les onglets de la table se rechargent à la fin.

## Surface

- [ ] Aucune boîte de fichier ne s'ouvre sans clic sur Export / Import ; annuler la boîte
  d'enregistrement garde la fenêtre d'export et ses choix.
