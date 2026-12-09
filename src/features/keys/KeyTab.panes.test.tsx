import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_KEY_ATTR } from "../../lib/tooltip";
import type { KeyInfo, ObjectRef } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Tab, type Workspace, keyValueCapabilities, useWorkspaces } from "../../stores/workspaces";
import { AppToolbar } from "../chrome/AppToolbar";
import { WorkspaceView } from "../workspace/WorkspaceView";

// Two key tabs side by side (split view, #407), in the real workspace view with the real
// toolbar, which owns `tab.reload`: a key of the tab acts where the focus is, a button on
// its own tab. The events are fired without moving the focus (fireEvent), so the test
// tells the two apart.
vi.mock("../../lib/ipc");
vi.mock("../sidebar/Sidebar", () => ({ Sidebar: () => null, useSidebarShortcuts: () => {} }));
vi.mock("../../lib/windowResize", () => ({ onWindowResized: vi.fn(async () => () => {}) }));

const k = strings.keyTab;
const LEFT: ObjectRef = { schema: "db0", name: "cart:1" };
// The same name in another database: another key, another tab.
const RIGHT: ObjectRef = { schema: "db1", name: "cart:1" };
const T1: Tab = { id: "t1", kind: "table", object: LEFT, title: LEFT.name, preview: false };
const T2: Tab = { id: "t2", kind: "table", object: RIGHT, title: RIGHT.name, preview: false, pane: 1 };
const ws = (): Workspace => ({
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
  schemas: ["db0", "db1"],
  currentSchema: "db0",
  tabs: [T1, T2],
  activeTabId: "t1",
  mru: ["t1", "t2"],
  split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "t2" },
});

function Live() {
  const w = useWorkspaces((s) => s.workspaces.find((x) => x.id === s.activeWorkspaceId));
  if (!w) return null;
  return (
    <>
      <AppToolbar workspace={w} onEditConnection={vi.fn()} />
      <WorkspaceView key={w.id} workspace={w} />
    </>
  );
}

const current = () => useWorkspaces.getState().workspaces[0];
const left = () => screen.getByRole("group", { name: strings.workspace.paneNames.right[0] });
const right = () => screen.getByRole("group", { name: strings.workspace.paneNames.right[1] });
const refresh = (pane: HTMLElement) =>
  within(within(pane).getByRole("region", { name: k.header.label })).getByRole("button", { name: k.refresh });
/** How many times a key's header was read. */
const reads = (object: ObjectRef) =>
  vi.mocked(ipc.keyInfo).mock.calls.filter((c) => c[1].schema === object.schema && c[1].name === object.name).length;
const altR = () => fireEvent.keyDown(document.body, { key: "r", code: "KeyR", altKey: true });

async function setup() {
  useWorkspaces.setState({ workspaces: [ws()], activeWorkspaceId: "w1", closeRequest: null });
  const view = render(<Live />);
  await waitFor(() => expect(screen.getAllByRole("region", { name: k.header.label })).toHaveLength(2));
  return view;
}

beforeEach(() => {
  vi.resetAllMocks();
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
  useChrome.setState(useChrome.getInitialState());
  useConnections.setState({ items: [] });
  vi.mocked(ipc.keyInfo).mockImplementation(
    async (_w, object): Promise<KeyInfo> => ({
      key: object.name,
      kind: "hash",
      ttlMs: null,
      length: 1,
      encoding: object.schema,
      memoryBytes: null,
    }),
  );
  vi.mocked(ipc.keyDelete).mockResolvedValue(true);
});

test("reload_key_acts_in_the_focused_pane_only: Alt+R reads the key of the pane that holds the focus", async () => {
  await setup();
  expect([reads(LEFT), reads(RIGHT)]).toEqual([1, 1]);
  // The focus is nowhere in the panes; the store's focused pane is the left one.
  altR();
  await waitFor(() => expect(reads(LEFT)).toBe(2));
  expect(reads(RIGHT)).toBe(1);
  // The focus goes into the right pane (its Refresh button): the key follows it.
  act(() => refresh(right()).focus());
  expect(current().split?.focused).toBe(1);
  expect(right()).toContainElement(document.activeElement as HTMLElement);
  altR();
  await waitFor(() => expect(reads(RIGHT)).toBe(2));
  expect(reads(LEFT)).toBe(2);
  // Held down, it acts once.
  fireEvent.keyDown(document.body, { key: "r", code: "KeyR", altKey: true, repeat: true });
  expect(reads(RIGHT)).toBe(2);
});

test("the reload key is shown on the Refresh of the focused pane only", async () => {
  await setup();
  expect(refresh(left()).getAttribute(TIP_KEY_ATTR)).toBe("Alt+R");
  expect(refresh(right()).hasAttribute(TIP_KEY_ATTR)).toBe(false);
  expect(refresh(right()).hasAttribute("aria-keyshortcuts")).toBe(false);
  act(() => refresh(right()).focus());
  expect(refresh(right()).getAttribute(TIP_KEY_ATTR)).toBe("Alt+R");
  expect(refresh(left()).hasAttribute(TIP_KEY_ATTR)).toBe(false);
});

test("buttons_act_on_their_own_tab: Refresh and Delete… of the pane that is not focused are that pane's key", async () => {
  await setup();
  // A click fired on the other pane's button, the focus (and the focused pane) left alone.
  fireEvent.click(refresh(right()));
  await waitFor(() => expect(reads(RIGHT)).toBe(2));
  expect(reads(LEFT)).toBe(1);
  expect(current().split?.focused).toBe(0);
  fireEvent.click(within(right()).getByRole("button", { name: k.header.delete }));
  const dialog = screen.getByRole("dialog", { name: k.delete.title });
  expect(dialog).toHaveTextContent(k.delete.target("Cache", "LOCAL", "db1"));
  // While the dialog is open the reload key is not the tab's.
  altR();
  expect([reads(LEFT), reads(RIGHT)]).toEqual([1, 2]);
  fireEvent.click(within(dialog).getByRole("button", { name: k.delete.confirm }));
  expect(ipc.keyDelete).toHaveBeenCalledWith("w1", RIGHT, true);
  // Its tab closes (the split ends with it); the same name in db0 is untouched.
  await waitFor(() => expect(current().tabs.map((t) => t.id)).toEqual(["t1"]));
  expect(screen.getAllByRole("region", { name: k.header.label })).toHaveLength(1);
  expect(reads(LEFT)).toBe(1);
});

test("a disconnect drops the reload in flight: its answer lands nowhere and nothing is asked with the old workspace", async () => {
  await setup();
  let answer!: (info: KeyInfo) => void;
  vi.mocked(ipc.keyInfo).mockImplementationOnce(() => new Promise<KeyInfo>((resolve) => (answer = resolve)));
  const errors = vi.spyOn(console, "error").mockImplementation(() => {});
  onTestFinished(() => errors.mockRestore());
  fireEvent.click(refresh(left()));
  expect(reads(LEFT)).toBe(2);
  // The connection drops: the workspace says so in place of its tabs.
  act(() =>
    useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, status: "disconnected" as const })) })),
  );
  expect(screen.queryByRole("region", { name: k.header.label })).toBeNull();
  expect(screen.getByText(strings.session.disconnected)).toBeInTheDocument();
  const before = vi.mocked(ipc.keyInfo).mock.calls.length;
  await act(async () => answer({ key: "cart:1", kind: "hash", ttlMs: 5000, length: 1, encoding: "late", memoryBytes: null }));
  expect(screen.queryByRole("region", { name: k.header.label })).toBeNull();
  expect(screen.queryByText("late")).toBeNull();
  expect(vi.mocked(ipc.keyInfo).mock.calls.length).toBe(before);
  expect(errors).not.toHaveBeenCalled();
});
