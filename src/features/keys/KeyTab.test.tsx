import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { KeyInfo, ObjectRef, StringValue } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { useKeyBrowser } from "../../stores/keyBrowser";
import { parseSnapshot, snapshot } from "../../stores/session";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Tab, type Workspace, keyValueCapabilities, useWorkspaces } from "../../stores/workspaces";
import { KeyTab } from "./KeyTab";
import { keyLabel } from "./keyLabel";

vi.mock("../../lib/ipc");
// CodeMirror measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const k = strings.keyTab;
const h = strings.keyTab.header;
const KEY: ObjectRef = { schema: "db3", name: "user:1" };
const info = (over: Partial<KeyInfo> = {}): KeyInfo => ({
  key: "user:1",
  kind: "string",
  ttlMs: null,
  length: 5,
  encoding: "embstr",
  memoryBytes: 56,
  ...over,
});
const value = (text: string): StringValue => ({ len: text.length, base64: btoa(text), truncated: false });
const keyTab = (id: string, object: ObjectRef): Tab => ({ id, kind: "table", object, title: object.name, preview: false });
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
  database: "3",
  schemas: ["db0", "db3"],
  currentSchema: "db3",
  tabs: [keyTab("t1", KEY)],
  activeTabId: "t1",
  mru: ["t1"],
  ...over,
});

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function mount(object: ObjectRef = KEY, workspace: Workspace = ws()) {
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: workspace.id, closeRequest: null });
  const view = render(<KeyTab workspaceId={workspace.id} tabId="t1" object={object} />);
  return {
    ...view,
    show: (o: ObjectRef, workspaceId = workspace.id) => view.rerender(<KeyTab workspaceId={workspaceId} tabId="t1" object={o} />),
  };
}
const header = () => screen.getByRole("region", { name: h.label });
const fact = (label: string) =>
  [...header().querySelectorAll("dt")].find((t) => t.textContent === label)?.nextElementSibling?.textContent ?? null;
const refreshButton = () => screen.getByRole("button", { name: k.refresh });
/** Lets the promises already settled run their callbacks (under fake timers too). */
const flush = () => act(async () => {});

beforeEach(() => {
  vi.resetAllMocks();
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
  useChrome.setState(useChrome.getInitialState());
  useConnections.setState({ items: [] });
  vi.mocked(ipc.keyStringValue).mockResolvedValue(value("hello"));
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

test("a string key shows its header and its value; the key is asked for byte for byte", async () => {
  vi.mocked(ipc.keyInfo).mockResolvedValue(info({ ttlMs: 90_000 }));
  const binary = { schema: "db3", name: "sess\\x00\\xff:\\\\x41" };
  mount(binary);
  expect(screen.getByRole("status")).toHaveTextContent(k.loading);
  await waitFor(() => expect(header()).toBeInTheDocument());
  expect(ipc.keyInfo).toHaveBeenCalledWith("w1", binary);
  expect(screen.getByRole("heading", { level: 2 }).textContent).toBe("sess\\x00\\xff:\\\\x41");
  expect(fact(h.type)).toBe("string");
  expect(fact(h.ttl)).toBe("1m 30s");
  await waitFor(() => expect(ipc.keyStringValue).toHaveBeenCalledWith("w1", binary, false));
  expect(await screen.findByRole("textbox", { name: k.viewer.value })).toHaveTextContent("hello");
});

test("missing_key_shows_not_found_and_refresh: a clear state, nothing retried on its own", async () => {
  vi.useFakeTimers();
  vi.mocked(ipc.keyInfo).mockRejectedValue({ kind: "notFound", message: "no such key" });
  mount();
  await flush();
  expect(screen.getByRole("status")).toHaveTextContent(k.notFound);
  expect(screen.getByText(k.notFoundHint)).toBeInTheDocument();
  expect(screen.getByText("user:1")).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: h.label })).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
  // A restored tab left open for an hour asks once: no timer, no retry loop.
  expect(vi.getTimerCount()).toBe(0);
  await act(async () => vi.advanceTimersByTime(3_600_000));
  expect(ipc.keyInfo).toHaveBeenCalledTimes(1);
  expect(ipc.keyStringValue).not.toHaveBeenCalled();
  // Refresh asks again; the key is back (SET by someone): the tab shows it.
  vi.mocked(ipc.keyInfo).mockResolvedValue(info({ kind: "hash" }));
  fireEvent.click(refreshButton());
  await flush();
  expect(ipc.keyInfo).toHaveBeenCalledTimes(2);
  expect(header()).toBeInTheDocument();
});

test("PTTL's -2 through the wire is a key that is gone, not a countdown", async () => {
  vi.mocked(ipc.keyInfo).mockResolvedValue(info({ ttlMs: -2 }));
  mount();
  expect(await screen.findByText(k.notFound)).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: h.label })).toBeNull();
  expect(ipc.keyStringValue).not.toHaveBeenCalled();
});

test("reload_action_refreshes: the toolbar's Reload (tab.reload) reads the header and the value again", async () => {
  vi.mocked(ipc.keyInfo).mockResolvedValue(info({ length: 5 }));
  mount();
  await waitFor(() => expect(fact(h.size)).toBe("5 B"));
  await waitFor(() => expect(ipc.keyStringValue).toHaveBeenCalledTimes(1));
  vi.mocked(ipc.keyInfo).mockResolvedValue(info({ length: 11 }));
  vi.mocked(ipc.keyStringValue).mockResolvedValue(value("hello world"));
  // Another tab's request is not this tab's.
  act(() => useChrome.getState().requestReload("t2"));
  expect(ipc.keyInfo).toHaveBeenCalledTimes(1);
  act(() => useChrome.getState().requestReload("t1"));
  await waitFor(() => expect(fact(h.size)).toBe("11 B"));
  expect(ipc.keyInfo).toHaveBeenCalledTimes(2);
  await waitFor(() => expect(screen.getByRole("textbox", { name: k.viewer.value })).toHaveTextContent("hello world"));
  // The header's own Refresh does the same.
  fireEvent.click(refreshButton());
  await waitFor(() => expect(ipc.keyInfo).toHaveBeenCalledTimes(3));
});

test("other_types_show_no_viewer_yet: the header, the placeholder, no value read, no crash", async () => {
  vi.mocked(ipc.keyInfo).mockResolvedValue(info({ kind: "hash" }));
  const { show } = mount();
  for (const kind of ["hash", "list", "set", "zset", "stream", "ReJSON-RL", "", "<script>x</script>"]) {
    vi.mocked(ipc.keyInfo).mockResolvedValue(info({ kind, length: 3, encoding: null }));
    show({ schema: "db3", name: `k:${kind}` });
    await waitFor(() => expect(fact(h.type)).toBe(kind));
    expect(within(header()).getByRole("heading")).toHaveTextContent(`k:${kind}`);
    expect(screen.getByText(k.noViewer)).toHaveAttribute("role", "status");
    expect(fact(h.size)).toBe("3 elements");
    expect(screen.queryByRole("tablist")).toBeNull();
  }
  expect(document.querySelector("script")).toBeNull();
  expect(ipc.keyStringValue).not.toHaveBeenCalled();
  expect(ipc.keyValuePage).not.toHaveBeenCalled();
});

test("a failed load is an alert with Refresh; it is not retried on its own", async () => {
  vi.useFakeTimers();
  vi.mocked(ipc.keyInfo).mockRejectedValue({ kind: "connection", message: "connection lost" });
  mount();
  await flush();
  expect(screen.getByRole("alert")).toHaveTextContent(k.loadFailed("connection lost"));
  await act(async () => vi.advanceTimersByTime(600_000));
  expect(ipc.keyInfo).toHaveBeenCalledTimes(1);
  fireEvent.click(refreshButton());
  expect(ipc.keyInfo).toHaveBeenCalledTimes(2);
});

test("late_info_is_dropped: after another database, a reconnect or a newer refresh, an old answer changes nothing", async () => {
  const first = deferred<KeyInfo>();
  const second = deferred<KeyInfo>();
  const third = deferred<KeyInfo>();
  const fourth = deferred<KeyInfo>();
  vi.mocked(ipc.keyInfo)
    .mockReturnValueOnce(first.promise)
    .mockReturnValueOnce(second.promise)
    .mockReturnValueOnce(third.promise)
    .mockReturnValueOnce(fourth.promise);
  const { show } = mount({ schema: "db0", name: "k" });
  // The same name in db1: another key, its own request.
  show({ schema: "db1", name: "k" });
  expect(ipc.keyInfo).toHaveBeenLastCalledWith("w1", { schema: "db1", name: "k" });
  await act(async () => first.resolve(info({ kind: "hash", encoding: "from-db0" })));
  // Still loading db1's key: db0's answer was dropped.
  expect(screen.getByRole("status")).toHaveTextContent(k.loading);
  await act(async () => second.resolve(info({ kind: "list", encoding: "from-db1" })));
  expect(fact(h.encoding)).toBe("from-db1");
  // A refresh, then a newer one before the first answered: only the last answer counts.
  fireEvent.click(refreshButton());
  act(() => useChrome.getState().requestReload("t1"));
  expect(ipc.keyInfo).toHaveBeenCalledTimes(4);
  await act(async () => fourth.resolve(info({ kind: "list", encoding: "newest" })));
  await act(async () => third.resolve(info({ kind: "list", encoding: "stale" })));
  expect(fact(h.encoding)).toBe("newest");
  // The workspace reconnected (new backend id): the old key's header is not shown under it.
  const fifth = deferred<KeyInfo>();
  vi.mocked(ipc.keyInfo).mockReturnValueOnce(fifth.promise);
  show({ schema: "db1", name: "k" }, "w9");
  expect(screen.queryByRole("region", { name: h.label })).toBeNull();
  expect(ipc.keyInfo).toHaveBeenLastCalledWith("w9", { schema: "db1", name: "k" });
});

test("closed_tab_drops_its_answers: a tab closed (or its workspace disconnected) with a reload in flight", async () => {
  const flight = deferred<KeyInfo>();
  const errors = vi.spyOn(console, "error").mockImplementation(() => {});
  vi.mocked(ipc.keyInfo).mockReturnValue(flight.promise);
  const { unmount } = mount();
  unmount();
  await act(async () => flight.resolve(info()));
  expect(ipc.keyStringValue).not.toHaveBeenCalled();
  expect(errors).not.toHaveBeenCalled();
});

test("the TTL running out reads the key again once; a key gone then shows Key not found, with no timer left", async () => {
  vi.useFakeTimers();
  vi.mocked(ipc.keyInfo).mockResolvedValueOnce(info({ ttlMs: 2000, kind: "hash" }));
  vi.mocked(ipc.keyInfo).mockRejectedValue({ kind: "notFound", message: "no such key" });
  const { unmount } = mount();
  await flush();
  expect(fact(h.ttl)).toBe("2s");
  await act(async () => vi.advanceTimersByTime(1999));
  expect(ipc.keyInfo).toHaveBeenCalledTimes(1);
  await act(async () => vi.advanceTimersByTime(1));
  await flush();
  expect(ipc.keyInfo).toHaveBeenCalledTimes(2);
  expect(screen.getByText(k.notFound)).toBeInTheDocument();
  expect(vi.getTimerCount()).toBe(0);
  await act(async () => vi.advanceTimersByTime(600_000));
  expect(ipc.keyInfo).toHaveBeenCalledTimes(2);
  unmount();
});

test("a key the server keeps reporting with no time left is asked about less and less often, and never after the tab closed", async () => {
  vi.useFakeTimers();
  vi.mocked(ipc.keyInfo).mockResolvedValue(info({ ttlMs: 0, kind: "hash" }));
  const { unmount } = mount();
  await flush();
  for (let i = 0; i < 10; i++) {
    await act(async () => vi.advanceTimersByTime(1000));
    await flush();
  }
  // Asked again 1, 2 then 4 seconds apart: four reads in ten seconds, not ten.
  expect(vi.mocked(ipc.keyInfo).mock.calls.length).toBe(4);
  // And about once a minute after that: ten minutes stay a handful of reads.
  for (let i = 0; i < 590; i++) {
    await act(async () => vi.advanceTimersByTime(1000));
  }
  await flush();
  const calls = vi.mocked(ipc.keyInfo).mock.calls.length;
  expect(calls).toBeGreaterThan(4);
  expect(calls).toBeLessThanOrEqual(16);
  unmount();
  expect(vi.getTimerCount()).toBe(0);
  await act(async () => vi.advanceTimersByTime(60_000));
  expect(ipc.keyInfo).toHaveBeenCalledTimes(calls);
});

test("the focus stays in the tab when a refresh replaces the control that had it", async () => {
  vi.mocked(ipc.keyInfo).mockResolvedValueOnce(info({ kind: "hash" }));
  mount();
  await waitFor(() => expect(header()).toBeInTheDocument());
  vi.mocked(ipc.keyInfo).mockRejectedValueOnce({ kind: "notFound", message: "no such key" });
  refreshButton().focus();
  fireEvent.click(refreshButton());
  // While it loads the button is off, with the reason, and a press sends nothing more.
  expect(refreshButton()).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(refreshButton());
  expect(ipc.keyInfo).toHaveBeenCalledTimes(2);
  expect(await screen.findByText(k.notFound)).toBeInTheDocument();
  await waitFor(() => expect(refreshButton()).toHaveFocus());
  // And back to the header's Refresh when the key exists again.
  vi.mocked(ipc.keyInfo).mockResolvedValueOnce(info({ kind: "hash" }));
  fireEvent.click(refreshButton());
  await waitFor(() => expect(within(header()).getByRole("button", { name: k.refresh })).toHaveFocus());
});

test("Delete… asks first: nothing is sent before the confirmation, which names connection, database and key", async () => {
  vi.mocked(ipc.keyInfo).mockResolvedValue(info({ kind: "hash" }));
  vi.mocked(ipc.keyDelete).mockResolvedValue(true);
  const binary = { schema: "db3", name: "a b\\x00" };
  mount(binary, ws({ envTag: "prod", tabs: [keyTab("t1", binary), keyTab("t2", { schema: "db3", name: "a b" })] }));
  await waitFor(() => expect(header()).toBeInTheDocument());
  fireEvent.click(screen.getByRole("button", { name: h.delete }));
  const dialog = screen.getByRole("dialog", { name: k.delete.title });
  expect(ipc.keyDelete).not.toHaveBeenCalled();
  expect(dialog).toHaveTextContent(k.delete.target("Cache", "PROD", "db3"));
  expect(within(dialog).getByLabelText(k.delete.command).textContent).toBe('UNLINK "a b\\x00"');
  expect(within(dialog).getByText(strings.safety.bannerMode(strings.safety.bannerModeConfirmWrites))).toBeInTheDocument();
  // Cancel: the dialog goes, the key stays.
  fireEvent.click(within(dialog).getByRole("button", { name: k.delete.cancel }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.keyDelete).not.toHaveBeenCalled();
  // Confirmed: the exact key of this tab, and only its tab closes.
  const removeKey = vi.spyOn(useKeyBrowser.getState(), "removeKey");
  fireEvent.click(screen.getByRole("button", { name: h.delete }));
  fireEvent.click(screen.getByRole("button", { name: k.delete.confirm }));
  expect(ipc.keyDelete).toHaveBeenCalledWith("w1", binary, true);
  await waitFor(() => expect(useWorkspaces.getState().workspaces[0].tabs.map((t) => t.id)).toEqual(["t2"]));
  // The sidebar's tree is told: the deleted key leaves the loaded keys and the database's count.
  expect(removeKey).toHaveBeenCalledTimes(1);
  expect(removeKey).toHaveBeenCalledWith("w1", "db3", binary.name);
});

// The same word composed (é) and decomposed (e + accent), a byte (0x41) and the text of its
// escape (a backslash, then x41), a trailing space, another database: they read alike and
// are different keys.
const LOOKALIKES: ObjectRef[] = [
  { schema: "db3", name: "caf\u00e9" },
  { schema: "db3", name: "cafe\u0301" },
  { schema: "db3", name: "A" },
  { schema: "db3", name: "\\\\x41" },
  { schema: "db3", name: "A " },
  { schema: "db4", name: "A" },
];

test("lookalike_keys_are_separate_tabs: a tab is one (workspace, database, exact key), each asked for as it is", async () => {
  useWorkspaces.setState({ workspaces: [ws({ tabs: [], activeTabId: null, mru: [] })], activeWorkspaceId: "w1", closeRequest: null });
  const store = useWorkspaces.getState();
  for (const o of LOOKALIKES) store.openTableTab("w1", o);
  // Opening one of them again activates its tab, and no other.
  for (const o of LOOKALIKES) store.openTableTab("w1", { ...o });
  const tabs = useWorkspaces.getState().workspaces[0].tabs;
  expect(tabs).toHaveLength(LOOKALIKES.length);
  expect(tabs.map((t) => (t.kind === "table" ? t.object : null))).toEqual(LOOKALIKES);
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe(tabs[tabs.length - 1].id);
  // Each tab reads its own key: the name goes to the backend unchanged (never normalised).
  vi.mocked(ipc.keyInfo).mockResolvedValue(info({ kind: "hash" }));
  const shownNames: string[] = [];
  for (const t of tabs) {
    if (t.kind !== "table") continue;
    const view = render(<KeyTab workspaceId="w1" tabId={t.id} object={t.object} />);
    await waitFor(() => expect(header()).toBeInTheDocument());
    expect(vi.mocked(ipc.keyInfo).mock.lastCall?.[1]).toEqual(t.object);
    // Shown by its label: the name itself, or its escaped spelling when the eye could not
    // tell it from another (decomposed accent, a space at the end).
    const shown = screen.getByRole("heading", { level: 2 }).textContent ?? "";
    expect(shown).toBe(keyLabel(t.object.name));
    shownNames.push(`${t.object.schema} ${shown}`);
    view.unmount();
  }
  expect(new Set(shownNames).size).toBe(LOOKALIKES.length);
  expect(shownNames).toContain("db3 cafe\\xcc\\x81");
  expect(shownNames).toContain("db3 A\\x20");
});

test("key_tabs_come_back_from_the_session_byte_for_byte (a key tab is a table tab: restored with the others)", () => {
  const tabs = LOOKALIKES.map((o, i) => keyTab(`t${i}`, o));
  const saved = snapshot({ workspaces: [ws({ tabs, activeTabId: "t1", mru: tabs.map((t) => t.id) })], activeWorkspaceId: "w1" });
  const back = parseSnapshot(JSON.stringify(saved));
  expect(back?.workspaces[0].tabs.map((t) => (t.kind === "table" ? t.object : null))).toEqual(LOOKALIKES);
  // Nothing of a value or of the header is saved: the key's name and database only.
  expect(Object.keys(back?.workspaces[0].tabs[0] ?? {}).sort()).toEqual(["kind", "object", "preview"]);
});

test("renewed_ttl_reads_the_header_only: a key whose TTL keeps being renewed never has its value read again, and backs off", async () => {
  // Only what the countdown uses: CodeMirror keeps its real frames.
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
  // An application renews the key every few hundred milliseconds: each read finds 400 ms left.
  vi.mocked(ipc.keyInfo).mockImplementation(async () => info({ ttlMs: 400, length: 3_000_000 }));
  const part = "a".repeat(1024);
  vi.mocked(ipc.keyStringValue).mockImplementation(async (_w, _o, full) =>
    full ? value(part + part) : { len: 3_000_000, base64: btoa(part), truncated: true },
  );
  const wholeReads = () => vi.mocked(ipc.keyStringValue).mock.calls.filter((c) => c[2]).length;
  const partReads = () => vi.mocked(ipc.keyStringValue).mock.calls.filter((c) => !c[2]).length;
  mount();
  await flush();
  await flush();
  // The user loads the whole value once.
  fireEvent.click(screen.getByRole("button", { name: k.viewer.loadWhole }));
  await flush();
  expect([partReads(), wholeReads()]).toEqual([1, 1]);
  // One minute of the key being renewed.
  for (let i = 0; i < 240; i++) {
    await act(async () => vi.advanceTimersByTime(250));
  }
  await flush();
  // The header was asked about at 1, 3, 7, 15 and 31 s; the value not once more.
  expect(vi.mocked(ipc.keyInfo).mock.calls.length).toBe(6);
  expect([partReads(), wholeReads()]).toEqual([1, 1]);
  expect(header()).toBeInTheDocument();
  // Refresh is the user's: it reads the value again (the whole of it, as shown) and the
  // waits start over at one second.
  fireEvent.click(refreshButton());
  await flush();
  await flush();
  expect(vi.mocked(ipc.keyInfo).mock.calls.length).toBe(7);
  expect([partReads(), wholeReads()]).toEqual([1, 2]);
  await act(async () => vi.advanceTimersByTime(1000));
  await flush();
  expect(vi.mocked(ipc.keyInfo).mock.calls.length).toBe(8);
  expect(wholeReads()).toBe(2);
  // So is tab.reload.
  act(() => useChrome.getState().requestReload("t1"));
  await flush();
  await flush();
  expect(wholeReads()).toBe(3);
});

test("a key that is gone draws its name with invisible characters as bytes", async () => {
  vi.mocked(ipc.keyInfo).mockRejectedValue({ kind: "notFound", message: "no such key" });
  const { container } = mount({ schema: "db3", name: "session\u202e:1\u200b" });
  expect(await screen.findByText(k.notFound)).toBeInTheDocument();
  expect(screen.getByText("session\\xe2\\x80\\xae:1\\xe2\\x80\\x8b")).toBeInTheDocument();
  expect(container.textContent).not.toMatch(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f]/);
  expect(ipc.keyInfo).toHaveBeenCalledWith("w1", { schema: "db3", name: "session\u202e:1\u200b" });
});
