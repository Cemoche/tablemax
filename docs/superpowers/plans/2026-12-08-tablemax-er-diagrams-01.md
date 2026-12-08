# TableMax — ER diagrams étape 1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ouvrir, dans un onglet, le diagramme entité-relation d'un schéma PostgreSQL, MySQL, MariaDB ou SQLite (tables, colonnes, clés primaires, clés étrangères, cardinalités), lu en une fois et annulable, disposé automatiquement, fluide avec plus de 300 tables ; le parcourir à la souris et au clavier, retrouver une table, n'afficher qu'elle et ses voisines, ouvrir ses données, retrouver ses positions, l'exporter en PNG ou SVG — sans aucune écriture en base ni permission Tauri ajoutée.

**Architecture:** Backend : une lecture groupée `Session::schema_graph` (nombre fixe de requêtes du catalogue par moteur) assemblée par `driver/graph.rs`, exécutée par le `SessionManager` comme le lot d'une **session SQL dédiée** que l'onglet ouvre le temps de la lecture (annulable par `sql_cancel`) ; une commande d'export à corps brut qui réutilise la boîte d'enregistrement et le fichier partiel du socle `transfer` de l'import / export. Frontend : `src/features/diagram/` — modèle pur (`model.ts`), mise en page en couches maison dans un Web Worker (`layout.ts`), scène, vue et dessin canvas 2D avec niveaux de détail et culling (`scene.ts`, `viewport.ts`, `draw.ts`), onglet `kind: "diagram"` (store `workspaces`, restauration de session), panneau « Tables » accessible, positions dans `localStorage` (`src/stores/diagramLayouts.ts`), export SVG / PNG.

**Tech Stack:** aucune dépendance nouvelle. Canvas 2D, Web Worker de Vite (`new Worker(new URL("./layout.worker.ts", import.meta.url), { type: "module" })`), corps brut des commandes Tauri 2 (`tauri::ipc::Request`, `InvokeBody::Raw`, en-têtes), `tauri-plugin-dialog` côté Rust par `transfer::dialog` (import / export, Task 1).

**Spec:** `docs/superpowers/specs/2026-12-08-tablemax-er-diagrams-design.md` (§3 objectifs, §4 non- et anti-objectifs, §5 le comment, §6 décisions, §7 relations) · epic #9.

## Global Constraints

- Tout ce qui précède reste valable : `CLAUDE.md`, `src/CLAUDE.md`, `src-tauri/CLAUDE.md` (chaînes dans `src/lib/strings.ts`, couleurs par jetons, anneau de focus, `tip()`, `softDisabled`, I/O asynchrones et annulables, `AppResult`, une commande = `commands.rs` + `lib.rs` + `ipc.ts` + `types.ts` + `types.shape.test.ts`).
- **Lecture seule** : `schema_graph` n'exécute que des lectures du catalogue (`pg_catalog`, `information_schema`, `sqlite_schema` et pragmas) ; aucune entrée d'historique, aucune confirmation du safe mode ; aucune autre commande ne parle à la base.
- **Session dédiée** : l'onglet ouvre une session par lecture (`sqlSessionOpen(workspaceId)`), appelle `schemaGraph(sessionId, schema)`, la ferme toujours (`sqlSessionClose`), même après une erreur ou une annulation. Annuler = `sqlCancel(sessionId)` puis fermer. Jamais la connexion de navigation (`browse`).
- **Requêtes en nombre fixe** : PostgreSQL et MySQL / MariaDB exactement 4 requêtes (existence + nombre de tables, colonnes, clés uniques, clés étrangères), quel que soit le nombre de tables ; SQLite deux appels bloquants (`with_conn`) : vérification et compte, puis lecture table par table. Le plafond `graph::max_graph_tables()` (2 000) est vérifié **avant** de lire les colonnes.
- **Périmètre du graphe** : tables seulement (ni vues, ni vues matérialisées) ; PostgreSQL : partitions repliées dans leur table (`NOT relispartition`, contraintes propres seulement comme `PG_OWN_CONSTRAINT`) ; références hors du schéma gardées telles quelles (fantômes côté interface) ; références entrantes d'autres schémas non lues.
- **Jamais de gel** : mise en page dans un Web Worker (fichier du bundle, même origine, jamais `?worker&inline` ni `blob:` ; CSP de `tauri.conf.json` inchangée), abandonnée quand le graphe change ou que l'onglet se ferme ; dessin seulement quand quelque chose a changé (`requestAnimationFrame`), seulement des tables et liens qui touchent la vue, niveaux de détail `lodFor(zoom)` : `detail` ≥ 0,5, `names` ≥ 0,2, sinon `boxes` ; aucune mise à jour React par image ; export PNG dessiné par morceaux de 100 tables par image.
- **Métriques communes** (`src/features/diagram/metrics.ts`) : ligne 20, en-tête 28, largeur de boîte 160 à 360, marge 10, 40 lignes de colonnes au plus (`MAX_ROWS`) plus les colonnes de clé suivantes, zoom 0,1 à 2.
- **Couleurs** : jetons seulement ; nouveaux `--diagram-line` (≥ 3:1 sur `--content` et `--grid-head`) et `--diagram-match` (texte `--text` ≥ 4,5:1 dessus), clair et sombre, avec leur ligne `--color-*` dans `src/index.css` et leurs paires dans `src/styles/tokens.test.ts` ; liens actifs `--accent-control` ; anneau de focus du canvas par `drawFocusInnerBand` (`src/features/grid/gridTheme.ts`).
- **Clavier** : touches de widget fixes de la zone du diagramme (flèches, `Home`, `End`, `Enter`, `Space`, `Shift` + flèches, `+`, `=`, `-`, `0`, `Escape`, lettres), aucune avec `Ctrl`, `Alt` ou `Meta` ; aucune action nouvelle dans le registre des raccourcis ; le rechargement passe par `workspace.reload` (bouton Reload de la barre d'outils, `Ctrl+R`).
- **Positions** : `localStorage` clé `tablemax.diagramLayouts`, `{ v: 1, layouts: [[clé, entrée], …] }`, clé = `connectionId` + base + schéma, 50 entrées au plus, écriture 400 ms après le dernier changement et à `pagehide`, contrôle de forme à la lecture, stockage indisponible = rien d'enregistré ; `positions` écrit seulement après un déplacement par l'utilisateur ; la vue « Neighbours » n'enregistre rien.
- **Export** : seule la commande `diagram_export_save` écrit un fichier ; elle ne reçoit aucun chemin (boîte ouverte par Rust, `transfer::dialog::pick_save`), vérifie le contenu (signature PNG ; SVG en UTF-8 dont la racine est `<svg`), refuse au-delà de 256 Mio, écrit par fichier partiel renommé (`transfer::file`). `src-tauri/capabilities/default.json` reste `["core:default"]`. SVG produit : ni `<script`, ni `href`, ni `foreignObject`, ni `@import`, ni `url(` ; textes échappés, caractères de contrôle remplacés par U+FFFD.
- **Capacité `diagrams`** : vraie pour les drivers SQL dans `driver::capabilities`, mais `workspace_capabilities` ne l'allume qu'avec `TABLEMAX_EXPERIMENTAL=diagrams` jusqu'à la Task 15 ; toute entrée de l'interface (palette, barre latérale) en dépend ; MongoDB toujours faux.
- **Chaînes** : la Task 1 crée `strings.diagram` avec un sous-objet par tâche (`scene` Task 7, `tab` Task 8, `canvas` Task 9, `layout` Task 10, `panel` Task 11, `keyboard` Task 12, `export` Task 14), chacun précédé d'un commentaire `// Task N` ; chaque tâche n'ajoute des clés que dans le sien (plus les clés hors bloc que sa section nomme).
- Moteurs testés : PostgreSQL 16, MySQL 8.4, MariaDB 11.4 (pile de test existante), SQLite embarqué (fichiers temporaires). Les tests d'intégration bouclent sur toutes les URLs et créent leur propre schéma (`common::unique_schema`).

## Review Focus

1. **Clés étrangères justes sur les schémas piégeux** : clé composée dans le désordre, auto-référence, référence vers un autre schéma, partitions PostgreSQL, référence écrite à une autre casse (MySQL `lower_case_table_names`, SQLite), cible implicite SQLite, clé unique 1:1 → tests `refs_resolve_ignoring_case_only_when_exact_is_missing`, `implicit_ref_columns_take_the_primary_key` (Task 1), `composite_fk_keeps_column_order`, `partitions_are_folded_into_their_parent`, `cross_schema_link_names_the_other_schema` (Task 2), `cross_database_link` (Task 3), `implicit_target_uses_parent_primary_key`, `reference_in_another_case_resolves` (Task 4), `cardinality_from_unique_keys_and_nullability` (Task 5).
2. **Pas de N + 1, plafond respecté** : `reads_three_hundred_tables` (Tasks 2, 3), `cap_is_checked_before_reading_columns` (Tasks 2, 3, 4).
3. **Annulation et isolation** : la lecture s'annule par `sql_cancel`, refuse un lot concurrent, ne passe pas par `browse`, la session se ferme dans tous les cas → `schema_graph_is_cancelled_through_cancel`, `schema_graph_runs_as_the_session_batch` (Task 1), `cancel_sends_sql_cancel_then_closes`, `unmount_during_open_closes_the_late_session` (Task 8), `abort_rejects_and_terminates_the_worker` (Task 6), `layout_is_aborted_when_the_graph_changes` (Task 9).
4. **Fluidité à 300+ tables** : `offscreen_tables_are_not_drawn`, `column_text_only_at_detail_lod` (Task 7), `large_schema_layout_is_bounded` (Task 6), `redraws_only_when_dirty` (Task 9), `draws_in_chunks_and_reports_progress` (Task 14).
5. **Export sûr** : `png_requires_the_png_signature`, `svg_requires_utf8_and_an_svg_root`, `name_header_is_percent_decoded_and_sanitized`, `write_whole_replaces_only_at_rename_and_cleans_up`, `capabilities_stay_core_default` (Task 13), `escapes_names_and_strips_control_chars`, `has_no_script_link_or_foreign_object` (Task 14).
6. **Accessibilité** : tout se lit sans le canvas, tout se fait au clavier, les annonces suivent le focus → `details_show_columns_and_relations`, `lists_every_table_virtualized_with_setsize` (Task 11), `arrows_move_focus_and_announce`, `canvas_is_hidden_from_assistive_tech`, `keys_with_ctrl_or_alt_are_left_to_global_shortcuts` (Task 12), contrastes des jetons (Task 7).
7. **Positions robustes** : `broken_storage_gives_defaults`, `new_tables_are_placed_without_overlap_and_announced`, `dropped_tables_are_forgotten` (Task 10), `neighbours_positions_are_not_saved` (Task 11).

## Ordre et parallélisme

| Vague | Tâches (en parallèle dans une vague) | Fichiers propres à chacune |
|---|---|---|
| 1 | **1** ∥ **6** | Task 1 : `driver/graph.rs`, `driver/mod.rs`, `manager.rs`, `commands.rs`, `lib.rs`, `types.ts`, `ipc.ts`, `workspaces.ts`, `strings.ts`, `diagram/types.ts`, `diagram/metrics.ts` · Task 6 : `diagram/layout*.ts`, `diagram/runLayout*.ts` |
| 2 | **2** ∥ **3** ∥ **4** ∥ **5** ∥ **7** ∥ **8** (∥ **13** dès que la Task 1 de l'import / export est mergée) | `postgres.rs` + `tests/schema_graph_pg.rs` · `mysql.rs` + `tests/schema_graph_mysql.rs` · `sqlite.rs` + `tests/schema_graph_sqlite.rs` · `diagram/model.ts` · `diagram/{viewport,scene,draw,diagramTheme,recordingContext}.ts` + jetons · onglet (`workspaces.ts`, `session.ts`, `WorkspaceView.tsx`, `AppToolbar.tsx`, `palette/actions.ts`, `DiagramTab.tsx`, `useSchemaGraph.ts`) · `transfer/{dialog,file,image}.rs`, `commands.rs`, `lib.rs`, `types.ts`, `ipc.ts` |
| 3 | **9** | `DiagramCanvas.tsx`, `DiagramToolbar.tsx`, `useDiagramLayout.ts`, `measureText.ts`, `stores/diagramViews.ts` |
| 4 | **10** | `stores/diagramLayouts.ts` + retouches de l'onglet |
| 5 | **11** | `DiagramPanel.tsx`, `FindField.tsx`, `ObjectSidebar.tsx`, `palette/actions.ts` |
| 6 | **12** ∥ **14** | Task 12 : `DiagramCanvas.tsx`, `spatialNav.ts` · Task 14 : `svg.ts`, `png.ts`, `ExportMenu.tsx`, `DiagramToolbar.tsx`, `DiagramTab.tsx` |
| 7 | **15** | `manager.rs`, `workspaces.ts`, documentation |

Séquentiel strict : 1 → 2, 3, 4, 5, 7, 8, 13 ; 5, 6, 7, 8 → 9 → 10 → 11 → 12 ; 11, 13 → 14 ; 2, 3, 4, 12, 14 → 15. Dépendance externe : **Task 1 du plan import / export** (`2026-12-08-tablemax-import-export-01.md`, PR #165) → Task 13 ; si elle n'est pas mergée, la Task 13 attend (elle ne recrée pas `transfer::dialog` ni `transfer::file`). Les sous-blocs de `strings.diagram` (Global Constraints) permettent aux Tasks 7 et 8, puis 12 et 14, de toucher `strings.ts` en même temps.

---

### Task 1: Contrat du graphe de schéma (types, lecture sur session dédiée, capacité, IPC)

**Dépend de :** — · **Taille :** M · **En parallèle de :** Task 6

**Files:**
- Create: `src-tauri/src/driver/graph.rs`, `src/features/diagram/types.ts`, `src/features/diagram/metrics.ts`
- Modify: `src-tauri/src/driver/mod.rs` (`pub mod graph;`, `Session::schema_graph` par défaut, `Capabilities.diagrams`), `src-tauri/src/manager.rs` (`read_on_session`, `schema_graph`, `diagrams_on`, `workspace_capabilities`), `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`, `src/stores/workspaces.ts` (`sqlCapabilities`, `documentCapabilities`), `src/stores/workspaces.test.ts`, `src/lib/strings.ts` (bloc `diagram` et ses sous-objets vides)
- Test: `src-tauri/src/driver/graph.rs` (tests), `src-tauri/src/driver/mod.rs` (`capabilities_per_kind`), `src-tauri/src/manager.rs` (tests), `src/lib/types.shape.test.ts`, `src/stores/workspaces.test.ts`

**Interfaces:**
- Produces (Rust, `driver/graph.rs`, serde `camelCase`) :
  - `pub const MAX_GRAPH_TABLES: usize = 2000;` `pub fn max_graph_tables() -> usize` (une valeur de remplacement **par fil** si posée, sinon la constante) et `#[doc(hidden)] pub fn set_max_graph_tables_for_this_thread(n: Option<usize>)` (les tests `#[tokio::test]` tournent sur un seul fil).
  - `pub struct GraphColumn { pub name: String, pub type_name: String, pub nullable: bool }` ;
  - `pub struct GraphTable { pub name: String, pub columns: Vec<GraphColumn> /* ordre de définition */, pub primary_key: Vec<String>, pub unique_keys: Vec<Vec<String>> }` ;
  - `pub struct GraphLink { pub name: String, pub table: String, pub columns: Vec<String>, pub ref_schema: Option<String>, pub ref_table: String, pub ref_columns: Vec<String>, pub on_update: String, pub on_delete: String }` ;
  - `#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")] pub enum GraphNote { ColumnsUnreadable { table: String, message: String } }` ;
  - `pub struct SchemaGraph { pub schema: String /* résolu : public, base courante, main */, pub tables: Vec<GraphTable>, pub links: Vec<GraphLink>, pub notes: Vec<GraphNote> }` ;
  - `pub fn check_table_count(schema: &str, n: u64) -> AppResult<()>` (`Invalid`, « schema <s> has <n> tables; diagrams show up to <max> ») ; `pub fn schema_not_found(schema: &str) -> AppError` (`NotFound`, « schema <s> not found ») ;
  - `pub struct GraphBuilder` : `new(schema: impl Into<String>, fold_case: bool)`, `table(&mut self, name: &str)`, `column(&mut self, table: &str, c: GraphColumn)` (ordre d'appel = ordre de définition), `key(&mut self, table: &str, primary: bool, columns: Vec<String>)`, `link(&mut self, l: GraphLink)`, `note(&mut self, n: GraphNote)`, `finish(self) -> SchemaGraph`. `finish` : tables triées par nom (ordre des octets, comme `catalog`) ; une clé qui nomme une colonne inconnue est écartée, les doublons aussi ; un lien d'une table inconnue est écarté ; `ref_columns` vide (SQLite `REFERENCES p`) → clé primaire de `p` si `p` est dans le graphe ; quand `ref_schema` est le schéma lu (ou `None`) et que `ref_table` n'existe pas sous ce nom exact, `fold_case` relie à la table de même nom en ASCII sans casse (et réécrit `ref_table`) ; nom vide → `<table>_<colonnes>_fkey` ; liens triés par (table, nom).
- Produces (Rust, `driver/mod.rs`) : dans `Session`, `async fn schema_graph(&self, schema: Option<&str>) -> AppResult<SchemaGraph> { Err(not_supported()) }` (les sessions factices n'ont rien à changer ; `None` = schéma par défaut du moteur) ; `Capabilities` gagne `pub diagrams: bool` (sur sa propre ligne), vrai pour PostgreSQL, MySQL, MariaDB, SQLite, faux pour MongoDB.
- Produces (manager) :
  - `async fn read_on_session<T, F, Fut>(&self, session_id: &str, read: F) -> AppResult<T>` où `F: FnOnce(Arc<dyn Session>) -> Fut` : installe un `BatchCtl` comme `execute_batch` (un lot déjà en cours → `Invalid` « a query is already running »), marque `in_statement` pendant l'appel pour que `cancel(session_id)` renvoie l'annulation du driver, libère par `EndBatch` ; une erreur reçue après une demande d'annulation devient `Cancelled`. Si la Task 3 de la liste des process (#172) a déjà livré un utilitaire équivalent, le réutiliser au lieu d'en créer un second.
  - `pub async fn schema_graph(&self, session_id: &str, schema: Option<&str>) -> AppResult<SchemaGraph>` = `read_on_session(|s| s.schema_graph(schema))` ; session inconnue → `NotFound`.
  - `fn diagrams_on(kind: DriverKind, experimental: Option<&str>) -> bool` (= `capabilities(kind).diagrams && flags::experimental_in(experimental, "diagrams")`) ; `workspace_capabilities` pose `diagrams: diagrams_on(cfg.kind, env)` avec la variable `TABLEMAX_EXPERIMENTAL`.
- Produces (commande) : `schema_graph(session_id: String, schema: Option<String>) -> SchemaGraph`, dans `generate_handler!`.
- Produces (TS) : `GraphColumn`, `GraphTable`, `GraphLink`, `GraphNote`, `SchemaGraph`, `Capabilities.diagrams` dans `types.ts` ; `ipc.schemaGraph(sessionId: string, schema: string | null)` ; `sqlCapabilities` et `documentCapabilities` : `diagrams: false`.
- Produces (`src/features/diagram/types.ts`) : `Point { x; y }`, `Size { w; h }`, `Rect { x; y; w; h }`, `Viewport { x; y; zoom }` (point du monde en haut à gauche de l'écran, échelle) ; `DiagramRow { name; type; pk; fk; nullable }` ; `NodeKind = "table" | "external" | "missing"` ; `DiagramNode { id; kind; schema: string; name; rows: DiagramRow[]; moreRows: number }` (id : nom de la table, `ext:<schéma>.<nom>` pour une table d'un autre schéma, `missing:<nom>` pour une cible absente) ; `DiagramEdge { id; name; from; fromRow: string | null; to; toRow: string | null; columns: string[]; refColumns: string[]; childOne: boolean; optional: boolean; self: boolean; onUpdate; onDelete }` (`from` = table qui référence) ; `DiagramModel { schema: string; nodes: DiagramNode[]; edges: DiagramEdge[] }`.
- Produces (`metrics.ts`) : `ROW_H = 20`, `HEADER_H = 28`, `MIN_W = 160`, `MAX_W = 360`, `PAD_X = 10`, `MAX_ROWS = 40`, `MIN_ZOOM = 0.1`, `MAX_ZOOM = 2`.

- [ ] **Step 1: Tests qui échouent.** Rust (`graph.rs`) : `builder_keeps_definition_order_and_sorts_tables` ; `keys_with_unknown_columns_are_dropped` (partie en expression) ; `implicit_ref_columns_take_the_primary_key` ; `refs_resolve_ignoring_case_only_when_exact_is_missing` (`Orders` et `orders` tous deux présents : le nom exact gagne ; seul `Orders` présent : relié avec `fold_case`, laissé tel quel sans) ; `links_of_unknown_tables_are_dropped_and_names_filled` ; `table_count_cap` (`check_table_count` à 2 000 et 2 001, puis avec un remplacement par fil) ; `graph_serde_shape` (`{"schema":"public","tables":[{"name":"t","columns":[{"name":"id","typeName":"int","nullable":false}],"primaryKey":["id"],"uniqueKeys":[]}],"links":[…],"notes":[{"kind":"columnsUnreadable","table":"vt","message":"…"}]}`). `mod.rs` : `capabilities_per_kind` (`diagrams` vrai pour les quatre drivers SQL, faux pour MongoDB). Manager (session factice dont `schema_graph` attend son `Canceller`, sur le modèle de `StubbornSession`) : `schema_graph_runs_as_the_session_batch` (pendant la lecture, `execute_batch` sur la même session → `Invalid` « a query is already running ») ; `schema_graph_is_cancelled_through_cancel` (`cancel(session_id)` → la lecture finit en `Cancelled`, une seconde lecture réussit ensuite) ; `stub_sessions_do_not_draw_diagrams` (implémentation par défaut → `Invalid`) ; `unknown_session_is_not_found` ; `diagrams_capability_needs_the_flag` (`diagrams_on(Postgres, Some("diagrams"))` vrai, `None` faux, `Some("mongodb")` faux, MongoDB toujours faux). TS : formes de `SchemaGraph` et `Capabilities.diagrams` dans `types.shape.test.ts` ; `sqlCapabilities("postgres").diagrams === false` dans `workspaces.test.ts`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib graph manager && pnpm test src/lib/types.shape.test.ts src/stores/workspaces.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Le bloc `strings.diagram` contient les sous-objets vides `scene`, `tab`, `canvas`, `layout`, `panel`, `keyboard`, `export`, chacun précédé de `// Task N`.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS, aucun test existant modifié hors formes et capacités.
- [ ] **Step 5: Commit** — `✨ feat(diagram): schema graph contract, read on a dedicated session, diagrams capability`

---

### Task 2: PostgreSQL — lecture groupée du graphe

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 3, 4, 5, 7, 8, 13

**Files:**
- Modify: `src-tauri/src/driver/postgres.rs`
- Create: `src-tauri/tests/schema_graph_pg.rs`

**Interfaces:**
- Consumes : `GraphBuilder`, `check_table_count`, `schema_not_found`, `SchemaGraph` (Task 1).
- Produces : `PgSession::schema_graph` sous `gate.read()`, `GraphBuilder::new(schema, false)`, schéma par défaut `public`, exactement 4 requêtes paramétrées par le nom du schéma :
  1. existence et nombre : `SELECT (SELECT count(*) FROM pg_class c WHERE c.relnamespace = n.oid AND c.relkind IN ('r','p') AND NOT c.relispartition) FROM pg_namespace n WHERE n.nspname = $1` (aucune ligne → `schema_not_found`), puis `check_table_count` ;
  2. tables et colonnes : `pg_class` `LEFT JOIN pg_attribute` (`attnum > 0`, `NOT attisdropped`), `format_type(atttypid, atttypmod)`, `attnotnull`, ordre `relname, attnum` (une table sans colonne arrive en une ligne sans colonne) ;
  3. clés : `pg_index` `indisunique AND indisvalid AND indpred IS NULL`, colonnes de `indkey[0 : indnkeyatts-1]` dans l'ordre, index écarté s'il a une partie en expression (`attnum = 0`), `indisprimary` ;
  4. clés étrangères : `pg_constraint contype = 'f'` des tables du schéma hors partitions, contraintes propres (`PG_OWN_CONSTRAINT`), colonnes par `unnest(conkey / confkey) WITH ORDINALITY`, `rn.nspname` et `rc.relname` de la table référencée, actions par `pg_action`.

- [ ] **Step 1: Tests qui échouent** (`tests/schema_graph_pg.rs`, un schéma `unique_schema()` par test, supprimé par un garde `Drop` comme `tests/catalog.rs`) : `reads_tables_columns_keys_and_links` (boutique : `customers`, `products`, `orders(customer_id NOT NULL)`, `order_items` à clé primaire `(order_id, product_id)` et deux clés étrangères, `addresses(customer_id UNIQUE, NULL)`, `employees(manager_id)` auto-référencée, une vue `paid_orders` absente du graphe ; colonnes dans l'ordre, types `format_type`, nullabilité, clés uniques) ; `composite_fk_keeps_column_order` (`FOREIGN KEY (b, a) REFERENCES p (y, x)`) ; `cross_schema_link_names_the_other_schema` ; `partitions_are_folded_into_their_parent` (table `events` partitionnée en deux partitions, clé étrangère de `events` vers `customers` et de `event_notes` vers `events` : ni partition dans `tables`, exactement ces deux liens) ; `unique_index_counts_but_partial_and_expression_do_not` ; `odd_names` (`"we""ird"`, `"Ünï code <&>"`) ; `empty_schema_gives_an_empty_graph` ; `unknown_schema_is_not_found` ; `default_schema_is_public` ; `cap_is_checked_before_reading_columns` (remplacement par fil à 3, quatre tables → `Invalid` qui cite 4) ; `reads_three_hundred_tables` (300 tables en chaîne créées par un bloc `DO`, 299 liens, en moins de 10 s).
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test schema_graph_pg` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(diagram): PostgreSQL schema graph in four catalog queries`

---

### Task 3: MySQL / MariaDB — lecture groupée du graphe

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 2, 4, 5, 7, 8, 13

**Files:**
- Modify: `src-tauri/src/driver/mysql.rs`
- Create: `src-tauri/tests/schema_graph_mysql.rs`

**Interfaces:**
- Consumes : Task 1.
- Produces : `MySession::schema_graph`, `GraphBuilder::new(db, true)` (le serveur peut stocker les noms référencés à une autre casse), base par défaut = `schema_or_current`, exactement 4 requêtes, chacune filtrée par `TABLE_SCHEMA = ?` **et** la comparaison `BINARY` de `catalog`, valeurs lues avec les `CAST(… AS CHAR)` du driver :
  1. `SCHEMATA` (absente → `schema_not_found`) et nombre de `TABLES` `TABLE_TYPE = 'BASE TABLE'`, puis `check_table_count` ;
  2. `TABLES` `LEFT JOIN COLUMNS` (`COLUMN_TYPE`, `IS_NULLABLE`), ordre `BINARY TABLE_NAME, ORDINAL_POSITION`, tables de base seulement ;
  3. `STATISTICS` `NON_UNIQUE = 0` ordre `TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX` (`INDEX_NAME = 'PRIMARY'` = clé primaire ; une partie sans `COLUMN_NAME` — index fonctionnel MySQL 8 — écarte la clé ; une partie à préfixe compte) ;
  4. `KEY_COLUMN_USAGE` ⋈ `REFERENTIAL_CONSTRAINTS` (même jointure que `foreign_keys_of`), `REFERENCED_TABLE_NAME IS NOT NULL`, ordre `TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION`.

- [ ] **Step 1: Tests qui échouent** (`tests/schema_graph_mysql.rs`, sur MySQL 8.4 et MariaDB 11.4, une base `unique_schema()` par test) : `reads_tables_columns_keys_and_links` (même boutique que la Task 2, vue absente) ; `composite_fk_keeps_column_order` ; `cross_database_link` (`ref_schema` = l'autre base) ; `functional_unique_index_is_not_a_key_prefix_one_is` (partie fonctionnelle sur MySQL seulement ; préfixe sur les deux) ; `odd_names` (backquotes, espaces, Unicode) ; `unknown_database_is_not_found` ; `default_is_the_current_database` ; `cap_is_checked_before_reading_columns` ; `reads_three_hundred_tables` (moins de 10 s).
- [ ] **Step 2: Vérifier l'échec** — Run: `eval "$(scripts/test-dbs.sh env)" && cargo test --manifest-path src-tauri/Cargo.toml --test schema_graph_mysql` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(diagram): MySQL and MariaDB schema graph in four catalog queries`

---

### Task 4: SQLite — lecture du graphe, et parcours complet par le manager

**Dépend de :** Task 1 · **Taille :** S · **En parallèle de :** Tasks 2, 3, 5, 7, 8, 13

**Files:**
- Modify: `src-tauri/src/driver/sqlite.rs`
- Create: `src-tauri/tests/schema_graph_sqlite.rs`

**Interfaces:**
- Consumes : Task 1 (`read_on_session`, `SessionManager::schema_graph`).
- Produces : `SqliteSession::schema_graph`, schéma par défaut `main`, `GraphBuilder::new(schema, true)` (identifiants sans casse en ASCII) : un premier appel `with_conn` vérifie le schéma (`PRAGMA database_list`, absent → `schema_not_found`) et compte les tables (`type = 'table'`, sans `sqlite_%`), `check_table_count` côté async ; un second appel `with_conn` lit par table `pragma_table_info` (`pk` > 0 dans l'ordre de `pk` = clé primaire, `notnull`), `pragma_index_list` (`unique = 1`, `partial = 0`) + `pragma_index_info` (une partie d'expression écarte la clé), `pragma_foreign_key_list` (groupée par `id`, ordre `seq`, `to` NULL laissé vide pour l'assembleur) ; une table dont la lecture échoue (module de table virtuelle absent) est déclarée sans colonnes avec `GraphNote::ColumnsUnreadable` ; une interruption arrête la boucle (`Cancelled`).

- [ ] **Step 1: Tests qui échouent** (`tests/schema_graph_sqlite.rs`, fichiers temporaires) : `reads_tables_columns_keys_and_links` ; `implicit_target_uses_parent_primary_key` (`REFERENCES customers` sans colonnes) ; `reference_in_another_case_resolves` (`REFERENCES Customers(id)` vers `customers`) ; `missing_parent_is_a_link_to_an_absent_table` ; `attached_schema_is_read` ; `without_rowid_and_rowid_alias_keys` ; `views_and_internal_tables_are_left_out` (`sqlite_sequence`) ; `unreadable_table_is_listed_with_a_note` (entrée `CREATE VIRTUAL TABLE vt USING nosuchmodule()` écrite sous `PRAGMA writable_schema = ON`) ; `cap_is_checked_before_reading_columns` ; `through_the_manager_on_a_dedicated_session` (`SessionManager` sur un fichier SQLite enregistré comme connexion : `open_workspace`, `open_sql_session`, `schema_graph`, `close_sql_session` ; `cancel` sur une session au repos → `Ok`).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --test schema_graph_sqlite` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test:rust && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(diagram): SQLite schema graph read table by table in one blocking call`

---

### Task 5: Modèle du diagramme (fonctions pures)

**Dépend de :** Task 1 · **Taille :** S · **En parallèle de :** Tasks 2, 3, 4, 7, 8, 13

**Files:**
- Create: `src/features/diagram/model.ts`, `src/features/diagram/model.test.ts`

**Interfaces:**
- Consumes : `SchemaGraph` (types.ts), `DiagramModel`, `DiagramNode`, `DiagramEdge`, `MAX_ROWS` (Task 1).
- Produces :
  - `buildModel(g: SchemaGraph, opts: { keysOnly: boolean }): DiagramModel` : un nœud `table` par table (lignes : colonnes dans l'ordre, `pk` si dans la clé primaire, `fk` si dans une clé étrangère ; au-delà de `MAX_ROWS`, les `MAX_ROWS` premières puis les colonnes de clé suivantes, `moreRows` = le reste ; `keysOnly` : colonnes `pk` ou `fk` seulement) ; un nœud `external` par table d'un autre schéma référencée, un nœud `missing` par cible absente du même schéma (sans lignes) ; une arête par lien : `fromRow` = première colonne de la clé (ou `null` si la ligne n'est pas affichée), `toRow` = première colonne référencée (ou `null`), `childOne` = les colonnes de la clé forment la clé primaire ou une clé unique (comme ensembles), `optional` = une colonne de la clé est nullable, `self`.
  - `neighbourIds(m: DiagramModel, focus: string, depth: 1 | 2): Set<string>` (dans les deux sens, focus compris) ; `subModel(m, ids): DiagramModel` (nœuds et arêtes dont les deux bouts sont gardés).
  - `searchNodes(m, query: string): string[]` (sans casse, sans espaces autour ; d'abord les noms qui commencent par la requête, puis ceux qui la contiennent ; puis par nom).
  - `type Measure = (text: string, font: string) => number` ; `interface DiagramFonts { name: string; row: string }` ; `nodeSize(n: DiagramNode, measure: Measure, fonts: DiagramFonts): Size` (largeur = la plus grande de l'en-tête et des lignes « nom + type + badges » plus `2 × PAD_X`, bornée à `[MIN_W, MAX_W]` ; hauteur = `HEADER_H + ROW_H × (lignes + (moreRows > 0 ? 1 : 0))`).
  - `describeNode(m, id): { columns: number; references: string[]; referencedBy: string[] }` (noms triés, sans doublon).

- [ ] **Step 1: Tests qui échouent** : `rows_in_definition_order_with_pk_fk_badges` ; `cap_shows_keys_beyond_the_cap_and_a_more_row` (table de 60 colonnes dont la 55e est une clé étrangère) ; `keys_only_keeps_pk_and_fk_columns` ; `cardinality_from_unique_keys_and_nullability` (1:N obligatoire, 1:N optionnel, 1:1 par clé unique, 1:1 par clé primaire partagée) ; `external_and_missing_targets_become_ghost_nodes` ; `self_link_is_flagged` ; `neighbours_depth_1_and_2_both_directions` ; `sub_model_keeps_edges_between_kept_nodes` ; `search_ranks_prefix_then_substring_case_insensitive` ; `sizes_from_the_injected_measure` (bornes min et max, ligne « more ») ; `describe_lists_references_both_ways`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/diagram/model.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(diagram): diagram model, cardinalities, neighbours and search`

---

### Task 6: Mise en page en couches et Web Worker

**Dépend de :** — · **Taille :** M · **En parallèle de :** Task 1 (puis toute la vague 2)

**Files:**
- Create: `src/features/diagram/layout.ts`, `src/features/diagram/layout.test.ts`, `src/features/diagram/layout.worker.ts`, `src/features/diagram/runLayout.ts`, `src/features/diagram/runLayout.test.ts`

**Interfaces:**
- Produces (`layout.ts`, sans dépendance vers le reste du dossier : types structurels propres) :
  - `interface LayoutInput { nodes: { id: string; w: number; h: number }[]; edges: { from: string; to: string }[] }` (`from` = table qui référence, `to` = table référencée) ;
  - `interface LayoutOptions { nodeGap: number; layerGap: number; componentGap: number; aspect: number; maxSpan: number; sweeps: number }` et `DEFAULT_LAYOUT = { nodeGap: 32, layerGap: 96, componentGap: 96, aspect: 1.6, maxSpan: 8, sweeps: 4 }` ;
  - `interface LayoutResult { positions: Record<string, { x: number; y: number }>; stats: { components: number; layers: number; dummies: number } }` ;
  - `layoutGraph(input, opts?: Partial<LayoutOptions>): LayoutResult` : algorithme de la spec §5.3 (auto-liens et doublons ignorés ; composantes ; cycles cassés par un parcours en profondeur ordonné par nom ; couches par plus long chemin, tables référencées en couche 0 à gauche ; nœuds intermédiaires seulement pour les liens qui sautent au plus `maxSpan` couches ; `sweeps` allers-retours de barycentres, égalités par nom ; abscisses par couche, ordonnées empilées puis rapprochées de la moyenne des voisines sans chevauchement ; composantes en étagères vers `aspect`, les plus grandes d'abord ; tables isolées en grille par nom à la fin) ; positions entières, coin haut gauche ; ordre des entrées sans effet.
  - `placeBeside(fixed: Record<string, { x: number; y: number; w: number; h: number }>, extra: { id: string; w: number; h: number }[], gap = 96): Record<string, { x: number; y: number }>` : `extra` en colonnes à droite de l'ensemble `fixed`, par nom, sans chevauchement (utilisée par la Task 10).
- Produces (`layout.worker.ts`) : reçoit `{ id, input, opts }`, répond `{ id, result }` ou `{ id, error }`.
- Produces (`runLayout.ts`) : `runLayout(input: LayoutInput, signal: AbortSignal, opts?): Promise<LayoutResult>` : un worker par appel, `new Worker(new URL("./layout.worker.ts", import.meta.url), { type: "module" })` écrit tel quel (détection de Vite), terminé à la fin ou à l'abandon (`AbortError`) ; si `Worker` n'existe pas ou que la construction échoue : `layoutGraph` dans un `setTimeout(0)` (jsdom).

- [ ] **Step 1: Tests qui échouent.** `layout.test.ts` : `referenced_tables_are_left_of_referencing_ones` ; `no_two_tables_overlap` (50 graphes aléatoires à graine fixe, tailles variées) ; `same_input_same_output_whatever_the_order` ; `cycles_and_self_links_are_laid_out` ; `isolated_tables_in_a_name_ordered_grid_after_the_groups` ; `components_do_not_overlap` ; `large_schema_layout_is_bounded` (1 000 tables, 1 500 liens : `stats.dummies ≤ 1 500 × (maxSpan − 1)`, terminé en moins de 5 s) ; `place_beside_never_overlaps`. `runLayout.test.ts` : `falls_back_to_the_main_thread_without_worker` ; `posts_to_a_worker_and_resolves` (`Worker` simulé par `vi.stubGlobal`) ; `abort_rejects_and_terminates_the_worker` ; `worker_is_a_bundled_module_file` (le texte de `runLayout.ts` contient la construction `new URL("./layout.worker.ts", import.meta.url)` avec `type: "module"` et aucun `?worker`).
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/diagram/layout.test.ts src/features/diagram/runLayout.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.** Repli documenté si la qualité déçoit (spec D7) : `@dagrejs/dagre` dans le même worker, après accord.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm build` → Expected: PASS ; le build émet un fichier de worker séparé (`dist/assets/layout.worker-*.js`), pas de worker en ligne.
- [ ] **Step 5: Commit** — `✨ feat(diagram): deterministic layered layout in a web worker`

---

### Task 7: Scène, vue et dessin canvas (avec les jetons)

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 2, 3, 4, 5, 8, 13

**Files:**
- Create: `src/features/diagram/viewport.ts`, `src/features/diagram/viewport.test.ts`, `src/features/diagram/scene.ts`, `src/features/diagram/scene.test.ts`, `src/features/diagram/draw.ts`, `src/features/diagram/draw.test.ts`, `src/features/diagram/diagramTheme.ts`, `src/features/diagram/diagramTheme.test.ts`, `src/features/diagram/recordingContext.ts` (contexte 2D factice qui enregistre les appels, pour les tests des Tasks 7, 9, 12, 14)
- Modify: `src/styles/tokens.css`, `src/index.css`, `src/styles/tokens.test.ts`, `src/lib/strings.ts` (sous-objet `diagram.scene` : « + N more columns », « not found »)

**Interfaces:**
- Consumes : types et métriques (Task 1) ; `readCssVar`, `drawFocusInnerBand` (`src/features/grid/gridTheme.ts`).
- Produces (`viewport.ts`) : `toScreen(v, p)`, `toWorld(v, p)`, `zoomAt(v, screen: Point, factor): Viewport` (le point sous le pointeur ne bouge pas ; zoom borné à `[MIN_ZOOM, MAX_ZOOM]`), `fit(bounds: Rect, view: Size, margin = 40): Viewport` (zoom ≤ 1), `centerOn(v, r: Rect, view: Size, minZoom?: number): Viewport`, `visibleRect(v, view): Rect`.
- Produces (`scene.ts`) : `type Lod = "detail" | "names" | "boxes"` et `lodFor(zoom)` (seuils des Global Constraints) ; `interface SceneNode { node: DiagramNode; rect: Rect }` ; `interface Scene { model: DiagramModel; nodes: SceneNode[]; byId: Map<string, SceneNode>; bounds: Rect }` ; `buildScene(model, sizes: Map<string, Size>, positions: Record<string, Point>): Scene` ; `moveNode(scene, id, p): Scene` ; `visibleNodes(scene, r: Rect): SceneNode[]` ; `hitTest(scene, world: Point): { id: string; part: "header" | "body" } | null` (la dernière dessinée gagne) ; `interface EdgeGeometry { start: Point; c1: Point; c2: Point; end: Point; startDir: -1 | 1; endDir: -1 | 1 }` ; `edgeGeometry(scene, e: DiagramEdge, lod): EdgeGeometry` (en `detail`, du milieu de la ligne `fromRow` au milieu de la ligne `toRow`, côté tourné vers l'autre table ; sinon d'un côté de boîte à l'autre ; boucle à droite pour `self`) ; `edgeBounds(g): Rect`.
- Produces (`diagramTheme.ts`) : `interface DiagramTheme { bg; headerBg; bodyBg; text; text2; line; lineActive; match; focus; focusInner; fontName: string; fontRow: string }` depuis `--content`, `--grid-head`, `--row-a`, `--text`, `--text-2`, `--diagram-line`, `--accent-control`, `--diagram-match`, `--accent`, `--focus-ring-inner`, `--font-ui`, `--text-md`, `--text-sm` (repli sur les couleurs système comme `gridTheme.ts`) ; `buildDiagramTheme(readVar = readCssVar)` ; `useDiagramTheme()` (relu au changement de thème et de taille d'interface, comme `useGridTheme`).
- Produces (`draw.ts`) : `type Ctx2D = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D` ; `interface DrawState { selected: string | null; hovered: string | null; focused: string | null; focusVisible: boolean; matches: ReadonlySet<string> }` ; `drawScene(ctx, scene, v: Viewport, size: Size, theme, state, opts: { cull: boolean; lod?: Lod }): { nodes: number; edges: number }` (fond, liens puis tables ; liens de la table choisie ou survolée en `lineActive`, les autres estompés quand une table est choisie ; pattes d'oie et cercles selon `childOne` / `optional` à partir de `names` ; fantômes en pointillés, nom qualifié ; badges `PK` / `FK` ; nom gardé en `boxes` pour la table choisie, survolée ou trouvée ; anneau de focus seulement si `focusVisible`) ; `drawNodes(ctx, scene, nodes: SceneNode[], theme, lod)` (pour l'export par morceaux).
- Produces (jetons) : `--diagram-line` et `--diagram-match` (clair et sombre) ; `--color-diagram-line`, `--color-diagram-match` dans `src/index.css`.

- [ ] **Step 1: Tests qui échouent.** `viewport.test.ts` : `zoom_at_keeps_the_point_under_the_pointer`, `zoom_is_clamped`, `fit_contains_the_bounds_with_margin`, `center_on_puts_the_rect_in_the_middle`. `scene.test.ts` : `visible_nodes_are_culled`, `hit_test_prefers_the_topmost`, `edges_anchor_on_rows_at_detail_and_on_sides_otherwise`, `self_link_loops_on_the_right`, `bounds_cover_every_node`, `move_node_updates_bounds`. `draw.test.ts` (contexte enregistreur) : `offscreen_tables_are_not_drawn` (500 tables, vue sur 10 : 10 en-têtes dessinés), `column_text_only_at_detail_lod`, `names_kept_for_selected_and_matches_when_zoomed_out`, `active_edges_use_the_active_colour`, `crow_foot_per_cardinality`, `ghost_nodes_are_dashed`, `focus_ring_only_when_focus_visible`, `export_mode_draws_everything` (`cull: false`). `diagramTheme.test.ts` : `reads_tokens_with_fallbacks`. `tokens.test.ts` : `--diagram-line` ≥ 3:1 sur `--content` et `--grid-head`, `--text` ≥ 4,5:1 sur `--diagram-match`, dans les deux thèmes.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/diagram src/styles/tokens.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS (dont `textColor.test.ts`, `accentText.test.ts`).
- [ ] **Step 5: Commit** — `✨ feat(diagram): scene geometry, viewport, level-of-detail canvas drawing and tokens`

---

### Task 8: Onglet « diagram » : store, restauration, lecture annulable, action de palette

**Dépend de :** Task 1 · **Taille :** M · **En parallèle de :** Tasks 2, 3, 4, 5, 7, 13

**Files:**
- Create: `src/features/diagram/DiagramTab.tsx`, `src/features/diagram/DiagramTab.test.tsx`, `src/features/diagram/useSchemaGraph.ts`, `src/features/diagram/useSchemaGraph.test.ts`
- Modify: `src/stores/workspaces.ts`, `src/stores/workspaces.test.ts`, `src/stores/session.ts`, `src/stores/session.test.ts`, `src/features/workspace/WorkspaceView.tsx`, `src/features/workspace/WorkspaceView.test.tsx`, `src/features/chrome/AppToolbar.tsx`, `src/features/chrome/AppToolbar.test.tsx`, `src/features/palette/actions.ts`, `src/features/palette/actions.test.ts`, `src/lib/strings.ts` (`workspace.tabKind.diagram`, `palette.action.openDiagram`, sous-objet `diagram.tab`)

**Interfaces:**
- Consumes : `ipc.sqlSessionOpen`, `ipc.sqlSessionClose`, `ipc.sqlCancel`, `ipc.schemaGraph`, `Capabilities.diagrams` (Task 1) ; `useChrome.requestReload` / `reloads`.
- Produces (store `workspaces`) : `Tab` gagne `{ id: string; kind: "diagram"; title: string; schema: string }` ; `openDiagramTab(wsId: string, schema: string): string` (active l'onglet diagramme de ce schéma s'il existe, sinon en crée un épinglé, titre `strings.diagram.tab.title(schema)` ; renvoie son id) ; `switchDatabase` et la reconnexion sur une base indisponible ferment les onglets diagramme comme les onglets de table.
- Produces (session) : `SessionTab` gagne `{ kind: "diagram"; schema: string; title?: string }` (titre seulement s'il a été renommé) ; `"diagram"` dans `KNOWN_TAB_KINDS`.
- Produces (`useSchemaGraph(workspaceId: string, schema: string, reloadKey: number)`) → `{ graph: SchemaGraph | null; loading: boolean; error: AppError | null; cancelled: boolean; cancel(): void; retry(): void }` : ouvre une session, lit, ferme la session dans un `finally` ; une session ouverte après le démontage ou un nouvel essai est fermée aussitôt ; `cancel` → `sqlCancel` puis fermeture, état `cancelled` ; le démontage annule et ferme ; garde le dernier graphe pendant une relecture.
- Produces (`DiagramTab({ workspace, tab })`) : zone d'état (`role="status"`) : « Reading schema… » + bouton Cancel ; erreur (`role="alert"`, message du backend tel quel, dont le plafond) + Retry ; « Cancelled » + Retry ; après lecture « N tables · M relationships » (la Task 9 remplace le contenu par le canvas). `TabContent` rend `DiagramTab` pour `kind === "diagram"`. Le bouton Reload de la barre d'outils (`reloadWorkspace`, `workspace.reload`) relit aussi l'onglet diagramme actif.
- Produces (palette) : action `diagram.open` (« Open ER Diagram »), visible quand le workspace est connecté, `capabilities.diagrams` vrai et `currentSchema` non nul ; `openDiagramTab(ws.id, currentSchema)`.

- [ ] **Step 1: Tests qui échouent.** `workspaces.test.ts` : `open_diagram_tab_reuses_the_schema_tab`, `database_switch_closes_diagram_tabs`, `reconnect_on_another_database_closes_diagram_tabs`. `session.test.ts` : `diagram_tab_round_trips`, `unknown_kinds_still_skipped`. `useSchemaGraph.test.ts` : `opens_reads_and_closes_a_session`, `cancel_sends_sql_cancel_then_closes`, `unmount_during_open_closes_the_late_session`, `reload_key_rereads`, `error_closes_the_session_and_is_kept`. `DiagramTab.test.tsx` : `loading_shows_cancel`, `counts_after_load`, `error_and_retry`, `too_many_tables_message`. `WorkspaceView.test.tsx` : `diagram_tab_renders_its_content`. `AppToolbar.test.tsx` : `reload_rereads_the_active_diagram`. `actions.test.ts` : `open_diagram_needs_the_capability_and_a_schema`. Les listes d'onglets (`TabList`, `TabSwitcher`, palette) affichent « Diagram » comme genre.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/stores src/features/diagram src/features/workspace src/features/chrome src/features/palette` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. Manuel (`TABLEMAX_EXPERIMENTAL=diagrams pnpm dev`, `pnpm demo:db`) : « Open ER Diagram » sur Demo · Postgres 16 affiche le nombre de tables ; fermer et relancer l'app restaure l'onglet ; notes dans la PR.
- [ ] **Step 5: Commit** — `✨ feat(diagram): diagram tab, session restore and cancellable schema read`

---

### Task 9: Canvas interactif (déplacer, zoomer, glisser, ouvrir)

**Dépend de :** Tasks 5, 6, 7, 8 · **Taille :** M · **En parallèle de :** —

**Files:**
- Create: `src/features/diagram/DiagramCanvas.tsx`, `src/features/diagram/DiagramCanvas.test.tsx`, `src/features/diagram/DiagramToolbar.tsx`, `src/features/diagram/DiagramToolbar.test.tsx`, `src/features/diagram/useDiagramLayout.ts`, `src/features/diagram/useDiagramLayout.test.ts`, `src/features/diagram/measureText.ts`, `src/stores/diagramViews.ts`, `src/stores/diagramViews.test.ts`
- Modify: `src/features/diagram/DiagramTab.tsx`, `src/features/diagram/DiagramTab.test.tsx`, `src/lib/strings.ts` (sous-objet `diagram.canvas`)

**Interfaces:**
- Consumes : `buildModel`, `nodeSize` (Task 5) ; `runLayout` (Task 6) ; `buildScene`, `moveNode`, `hitTest`, `drawScene`, `lodFor`, `zoomAt`, `fit`, `useDiagramTheme`, `recordingContext` (Task 7) ; `useSchemaGraph`, `openTableTab` (Task 8).
- Produces :
  - `measureText.ts` : `measure: Measure` (contexte 2D d'un `OffscreenCanvas` ou d'un canvas, repli `0,6 × taille de police × longueur` sans canvas).
  - `stores/diagramViews.ts` : état d'interface par onglet `{ keysOnly: boolean; selected: string | null }` (`getView`, `setView`, `dropView` à la fermeture de l'onglet), étendu par la Task 11.
  - `useDiagramLayout(model: DiagramModel | null)` → `{ sizes: Map<string, Size>; positions: Record<string, Point> | null; laying: boolean }` : tailles par `nodeSize`, positions par `runLayout` ; un nouveau modèle abandonne le calcul en cours (`AbortController`) ; le démontage aussi.
  - `DiagramCanvas` (props : `scene`, `theme`, `state`, `onSelect(id | null)`, `onOpen(id)`, `onMove(id, p)`, `onMoveEnd(id)`, `onViewport(v)`, `initialViewport?`) et sa poignée (`ref`) `{ fit(): void; zoomBy(f: number): void; zoomTo(z: number): void; centerOn(id: string): void }` : canvas à la taille de son conteneur (`ResizeObserver`, `devicePixelRatio`) ; dessin dans `requestAnimationFrame` seulement si un drapeau « sale » est levé (vue, scène, état, thème, taille) ; molette = défilement (Maj : horizontal), `Ctrl` + molette = `zoomAt` (écouteur non passif, `preventDefault`) ; glisser sur le fond ou bouton du milieu = déplacement (capture du pointeur) ; glisser une table = `onMove` à chaque mouvement puis `onMoveEnd` ; clic = `onSelect` ; double-clic = `onOpen` ; survol = liens soulignés ; à la première scène, `fit`.
  - `DiagramToolbar` : groupes `find` (vide, Task 11), `view` (zoom arrière, pourcentage — clic : 100 % —, zoom avant, Fit, Keys only en `aria-pressed`, Refresh), `side` (vide, Tasks 11 et 14) ; chaque bouton à icône a `tip()` et l'anneau de focus.
  - `DiagramTab` : modèle → tailles → positions → scène → `DiagramCanvas` ; « Laying out… » pendant le calcul ; `onOpen` → `openTableTab(ws.id, { schema, name })` épinglé (fantôme `external` : son schéma ; `missing` : rien).

- [ ] **Step 1: Tests qui échouent.** `DiagramCanvas.test.tsx` (contexte enregistreur, `requestAnimationFrame` simulé) : `fits_the_diagram_on_first_show` ; `wheel_scrolls_and_ctrl_wheel_zooms_around_the_pointer` ; `dragging_the_background_pans` ; `dragging_a_table_moves_it_and_its_links` ; `click_selects_and_highlights_links` ; `double_click_opens` ; `redraws_only_when_dirty` (aucun dessin sans changement entre deux images) ; `theme_change_redraws`. `useDiagramLayout.test.ts` : `layout_is_aborted_when_the_graph_changes`, `sizes_follow_keys_only`. `DiagramTab.test.tsx` : `double_click_opens_the_data_tab` (table du schéma, puis fantôme d'un autre schéma), `laying_out_state_is_shown`, `keys_only_resizes_the_boxes`. `DiagramToolbar.test.tsx` : `zoom_buttons_and_percentage`, `fit_button`, `keys_only_is_a_toggle_button`. `diagramViews.test.ts` : `view_per_tab_dropped_on_close`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/diagram src/stores/diagramViews.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. Manuel (drapeau) : schéma de 300+ tables (snippet de la Task 15), déplacement et zoom sans saccade, glisser une table, double-clic → données ; captures dans la PR.
- [ ] **Step 5: Commit** — `✨ feat(diagram): interactive canvas with pan, zoom, drag and open`

---

### Task 10: Positions enregistrées et « Reset layout »

**Dépend de :** Task 9 · **Taille :** S · **En parallèle de :** —

**Files:**
- Create: `src/stores/diagramLayouts.ts`, `src/stores/diagramLayouts.test.ts`
- Modify: `src/features/diagram/useDiagramLayout.ts`, `src/features/diagram/useDiagramLayout.test.ts`, `src/features/diagram/DiagramTab.tsx`, `src/features/diagram/DiagramTab.test.tsx`, `src/features/diagram/DiagramToolbar.tsx`, `src/lib/strings.ts` (sous-objet `diagram.layout`)

**Interfaces:**
- Consumes : `placeBeside` (Task 6) ; `onMoveEnd`, `onViewport`, `initialViewport` (Task 9) ; le modèle de `src/stores/gridViews.ts` de #155 (`COLUMN_LAYOUTS_KEY`, `trimLayouts`, `flushLayouts`) s'il est mergé.
- Produces (`diagramLayouts.ts`) : `DIAGRAM_LAYOUTS_KEY = "tablemax.diagramLayouts"`, `MAX_DIAGRAM_LAYOUTS = 50`, `DIAGRAM_LAYOUT_SAVE_MS = 400` ; `interface DiagramLayout { positions?: Record<string, [number, number]>; viewport: Viewport }` ; `diagramLayoutKey(connectionId: string, database: string | null, schema: string): string` ; store `useDiagramLayouts` (`get(key)`, `setPositions(key, positions)`, `setViewport(key, v)`, `reset(key)`) ; `loadDiagramLayouts()` (forme contrôlée : nombres finis, noms en chaînes ; une entrée invalide est écartée, un stockage illisible donne `{}`) ; `flushDiagramLayouts()` (aussi à `pagehide`) ; ordre d'insertion = du moins au plus récemment changé, au-delà de 50 le plus ancien part.
- Produces (`useDiagramLayout(model, saved?: Record<string, Point>)`) : avec des positions enregistrées, aucune mise en page complète : `mergePositions(saved, sizes, ids)` → `{ positions, placed: string[] /* nouvelles, posées par placeBeside */, dropped: string[] }` ; sans, `runLayout` comme avant.
- Produces (onglet) : premier `onMoveEnd` → toutes les positions courantes enregistrées ; vue enregistrée à chaque changement (différée) et reprise à l'ouverture au lieu de `fit` ; avis `role="status"` « N new tables placed on the right. Reset layout to rearrange. » ; bouton **Reset layout** (groupe `view`) : `reset(key)` puis mise en page complète et `fit`.

- [ ] **Step 1: Tests qui échouent.** `diagramLayouts.test.ts` : `nothing_saved_before_a_move`, `positions_saved_after_a_move_debounced`, `viewport_saved_and_restored`, `flushed_on_pagehide`, `broken_storage_gives_defaults` (`localStorage` qui lève, JSON invalide), `invalid_entries_are_dropped`, `keeps_the_50_most_recently_changed`, `keyed_by_connection_database_and_schema`. `useDiagramLayout.test.ts` : `new_tables_are_placed_without_overlap_and_announced`, `dropped_tables_are_forgotten`, `saved_positions_skip_the_full_layout`. `DiagramTab.test.tsx` : `reset_layout_forgets_and_lays_out_again`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/stores/diagramLayouts.test.ts src/features/diagram` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(diagram): remember table positions and view per connection and schema`

---

### Task 11: Recherche, voisines, panneau « Tables », entrées « Show in Diagram »

**Dépend de :** Task 10 · **Taille :** M · **En parallèle de :** —

**Files:**
- Create: `src/features/diagram/DiagramPanel.tsx`, `src/features/diagram/DiagramPanel.test.tsx`, `src/features/diagram/FindField.tsx`
- Modify: `src/stores/diagramViews.ts`, `src/stores/diagramViews.test.ts`, `src/features/diagram/DiagramTab.tsx`, `src/features/diagram/DiagramTab.test.tsx`, `src/features/diagram/DiagramToolbar.tsx`, `src/features/diagram/DiagramCanvas.tsx`, `src/features/diagram/DiagramCanvas.test.tsx`, `src/features/diagram/useDiagramLayout.ts`, `src/features/workspace/ObjectSidebar.tsx`, `src/features/workspace/ObjectSidebar.test.tsx`, `src/features/palette/actions.ts`, `src/features/palette/actions.test.ts`, `src/lib/strings.ts` (sous-objet `diagram.panel`, `sidebar.menu.showInDiagram`, `palette.action.showTableInDiagram`)

**Interfaces:**
- Consumes : `searchNodes`, `neighbourIds`, `subModel`, `describeNode` (Task 5) ; `persistedWidth` (`src/lib/persistedWidth.ts`) pour la largeur du panneau ; `centerOn` (Task 9).
- Produces (`diagramViews`) : la vue par onglet gagne `{ mode: "all" | "neighbours"; depth: 1 | 2; focus: string | null; query: string }` ; `focusTable(tabId, name, neighbours: boolean)` ; `requestFind(tabId, text)` (consommé par `FindField`, utilisé par la Task 12) ; visibilité du panneau gardée sur la machine (`localStorage` `tablemax.diagramPanel`, stockage indisponible = visible).
- Produces (`FindField`, groupe `find`) : champ « Find table » (`role="searchbox"`) ; filtre la liste, surligne (`DrawState.matches`) ; `Enter` choisit et centre le premier résultat ; `Escape` vide.
- Produces (bouton **Neighbours** en `aria-pressed` + profondeur 1 / 2, groupe `find`) : vue `neighbours` = `subModel(model, neighbourIds(model, focus, depth))` disposée par `runLayout` à part, sans lecture ni écriture des positions enregistrées, avec la mention « Positions in this view are not saved » ; retour à `all` = disposition enregistrée.
- Produces (`DiagramPanel`, à droite, repliable par un bouton du groupe `side`, largeur réglable) : liste des tables (`role="listbox"`, virtualisée à hauteur fixe, `aria-setsize` / `aria-posinset`, flèches et `Enter` dans la liste) ; détails de la table choisie : titre, tableau HTML des colonnes (Name, Type, Key, Nullable), sections « References » et « Referenced by » (un bouton par lien : table, nom de la clé, colonnes → choisit et centre l'autre table), boutons Open Data, Open Structure (`openTableTab` puis `setTableView(tabId, "structure")` comme le menu de la barre latérale), Show neighbours ; notes du graphe (`ColumnsUnreadable`).
- Produces (entrées) : menu d'une table de la barre latérale « Show in Diagram » quand `capabilities.diagrams` → `openDiagramTab(ws.id, schéma de la table)` puis `focusTable(tabId, nom, true)` ; action de palette `diagram.showTable` (« Show Table in Diagram ») quand l'onglet actif est un onglet de table et `capabilities.diagrams`.
- Centrage animé (≈ 200 ms) remplacé par un saut si `prefers-reduced-motion: reduce`.

- [ ] **Step 1: Tests qui échouent.** `DiagramPanel.test.tsx` : `lists_every_table_virtualized_with_setsize` (1 000 tables : peu d'options montées, `aria-setsize` = 1 000), `find_filters_the_list_and_enter_centers_the_first`, `details_show_columns_and_relations`, `relation_button_selects_and_centers_the_other_table`, `open_data_and_structure`, `notes_are_listed`, `panel_visibility_remembered`. `DiagramTab.test.tsx` : `neighbours_shows_the_focus_and_its_neighbours`, `depth_two`, `neighbours_positions_are_not_saved`, `back_to_all_restores_the_saved_layout`. `DiagramCanvas.test.tsx` : `center_animation_respects_reduced_motion`. `ObjectSidebar.test.tsx` : `show_in_diagram_opens_the_diagram_on_the_table`, `no_show_in_diagram_without_the_capability`. `actions.test.ts` : `show_table_in_diagram_on_a_table_tab`. `diagramViews.test.ts` : `focus_table_sets_neighbours_mode`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/diagram src/stores/diagramViews.test.ts src/features/workspace/ObjectSidebar.test.tsx src/features/palette` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. Manuel (drapeau) : « Show in Diagram » sur une table très référencée, profondeur 2, retour à « All tables » ; captures.
- [ ] **Step 5: Commit** — `✨ feat(diagram): find, neighbours view, tables panel and Show in Diagram`

---

### Task 12: Clavier et lecteurs d'écran

**Dépend de :** Task 11 · **Taille :** M · **En parallèle de :** Task 14

**Files:**
- Create: `src/features/diagram/spatialNav.ts`, `src/features/diagram/spatialNav.test.ts`
- Modify: `src/features/diagram/DiagramCanvas.tsx`, `src/features/diagram/DiagramCanvas.test.tsx`, `src/lib/strings.ts` (sous-objet `diagram.keyboard`)

**Interfaces:**
- Consumes : `describeNode` (Task 5) ; `requestFind`, `selected`, `onMove` / `onMoveEnd` (Tasks 9 à 11).
- Produces (`spatialNav.ts`) : `type Dir = "left" | "right" | "up" | "down"` ; `nextInDirection(scene, fromId, dir): string | null` (centres dans le cône de 90° de la direction, score = distance sur l'axe + 2 × écart perpendiculaire, égalité par nom) ; `firstByName(scene)`, `lastByName(scene)`.
- Produces (zone du canvas) : conteneur `tabIndex={0}`, `role="group"`, `aria-roledescription` (`strings.diagram.keyboard.roleDescription` = « diagram »), `aria-label` « Diagram of schema <s>: N tables, M relationships », classe `outline-none focus-visible:focus-ring-inset` ; `<canvas aria-hidden="true">` ; région `role="status"` `aria-live="polite"` qui annonce la table atteinte (nom, colonnes, « references … », « referenced by … and N more », au plus 3 noms par liste). Touches de la zone (aucune si `Ctrl`, `Alt` ou `Meta` est pressée) : à l'entrée, focus sur la table choisie sinon la première par nom ; flèches → `nextInDirection` (la vue suit avec `centerOn` si la table sort de l'écran) ; `Home` / `End` ; `Enter` → ouvrir ; `Space` → choisir ; `Shift` + flèches → déplacer de 16 px (`onMove` puis `onMoveEnd`, donc enregistré) ; `+` / `=` / `-` → zoom × 1,25 / ÷ 1,25 ; `0` → Fit ; `Escape` → désélectionner ; une lettre ou un chiffre → `requestFind(tabId, caractère)`. Anneau de focus dessiné (`DrawState.focused`, `focusVisible` d'après `:focus-visible`).

- [ ] **Step 1: Tests qui échouent.** `spatialNav.test.ts` : `arrow_picks_the_nearest_in_the_cone`, `no_candidate_keeps_the_focus`, `ties_broken_by_name`. `DiagramCanvas.test.tsx` : `tab_enters_on_the_selected_or_first_table`, `arrows_move_focus_and_announce`, `home_end`, `enter_opens_the_data_tab`, `space_selects`, `shift_arrows_move_and_save`, `plus_minus_zero_zoom_and_fit`, `escape_clears_the_selection`, `typing_starts_a_search`, `focused_table_is_kept_in_view`, `canvas_is_hidden_from_assistive_tech`, `region_names_the_schema_and_counts`, `keys_with_ctrl_or_alt_are_left_to_global_shortcuts` (`Ctrl+=` et `Alt+ArrowLeft` ne sont pas traités par la zone), `focus_ring_drawn_only_on_keyboard_focus`. `src/styles/focusRing.test.ts` reste vert sans exception nouvelle.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/diagram` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. Manuel : parcours complet au clavier seul ; Orca annonce la zone, les tables atteintes et lit le panneau.
- [ ] **Step 5: Commit** — `✨ feat(diagram): keyboard navigation, table moves and screen reader announcements`

---

### Task 13: Export — commande Rust à corps brut

**Dépend de :** Task 1, et **Task 1 du plan import / export** (`transfer::dialog`, `transfer::file`) · **Taille :** S · **En parallèle de :** Tasks 2 à 12

**Files:**
- Create: `src-tauri/src/transfer/image.rs`
- Modify: `src-tauri/src/transfer/mod.rs` (`pub mod image;`), `src-tauri/src/transfer/dialog.rs` (`SaveKind::Png`, `SaveKind::Svg`, filtres, extensions), `src-tauri/src/transfer/file.rs` (`write_whole`), `src-tauri/src/commands.rs` (`diagram_export_save`), `src-tauri/src/lib.rs`, `src/lib/types.ts`, `src/lib/types.shape.test.ts`, `src/lib/ipc.ts`

**Interfaces:**
- Consumes : `transfer::dialog::{pick_save, suggested_name, SaveKind}`, `transfer::file::part_path` (import / export Task 1).
- Produces (`transfer/file.rs`) : `pub fn write_whole(target: &Path, bytes: &[u8]) -> AppResult<u64>` (bloquante : fichier partiel `create_new` voisin, écriture, `sync_all`, `rename` ; en cas d'erreur la part est supprimée et un fichier existant à ce nom reste intact).
- Produces (`transfer/image.rs`) : `#[serde(rename_all = "camelCase")] pub enum ImageFormat { Png, Svg }` ; `pub const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;` ; `pub const FORMAT_HEADER: &str = "x-tablemax-format"; pub const NAME_HEADER: &str = "x-tablemax-name";` ; `pub fn parse_headers(headers: &tauri::http::HeaderMap) -> AppResult<(ImageFormat, String)>` (format `png` / `svg`, nom décodé du pourcentage en UTF-8 ; absent ou invalide → `Invalid`) ; `pub fn check_image(f: ImageFormat, bytes: &[u8]) -> AppResult<()>` (vide ou au-delà de `MAX_IMAGE_BYTES` → `Invalid` ; PNG : signature `89 50 4E 47 0D 0A 1A 0A` ; SVG : UTF-8 valide, sans BOM, racine `<svg` après une éventuelle déclaration `<?xml …?>` et des blancs) ; `#[serde(rename_all = "camelCase")] pub struct SavedFile { pub file_name: String, pub path: String }` ; `pub async fn save_image<P, Fut>(f: ImageFormat, stem: &str, bytes: Vec<u8>, pick: P) -> AppResult<Option<SavedFile>>` (`P: FnOnce(SaveKind, String) -> Fut`, `Fut: Future<Output = AppResult<Option<PathBuf>>>` : vérifie d'abord, puis la boîte, puis `write_whole` dans `spawn_blocking` ; le chemin choisi est écrit tel quel, sans extension ajoutée — la boîte native a déjà demandé le remplacement).
- Produces (commande) : `#[tauri::command] pub async fn diagram_export_save(app: AppHandle, request: tauri::ipc::Request<'_>) -> AppResult<Option<SavedFile>>` (corps `InvokeBody::Raw` exigé, sinon `Invalid` ; boîte par `pick_save(&app, …)`) ; dans `generate_handler!`.
- Produces (TS) : `type ImageFormat = "png" | "svg"`, `SavedFile` dans `types.ts` ; `ipc.diagramExportSave(format: ImageFormat, name: string, bytes: Uint8Array): Promise<SavedFile | null>` = `invoke("diagram_export_save", bytes, { headers: { "x-tablemax-format": format, "x-tablemax-name": encodeURIComponent(name) } })`.

- [ ] **Step 1: Tests qui échouent** (unitaires Rust, boîte simulée par la fermeture `pick`) : `png_requires_the_png_signature` ; `svg_requires_utf8_and_an_svg_root` (accepte `<?xml version="1.0"?>\n<svg`, refuse `<html`, un BOM, de l'UTF-8 invalide) ; `too_large_or_empty_is_refused` ; `missing_or_unknown_headers_are_invalid` ; `raw_body_required` ; `name_header_is_percent_decoded_and_sanitized` (`public%2F..%2Fx` → nom proposé sans `/`, extension `.png`) ; `cancelled_dialog_writes_nothing` ; `checked_before_the_dialog_opens` (contenu refusé : la fermeture `pick` n'est pas appelée) ; `write_whole_replaces_only_at_rename_and_cleans_up` (cible existante intacte après un échec, aucune part restante) ; `save_filters_for_png_and_svg` ; `capabilities_stay_core_default` (import / export, toujours vert). TS : forme de `SavedFile` dans `types.shape.test.ts`.
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib transfer && pnpm test src/lib/types.shape.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && cargo test --manifest-path src-tauri/Cargo.toml --lib` → Expected: PASS ; `git diff --stat origin/main -- src-tauri/capabilities` vide.
- [ ] **Step 5: Commit** — `✨ feat(diagram): save exported diagram images through a native dialog from Rust`

---

### Task 14: Export PNG et SVG (interface)

**Dépend de :** Tasks 7, 11, 13 · **Taille :** M · **En parallèle de :** Task 12

**Files:**
- Create: `src/features/diagram/svg.ts`, `src/features/diagram/svg.test.ts`, `src/features/diagram/png.ts`, `src/features/diagram/png.test.ts`, `src/features/diagram/ExportMenu.tsx`, `src/features/diagram/ExportMenu.test.tsx`
- Modify: `src/features/diagram/DiagramToolbar.tsx`, `src/features/diagram/DiagramTab.tsx`, `src/features/diagram/DiagramTab.test.tsx`, `src/lib/strings.ts` (sous-objet `diagram.export`)

**Interfaces:**
- Consumes : `Scene`, `edgeGeometry`, `drawNodes`, `drawScene`, `DiagramTheme`, `recordingContext` (Task 7) ; vue courante (`mode`, `keysOnly`, `focus`) (Tasks 9, 11) ; `ipc.diagramExportSave` (Task 13).
- Produces (`svg.ts`) : `toSvg(scene: Scene, theme: DiagramTheme, title: string): string` — `<svg xmlns="http://www.w3.org/2000/svg" viewBox width height>` + `<title>` ; fond, liens (chemins de `edgeGeometry` en `detail`, pattes d'oie en chemins), tables (rectangles, en-têtes, textes) aux mêmes métriques que le canvas ; couleurs du thème en attributs ; `font-family` = familles du jeton `--font-ui` ; textes échappés (`& < > " '`), caractères de contrôle C0 (hors tabulation) remplacés par U+FFFD ; ni script, ni `href`, ni `foreignObject`, ni `url(`, ni `@import`.
- Produces (`png.ts`) : `MAX_PNG_SIDE = 16384`, `MAX_PNG_PIXELS = 64_000_000`, `PNG_SCALE = 2`, `MIN_PNG_SCALE = 0.5` ; `pngScale(bounds: Size): number | null` (`min(PNG_SCALE, MAX_PNG_SIDE / côté max, √(MAX_PNG_PIXELS / aire))`, `null` sous `MIN_PNG_SCALE`) ; `renderPng(scene, theme, opts: { signal: AbortSignal; onProgress(done: number, total: number): void; createCanvas?: (w, h) => HTMLCanvasElement }): Promise<Uint8Array>` (fond et liens, puis `drawNodes` par morceaux de 100 tables, une image d'animation entre deux morceaux, `toBlob("image/png")` ; abandon → `AbortError`).
- Produces (`ExportMenu`, groupe `side`) : bouton **Export** (menu : « PNG image… », « SVG image… ») ; nom proposé `<schéma>-diagram` ou `<table>-neighbours` ; on exporte la scène **affichée en entier** (mode, Keys only), au détail maximal, état neutre (ni sélection, ni recherche, ni focus) ; pendant le rendu « Rendering… n / N » + Cancel ; `null` (boîte annulée) → rien ; `SavedFile` → `role="status"` « Saved <file name> » + **Copy path** ; erreur → `role="alert"` ; PNG trop grand → message « Too large for PNG; export as SVG » sans appel au backend.

- [ ] **Step 1: Tests qui échouent.** `svg.test.ts` : `contains_every_shown_table_and_link`, `escapes_names_and_strips_control_chars` (nom `a<b>&"c"` et `\u0001`), `has_no_script_link_or_foreign_object`, `has_a_title_and_the_theme_colours`, `parses_as_xml` (`DOMParser` sans `parsererror`). `png.test.ts` : `scale_respects_side_and_area_limits`, `too_large_suggests_svg`, `draws_in_chunks_and_reports_progress` (350 tables → 4 morceaux), `abort_stops_rendering`. `ExportMenu.test.tsx` : `exports_what_is_shown_not_the_viewport`, `sends_bytes_with_format_and_name`, `cancelled_dialog_shows_nothing`, `saved_shows_the_name_and_copy_path`, `error_is_announced`, `neighbours_export_is_named_after_the_table`.
- [ ] **Step 2: Vérifier l'échec** — Run: `pnpm test src/features/diagram` → Expected: FAIL.
- [ ] **Step 3: Implémenter.**
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint` → Expected: PASS. Manuel (drapeau) : PNG et SVG d'un schéma de 300+ tables ouverts dans une visionneuse et un navigateur, export d'une vue « Neighbours », annulation de la boîte ; captures.
- [ ] **Step 5: Commit** — `✨ feat(diagram): export the shown diagram as PNG or SVG`

---

### Task 15: Activation, documentation, vérification manuelle

**Dépend de :** Tasks 2, 3, 4, 12, 14 · **Taille :** S · **En parallèle de :** —

**Files:**
- Modify: `src-tauri/src/manager.rs` (`workspace_capabilities` : `diagrams` sans drapeau ; `diagrams_on` retiré), `src/stores/workspaces.ts` (`sqlCapabilities` : `diagrams: true`), `src/stores/workspaces.test.ts`, `README.md` (section « ## Diagrams » : ouverture, souris, touches de la zone, positions, export, plafond, MongoDB non pris en charge), `docs/DEMO.md` (une étape diagramme sur la base `shop`), `src/CLAUDE.md` (dossier `diagram` dans la liste des features), `src-tauri/CLAUDE.md` (`driver/graph.rs`, `transfer/image.rs`), `docs/superpowers/specs/2026-12-08-tablemax-er-diagrams-design.md` (amendement daté de ce qui a été construit, s'il diffère)
- Create: `docs/notes/er-diagrams-01-manual-check.md`, `docs/notes/er-diagrams-01-followups.md`

**Interfaces:**
- Consumes : tout ce qui précède.
- Produces : la capacité `diagrams` suit le driver (SQL vrai, MongoDB faux) sans `TABLEMAX_EXPERIMENTAL` ; `flags.rs` inchangé (le drapeau `diagrams` n'était lu que par le manager).

- [ ] **Step 1: Tests qui échouent** : Rust `diagrams_on_for_sql_kinds_without_flag` (manager, remplace `diagrams_capability_needs_the_flag`) ; TS `sql_capabilities_offer_diagrams` (`workspaces.test.ts`).
- [ ] **Step 2: Vérifier l'échec** — Run: `cargo test --manifest-path src-tauri/Cargo.toml --lib manager && pnpm test src/stores/workspaces.test.ts` → Expected: FAIL.
- [ ] **Step 3: Implémenter**, puis écrire `er-diagrams-01-manual-check.md` (pour un humain) : un schéma de 400 tables créé par un bloc `DO` PostgreSQL (fourni dans la note) et la base `shop` de `pnpm demo:db` ; PostgreSQL, MySQL, MariaDB, SQLite, en direct et via SSH ; ouverture par la palette et par « Show in Diagram » ; Cancel pendant la lecture (MariaDB) ; fluidité en déplaçant et zoomant tout le schéma ; glisser, fermer, rouvrir (positions et vue reprises) ; nouvelle table créée dans un onglet SQL puis `Ctrl+R` (avis « placed on the right ») ; Reset layout ; voisines profondeur 1 et 2 ; parcours au clavier seul ; Orca ; thème clair / sombre ; export PNG et SVG ; `pnpm build:app` puis l'app installée (le worker de mise en page démarre sous la CSP) ; restauration de session ; MongoDB : aucune entrée. `er-diagrams-01-followups.md` : étapes 2 à 4 de la spec, réponses aux questions ouvertes, ce qui a été reporté.
- [ ] **Step 4: Vérifier** — Run: `pnpm test && pnpm lint && pnpm test:rust && bash scripts/check-no-secrets.sh` → Expected: PASS.
- [ ] **Step 5: Commit** — `✨ feat(diagram): ER diagrams out of the experimental flag, docs and manual check`
