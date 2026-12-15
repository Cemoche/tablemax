import { type FocusEvent, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { SchemaGraph } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { diagramLayoutKey, pointsOf, sizesOfLayout, useDiagramLayouts } from "../../stores/diagramLayouts";
import { DEFAULT_DIAGRAM_VIEW, useDiagramViews } from "../../stores/diagramViews";
import { type Tab, type Workspace, capabilitiesOf, useWorkspaces } from "../../stores/workspaces";
import { focusActiveTab } from "../workspace/focusActiveTab";
import { usePaneFocused } from "../workspace/paneContext";
import { DiagramCanvas, type DiagramCanvasHandle } from "./DiagramCanvas";
import { useDiagramTheme } from "./diagramTheme";
import { DiagramToolbar } from "./DiagramToolbar";
import { ExportMenu, exportFileName } from "./ExportMenu";
import { type DrawState, IDLE_STATE, safeLabel } from "./draw";
import { buildModel } from "./model";
import { buildScene } from "./scene";
import type { DiagramModel, DiagramNode, Point, Viewport } from "./types";
import { type SavedPlaces, useDiagramLayout } from "./useDiagramLayout";
import { useSchemaGraph } from "./useSchemaGraph";

const S = strings.diagram.tab;
const C = strings.diagram.canvas;
const L = strings.diagram.layout;

export type DiagramTabData = Extract<Tab, { kind: "diagram" }>;

const button =
  "rounded-sm border border-border px-3 py-1 hover:bg-surface-2 outline-none focus-visible:focus-ring";

/** The factor of the toolbar's zoom buttons (and of Task 12's + and - keys). */
export const ZOOM_STEP = 1.25;
/** The zoom level is said this long after it last changed (not on every wheel tick). */
const ANNOUNCE_MS = 400;

/**
 * The content of an ER diagram tab (plan 2026-12-08 ER diagrams, Tasks 8 and 9): it reads the
 * schema's graph, lays it out and shows it on an interactive canvas.
 *
 * It asks the backend nothing unless its workspace is connected and draws diagrams
 * (`Capabilities.diagrams`): a tab restored on a connection that does not (another driver,
 * the experimental flag removed) says so. A workspace that is not connected shows its one
 * Reconnect in place of every tab (WorkspaceView); nothing is added here.
 */
export function DiagramTab({ workspace, tab }: { workspace: Workspace; tab: DiagramTabData }) {
  if (workspace.status !== "connected") return null;
  if (!capabilitiesOf(workspace).diagrams) {
    return (
      <div className="flex flex-col items-start gap-1 p-5">
        <p className="font-semibold">{S.unavailable}</p>
        <p className="text-muted">{S.unavailableHint}</p>
      </div>
    );
  }
  return (
    <SchemaDiagram
      workspaceId={workspace.id}
      connectionId={workspace.connectionId}
      database={workspace.database}
      tabId={tab.id}
      schema={tab.schema}
    />
  );
}

const models = new WeakMap<SchemaGraph, { all?: DiagramModel; keys?: DiagramModel }>();

/**
 * The model of a graph read, made once per graph and "Keys only" choice: the same object when
 * the tab is shown again (the graph is kept per tab), so its layout is found again too.
 */
export function modelOf(graph: SchemaGraph, keysOnly: boolean): DiagramModel {
  let entry = models.get(graph);
  if (!entry) {
    entry = {};
    models.set(graph, entry);
  }
  if (keysOnly) return (entry.keys ??= buildModel(graph, { keysOnly: true }));
  return (entry.all ??= buildModel(graph, { keysOnly: false }));
}

/** What the tab shows: one of these at a time, the canvas only when it is `ready`. */
type Phase = "reading" | "failed" | "cancelled" | "empty" | "laying" | "layoutFailed" | "layoutCancelled" | "ready";

/** The table a node opens: a ghost of another schema opens there; a missing table opens nothing. */
function openable(node: DiagramNode | undefined): node is DiagramNode {
  return node !== undefined && node.kind !== "missing";
}

/** A node's name as a screen reader hears it: bounded and cleaned like the drawing's. */
function spokenName(node: DiagramNode): string {
  const name = safeLabel(node.name);
  return node.kind === "external" ? `${safeLabel(node.schema, 64)}.${name}` : name;
}

/**
 * The tab's states (none of them leaves a canvas under it): reading the schema (Cancel), the
 * read's error or cancel (Retry), an empty schema, laying it out (Cancel), the layout's error
 * or cancel (Retry), then the toolbar and the canvas. One button for the states before the
 * canvas, so the focus stays on it; when the focus had to go (a button that is gone), it comes
 * back to the same control of the next state if it has one (the toolbar's), else to its
 * main one (that button, the canvas), and only when it is nowhere: never into another pane.
 */
function SchemaDiagram({
  workspaceId,
  connectionId,
  database,
  tabId,
  schema,
}: {
  workspaceId: string;
  connectionId: string;
  database: string | null;
  tabId: string;
  schema: string;
}) {
  const reloadKey = useChrome((s) => s.reloads[tabId] ?? 0);
  const read = useSchemaGraph(workspaceId, schema, reloadKey, tabId);
  const view = useDiagramViews((s) => s.views.get(tabId)) ?? DEFAULT_DIAGRAM_VIEW;
  const { keysOnly, selected } = view;
  const paneFocused = usePaneFocused();
  const reloadShortcut = formatShortcut(useEffectiveShortcut("workspace.reload"));
  const theme = useDiagramTheme();
  const fonts = useMemo(() => ({ name: theme.fontName, row: theme.fontRow }), [theme.fontName, theme.fontRow]);

  const graph = !read.loading && !read.error && !read.cancelled ? read.graph : null;
  const empty = graph !== null && graph.tables.length === 0;
  const model = useMemo(() => (graph && !empty ? modelOf(graph, keysOnly) : null), [graph, empty, keysOnly]);
  // One saved layout per connection, database and schema, shared by the tabs that show it
  // (Task 11's "Neighbours" view passes a variant to `diagramLayoutKey`).
  const layoutKey = diagramLayoutKey(connectionId, database, schema);
  const savedAt = useCallback((): SavedPlaces | null => {
    const saved = useDiagramLayouts.getState().get(layoutKey);
    const positions = pointsOf(saved);
    return saved && positions ? { positions, viewport: saved.viewport, sizes: sizesOfLayout(saved) } : null;
  }, [layoutKey]);
  const layout = useDiagramLayout(model, tabId, fonts, undefined, savedAt);
  const { sizes, positions } = layout;
  const scene = useMemo(
    () => (model && positions ? buildScene(model, sizes, positions) : null),
    [model, sizes, positions],
  );

  const phase: Phase = read.loading
    ? "reading"
    : read.error
      ? "failed"
      : read.cancelled
        ? "cancelled"
        : !graph
          ? "reading"
          : empty
            ? "empty"
            : layout.failed
              ? "layoutFailed"
              : layout.cancelled
                ? "layoutCancelled"
                : scene
                  ? "ready"
                  : "laying";

  // Only ever a view the tab has (its layout made it): a closed tab's canvas reporting its
  // view as it unmounts changes nothing.
  const patchView = useDiagramViews((s) => s.patchView);
  const openTableTab = useWorkspaces((s) => s.openTableTab);
  const canvas = useRef<DiagramCanvasHandle>(null);
  /** The table being dragged and where it is (no React update while it moves). */
  const moving = useRef<{ id: string; p: Point } | null>(null);

  const state: DrawState = useMemo(() => ({ ...IDLE_STATE, selected }), [selected]);
  const onSelect = useCallback((id: string | null) => patchView(tabId, { selected: id }), [patchView, tabId]);
  const onViewport = useCallback(
    (v: Viewport) => {
      patchView(tabId, { viewport: v });
      // A closed tab's canvas reports its view as it unmounts: only a tab that still has its
      // view writes to the saved layout (and a diagram never moved saves nothing).
      if (useDiagramViews.getState().views.has(tabId)) useDiagramLayouts.getState().setViewport(layoutKey, v);
    },
    [patchView, tabId, layoutKey],
  );
  /** What a saved layout could not place by itself, said once (cleared by the next change). */
  const [notice, setNotice] = useState("");
  const onMove = useCallback((id: string, p: Point) => {
    moving.current = { id, p };
  }, []);
  const onMoveEnd = useCallback(
    (id: string) => {
      const move = moving.current;
      moving.current = null;
      const entry = useDiagramViews.getState().getView(tabId).layout;
      if (!move || move.id !== id || !entry || entry.model !== model) return;
      // A copy without a prototype (a table may be called `__proto__`), this table moved.
      const next = Object.assign(Object.create(null) as Record<string, Point>, entry.positions);
      next[id] = move.p;
      patchView(tabId, { layout: { ...entry, positions: next } });
      setNotice("");
      // The first move saves the layout (all the positions as they are now); later ones update it.
      useDiagramLayouts
        .getState()
        .setPositions(layoutKey, next, {
          viewport: useDiagramViews.getState().getView(tabId).viewport ?? undefined,
          keysOnly,
          sizes: entry.sizes,
        });
    },
    [model, patchView, tabId, layoutKey, keysOnly],
  );
  // The run that used a saved layout says what it placed itself, once.
  const layoutEntry = view.layout;
  useEffect(() => {
    const n = layoutEntry?.notice;
    if (!layoutEntry || !n) return;
    setNotice([n.placed > 0 ? L.placed(n.placed) : "", n.separated > 0 ? L.separated(n.separated) : ""].filter(Boolean).join(" "));
    patchView(tabId, { layout: { ...layoutEntry, notice: null } });
  }, [layoutEntry, patchView, tabId]);
  const onResetLayout = useCallback(() => {
    useDiagramLayouts.getState().reset(layoutKey);
    setNotice("");
    // No layout kept: the tab lays out in full and fits the view.
    patchView(tabId, { layout: null, viewport: null });
  }, [layoutKey, patchView, tabId]);
  const onOpen = useCallback(
    (id: string) => {
      const node = scene?.byId.get(id)?.node;
      if (!openable(node)) return;
      // Pinned, in the focused pane: the one that holds the diagram (the canvas or the
      // toolbar had the focus, so PaneView focused it).
      openTableTab(workspaceId, { schema: node.schema, name: node.name });
      // The diagram gives its place to the table: a focus left nowhere goes to that pane.
      setTimeout(() => {
        const el = document.activeElement;
        if (!el || el === document.body) focusActiveTab();
      }, 0);
    },
    [scene, openTableTab, workspaceId],
  );

  const selectedNode = selected !== null ? scene?.byId.get(selected)?.node : undefined;
  const openName = openable(selectedNode) ? spokenName(selectedNode) : null;

  // The zoom level, said politely once it settles (the first fit is not said).
  const zoom = view.viewport?.zoom ?? null;
  const [announce, setAnnounce] = useState("");
  const seenZoom = useRef(zoom);
  useEffect(() => {
    if (zoom === null || seenZoom.current === null || zoom === seenZoom.current) {
      seenZoom.current = zoom;
      return;
    }
    seenZoom.current = zoom;
    const timer = setTimeout(() => setAnnounce(C.zoomAnnounce(C.zoomPercent(zoom))), ANNOUNCE_MS);
    return () => clearTimeout(timer);
  }, [zoom]);

  // ---- The focus across states ----
  const root = useRef<HTMLDivElement>(null);
  /** The control of this tab that had the focus last (its `data-focus-key`), while it is ours. */
  const focusKey = useRef<string | null>(null);
  const restoring = useRef(false);
  const onFocus = (e: FocusEvent<HTMLDivElement>) => {
    if (restoring.current) return;
    focusKey.current = (e.target as Element).closest("[data-focus-key]")?.getAttribute("data-focus-key") ?? null;
  };
  const onBlur = (e: FocusEvent<HTMLDivElement>) => {
    // Gone elsewhere: not ours any more. Gone nowhere (a removed button, another window): kept.
    const next = e.relatedTarget;
    if (next instanceof Node && !root.current?.contains(next)) focusKey.current = null;
  };
  useLayoutEffect(() => {
    const el = document.activeElement;
    if (focusKey.current === null || (el && el !== document.body) || !root.current) return;
    const target =
      root.current.querySelector<HTMLElement>(`[data-focus-key="${focusKey.current}"]`) ??
      root.current.querySelector<HTMLElement>("[data-focus-primary]");
    restoring.current = true;
    try {
      target?.focus({ preventScroll: true });
    } finally {
      restoring.current = false;
    }
  }, [phase]);

  const ready = phase === "ready";
  const counts = graph ? S.counts(graph.tables.length, graph.links.length) : "";
  const label = graph ? strings.diagram.scene.canvasLabel(graph.tables.length, graph.links.length) : "";
  const status =
    phase === "reading"
      ? S.reading
      : phase === "cancelled"
        ? S.cancelled
        : phase === "empty"
          ? C.empty
          : phase === "laying"
            ? C.layingOut
            : phase === "layoutCancelled"
              ? C.layoutCancelled
              : phase === "ready"
                ? notice ? `${counts} · ${notice}` : counts
                : "";

  // The one button of the states before the canvas.
  const action =
    phase === "reading"
      ? { label: S.cancel, run: read.cancel }
      : phase === "laying"
        ? { label: S.cancel, run: layout.cancel }
        : phase === "layoutFailed" || phase === "layoutCancelled"
          ? { label: S.retry, run: layout.retry }
          : phase === "empty"
            ? { label: S.reload, run: read.retry }
            : { label: S.retry, run: read.retry };

  return (
    <div ref={root} onFocus={onFocus} onBlur={onBlur} className="flex h-full min-h-0 min-w-0 flex-col">
      <div
        className={
          ready ? "flex h-9 shrink-0 items-center gap-2 border-b border-grid-sep bg-bottom px-2" : "min-w-0 px-5 pt-5"
        }
      >
        {ready && (
          <DiagramToolbar
            zoom={zoom ?? 1}
            keysOnly={keysOnly}
            openName={openName}
            onZoomOut={() => canvas.current?.zoomBy(1 / ZOOM_STEP)}
            onZoomIn={() => canvas.current?.zoomBy(ZOOM_STEP)}
            onZoomReset={() => canvas.current?.zoomTo(1)}
            onFit={() => canvas.current?.fit()}
            onKeysOnly={() => {
              setNotice("");
              patchView(tabId, { keysOnly: !keysOnly });
            }}
            onRefresh={() => {
              setNotice("");
              read.retry();
            }}
            onResetLayout={onResetLayout}
            onOpen={() => {
              if (selected !== null) onOpen(selected);
            }}
            side={
              scene && (
                <ExportMenu scene={scene} theme={theme} fileName={exportFileName(schema)} title={S.title(schema)} />
              )
            }
          />
        )}
        {/* Always there (the same element in every state), so a change of its text is announced. */}
        <p
          role="status"
          className={ready ? "ml-auto min-w-0 shrink truncate text-sm text-text-2" : ""}
          {...(ready ? tipIfCut(status) : {})}
        >
          {status}
        </p>
        {ready && (
          <span aria-live="polite" aria-atomic="true" className="sr-only">
            {announce}
          </span>
        )}
      </div>
      {ready && scene ? (
        <div className="min-h-0 flex-1">
          <DiagramCanvas
            ref={canvas}
            scene={scene}
            theme={theme}
            state={state}
            label={label}
            initialViewport={view.viewport}
            onSelect={onSelect}
            onOpen={onOpen}
            onMove={onMove}
            onMoveEnd={onMoveEnd}
            onViewport={onViewport}
          />
        </div>
      ) : (
        <div className="flex min-w-0 flex-col items-start gap-2 px-5 pt-2 pb-5">
          {phase === "failed" && read.error && (
            // The message may quote a schema or table name of any length: three lines at most,
            // the whole of it in the tooltip.
            <p
              role="alert"
              className="line-clamp-3 max-w-full break-words text-danger-text"
              {...tipIfCut(read.error.message)}
            >
              {read.error.message}
            </p>
          )}
          {phase === "layoutFailed" && (
            <p role="alert" className="text-danger-text">
              {C.layoutFailed}
            </p>
          )}
          <button
            type="button"
            data-focus-key="state"
            data-focus-primary=""
            onClick={action.run}
            className={button}
            {...tip(phase === "empty" && paneFocused ? S.reload : null, reloadShortcut)}
          >
            {action.label}
          </button>
        </div>
      )}
    </div>
  );
}
