import { strings } from "../../lib/strings";
import {
  type Tab,
  type Workspace,
  canOpenBoards,
  capabilitiesOf,
  focusedPane,
  paneTabs,
  queryTabKind,
  useWorkspaces,
} from "../../stores/workspaces";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { useQueryRuns } from "../../stores/queryRuns";
import { useDiagramViews } from "../../stores/diagramViews";
import { usePendingChanges } from "../../stores/pendingChanges";
import { useUpdates } from "../../stores/updates";
import { hasEditorCommand, runEditorCommand } from "../editor/editorCommands";
import { setsOf } from "../editor/resultExport";
import { showSidebarSegment } from "../../stores/sidebar";
import { exportSupported, importSupported, resultExportSupported } from "../transfer/exportSupport";
import { useTransfers } from "../../stores/transfers";
import { canGo, goBack, goForward } from "../workspace/navigation";
import { tabsByMru } from "../workspace/tabInfo";

/** What an action can see and do: the active workspace and tab, plus palette callbacks. */
export interface ActionCtx {
  workspace: Workspace | null;
  tab: Tab | null;
  /** Shows the new-connection form (App). */
  newConnection: () => void;
  /** Shows the connection list, its search focused (App, as Ctrl+Shift+K). */
  showConnections: () => void;
  /** Open SQLite file…: the SQLite file picker, then a new connection's form on the file (App, #117). */
  openSqliteFile: () => void;
  /** Switch the palette to the schema / database sub-list (it stays open). */
  pickSchema: () => void;
  pickDatabase: () => void;
}

export interface Action {
  /** An action with a shortcut uses its keymap id (src/lib/keymap.ts); the palette shows its effective combination. */
  id: string;
  title: string;
  /** The title when it depends on the workspace (`visibleActions` applies it). */
  titleFor?: (ctx: ActionCtx) => string;
  /** Hidden when it returns false (default: always available). */
  when?: (ctx: ActionCtx) => boolean;
  run: (ctx: ActionCtx) => void;
}

const t = strings.palette.action;
const connected = (c: ActionCtx) => c.workspace?.status === "connected";
const queryTab = (c: ActionCtx) => (c.tab?.kind === "query" ? c.tab : null);
/** The active table tab of a connected workspace (a disconnected one shows no tab content). */
const tableTab = (c: ActionCtx) => (connected(c) && c.tab?.kind === "table" ? c.tab : null);
/** That tab, when it has pending changes (the toolbar's Discard / Preview are on then). */
const pendingTab = (c: ActionCtx) => {
  const table = tableTab(c);
  return table && usePendingChanges.getState().count(table.id) > 0 ? table : null;
};
/** A commit runs, waits for its confirmation or for the reload after it: Discard is off. */
const committing = (tabId: string) => {
  const p = usePendingChanges.getState();
  return p.committing[tabId] === true || p.confirming[tabId] !== undefined || p.awaitingReload[tabId] === true;
};

/** Tabs other than the active one, in MRU order. */
function others(c: ActionCtx): Tab[] {
  return c.workspace ? tabsByMru(c.workspace).filter((x) => x.id !== c.workspace?.activeTabId) : [];
}

/** The split of the workspace on screen, if it is split. */
const splitOf = (c: ActionCtx) => c.workspace?.split ?? null;
/** The active tab, when its pane has another one (the only tab of a pane does not move). */
const movableTab = (c: ActionCtx) =>
  c.workspace && c.tab && paneTabs(c.workspace, focusedPane(c.workspace)).length > 1 ? c.tab : null;

export const ACTIONS: Action[] = [
  {
    id: "query.new",
    title: t.newQuery,
    // On a key-value workspace (Redis) a query tab is the command console.
    titleFor: (c) => (c.workspace && queryTabKind(c.workspace) === "console" ? strings.console.newConsole : t.newQuery),
    when: (c) => c.workspace !== null && queryTabKind(c.workspace) !== null,
    run: (c) => c.workspace && useWorkspaces.getState().requestQueryTab(c.workspace.id),
  },
  {
    id: "tab.close",
    title: t.closeTab,
    when: (c) => c.workspace !== null && c.workspace.activeTabId !== null,
    run: (c) => {
      if (c.workspace?.activeTabId) useWorkspaces.getState().closeTab(c.workspace.id, c.workspace.activeTabId);
    },
  },
  {
    id: "tab.next",
    title: t.nextTab,
    when: (c) => others(c).length > 0,
    run: (c) => {
      const to = others(c)[0];
      if (c.workspace && to) useWorkspaces.getState().activateTab(c.workspace.id, to.id);
    },
  },
  {
    id: "tab.previous",
    title: t.previousTab,
    when: (c) => others(c).length > 0,
    run: (c) => {
      const to = others(c).slice(-1)[0];
      if (c.workspace && to) useWorkspaces.getState().activateTab(c.workspace.id, to.id);
    },
  },
  { id: "connection.new", title: t.newConnection, run: (c) => c.newConnection() },
  // #119: the connection list by name, with Ctrl+Shift+K shown.
  { id: "connection.open", title: t.showConnections, run: (c) => c.showConnections() },
  // #117: the welcome pane's Open SQLite file…, from anywhere (no shortcut).
  { id: "connection.openSqliteFile", title: t.openSqliteFile, run: (c) => c.openSqliteFile() },
  // Distribution plan, Task 13: a manual update check, from anywhere (no shortcut; also the
  // macOS menu's item). Its answer shows in the update dialog.
  {
    id: "updates.check",
    title: t.checkForUpdates,
    run: () => void useUpdates.getState().checkNow({ dialog: true }),
  },
  {
    id: "schema.change",
    title: t.changeSchema,
    when: (c) => connected(c) && (c.workspace?.schemas.length ?? 0) > 0,
    run: (c) => c.pickSchema(),
  },
  {
    id: "database.change",
    title: t.changeDatabase,
    when: (c) => connected(c) && c.workspace !== null && capabilitiesOf(c.workspace).databaseSwitch,
    run: (c) => c.pickDatabase(),
  },
  // Users and Privileges (user management plan, Task 5; no shortcut, as TablePlus): on a
  // connected workspace whose connection reads users, while its view is on screen (`usersHost`:
  // WorkspaceView owns the dialog; behind the connection list nobody would answer the request).
  // Not listed otherwise: never a row that cannot run.
  {
    id: "users.open",
    title: t.users,
    when: (c) =>
      connected(c) &&
      c.workspace !== null &&
      capabilitiesOf(c.workspace).users === true &&
      useChrome.getState().usersHost === c.workspace.id,
    run: (c) => c.workspace && useChrome.getState().requestUsers(c.workspace.id),
  },
  {
    id: "editor.format",
    title: t.format,
    when: (c) => {
      const q = queryTab(c);
      return q !== null && hasEditorCommand(q.id, "format");
    },
    run: (c) => {
      const q = queryTab(c);
      if (q) runEditorCommand(q.id, "format");
    },
  },
  {
    id: "editor.comment",
    title: t.toggleComment,
    when: (c) => {
      const q = queryTab(c);
      return q !== null && hasEditorCommand(q.id, "toggleComment");
    },
    run: (c) => {
      const q = queryTab(c);
      if (q) runEditorCommand(q.id, "toggleComment");
    },
  },
  // #154: the tab bar's arrows (a table's foreign key steps first, then the tabs visited).
  {
    id: "nav.back",
    title: t.goBack,
    when: (c) => c.workspace !== null && canGo(c.workspace).back,
    run: (c) => c.workspace && goBack(c.workspace.id),
  },
  {
    id: "nav.forward",
    title: t.goForward,
    when: (c) => c.workspace !== null && canGo(c.workspace).forward,
    run: (c) => c.workspace && goForward(c.workspace.id),
  },
  {
    id: "sidebar.toggle",
    title: t.toggleSidebar,
    when: connected,
    run: () => useWorkspaces.getState().toggleSidebar(),
  },
  {
    id: "catalog.reload",
    title: t.reloadCatalog,
    when: (c) => connected(c) && c.workspace?.currentSchema != null,
    run: (c) => {
      if (c.workspace) void useCatalog.getState().refreshCatalog(c.workspace.id, c.workspace.currentSchema);
    },
  },
  // UI redesign Task 3: the history is the sidebar's History tab.
  {
    id: "history.toggle",
    title: t.openHistory,
    when: connected,
    run: (c) => {
      if (c.workspace) showSidebarSegment(c.workspace.id, "history");
    },
  },
  // #154: the toolbar's Discard / Preview and the table tab's reload. Discard asks first, like
  // its shortcut (nothing undoes it): the toolbar shows the same dialog.
  {
    id: "grid.discard",
    title: t.discardChanges,
    when: (c) => {
      const p = pendingTab(c);
      return p !== null && !committing(p.id);
    },
    run: (c) => {
      const p = pendingTab(c);
      if (p) useChrome.getState().requestDiscard(p.id);
    },
  },
  {
    id: "grid.preview",
    title: t.previewChanges,
    when: (c) => pendingTab(c) !== null,
    run: (c) => {
      const p = pendingTab(c);
      if (p) useChrome.getState().requestPreview(p.id);
    },
  },
  // Import / export, Task 9 (no shortcut): the active table tab's rows through its filters and
  // order, in the export window; where the connection exports (as the sidebar's Export…).
  {
    id: "transfer.exportTable",
    title: t.exportTable,
    when: (c) =>
      tableTab(c) !== null &&
      c.workspace !== null &&
      exportSupported(c.workspace.dialect) &&
      !capabilitiesOf(c.workspace).documents,
    run: (c) => {
      const table = tableTab(c);
      if (table) useChrome.getState().requestExport(table.id);
    },
  },
  // Import / export, Task 11 (no shortcut): the whole result shown in the active SQL tab, its
  // statement run again; while a finished run of the tab has a result of one set.
  {
    id: "transfer.exportResult",
    title: t.exportResult,
    when: (c) => {
      const q = connected(c) ? queryTab(c) : null;
      if (q === null || c.workspace === null) return false;
      if (!resultExportSupported(c.workspace.dialect) || capabilitiesOf(c.workspace).documents) return false;
      const run = useQueryRuns.getState().runs[q.id];
      return !!run && !run.running && run.results.some((r) => setsOf(r.outcome).length === 1);
    },
    run: (c) => {
      const q = queryTab(c);
      if (q) useChrome.getState().requestExport(q.id);
    },
  },
  // Import / export, Task 12 (no shortcut): the CSV import window, on the active table tab's
  // table when there is one; where the connection imports (as the sidebar's Import from CSV…).
  {
    id: "transfer.importCsv",
    title: t.importCsv,
    when: (c) =>
      connected(c) && c.workspace !== null && importSupported(c.workspace.dialect, capabilitiesOf(c.workspace)),
    run: (c) => {
      if (!c.workspace) return;
      const table = tableTab(c);
      useTransfers
        .getState()
        .openImport(table ? { workspaceId: c.workspace.id, object: table.object } : { workspaceId: c.workspace.id });
    },
  },
  {
    id: "tab.reload",
    title: t.reloadTab,
    when: (c) => tableTab(c) !== null,
    run: (c) => {
      const table = tableTab(c);
      if (table) useChrome.getState().requestReload(table.id);
    },
  },
  // The Process List (server admin spec §A.2): on a connected workspace whose connection lists
  // its server's processes, while its view is on screen (`processListHost`: WorkspaceView owns
  // the dialog and the shortcut; behind the connection list nobody would answer the request).
  {
    id: "processes.open",
    title: t.processList,
    when: (c) =>
      connected(c) &&
      c.workspace !== null &&
      capabilitiesOf(c.workspace).processes &&
      useChrome.getState().processListHost === c.workspace.id,
    run: () => useChrome.getState().requestProcessList(),
  },
  // Split view (#267): layout only, so they stay in a workspace that is not connected. They
  // act on the focused pane (the palette is outside the panes, opened from it), and the pane
  // the action focuses takes the focus when the palette closes. `pane.split` is one toggle:
  // Split Pane Right without a split, Close Split Pane with one, never both listed.
  {
    id: "pane.split",
    title: t.splitRight,
    when: (c) => c.workspace !== null && !splitOf(c),
    run: (c) => c.workspace && useWorkspaces.getState().splitPane(c.workspace.id, "right"),
  },
  {
    id: "pane.split",
    title: t.closeSplit,
    when: (c) => splitOf(c) !== null,
    run: (c) => c.workspace && useWorkspaces.getState().closeSplit(c.workspace.id),
  },
  {
    id: "pane.focusNext",
    title: t.focusOtherPane,
    when: (c) => splitOf(c) !== null,
    run: (c) => c.workspace && useWorkspaces.getState().focusOtherPane(c.workspace.id),
  },
  {
    id: "pane.moveTab",
    title: t.moveTabToOtherPane,
    when: (c) => splitOf(c) !== null && movableTab(c) !== null,
    run: (c) => {
      const tab = movableTab(c);
      if (c.workspace && tab) useWorkspaces.getState().moveTabToOtherPane(c.workspace.id, tab.id);
    },
  },
  // The other direction of a split (not the toggle: its key would close the split).
  {
    id: "pane.splitRight",
    title: t.splitRight,
    when: (c) => splitOf(c)?.direction === "down",
    run: (c) => c.workspace && useWorkspaces.getState().splitPane(c.workspace.id, "right"),
  },
  {
    id: "pane.splitDown",
    title: t.splitDown,
    when: (c) => c.workspace !== null && splitOf(c)?.direction !== "down",
    run: (c) => c.workspace && useWorkspaces.getState().splitPane(c.workspace.id, "down"),
  },
  // Metrics boards: the workspace's board tab, shown or opened in the focused pane. No
  // shortcut (spec M16), so not a keymap action.
  {
    id: "boards.open",
    title: t.metricsBoard,
    when: (c) => connected(c) && c.workspace !== null && canOpenBoards(capabilitiesOf(c.workspace)),
    run: (c) => c.workspace && useWorkspaces.getState().openBoardTab(c.workspace.id),
  },
  // ER diagrams (plan 2026-12-08, Task 8): the diagram of the workspace's current schema, in
  // the focused pane (an open one is shown where it is). Only where the connection draws them.
  {
    id: "diagram.open",
    title: t.openDiagram,
    when: (c) =>
      connected(c) && c.workspace !== null && capabilitiesOf(c.workspace).diagrams && c.workspace.currentSchema !== null,
    run: (c) => {
      const w = c.workspace;
      if (w && w.currentSchema !== null) useWorkspaces.getState().openDiagramTab(w.id, w.currentSchema);
    },
  },
  // Task 11: the diagram of the active table's schema, on that table and its neighbours.
  {
    id: "diagram.showTable",
    title: t.showTableInDiagram,
    when: (c) => {
      const tab = tableTab(c);
      if (!tab || !c.workspace || !capabilitiesOf(c.workspace).diagrams) return false;
      // Diagrams have tables only: not on a view's tab (when the catalog says what it is; a
      // table the diagram does not have is said there anyway).
      const schema = tab.object.schema ?? c.workspace.currentSchema;
      const known = useCatalog.getState().catalogs[c.workspace.id]?.[schema ?? ""]?.catalog.tables;
      const kind = known?.find((t) => t.name === tab.object.name)?.kind;
      return kind === undefined || kind === "table";
    },
    run: (c) => {
      const tab = tableTab(c);
      const schema = tab?.object.schema ?? c.workspace?.currentSchema ?? null;
      if (!c.workspace || !tab || schema === null) return;
      const diagram = useWorkspaces.getState().openDiagramTab(c.workspace.id, schema);
      useDiagramViews.getState().focusTable(diagram, tab.object.name, true);
    },
  },
];

export const visibleActions = (ctx: ActionCtx): Action[] =>
  ACTIONS.filter((a) => a.when?.(ctx) ?? true).map((a) => (a.titleFor ? { ...a, title: a.titleFor(ctx) } : a));
