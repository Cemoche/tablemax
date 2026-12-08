import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR } from "../../lib/tooltip";
import type { ObjectRef } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { SESSION_KEY_NAME_MAX, parseSnapshot, snapshot } from "../../stores/session";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Tab, type Workspace, keyValueCapabilities, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { TabList } from "../workspace/TabList";
import { WorkspaceView } from "../workspace/WorkspaceView";
import { tabTitle } from "../workspace/tabInfo";
import { keyLabel } from "./keyDisplay";

// A key tab's title is its key's name in the store (`title === object.name`, nothing stored
// twice): any bytes, megabytes at worst. Everything that SHOWS a title goes through
// `tabTitle`, and the session does not write a key tab whose name is too long.
vi.mock("../../lib/ipc");
vi.mock("../sidebar/Sidebar", () => ({ Sidebar: () => null, useSidebarShortcuts: () => {} }));
vi.mock("../../lib/windowResize", () => ({ onWindowResized: vi.fn(async () => () => {}) }));

const BIG: ObjectRef = { schema: "db0", name: "session:" + "a".repeat(1024 * 1024) };
const HIDDEN: ObjectRef = { schema: "db0", name: "invoice\u202efdp.exe" };
const PLAIN: ObjectRef = { schema: "db0", name: "cart:1" };
const keyTab = (id: string, object: ObjectRef, over: Partial<Extract<Tab, { kind: "table" }>> = {}): Tab => ({
  id,
  kind: "table",
  object,
  title: object.name,
  preview: false,
  ...over,
});
const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "Cache",
  color: "swatch-1",
  envTag: "local",
  dialect: null,
  kind: "redis",
  capabilities: keyValueCapabilities,
  status: "connected",
  database: "0",
  schemas: ["db0"],
  currentSchema: "db0",
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});
const current = () => useWorkspaces.getState().workspaces[0];

beforeEach(() => {
  vi.resetAllMocks();
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
  useChrome.setState(useChrome.getInitialState());
  useConnections.setState({ items: [] });
  vi.mocked(ipc.keyInfo).mockResolvedValue({ key: "k", kind: "hash", ttlMs: null, length: 1, encoding: null, memoryBytes: null });
});

test("tab_title: a key tab is shown by its key's label; other tabs and renamed tabs keep their title", () => {
  const redis = ws();
  expect(tabTitle(keyTab("a", PLAIN), redis)).toBe("cart:1");
  expect(tabTitle(keyTab("a", HIDDEN), redis)).toBe("invoice\\xe2\\x80\\xaefdp.exe");
  expect(tabTitle(keyTab("a", BIG), redis)).toBe(keyLabel(BIG.name));
  // Two keys that differ only by a hidden character are two different titles.
  expect(tabTitle(keyTab("a", HIDDEN), redis)).not.toBe(tabTitle(keyTab("a", { schema: "db0", name: "invoicefdp.exe" }), redis));
  // Known by its driver only (a restored workspace before it connects).
  expect(tabTitle(keyTab("a", HIDDEN), ws({ capabilities: undefined }))).toBe("invoice\\xe2\\x80\\xaefdp.exe");
  // A tab the user named keeps the name typed.
  expect(tabTitle(keyTab("a", HIDDEN, { title: "my key", renamed: true }), redis)).toBe("my key");
  // A table of a SQL workspace and a SQL tab are untouched, whatever their name.
  const sql = ws({ dialect: "postgres", kind: "postgres", capabilities: sqlCapabilities("postgres") });
  expect(tabTitle(keyTab("a", { schema: "public", name: " odd\u00a0table " }), sql)).toBe(" odd\u00a0table ");
  expect(tabTitle({ id: "q", kind: "query", title: " Query 1 ", sql: "", sqlSessionId: null }, redis)).toBe(" Query 1 ");
});

test("megabyte_key_tab: a 1 MB key gives a title of a few hundred characters and a session snapshot under 10 KB", () => {
  useWorkspaces.setState({ workspaces: [ws()], activeWorkspaceId: "w1", closeRequest: null });
  const store = useWorkspaces.getState();
  store.openTableTab("w1", PLAIN);
  store.openTableTab("w1", BIG);
  const [plain, big] = current().tabs;
  // The state keeps the name once: the title is the very same string, not a copy of a megabyte.
  expect(big.kind === "table" && big.title === big.object.name).toBe(true);
  expect(current().activeTabId).toBe(big.id);
  expect(tabTitle(big, current()).length).toBeLessThanOrEqual(300);
  expect(tabTitle(big, current())).toMatch(/^session:a+… \(1,048,584 characters, #[0-9a-f]{16}\)$/);
  // The session: the tab of the megabyte key is left out, the rest is written as usual.
  const saved = snapshot(useWorkspaces.getState());
  const json = JSON.stringify(saved);
  expect(json.length).toBeLessThan(10_000);
  const back = parseSnapshot(json);
  expect(back?.workspaces[0].tabs).toEqual([{ kind: "table", object: PLAIN, preview: false }]);
  // The active tab was the one left out: the other one is the active tab that comes back.
  expect(back?.workspaces[0].activeTabIndex).toBe(0);
  expect(plain.id).not.toBe(big.id);
});

test("the session keeps a key tab up to the limit and drops it above, in a split too", () => {
  const atLimit: ObjectRef = { schema: "db0", name: "k".repeat(SESSION_KEY_NAME_MAX) };
  const over: ObjectRef = { schema: "db0", name: "k".repeat(SESSION_KEY_NAME_MAX + 1) };
  const one = snapshot({ workspaces: [ws({ tabs: [keyTab("a", atLimit), keyTab("b", over)], activeTabId: "a", mru: ["a", "b"] })], activeWorkspaceId: "w1" });
  expect(one.workspaces[0].tabs.map((t) => (t.kind === "table" ? t.object.name.length : 0))).toEqual([SESSION_KEY_NAME_MAX]);
  // The second pane held only the long key: the split is not written, the first pane stays.
  const split = snapshot({
    workspaces: [
      ws({
        tabs: [keyTab("a", PLAIN), keyTab("b", over, { pane: 1 })],
        activeTabId: "b",
        mru: ["b", "a"],
        split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "a" },
      }),
    ],
    activeWorkspaceId: "w1",
  });
  expect(split.workspaces[0].tabs).toEqual([{ kind: "table", object: PLAIN, preview: false }]);
  expect(split.workspaces[0].split).toBeUndefined();
  expect(split.workspaces[0].activeTabIndex).toBe(0);
  // A SQL table with a long name is not a key: stored as before.
  const sql = ws({ dialect: "postgres", kind: "postgres", capabilities: sqlCapabilities("postgres"), tabs: [keyTab("a", over)], activeTabId: "a", mru: ["a"] });
  expect(snapshot({ workspaces: [sql], activeWorkspaceId: "w1" }).workspaces[0].tabs).toHaveLength(1);
});

test("megabyte_key_tab_in_the_page: tab text, tooltip, close button, tab list and header hold the label, never the name", async () => {
  const tabs = [keyTab("t1", BIG), keyTab("t2", HIDDEN)];
  const workspace = ws({ tabs, activeTabId: "t1", mru: ["t1", "t2"] });
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: "w1", closeRequest: null });
  const { container } = render(<WorkspaceView workspace={workspace} />);
  await waitFor(() => expect(screen.getByRole("region", { name: strings.keyTab.header.label })).toBeInTheDocument());
  const label = keyLabel(BIG.name);
  const bar = screen.getByRole("tablist", { name: strings.workspace.tabsLabel });
  const tab = within(bar).getByRole("tab", { name: label });
  expect(tab.getAttribute(TIP_ATTR)).toBe(label);
  expect(within(bar).getByRole("tab", { name: "invoice\\xe2\\x80\\xaefdp.exe" })).toBeInTheDocument();
  const close = [...bar.querySelectorAll("button[aria-hidden]")].map((b) => b.getAttribute("aria-label"));
  expect(close).toEqual([strings.workspace.closeTab(label), strings.workspace.closeTab("invoice\\xe2\\x80\\xaefdp.exe")]);
  expect([...bar.querySelectorAll("button[aria-hidden]")][0].getAttribute(TIP_ATTR)).toBe(strings.workspace.closeTab(label));
  // The whole page with a megabyte key open: a few kilobytes, and no hidden character raw.
  expect(container.innerHTML.length).toBeLessThan(40_000);
  expect(container.textContent).not.toMatch(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f]/);
  // The tab list (the bar's menu of every tab) shows and filters by the same title.
  const list = render(<TabList workspace={workspace} />);
  fireEvent.click(within(list.container).getByRole("button", { name: strings.workspace.tabList }));
  const options = () => within(within(list.container).getByRole("listbox", { name: strings.workspace.tabListLabel })).getAllByRole("option");
  expect(options().map((o) => o.textContent)).toEqual([expect.stringContaining(label), expect.stringContaining("invoice\\xe2\\x80\\xaefdp.exe")]);
  expect(list.container.innerHTML.length).toBeLessThan(40_000);
  // "characters" is in the long key's label only; "fdp" in the other key's name only.
  const filter = within(list.container).getByRole("combobox", { name: strings.workspace.tabListFilter });
  fireEvent.change(filter, { target: { value: "characters" } });
  expect(options()).toHaveLength(1);
  fireEvent.change(filter, { target: { value: "fdp" } });
  expect(options().map((o) => o.textContent)).toEqual([expect.stringContaining("invoice\\xe2\\x80\\xaefdp.exe")]);
  expect(list.container.textContent).not.toMatch(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f]/);
});
