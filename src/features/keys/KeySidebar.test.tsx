import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { ConnectionConfig, KeyEntry, KeyScan, KeyScanPage } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { KEY_CAP, useKeyBrowser } from "../../stores/keyBrowser";
import { useSidebar } from "../../stores/sidebar";
import { type Workspace, keyValueCapabilities, useWorkspaces } from "../../stores/workspaces";
import { inUnfocusedPane } from "../workspace/focusActiveTab";
import { PANE_ATTR } from "../workspace/tabDom";
import { KeySidebar, SEARCH_DELAY_MS } from "./KeySidebar";
import { LABEL_MAX } from "./keyLabel";
import { MAX_TREE_DEPTH, buildKeyTree } from "./keyTree";

vi.mock("../../lib/ipc");
// The real tree builder, counted (how often a Load all rebuilds the tree).
vi.mock("./keyTree", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./keyTree")>();
  return { ...actual, buildKeyTree: vi.fn(actual.buildKeyTree) };
});

const S = strings.keySidebar;

const connection = (separator = ":") =>
  ({ id: "c1", name: "Redis", kind: "redis", redis: { separator } }) as ConnectionConfig;

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "Redis",
  color: "swatch-1",
  envTag: "local",
  dialect: null,
  kind: "redis",
  capabilities: keyValueCapabilities,
  status: "connected",
  database: "db0",
  schemas: ["db0", "db1", "db2"],
  currentSchema: "db0",
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});

const entry = (key: string, kind = "string", ttlMs: number | null = null): KeyEntry => ({ key, kind, ttlMs });
const page = (keys: (string | KeyEntry)[], cursor = "0"): KeyScanPage => ({
  keys: keys.map((k) => (typeof k === "string" ? entry(k) : k)),
  cursor,
});
function deferred() {
  let resolve!: (p: KeyScanPage) => void;
  const promise = new Promise<KeyScanPage>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

const ws = () => useWorkspaces.getState().workspaces[0];
const lastScan = (): [string, string, KeyScan] => vi.mocked(ipc.keysScan).mock.calls.slice(-1)[0];
/** The key names of the open table tabs. */
const tabKeys = () => ws().tabs.map((t) => (t.kind === "table" ? t.object.name : null));
const items = () => screen.queryAllByRole("treeitem");
const item = (name: string | RegExp) => screen.getByRole("treeitem", { name });
const findItem = (name: string | RegExp) => screen.findByRole("treeitem", { name });
const status = () => screen.getByRole("status");
const button = (name: string) => screen.getByRole("button", { name });
const focused = () => document.activeElement as HTMLElement;

/** The sidebar of the store's workspace, like WorkspaceView shows it. */
function Harness() {
  const w = useWorkspaces((s) => s.workspaces[0]);
  return w ? <KeySidebar workspace={w} /> : null;
}

beforeEach(() => {
  vi.resetAllMocks();
  useKeyBrowser.setState({ scans: {}, keyspaces: {} });
  useSidebar.setState({ focusSearch: false });
  useChrome.setState({ reloads: {} });
  useConnections.setState({ items: [connection()] });
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  vi.mocked(ipc.keyspaceList).mockResolvedValue([
    { schema: "db0", keys: 1234, expires: 3 },
    { schema: "db1", keys: 1, expires: 0 },
    { schema: "db2", keys: 0, expires: 0 },
  ]);
  vi.mocked(ipc.keysScan).mockResolvedValue(
    page(["user:1", "user:2", entry("user:session:abc", "hash", 60_000), "cart:9", "zeta", "alpha"]),
  );
});

test("shows_databases_with_counts_and_switches: the picker lists db<n> · count and changes the schema", async () => {
  const slow = deferred();
  vi.mocked(ipc.keysScan).mockReturnValueOnce(slow.promise).mockResolvedValueOnce(page(["only:in:db1"]));
  render(<Harness />);
  const picker = screen.getByRole("combobox", { name: S.database }) as HTMLSelectElement;
  await waitFor(() =>
    expect([...picker.options].map((o) => o.textContent)).toEqual(["db0 · 1,234 keys", "db1 · 1 key", "db2 · 0 keys"]),
  );
  expect(picker.value).toBe("db0");
  expect(lastScan()).toEqual(["w1", "db0", { cursor: "0", search: "", kind: null }]);

  await userEvent.selectOptions(picker, "db1");
  expect(ws().currentSchema).toBe("db1");
  expect(await findItem(/^only, 1 key$/)).toBeInTheDocument();
  expect(lastScan()).toEqual(["w1", "db1", { cursor: "0", search: "", kind: null }]);
  // The page of db0, still in flight when the database changed, is dropped when it arrives.
  await act(async () => slow.resolve(page(["from:db0", "other"], "42")));
  expect(screen.queryByRole("treeitem", { name: /from|other/ })).toBeNull();
  expect(items()).toHaveLength(1);
  expect(status()).toHaveTextContent(S.loaded(1, 1));
});

test("the picker works before the counts are known, and when they cannot be read", async () => {
  vi.mocked(ipc.keyspaceList).mockRejectedValue({ kind: "query", message: "NOPERM this user has no permissions" });
  render(<Harness />);
  const picker = screen.getByRole("combobox", { name: S.database }) as HTMLSelectElement;
  expect([...picker.options].map((o) => o.textContent)).toEqual(["db0", "db1", "db2"]);
  expect(await screen.findByText(S.databasesFailed("NOPERM this user has no permissions"))).toBeInTheDocument();
  expect(await findItem(/^zeta/)).toBeInTheDocument();
  expect(status()).toHaveTextContent(S.loaded(6, null));
});

test("search_and_type_are_sent: the text (once the typing pauses) and the type go to the server scan", async () => {
  render(<Harness />);
  await findItem(/^zeta/);
  vi.mocked(ipc.keysScan).mockClear();
  vi.mocked(ipc.keysScan).mockResolvedValue(page(["user:1"]));
  await userEvent.type(screen.getByRole("searchbox", { name: S.searchLabel }), "USER");
  await waitFor(() => expect(lastScan()?.[2]).toEqual({ cursor: "0", search: "USER", kind: null }));
  // One scan for the word, not one per character.
  expect(ipc.keysScan).toHaveBeenCalledTimes(1);
  await waitFor(() => expect(items()).toHaveLength(1));

  await userEvent.selectOptions(screen.getByRole("combobox", { name: S.type }), "hash");
  await waitFor(() => expect(lastScan()[2]).toEqual({ cursor: "0", search: "USER", kind: "hash" }));
  await userEvent.selectOptions(screen.getByRole("combobox", { name: S.type }), S.allTypes);
  await waitFor(() => expect(lastScan()[2]).toEqual({ cursor: "0", search: "USER", kind: null }));
  expect(ipc.keysScan).toHaveBeenCalledTimes(3);
  expect(SEARCH_DELAY_MS).toBeGreaterThanOrEqual(200);
});

test("Ctrl+Shift+F's request focuses the key search", async () => {
  render(<Harness />);
  await findItem(/^zeta/);
  act(() => useSidebar.getState().requestSearchFocus());
  expect(screen.getByRole("searchbox", { name: S.searchLabel })).toHaveFocus();
});

test("click_previews_double_click_pins: a key opens as a table tab of its database, with its exact name", async () => {
  render(<Harness />);
  await userEvent.click(await findItem(/^user, 3 keys$/));
  const key = item(/^2, string$/);
  await userEvent.click(key);
  expect(ws().tabs).toHaveLength(1);
  expect(ws().tabs[0]).toMatchObject({ kind: "table", preview: true, object: { schema: "db0", name: "user:2" } });
  expect(key).toHaveAttribute("aria-selected", "true");
  // Another click replaces the preview; a double click pins.
  await userEvent.click(item(/^zeta, string$/));
  expect(ws().tabs).toHaveLength(1);
  expect(ws().tabs[0]).toMatchObject({ preview: true, object: { schema: "db0", name: "zeta" } });
  await userEvent.dblClick(item(/^zeta, string$/));
  expect(ws().tabs).toHaveLength(1);
  expect(ws().tabs[0]).toMatchObject({ preview: false, object: { schema: "db0", name: "zeta" } });
});

test("the tree: namespaces first with their loaded counts, type and expiry marks on the keys", async () => {
  render(<Harness />);
  const user = await findItem(/^user, 3 keys$/);
  expect(items().map((i) => i.getAttribute("aria-label"))).toEqual([
    "cart, 1 key",
    "user, 3 keys",
    "alpha, string",
    "zeta, string",
  ]);
  expect(user).toHaveAttribute("aria-expanded", "false");
  await userEvent.click(user);
  expect(user).toHaveAttribute("aria-expanded", "true");
  await userEvent.click(item(/^session, 1 key$/));
  const session = item(S.keyRow("abc", "hash", true));
  expect(session).toHaveAttribute("aria-level", "3");
  expect(session).toHaveTextContent("hash");
  expect(item(/^1, string$/)).toHaveAttribute("aria-level", "2");
  // A click on an open namespace closes it; its place is remembered while the sidebar is hidden.
  await userEvent.click(item(/^session, 1 key$/));
  expect(screen.queryByRole("treeitem", { name: /^abc/ })).toBeNull();
  expect([...useKeyBrowser.getState().scans.w1.expanded]).toEqual(["user:"]);
});

test("a flat list for a connection without separator", async () => {
  useConnections.setState({ items: [connection("")] });
  render(<Harness />);
  await findItem(/^zeta/);
  expect(items().map((i) => i.getAttribute("aria-label"))).toEqual([
    "alpha, string",
    "cart:9, string",
    "user:1, string",
    "user:2, string",
    "user:session:abc, hash, expires",
    "zeta, string",
  ]);
});

test("virtualized_100k_keys: 100,000 keys loaded, a few dozen rows in the DOM", async () => {
  vi.mocked(ipc.keyspaceList).mockResolvedValue([{ schema: "db0", keys: 250_000, expires: 0 }]);
  const keys = Array.from({ length: KEY_CAP }, (_, i) => `key${String(i).padStart(6, "0")}`);
  vi.mocked(ipc.keysScan).mockResolvedValue(page(keys, "0"));
  render(<Harness />);
  await findItem("key000000, string");
  expect(status()).toHaveTextContent("100,000 of 250,000 keys loaded");
  expect(items().length).toBeGreaterThan(10);
  expect(items().length).toBeLessThan(80);
  const tree = screen.getByRole("tree", { name: S.treeLabel });
  // The whole list is scrollable, and the rows follow the scroll.
  expect((tree.firstElementChild as HTMLElement).style.height).toBe(`${KEY_CAP * 24}px`);
  fireEvent.scroll(tree, { target: { scrollTop: 50_000 * 24 } });
  expect(item("key050000, string")).toHaveAttribute("aria-posinset", "50001");
  expect(item("key050000, string")).toHaveAttribute("aria-setsize", String(KEY_CAP));
  expect(screen.queryByRole("treeitem", { name: "key000030, string" })).toBeNull();
  expect(items().length).toBeLessThan(80);
  // End goes to the last key without rendering what is in between.
  const row = item("key050000, string");
  row.focus();
  await userEvent.keyboard("{End}");
  await waitFor(() => expect(focused()).toHaveAttribute("aria-label", "key099999, string"));
  expect(items().length).toBeLessThan(80);
});

test("the cap: more keys than KEY_CAP are not kept, a message says so, nothing more is asked", async () => {
  const keys = Array.from({ length: KEY_CAP + 500 }, (_, i) => `k${i}`);
  vi.mocked(ipc.keysScan).mockResolvedValue(page(keys, "77"));
  render(<Harness />);
  await waitFor(() => expect(status()).toHaveTextContent(S.capped(KEY_CAP)));
  expect(useKeyBrowser.getState().scans.w1.keys).toHaveLength(KEY_CAP);
  expect(button(S.loadMore)).toHaveAttribute("aria-disabled", "true");
  expect(button(S.loadAll)).toHaveAttribute("aria-disabled", "true");
  await userEvent.click(button(S.loadMore));
  await userEvent.click(button(S.loadAll));
  expect(ipc.keysScan).toHaveBeenCalledTimes(1);
});

test("loading and counts are said in a status region; Load more, Load all and Stop drive the scan", async () => {
  const first = deferred();
  const third = deferred();
  vi.mocked(ipc.keysScan)
    .mockReturnValueOnce(first.promise)
    .mockResolvedValueOnce(page(["b"], "2"))
    .mockReturnValueOnce(third.promise)
    .mockResolvedValue(page(["z"], "0"));
  render(<Harness />);
  expect(status()).toHaveTextContent(S.loading);
  expect(button(S.stop)).not.toHaveAttribute("aria-disabled");
  await act(async () => first.resolve(page(["a"], "1")));
  await waitFor(() => expect(status()).toHaveTextContent(S.loaded(1, 1234)));
  expect(status()).not.toHaveTextContent(S.scanning);
  expect(button(S.stop)).toHaveAttribute("aria-disabled", "true");

  await userEvent.click(button(S.loadMore));
  await waitFor(() => expect(status()).toHaveTextContent(S.loaded(2, 1234)));
  expect(ipc.keysScan).toHaveBeenCalledTimes(2);

  // Load all goes on page after page: the region says a scan runs, the count is shown
  // beside it, not in it. Stop ends it and drops the page in flight.
  await userEvent.click(button(S.loadAll));
  await waitFor(() => expect(ipc.keysScan).toHaveBeenCalledTimes(3));
  expect(status().textContent).toBe(S.scanning);
  expect(screen.getByText(S.loaded(2, 1234))).not.toBe(status());
  expect(status()).not.toContainElement(screen.getByText(S.loaded(2, 1234)));
  expect(button(S.loadAll)).toHaveAttribute("aria-disabled", "true");
  await userEvent.click(button(S.stop));
  expect(status()).not.toHaveTextContent(S.scanning);
  await act(async () => third.resolve(page(["c"], "3")));
  expect(status()).toHaveTextContent(S.loaded(2, 1234));
  expect(ipc.keysScan).toHaveBeenCalledTimes(3);

  // To the end.
  await userEvent.click(button(S.loadAll));
  await waitFor(() => expect(status()).toHaveTextContent(S.scanDone));
  expect(status()).toHaveTextContent(S.loaded(3, 1234));
  expect(button(S.loadMore)).toHaveAttribute("aria-disabled", "true");
});

/**
 * A scan of `pages` pages of `size` keys each (the last one ends it), every page a turn
 * later. `tick`: called when a page is asked for (a test moves its clock there). `served`
 * counts the pages given back.
 */
function mockPages(pages: number, size: number, tick: () => void = () => {}) {
  const progress = { asked: 0, served: 0 };
  vi.mocked(ipc.keysScan).mockImplementation(async () => {
    const at = progress.asked++;
    tick();
    await new Promise((r) => setTimeout(r, 0));
    progress.served++;
    return page(
      Array.from({ length: size }, (_, i) => `ns${(at * size + i) % 50}:key${at * size + i}`),
      at + 1 >= pages ? "0" : String(at + 1),
    );
  });
  return progress;
}
/** Long scans on a busy machine: these tests wait on the pages, not on the clock. */
const SLOW = { timeout: 50_000 };

test(
  "load_all_rebuilds_the_tree_a_few_times: 100 pages, not 100 trees",
  async () => {
    // A scan of 4 seconds on the test's own clock: 40 ms a page.
    let clock = 1_000_000;
    const now = vi.spyOn(Date, "now").mockImplementation(() => clock);
    onTestFinished(() => now.mockRestore());
    const progress = mockPages(100, 100, () => {
      clock += 40;
    });
    render(<Harness />);
    await waitFor(() => expect(status()).toHaveTextContent(S.loaded(100, 1234)));
    vi.mocked(buildKeyTree).mockClear();
    await userEvent.click(button(S.loadAll));
    await waitFor(() => expect(progress.served).toBe(100), SLOW);
    await waitFor(() => expect(status()).toHaveTextContent(S.scanDone));
    expect(ipc.keysScan).toHaveBeenCalledTimes(100);
    expect(status()).toHaveTextContent("10,000 of 1,234 keys loaded");
    // One tree per refresh (every half second at most: 7 in those 4 seconds) and one at the
    // end. The number of trees follows the time the scan takes, not its pages.
    const builds = vi.mocked(buildKeyTree).mock.calls;
    expect(builds.length).toBeGreaterThanOrEqual(2);
    expect(builds.length).toBeLessThanOrEqual(10);
    expect(builds[builds.length - 1][0]).toHaveLength(10_000);
    // Each tree was built from more keys than the one before: a page between two refreshes
    // gave the tree nothing to do.
    const sizes = builds.map(([keys]) => keys.length);
    expect([...sizes].sort((a, b) => a - b)).toEqual(sizes);
    expect(new Set(sizes).size).toBe(sizes.length);
    // Everything loaded is in the tree at the end.
    expect(item(/^ns0, 200 keys$/)).toBeInTheDocument();
  },
  60_000,
);

test(
  "the_status_region_is_quiet_during_load_all: a scan runs, then the count, once",
  async () => {
    const progress = mockPages(20, 50);
    render(<Harness />);
    await waitFor(() => expect(status()).toHaveTextContent(S.loaded(50, 1234)));
    const said: string[] = [status().textContent ?? ""];
    const observer = new MutationObserver(() => {
      const text = status().textContent ?? "";
      if (text !== said[said.length - 1]) said.push(text);
    });
    observer.observe(status(), { childList: true, subtree: true, characterData: true });
    await userEvent.click(button(S.loadAll));
    // The count moves on screen while the scan runs, outside the region.
    await waitFor(() => expect(progress.served).toBeGreaterThanOrEqual(5), SLOW);
    await waitFor(() => expect(screen.getByText(/^(?!50 )[\d,]+ of 1,234 keys loaded$/)).toBeInTheDocument());
    if (progress.served < 20) expect(status().textContent).toBe(S.scanning);
    await waitFor(() => expect(progress.served).toBe(20), SLOW);
    await waitFor(() => expect(status()).toHaveTextContent(S.scanDone));
    observer.disconnect();
    expect(ipc.keysScan).toHaveBeenCalledTimes(20);
    // Two changes for 19 pages: "Scanning…", then the count with the end of the scan.
    expect(said.slice(1)).toEqual([S.scanning, `${S.loaded(1000, 1234)}${S.scanDone}`]);
  },
  60_000,
);

test("Refresh, and the toolbar's Reload, scan again from zero", async () => {
  render(<Harness />);
  await findItem(/^zeta/);
  vi.mocked(ipc.keysScan).mockResolvedValue(page(["fresh"]));
  await userEvent.click(button(S.refresh));
  expect(await findItem(/^fresh/)).toBeInTheDocument();
  expect(items()).toHaveLength(1);
  expect(lastScan()[2].cursor).toBe("0");
  expect(ipc.keyspaceList).toHaveBeenCalledTimes(2);
  vi.mocked(ipc.keysScan).mockResolvedValue(page(["fresher"]));
  act(() => useChrome.getState().requestReload("w1"));
  expect(await findItem(/^fresher/)).toBeInTheDocument();
});

test("empty and failed scans say so", async () => {
  vi.mocked(ipc.keysScan).mockResolvedValueOnce(page([]));
  render(<Harness />);
  await waitFor(() => expect(status()).toHaveTextContent(S.noKeys));
  // A search that matched nothing in the part scanned, then nothing at all.
  vi.mocked(ipc.keysScan).mockResolvedValueOnce(page([], "9")).mockResolvedValueOnce(page([], "0"));
  await userEvent.type(screen.getByRole("searchbox", { name: S.searchLabel }), "nope");
  await waitFor(() => expect(status()).toHaveTextContent(S.noMatchYet));
  await userEvent.click(button(S.loadMore));
  await waitFor(() => expect(status()).toHaveTextContent(S.noMatch));
  expect(status()).not.toHaveTextContent(S.noMatchYet);
  // A scan that fails: an alert, and Load more tries again.
  vi.mocked(ipc.keysScan).mockRejectedValueOnce({ kind: "connectionLost", message: "the connection was lost" });
  await userEvent.click(button(S.refresh));
  expect(await screen.findByRole("alert")).toHaveTextContent(S.scanFailed("the connection was lost"));
});

test("copy_key_name: the menu of a key; the name itself on the clipboard, its escaped form when it is not text", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  // The key a\b travels as a\\b; one with a line break and a zero-width space; a binary one.
  const backslash = "a\\\\b";
  const hidden = "pay\u200bload\\x0a";
  const binary = "bin\\x00\\xff:a\\\\b";
  useConnections.setState({ items: [connection("")] });
  vi.mocked(ipc.keysScan).mockResolvedValue(page([backslash, hidden, binary]));
  render(<Harness />);
  const copy = async (row: HTMLElement) => {
    fireEvent.contextMenu(row);
    await userEvent.click(await screen.findByRole("menuitem", { name: S.menu.copyName }));
  };
  fireEvent.contextMenu(await findItem(`${backslash}, string`));
  const menu = await screen.findByRole("menu", { name: S.menuLabel });
  expect(within(menu).getAllByRole("menuitem").map((i) => i.textContent)).toEqual([S.menu.copyName, S.menu.openNewTab]);
  await userEvent.click(within(menu).getByRole("menuitem", { name: S.menu.copyName }));
  // The name, not its escaped form.
  expect(writeText).toHaveBeenLastCalledWith("a\\b");
  expect(screen.queryByRole("alert")).toBeNull();

  // The tree spells out what cannot be seen; the clipboard gets the characters themselves.
  const row = item("pay\\xe2\\x80\\x8bload\\x0a, string");
  expect(row).toHaveTextContent("pay\\xe2\\x80\\x8bload\\x0a");
  await copy(row);
  expect(writeText).toHaveBeenLastCalledWith("pay\u200bload\n");
  expect(screen.queryByRole("alert")).toBeNull();

  // Bytes that are not text cannot go on a text clipboard: the escaped form, and a line that says so.
  await copy(item(`${binary}, string`));
  expect(writeText).toHaveBeenLastCalledWith(binary);
  expect(await screen.findByRole("alert")).toHaveTextContent(S.copiedEscaped);
  // The next copy clears it.
  await copy(row);
  expect(screen.queryByRole("alert")).toBeNull();

  // Open in New Tab: a permanent tab of that exact key (the wire form, not the copied text).
  fireEvent.contextMenu(row);
  await userEvent.click(await screen.findByRole("menuitem", { name: S.menu.openNewTab }));
  expect(ws().tabs).toHaveLength(1);
  expect(ws().tabs[0]).toMatchObject({ preview: false, object: { schema: "db0", name: hidden } });

  // A refused clipboard is reported.
  writeText.mockRejectedValueOnce(new Error("denied"));
  await copy(row);
  expect(await screen.findByRole("alert")).toHaveTextContent(strings.sidebar.copyFailed("denied"));
});

test("hostile_names_are_text: markup, controls, bidi and megabyte names are shown as bounded text, opened exactly", async () => {
  const markup = '<img src=x onerror="alert(1)"><script>alert(2)</script>';
  const bidi = "user‮321‬";
  const control = "line\\x0abreak\\x00";
  const megaA = `${"m".repeat(700_000)}A${"m".repeat(348_576)}`;
  const megaB = `${"m".repeat(700_000)}B${"m".repeat(348_576)}`;
  const spaced = "two  spaces ";
  useConnections.setState({ items: [connection("")] });
  vi.mocked(ipc.keysScan).mockResolvedValue(page([markup, bidi, control, megaA, megaB, spaced]));
  const { container } = render(<Harness />);
  const row = await findItem(`${markup}, string`);
  expect(row).toHaveTextContent(markup);
  expect(container.querySelector("img, script")).toBeNull();
  expect(item("user\\xe2\\x80\\xae321\\xe2\\x80\\xac, string")).toBeInTheDocument();
  expect(item(`${control}, string`)).toBeInTheDocument();
  // Inner spaces are kept as they are (not collapsed), a space at the end is spelled out.
  const spacedRow = items().find((i) => i.getAttribute("aria-label") === "two  spaces\\x20, string")!;
  expect(within(spacedRow).getByText("two  spaces\\x20", { normalizer: (t) => t })).toHaveClass("whitespace-pre");
  // Nothing in the tree keeps a megabyte in the DOM, and no character the eye cannot see.
  const tree = screen.getByRole("tree");
  expect(tree.innerHTML.length).toBeLessThan(20_000);
  expect(tree.textContent).not.toMatch(/[‪-‮⁦-⁩​-‏]/);
  for (const el of tree.querySelectorAll("*")) {
    for (const attr of el.attributes) expect(attr.value.length, attr.name).toBeLessThan(LABEL_MAX + 200);
  }
  // The two megabyte names start alike and have the same length: two rows that read differently.
  const megas = items().filter((i) => i.getAttribute("aria-label")?.startsWith("mmmm"));
  expect(megas).toHaveLength(2);
  expect(megas[0].getAttribute("aria-label")).not.toBe(megas[1].getAttribute("aria-label"));
  expect(megas[0]).toHaveTextContent("1,048,577 characters");
  // Opening uses the key of the data, not the label.
  await userEvent.dblClick(megas[1]);
  expect(tabKeys()[0] === megaB).toBe(true);
  await userEvent.dblClick(item("user\\xe2\\x80\\xae321\\xe2\\x80\\xac, string"));
  expect(tabKeys()).toContain(bidi);
});

test("a deep name gives a few levels, never thousands", async () => {
  const deep = `${"a:".repeat(10_000)}leaf`;
  vi.mocked(ipc.keysScan).mockResolvedValue(page([deep]));
  render(<Harness />);
  for (let level = 1; level <= MAX_TREE_DEPTH; level++) {
    const folders = await screen.findAllByRole("treeitem", { name: /^a, 1 key$/ });
    expect(folders).toHaveLength(level);
    await userEvent.click(folders[level - 1]);
  }
  expect(items()).toHaveLength(MAX_TREE_DEPTH + 1);
  const leaf = items()[MAX_TREE_DEPTH];
  expect(leaf).toHaveAttribute("aria-level", String(MAX_TREE_DEPTH + 1));
  expect(leaf.getAttribute("aria-label")).toMatch(/characters, #[0-9a-f]{16}\), string$/);
  await userEvent.dblClick(leaf);
  expect(tabKeys()[0] === deep).toBe(true);
});

test("keyboard_navigation: a tree with one Tab stop, arrows, Home / End, Right / Left, Enter, Space, type-ahead", async () => {
  const user = userEvent.setup();
  render(<Harness />);
  const tree = await screen.findByRole("tree", { name: S.treeLabel });
  await findItem(/^zeta/);
  // cart/, user/, alpha, zeta: one Tab stop, the first row.
  const stops = () => within(tree).getAllByRole("treeitem").filter((i) => i.tabIndex === 0);
  expect(stops()).toEqual([item(/^cart,/)]);
  for (const row of items()) {
    expect(row).toHaveAttribute("aria-level", "1");
    expect(row).toHaveAttribute("aria-setsize", "4");
  }
  expect(items().map((i) => i.getAttribute("aria-posinset"))).toEqual(["1", "2", "3", "4"]);
  expect(item(/^alpha,/)).not.toHaveAttribute("aria-expanded");

  item(/^cart,/).focus();
  await user.keyboard("{ArrowDown}");
  expect(focused()).toBe(item(/^user,/));
  expect(stops()).toEqual([item(/^user,/)]);
  await user.keyboard("{End}");
  expect(focused()).toBe(item(/^zeta,/));
  await user.keyboard("{ArrowUp}");
  expect(focused()).toBe(item(/^alpha,/));
  await user.keyboard("{Home}{ArrowDown}");
  expect(focused()).toBe(item(/^user,/));

  // Right opens, then enters; Left goes back to the namespace, then closes it.
  await user.keyboard("{ArrowRight}");
  expect(item(/^user,/)).toHaveAttribute("aria-expanded", "true");
  expect(focused()).toBe(item(/^user,/));
  await user.keyboard("{ArrowRight}");
  expect(focused()).toBe(item(/^session, 1 key$/));
  expect(focused()).toHaveAttribute("aria-level", "2");
  await user.keyboard("{ArrowDown}");
  expect(focused()).toBe(item(/^1, string$/));
  await user.keyboard("{ArrowLeft}");
  expect(focused()).toBe(item(/^user,/));
  await user.keyboard("{ArrowLeft}");
  expect(item(/^user,/)).toHaveAttribute("aria-expanded", "false");
  // Enter and Space open and close a namespace too.
  await user.keyboard("{Enter}");
  expect(item(/^user,/)).toHaveAttribute("aria-expanded", "true");
  await user.keyboard(" ");
  expect(item(/^user,/)).toHaveAttribute("aria-expanded", "false");

  // Type-ahead: the next row that starts with what is typed; the same letter again goes on.
  await user.keyboard("z");
  expect(focused()).toBe(item(/^zeta,/));
  await user.keyboard("{Home}");
  await act(() => new Promise((r) => setTimeout(r, 700)));
  await user.keyboard("al");
  expect(focused()).toBe(item(/^alpha,/));
  await act(() => new Promise((r) => setTimeout(r, 700)));
  await user.keyboard("c");
  expect(focused()).toBe(item(/^cart,/));

  // Space previews a key, Enter opens it for good; a key with a modifier is not the tree's.
  await user.keyboard("{End}");
  await user.keyboard(" ");
  expect(ws().tabs[0]).toMatchObject({ preview: true, object: { schema: "db0", name: "zeta" } });
  await user.keyboard("{Enter}");
  expect(ws().tabs[0]).toMatchObject({ preview: false, object: { schema: "db0", name: "zeta" } });
  await user.keyboard("{Control>}a{/Control}");
  expect(focused()).toBe(item(/^zeta,/));
});

test("the key menu from the keyboard: Shift+F10 opens it, Escape gives the focus back to the row", async () => {
  const user = userEvent.setup();
  render(<Harness />);
  const row = await findItem(/^zeta,/);
  row.focus();
  await user.keyboard("{Shift>}{F10}{/Shift}");
  const menu = await screen.findByRole("menu", { name: S.menuLabel });
  expect(within(menu).getAllByRole("menuitem")[0]).toHaveFocus();
  // The shared menu keys: arrows wrap.
  await user.keyboard("{ArrowUp}");
  expect(within(menu).getByRole("menuitem", { name: S.menu.openNewTab })).toHaveFocus();
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("menu")).toBeNull();
  expect(item(/^zeta,/)).toHaveFocus();
  // No menu on a namespace.
  item(/^cart,/).focus();
  await user.keyboard("{Shift>}{F10}{/Shift}");
  expect(screen.queryByRole("menu")).toBeNull();
});

test("split view: a key opens in the focused pane, and a closing menu never focuses the other pane", async () => {
  const user = userEvent.setup();
  useWorkspaces.setState({
    workspaces: [
      workspace({
        tabs: [
          { id: "left", kind: "table", object: { schema: "db0", name: "alpha" }, title: "alpha", preview: false },
          { id: "right", kind: "table", object: { schema: "db0", name: "cart:9" }, title: "cart:9", preview: false, pane: 1 },
        ],
        activeTabId: "right",
        mru: ["right", "left"],
        split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "left" },
      }),
    ],
  });
  // The panes as WorkspaceView draws them, next to the sidebar.
  render(
    <>
      <Harness />
      <div {...{ [PANE_ATTR]: "0" }}>
        <button type="button">in the left pane</button>
      </div>
      <div {...{ [PANE_ATTR]: "1" }}>
        <button type="button">in the right pane</button>
      </div>
    </>,
  );
  await user.click(await findItem(/^zeta,/));
  const opened = ws().tabs.find((t) => t.kind === "table" && t.object.name === "zeta");
  expect(opened).toMatchObject({ preview: true, pane: 1 });
  expect(ws().activeTabId).toBe(opened?.id);
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: "left" });
  // A key already open in the other pane is shown there (the store's rule for every table tab).
  await user.dblClick(item(/^zeta,/));
  expect(ws().tabs.find((t) => t.id === opened?.id)).toMatchObject({ preview: false, pane: 1 });

  // The menu of a row: closed by Escape, by an item, the focus is on the row, outside the panes.
  for (const close of ["escape", "item"] as const) {
    item(/^zeta,/).focus();
    await user.keyboard("{Shift>}{F10}{/Shift}");
    await screen.findByRole("menu");
    if (close === "escape") await user.keyboard("{Escape}");
    else await user.click(screen.getByRole("menuitem", { name: S.menu.openNewTab }));
    expect(screen.queryByRole("menu")).toBeNull();
    expect(focused()).toBe(item(/^zeta,/));
    expect(focused().closest(`[${PANE_ATTR}]`)).toBeNull();
    expect(inUnfocusedPane(focused())).toBe(false);
  }
});

test("another database closes the open menu", async () => {
  render(<Harness />);
  fireEvent.contextMenu(await findItem(/^zeta,/));
  await screen.findByRole("menu");
  act(() => useWorkspaces.getState().setSchema("w1", "db1"));
  expect(screen.queryByRole("menu")).toBeNull();
});
