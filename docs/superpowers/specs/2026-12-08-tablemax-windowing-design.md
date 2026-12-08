# TableMax — Fenêtrage : vue partagée (#17) et plusieurs fenêtres (#18)

Date : 2026-12-08 · Statut : à valider · Epics : #17 (split view), #18 (multiple windows) ·
Spec parente : `2026-10-16-tablemax-design.md` (§2 « Navigation » : workspaces, onglets,
restauration de session ; §3 « prévu plus tard » : split view, plusieurs fenêtres ; §4 règles de
sécurité). Spec de refonte : `2026-10-19-tablemax-ui-redesign-design.md` (§2.3 : barre d'onglets
avec « bouton de séparation à droite »).
Plans : `docs/superpowers/plans/2026-12-08-tablemax-split-view-01.md` (partie A, #17) et
`docs/superpowers/plans/2026-12-08-tablemax-multi-window-01.md` (partie B, #18).
Liés : #153 (chrome de fenêtre : la fenêtre principale construite par `setup`), plan
`2026-12-08-tablemax-distribution-01.md` Tasks 7 et 8 (#191 menu macOS et sortie, #192 feux
tricolores), #154 (polish de navigation, mergée par #167 : `stores/workspaces.ts` à jour).
Référence fonctionnelle : la documentation publique de TablePlus, lue le 2026-12-08 (pages
« Split panes », « Multi tabs, workspaces & windows », « Shortcut keys ») et
`docs/research/2026-10-16-tableplus-linux-analysis.md` (`MainTabView (notebook, split)`, action
`new_window`). Rien n'en est repris (code, textes, icônes).

## 1. Intention et pourquoi

Deux façons de voir plus d'une chose à la fois, rangées ensemble parce qu'elles touchent les
mêmes pièces (le store des workspaces, la restauration de session, le focus et les raccourcis)
et qu'il faut décider laquelle couvre quel besoin.

- **Vue partagée (#17)** : dans un workspace, deux volets côte à côte (ou l'un sous l'autre),
  chacun avec ses onglets. Usage quotidien : écrire une requête en regardant la table qu'elle
  vise, comparer deux tables, garder une table de référence ouverte pendant qu'on en modifie une
  autre. TablePlus : « Split Pane Right » (⌘⇧D), un volet de droite qui « a ses propres onglets ».
- **Plusieurs fenêtres (#18)** : plus d'une fenêtre TableMax, chacune avec ses workspaces.
  Usage : une connexion par écran (prod sur un écran, dev sur l'autre), ou séparer deux
  projets. TablePlus : « Open in new Window » sur une connexion, ⌘N ouvre la liste des
  connexions dans une nouvelle fenêtre, « Move Tab to New Window » sur un workspace.
- **Succès de l'étape 1 (les deux)** : on sépare un workspace en deux volets d'un raccourci,
  on y voit une table et une requête en même temps, les raccourcis vont au volet où l'on
  travaille, on règle la largeur à la souris ou au clavier, et la disposition revient au
  redémarrage ; on ouvre une connexion dans une nouvelle fenêtre, chaque fenêtre se ferme
  sans toucher aux autres (en demandant avant de perdre des modifications en attente), les
  réglages changés dans l'une s'appliquent partout, et toutes les fenêtres reviennent au
  redémarrage, déconnectées comme aujourd'hui.

## 2. Constats sur le code existant (points d'appui et hypothèses « une seule fenêtre »)

### Le modèle des onglets
- `src/stores/workspaces.ts` : un `Workspace` a `tabs` (ordre de la barre), `activeTabId`,
  `mru` (Ctrl+Tab), `nav` (Alt+← / Alt+→) ; `placeTable` garde **un seul onglet par table** dans
  un workspace et un seul onglet d'aperçu ; `cycleTab`, `activateTabAt`, `closeOtherTabs`
  travaillent sur toute la liste.
- L'état de chaque onglet vit **hors du workspace, par id d'onglet** : `gridViews` (page, tri,
  filtres, fil des clés étrangères), `pendingChanges` (modifications en attente, commit),
  `queryRuns` (résultats), `chrome` (vue Data / Structure / Index, demandes de reload, de run).
  Montrer **le même onglet deux fois** ferait partager tout cela à deux grilles : impossible
  sans tout réindexer.
- `WorkspaceView` ne monte que l'onglet actif (`<TabContent key={active.id}>`). Les composants
  d'onglet lient leurs raccourcis par `useAction` (`src/lib/keymap.ts`), c'est-à-dire un
  écouteur `keydown` sur `window` : aujourd'hui une seule grille et un seul éditeur sont
  montés, si bien que `Mod+I` (ajouter une ligne) ou `Mod+S` n'agissent qu'une fois. Avec deux
  volets montés, ils agiraient deux fois.
- Tout ce qui lit « l'onglet actif » (barre d'outils Commit / Discard / Preview, pastille,
  titre de la fenêtre, surbrillance de la barre latérale, `grid.commit` lié dans
  `WorkspaceView`, palette) lit `workspace.activeTabId`.
- La barre d'onglets a déjà le bouton de séparation (`TabBar.tsx`, icône `Columns2`,
  `softDisabled(true)`, info-bulle `strings.workspace.splitSoon`).
- Séparateurs redimensionnables : `src/features/chrome/ResizeEdge.tsx` (glisser, flèches,
  `role="separator"`), modèle à suivre.

### La session
- `src/stores/session.ts` : document JSON `version: 1`, **compatible en avant** (« extra
  fields are ignored ») ; un onglet d'un genre inconnu est sauté. Un champ facultatif ajouté
  est donc lu sans erreur par une version antérieure, qui l'ignore.
- `src-tauri/src/session_state.rs` : une ligne, `session_state(id INTEGER PRIMARY KEY CHECK
  (id = 1), version, json, saved_at)` ; le backend n'interprète pas le document.
- Fermeture : `close_gate.rs` retient la fermeture, envoie `session-flush-requested`, le
  frontend vide l'éditeur, enregistre la session et confirme par `window_close_confirmed` ;
  repli à 2 s (`CLOSE_FALLBACK`). **Aucune question** quand des modifications de grille sont en
  attente : elles sont perdues en silence (suivi v1 noté dans `docs/notes/integration-v1.md`).

### Ce qui suppose une seule fenêtre
| Endroit | Hypothèse | Conséquence avec deux fenêtres |
|---|---|---|
| `lib.rs`, `on_window_event` | `if window.label() != "main" { return; }` | une autre fenêtre se ferme sans sauver sa session |
| `lib.rs`, `window.emit(FLUSH_EVENT, ())` | dans Tauri 2, `emit` **diffuse à tous les écouteurs**, quel que soit l'émetteur | toutes les fenêtres vident leur session et confirment |
| `src/lib/windowClose.ts`, `listen(...)` de `@tauri-apps/api/event` | le `listen` JS écoute **tous** les événements, quelle que soit leur cible | même effet, même avec un `emit_to` côté Rust |
| `close_gate.rs`, `CloseGate(Mutex<Phase>)` | une seule phase pour l'app | la confirmation d'une fenêtre libère la fermeture d'une autre |
| `session_state` `CHECK (id = 1)` | un seul document | une seule fenêtre restaurée |
| `SessionManager` | les workspaces n'ont pas de propriétaire | fermer une fenêtre laisse ses connexions, sessions SQL et tunnels ouverts |
| Stores Zustand | un store par webview (chaque fenêtre a les siens) | un réglage ou une connexion modifiés dans une fenêtre ne se voient pas dans l'autre |
| Frontend, `openWorkspace` | une connexion = un workspace, dédoublonné dans le store | rien n'empêche la même connexion dans deux fenêtres |
| `capabilities/default.json` | `"windows": ["main"]` | une autre fenêtre n'a aucune permission (même pas `core:default`) |
| #153 (en cours) | `setup` construit `main` depuis sa config (`"create": false`, `main_window_config`) | point d'appui : les autres fenêtres se construisent de la même façon |
| #191 (distribution Task 7) | ⌘Q → `CloseWindowFirst` ferme la fenêtre principale ; `menu-action` émis par `emit` | avec plusieurs fenêtres, ⌘Q oublierait les fenêtres fermées avant la dernière ; chaque fenêtre exécuterait l'action du menu |

## 3. Ordre de construction : la vue partagée d'abord

**Construire #17 (vue partagée) avant #18 (plusieurs fenêtres).** Raisons :

1. **Valeur par coût** : la vue partagée est du frontend seulement (plus la liste des ids
   d'actions côté Rust), 6 tâches, sans risque de cycle de vie ; elle sert tous les jours dès la
   première version. Plusieurs fenêtres touchent la porte de fermeture, le stockage de session,
   la propriété des connexions, les événements et la sortie de l'app : 9 tâches, dont la moitié
   en Rust, avec des comportements qu'une CI ne voit pas (manipulations de fenêtres).
2. **Dépendances** : #18 attend #153 (construction des fenêtres depuis la config) et #191 (menu
   et sortie macOS, mêmes fichiers `close_gate.rs` et `lib.rs`) ; #17 n'attend que #153 (#154 est déjà mergée)
   pour éviter des conflits dans `stores/workspaces.ts`.
3. **La vue partagée couvre le besoin « deux choses de la même base à la fois »**, ce qui permet
   à #18 de garder la règle simple « une connexion n'est ouverte que dans une fenêtre » (W2).
4. **Rien à refaire** : le document de session gagne d'abord les champs des volets (partie A) ;
   #18 range ensuite un document par fenêtre sans le modifier.

Exception utile : la Task 6 du plan #18 (question avant de fermer avec des modifications en
attente) corrige aussi le cas d'une seule fenêtre ; elle peut être tirée en avance dès que la
Task 1 de ce plan est mergée.

---

## Partie A — Vue partagée (#17)

### A.1 Feuille de route

| # | Étape | Contenu |
|---|---|---|
| 1 | **Deux volets** (ce document, plan `…-split-view-01.md`) | Séparer un workspace en deux volets, à droite ou en bas, chacun avec sa barre d'onglets ; volet focalisé qui reçoit les raccourcis ; déplacer un onglet vers l'autre volet ; séparateur à la souris et au clavier ; disposition restaurée. Détails §A.2. |
| 2 | **Gestes** | Glisser-déposer un onglet d'un volet à l'autre (et réordonner les onglets) ; « Open in Other Pane » dans le menu de la barre latérale, dans la palette (`Mod+Entrée` sur un objet) et sur un lien de clé étrangère ; la même table dans deux onglets (« Open in New Tab » de TablePlus, pour deux vues filtrées) ; « Split Pane Down » **dans** un onglet SQL (deux éditeurs et leurs résultats dans un onglet, comme TablePlus). |
| 3 | **Plus de volets** (si demandé) | Trois volets ou plus, orientations mêlées ; volets entre workspaces (une table de dev à côté de la même en prod). |

### A.2 Étape 1 : objectifs

#### Séparer et fermer
- **Split** : le bouton de séparation de la barre d'onglets (aujourd'hui désactivé), le
  raccourci `pane.split` (`Mod+Shift+D`, ⌘⇧D comme TablePlus) et la palette (« Split Pane
  Right », « Split Pane Down »). Un second volet s'ouvre à droite (ou en bas), prend le focus et
  contient **un nouvel onglet SQL** quand la connexion a l'éditeur SQL ; sinon (MongoDB) il est
  vide et montre l'indication habituelle « No tabs open ».
- **Close split** : le même bouton (alors enfoncé, info-bulle « Close Split Pane »), le même
  raccourci et la palette. **Aucun onglet ne se ferme** : ceux du second volet rejoignent la fin
  du premier, l'onglet où l'on travaillait reste actif.
- Un volet vidé (son dernier onglet fermé ou déplacé) se ferme ; la séparation s'arrête.
- Menu d'un onglet : « Split Right » (pas de séparation : l'onglet part dans un nouveau volet de
  droite) ou « Move to Other Pane » (séparation : l'onglet change de volet). Absent pour le seul
  onglet d'un volet.

#### Le volet focalisé
- Un des deux volets est **focalisé** : c'est là qu'on travaille. Il le devient par un clic ou
  le focus clavier dans ses limites, par `pane.focusNext` / `pane.focusPrevious` (`F6` /
  `Shift+F6`, qui mettent aussi le focus dans son contenu), ou quand une action y montre un
  onglet.
- Tout ce qui agit sur « l'onglet actif » agit sur l'onglet actif du volet focalisé : `Mod+W`,
  `Mod+S` (commit ou sauvegarde de la requête), Discard / Preview / Commit de la barre
  d'outils, pastille de statut, titre de la fenêtre, surbrillance de la barre latérale,
  `Ctrl+Tab` (onglets du volet, ordre d'usage), `Mod+[` / `Mod+]`, `Mod+1`…`9`, palette.
- Les raccourcis propres à un onglet (portées `tableTab`, `queryTab`, `editor`, `filterBar`)
  ne s'entendent **que dans le volet focalisé** : `Mod+I` ajoute une ligne à une seule grille.
- Ouvrir un objet depuis la barre latérale ou la palette l'ouvre dans le volet focalisé (en
  remplaçant son onglet d'aperçu en simple clic) ; un objet déjà ouvert dans l'autre volet y est
  activé et ce volet prend le focus.
- Le panneau de détail de ligne (`Ctrl+Space`) reste un interrupteur de fenêtre ; il s'affiche
  dans le volet focalisé seulement.
- Repère visuel du volet focalisé qui ne repose pas sur la seule couleur (capsule de l'onglet
  actif pleine dans le volet focalisé, en contour dans l'autre).

#### Disposition
- Deux volets, côte à côte (« right ») ou empilés (« down ») ; la palette passe de l'un à
  l'autre. Partage 50 % par défaut, borné entre 20 % et 80 % ; chaque volet garde au moins
  280 px de large (160 px de haut empilé).
- **Séparateur** : glisser à la souris ; au clavier (`role="separator"`, focus ring), flèches
  ±5 %, `Home` / `End` aux bornes ; double clic → 50 %. `aria-valuenow` donne la part du
  premier volet.
- Navigation `Alt+←` / `Alt+→` : un seul historique par workspace, qui traverse les volets
  (revenir à un onglet de l'autre volet focalise ce volet).

#### Session et modifications en attente
- La disposition (sens, partage, volet focalisé, onglet actif de chaque volet, volet de chaque
  onglet) est enregistrée avec la session et restaurée au démarrage.
- Les modifications en attente restent attachées à leur onglet : séparer, fermer la séparation
  ou déplacer un onglet n'en perd ni n'en commit aucune. Fermer le workspace compte celles des
  deux volets (inchangé).

### A.3 Non-objectifs et anti-objectifs

#### Non-objectifs (étapes 2 et 3)
- Glisser-déposer d'onglets, réordonner ; « Open in Other Pane » depuis la barre latérale ou la
  palette ; la même table dans deux onglets ; deux éditeurs dans un onglet SQL ; plus de deux
  volets ; volets de deux connexions différentes.

#### Anti-objectifs (échec même si « ça marche »)
- **Un raccourci agit dans les deux volets** (deux lignes ajoutées, deux commits, deux
  sauvegardes).
- **Un commit part dans le mauvais onglet** : `Mod+S` ou le bouton Commit vise un autre onglet
  que celui du volet focalisé.
- **Une modification en attente disparaît** en séparant, en fermant la séparation ou en
  déplaçant un onglet.
- Un document de session écrit par cette version empêche une version antérieure de restaurer
  (elle doit retrouver tous les onglets dans un seul volet).
- Le séparateur ne se règle qu'à la souris, ou le volet focalisé ne se distingue que par la
  couleur.

### A.4 Décisions (prises sans le propriétaire, à contester si besoin)

- **S1. Deux volets, pas plus.** Raison : c'est le geste de TablePlus (« Split Pane Right ») et
  l'usage réel (requête + table, table + table) ; à 960 px de large minimum, barre latérale
  comprise, un troisième volet n'aurait pas la place d'une grille lisible. Un modèle à deux
  volets garde le store simple (une paire, `F6` bascule). Plus de volets : étape 3.
- **S2. Les volets sont dans un workspace (une connexion), chacun avec sa barre d'onglets.**
  Raison : TablePlus fait ainsi (« the Right pane has its own tabs ») ; la barre latérale, le
  sélecteur de schéma et la pastille restent ceux d'une seule connexion.
- **S3. Un onglet vit dans un seul volet ; le même onglet n'est jamais montré deux fois ; une
  table n'a toujours qu'un onglet par workspace.** Raison : l'état d'un onglet est indexé par
  son id dans quatre stores (§2) ; le montrer deux fois ferait partager page, filtres et
  modifications en attente à deux grilles. Ouvrir une table déjà ouverte dans l'autre volet y
  va (comme aujourd'hui où l'on active l'onglet existant). Deux onglets d'une même table : étape
  2, quand « Open in New Tab » existera.
- **S4. `activeTabId` reste l'onglet actif du volet focalisé.** Le workspace garde la liste plate
  des onglets ; un onglet porte son volet (`pane?: 1`, absent = premier volet) ; le workspace
  porte `split` (sens, partage, volet focalisé, onglet actif de l'autre volet). Raison : tout ce
  qui lit `activeTabId` (barre d'outils, pastille, titre, barre latérale, `Mod+S`, palette, 27
  fichiers de test) suit le volet focalisé sans changement ; changer de volet échange
  `activeTabId` et `split.otherActiveTabId` sans démonter les onglets montrés.
- **S5. Sous un volet non focalisé, `useAction` se tait.** Un `PaneContext` (`{ focused }`,
  `true` par défaut hors volet) lu par `useAction` désactive toute action liée dans le
  sous-arbre d'un volet non focalisé. Raison : un seul point de contrôle pour les ~10 actions
  liées dans les onglets (et celles à venir), au lieu d'un `enabled` à chaque appel ; les
  touches que la grille et l'éditeur prennent eux-mêmes suivent déjà le focus DOM, qui est dans
  le volet focalisé.
- **S6. Split crée un onglet SQL (ou un volet vide sans éditeur SQL), il ne déplace rien.**
  Raison : l'usage n° 1 est « écrire une requête à côté de la table » ; TablePlus ouvre un
  nouvel éditeur. Déplacer un onglet existant passe par son menu (« Split Right »).
- **S7. Fermer la séparation ne ferme aucun onglet ; un volet vidé se ferme.** Raison : aucune
  question de modifications en attente à poser, rien à perdre ; un volet vide sans raison
  d'être disparaît comme dans les éditeurs courants.
- **S8. Raccourcis : `pane.split` `Mod+Shift+D` ; `pane.focusNext` `F6`, `pane.focusPrevious`
  `Shift+F6`, sur tous les systèmes.** ⌘⇧D est celui de TablePlus et `Mod+Shift+D` est libre
  (CodeMirror ne le prend pas). TablePlus change de volet par ⌥⌘] / ⌥⌘[ : sur macOS ces touches
  sont déjà les alternatives de `grid.viewData` / `grid.viewStructure` (portée `tableTab`), et
  ailleurs `Ctrl+Alt` est AltGr (règle du keymap). `F6` est la touche « volet suivant » de
  Windows et de GTK, sans modificateur à tenir, et la grammaire du keymap l'accepte. Les deux
  actions vont à l'autre volet tant qu'il n'y en a que deux ; elles existent séparément pour
  l'étape 3 et restent réassignables.
- **S9. La session garde la version 1, avec des champs facultatifs.** `SessionTab.pane?: 1`,
  `SessionWorkspace.split?` ; `activeTabIndex` désigne l'onglet actif du volet focalisé. Une
  version antérieure ignore ces champs et restaure tout dans un volet, avec le bon onglet
  actif. Un `split` invalide est abandonné (un seul volet) sans rejeter le document. Un
  workspace non séparé s'écrit exactement comme aujourd'hui.
- **S10. Partage et séparateur** : 50 % par défaut, borné à [20 %, 80 %], pas de 5 % au
  clavier, double clic → 50 % ; part enregistrée par workspace dans la session (pas dans
  `localStorage` comme la largeur de la barre latérale : elle dépend de la disposition du
  workspace).
- **S11. Un seul historique de navigation par workspace, qui traverse les volets** ; `Ctrl+Tab`,
  `Mod+[` / `Mod+]`, `Mod+1`…`9` restent dans le volet focalisé ; « Close Others » ferme les
  autres onglets du volet de l'onglet. Raison : `Alt+←` doit ramener là où l'on était, quel
  que soit le volet (comme l'historique global de VS Code) ; les autres gestes suivent la
  barre d'onglets que l'on voit.
- **S12. Un onglet d'aperçu par volet.** Raison : un simple clic dans la barre latérale pendant
  qu'on travaille à droite ne doit pas remplacer la table montrée à gauche.
- **S13. Le panneau de détail ne s'affiche que dans le volet focalisé.** Raison : c'est un seul
  interrupteur pour la fenêtre (amendement 2026-10-20 de la refonte), lu par le bouton de la
  barre d'outils, qui suit l'onglet du volet focalisé ; deux panneaux de 280 px mangeraient la
  place des grilles.
- **S14. Les modifications en attente ne changent pas** : par onglet, commit par l'onglet actif
  du volet focalisé ; fermer le workspace demande pour les deux volets.

---

## Partie B — Plusieurs fenêtres (#18)

### B.1 Feuille de route

| # | Étape | Contenu |
|---|---|---|
| 1 | **Fenêtres indépendantes** (ce document, plan `…-multi-window-01.md`) | « New Window » et « Open in New Window » ; chaque fenêtre a ses workspaces, se ferme seule (question si des modifications sont en attente) et ferme ses connexions ; une connexion dans une seule fenêtre ; réglages et connexions propagés ; session de toutes les fenêtres ; « Quit » de toutes les fenêtres ; menu macOS. Détails §B.2. |
| 2 | **Déplacer** | « Move to New Window » sur une tuile de la colonne des connexions ouvertes (TablePlus « Move Tab to New Window ») sans reconnexion : le backend change le propriétaire du workspace et passe l'état des onglets à la nouvelle page (sessions SQL et transactions gardées) ; glisser une tuile vers une autre fenêtre ; géométrie des fenêtres (taille, position, écran) enregistrée et restaurée ; `Ctrl+Q` sur Linux et Windows. |
| 3 | **macOS natif** | Fermer la dernière fenêtre ne quitte pas l'app, un clic sur le Dock rouvre une fenêtre (avec l'étape 4 de la distribution) ; le menu Window liste les fenêtres. |

### B.2 Étape 1 : objectifs

#### Ouvrir
- **New Window** : `window.new` (`Mod+Shift+N`) et la palette ouvrent une fenêtre sur l'écran
  des connexions (comme ⌘N de TablePlus), décalée de 32 px par rapport à la fenêtre d'où l'on
  vient, avec la barre de titre et la taille d'interface des réglages.
- **Open in New Window** : dans le menu contextuel d'une connexion de la liste ; la nouvelle
  fenêtre ouvre la connexion (avec les demandes de mot de passe et d'empreinte habituelles,
  dans cette fenêtre).
- **Une connexion n'est ouverte que dans une fenêtre** : l'ouvrir depuis une autre fenêtre
  (liste, palette, workspace restauré) amène au premier plan la fenêtre qui la tient, sur ce
  workspace ; rien ne s'ouvre en double.

#### Chaque fenêtre est indépendante
- Ses workspaces, onglets, volets, barre latérale, panneau de détail, titre
  (`TableMax — <connexion> [PROD]`) et colonne des connexions ouvertes lui sont propres.
- **Fermer une fenêtre** (bouton, raccourci du système) : si des modifications de grille sont
  en attente dans ses onglets, une question « Close this window? » les compte et propose
  « Discard and Close » ou « Cancel » ; puis la session est sauvée, la fenêtre se ferme et le
  backend ferme ses connexions, sessions SQL et tunnels SSH. Une page qui ne répond plus
  n'empêche pas la fermeture (repli de 2 s, inchangé). La même question vaut avec une seule
  fenêtre (corrige le suivi v1 « nothing asks before quitting »).
- Une page rechargée (outil de développement, plantage du webview) ne laisse aucune connexion
  orpheline : le backend ferme celles que la fenêtre tenait.

#### Ce qui est partagé
- **Réglages** : un changement (thème, polices, taille d'interface, raccourcis, taille de page…)
  s'applique tout de suite à toutes les fenêtres. Le choix de barre de titre système reste, pour
  chaque fenêtre, celui de son ouverture (comme aujourd'hui jusqu'au redémarrage).
- **Connexions** : créer, modifier, supprimer ou importer une connexion met à jour la liste de
  toutes les fenêtres.
- Historique et requêtes sauvegardées sont par connexion, donc dans la fenêtre qui la tient.

#### Session et sortie
- Chaque fenêtre enregistre sa session (le document v1 d'aujourd'hui, volets compris).
- **Fermer une fenêtre qui n'est pas la dernière l'oublie** (elle ne reviendra pas), comme un
  navigateur ; **fermer la dernière fenêtre** quitte l'app et la garde.
- **Quit** (palette « Quit TableMax » partout ; ⌘Q et le menu sur macOS) ferme toutes les
  fenêtres en gardant toute la session ; une fenêtre avec des modifications en attente pose sa
  question (« Quit TableMax? ») ; « Cancel » arrête la sortie.
- Au démarrage, **toutes les fenêtres enregistrées reviennent**, chacune avec ses workspaces
  déconnectés ; rien ne se connecte avant qu'on active un workspace (inchangé).
- macOS : menu Window → « New Window » (sans accélérateur, décision 8 de la distribution) ; une
  action du menu va à la dernière fenêtre focalisée.

### B.3 Non-objectifs et anti-objectifs

#### Non-objectifs (étapes 2 et 3)
- Déplacer un workspace vers une autre fenêtre, glisser des tuiles ; enregistrer la taille et la
  position des fenêtres ; `Ctrl+Q` ; Dock macOS (fenêtre fermée ≠ app quittée) ; liste des
  fenêtres dans un menu ; la même connexion dans deux fenêtres.

#### Anti-objectifs (échec même si « ça marche »)
- **Fermer une fenêtre agit sur une autre** (session vidée ou fenêtre fermée par l'événement
  d'une autre).
- **Une connexion reste ouverte** (connexion, session SQL, tunnel SSH) après la fermeture ou le
  rechargement de la fenêtre qui la tenait.
- **Des modifications en attente sont perdues sans question** à la fermeture d'une fenêtre ou à
  la sortie.
- Une fenêtre reçoit plus de permissions Tauri que `core:default`, ou la webview gagne le droit
  de créer des fenêtres.
- Un secret passe d'une fenêtre à l'autre par un événement, un document de session ou un état
  partagé (les secrets restent dans le trousseau ou dans le workspace du backend).
- Une version antérieure ne restaure plus rien après une session écrite par celle-ci (elle doit
  au moins retrouver la première fenêtre).

### B.4 Décisions (prises sans le propriétaire, à contester si besoin)

- **W1. Une fenêtre = une colonne de workspaces, comme aujourd'hui ; « New Window » ouvre
  l'écran des connexions.** Raison : c'est le modèle de TablePlus (« several workspaces can
  share one window ») et celui de l'app actuelle ; aucune notion nouvelle pour l'utilisateur.
- **W2. Une connexion n'est ouverte que dans une fenêtre à la fois.** L'ouvrir ailleurs montre
  la fenêtre qui la tient. Raisons : la restauration et le dédoublonnage du frontend sont par
  connexion ; deux workspaces de la même base avec des modifications en attente sur la même
  table se marcheraient dessus ; la vue partagée (partie A) couvre « deux choses de la même
  base ». Le backend fait respecter la règle (`ErrorKind::OpenInOtherWindow`), parce que chaque
  fenêtre n'a que ses propres stores.
- **W3. Le backend note la fenêtre propriétaire de chaque workspace** (son label) et ferme les
  workspaces d'une fenêtre détruite ; `window_ready`, appelé au chargement de chaque page,
  ferme ceux qu'il tient encore pour ce label (page rechargée). **Pas de contrôle de
  propriétaire à chaque commande** : toutes les fenêtres servent la même page de confiance ; le
  contrôle se limite à l'ouverture (W2) et au nettoyage.
- **W4. Chaque événement nomme sa cible.** Vers une fenêtre : Rust `emit_to(EventTarget::
  webview_window(label), …)` et, côté page, `getCurrentWebviewWindow().listen` (le `listen`
  global de `@tauri-apps/api/event` reçoit tout). Vers toutes : `emit` et un `listen` global
  qui ignore sa propre origine (`origin: label` dans la charge). Règle valable pour tout
  événement à venir (menu, mises à jour).
- **W5. Une porte de fermeture par fenêtre, et une question pour les modifications en
  attente.** La porte devient une table `label → phase` ; la page qui a des modifications en
  attente appelle `window_close_hold` (le repli de 2 s ne ferme plus), pose sa question, puis
  `window_close_confirmed` ou `window_close_cancelled`. Une confirmation n'agit que sur une
  fermeture en cours (corrige M6 de `plan-04-followups.md` : une confirmation à froid ouvrait la
  porte pour de bon). Raison : la perte silencieuse existe déjà avec une fenêtre ; avec
  plusieurs, fermer une fenêtre ferme aussi ses connexions.
- **W6. Un document de session par fenêtre ; la première fenêtre reste dans `session_state`.**
  Nouvelle table `session_windows(position ≥ 1, json, saved_at)` pour les autres, toutes écrites
  dans une transaction à chaque sauvegarde. `session_save` / `session_load` portent sur la
  fenêtre appelante : le frontend ne change pas. Raisons : une version antérieure lit la ligne 1
  et restaure la première fenêtre ; aucune migration du document ; le backend continue de ne
  pas l'interpréter.
- **W7. Fermer une fenêtre qui n'est pas la dernière l'oublie ; la dernière, une sortie
  système (déconnexion, arrêt) et Quit gardent tout.** Raison : c'est le comportement des
  navigateurs, que tout le monde connaît ; sans Quit, fermer ses fenêtres une à une ne garde
  que la dernière. L'oubli se fait à la destruction de la fenêtre, et seulement s'il en reste
  une autre ouverte et qu'aucune sortie n'est en cours : deux fermetures simultanées en gardent
  au moins une.
- **W8. Quit ferme toutes les fenêtres, chacune par sa porte ; « Cancel » dans l'une arrête la
  sortie ; les fenêtres déjà fermées pendant cette sortie restent dans la session.** Raison :
  pas de protocole en deux temps (demander à toutes, puis fermer) ; le cas rare d'une sortie
  annulée à mi-chemin ne perd rien (ces fenêtres reviendront au prochain démarrage). ⌘Q
  (`RunEvent::ExitRequested` sans code) prend le même chemin ; une sortie programmée
  (`exit`, `restart`) n'est jamais retenue (règle de #191 conservée).
- **W9. Capacités : `"windows": ["main", "window-*"]`, permissions `["core:default"]`
  inchangées ; les fenêtres sont créées par Rust (`window_open`), jamais par la webview.**
  Labels `main` puis `window-1`, `window-2`… (compteur du processus). Aucune permission
  `core:webview:allow-create-webview-window` ni `core:window:allow-*`.
- **W10. Les fenêtres se construisent comme `main`** : `WebviewWindowBuilder::from_config` sur
  la config de `main` (généralisation de `main_window_config` de #153) avec un autre label, la
  barre de titre des réglages du moment, la taille d'interface appliquée avant l'affichage ; la
  config macOS de `tauri.macos.conf.json` (#192, feux tricolores) suit par la même voie. Dans
  une commande `async` ou dans `setup` seulement (WebView2 se bloque sinon).
- **W11. macOS : fermer la dernière fenêtre quitte encore l'app** (décision 9 de la
  distribution, à amender : « la dernière fenêtre ») ; « New Window » dans le menu Window, sans
  accélérateur ; `menu-action` va à la dernière fenêtre focalisée (suivie par
  `WindowEvent::Focused`).
- **W12. Raccourci `window.new` = `Mod+Shift+N`.** TablePlus met ⌘N sur « nouvelle fenêtre +
  liste des connexions » ; chez nous `Mod+N` crée une connexion (refonte §5.3, `connection.new`)
  et le reste. `Mod+Shift+N` est libre partout (ni le keymap, ni CodeMirror, ni le menu macOS de
  #191). Pas de raccourci pour Quit hors macOS à l'étape 1 (palette).
- **W13. La géométrie des fenêtres n'est pas enregistrée à l'étape 1** (pas plus que celle de la
  fenêtre principale aujourd'hui) ; les fenêtres restaurées s'ouvrent à la taille par défaut,
  en cascade.

---

## 4. Décisions communes

- **C1. Le volet ou la fenêtre où l'on travaille reçoit tout.** Partie A : le volet focalisé
  (S4, S5) ; partie B : chaque fenêtre a sa page, ses raccourcis, son focus ; les actions venues
  du système (menu macOS) vont à la dernière fenêtre focalisée (W11).
- **C2. Le document de session v1 ne change pas de version.** La partie A ajoute des champs
  facultatifs ; la partie B range un document par fenêtre sans l'ouvrir.
- **C3. Aucune nouvelle dépendance** (crate ou paquet npm) ; aucune permission Tauri nouvelle.
- **C4. Les modifications en attente ne sont jamais perdues sans question** : la partie A ne
  ferme aucun onglet ; la partie B demande avant de fermer une fenêtre ou de quitter.
- **C5. Tout le texte visible en anglais dans `src/lib/strings.ts`** : « Split Pane Right »,
  « Split Pane Down », « Close Split Pane », « Split Right », « Move to Other Pane », « Focus
  Other Pane », « Left pane », « Right pane », « Top pane », « Bottom pane », « Resize panes »,
  « New Window », « Open in New Window », « Quit TableMax », « Close this window? »,
  « Quit TableMax? », « Discard and Close », « Discard and Quit », « Open in another window ».

## 5. Questions ouvertes pour le propriétaire

Les plans ne dépendent d'aucune réponse ; chacune changerait une décision ci-dessus.

1. **Plus de deux volets**, ou des volets de deux connexions (comparer dev et prod) ? (S1, S2)
2. **La même table dans deux onglets** (deux vues filtrées côte à côte) dès l'étape 1 ? (S3)
3. **`F6` sur macOS** demande la touche fn sur un portable ; préférer ⌥⌘] / ⌥⌘[ comme TablePlus
   en déplaçant les alternatives macOS de Data / Structure ? (S8)
4. **Split** : un nouvel onglet SQL (choix actuel), un volet vide, ou l'onglet courant
   déplacé ? (S6)
5. **La même connexion dans deux fenêtres** (TablePlus le permet) ? (W2)
6. **`Ctrl+Q`** pour quitter sur Linux et Windows dès l'étape 1 ? (W12)
7. **macOS** : fermer la dernière fenêtre doit-il garder l'app dans le Dock dès l'étape 1 ? (W11)
8. **Retenir la taille et la position** de chaque fenêtre dès l'étape 1 ? (W13)

## 6. Laissé au constructeur

- Rendu exact du repère du volet focalisé, dans les contraintes de §A.2 (pas seulement la
  couleur ; tokens existants ; aucune couleur nouvelle sans son token).
- Animation (aucune n'est demandée) et curseur du séparateur.
- Position exacte d'une nouvelle fenêtre quand la fenêtre d'origine n'a pas de position
  connue (Wayland ne la donne pas toujours) : laisser le gestionnaire de fenêtres placer.
- Découpage interne de `src-tauri/src/windows.rs` (registre) tant que les fonctions testées du
  plan existent.
