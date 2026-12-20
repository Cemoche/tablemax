import { create } from "zustand";
import * as ipc from "../lib/ipc";
import { toAppError } from "../lib/errors";
import { dict } from "../lib/records";
import { whenPageReady } from "../lib/pageLoad";
import { MAX_NAME_CHARS } from "../features/boards/limits";
import { strings } from "../lib/strings";
import type {
  AppFlags,
  Capabilities,
  ConnectionConfig,
  Dialect,
  DriverKind,
  EnvTag,
  ObjectRef,
  SafeMode,
  SessionSecurity,
  WorkspaceInfo,
} from "../lib/types";
import { useBoardDocs } from "./boardDocs";
import { useBoardRuns } from "./boardRuns";
import { useChrome } from "./chrome";
import { useConnections } from "./connections";
import { useConsoleRuns } from "./consoleRuns";
import { useDiagramGraphs } from "./diagramGraphs";
import { useDiagramViews } from "./diagramViews";
import { useDocumentTabs } from "./documentTabs";
import { useFlags } from "./flags";
import { type GridView, type TrailEntry, useGridViews } from "./gridViews";
import { type StructureCommit, setTabLookup, usePendingChanges } from "./pendingChanges";
import { useQueryRuns } from "./queryRuns";

export type Tab =
  | {
      id: string;
      kind: "table";
      object: ObjectRef;
      title: string;
      preview: boolean;
      /**
       * The user named the tab (renameTab), even with its table's name: a foreign key step
       * keeps that name (#154). Not saved: a restored tab is renamed when its title is not
       * its table's.
       */
      renamed?: boolean;
      /**
       * The database the tab was opened on (`Workspace.database` then; #725): its commits and
       * previews name it, and the backend refuses them once the workspace is on another one.
       * Absent on a restored tab until its workspace connects. Not saved.
       */
      database?: string | null;
      /**
       * The target the tab was opened on (`Workspace.target` then; #768): its commits and
       * previews name it, and the backend refuses them once the workspace reaches another
       * server. Absent on a restored tab until its workspace connects. Not saved.
       */
      target?: string;
      /** The tab's pane in a split workspace: absent = the first pane (see `SplitLayout`). */
      pane?: 1;
    }
  | {
      id: string;
      kind: "query";
      title: string;
      sql: string;
      sqlSessionId: string | null;
      /** Saved query this tab is linked to (Mod+S overwrites it); absent/null: none. */
      savedName?: string | null;
      /**
       * Text of the saved query as last saved or read, to show the "modified" dot.
       * `undefined` while unknown (a restored tab before its file was read).
       */
      savedSql?: string | null;
      /**
       * PostgreSQL: the database the tab's SQL session was opened on (absent/null until
       * its first Run). A lost session reopens there, even after the workspace switched
       * database; the tab bar shows it when it differs from the workspace's.
       */
      database?: string | null;
      /** The tab's pane in a split workspace: absent = the first pane (see `SplitLayout`). */
      pane?: 1;
    }
  | {
      /** Never reused: the tab's runs and its read-only session (`boardRuns`) go by this id. */
      id: string;
      /** The workspace's Metrics Board tab (one per workspace, `openBoardTab`). */
      kind: "board";
      /** The name of the board shown; `strings.boards.tabTitle` until one is. */
      title: string;
      /** The board shown, saved with the session (null: none yet, or none left). */
      boardId: string | null;
      /** The tab's pane in a split workspace: absent = the first pane (see `SplitLayout`). */
      pane?: 1;
    }
  | {
      id: string;
      /** The ER diagram of one schema (one tab per workspace and schema, `openDiagramTab`). */
      kind: "diagram";
      /** `strings.diagram.tab.title(schema)` until the user renames the tab. */
      title: string;
      /** The schema drawn; it never changes (another schema is another tab). */
      schema: string;
      /** The tab's pane in a split workspace: absent = the first pane (see `SplitLayout`). */
      pane?: 1;
    };

/** A pane of a split workspace: 0 is the left (or top) one, 1 the right (or bottom) one. */
export type PaneIndex = 0 | 1;

/** Where the second pane goes: beside the first ("right") or under it ("down"). */
export type SplitDirection = "right" | "down";

/**
 * A workspace split in two panes (split view). The workspace keeps one flat list of tabs, each
 * tab carrying its pane (`pane: 1`, absent = pane 0). `focused` is the pane the user works in:
 * its active tab is `Workspace.activeTabId`, so everything that reads the active tab follows
 * it; `otherActiveTabId` is the active tab of the other pane. Invariants: no tab has
 * `pane: 1` without a split; each pane's active tab is one of its tabs, and a pane with tabs
 * has one; at most one preview tab per pane; a pane emptied by closing or moving its last
 * tab ends the split (only `splitPane` without query tabs, `queryTabKind`, leaves an empty pane).
 */
export interface SplitLayout {
  direction: SplitDirection;
  /** The first pane's share of the width (right) or height (down). */
  ratio: number;
  focused: PaneIndex;
  otherActiveTabId: string | null;
}

/** The first pane's share: default, bounds and keyboard step. */
export const SPLIT_RATIO_DEFAULT = 0.5;
export const SPLIT_RATIO_MIN = 0.2;
export const SPLIT_RATIO_MAX = 0.8;
export const SPLIT_RATIO_STEP = 0.05;

/**
 * A step of a workspace's back / forward history: the tab visited and, for a table tab, the
 * table it showed, so a step whose preview tab was since replaced (a single click on another
 * table) shows that table again in the preview tab.
 */
export interface NavEntry {
  tabId: string;
  object?: ObjectRef;
}

/** Back / forward history of a workspace (Alt+← / Alt+→): `index` is the current entry. */
export interface NavHistory {
  entries: NavEntry[];
  index: number;
}

/**
 * `disconnected`: restored from the last session (or a cancelled/failed reconnect); its
 * id is a frontend placeholder until it connects, and nothing may be asked of the
 * backend with it. `connecting`: an open is in flight.
 */
export type WorkspaceStatus = "connected" | "disconnected" | "connecting";

/**
 * A SQL tab (or a key-value workspace's console) the user asked for (#371): `sql` its text,
 * `savedName` the saved query it opens (linked to it), `run` runs it once open.
 */
export interface QueryTabRequest {
  sql?: string;
  savedName?: string;
  run?: boolean;
}

export interface Workspace {
  id: string;
  connectionId: string;
  name: string;
  color: string;
  /** Tag and safe mode the workspace was opened with (the saved connection may change since). */
  envTag: EnvTag;
  safeMode?: SafeMode | null;
  /** Null for a connection without SQL (documents, keys); decide with `capabilitiesOf`, not this. */
  dialect: Dialect | null;
  /**
   * The driver of its connection, set when it opens or is restored. Absent on workspaces
   * built before it existed: `capabilitiesOf` then falls back on the dialect.
   */
  kind?: DriverKind;
  /**
   * What the connection offers (WorkspaceInfo.capabilities). Absent until the first
   * connect (a restored workspace): read it through `capabilitiesOf`.
   */
  capabilities?: Capabilities;
  status: WorkspaceStatus;
  /**
   * Server version reported by the last connect (WorkspaceInfo.serverVersion); absent
   * until the workspace connected in this session (a restored one).
   */
  serverVersion?: string | null;
  /** Database the workspace browses (WorkspaceInfo.database); restored as is. */
  database: string | null;
  /**
   * The server account its last connect reached (WorkspaceInfo.target, #768), kept while it is
   * disconnected; absent until the workspace connected in this session. Not saved.
   */
  target?: string;
  /**
   * What the browse connection negotiated at its last (re)connect (WorkspaceInfo.security,
   * #612); null once it disconnects, absent on a restored workspace. Read it through
   * `liveSecurity`, which only trusts it while connected.
   */
  security?: SessionSecurity | null;
  schemas: string[];
  currentSchema: string | null;
  tabs: Tab[];
  activeTabId: string | null;
  /** Tab ids, most recently used first. */
  mru: string[];
  /** Non-blocking message shown above the tabs until dismissed (absent/null: none). */
  notice?: string | null;
  /** Tabs visited, for back / forward (absent until the first visit; not saved in the session). */
  nav?: NavHistory;
  /** Two panes (absent/null: one). */
  split?: SplitLayout | null;
}

interface WorkspacesState {
  workspaces: Workspace[];
  activeWorkspaceId: string | null;
  /**
   * Set when the user activates a disconnected workspace (a tab of it, the workspace
   * itself, or Reconnect). App runs the connect flow (with its prompts) and clears it.
   * `live`: Reconnect on a connected workspace; App runs `reconnectWorkspace` instead.
   */
  connectRequest: { workspaceId: string; live?: boolean } | null;
  /**
   * #371: every entry point that asks for a new SQL tab (Ctrl+T / Ctrl+E, the palette, the
   * toolbar, the sidebar footer, the tab menu, Queries and History) goes through here. A
   * connected (or connecting) workspace opens it at once. A disconnected one opens no dead
   * tab: it offers to connect first (`queryTabAsk`), and nothing connects until the user
   * accepts (connecting may prompt for a password, a host key or a TLS choice).
   */
  requestQueryTab: (wsId: string, request?: QueryTabRequest) => void;
  /** The offer to connect for a SQL tab on a disconnected workspace, while it is shown. */
  queryTabAsk: { wsId: string; request: QueryTabRequest } | null;
  /**
   * Accepts the offer: the normal connect of the workspace (`connectRequest`, the same flow
   * as its Reconnect, prompts and confirmations included); the tab asked for waits for it in
   * `queryTabPending`. Already connected meanwhile: the tab opens at once.
   */
  confirmQueryTab: () => void;
  /** Dismisses the offer: the request is dropped. */
  cancelQueryTab: () => void;
  /**
   * The tab asked for, waiting for the connect an accepted offer started (by connection: the
   * workspace's id changes when it connects). Dropped when that workspace is closed.
   */
  queryTabPending: { connectionId: string; request: QueryTabRequest } | null;
  /**
   * The connect of `connectionId` that App ran for a `connectRequest` ended (`ok`: it
   * connected; false: failed, cancelled or superseded). The pending tab of that connection
   * is dropped either way; on success it opens in the connection's workspace, and runs only
   * if that workspace is still the one on screen (else it opens with its text, not run: a
   * run must not fire whenever the user comes back to it).
   */
  settleQueryTab: (connectionId: string, ok: boolean) => void;
  /** Secrets typed by the user; `acceptFingerprint` trusts a confirmed unknown host key. */
  openWorkspace: (
    connectionId: string,
    password?: string | null,
    sshSecret?: string | null,
    acceptFingerprint?: string | null,
  ) => Promise<void>;
  /**
   * Asks first (closeRequest) when tabs of the workspace have pending changes; does
   * nothing while one of its tabs is committing (the commit must finish first).
   */
  closeWorkspace: (id: string) => Promise<void>;
  /** A commit is running in the tab (`tabId`), or in any tab of the workspace. */
  isCommitting: (wsId: string, tabId?: string) => boolean;
  /** Selecting a disconnected workspace requests its connect. */
  setActiveWorkspace: (id: string) => void;
  setSchema: (wsId: string, schema: string) => void;
  /**
   * Opens in the focused pane. `preview: true` (sidebar single click) reuses that pane's one
   * preview tab; the default opens a pinned tab. An object already open is just activated,
   * in whichever pane, which takes the focus (and pinned when opened without `preview`).
   */
  openTableTab: (wsId: string, object: ObjectRef, opts?: { preview?: boolean }) => void;
  /** Turns a preview tab into a regular one (no-op otherwise). */
  pinTab: (wsId: string, tabId: string) => void;
  /**
   * The table `from` of the workspace was renamed `to` (a structure commit): every tab
   * showing it, in either pane, now shows `to` (a tab titled after its table follows the
   * name, a renamed one keeps its own), as do the back / forward history, the foreign key
   * trails and the pending changes of those tabs. The saved session follows the tabs.
   */
  retargetTable: (wsId: string, from: ObjectRef, to: ObjectRef) => void;
  /**
   * Shows another table in a table tab (foreign key navigation): its object and title (a
   * renamed tab keeps its name), and its view, trail and steps ahead (gridViews), in one
   * action. Callers check pending changes first (features/grid/tableNavigation). No-op for
   * a query tab.
   */
  navigateTableTab: (
    wsId: string,
    tabId: string,
    object: ObjectRef,
    view: GridView,
    trail: TrailEntry[],
    ahead?: TrailEntry[],
  ) => void;
  /** In the focused pane; `sql` is the initial content of the new tab (default empty). */
  openQueryTab: (wsId: string, sql?: string) => void;
  /**
   * Shows the workspace's Metrics Board tab (one per workspace: one board session at a time),
   * wherever it is, else opens it in the focused pane. Nothing on a connection without
   * metrics boards (`canOpenBoards`).
   */
  openBoardTab: (wsId: string) => void;
  /**
   * The board a board tab shows, and its name as the tab's title (cut to `MAX_NAME_CHARS`;
   * `strings.boards.tabTitle` for none). No-op for another tab.
   */
  setBoardTabBoard: (wsId: string, tabId: string, boardId: string | null, title: string) => void;
  /**
   * Shows the ER diagram tab of `schema` (one per workspace and schema), wherever it is, else
   * opens one in the focused pane; returns its id ("" for an unknown workspace). The callers
   * offer it only where the connection draws diagrams (`Capabilities.diagrams`).
   */
  openDiagramTab: (wsId: string, schema: string) => string;
  /** The query tab opened by the user that must take the focus once its editor mounts (#39). */
  focusTabId: string | null;
  clearFocusTab: () => void;
  /**
   * PostgreSQL only: switches the workspace's database, closes its table tabs (they
   * would otherwise query the new database under the old title; query tabs stay, they
   * keep their own SQL sessions) and its diagram tabs (`shownOfDatabase`), then reloads its schemas and resets the current
   * schema. Rejects with the workspace unchanged when the switch itself fails. Once the
   * switch succeeded the store follows the backend: a schemas failure leaves no schemas
   * and sets the workspace's notice (it resolves). Rejects with `invalid` and calls nothing
   * while a table tab has pending changes or another switch runs for the same workspace.
   */
  switchDatabase: (wsId: string, database: string) => Promise<void>;
  /**
   * The database switches in flight, by workspace id (the database asked for). While one
   * runs, the workspace's table tabs take no edit and no commit (`tabDatabaseLock`), as
   * during their own commit; a reconnect waits too.
   */
  switchingDatabase: Record<string, string>;
  /**
   * Closes a tab. A table tab with pending changes is not closed: `closeRequest` asks the
   * user first (confirmClose / cancelClose). A tab whose commit is running is not closed.
   * Its pane activates its most recently used tab; a pane left empty ends the split. A
   * board tab's runs end with it (`useBoardRuns.drop`: its query is cancelled, its session closed).
   */
  closeTab: (wsId: string, tabId: string) => void;
  /**
   * A close waiting for "Discard N pending changes?": a tab (`tabId`), the tabs `tabIds`
   * ("Close others"; `tabId` null), or else the whole workspace (`tabId` null). `tabs` =
   * table tabs with pending changes.
   */
  closeRequest: {
    wsId: string;
    tabId: string | null;
    count: number;
    tabs: number;
    tabIds?: string[];
  } | null;
  /**
   * Closes every tab of `keepTabId`'s pane but that one (tabs whose commit runs stay). With
   * pending changes in any of them, asks once first (`closeRequest` with `tabIds`); cancel
   * closes none.
   */
  closeOtherTabs: (wsId: string, keepTabId: string) => void;
  /**
   * Closes the tabs `tabIds` of a workspace: those without pending changes at once, those
   * with some after ONE question for the set (`closeRequest` with `tabIds`; a single one
   * asks about itself). Cancel keeps the dirty ones.
   */
  closeTabs: (wsId: string, tabIds: string[]) => void;
  /**
   * Closes every table tab of the workspace that shows `object`, in either pane (the table was
   * dropped: plan 2026-12-08 structure editing, Task 16). Same rules as `closeTabs`: a tab with
   * pending changes asks first, a tab whose commit runs stays.
   */
  closeTableTabs: (wsId: string, object: ObjectRef) => void;
  /**
   * Renames a tab to `title` trimmed; false (and nothing changes) when that is empty, or for
   * a board tab (named after its board, which is renamed in the board list).
   */
  renameTab: (wsId: string, tabId: string, title: string) => boolean;
  /**
   * One step back (-1) or forward (1) in the workspace's history (one for both panes: a step
   * in the other pane focuses it): skips closed tabs and the active tab; a table whose
   * preview tab was replaced opens again in the focused pane's preview tab. False when
   * there is no such step.
   */
  navigate: (wsId: string, dir: -1 | 1) => boolean;
  /** The previous (-1) or next (1) tab of the focused pane in tab bar order, wrapping around. */
  cycleTab: (wsId: string, dir: -1 | 1) => void;
  /** Activates the focused pane's tab at `index` in tab bar order (nothing past its last tab). */
  activateTabAt: (wsId: string, index: number) => void;
  /**
   * Without a split: opens a second pane (right or down), focused, with a new query tab when
   * the connection has a SQL editor, else empty. With one: only changes its direction.
   */
  splitPane: (wsId: string, direction: SplitDirection) => void;
  /**
   * Back to one pane, closing no tab: the second pane's tabs follow the first's, the focused
   * pane's active tab stays active (one preview tab is kept: the active one, else the most
   * recently used).
   */
  closeSplit: (wsId: string) => void;
  /** `splitPane(wsId, "right")` without a split, else `closeSplit`. */
  toggleSplit: (wsId: string) => void;
  /** Focuses `pane` (its active tab becomes `activeTabId`); history and mru unchanged. */
  focusPane: (wsId: string, pane: PaneIndex) => void;
  focusOtherPane: (wsId: string) => void;
  /**
   * Moves a tab to the end of the other pane, active there, focused, and pinned. Without a
   * split, the tab alone opens a pane on the right. Refused for the only tab of its pane.
   */
  moveTabToOtherPane: (wsId: string, tabId: string) => void;
  /** The first pane's share, clamped to [SPLIT_RATIO_MIN, SPLIT_RATIO_MAX], to the hundredth. */
  setSplitRatio: (wsId: string, ratio: number) => void;
  /** Discards the pending changes of `closeRequest` and closes its tab or workspace. */
  confirmClose: () => Promise<void>;
  cancelClose: () => void;
  /**
   * Activates a tab, focusing its pane. Activating a tab of a disconnected workspace
   * requests its connect.
   */
  activateTab: (wsId: string, tabId: string) => void;
  /** Patches a query tab (no-op for table tabs). */
  updateTab: (
    wsId: string,
    tabId: string,
    patch: Partial<{
      sql: string;
      sqlSessionId: string | null;
      title: string;
      savedName: string | null;
      savedSql: string | null;
      database: string | null;
    }>,
  ) => void;
  /** Hides the workspace's notice. */
  dismissNotice: (wsId: string) => void;
  /**
   * Adds restored (disconnected) workspaces (`normalizeSplit`), skipping connections already
   * open, and activates `activeId` unless a workspace is already active.
   */
  restoreWorkspaces: (workspaces: Workspace[], activeId: string | null) => void;
  /** Asks App to connect a disconnected workspace (no-op otherwise). */
  requestConnect: (wsId: string) => void;
  /**
   * The user's Reconnect (#123: Ctrl+Shift+R, the connection popover), like TablePlus's: a
   * disconnected workspace requests its connect; a connected one asks App to reconnect it
   * in place (`connectRequest` with `live`), after asking first (`reconnectAsk`) when one of
   * its SQL tabs holds a session or runs a query: the session's transaction, temporary
   * tables and settings go with it, a running query is cancelled. It waits, with a notice
   * saying why, while a grid commit runs or a cell editor is open in it, and does nothing
   * while it connects or switches database. Pending grid changes stay in their tabs.
   */
  reconnect: (wsId: string) => void;
  /**
   * A live reconnect waiting for "Reconnect?": it closes the sessions of `sessions` SQL tabs,
   * `running` of them running a query.
   */
  reconnectAsk: { wsId: string; running: number; sessions: number } | null;
  confirmReconnect: () => void;
  cancelReconnect: () => void;
  /**
   * Reconnects a connected workspace in place (backend `workspace_reconnect`: every
   * connection closed and opened again with the same parameters, same safe mode). It is
   * `connecting` meanwhile (the tab contents unmount, and load again once it is back);
   * its id, tabs and their state are kept, its query tabs' SQL sessions forgotten (the
   * backend closed them: the next Run opens one), its schemas reloaded. On failure the
   * backend workspace is closed and this one left disconnected (Reconnect then runs the
   * connect flow, prompts included), and the error rejects. Joins a reconnect in flight;
   * does nothing unless connected, or while a commit runs or a cell editor is open.
   */
  reconnectWorkspace: (wsId: string) => Promise<void>;
  clearConnectRequest: () => void;
  /**
   * Activates the query tab linked to the saved query `name` (focusing its pane), else opens
   * a new query tab in the focused pane titled `name` with `sql`, linked to it (Plan 4 Task 8).
   */
  openSavedQueryTab: (wsId: string, name: string, sql: string) => void;
  /** App-level: is the object sidebar shown? (the palette's "Toggle sidebar") */
  sidebarVisible: boolean;
  toggleSidebar: () => void;
}

/** True when a query tab linked to a saved query differs from the saved text. */
export function isQueryModified(tab: Tab): boolean {
  return tab.kind === "query" && !!tab.savedName && typeof tab.savedSql === "string" && tab.savedSql !== tab.sql;
}

/** Per-workspace query counter: never reused, even after tabs close. */
const queryCounters = new Map<string, number>();
/** In-flight opens, so a double click does not open two backend workspaces. */
const opening = new Map<string, Promise<void>>();
/** Live reconnects in flight, by workspace id. */
const reconnecting = new Map<string, Promise<void>>();

/**
 * Structure editing per dialect (mirror of `driver::structure_editing_ready`): each entry
 * turns on with the task that ships its driver (plan 2026-12-08 structure editing: Task 8
 * PostgreSQL, Task 9 MySQL and MariaDB, Task 10 SQLite). One entry per line, kept apart by
 * the comment lines, so those tasks merge without conflicts.
 */
export const STRUCTURE_EDITING: Record<Dialect, boolean> = {
  // SQL Server (plan 2026-12-08 SQL Server step 1): its structure is read-only.
  sqlServer: false,
  // ClickHouse (plan 2026-12-08 ClickHouse step 1): read-only structure.
  clickHouse: false,
  // Task 8
  postgres: false,
  // Task 9
  mySql: false,
  // Task 10
  sqlite: false,
};

/** Row editing in the grid per dialect (mirror of `driver::capabilities`). */
const GRID_EDITING: Record<Dialect, boolean> = {
  postgres: true,
  mySql: true,
  sqlite: true,
  sqlServer: true,
  clickHouse: false,
};

/** ER diagrams per dialect (mirror of `driver::capabilities`: the schema graph readers; no flag since #349). */
const DIAGRAMS: Record<Dialect, boolean> = {
  postgres: true,
  mySql: true,
  sqlite: true,
  sqlServer: false,
  clickHouse: false,
};

/** Dialects whose connection moves to another database of the server (the others use the schema). */
const SWITCHES_DATABASE: Record<Dialect, boolean> = {
  postgres: true,
  mySql: false,
  sqlite: false,
  sqlServer: true,
  // ClickHouse databases are schemas of one session (spec): no switch.
  clickHouse: false,
};

/** Nothing offered: the base an allowlist is written over, so a new capability starts off. */
const noCapabilities: Capabilities = {
  keyValue: false,
  sqlEditor: false,
  gridEditing: false,
  routines: false,
  ddl: false,
  foreignKeys: false,
  documents: false,
  databaseSwitch: false,
  throughput: false,
  structureEditing: false,
  boards: false,
  diagrams: false,
  users: false,
  processes: false,
  backup: false,
};

/**
 * ClickHouse (mirror of `driver::capabilities(ClickHouse)`, an allowlist over nothing): the SQL
 * editor, DDL text and the byte counter. Grid editing, structure editing, diagrams, boards,
 * users, processes, routines, foreign keys and the database switch stay off, and so does
 * any capability a later plan adds until a ClickHouse task turns it on here AND in Rust.
 */
export const clickHouseCapabilities: Capabilities = {
  ...noCapabilities,
  sqlEditor: true,
  ddl: true,
  throughput: true,
};

/** The capabilities of a SQL connection of `dialect` (mirror of `driver::capabilities`). */
export function sqlCapabilities(dialect: Dialect): Capabilities {
  if (dialect === "clickHouse") return { ...clickHouseCapabilities };
  return {
    keyValue: false,
    sqlEditor: true,
    gridEditing: GRID_EDITING[dialect],
    routines: true,
    ddl: true,
    foreignKeys: true,
    documents: false,
    databaseSwitch: SWITCHES_DATABASE[dialect],
    // A SQLite file has no network traffic.
    throughput: dialect !== "sqlite",
    structureEditing: STRUCTURE_EDITING[dialect],
    boards: false,
    diagrams: DIAGRAMS[dialect],
    // Off until the Users and Privileges dialog is complete (user management étape 1).
    users: false,
    processes: false,
    // Off until the backup plan's Task 12.
    backup: false,
  };
}

/** The capabilities of a document connection (mirror of `driver::capabilities(MongoDb)`). */
export const documentCapabilities: Capabilities = {
  keyValue: false,
  sqlEditor: false,
  gridEditing: false,
  routines: false,
  ddl: false,
  foreignKeys: false,
  documents: true,
  databaseSwitch: false,
  throughput: false,
  structureEditing: false,
  boards: false,
  diagrams: false,
  users: false,
  processes: false,
  backup: false,
};

/** The capabilities of a key-value connection (mirror of `driver::capabilities(Redis)`). */
export const keyValueCapabilities: Capabilities = {
  keyValue: true,
  sqlEditor: false,
  gridEditing: false,
  routines: false,
  ddl: false,
  foreignKeys: false,
  documents: false,
  databaseSwitch: false,
  throughput: true,
  structureEditing: false,
  boards: false,
  diagrams: false,
  users: false,
  processes: false,
  backup: false,
};

/**
 * Does an engine of this build offer capability `cap`: one the app can connect to (the SQL
 * dialects and MongoDB; Redis, SQL Server and ClickHouse only with their experimental flag), or
 * the connection of an open workspace (what it reported)? Settings lists the keymap actions
 * of a feature only then (`isActionListed`).
 */
export function engineOffers(
  cap: keyof Capabilities,
  flags: AppFlags,
  workspaces: readonly Pick<Workspace, "capabilities" | "dialect" | "kind">[],
): boolean {
  const dialects: Dialect[] = ["postgres", "mySql", "sqlite"];
  if (flags.sqlserver) dialects.push("sqlServer");
  if (flags.clickhouse) dialects.push("clickHouse");
  return (
    dialects.some((d) => sqlCapabilities(d)[cap]) ||
    documentCapabilities[cap] ||
    (flags.redis && keyValueCapabilities[cap]) ||
    workspaces.some((w) => capabilitiesOf(w)[cap])
  );
}

/**
 * What the interface may offer on `w`: what its connection reported, else (before its
 * first connect) the SQL capabilities of its dialect, the key-value capabilities for a
 * Redis connection, or the document capabilities (MongoDB, and a workspace without a
 * dialect nor a known driver).
 */
export function capabilitiesOf(w: Pick<Workspace, "capabilities" | "dialect" | "kind">): Capabilities {
  // A ClickHouse workspace (restored from the session, or reported by the backend) without
  // its experimental flag offers nothing: no entry point, whatever it reported.
  if ((w.kind === "clickHouse" || w.dialect === "clickHouse") && !useFlags.getState().clickhouse) return { ...noCapabilities };
  if (w.capabilities) return w.capabilities;
  if (w.dialect) return sqlCapabilities(w.dialect);
  return w.kind === "redis" ? keyValueCapabilities : documentCapabilities;
}

/**
 * What a saved connection of `kind` offers before it has opened (the connection form, which has
 * no workspace): the same rule as `capabilitiesOf` for a workspace that never connected.
 */
export function capabilitiesOfKind(kind: DriverKind): Capabilities {
  const dialect: Dialect | null = kind === "mongoDb" || kind === "redis" ? null : kind === "mariaDb" ? "mySql" : kind;
  return capabilitiesOf({ dialect, kind });
}

/**
 * Whether rows can be edited in the grid of workspace `w`: its connection's own report
 * (`capabilities`, set on connect) and nothing else. Fails closed: no workspace, or one whose
 * capabilities were never reported, is not editable (a fail-closed default: the app renders the grid only for a connected workspace, which always has them); the dialect
 * alone never says yes. The experimental-flag gate of `capabilitiesOf` applies.
 */
export function gridEditingOf(w: Pick<Workspace, "capabilities" | "dialect" | "kind"> | null | undefined): boolean {
  if (!w || !w.capabilities) return false;
  return capabilitiesOf(w).gridEditing === true;
}

/**
 * Whether the table changes of `w` (rows, or the structure) can be committed at all: Mod+S
 * and the toolbar's Commit act only where the connection edits rows or tables.
 */
export function canCommitChanges(w: Pick<Workspace, "capabilities" | "dialect" | "kind"> | null | undefined): boolean {
  return w ? gridEditingOf(w) || capabilitiesOf(w).structureEditing : false;
}

/**
 * Whether a connection with capabilities `c` has query tabs at all: a SQL editor, or a
 * command console (keys). Capabilities only: what the interface offers is `queryTabKind`,
 * which also wants the experimental flag of the console.
 */
export function canOpenQueryTab(c: Capabilities): boolean {
  return c.sqlEditor || c.keyValue;
}

/**
 * What a query tab of `w` is, and so whether the interface offers one: the SQL editor
 * ("sql"), the command console of a key-value workspace ("console"), or nothing (null).
 * THE gate of every entry point (Mod+T, Mod+E, the palette, the tab menu, the sidebar
 * footer, the toolbar, a new split pane, the empty pane's hint) and of what a query tab
 * renders. The console needs the experimental `redis` flag as well as the capability: a
 * restored Redis workspace is key-value by its driver before it ever connects
 * (`capabilitiesOf`), flag or not, and must show nothing of the console without it.
 * Components use `useQueryTabKind`, which follows the flag once the backend told it.
 */
export function queryTabKind(
  w: Pick<Workspace, "capabilities" | "dialect" | "kind">,
  flags: Pick<AppFlags, "redis"> = useFlags.getState(),
): "sql" | "console" | null {
  const c = capabilitiesOf(w);
  if (c.sqlEditor) return "sql";
  return c.keyValue && flags.redis ? "console" : null;
}

/** `queryTabKind` for a component: re-renders when the flags arrive. */
export function useQueryTabKind(w: Pick<Workspace, "capabilities" | "dialect" | "kind">): "sql" | "console" | null {
  return useFlags((flags) => queryTabKind(w, flags));
}

/**
 * Whether the workspace shows metrics boards: the capability, on a SQL connection only (a
 * widget is one SQL read; the backend refuses the others whatever the flag says).
 */
export function canOpenBoards(c: Capabilities): boolean {
  return c.boards && c.sqlEditor;
}

/**
 * The dialect of a workspace whose capabilities offer SQL. SQL components are only
 * rendered for those, so a missing dialect is a bug, not a state to show.
 */
export function sqlDialect(w: Pick<Workspace, "dialect">): Dialect {
  if (w.dialect === null) throw new Error("SQL component on a connection without SQL");
  return w.dialect;
}

export function defaultSchema(
  dialect: Dialect | null,
  schemas: string[],
  database: string | null,
): string | null {
  const pick = (name: string | null) => (name && schemas.includes(name) ? name : null);
  switch (dialect) {
    case "postgres":
      return pick("public") ?? schemas[0] ?? null;
    case "mySql":
      return pick(database) ?? schemas[0] ?? null;
    case "sqlite":
      return pick("main") ?? schemas[0] ?? null;
    case "sqlServer":
      return pick("dbo") ?? schemas[0] ?? null;
    case "clickHouse":
      // Databases play the schemas' part: the connection's database, else `default`.
      return pick(database) ?? pick("default") ?? schemas[0] ?? null;
    default:
      return schemas[0] ?? null;
  }
}

/**
 * The schema a key-value workspace opens on: the logical database of its connection
 * (`WorkspaceInfo.database`, "db<n>"), else db0.
 */
export function defaultKeyValueSchema(schemas: string[], database: string | null): string | null {
  const pick = (name: string | null) => (name && schemas.includes(name) ? name : null);
  return pick(database) ?? pick("db0") ?? schemas[0] ?? null;
}

const touch = (mru: string[], id: string) => [id, ...mru.filter((x) => x !== id)];

// ---- Split view: two panes (see `SplitLayout`) ----

/** The pane a tab belongs to when its workspace is split. */
export function paneOf(t: Tab): PaneIndex {
  return t.pane === 1 ? 1 : 0;
}

/** The pane the user works in (0 without a split). */
export function focusedPane(w: Workspace): PaneIndex {
  return w.split ? w.split.focused : 0;
}

/** The tabs of `pane`, in tab bar order (without a split: every tab in pane 0, none in 1). */
export function paneTabs(w: Workspace, pane: PaneIndex): Tab[] {
  if (!w.split) return pane === 0 ? w.tabs : [];
  return w.tabs.filter((t) => paneOf(t) === pane);
}

/** The active tab of `pane`. */
export function paneActiveTabId(w: Workspace, pane: PaneIndex): string | null {
  if (pane === focusedPane(w)) return w.activeTabId;
  return w.split?.otherActiveTabId ?? null;
}

/** The tabs of `pane`, most recently used first (the workspace's mru, filtered). */
export function paneMru(w: Workspace, pane: PaneIndex): string[] {
  const ids = new Set(paneTabs(w, pane).map((t) => t.id));
  return w.mru.filter((id) => ids.has(id));
}

const otherPane = (pane: PaneIndex): PaneIndex => (pane === 0 ? 1 : 0);

/** `pane` as the field of a tab (pane 0 is the absence of the field). */
const inPane = (pane: PaneIndex): { pane?: 1 } => (pane === 1 ? { pane: 1 } : {});

/** The tab without its pane (back in pane 0). */
function unpane(t: Tab): Tab {
  if (t.pane === undefined) return t;
  const copy = { ...t };
  delete copy.pane;
  return copy;
}

/** The pane of `t` in `w` (0 without a split). */
const paneIn = (w: Workspace, t: Tab): PaneIndex => (w.split ? paneOf(t) : 0);

function clampRatio(ratio: number): number {
  const r = Math.min(SPLIT_RATIO_MAX, Math.max(SPLIT_RATIO_MIN, ratio));
  return Math.round(r * 100) / 100;
}

/** `w` with `id` as the active tab of `pane`. */
function setPaneActive(w: Workspace, pane: PaneIndex, id: string | null): Workspace {
  if (pane === focusedPane(w)) return { ...w, activeTabId: id };
  return w.split ? { ...w, split: { ...w.split, otherActiveTabId: id } } : w;
}

/** Focuses the other pane: the two active tabs swap places. */
function swapFocus(w: Workspace): Workspace {
  if (!w.split) return w;
  const { focused, otherActiveTabId } = w.split;
  return {
    ...w,
    activeTabId: otherActiveTabId,
    split: { ...w.split, focused: otherPane(focused), otherActiveTabId: w.activeTabId },
  };
}

/** Focuses the pane of `tabId` when it is not the focused one. */
function focusOn(w: Workspace, tabId: string): Workspace {
  const t = w.tabs.find((x) => x.id === tabId);
  return w.split && t && paneOf(t) !== w.split.focused ? swapFocus(w) : w;
}

/**
 * The tab to activate in a pane whose active tab left: of `rest` (the pane's other tabs),
 * the most recently used, else the neighbour of the place it left (`idx`).
 */
function successor(mru: string[], rest: Tab[], idx: number): string | null {
  const ids = new Set(rest.map((t) => t.id));
  return mru.find((id) => ids.has(id)) ?? (rest[idx] ?? rest[idx - 1])?.id ?? null;
}

/**
 * At most one preview tab per pane: the pane's active tab, else its most recently used
 * preview tab, stays one; the others are pinned (no tab is closed).
 */
function onePreviewPerPane(w: Workspace): Workspace {
  const pin = new Set<string>();
  for (const pane of [0, 1] as const) {
    const previews = paneTabs(w, pane).filter((t) => t.kind === "table" && t.preview);
    if (previews.length < 2) continue;
    const act = paneActiveTabId(w, pane);
    const rank = (t: Tab) => {
      if (t.id === act) return -1;
      const i = w.mru.indexOf(t.id);
      return i < 0 ? Number.POSITIVE_INFINITY : i;
    };
    const keep = previews.reduce((best, t) => (rank(t) < rank(best) ? t : best));
    for (const t of previews) if (t !== keep) pin.add(t.id);
  }
  if (pin.size === 0) return w;
  return { ...w, tabs: w.tabs.map((t) => (t.kind === "table" && pin.has(t.id) ? { ...t, preview: false } : t)) };
}

/**
 * One pane again: the second pane's tabs after the first's, the focused pane's active tab
 * active (else the other pane's), one preview tab at most.
 */
function mergePanes(w: Workspace): Workspace {
  const tabs = [...paneTabs(w, 0), ...paneTabs(w, 1).map(unpane)];
  const activeTabId = w.activeTabId ?? w.split?.otherActiveTabId ?? null;
  return onePreviewPerPane({ ...w, tabs, activeTabId, split: null });
}

/**
 * Restores the split invariants (see `SplitLayout`) on a workspace from elsewhere (the
 * session, tests): a `pane` other than exactly 1 is dropped (the tab is in pane 0); a split
 * that makes no sense is dropped, its ratio clamped; a pane without tabs ends it; `pane: 1`
 * without a split is dropped; active tabs outside their pane are taken from the pane's mru;
 * extra preview tabs of a pane are pinned. A consistent workspace comes back unchanged (the
 * same object), so normalizing twice changes nothing more.
 */
export function normalizeSplit(w0: Workspace): Workspace {
  let w = w0;
  if (w.tabs.some((t) => t.pane !== undefined && t.pane !== 1)) {
    w = { ...w, tabs: w.tabs.map((t) => (t.pane === 1 ? t : unpane(t))) };
  }
  const s = w.split;
  if (s) {
    const valid = (s.direction === "right" || s.direction === "down") && (s.focused === 0 || s.focused === 1);
    const ratio = Number.isFinite(s.ratio) ? clampRatio(s.ratio) : SPLIT_RATIO_DEFAULT;
    if (!valid) w = { ...w, split: null };
    else if (ratio !== s.ratio) w = { ...w, split: { ...s, ratio } };
  }
  if (!w.split) {
    if (w.tabs.some((t) => t.pane !== undefined)) w = { ...w, tabs: w.tabs.map(unpane) };
  } else if (paneTabs(w, 0).length === 0 || paneTabs(w, 1).length === 0) {
    w = mergePanes(w);
  }
  for (const pane of w.split ? ([0, 1] as const) : ([0] as const)) {
    const tabs = paneTabs(w, pane);
    const act = paneActiveTabId(w, pane);
    if (act === null ? tabs.length === 0 : tabs.some((t) => t.id === act)) continue;
    w = setPaneActive(w, pane, paneMru(w, pane)[0] ?? tabs[0]?.id ?? null);
  }
  return onePreviewPerPane(w);
}

/**
 * The workspace without the tab `tabId` (its per-tab state is the caller's): its pane
 * activates its most recently used tab when the tab was active there; a split whose pane
 * it leaves empty ends.
 */
function withoutTab(w: Workspace, tabId: string): Workspace {
  const gone = w.tabs.find((t) => t.id === tabId);
  if (!gone) return w;
  const pane = paneIn(w, gone);
  const before = paneTabs(w, pane);
  const rest = before.filter((t) => t !== gone);
  const tabs = w.tabs.filter((t) => t !== gone);
  const mru = w.mru.filter((x) => x !== tabId && tabs.some((t) => t.id === x));
  const was = paneActiveTabId(w, pane);
  const act = was === tabId ? successor(mru, rest, before.indexOf(gone)) : was;
  const next = setPaneActive({ ...w, tabs, mru, nav: dropFromNav(w.nav, tabId) }, pane, act);
  return w.split && rest.length === 0 ? mergePanes(next) : next;
}

/**
 * Moves `tabId` to the end of the other pane, active and focused there, pinned (moving is a
 * deliberate gesture, like the first change that pins a preview tab). Without a split, it
 * opens a pane on the right. Unchanged for the only tab of its pane.
 */
function moveToOtherPane(w0: Workspace, tabId: string): Workspace {
  const tab = w0.tabs.find((t) => t.id === tabId);
  if (!tab) return w0;
  const from = paneIn(w0, tab);
  const source = paneTabs(w0, from);
  if (source.length < 2) return w0;
  const w = seeded(w0);
  const split: SplitLayout = w.split ?? {
    direction: "right",
    ratio: SPLIT_RATIO_DEFAULT,
    focused: 0,
    otherActiveTabId: null,
  };
  const was = paneActiveTabId(w, from);
  const rest = source.filter((t) => t !== tab);
  const left = was === tabId ? successor(w.mru, rest, source.indexOf(tab)) : was;
  const to = otherPane(from);
  const base = unpane(tab);
  const moved: Tab = base.kind === "table" ? { ...base, preview: false, ...inPane(to) } : { ...base, ...inPane(to) };
  const tabs = [...w.tabs.filter((t) => t !== tab), moved];
  return visit({ ...w, tabs, activeTabId: tabId, split: { ...split, focused: to, otherActiveTabId: left } }, tabId);
}

const sameObject = (a: ObjectRef, b: ObjectRef) => a.schema === b.schema && a.name === b.name;

/**
 * Does the tab show objects of the workspace's database under their names alone? Such a tab
 * closes when the workspace moves to another database (a switch, a reconnect on the default
 * one): it would show that database's objects under the old title.
 */
function shownOfDatabase(t: Tab): boolean {
  if (t.kind === "table") return true;
  // ER diagrams: the schema of the same name in another database is another schema.
  if (t.kind === "diagram") return true;
  return false;
}

/**
 * Why table tab `t` of `w` takes no edit and no commit now, else null (#725): its workspace
 * switches database (`switching`; the tab closes when the switch ends), or the tab was opened
 * on another database than the one the workspace shows (it should have closed with the
 * switch: a last defence, whatever kept it open). Other tabs: null.
 */
export function tabDatabaseLock(switching: boolean, w: Workspace, t: Tab): string | null {
  if (t.kind !== "table") return null;
  if (switching) return strings.workspace.switchingDatabaseTab;
  // #768: the saved connection was edited to reach another server and the workspace connected
  // again; the tab keeps its pending changes (they are the user's work) but commits nothing.
  if (t.target !== undefined && w.target !== undefined && t.target !== w.target) return strings.workspace.tabOnOtherServer;
  if (t.database !== undefined && t.database !== w.database) return strings.workspace.tabOnOtherDatabase(t.database);
  return null;
}

/** `tabDatabaseLock` of a tab, for a component (a string or null: a stable selector). */
export function useTabDatabaseLock(wsId: string, tabId: string): string | null {
  return useWorkspaces((s) => {
    const w = s.workspaces.find((x) => x.id === wsId);
    const t = w?.tabs.find((x) => x.id === tabId);
    return w && t ? tabDatabaseLock(s.switchingDatabase[wsId] !== undefined, w, t) : null;
  });
}

/** At most this many back / forward steps are kept per workspace. */
const NAV_MAX = 100;

function navEntry(w: Workspace, tabId: string): NavEntry {
  const t = w.tabs.find((x) => x.id === tabId);
  return t?.kind === "table" ? { tabId, object: t.object } : { tabId };
}

/** The workspace with a history, started at its active tab when it has none yet. */
function seeded(w: Workspace): Workspace {
  if (w.nav) return w;
  return {
    ...w,
    nav: w.activeTabId ? { entries: [navEntry(w, w.activeTabId)], index: 0 } : { entries: [], index: -1 },
  };
}

/**
 * Shows `tabId` (already in `w.tabs`, in the focused pane) as a visit: active, most recent,
 * and a new history step after the current one (the forward steps are dropped). Visiting the
 * current step again only refreshes it. `show` focuses the tab's pane first.
 */
function visit(w0: Workspace, tabId: string): Workspace {
  const w = seeded(w0);
  const nav = w.nav as NavHistory;
  const entry = navEntry(w, tabId);
  let next: NavHistory;
  if (nav.entries[nav.index]?.tabId === tabId) {
    next = { entries: nav.entries.map((e, i) => (i === nav.index ? entry : e)), index: nav.index };
  } else {
    const entries = [...nav.entries.slice(0, nav.index + 1), entry].slice(-NAV_MAX);
    next = { entries, index: entries.length - 1 };
  }
  return { ...w, activeTabId: tabId, mru: touch(w.mru, tabId), nav: next };
}

/** Visits `tabId`, focusing its pane first. */
function show(w: Workspace, tabId: string): Workspace {
  return visit(focusOn(seeded(w), tabId), tabId);
}

/** The history without the steps of a closed tab (the same tab twice in a row collapses). */
function dropFromNav(nav: NavHistory | undefined, tabId: string): NavHistory | undefined {
  if (!nav) return nav;
  const entries: NavEntry[] = [];
  let index = -1;
  nav.entries.forEach((e, i) => {
    if (e.tabId !== tabId && entries[entries.length - 1]?.tabId !== e.tabId) entries.push(e);
    if (i <= nav.index) index = entries.length - 1;
  });
  return { entries, index };
}

/**
 * The step `navigate(dir)` would take from `w`, or null: a step whose tab is open and not
 * shown, or whose table's preview tab was replaced (and the active tab does not show it).
 */
function navTarget(w: Workspace, dir: -1 | 1): { at: number; tab: Tab | null; entry: NavEntry } | null {
  const nav = w.nav;
  if (!nav) return null;
  const active = w.tabs.find((t) => t.id === w.activeTabId);
  for (let at = nav.index + dir; at >= 0 && at < nav.entries.length; at += dir) {
    const entry = nav.entries[at];
    const tab = w.tabs.find((t) => t.id === entry.tabId) ?? null;
    if (tab) {
      if (tab.id !== w.activeTabId) return { at, tab, entry };
    } else if (entry.object && !(active?.kind === "table" && sameObject(active.object, entry.object))) {
      return { at, tab: null, entry };
    }
  }
  return null;
}

/** Can `w` go back (-1) or forward (1) in its history? (The tab bar's arrows.) */
export function canNavigate(w: Workspace, dir: -1 | 1): boolean {
  return navTarget(w, dir) !== null;
}

/**
 * Puts `object` in a table tab of `w` without activating it: an open tab of it, in either
 * pane (pinned when opened without `preview`), else a new tab in the focused pane, in place
 * of that pane's preview tab for `preview`. `dropped`: the preview tab replaced.
 */
function placeTable(
  w: Workspace,
  object: ObjectRef,
  preview: boolean,
): { w: Workspace; tabId: string; dropped: string | null } {
  const existing = w.tabs.find((t) => t.kind === "table" && sameObject(t.object, object));
  if (existing) {
    const tabs =
      !preview && existing.kind === "table" && existing.preview
        ? w.tabs.map((t) => (t.id === existing.id ? { ...existing, preview: false } : t))
        : w.tabs;
    return { w: { ...w, tabs }, tabId: existing.id, dropped: null };
  }
  const pane = focusedPane(w);
  const tab: Tab = {
    id: crypto.randomUUID(),
    kind: "table",
    object,
    title: object.name,
    preview,
    database: w.database,
    ...(w.target !== undefined && { target: w.target }),
    ...inPane(pane),
  };
  const old = preview ? w.tabs.find((t) => t.kind === "table" && t.preview && paneIn(w, t) === pane) : undefined;
  if (old) {
    return {
      w: { ...w, tabs: w.tabs.map((t) => (t.id === old.id ? tab : t)), mru: w.mru.filter((x) => x !== old.id) },
      tabId: tab.id,
      dropped: old.id,
    };
  }
  return { w: { ...w, tabs: [...w.tabs, tab] }, tabId: tab.id, dropped: null };
}

/** Forgets the view state of a preview tab that another table replaced. */
function forgetReplaced(tabId: string) {
  useGridViews.getState().dropView(tabId);
  useChrome.getState().forget(tabId);
  // A collection tab (MongoDB): its query and results, a read in flight cancelled.
  useDocumentTabs.getState().drop(tabId);
}

/** The highest `n` of the query tabs titled `strings.workspace.queryTitle(n)`. */
function lastQueryNumber(tabs: Tab[]): number {
  let max = 0;
  for (const t of tabs) {
    if (t.kind !== "query") continue;
    const n = Number(/(\d+)\D*$/.exec(t.title)?.[1]);
    if (Number.isSafeInteger(n) && strings.workspace.queryTitle(n) === t.title) max = Math.max(max, n);
  }
  return max;
}

export const useWorkspaces = create<WorkspacesState>((set, get) => {
  const update = (wsId: string, fn: (w: Workspace) => Workspace) =>
    set((s) => ({ workspaces: s.workspaces.map((w) => (w.id === wsId ? fn(w) : w)) }));

  const doOpen = async (
    cfg: ConnectionConfig,
    password: string | null,
    sshSecret: string | null,
    acceptFingerprint: string | null,
  ) => {
    // Never before this page load's windowReady (#695): it would close what this opens.
    const pageLoad = whenPageReady();
    if (pageLoad) await pageLoad;
    const info = await ipc.workspaceOpen(cfg.id, password, sshSecret, acceptFingerprint);
    let schemas: string[];
    try {
      schemas = await ipc.schemasList(info.workspaceId);
    } catch (e) {
      void ipc.workspaceClose(info.workspaceId).catch(() => {});
      throw e;
    }
    const ws: Workspace = {
      id: info.workspaceId,
      connectionId: cfg.id,
      name: cfg.name,
      color: cfg.color,
      envTag: cfg.envTag,
      safeMode: cfg.safeMode ?? null,
      dialect: info.dialect,
      kind: cfg.kind,
      capabilities: info.capabilities,
      status: "connected",
      serverVersion: info.serverVersion,
      database: info.database,
      target: info.target,
      security: info.security,
      schemas,
      currentSchema: capabilitiesOf({ capabilities: info.capabilities, dialect: info.dialect, kind: cfg.kind }).keyValue
        ? defaultKeyValueSchema(schemas, info.database)
        : defaultSchema(info.dialect, schemas, cfg.database),
      tabs: [],
      activeTabId: null,
      mru: [],
    };
    queryCounters.delete(ws.id);
    set((s) => ({ workspaces: [...s.workspaces, ws], activeWorkspaceId: ws.id }));
  };

  const doCloseWorkspace = async (id: string) => {
    // Backend workspaceClose also closes the workspace's SQL sessions.
    queryCounters.delete(id);
    const closing = get().workspaces.find((w) => w.id === id);
    // A reconnect in flight closes the backend workspace when it ends: an open of the same
    // connection from now on must not join it.
    const dying = reconnecting.get(id);
    if (closing && dying && opening.get(closing.connectionId) === dying) opening.delete(closing.connectionId);
    const pendingFocus = get().focusTabId;
    if (pendingFocus && closing?.tabs.some((t) => t.id === pendingFocus)) set({ focusTabId: null });
    useChrome.getState().forget(id);
    for (const t of closing?.tabs ?? []) {
      useGridViews.getState().dropView(t.id);
      useChrome.getState().forget(t.id);
      useQueryRuns.getState().drop(t.id);
      usePendingChanges.getState().drop(t.id);
      // A board tab: its query in flight is cancelled and its runner ends (boardRuns), and
      // the board it showed is forgotten (boardDocs).
      useBoardRuns.getState().drop(t.id);
      useBoardDocs.getState().drop(t.id);
      // ER diagrams: the graph a diagram tab read goes with it, and its layout and view.
      useDiagramGraphs.getState().drop(t.id);
      useDiagramViews.getState().dropView(t.id);
      // A collection tab (MongoDB): its query and results, a read in flight cancelled.
      useDocumentTabs.getState().drop(t.id);
    }
    set((s) => {
      const idx = s.workspaces.findIndex((w) => w.id === id);
      const workspaces = s.workspaces.filter((w) => w.id !== id);
      const activeWorkspaceId =
        s.activeWorkspaceId === id
          ? (workspaces[Math.min(idx, workspaces.length - 1)]?.id ?? null)
          : s.activeWorkspaceId;
      const connectRequest = s.connectRequest?.workspaceId === id ? null : s.connectRequest;
      // #371: a SQL tab asked for on it is dropped, the offer closed.
      const queryTabAsk = s.queryTabAsk?.wsId === id ? null : s.queryTabAsk;
      const queryTabPending =
        closing && s.queryTabPending?.connectionId === closing.connectionId ? null : s.queryTabPending;
      return { workspaces, activeWorkspaceId, connectRequest, queryTabAsk, queryTabPending };
    });
    // A placeholder id means nothing to the backend; a workspace still connecting is
    // closed by its open when it arrives.
    if (closing?.status === "connected") await ipc.workspaceClose(id);
  };

  const doCloseTab = (wsId: string, tabId: string) => {
    const ws = get().workspaces.find((w) => w.id === wsId);
    const tab = ws?.tabs.find((t) => t.id === tabId);
    if (!ws || !tab) return;
    if (get().focusTabId === tabId) set({ focusTabId: null });
    if (tab.kind === "query" && tab.sqlSessionId) {
      void ipc.sqlSessionClose(tab.sqlSessionId)?.catch(() => {});
    }
    useGridViews.getState().dropView(tabId);
    useQueryRuns.getState().drop(tabId);
    usePendingChanges.getState().drop(tabId);
    useChrome.getState().forget(tabId);
    // A board tab: the only thing that ends its runner and closes its session (boardRuns);
    // the board it showed is forgotten with it (boardDocs).
    useBoardRuns.getState().drop(tabId);
    useBoardDocs.getState().drop(tabId);
    // ER diagrams: the graph a diagram tab read goes with it (a database switch and a
    // reconnect on another database close diagram tabs through here too), and its layout
    // and view.
    useDiagramGraphs.getState().drop(tabId);
    useDiagramViews.getState().dropView(tabId);
    // A collection tab (MongoDB): its query and results, a read in flight cancelled.
    useDocumentTabs.getState().drop(tabId);
    update(wsId, (w) => withoutTab(w, tabId));
  };

  /**
   * Connects a disconnected workspace in place: on success its placeholder id becomes
   * the backend id (tabs, their ids, mru and preview flags are kept); on failure it is
   * disconnected again and the error goes to the caller (the connect flow prompts).
   */
  const connectInPlace = async (
    placeholderId: string,
    cfg: ConnectionConfig,
    password: string | null,
    sshSecret: string | null,
    acceptFingerprint: string | null,
  ) => {
    const status = (st: WorkspaceStatus) =>
      update(placeholderId, (w) => ({ ...w, status: st, ...(st === "disconnected" && { security: null }) }));
    status("connecting");
    let info: WorkspaceInfo;
    let schemas: string[];
    try {
      const pageLoad = whenPageReady();
      if (pageLoad) await pageLoad;
      info = await ipc.workspaceOpen(cfg.id, password, sshSecret, acceptFingerprint);
    } catch (e) {
      status("disconnected");
      throw e;
    }
    /** The restored database that could not be selected again. */
    let unavailable: string | null = null;
    try {
      const wanted = get().workspaces.find((w) => w.id === placeholderId)?.database ?? null;
      // MySQL / SQLite carry the database in the schema; only PostgreSQL switches.
      if (info.capabilities.databaseSwitch && wanted && wanted !== info.database) {
        try {
          info = await ipc.workspaceSwitchDatabase(info.workspaceId, wanted);
        } catch {
          // Gone or refused: stay on the connection's default database (below: its
          // table tabs are closed and the user is told).
          unavailable = wanted;
        }
      }
      schemas = await ipc.schemasList(info.workspaceId);
    } catch (e) {
      void ipc.workspaceClose(info.workspaceId).catch(() => {});
      status("disconnected");
      throw e;
    }
    const newId = info.workspaceId;
    if (!get().workspaces.some((w) => w.id === placeholderId)) {
      // Closed by the user while connecting.
      void ipc.workspaceClose(newId).catch(() => {});
      return;
    }
    const counter = queryCounters.get(placeholderId);
    queryCounters.delete(placeholderId);
    if (counter !== undefined) queryCounters.set(newId, counter);
    const { dialect, capabilities } = info;
    const database = info.database;
    const target = info.target;
    /**
     * #768: the server the workspace reached before (null: not connected in this session). Another
     * one now means the saved connection was edited: its table tabs were opened on another server.
     */
    const before = get().workspaces.find((w) => w.id === placeholderId)?.target ?? null;
    set((s) => ({
      workspaces: s.workspaces.map((w) =>
        w.id === placeholderId
          ? normalizeSplit({
              ...w,
              id: newId,
              dialect,
              kind: cfg.kind,
              capabilities,
              status: "connected",
              serverVersion: info.serverVersion,
              database,
              target,
              security: info.security,
              schemas,
              // A tab that recorded its database keeps it, whatever the workspace connects to
              // now (#725): on another database it is locked, and closes just below. Only a
              // tab with none (restored from a session saved before the field, no pending
              // change) takes the one the workspace connected to. The same for its target
              // (#768): on another server it is locked, and closes below unless it holds
              // pending changes.
              tabs: w.tabs.map((t) =>
                t.kind === "table" && (t.database === undefined || t.target === undefined)
                  ? { ...t, database: t.database === undefined ? database : t.database, target: t.target ?? target }
                  : t,
              ),
              currentSchema:
                w.currentSchema !== null && schemas.includes(w.currentSchema)
                  ? w.currentSchema
                  : capabilitiesOf({ capabilities, dialect, kind: cfg.kind }).keyValue
                    ? defaultKeyValueSchema(schemas, database)
                    : defaultSchema(dialect, schemas, cfg.database),
              ...(unavailable !== null && {
                notice: strings.session.databaseFallback(unavailable, database),
              }),
            })
          : w,
      ),
      activeWorkspaceId: s.activeWorkspaceId === placeholderId ? newId : s.activeWorkspaceId,
      connectRequest:
        s.connectRequest?.workspaceId === placeholderId ? null : s.connectRequest,
      // An offer still open follows the workspace to its new id (accepting it now opens the tab).
      queryTabAsk: s.queryTabAsk?.wsId === placeholderId ? { ...s.queryTabAsk, wsId: newId } : s.queryTabAsk,
    }));
    // #768: the connection now reaches another server. Its table and diagram tabs show the old
    // one's objects: closed, except a table tab holding pending changes, which stays locked
    // (`tabDatabaseLock`) with its changes until the user discards them or closes it (which
    // asks first). Nothing of it can be committed here: the backend refuses its target too.
    // Checked BEFORE the database fallback below (#767): another server is the stronger fact,
    // so a tab of another server is never handled as "moved to another database" (no question
    // at the reconnect, and its lock names the server).
    const tabs = get().workspaces.find((w) => w.id === newId)?.tabs ?? [];
    let kept: Tab[] = [];
    // A table tab records its own server: it is moved only when that one is not the target (a
    // connection pointed back at the original server unlocks the tab it had kept, #796). A tab
    // with no record of its own (a diagram) follows the workspace's previous server.
    const moved = tabs.filter(
      (t) => shownOfDatabase(t) && (t.kind === "table" ? t.target !== target : before !== null && before !== target),
    );
    if (moved.length > 0) {
      const { count } = usePendingChanges.getState();
      kept = moved.filter((t) => count(t.id) > 0 || get().isCommitting(newId, t.id));
      for (const t of moved) if (!kept.includes(t)) doCloseTab(newId, t.id);
      const notice = strings.workspace.otherServer(kept.length);
      update(newId, (w) => ({ ...w, notice: w.notice ? `${notice} ${w.notice}` : notice }));
    }
    if (unavailable !== null) {
      // Like a database switch: they would show the default database's tables under
      // the old titles. Query tabs stay (they open their own session). Several dirty ones get
      // ONE question (#767); a tab kept locked on another server (#768) is not asked about.
      const stale = get().workspaces.find((w) => w.id === newId)?.tabs ?? [];
      const onOtherServer = new Set(kept.map((t) => t.id));
      closeTabsAsking(newId, stale.filter((t) => shownOfDatabase(t) && !onOtherServer.has(t.id)).map((t) => t.id));
    }
  };

  /**
   * Closes `ids` (tabs of `wsId`). Tabs without pending changes close at once; those with
   * some get ONE question for the set (`closeRequest` with `tabIds`, as "Close others"), a
   * single one its own. One `closeTab` per tab would overwrite the single request (#767).
   */
  const closeTabsAsking = (wsId: string, ids: string[]) => {
    const dirty: string[] = [];
    for (const id of ids) {
      const t = get().workspaces.find((w) => w.id === wsId)?.tabs.find((x) => x.id === id);
      if (!t || get().isCommitting(wsId, id)) continue;
      if (t.kind === "table" && usePendingChanges.getState().count(id) > 0) dirty.push(id);
      else doCloseTab(wsId, id);
    }
    if (dirty.length === 1) get().closeTab(wsId, dirty[0]);
    else if (dirty.length > 1) {
      const counts = dirty.map((id) => usePendingChanges.getState().count(id));
      const count = counts.reduce((a, b) => a + b, 0);
      set({ closeRequest: { wsId, tabId: null, count, tabs: dirty.length, tabIds: dirty } });
    }
  };

  /** A grid commit runs or a cell editor is open in a tab of `w`: a reconnect would lose it. */
  const editingOrCommitting = (w: Workspace) => {
    const { editorOpen } = usePendingChanges.getState();
    return get().isCommitting(w.id) || w.tabs.some((t) => editorOpen[t.id] === true);
  };

  /** Forgets the SQL sessions of `wsId`'s query tabs (closed by the backend). */
  const forgetSessions = (wsId: string) =>
    update(wsId, (w) => ({
      ...w,
      tabs: w.tabs.map((t) => (t.kind === "query" && t.sqlSessionId ? { ...t, sqlSessionId: null } : t)),
    }));

  /** Opens the SQL tab `request` asks for (#371) and, with `run`, asks it to run its text. */
  const openRequested = (wsId: string, request: QueryTabRequest) => {
    const tabsOf = () => get().workspaces.find((x) => x.id === wsId)?.tabs ?? [];
    const before = new Set(tabsOf().map((t) => t.id));
    if (request.savedName !== undefined) get().openSavedQueryTab(wsId, request.savedName, request.sql ?? "");
    else get().openQueryTab(wsId, request.sql);
    if (!request.run) return;
    // Only the tab this request opened (or the saved query's linked tab): when none opened
    // (a refused engine), nothing runs, never another tab that happens to be active.
    const target = tabsOf().find((t) =>
      t.kind === "query" && (request.savedName !== undefined ? t.savedName === request.savedName : !before.has(t.id)),
    );
    if (target) useChrome.getState().requestRun(target.id);
  };

  const doReconnect = async (wsId: string) => {
    update(wsId, (w) => ({ ...w, status: "connecting" }));
    let info: WorkspaceInfo;
    let schemas: string[];
    try {
      info = await ipc.workspaceReconnect(wsId);
      schemas = await ipc.schemasList(wsId);
    } catch (e) {
      // Like a failed connect: disconnected, its id a placeholder from now on.
      void ipc.workspaceClose(wsId).catch(() => {});
      forgetSessions(wsId);
      update(wsId, (w) => ({ ...w, status: "disconnected", security: null }));
      throw e;
    }
    if (!get().workspaces.some((w) => w.id === wsId)) {
      // Closed by the user while reconnecting.
      void ipc.workspaceClose(wsId).catch(() => {});
      return;
    }
    forgetSessions(wsId);
    const { dialect, capabilities, database } = info;
    update(wsId, (w) => ({
      ...w,
      dialect,
      capabilities,
      status: "connected",
      serverVersion: info.serverVersion,
      database,
      // The same as before: a reconnect keeps the config the workspace was opened with.
      target: info.target,
      security: info.security,
      schemas,
      currentSchema:
        w.currentSchema !== null && schemas.includes(w.currentSchema)
          ? w.currentSchema
          : defaultSchema(dialect, schemas, database),
    }));
  };

  return {
    workspaces: [],
    activeWorkspaceId: null,
    connectRequest: null,

    openWorkspace: async (
      connectionId,
      password = null,
      sshSecret = null,
      acceptFingerprint = null,
    ) => {
      const existing = get().workspaces.find((w) => w.connectionId === connectionId);
      if (existing) set({ activeWorkspaceId: existing.id });
      if (existing?.status === "connected") return;
      const inflight = opening.get(connectionId);
      if (inflight) return inflight;
      const cfg = useConnections.getState().items.find((c) => c.id === connectionId);
      if (!cfg) throw { kind: "notFound", message: strings.workspace.openFailed };
      const p = (
        existing
          ? connectInPlace(existing.id, cfg, password, sshSecret, acceptFingerprint)
          : doOpen(cfg, password, sshSecret, acceptFingerprint)
      ).finally(() => opening.delete(connectionId));
      opening.set(connectionId, p);
      return p;
    },

    isCommitting: (wsId, tabId) => {
      const committing = usePendingChanges.getState().committing;
      if (tabId !== undefined) return committing[tabId] === true;
      const tabs = get().workspaces.find((w) => w.id === wsId)?.tabs ?? [];
      return tabs.some((t) => committing[t.id] === true);
    },

    closeWorkspace: async (id) => {
      if (get().isCommitting(id)) return;
      const tabs = get().workspaces.find((w) => w.id === id)?.tabs ?? [];
      const counts = tabs
        .filter((t) => t.kind === "table")
        .map((t) => usePendingChanges.getState().count(t.id))
        .filter((n) => n > 0);
      if (counts.length > 0) {
        const count = counts.reduce((a, b) => a + b, 0);
        set({ closeRequest: { wsId: id, tabId: null, count, tabs: counts.length } });
        return;
      }
      await doCloseWorkspace(id);
    },

    setActiveWorkspace: (id) => {
      set({ activeWorkspaceId: id });
      get().requestConnect(id);
    },

    setSchema: (wsId, schema) => update(wsId, (w) => ({ ...w, currentSchema: schema })),

    openTableTab: (wsId, object, opts) => {
      let dropped: string | null = null;
      update(wsId, (w) => {
        const r = placeTable(seeded(w), object, opts?.preview ?? false);
        dropped = r.dropped;
        return show(r.w, r.tabId);
      });
      if (dropped) forgetReplaced(dropped);
    },

    pinTab: (wsId, tabId) =>
      update(wsId, (w) => {
        const t = w.tabs.find((x) => x.id === tabId);
        if (!t || t.kind !== "table" || !t.preview) return w;
        return { ...w, tabs: w.tabs.map((x) => (x.id === tabId ? { ...t, preview: false } : x)) };
      }),

    retargetTable: (wsId, from, to) => {
      const ws = get().workspaces.find((w) => w.id === wsId);
      if (!ws || sameObject(from, to)) return;
      const shows = (t: Tab) => t.kind === "table" && sameObject(t.object, from);
      const shown = ws.tabs.filter(shows).map((t) => t.id);
      // All three stores change before React renders again (one batch).
      useGridViews.getState().retargetTrails(
        ws.tabs.map((t) => t.id),
        from,
        to,
      );
      usePendingChanges.getState().retargetObject(shown, from, to);
      update(wsId, (w) => ({
        ...w,
        tabs: w.tabs.map((t) =>
          t.kind === "table" && sameObject(t.object, from)
            ? { ...t, object: to, title: t.renamed || t.title !== t.object.name ? t.title : to.name }
            : t,
        ),
        nav: w.nav && {
          ...w.nav,
          entries: w.nav.entries.map((e) => (e.object && sameObject(e.object, from) ? { ...e, object: to } : e)),
        },
      }));
    },

    navigateTableTab: (wsId, tabId, object, view, trail, ahead) => {
      const tab = get().workspaces.find((w) => w.id === wsId)?.tabs.find((t) => t.id === tabId);
      if (tab?.kind !== "table") return;
      // Both stores change before React renders again (one batch).
      useGridViews.getState().setNavigation(tabId, view, trail, ahead);
      // A tab titled after its table follows it; a renamed one keeps its name (#154).
      const title = tab.renamed || tab.title !== tab.object.name ? tab.title : object.name;
      update(wsId, (w) => ({
        ...w,
        tabs: w.tabs.map((t) => (t.id === tabId && t.kind === "table" ? { ...t, object, title } : t)),
      }));
    },

    switchDatabase: async (wsId, database) => {
      // A second pick while one switch runs would be dropped: say so (#40).
      if (get().switchingDatabase[wsId] !== undefined) {
        throw { kind: "invalid", message: strings.workspace.switchDatabaseRunning };
      }
      // The switch closes the table tabs; one with pending changes would only ask to
      // discard them after the backend switched (and its commit would then write to the
      // same-named table of the new database). Refuse first, as the error the sidebar
      // and the palette already show.
      const pending = (get().workspaces.find((w) => w.id === wsId)?.tabs ?? [])
        .filter((t) => t.kind === "table")
        .reduce((n, t) => n + usePendingChanges.getState().count(t.id), 0);
      if (pending > 0) {
        throw { kind: "invalid", message: strings.workspace.switchDatabasePending(pending) };
      }
      // From here until the switch ends, the table tabs take no edit and no commit (#725):
      // nothing can be pending when they close below.
      set((s) => ({ switchingDatabase: { ...s.switchingDatabase, [wsId]: database } }));
      try {
        const info = await ipc.workspaceSwitchDatabase(wsId, database);
        const db = info.database ?? database;
        const stale = get().workspaces.find((w) => w.id === wsId)?.tabs ?? [];
        for (const t of stale) {
          if (shownOfDatabase(t)) get().closeTab(wsId, t.id);
        }
        // Database, schemas and schema change together (#40): the sidebar never lists the
        // old schema on the new database. The switch itself went through even when the
        // schemas fail: a notice says so, not "Could not switch database". Both updates
        // normalize the split: a pane left without tabs closes (#390).
        let schemas: string[];
        try {
          schemas = await ipc.schemasList(wsId);
        } catch (e) {
          const notice = strings.workspace.schemasFailedAfterSwitch(db, toAppError(e).message);
          update(wsId, (w) =>
            normalizeSplit({ ...w, database: db, security: info.security, schemas: [], currentSchema: null, notice }),
          );
          return;
        }
        update(wsId, (w) =>
          normalizeSplit({
            ...w,
            database: db,
            // A new browse connection: its own handshake (#612).
            security: info.security,
            schemas,
            currentSchema: defaultSchema(w.dialect, schemas, db),
          }),
        );
      } finally {
        set((s) => {
          const switchingDatabase = { ...s.switchingDatabase };
          delete switchingDatabase[wsId];
          return { switchingDatabase };
        });
      }
    },

    switchingDatabase: {},

    openQueryTab: (wsId, sql = "") => {
      // Fail closed: a ClickHouse workspace without its flag opens no query tab.
      const target = get().workspaces.find((x) => x.id === wsId);
      if (target?.kind === "clickHouse" && !canOpenQueryTab(capabilitiesOf(target))) return;
      const tabId = crypto.randomUUID();
      update(wsId, (w) => {
        const n = (queryCounters.get(wsId) ?? 0) + 1;
        queryCounters.set(wsId, n);
        const tab: Tab = {
          id: tabId,
          kind: "query",
          title: strings.workspace.queryTitle(n),
          sql,
          sqlSessionId: null,
          ...inPane(focusedPane(w)),
        };
        return visit({ ...w, tabs: [...w.tabs, tab] }, tab.id);
      });
      if (get().workspaces.some((w) => w.tabs.some((t) => t.id === tabId))) set({ focusTabId: tabId });
    },

    requestQueryTab: (wsId, request = {}) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (!w) return;
      if (w.status === "disconnected") set({ queryTabAsk: { wsId, request } });
      else openRequested(wsId, request);
    },

    queryTabAsk: null,

    confirmQueryTab: () => {
      const ask = get().queryTabAsk;
      set({ queryTabAsk: null });
      const w = ask && get().workspaces.find((x) => x.id === ask.wsId);
      if (!ask || !w) return;
      if (w.status === "disconnected") {
        set({
          queryTabPending: { connectionId: w.connectionId, request: ask.request },
          connectRequest: { workspaceId: w.id },
        });
      } else openRequested(w.id, ask.request);
    },

    cancelQueryTab: () => set({ queryTabAsk: null }),

    queryTabPending: null,

    settleQueryTab: (connectionId, ok) => {
      const pending = get().queryTabPending;
      if (pending?.connectionId !== connectionId) return;
      set({ queryTabPending: null });
      if (!ok) return;
      const w = get().workspaces.find((x) => x.connectionId === connectionId && x.status === "connected");
      if (!w) return;
      const onScreen = get().activeWorkspaceId === w.id;
      openRequested(w.id, { ...pending.request, run: pending.request.run === true && onScreen });
    },

    openBoardTab: (wsId) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (!w || !canOpenBoards(capabilitiesOf(w))) return;
      update(wsId, (x) => {
        const existing = x.tabs.find((t) => t.kind === "board");
        if (existing) return show(x, existing.id);
        // A new id each time: the runs of a closed board tab are never another tab's.
        const tab: Tab = {
          id: crypto.randomUUID(),
          kind: "board",
          title: strings.boards.tabTitle,
          boardId: null,
          ...inPane(focusedPane(x)),
        };
        return normalizeSplit(visit({ ...x, tabs: [...x.tabs, tab] }, tab.id));
      });
      get().requestConnect(wsId);
    },

    setBoardTabBoard: (wsId, tabId, boardId, title) => {
      const name = [...title.trim()].slice(0, MAX_NAME_CHARS).join("") || strings.boards.tabTitle;
      update(wsId, (w) => {
        const t = w.tabs.find((x) => x.id === tabId);
        if (t?.kind !== "board" || (t.boardId === boardId && t.title === name)) return w;
        return { ...w, tabs: w.tabs.map((x) => (x === t ? { ...t, boardId, title: name } : x)) };
      });
    },

    openDiagramTab: (wsId, schema) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (!w) return "";
      const isIt = (t: Tab) => t.kind === "diagram" && t.schema === schema;
      const tabId = w.tabs.find(isIt)?.id ?? crypto.randomUUID();
      update(wsId, (x) => {
        const open = x.tabs.find(isIt);
        if (open) return show(x, open.id);
        const tab: Tab = {
          id: tabId,
          kind: "diagram",
          title: strings.diagram.tab.title(schema),
          schema,
          ...inPane(focusedPane(x)),
        };
        return visit({ ...x, tabs: [...x.tabs, tab] }, tab.id);
      });
      return tabId;
    },

    focusTabId: null,
    clearFocusTab: () => set({ focusTabId: null }),

    closeTab: (wsId, tabId) => {
      const tab = get().workspaces.find((w) => w.id === wsId)?.tabs.find((t) => t.id === tabId);
      if (!tab || get().isCommitting(wsId, tabId)) return;
      const count = tab.kind === "table" ? usePendingChanges.getState().count(tabId) : 0;
      if (count > 0) {
        set({ closeRequest: { wsId, tabId, count, tabs: 1 } });
        return;
      }
      doCloseTab(wsId, tabId);
    },

    closeRequest: null,

    confirmClose: async () => {
      const req = get().closeRequest;
      set({ closeRequest: null });
      if (req?.tabIds) {
        for (const t of req.tabIds) if (!get().isCommitting(req.wsId, t)) doCloseTab(req.wsId, t);
        return;
      }
      if (!req || get().isCommitting(req.wsId, req.tabId ?? undefined)) return;
      if (req.tabId !== null) doCloseTab(req.wsId, req.tabId);
      else await doCloseWorkspace(req.wsId);
    },

    cancelClose: () => set({ closeRequest: null }),

    closeOtherTabs: (wsId, keepTabId) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      const keep = w?.tabs.find((t) => t.id === keepTabId);
      if (!w || !keep) return;
      const tabs = paneTabs(w, paneIn(w, keep));
      const others = tabs.filter((t) => t.id !== keepTabId && !get().isCommitting(wsId, t.id)).map((t) => t.id);
      const counts = others.map((id) => usePendingChanges.getState().count(id)).filter((n) => n > 0);
      if (counts.length > 0) {
        const count = counts.reduce((a, b) => a + b, 0);
        set({ closeRequest: { wsId, tabId: null, count, tabs: counts.length, tabIds: others } });
        return;
      }
      for (const id of others) doCloseTab(wsId, id);
    },

    closeTabs: (wsId, tabIds) => closeTabsAsking(wsId, tabIds),
    closeTableTabs: (wsId, object) => {
      const ws = get().workspaces.find((w) => w.id === wsId);
      if (!ws) return;
      const ids = ws.tabs.filter((t) => t.kind === "table" && sameObject(t.object, object)).map((t) => t.id);
      if (ids.length > 0) closeTabsAsking(wsId, ids);
    },

    renameTab: (wsId, tabId, title) => {
      const name = title.trim();
      const ws = get().workspaces.find((w) => w.id === wsId);
      const tab = ws?.tabs.find((t) => t.id === tabId);
      if (!name || !tab || tab.kind === "board") return false;
      update(wsId, (w) => ({
        ...w,
        tabs: w.tabs.map((t) =>
          t.id !== tabId ? t : t.kind === "table" ? { ...t, title: name, renamed: true } : { ...t, title: name },
        ),
      }));
      return true;
    },

    navigate: (wsId, dir) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      const target = w && navTarget(w, dir);
      if (!w || !target) return false;
      const { at, tab, entry } = target;
      let dropped: string | null = null;
      update(wsId, (x) => {
        const nav = x.nav as NavHistory;
        if (tab) {
          const y = focusOn(x, tab.id);
          return { ...y, activeTabId: tab.id, mru: touch(y.mru, tab.id), nav: { ...nav, index: at } };
        }
        // Its preview tab was replaced: the table comes back in the (focused pane's) preview tab.
        const r = placeTable(x, entry.object as ObjectRef, true);
        dropped = r.dropped;
        const y = focusOn(r.w, r.tabId);
        const entries = nav.entries.map((e, i) => (i === at ? { ...e, tabId: r.tabId } : e));
        return { ...y, activeTabId: r.tabId, mru: touch(y.mru, r.tabId), nav: { entries, index: at } };
      });
      if (dropped) forgetReplaced(dropped);
      get().requestConnect(wsId);
      return true;
    },

    cycleTab: (wsId, dir) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      const tabs = w ? paneTabs(w, focusedPane(w)) : [];
      if (!w || tabs.length === 0) return;
      const i = tabs.findIndex((t) => t.id === w.activeTabId);
      const n = tabs.length;
      const next = i < 0 ? (dir > 0 ? 0 : n - 1) : (i + dir + n) % n;
      get().activateTab(wsId, tabs[next].id);
    },

    activateTabAt: (wsId, index) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      const tab = w && paneTabs(w, focusedPane(w))[index];
      if (tab) get().activateTab(wsId, tab.id);
    },

    splitPane: (wsId, direction) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (!w) return;
      if (w.split) {
        if (w.split.direction !== direction) update(wsId, (x) => (x.split ? { ...x, split: { ...x.split, direction } } : x));
        return;
      }
      update(wsId, (x) => ({
        ...seeded(x),
        activeTabId: null,
        split: { direction, ratio: SPLIT_RATIO_DEFAULT, focused: 1, otherActiveTabId: x.activeTabId },
      }));
      // A disconnected workspace gets an empty pane, not a dead SQL tab (#371).
      if (queryTabKind(w) !== null && w.status !== "disconnected") get().openQueryTab(wsId);
    },

    closeSplit: (wsId) => {
      if (get().workspaces.find((x) => x.id === wsId)?.split) update(wsId, mergePanes);
    },

    toggleSplit: (wsId) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (w?.split) get().closeSplit(wsId);
      else if (w) get().splitPane(wsId, "right");
    },

    focusPane: (wsId, pane) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (w?.split && w.split.focused !== pane) update(wsId, swapFocus);
    },

    focusOtherPane: (wsId) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (w?.split) get().focusPane(wsId, otherPane(w.split.focused));
    },

    moveTabToOtherPane: (wsId, tabId) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (w && moveToOtherPane(w, tabId) !== w) update(wsId, (x) => moveToOtherPane(x, tabId));
    },

    setSplitRatio: (wsId, ratio) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (!w?.split || !Number.isFinite(ratio) || clampRatio(ratio) === w.split.ratio) return;
      update(wsId, (x) => (x.split ? { ...x, split: { ...x.split, ratio: clampRatio(ratio) } } : x));
    },

    activateTab: (wsId, tabId) => {
      update(wsId, (w) => (w.tabs.some((t) => t.id === tabId) ? show(w, tabId) : w));
      get().requestConnect(wsId);
    },

    updateTab: (wsId, tabId, patch) =>
      update(wsId, (w) => ({
        ...w,
        tabs: w.tabs.map((t) => (t.id === tabId && t.kind === "query" ? { ...t, ...patch } : t)),
      })),

    dismissNotice: (wsId) => update(wsId, (w) => ({ ...w, notice: null })),

    restoreWorkspaces: (list, activeId) => {
      const open = new Set(get().workspaces.map((w) => w.connectionId));
      const added: Workspace[] = [];
      for (const w of list) {
        if (open.has(w.connectionId)) continue;
        open.add(w.connectionId);
        added.push(normalizeSplit(w));
        queryCounters.set(w.id, lastQueryNumber(w.tabs));
      }
      set((s) => ({
        workspaces: [...s.workspaces, ...added],
        activeWorkspaceId:
          s.activeWorkspaceId ??
          (added.some((w) => w.id === activeId) ? activeId : (added[0]?.id ?? null)),
      }));
    },

    requestConnect: (wsId) => {
      if (get().workspaces.find((w) => w.id === wsId)?.status === "disconnected") {
        set({ connectRequest: { workspaceId: wsId } });
      }
    },

    clearConnectRequest: () => set({ connectRequest: null }),

    reconnect: (wsId) => {
      const w = get().workspaces.find((x) => x.id === wsId);
      if (!w) return;
      if (w.status === "disconnected") return get().requestConnect(wsId);
      if (w.status !== "connected" || get().switchingDatabase[wsId] !== undefined || reconnecting.has(wsId)) return;
      if (editingOrCommitting(w)) {
        update(wsId, (x) => ({ ...x, notice: strings.workspace.reconnectBusy }));
        return;
      }
      const runs = useQueryRuns.getState().runs;
      // A console (key-value workspace) is a query tab too: its batch is running work.
      const consoles = useConsoleRuns.getState().tabs;
      const isRunning = (tabId: string) => runs[tabId]?.running === true || consoles[tabId]?.running === true;
      const queries = w.tabs.filter((t) => t.kind === "query");
      const running = queries.filter((t) => isRunning(t.id)).length;
      // A run whose session is still opening has none yet, and loses it all the same.
      const sessions = queries.filter((t) => (t.kind === "query" && t.sqlSessionId) || isRunning(t.id)).length;
      if (sessions > 0) {
        set({ reconnectAsk: { wsId, running, sessions } });
        return;
      }
      set({ connectRequest: { workspaceId: wsId, live: true } });
    },

    reconnectAsk: null,

    confirmReconnect: () => {
      const ask = get().reconnectAsk;
      set({ reconnectAsk: null });
      if (ask) set({ connectRequest: { workspaceId: ask.wsId, live: true } });
    },

    cancelReconnect: () => set({ reconnectAsk: null }),

    reconnectWorkspace: (wsId) => {
      const inflight = reconnecting.get(wsId);
      if (inflight) return inflight;
      const w = get().workspaces.find((x) => x.id === wsId);
      if (w?.status !== "connected" || get().switchingDatabase[wsId] !== undefined || editingOrCommitting(w)) {
        return Promise.resolve();
      }
      // An open of the same connection meanwhile joins it (openWorkspace).
      const p: Promise<void> = doReconnect(wsId).finally(() => {
        reconnecting.delete(wsId);
        if (opening.get(w.connectionId) === p) opening.delete(w.connectionId);
      });
      reconnecting.set(wsId, p);
      opening.set(w.connectionId, p);
      return p;
    },

    openSavedQueryTab: (wsId, name, sql) =>
      update(wsId, (w) => {
        const linked = w.tabs.find((t) => t.kind === "query" && t.savedName === name);
        if (linked) return show(w, linked.id);
        const tab: Tab = {
          id: crypto.randomUUID(),
          kind: "query",
          title: name,
          sql,
          sqlSessionId: null,
          savedName: name,
          savedSql: sql,
          ...inPane(focusedPane(w)),
        };
        return visit({ ...w, tabs: [...w.tabs, tab] }, tab.id);
      }),

    sidebarVisible: true,
    toggleSidebar: () => set((s) => ({ sidebarVisible: !s.sidebarVisible })),
  };
});

// A preview tab is pinned by the first change the user makes in it (Plan 4, ruling R1), so
// a single click in the sidebar never replaces it: a sort, page or filter change and a
// foreign key navigation (its grid view and trail) here, a pending edit below. The page
// size the grid latches into the view when it mounts (Plan 5 settings) is not a user change.
const userView = (v: GridView | undefined) =>
  JSON.stringify([
    v?.page ?? 0,
    v?.sort ?? null,
    v?.filters ?? [],
    v?.combine ?? "and",
    v?.limit ?? null,
    v?.startOffset ?? 0,
  ]);
useGridViews.subscribe((state, prev) => {
  for (const tabId of Object.keys(state.views)) {
    const navigated = state.trails[tabId] !== prev.trails[tabId];
    if (!navigated && userView(state.views[tabId]) === userView(prev.views[tabId])) continue;
    for (const w of useWorkspaces.getState().workspaces) {
      if (w.tabs.some((t) => t.id === tabId && t.kind === "table" && t.preview)) {
        useWorkspaces.getState().pinTab(w.id, tabId);
      }
    }
  }
});

usePendingChanges.subscribe((state, prev) => {
  for (const tabId of Object.keys(state.tabs)) {
    if (state.tabs[tabId] === prev.tabs[tabId] || usePendingChanges.getState().count(tabId) === 0) {
      continue;
    }
    for (const w of useWorkspaces.getState().workspaces) {
      if (w.tabs.some((t) => t.id === tabId && t.kind === "table" && t.preview)) {
        useWorkspaces.getState().pinTab(w.id, tabId);
      }
    }
  }
});

// A collection tab's query and results (documentTabs) go with the tab on every path, its
// reads in flight cancelled: the store's own closes drop them themselves; this is for any
// other way a tab leaves the store. A tab that changes pane, or whose workspace connects
// under a new id, keeps its id and so its results.
useWorkspaces.subscribe((state, prev) => {
  if (state.workspaces === prev.workspaces) return;
  const docs = useDocumentTabs.getState();
  const held = new Set([...Object.keys(docs.tabs), ...Object.keys(docs.queries)]);
  if (held.size === 0) return;
  const now = new Set(state.workspaces.flatMap((w) => w.tabs.map((t) => t.id)));
  const before = new Set(prev.workspaces.flatMap((w) => w.tabs.map((t) => t.id)));
  for (const tabId of held) {
    if (before.has(tabId) && !now.has(tabId)) docs.drop(tabId);
  }
});

// The pending changes store asks where a tab is (it cannot import this one).
setTabLookup((tabId) => {
  const s = useWorkspaces.getState();
  for (const w of s.workspaces) {
    const t = w.tabs.find((x) => x.id === tabId);
    if (t) {
      return {
        workspaceId: w.id,
        title: t.title,
        pane: paneIn(w, t),
        database: t.kind === "table" ? (t.database ?? null) : null,
        target: t.kind === "table" ? (t.target ?? null) : null,
        lock: tabDatabaseLock(s.switchingDatabase[w.id] !== undefined, w, t),
      };
    }
  }
  // A tab of no workspace is closed: its leftovers belong to none.
  return null;
});

/**
 * What follows an applied structure commit (plan 2026-12-08, Task 13), once per commit
 * however many tabs and panes show the table: the sort and filters of every tab showing it
 * follow renamed columns and lose dropped ones, a renamed table is retargeted in every tab,
 * and the sidebar reloads its lists and columns. (The table's metadata reloads through
 * `useTableRevision`, the completion catalog through the catalog store.)
 */
function afterStructureCommit({ workspaceId, object, ops }: StructureCommit) {
  const ws = useWorkspaces.getState().workspaces.find((w) => w.id === workspaceId);
  if (!ws) return;
  const renames = dict<string>();
  const dropped: string[] = [];
  let renamedTo: string | null = null;
  for (const op of ops) {
    if (op.kind === "alterColumn" && op.patch.name !== undefined) renames[op.name] = op.patch.name;
    else if (op.kind === "dropColumn") dropped.push(op.name);
    else if (op.kind === "renameTable") renamedTo = op.name;
  }
  if (Object.keys(renames).length > 0 || dropped.length > 0) {
    for (const t of ws.tabs) {
      if (t.kind === "table" && sameObject(t.object, object)) useGridViews.getState().followColumns(t.id, renames, dropped);
    }
  }
  if (renamedTo !== null) useWorkspaces.getState().retargetTable(workspaceId, object, { schema: object.schema, name: renamedTo });
  useChrome.getState().requestReload(workspaceId);
}

usePendingChanges.subscribe((state, prev) => {
  if (state.structureCommits === prev.structureCommits) return;
  for (const [tabId, commit] of Object.entries(state.structureCommits)) {
    // Each commit is recorded once, as a new object: handled once.
    if (commit !== prev.structureCommits[tabId]) afterStructureCommit(commit);
  }
});

// A board tab's runs end with the tab, on every path, and the board it showed is forgotten
// with them. The store's own closes drop them themselves (`doCloseTab`, `doCloseWorkspace`);
// this is for any other way a tab that was in the store leaves it: its session, its runner
// and its document must never outlive it. A tab that only changes pane, or whose workspace
// connects under a new id, keeps its id and so its runs and its board.
useWorkspaces.subscribe((state, prev) => {
  if (state.workspaces === prev.workspaces) return;
  const running = Object.keys(useBoardRuns.getState().tabs);
  const shown = Object.keys(useBoardDocs.getState().tabs);
  if (running.length === 0 && shown.length === 0) return;
  const ids = (list: Workspace[]) => new Set(list.flatMap((w) => w.tabs.map((t) => t.id)));
  const before = ids(prev.workspaces);
  const now = ids(state.workspaces);
  const gone = (tabId: string) => before.has(tabId) && !now.has(tabId);
  for (const tabId of running) if (gone(tabId)) useBoardRuns.getState().drop(tabId);
  for (const tabId of shown) if (gone(tabId)) useBoardDocs.getState().drop(tabId);
});
