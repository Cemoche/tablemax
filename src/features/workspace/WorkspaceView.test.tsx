import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { KEYMAP_ACTIONS, SKIP_IN_EDITOR_ACTIONS, effectiveShortcuts } from "../../lib/keymap";
import { strings } from "../../lib/strings";
import type { Capabilities, ConnectionConfig } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { useFlags } from "../../stores/flags";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import {
  type Workspace,
  documentCapabilities,
  keyValueCapabilities,
  sqlCapabilities,
  useWorkspaces,
} from "../../stores/workspaces";
import { SettingsDialog } from "../settings/SettingsDialog";
import { TabContent, WorkspaceView } from "./WorkspaceView";

/** Elements whose tooltip (#109) is `label`. */
const byTooltip = (label: string) =>
  [...document.querySelectorAll<HTMLElement>("[data-tooltip]")].filter((e) => e.dataset.tooltip === label);

vi.mock("../../lib/ipc");
vi.mock("./ObjectSidebar", () => ({ ObjectSidebar: () => null }));
vi.mock("../editor/QueryTab", () => ({ QueryTab: () => <div data-testid="sql-editor" /> }));
vi.mock("../console/RedisConsoleTab", () => ({ RedisConsoleTab: () => <div data-testid="console" /> }));
vi.mock("../grid/TableDataTab", () => ({ TableDataTab: () => null }));
// The backup window has its own tests: here, only which workspace it is mounted for.
vi.mock("../backup/BackupDialog", () => ({
  BackupDialog: ({ workspace: w }: { workspace: Workspace }) => <div role="dialog" aria-label={`backup ${w.id}`} />,
}));

const workspace: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: ["public"],
  currentSchema: "public",
  tabs: [{ id: "a", kind: "query", title: "Query 1", sql: "", sqlSessionId: null }],
  activeTabId: "a",
  mru: ["a"],
};
const tabs = () => useWorkspaces.getState().workspaces[0].tabs;
const press = (init: KeyboardEventInit) =>
  act(() => {
    window.dispatchEvent(
      new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ctrlKey: true, ...init }),
    );
  });

beforeEach(() => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: "w1" });
  render(<WorkspaceView workspace={workspace} />);
});
afterEach(() => {
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  useSettings.setState({ settings: DEFAULT_SETTINGS });
});

test("the empty-workspace hint names the effective new-tab shortcut", () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "query.new": "Mod+Shift+N" } } });
  render(<WorkspaceView workspace={{ ...workspace, tabs: [], activeTabId: null, mru: [] }} />);
  expect(screen.getByText(strings.workspace.noTabsHint("Ctrl+Shift+N"))).toBeInTheDocument();
});

test("Mod+T opens a query tab and Mod+W closes the active tab", () => {
  renderLive({}); // the view follows the store, as in the app
  const ws = () => useWorkspaces.getState().workspaces[0];
  press({ code: "KeyT" });
  expect(tabs()).toHaveLength(2);
  const added = tabs()[1];
  expect(added).toMatchObject({ kind: "query" });
  expect(ws().activeTabId).toBe(added.id);
  press({ code: "KeyW" });
  // The new (active) tab went, not the first one, which is active again.
  expect(tabs().map((t) => t.id)).toEqual(["a"]);
  expect(ws().activeTabId).toBe("a");
});

test("neither fires on repeat", () => {
  press({ code: "KeyT", repeat: true });
  press({ code: "KeyW", repeat: true });
  expect(tabs()).toHaveLength(1);
});

test("neither fires while a modal is open", () => {
  const modal = document.createElement("div");
  modal.setAttribute("aria-modal", "true");
  document.body.appendChild(modal);
  press({ code: "KeyT" });
  press({ code: "KeyW" });
  expect(tabs()).toHaveLength(1);
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("a");
});

test("Ctrl+W with the Settings dialog open does not close the tab", () => {
  vi.mocked(ipc.appVersion).mockResolvedValue("1.2.3");
  render(<SettingsDialog onClose={() => {}} />);
  press({ code: "KeyW" });
  press({ code: "KeyT" });
  expect(tabs()).toHaveLength(1);
});

test("a custom new-tab combination opens a tab and the default no longer does", () => {
  act(() =>
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "query.new": "Mod+Shift+N" } } }),
  );
  press({ code: "KeyT" });
  expect(tabs()).toHaveLength(1);
  press({ code: "KeyN", shiftKey: true });
  expect(tabs()).toHaveLength(2);
});

test("a custom close-tab combination closes the tab; Mod+W no longer does", () => {
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "tab.close": "Mod+F4" } } }));
  press({ code: "KeyW" });
  expect(tabs()).toHaveLength(1);
  press({ code: "F4" });
  expect(tabs()).toHaveLength(0);
});

test("a held Mod+T opens exactly one tab", () => {
  press({ code: "KeyT" });
  for (let i = 0; i < 5; i++) press({ code: "KeyT", repeat: true });
  expect(tabs()).toHaveLength(2);
});

test("skip_in_editor (#41): of the global actions bound here, only SKIP_IN_EDITOR_ACTIONS ignore a key typed in a field", () => {
  // Every global action bound, the Process List's included (its connection lists its processes).
  renderForProcesses();
  const field = document.body.appendChild(document.createElement("textarea"));
  const prevented = (target: EventTarget) => {
    const e = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ctrlKey: true, code: "F12", key: "F12" });
    act(() => {
      target.dispatchEvent(e);
    });
    // A dialog the press opened (the Process List) is closed at once: under a modal no key acts.
    if (processList()) {
      act(() => {
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
      });
    }
    expect(processList()).toBeNull();
    return e.defaultPrevented;
  };
  const bound: string[] = [];
  const skipping: string[] = [];
  // Each global and SQL tab action in turn on Ctrl+F12: taken outside a field, then in one.
  for (const a of KEYMAP_ACTIONS.filter((x) => x.scope === "global" || x.scope === "queryTab")) {
    act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { [a.id]: "Mod+F12" } } }));
    if (!prevented(document.body)) continue; // bound elsewhere (App, the toolbar, the SQL tab…)
    bound.push(a.id);
    if (!prevented(field)) skipping.push(a.id);
  }
  expect(bound).toEqual(
    expect.arrayContaining(["query.new", "tab.close", "tab.next", "sidebar.search", "tab.goto1", "processes.open"]),
  );
  expect(skipping).toEqual(SKIP_IN_EDITOR_ACTIONS);
});

test("a hand-edited keymap entry with an unknown modifier falls back to the defaults; the view mounts (#41)", () => {
  // parseSpec throws on "Cmd": the entry must never reach useShortcut (no error boundary).
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "tab.next": "Ctrl+Tab Cmd+K" } } }));
  expect(() =>
    renderLive({
      tabs: [
        { id: "a", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
        { id: "b", kind: "query", title: "Query 2", sql: "", sqlSessionId: null },
      ],
      activeTabId: "a",
      mru: ["a", "b"],
    }),
  ).not.toThrow();
  expect(effectiveShortcuts("tab.next", useSettings.getState().settings.keymap)).toEqual(effectiveShortcuts("tab.next", {}));
  // The default alternate Ctrl+] still moves on; a plain K does nothing.
  press({ code: "KeyK", key: "k", ctrlKey: false });
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("a");
  press({ code: "BracketRight", key: "]" });
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("b");
});

/** Renders the store's workspace and keeps it in sync with the store. */
function renderLive(over: Partial<Workspace>) {
  cleanup();
  useWorkspaces.setState({ workspaces: [{ ...workspace, ...over }], activeWorkspaceId: "w1" });
  const Live = () => {
    const w = useWorkspaces((s) => s.workspaces[0]);
    return w ? <WorkspaceView workspace={w} /> : null;
  };
  render(<Live />);
}

test("a query tab on another database than the workspace shows a database badge", () => {
  renderLive({
    database: "other",
    tabs: [
      { id: "a", kind: "query", title: "Query 1", sql: "", sqlSessionId: "s1", database: "app" },
      { id: "b", kind: "query", title: "Query 2", sql: "", sqlSessionId: "s2", database: "other" },
      { id: "c", kind: "query", title: "Query 3", sql: "", sqlSessionId: null },
    ],
  });
  const badges = byTooltip(strings.workspace.tabDatabase("app"));
  expect(badges).toHaveLength(1);
  expect(badges[0]).toHaveTextContent("app");
  expect(screen.getByRole("tab", { name: /Query 1/ })).toContainElement(badges[0]);
  expect(byTooltip(strings.workspace.tabDatabase("other"))).toEqual([]);
});

test("a workspace notice is shown until dismissed", async () => {
  const notice = strings.session.databaseFallback("dropped", "app");
  renderLive({ notice });
  // The environment banner is a status too: pick the notice by its text.
  expect(screen.getByText(notice)).toHaveAttribute("role", "status");
  await userEvent.click(screen.getByRole("button", { name: strings.workspace.dismissNotice }));
  expect(screen.queryByText(notice)).toBeNull();
  expect(useWorkspaces.getState().workspaces[0].notice).toBeNull();
});

test("the workspace notice is announced: its status region exists before the text (#796)", async () => {
  renderLive({});
  const regions = screen.getAllByRole("status");
  const notice = strings.workspace.otherServer(1);
  act(() => useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, notice })) })));
  const filled = screen.getAllByRole("status").filter((r) => r.textContent === notice);
  // The element that carries the text was in the DOM, empty, before the text arrived.
  expect(filled).toHaveLength(1);
  expect(filled[0]).toHaveAccessibleName(strings.workspace.noticeLabel);
  expect(regions).toContain(filled[0]);
});

/** A connection without SQL (e.g. a document database). */
const NO_SQL: Capabilities = { ...documentCapabilities };

test("without the SQL editor capability there is no new SQL tab: no button, no Mod+T", () => {
  renderLive({ capabilities: NO_SQL, tabs: [], activeTabId: null, mru: [] });
  expect(screen.queryByRole("button", { name: strings.sidebar.newQuery })).toBeNull();
  press({ code: "KeyT" });
  expect(tabs()).toHaveLength(0);
});

test("with the SQL capabilities the sidebar's new SQL tab button and Mod+T stay", async () => {
  renderLive({ capabilities: { ...NO_SQL, sqlEditor: true, documents: false }, tabs: [], activeTabId: null, mru: [] });
  press({ code: "KeyT" });
  expect(tabs()).toHaveLength(1);
  await userEvent.click(screen.getByRole("button", { name: strings.sidebar.newQuery }));
  expect(tabs()).toHaveLength(2);
});

test("Mod+T and Mod+E on a disconnected workspace open no tab and offer to connect (#371)", () => {
  for (const code of ["KeyT", "KeyE"]) {
    renderLive({ status: "disconnected" });
    const before = tabs().length;
    useWorkspaces.setState({ queryTabAsk: null, connectRequest: null });
    press({ code });
    expect(tabs()).toHaveLength(before);
    expect(useWorkspaces.getState().queryTabAsk).toEqual({ wsId: "w1", request: {} });
    expect(useWorkspaces.getState().connectRequest).toBeNull();
  }
  useWorkspaces.setState({ queryTabAsk: null });
});

test("Mod+E opens the SQL editor in a new SQL tab", () => {
  press({ code: "KeyE" });
  expect(tabs()).toHaveLength(2);
  expect(tabs()[1].kind).toBe("query");
});

test("no environment banner above the workspace (the status pill shows it)", () => {
  expect(screen.queryByRole("status", { name: "Environment" })).toBeNull();
});

// ---- Task 4: tab shortcuts (spec §5.3) ----

const three = () =>
  renderLive({
    tabs: [
      { id: "a", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
      { id: "b", kind: "query", title: "Query 2", sql: "", sqlSessionId: null },
      { id: "c", kind: "query", title: "Query 3", sql: "", sqlSessionId: null },
    ],
    activeTabId: "a",
    mru: ["a", "c", "b"],
  });
const activeId = () => useWorkspaces.getState().workspaces[0].activeTabId;

test("ctrl_brackets_and_pageup_cycle_tabs: Ctrl+] / Ctrl+[ and Ctrl+PageDown / PageUp move in bar order", () => {
  three();
  press({ code: "BracketRight" });
  expect(activeId()).toBe("b");
  press({ code: "PageDown" });
  expect(activeId()).toBe("c");
  press({ code: "BracketRight" });
  expect(activeId()).toBe("a");
  press({ code: "BracketLeft" });
  expect(activeId()).toBe("c");
  press({ code: "PageUp" });
  expect(activeId()).toBe("b");
  // Ctrl+Shift+[ stays the previous workspace: the tab does not move.
  press({ code: "BracketLeft", shiftKey: true });
  expect(activeId()).toBe("b");
});

test("Ctrl+Tab keeps the most-recent order, Ctrl+] the bar order", () => {
  three();
  // MRU is a, c, b: Ctrl+Tab then releasing Ctrl goes to c (the bar order would give b).
  press({ code: "Tab" });
  act(() => {
    window.dispatchEvent(new KeyboardEvent("keyup", { key: "Control", code: "ControlLeft" }));
  });
  expect(activeId()).toBe("c");
});

test("a custom Next tab combination replaces Ctrl+] and Ctrl+PageDown too", () => {
  three();
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "tab.next": "Alt+N" } } }));
  press({ code: "BracketRight" });
  press({ code: "PageDown" });
  expect(activeId()).toBe("a");
});

test("ctrl_number_goes_to_tab: Ctrl+1…9 activate that tab; past the last, nothing", () => {
  three();
  press({ code: "Digit3" });
  expect(activeId()).toBe("c");
  press({ code: "Digit1" });
  expect(activeId()).toBe("a");
  press({ code: "Digit2" });
  expect(activeId()).toBe("b");
  press({ code: "Digit9" });
  expect(activeId()).toBe("b");
});

test("Alt+← / Alt+→ go back and forward in the workspace's tab history, not while typing", async () => {
  three();
  press({ code: "Digit3" });
  press({ code: "ArrowLeft", ctrlKey: false, altKey: true });
  expect(activeId()).toBe("a");
  press({ code: "ArrowRight", ctrlKey: false, altKey: true });
  expect(activeId()).toBe("c");
  const field = document.createElement("input");
  document.body.appendChild(field);
  field.focus();
  act(() => {
    field.dispatchEvent(
      new KeyboardEvent("keydown", { code: "ArrowLeft", key: "ArrowLeft", altKey: true, bubbles: true, cancelable: true }),
    );
  });
  expect(activeId()).toBe("c");
});

test("the active tab controls the tab content, a tabpanel named by the tab (Task 11)", () => {
  const tab = screen.getByRole("tab", { name: "Query 1" });
  const panel = screen.getByRole("tabpanel", { name: "Query 1" });
  expect(tab).toHaveAttribute("aria-controls", panel.id);
  expect(panel).toHaveAttribute("data-tab-content");
});

test("with no tab the content is no tabpanel", () => {
  cleanup();
  render(<WorkspaceView workspace={{ ...workspace, tabs: [], activeTabId: null, mru: [] }} />);
  const content = screen.getByLabelText(strings.workspace.tabContentLabel);
  expect(content).toHaveAttribute("data-tab-content");
  expect(content).not.toHaveAttribute("role");
  expect(content).not.toHaveAttribute("aria-labelledby");
});

// ---- Redis plan Task 11: a query tab of a key-value workspace is the command console ----

/** A connected Redis workspace. */
const KEY_VALUE: Partial<Workspace> = { dialect: null, kind: "redis", capabilities: keyValueCapabilities, schemas: ["db0"], currentSchema: "db0" };

/** The experimental `redis` flag for one test (off again when it ends). */
function redisFlag(on: boolean) {
  useFlags.setState({ redis: on });
  onTestFinished(() => useFlags.setState({ redis: false }));
}

test("ctrl_t_opens_a_console_on_key_value (and Mod+E, and the empty hint says so)", () => {
  redisFlag(true);
  renderLive({ ...KEY_VALUE, tabs: [], activeTabId: null, mru: [] });
  expect(screen.getByText(strings.console.noTabsHint("Ctrl+T"))).toBeInTheDocument();
  press({ code: "KeyT" });
  expect(tabs()).toHaveLength(1);
  // The same kind of tab as a SQL tab (spec R20): restore, tab bar, MRU and close work as they are.
  expect(tabs()[0]).toMatchObject({ kind: "query", title: expect.stringMatching(/^Query \d+$/), sql: "" });
  expect(screen.getByTestId("console")).toBeInTheDocument();
  expect(screen.queryByTestId("sql-editor")).toBeNull();
  press({ code: "KeyE" });
  expect(tabs()).toHaveLength(2);
});

test("query_tab_renders_console_on_key_value, and only there", () => {
  redisFlag(true);
  cleanup();
  const tab = workspace.tabs[0];
  const shown = (over: Partial<Workspace>) => {
    const r = render(<TabContent workspace={{ ...workspace, ...over }} tab={tab} />);
    const ids = [...r.container.querySelectorAll("[data-testid]")].map((e) => e.getAttribute("data-testid"));
    r.unmount();
    return ids;
  };
  expect(shown(KEY_VALUE)).toEqual(["console"]);
  // The capability decides, never the missing dialect: before its first connect a restored
  // Redis workspace is known by its driver.
  expect(shown({ dialect: null, kind: "redis", capabilities: undefined })).toEqual(["console"]);
  // Any other workspace (SQL, or what the backend reports without the `redis` flag: no
  // key-value capability) keeps the SQL editor: the console shows nowhere else.
  expect(shown({})).toEqual(["sql-editor"]);
  expect(shown({ capabilities: { ...keyValueCapabilities, keyValue: false, sqlEditor: true } })).toEqual(["sql-editor"]);
});

test("without the redis flag a Redis workspace shows nothing of the console: no hint, no tab on Mod+T or Mod+E, no content", () => {
  redisFlag(false);
  // Restored and never connected: key-value by its driver alone (`capabilitiesOf`), whatever the flag.
  const restored: Partial<Workspace> = { dialect: null, kind: "redis", capabilities: undefined, tabs: [], activeTabId: null, mru: [] };
  for (const over of [{ ...restored, status: "disconnected" as const }, { ...restored, status: "connected" as const }, { ...KEY_VALUE, tabs: [], activeTabId: null, mru: [] }]) {
    renderLive(over);
    expect(screen.queryByText(strings.console.noTabsHint("Ctrl+T"))).toBeNull();
    expect(screen.queryByText(strings.workspace.noTabsHint("Ctrl+T"))).toBeNull();
    press({ code: "KeyT" });
    press({ code: "KeyE" });
    expect(tabs()).toHaveLength(0);
    expect(screen.queryByTestId("console")).toBeNull();
  }
  // A query tab that is there all the same (an older session file) renders nothing: neither
  // the console, nor the SQL editor on a connection without SQL.
  cleanup();
  const r = render(<TabContent workspace={{ ...workspace, ...KEY_VALUE }} tab={workspace.tabs[0]} />);
  expect(r.container).toBeEmptyDOMElement();
  // The flag arriving (App asks the backend at start) shows the console without a remount.
  act(() => useFlags.setState({ redis: true }));
  expect(screen.getByTestId("console")).toBeInTheDocument();
});

test("tab_content_error_is_contained: a tab whose content throws (a table tab on a SQL workspace that lost its dialect) shows an error panel with Close tab, not a blank window", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const tab = { id: "t1", kind: "table" as const, object: { schema: "app", name: "users" }, title: "users", preview: false };
  // SQL capabilities without a dialect: `sqlDialect` throws while the table tab renders. (A
  // MongoDB collection no longer does: it has its own tab since Task 7.)
  renderLive({ dialect: null, kind: "postgres", capabilities: sqlCapabilities("postgres"), tabs: [tab], activeTabId: "t1", mru: ["t1"] });
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(strings.workspace.tabFailed);
  expect(alert).toHaveTextContent("SQL component on a connection without SQL");
  // The window around the tab is still drawn.
  expect(screen.getByRole("tablist", { name: strings.workspace.tabsLabel })).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: strings.workspace.tabFailedClose }));
  expect(tabs()).toEqual([]);
  expect(screen.queryByRole("alert")).toBeNull();
});

test("key_value_table_tab_renders_key_tab: the table tab of a key-value workspace is the key's tab, before any dialect; no other workspace shows it", async () => {
  const key = { schema: "db3", name: "user:1" };
  const tab = { id: "k1", kind: "table" as const, object: key, title: "user:1", preview: false };
  const open = { tabs: [tab], activeTabId: "k1", mru: ["k1"] };
  vi.mocked(ipc.keyInfo).mockResolvedValue({ key: "user:1", kind: "hash", ttlMs: null, length: 2, encoding: null, memoryBytes: null });
  const keyHeader = () => screen.queryByRole("region", { name: strings.keyTab.header.label });
  // A SQL workspace, connected (its capabilities) or restored (its dialect): the table tab as
  // before. Without a Redis connection, which only the `redis` flag allows, nothing of the key
  // tab is rendered and none of its commands is called.
  for (const over of [{}, { capabilities: sqlCapabilities("postgres") }, { dialect: "sqlite" as const, kind: "sqlite" as const }]) {
    renderLive({ ...over, ...open });
    expect(screen.getByRole("tabpanel", { name: "user:1" })).toBeEmptyDOMElement();
  }
  expect(ipc.keyInfo).not.toHaveBeenCalled();
  // Key-value as the connection reports it, even with a dialect left on the workspace.
  renderLive({ dialect: "postgres", capabilities: keyValueCapabilities, ...open });
  await waitFor(() => expect(keyHeader()).toBeInTheDocument());
  expect(ipc.keyInfo).toHaveBeenCalledTimes(1);
  expect(ipc.keyInfo).toHaveBeenCalledWith("w1", key);
  // And a Redis workspace known by its driver only (restored, then connected).
  renderLive({ dialect: null, kind: "redis", ...open });
  await waitFor(() => expect(keyHeader()).toBeInTheDocument());
  expect(ipc.keyInfo).toHaveBeenCalledTimes(2);
});

// ---- Process list entry points (process list plan, Task 5) ----

/** A connection that lists its server's processes, and the same one without it. */
const WITH_PROCESSES: Capabilities = { ...sqlCapabilities("postgres"), processes: true };
const WITHOUT_PROCESSES: Capabilities = { ...sqlCapabilities("postgres"), processes: false };
const processList = () => screen.queryByRole("dialog", { name: strings.processes.title });

/** The live view of a workspace, the dialog's backend calls answered. */
function renderForProcesses(over: Partial<Workspace> = {}) {
  vi.mocked(ipc.sqlSessionOpen).mockReset().mockResolvedValue("s1");
  vi.mocked(ipc.sqlSessionClose).mockReset().mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockReset().mockResolvedValue(undefined);
  vi.mocked(ipc.processesList).mockReset().mockResolvedValue({ processes: [], truncated: false });
  renderLive({ capabilities: WITH_PROCESSES, ...over });
}

/** Ctrl+. on the window; the event, to see whether the app took it. */
function pressPeriod(init: KeyboardEventInit = {}): KeyboardEvent {
  const e = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ctrlKey: true, code: "Period", key: ".", ...init });
  act(() => {
    window.dispatchEvent(e);
  });
  return e;
}

test("shortcut_opens_the_dialog: Ctrl+. shows the workspace's Process List, read on a session of its own", async () => {
  renderForProcesses();
  expect(processList()).toBeNull();
  expect(pressPeriod().defaultPrevented).toBe(true);
  const dialog = await screen.findByRole("dialog", { name: strings.processes.title });
  expect(dialog).toHaveAttribute("aria-modal", "true");
  // The workspace's own connection, named in the dialog.
  expect(dialog).toHaveAccessibleDescription("PG");
  await waitFor(() => expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1"));
  // The dialog is modal: the key does nothing more while it is open (no second dialog, no second session).
  pressPeriod();
  expect(screen.getAllByRole("dialog")).toHaveLength(1);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  await userEvent.keyboard("{Escape}");
  expect(processList()).toBeNull();
  // A held key opens it once.
  pressPeriod({ repeat: true });
  expect(processList()).toBeNull();
});

test("shortcut_does_nothing_without_the_capability: the key is not bound, and left to the system", () => {
  for (const over of [
    { capabilities: WITHOUT_PROCESSES },
    { dialect: "sqlite" as const, capabilities: sqlCapabilities("sqlite") },
    { dialect: null, capabilities: documentCapabilities, tabs: [], activeTabId: null, mru: [] },
  ]) {
    renderForProcesses(over);
    expect(pressPeriod().defaultPrevented, JSON.stringify(over.dialect)).toBe(false);
    expect(processList()).toBeNull();
    expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  }
});

test("shortcut_ignored_while_disconnected: nothing on a disconnected or connecting workspace, whose id is a placeholder", () => {
  for (const status of ["disconnected", "connecting"] as const) {
    renderForProcesses({ status });
    expect(pressPeriod().defaultPrevented, status).toBe(false);
    expect(processList()).toBeNull();
    expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  }
});

test("palette_request_opens_the_dialog: the palette's Process List asks through the chrome store", async () => {
  renderForProcesses();
  act(() => useChrome.getState().requestProcessList());
  expect(await screen.findByRole("dialog", { name: strings.processes.title })).toHaveAccessibleDescription("PG");
  await waitFor(() => expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1"));
  await userEvent.click(screen.getByRole("button", { name: strings.processes.close }));
  expect(processList()).toBeNull();
  // A request made before the view mounted opens nothing (a workspace shown later).
  renderForProcesses();
  expect(processList()).toBeNull();
});

test("the view offers its Process List to the palette only while it can show it (processListHost)", () => {
  const host = () => useChrome.getState().processListHost;
  renderForProcesses();
  expect(host()).toBe("w1");
  // The workspace disconnects, or its connection has no process list: the offer goes.
  act(() => useWorkspaces.setState({ workspaces: [{ ...useWorkspaces.getState().workspaces[0], status: "disconnected" }] }));
  expect(host()).toBeNull();
  renderForProcesses({ capabilities: WITHOUT_PROCESSES });
  expect(host()).toBeNull();
  // The connection list replaces the view (it unmounts): nobody would answer a request.
  renderForProcesses();
  expect(host()).toBe("w1");
  cleanup();
  expect(host()).toBeNull();
});

test("a Process List request is ignored without the capability or while not connected", () => {
  for (const over of [{ capabilities: WITHOUT_PROCESSES }, { status: "disconnected" as const }, { status: "connecting" as const }]) {
    renderForProcesses(over);
    act(() => useChrome.getState().requestProcessList());
    expect(processList()).toBeNull();
    expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  }
});

test("Ctrl+. does nothing while another modal dialog is open", () => {
  renderForProcesses();
  const modal = document.createElement("div");
  modal.setAttribute("aria-modal", "true");
  document.body.appendChild(modal);
  expect(pressPeriod().defaultPrevented).toBe(false);
  expect(processList()).toBeNull();
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
});

test("the Process List shortcut follows the keymap: a custom combination opens it, Ctrl+. no longer does", async () => {
  renderForProcesses();
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "processes.open": "Mod+Shift+." } } }));
  expect(pressPeriod().defaultPrevented).toBe(false);
  expect(processList()).toBeNull();
  // Shift+. types ">" on a US layout: still the "." key with Shift.
  expect(pressPeriod({ shiftKey: true, key: ">" }).defaultPrevented).toBe(true);
  expect(await screen.findByRole("dialog", { name: strings.processes.title })).toBeInTheDocument();
});

// ---- ER diagram tabs (plan 2026-12-08 ER diagrams, Task 8) ----

test("diagram_tab_renders_its_content", async () => {
  const d = strings.diagram.tab;
  const diagrams: Capabilities = { ...sqlCapabilities("postgres"), diagrams: true };
  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s1");
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.schemaGraph).mockResolvedValue({
    schema: "public",
    tables: [
      { name: "orders", columns: [], primaryKey: [], uniqueKeys: [] },
      { name: "users", columns: [], primaryKey: [], uniqueKeys: [] },
    ],
    links: [],
    notes: [],
  });
  renderLive({
    capabilities: diagrams,
    tabs: [...workspace.tabs, { id: "d", kind: "diagram", title: d.title("public"), schema: "public" }],
    activeTabId: "d",
    mru: ["d", "a"],
  });
  // The diagram tab's own content, in the panel its tab names: the read, then its counts.
  const panel = screen.getByRole("tabpanel", { name: "Diagram: public" });
  expect(panel).toHaveTextContent(d.reading);
  expect(await screen.findByText(d.counts(2, 0))).toBeInTheDocument();
  expect(ipc.schemaGraph).toHaveBeenCalledWith("s1", "public");
  // Not connected: the workspace's Reconnect stands in for it, as for every tab.
  cleanup();
  vi.mocked(ipc.sqlSessionOpen).mockClear();
  useConnections.setState({ items: [{ id: "c1", name: "PG" } as ConnectionConfig] });
  onTestFinished(() => useConnections.setState({ items: [] }));
  renderLive({
    status: "disconnected",
    tabs: [{ id: "d", kind: "diagram", title: d.title("public"), schema: "public" }],
    activeTabId: "d",
    mru: ["d"],
  });
  expect(screen.getByRole("button", { name: strings.session.reconnect })).toBeInTheDocument();
  expect(screen.queryByText(d.reading)).toBeNull();
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
});

test("status_connecting_message_is_a_status_region", () => {
  render(<WorkspaceView workspace={{ ...workspace, status: "connecting", tabs: [], activeTabId: null, mru: [] }} />);
  expect(screen.getByText(strings.session.connecting)).toHaveAttribute("role", "status");
});

test("backup_request_mounts_the_dialog_for_its_workspace", () => {
  const backupDialog = (wsId: string) => screen.queryByRole("dialog", { name: `backup ${wsId}` });
  const request = (wsId: string) => act(() => useChrome.getState().requestBackup(wsId));
  // Off (every engine until the backup plan's Task 12): a request does nothing.
  renderLive({ capabilities: sqlCapabilities("postgres") });
  request("w1");
  expect(backupDialog("w1")).toBeNull();
  // On: a request for another workspace does nothing; one for this workspace opens its window.
  renderLive({ capabilities: { ...sqlCapabilities("postgres"), backup: true } });
  request("w2");
  expect(backupDialog("w1")).toBeNull();
  request("w1");
  expect(backupDialog("w1")).toBeInTheDocument();
  // The window goes with the connection.
  act(() =>
    useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, status: "disconnected" as const })) })),
  );
  expect(backupDialog("w1")).toBeNull();
});
