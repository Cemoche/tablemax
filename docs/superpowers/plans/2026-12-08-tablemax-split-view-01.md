# TableMax — Split view étape 1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Séparer un workspace en deux volets, côte à côte ou empilés, chacun avec ses onglets (« Split Pane Right » de TablePlus) : une requête à côté d'une table, deux tables comparées ; le volet focalisé reçoit les raccourcis et les actions de la barre d'outils, le séparateur se règle à la souris et au clavier, la disposition revient au redémarrage, et aucune modification en attente ne se perd.

**Architecture:** Frontend seulement (plus la liste des ids d'actions côté Rust). Le store `workspaces` garde la liste plate des onglets ; un onglet porte son volet (`pane?: 1`, absent = premier volet) et le workspace une `split` (sens, partage, volet focalisé, onglet actif de l'autre volet) ; `activeTabId` reste l'onglet actif du volet focalisé, si bien que la barre d'outils, la pastille, le titre, la barre latérale, la palette et `Mod+S` suivent sans changement. `WorkspaceView` rend un ou deux `PaneView` (barre d'onglets + contenu) séparés par un `SplitSeparator` ; un `PaneContext` dit à `useAction` si le volet est focalisé (tout se tait dans l'autre). Le document de session v1 gagne des champs facultatifs.

**Tech Stack:** rien de nouveau : React 19, Zustand 5, Tailwind 4, Vitest + Testing Library.

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-windowing-design.md`, partie A (§A.2 objectifs, §A.3 non- et anti-objectifs, §A.4 décisions S1 à S14), §3 (ordre : ce plan d'abord) et §4 (décisions communes C1 à C5) · epic #17.

## Global Constraints

- Règles du dépôt : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, couleurs par les tokens, focus ring `focus-visible:focus-ring` / `focus-ring-inset`, `tip()` et `softDisabled()`, aucun `title` natif, raccourcis par `useAction`).
- **Une nouvelle action du keymap** = son entrée dans `src/lib/keymapRegistry.ts`, son libellé dans `strings.keymap`, son id à la fin de `src/lib/keymap-actions.json` **et** de `KEYMAP_ACTION_IDS` (`src-tauri/src/settings.rs`), sa ligne dans la table des raccourcis du `README.md` (`readmeShortcuts.test.ts` le vérifie).
- Aucune commande IPC, aucun changement de `types.ts`, aucune permission Tauri : le seul fichier Rust touché est `settings.rs` (liste des ids, Task 2).
- **Invariants du modèle** (vérifiés après chaque action par la Task 1) :
  - I1 : sans `split`, aucun onglet n'a `pane: 1`.
  - I2 : `activeTabId` (s'il n'est pas nul) est un onglet du volet focalisé ; `split.otherActiveTabId` (s'il n'est pas nul) un onglet de l'autre volet ; un volet qui a des onglets a un onglet actif.
  - I3 : au plus un onglet d'aperçu par volet.
  - I4 : un volet vidé par la fermeture ou le déplacement de son dernier onglet ferme la séparation (seul `splitPane` sans éditeur SQL crée un volet vide).
  - I5 : aucune action sur les volets ne ferme d'onglet, et `pendingChanges`, `gridViews`, `queryRuns`, `chrome` (indexés par id d'onglet) ne sont jamais touchés par elles.
- Un onglet vit dans un seul volet ; une table n'a qu'un onglet par workspace (dédoublonnage de `placeTable` inchangé) ; aucun onglet n'est rendu deux fois.
- Constantes (`stores/workspaces.ts`) : `SPLIT_RATIO_DEFAULT = 0.5`, `SPLIT_RATIO_MIN = 0.2`, `SPLIT_RATIO_MAX = 0.8`, `SPLIT_RATIO_STEP = 0.05` ; tailles minimales d'un volet (CSS) 280 px de large, 160 px de haut.
- Raccourcis par défaut, sur tous les systèmes : `pane.split` `Mod+Shift+D` (portée `global`), `pane.focusNext` `F6`, `pane.focusPrevious` `Shift+F6` (portée `global`).
- Session : `version: 1` inchangée ; un workspace non séparé s'écrit **exactement** comme aujourd'hui ; un `split` invalide est abandonné sans rejeter le document.
- Textes (anglais, `strings.ts`) : « Split Pane Right », « Split Pane Down », « Close Split Pane », « Split Right », « Move to Other Pane », « Focus Other Pane », « Left pane », « Right pane », « Top pane », « Bottom pane », « Resize panes » ; libellés du keymap « Split pane », « Next pane », « Previous pane ».

## Review Focus

1. **Un raccourci agit une seule fois, dans le volet focalisé** : avec deux onglets de table montés, `Mod+I` ajoute une ligne à un seul, `Mod+S` commit l'onglet du volet focalisé → tests `tab_scoped_actions_only_in_focused_pane` (Task 2), `two_table_tabs_add_row_once`, `commit_shortcut_targets_the_focused_pane` (Task 4).
2. **Rien ne se perd** : séparer, fermer la séparation, déplacer un onglet, changer de base gardent les onglets et leurs modifications en attente → tests `close_split_moves_tabs_and_keeps_focus_tab`, `pane_actions_never_touch_per_tab_state`, `split_invariants_hold_after_every_action` (Task 1).
3. **Le bon volet reçoit l'objet ouvert** : barre latérale et palette ouvrent dans le volet focalisé, un objet déjà ouvert dans l'autre volet y est activé, l'aperçu est par volet → tests `open_table_goes_to_focused_pane`, `open_table_open_in_other_pane_focuses_it`, `preview_tab_is_per_pane` (Task 1).
4. **Session compatible dans les deux sens** : document sans séparation identique à aujourd'hui, `split` invalide ignoré, aller-retour complet → tests `snapshot_without_split_is_unchanged`, `invalid_split_is_dropped_not_fatal`, `split_round_trip` (Task 3).
5. **Accessibilité** : séparateur au clavier avec `aria-valuenow`, focus ring, volets nommés, repère du volet focalisé qui n'est pas que la couleur → tests `separator_keyboard_and_aria` (Task 4), `focused_pane_cue_is_not_colour_only` (Task 4).

## Ordre et parallélisme

| Vague | Tâches | Pourquoi |
|---|---|---|
| 1 | Task 1 ∥ Task 2 | Aucun fichier commun : Task 1 = `src/stores/workspaces.ts` et ses tests ; Task 2 = `src/lib/keymap*.{ts,json}`, `src/features/workspace/paneContext.ts`, `strings.ts` (clés `keymap`), `settings.rs`, `README.md`. |
| 2 | Task 3 ∥ Task 4 | Task 3 (après 1) = `src/stores/session.ts` et son test ; Task 4 (après 1 et 2) = `src/features/workspace/*`, `TableDataTab.tsx`, `QueryTab.tsx`, `strings.ts`. |
| 3 | Task 5 | Après 4 : même `TabBar.tsx`, plus `palette/actions.ts`. |
| 4 | Task 6 | Documentation et vérification manuelle, après 3 et 5. |

Avant la Task 1 : #153 mergée (elle modifie `stores/workspaces.ts` et ses tests ; #154 l'est déjà, PR #167). Valeur livrée : après la Task 4, la séparation marche au clavier (`Mod+Shift+D`, `F6`) ; après la Task 5, à la souris et par la palette ; la Task 3 peut arriver avant ou après la Task 5 (sans elle, la disposition ne revient pas au redémarrage, rien ne casse).

---

### Task 1: Volets dans le store des workspaces (sans interface)

**Taille :** M · **Dépend de :** #153 mergée · **Parallèle :** Task 2

**Files:**
- Modify: `src/stores/workspaces.ts`
- Create: `src/stores/workspaces.split.test.ts`
- Test: `src/stores/workspaces.split.test.ts`, `src/stores/workspaces.test.ts` (inchangé, doit rester vert)

**Interfaces:**
- Produces (types) :
  - `export type PaneIndex = 0 | 1;` `export type SplitDirection = "right" | "down";`
  - `export interface SplitLayout { direction: SplitDirection; ratio: number; focused: PaneIndex; otherActiveTabId: string | null }` — `focused` : le volet où l'on travaille, dont l'onglet actif est `Workspace.activeTabId` ; `otherActiveTabId` : l'onglet actif de l'autre volet.
  - `Tab` (les deux variantes) gagne `pane?: 1` ; `Workspace` gagne `split?: SplitLayout | null`.
  - Constantes `SPLIT_RATIO_DEFAULT`, `SPLIT_RATIO_MIN`, `SPLIT_RATIO_MAX`, `SPLIT_RATIO_STEP` (Global Constraints).
- Produces (sélecteurs purs, exportés) : `paneOf(t: Tab): PaneIndex` ; `focusedPane(w: Workspace): PaneIndex` (0 sans séparation) ; `paneTabs(w: Workspace, pane: PaneIndex): Tab[]` (ordre de `tabs`) ; `paneActiveTabId(w: Workspace, pane: PaneIndex): string | null` ; `paneMru(w: Workspace, pane: PaneIndex): string[]` ; `normalizeSplit(w: Workspace): Workspace` (rétablit I1 à I4 sur un workspace venu d'ailleurs : session, tests ; un volet vide ferme la séparation, des actifs incohérents sont repris du MRU du volet).
- Produces (actions du store) :
  - `splitPane(wsId, direction: SplitDirection): void` — sans séparation : crée le volet 1, le focalise, y ouvre un onglet SQL (`openQueryTab`) si `capabilitiesOf(w).sqlEditor`, sinon le laisse vide ; avec séparation : ne change que `direction`.
  - `closeSplit(wsId): void` — les onglets du volet 1 passent à la fin de la liste sans `pane` ; l'onglet actif du volet focalisé reste actif ; `split = null`.
  - `toggleSplit(wsId): void` — `splitPane(wsId, "right")` ou `closeSplit(wsId)`.
  - `focusPane(wsId, pane: PaneIndex): void` — échange `activeTabId` et `otherActiveTabId`, sans toucher au MRU ni à l'historique ; sans effet sans séparation ou sur le volet déjà focalisé.
  - `focusOtherPane(wsId): void`.
  - `moveTabToOtherPane(wsId, tabId): void` — sans séparation : crée la séparation à droite avec cet onglet seul dans le volet 1, focalisé ; avec séparation : l'onglet passe à la fin de l'autre volet, y devient actif, ce volet prend le focus ; refusé (sans effet) pour le seul onglet d'un volet.
  - `setSplitRatio(wsId, ratio: number): void` — borné à `[SPLIT_RATIO_MIN, SPLIT_RATIO_MAX]`, arrondi au centième.
- Changes (sémantique par volet, mêmes signatures) : `visit` (interne) focalise le volet de l'onglet visité ; `openTableTab` place dans le volet focalisé, remplace l'aperçu **de ce volet**, active l'onglet existant où qu'il soit (son volet prend le focus) ; `openQueryTab`, `openSavedQueryTab` (nouvel onglet) dans le volet focalisé ; `closeTab` choisit le suivant dans le MRU **du volet** de l'onglet fermé et ferme la séparation si ce volet se vide ; `closeOtherTabs` ferme les autres onglets **du volet** de l'onglet gardé ; `cycleTab`, `activateTabAt` sur les onglets du volet focalisé ; `navigate` peut changer de volet (un seul historique par workspace) ; `switchDatabase` et `connectInPlace` gardent `split` puis appliquent `normalizeSplit` ; `restoreWorkspaces` applique `normalizeSplit` à chaque workspace reçu.

- [ ] **Step 1: Tests qui échouent** (`workspaces.split.test.ts`, IPC simulé comme dans `workspaces.test.ts`) : `split_right_opens_a_focused_pane_with_a_sql_tab` ; `split_without_sql_editor_opens_an_empty_pane` (capacités documents) ; `split_again_only_changes_direction` ; `focus_pane_swaps_active_tabs` (et ne change ni `mru` ni `nav`) ; `open_table_goes_to_focused_pane` ; `open_table_open_in_other_pane_focuses_it` ; `preview_tab_is_per_pane` (un simple clic avec le volet 1 focalisé ne remplace pas l'aperçu du volet 0) ; `close_last_tab_of_a_pane_ends_the_split` ; `close_split_moves_tabs_and_keeps_focus_tab` (volet 1 focalisé : son onglet actif reste actif, ordre = volet 0 puis volet 1) ; `move_tab_to_other_pane` (avec et sans séparation) ; `move_only_tab_of_pane_is_refused` ; `cycle_goto_and_mru_stay_in_focused_pane` ; `close_others_stays_in_the_pane` ; `navigate_crosses_panes` ; `switch_database_may_end_the_split` (volet 1 ne contenait que des tables) ; `close_workspace_counts_pending_of_both_panes` ; `pane_actions_never_touch_per_tab_state` (espions sur `dropView`, `drop` de `pendingChanges` / `queryRuns`, `dropTableView` : aucun appel pendant split, focus, move, ratio, close split) ; `ratio_is_clamped` ; `normalize_split_repairs_inconsistent_state` (volet vide, actif dans le mauvais volet, `pane: 1` sans `split`, deux aperçus dans un volet) ; `split_invariants_hold_after_every_action` (500 actions tirées avec une graine fixe parmi open table / preview / query / close / move / split / close split / focus / navigate / cycle : I1 à I4 vérifiés après chacune, aucun onglet perdu hors `closeTab`).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/stores/workspaces` → Expected: FAIL sur les nouveaux tests, `workspaces.test.ts` vert.
- [ ] **Step 3: Implémenter.** Un helper interne `show(w, tabId)` (focalise le volet de l'onglet si besoin, puis `visit`) remplace les `visit` directs ; les invariants vivent dans `normalizeSplit`, appelée là où un workspace arrive de l'extérieur, et pas après chaque action (les actions les gardent par construction ; le test de la suite aléatoire le prouve).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; aucun test existant modifié.
- [ ] **Step 5: Commit** — `✨ feat(workspace): two panes in the workspace store (split view model)`

---

### Task 2: Raccourcis par volet — `PaneContext` et actions `pane.*`

**Taille :** S · **Dépend de :** — · **Parallèle :** Task 1

**Files:**
- Create: `src/features/workspace/paneContext.ts`, `src/features/workspace/paneContext.test.tsx`
- Modify: `src/lib/keymap.ts` (`useAction`), `src/lib/keymapRegistry.ts`, `src/lib/keymap-actions.json`, `src/lib/strings.ts` (`strings.keymap`), `src-tauri/src/settings.rs` (`KEYMAP_ACTION_IDS`), `README.md` (table des raccourcis)
- Test: `src/features/workspace/paneContext.test.tsx`, `src/lib/keymap.test.ts`, `src/lib/readmeShortcuts.test.ts` (existant), `src-tauri/src/settings.rs` (test existant contre `keymap-actions.json`)

**Interfaces:**
- Produces : `export const PaneContext = createContext<{ focused: boolean }>({ focused: true })` et `export function usePaneFocused(): boolean` (`paneContext.ts`).
- Changes : `useAction(id, handler, opts)` passe `enabled: (opts?.enabled ?? true) && usePaneFocused()` à `useShortcut` : toute action liée sous un volet non focalisé se tait, quelle que soit sa portée ; hors volet (barre d'outils, `WorkspaceView`, `App`), rien ne change.
- Produces (registre) : `"pane.split": { scope: "global", defaultShortcut: "Mod+Shift+D" }`, `"pane.focusNext": { scope: "global", defaultShortcut: "F6" }`, `"pane.focusPrevious": { scope: "global", defaultShortcut: "Shift+F6" }` ; ids ajoutés à la fin de `keymap-actions.json` et de `KEYMAP_ACTION_IDS` ; libellés « Split pane », « Next pane », « Previous pane ». Liées par la Task 4.

- [ ] **Step 1: Tests qui échouent.** `paneContext.test.tsx` : `tab_scoped_actions_only_in_focused_pane` (deux composants liant `grid.addRow`, l'un sous `PaneContext` `focused: true`, l'autre `false` : `Mod+I` appelle le seul focalisé ; inverser le contexte inverse l'appel) ; `outside_a_pane_actions_bind_as_before` (sans fournisseur, `useAction` agit comme aujourd'hui) ; `caller_enabled_still_wins` (`enabled: false` sous un volet focalisé → rien). `keymap.test.ts` : `pane_actions_have_no_conflict` (les trois nouvelles combinaisons, sur macOS et ailleurs, n'entrent en conflit avec aucune action existante d'une portée qui chevauche `global`) ; `shift_f6_is_valid` (`isValidShortcut("Shift+F6")`). Les tests existants de parité (`settings.rs` contre `keymap-actions.json`, `readmeShortcuts.test.ts`) échouent tant que les listes et le README ne sont pas à jour.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/workspace/paneContext src/lib/keymap src/lib/readmeShortcuts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** README : trois lignes dans la table « Settings and keyboard shortcuts » (où : Workspace ; `Ctrl+Shift+D` / ⌘⇧D, `F6`, `Shift+F6`).
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib settings` → Expected: PASS ; rien de visible dans l'application (les actions ne sont pas encore liées).
- [ ] **Step 5: Commit** — `✨ feat(keymap): pane-aware actions and the split view shortcuts`

---

### Task 3: Disposition des volets dans la session

**Taille :** S · **Dépend de :** Task 1 · **Parallèle :** Task 4

**Files:**
- Modify: `src/stores/session.ts`
- Test: `src/stores/session.test.ts`

**Interfaces:**
- Consumes : `SplitLayout`, `Tab.pane`, `normalizeSplit` (Task 1).
- Produces :
  - `SessionTab` (les deux variantes) gagne `pane?: 1` ; `SessionWorkspace` gagne `split?: { direction: "right" | "down"; ratio: number; focusedPane: 0 | 1; otherActiveTabIndex: number | null }` ; `activeTabIndex` désigne l'onglet actif du volet focalisé (une version antérieure en fait l'onglet actif du volet unique).
  - `snapshot` : n'écrit `pane` et `split` que pour un workspace séparé (sinon JSON identique à aujourd'hui).
  - `parseSnapshot` : `split` absent ou invalide (sens inconnu, `ratio` hors [0, 1] ou non fini, `focusedPane` ni 0 ni 1, index hors bornes) → abandonné, tous les onglets dans le volet 0, le document reste valide ; `pane` autre que `1` → ignoré ; onglets sautés (genre inconnu) : les index de `split` sont recalculés comme `activeTabIndex` aujourd'hui.
  - `restoredWorkspaces` : reconstruit `split` et `pane`, puis `normalizeSplit` ; le MRU restauré met l'actif de chaque volet devant.

- [ ] **Step 1: Tests qui échouent** : `snapshot_without_split_is_unchanged` (JSON d'un workspace non séparé égal, caractère pour caractère, à celui de `main` aujourd'hui, figé dans le test) ; `split_round_trip` (snapshot → JSON → parse → restore : mêmes volets, sens, partage, volet focalisé, actifs) ; `invalid_split_is_dropped_not_fatal` (un cas par champ invalide : un seul volet, onglets et autres workspaces gardés) ; `pane_field_ignored_without_split` ; `restored_split_with_empty_pane_is_dropped` ; `skipped_tab_kinds_keep_split_indices_right` (un onglet de genre inconnu avant l'actif de l'autre volet).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/stores/session` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS ; `session.close.test.ts` inchangé et vert.
- [ ] **Step 5: Commit** — `✨ feat(session): restore the split view layout`

---

### Task 4: Deux volets à l'écran — `PaneView`, séparateur, focus, raccourcis

**Taille :** M · **Dépend de :** Task 1, Task 2 · **Parallèle :** Task 3

**Files:**
- Create: `src/features/workspace/PaneView.tsx`, `src/features/workspace/SplitSeparator.tsx`, `src/features/workspace/SplitSeparator.test.tsx`, `src/features/workspace/WorkspaceView.split.test.tsx`
- Modify: `src/features/workspace/WorkspaceView.tsx` (un ou deux `PaneView`, liaison de `pane.split`, `pane.focusNext`, `pane.focusPrevious`), `src/features/workspace/TabBar.tsx` (prop `pane`, onglets et actif du volet, `aria-controls` du panneau du volet ; bouton de séparation inchangé ici), `src/features/workspace/TabList.tsx`, `src/features/workspace/TabSwitcher.tsx` et `src/features/workspace/tabInfo.ts` (onglets du volet focalisé), `src/features/workspace/tabDom.ts` (`tabPanelDomId(wsId, pane)`), `src/features/workspace/focusActiveTab.ts` (panneau du volet focalisé), `src/features/grid/TableDataTab.tsx` et `src/features/editor/QueryTab.tsx` (panneau de détail seulement si `usePaneFocused()`), `src/lib/strings.ts` (noms des volets, « Resize panes »)
- Test: `src/features/workspace/WorkspaceView.split.test.tsx`, `src/features/workspace/SplitSeparator.test.tsx`, tests existants de `src/features/workspace/` (verts sans changement de comportement hors séparation)

**Interfaces:**
- Consumes : sélecteurs et actions de la Task 1 ; `PaneContext`, actions `pane.*` (Task 2).
- Produces :
  - `PaneView({ workspace, pane })` : `role="group"`, `aria-label` = nom du volet (« Left pane » / « Right pane », « Top pane » / « Bottom pane » ; sans séparation, aucun groupe ni nom ajouté) ; fournit `PaneContext` (`focused = focusedPane(w) === pane`) ; contient `TabBar pane={pane}` et le contenu de `paneActiveTabId(w, pane)` (`<TabContent key=…>`, inchangé) ; `onPointerDownCapture` et `onFocusCapture` → `focusPane(w.id, pane)`. Repère du volet focalisé : capsule de l'onglet actif pleine dans le volet focalisé, en contour dans l'autre (tokens existants), pas seulement une couleur.
  - `SplitSeparator({ direction, ratio, onRatio })` : `role="separator"`, `aria-orientation` (`vertical` pour `right`, `horizontal` pour `down`), `aria-valuenow` (= `round(ratio × 100)`), `aria-valuemin` 20, `aria-valuemax` 80, `aria-label` « Resize panes », `tabIndex={0}`, `outline-none focus-visible:focus-ring` ; glisser (pointer events comme `ResizeEdge`) ; flèches ±`SPLIT_RATIO_STEP` (←/→ ou ↑/↓ selon le sens), `Home` / `End` aux bornes ; double clic → `SPLIT_RATIO_DEFAULT`.
  - `WorkspaceView` : barre latérale inchangée à gauche ; sans séparation, rendu identique à aujourd'hui ; avec séparation, `flex-row` ou `flex-col`, tailles en `flex-basis` selon `ratio`, minimums des Global Constraints ; un seul `TabSwitcher` (volet focalisé) ; `pane.split` → `toggleSplit`, `pane.focusNext` / `pane.focusPrevious` → `focusOtherPane` puis focus dans le contenu du volet (éditeur de l'onglet SQL, sinon le panneau `[data-tab-content]` du volet).

- [ ] **Step 1: Tests qui échouent.** `WorkspaceView.split.test.tsx` (IPC simulé) : `one_pane_renders_as_today` (aucun groupe ni séparateur sans séparation) ; `split_renders_two_panes_with_their_active_tabs` ; `pointer_or_focus_in_a_pane_focuses_it` ; `f6_moves_focus_to_other_pane_and_its_content` (et `Shift+F6`) ; `mod_shift_d_toggles_the_split` (avec une connexion SQL : nouvel onglet SQL à droite, focalisé ; second appui : un seul volet, aucun onglet fermé) ; `two_table_tabs_add_row_once` (deux onglets de table montés, `Mod+I` → une ligne en attente dans l'onglet du volet focalisé seulement) ; `commit_shortcut_targets_the_focused_pane` (`Mod+S` appelle `commit` avec l'onglet du volet focalisé) ; `only_focused_pane_shows_row_details` ; `tab_panel_ids_are_unique_per_pane` ; `focused_pane_cue_is_not_colour_only` (la capsule active du volet non focalisé a une autre classe de forme que celle du volet focalisé, pas seulement une autre couleur) ; `stacked_direction_uses_horizontal_separator`. `SplitSeparator.test.tsx` : `separator_keyboard_and_aria` (flèches ±5, `Home` / `End`, `aria-valuenow` suit, double clic → 50) ; `drag_updates_ratio` (pointerdown / pointermove / pointerup).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/workspace` → Expected: FAIL sur les nouveaux tests.
- [ ] **Step 3: Implémenter.** Les tests existants de `focusRing.test.ts` et `textColor.test.ts` couvrent les nouveaux composants : ajouter le séparateur à leurs listes seulement s'ils l'exigent, sans exception nouvelle.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. La PR donne une liste « Manual check (for a human) » : séparer au clavier, régler au clavier et à la souris, `F6`, `Mod+I` et `Mod+S` dans chaque volet, panneau de détail, thèmes clair et sombre, interface à 130 %.
- [ ] **Step 5: Commit** — `✨ feat(workspace): show two panes side by side or stacked`

---

### Task 5: Entrées — bouton de séparation, menu d'onglet, palette

**Taille :** M · **Dépend de :** Task 4 · **Parallèle :** —

**Files:**
- Modify: `src/features/workspace/TabBar.tsx` (bouton de séparation actif, menu d'onglet), `src/features/palette/actions.ts`, `src/lib/strings.ts`
- Test: `src/features/workspace/TabBar.test.tsx`, `src/features/palette/actions.test.ts`

**Interfaces:**
- Consumes : `toggleSplit`, `splitPane`, `closeSplit`, `focusOtherPane`, `moveTabToOtherPane`, `paneTabs` (Task 1).
- Produces :
  - Bouton de séparation (`Columns2`, aujourd'hui `softDisabled(true)` + `strings.workspace.splitSoon`) : actif, `aria-pressed` = séparé, info-bulle `tip("Split Pane Right" | "Close Split Pane", formatShortcut(useEffectiveShortcut("pane.split")))`, clic → `toggleSplit`. La clé `splitSoon` disparaît de `strings.ts`.
  - Menu d'un onglet : « Split Right » sans séparation, « Move to Other Pane » avec séparation → `moveTabToOtherPane` ; absent quand l'onglet est le seul de son volet.
  - Palette (`palette/actions.ts`) : sans séparation « Split Pane Right » (`pane.split`, avec son raccourci) et « Split Pane Down » ; avec séparation « Close Split Pane », « Focus Other Pane » (`pane.focusNext`), « Move Tab to Other Pane » (onglet actif, si son volet en a un autre), et « Split Pane Down » / « Split Pane Right » pour changer de sens. Aucune de ces actions sans workspace affiché.

- [ ] **Step 1: Tests qui échouent.** `TabBar.test.tsx` : `split_button_toggles_and_shows_shortcut` (info-bulle avec le raccourci effectif, `aria-pressed`, clic deux fois) ; `tab_menu_split_right_moves_the_tab` ; `tab_menu_move_to_other_pane_hidden_for_only_tab` ; `split_button_has_focus_ring` (via la règle existante). `actions.test.ts` : `palette_split_actions_follow_state` (les actions listées selon séparé ou non, chacune appelant l'action du store attendue) ; `palette_split_actions_need_a_workspace`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/workspace/TabBar src/features/palette` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. Liste « Manual check (for a human) » dans la PR : bouton, menu d'onglet au clavier (`Shift+F10`), palette.
- [ ] **Step 5: Commit** — `✨ feat(workspace): split button, tab menu and palette entries for panes`

---

### Task 6: Documentation et vérification manuelle

**Taille :** S · **Dépend de :** Task 3, Task 5 · **Parallèle :** —

**Files:**
- Create: `docs/notes/split-view-01-manual-check.md`
- Modify: `README.md` (paragraphe « Split view » de la section sur les onglets), `docs/superpowers/specs/2026-10-19-tablemax-ui-redesign-design.md` (amendement daté : le bouton de séparation de §2.3 est actif, volets de #17), `docs/superpowers/specs/2026-10-16-tablemax-design.md` (§3 : split view faite à l'étape 1, renvoi vers la spec de fenêtrage)
- Test: `src/lib/readmeShortcuts.test.ts` (existant)

**Interfaces:**
- Produces : `split-view-01-manual-check.md`, liste à cocher pour un humain (Linux, Wayland) : séparer par le bouton, `Ctrl+Shift+D` et la palette ; empiler ; régler le partage à la souris, au clavier, double clic ; `F6` / `Shift+F6` ; ouvrir une table depuis la barre latérale dans chaque volet (aperçu par volet) ; table déjà ouverte dans l'autre volet ; `Ctrl+I`, `Ctrl+S`, Discard / Preview / Commit de la barre d'outils dans chaque volet ; fermer la séparation avec des modifications en attente (rien perdu) ; changer de base (PostgreSQL) avec un volet de tables ; redémarrer (disposition revenue) ; ouvrir la même session avec la version précédente (tous les onglets dans un volet) ; panneau de détail ; thèmes ; interface 90 % et 130 % ; lecteur d'écran (noms des volets, séparateur).

- [ ] **Step 1: Écrire** le README, la liste et les amendements.
- [ ] **Step 2: Vérifier** — Run: `pnpm test src/lib/readmeShortcuts && bash scripts/check-no-secrets.sh` → Expected: PASS.
- [ ] **Step 3: Commit** — `📝 docs(workspace): split view in the README, manual check list, spec amendments`
