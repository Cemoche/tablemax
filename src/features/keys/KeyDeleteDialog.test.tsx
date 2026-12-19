import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useRef } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { useModalFocus } from "../../lib/useModalFocus";
import { TIP_ATTR } from "../../lib/tooltip";
import type { ConnectionConfig, ObjectRef } from "../../lib/types";
import { useConnections } from "../../stores/connections";
import { usePendingChanges } from "../../stores/pendingChanges";
import { type Tab, type Workspace, keyValueCapabilities, useWorkspaces } from "../../stores/workspaces";
import { DELETE_NAME_SHOWN, KeyDeleteDialog } from "./KeyDeleteDialog";
import { keyLabel } from "./keyLabel";

vi.mock("../../lib/ipc");

const d = strings.keyTab.delete;
const KEY: ObjectRef = { schema: "db3", name: "shop:cart:42" };
const keyTab = (id: string, object: ObjectRef, pane?: 1): Tab => ({
  id,
  kind: "table",
  object,
  title: object.name,
  preview: false,
  ...(pane ? { pane } : {}),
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
  database: "3",
  schemas: ["db0", "db3"],
  currentSchema: "db3",
  tabs: [keyTab("t1", KEY)],
  activeTabId: "t1",
  mru: ["t1"],
  ...over,
});

function mount(workspace: Workspace = ws(), object: ObjectRef = KEY) {
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: workspace.id });
  const onDone = vi.fn();
  const onCancel = vi.fn();
  const view = render(<KeyDeleteDialog workspace={workspace} object={object} onDone={onDone} onCancel={onCancel} />);
  return { onDone, onCancel, ...view };
}
const tabIds = () => useWorkspaces.getState().workspaces[0].tabs.map((t) => t.id);
const command = () => screen.getByLabelText(d.command).textContent;
const confirmButton = () => screen.getByRole("button", { name: d.confirm });
const cancelButton = () => screen.getByRole("button", { name: d.cancel });

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

beforeEach(() => {
  vi.resetAllMocks();
  useConnections.setState({ items: [] });
});

test("shows_exact_command: the connection, its tag, the database, the key and UNLINK as redis-cli takes it", () => {
  const { unmount } = mount();
  const dialog = screen.getByRole("dialog", { name: d.title });
  expect(dialog).toHaveAttribute("aria-modal", "true");
  expect(dialog).toHaveTextContent(d.target("Cache", "LOCAL", "db3"));
  expect(screen.getByLabelText(d.key)).toHaveTextContent("shop:cart:42");
  expect(command()).toBe("UNLINK shop:cart:42");
  unmount();
  // A binary key: its escaped form as the name, the quoted form in the command.
  mount(ws(), { schema: "db0", name: "a b\\x00\\\\<b>" });
  expect(screen.getByLabelText(d.key).textContent).toBe("a b\\x00\\\\<b>");
  expect(command()).toBe('UNLINK "a b\\x00\\\\<b>"');
  expect(screen.getByRole("dialog")).toHaveTextContent(d.target("Cache", "LOCAL", "db0"));
  expect(document.querySelector("[role=dialog] b")).toBeNull();
  // Nothing is sent by opening the dialog.
  expect(ipc.keyDelete).not.toHaveBeenCalled();
});

test("banner_on_protected_connection: the safe mode shows when the enforced mode is not off", () => {
  const banner = (mode: string) => strings.safety.bannerMode(mode);
  const first = mount(ws({ envTag: "prod" }));
  expect(screen.getByText(banner(strings.safety.bannerModeConfirmWrites))).toBeInTheDocument();
  expect(screen.getByRole("dialog")).toHaveTextContent(d.target("Cache", "PROD", "db3"));
  first.unmount();
  const second = mount(ws({ envTag: "local" }));
  expect(screen.queryByText(/Safe mode/)).toBeNull();
  second.unmount();
  const third = mount(ws({ envTag: "prod", safeMode: "off" }));
  expect(screen.queryByText(/Safe mode/)).toBeNull();
  third.unmount();
  const fourth = mount(ws({ envTag: "dev", safeMode: "confirmAll" }));
  expect(screen.getByText(banner(strings.safety.bannerModeConfirmAll))).toBeInTheDocument();
  fourth.unmount();
  // Tagged prod in the connection list since it was opened as local: the live tag and mode win.
  useConnections.setState({ items: [{ id: "c1", name: "Cache", envTag: "prod", safeMode: null } as ConnectionConfig] });
  mount(ws({ envTag: "local" }));
  expect(screen.getByText(banner(strings.safety.bannerModeConfirmWrites))).toBeInTheDocument();
  expect(screen.getByRole("dialog")).toHaveTextContent(d.target("Cache", "PROD", "db3"));
});

test("confirm_deletes_and_closes_the_tab: keyDelete gets the tab's exact key, confirmed, then the tab closes", async () => {
  vi.mocked(ipc.keyDelete).mockResolvedValue(true);
  const other = keyTab("t2", { schema: "db3", name: "other" });
  const { onDone } = mount(ws({ envTag: "prod", tabs: [keyTab("t1", KEY), other] }));
  fireEvent.click(confirmButton());
  expect(ipc.keyDelete).toHaveBeenCalledTimes(1);
  expect(ipc.keyDelete).toHaveBeenCalledWith("w1", KEY, true);
  await waitFor(() => expect(onDone).toHaveBeenCalledWith(true));
  expect(tabIds()).toEqual(["t2"]);
});

test("a key that was already gone (false) closes its tab all the same", async () => {
  vi.mocked(ipc.keyDelete).mockResolvedValue(false);
  const { onDone } = mount();
  fireEvent.click(confirmButton());
  await waitFor(() => expect(onDone).toHaveBeenCalledWith(false));
  expect(tabIds()).toEqual([]);
});

test("cancel_deletes_nothing: Cancel has the focus, Cancel and Escape close without a call", () => {
  const { onCancel, onDone } = mount();
  expect(cancelButton()).toHaveFocus();
  fireEvent.click(cancelButton());
  expect(onCancel).toHaveBeenCalledTimes(1);
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(onCancel).toHaveBeenCalledTimes(2);
  // A held Escape does not cancel again.
  fireEvent.keyDown(document.body, { key: "Escape", repeat: true });
  expect(onCancel).toHaveBeenCalledTimes(2);
  expect(ipc.keyDelete).not.toHaveBeenCalled();
  expect(onDone).not.toHaveBeenCalled();
  expect(tabIds()).toEqual(["t1"]);
});

test("delete_in_flight_is_sent_once: both buttons off with the reason, Escape ignored, until it settles", async () => {
  const flight = deferred<boolean>();
  vi.mocked(ipc.keyDelete).mockReturnValue(flight.promise);
  const { onCancel, onDone } = mount();
  // Two presses before React renders, then more after.
  fireEvent.click(confirmButton());
  fireEvent.click(confirmButton());
  expect(confirmButton()).toHaveAttribute("aria-disabled", "true");
  expect(cancelButton()).toHaveAttribute("aria-disabled", "true");
  expect(confirmButton().getAttribute(TIP_ATTR)).toBe(d.running);
  expect(cancelButton().getAttribute(TIP_ATTR)).toBe(d.running);
  expect(screen.getByRole("status")).toHaveTextContent(d.running);
  expect(screen.getByRole("dialog")).toHaveAttribute("aria-busy", "true");
  fireEvent.click(confirmButton());
  fireEvent.click(cancelButton());
  fireEvent.keyDown(document.body, { key: "Escape" });
  fireEvent.keyDown(confirmButton(), { key: "Enter" });
  expect(ipc.keyDelete).toHaveBeenCalledTimes(1);
  expect(onCancel).not.toHaveBeenCalled();
  await act(async () => flight.resolve(true));
  expect(onDone).toHaveBeenCalledTimes(1);
  expect(tabIds()).toEqual([]);
});

test("a refused delete is an alert: the key and its tab stay, and it can be tried again", async () => {
  vi.mocked(ipc.keyDelete).mockRejectedValueOnce({ kind: "query", message: "NOPERM this user has no permissions" });
  const { onDone } = mount();
  fireEvent.click(confirmButton());
  expect(await screen.findByRole("alert")).toHaveTextContent(d.failed("NOPERM this user has no permissions"));
  expect(onDone).not.toHaveBeenCalled();
  expect(tabIds()).toEqual(["t1"]);
  expect(confirmButton()).not.toHaveAttribute("aria-disabled");
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  vi.mocked(ipc.keyDelete).mockResolvedValue(true);
  fireEvent.click(confirmButton());
  await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
  expect(ipc.keyDelete).toHaveBeenCalledTimes(2);
});

test("lookalike_keys_are_other_keys: only the tab of these exact bytes closes, in this database", async () => {
  vi.mocked(ipc.keyDelete).mockResolvedValue(true);
  // The same word composed and decomposed, a byte and the text of its escape, another database.
  const composed = { schema: "db3", name: "café" };
  const decomposed = { schema: "db3", name: "cafe\u0301" };
  const escapeText = { schema: "db3", name: "caf\\\\xc3\\\\xa9" };
  const otherDb = { schema: "db4", name: "café" };
  const workspace = ws({
    tabs: [keyTab("a", composed), keyTab("b", decomposed), keyTab("c", escapeText), keyTab("d", otherDb, 1)],
    activeTabId: "a",
    mru: ["a", "b", "c", "d"],
    split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "d" },
  });
  const { onDone } = mount(workspace, decomposed);
  // The decomposed accent is spelled out: it does not read like the composed "café" of tab a.
  expect(screen.getByLabelText(d.key).textContent).toBe("cafe\\xcc\\x81");
  fireEvent.click(confirmButton());
  await waitFor(() => expect(onDone).toHaveBeenCalled());
  expect(vi.mocked(ipc.keyDelete).mock.calls[0][1]).toEqual({ schema: "db3", name: "cafe\u0301" });
  expect(vi.mocked(ipc.keyDelete).mock.calls[0][1].name).not.toBe(composed.name);
  expect(tabIds()).toEqual(["a", "c", "d"]);
});

test("a key name of megabytes is cut in the dialog and said to be; the whole key is what is deleted", async () => {
  vi.mocked(ipc.keyDelete).mockResolvedValue(true);
  const name = "big:" + "\\xff".repeat(300_000);
  mount(ws({ tabs: [keyTab("t1", { schema: "db3", name })] }), { schema: "db3", name });
  expect(name.length).toBeGreaterThan(DELETE_NAME_SHOWN);
  expect(screen.getByLabelText(d.key).textContent).toBe(keyLabel(name));
  expect((screen.getByLabelText(d.key).textContent ?? "").length).toBeLessThan(320);
  expect(command()).toBe(d.unlink(keyLabel(name)));
  expect(screen.getByText(d.nameCut(name.length))).toBeInTheDocument();
  fireEvent.click(confirmButton());
  await waitFor(() => expect(tabIds()).toEqual([]));
  expect(vi.mocked(ipc.keyDelete).mock.calls[0][1].name).toBe(name);
});

test("bidi_and_invisible_characters_are_drawn_as_bytes in the key and the command; the key deleted is the tab's", async () => {
  vi.mocked(ipc.keyDelete).mockResolvedValue(true);
  const spoofed = { schema: "db3", name: "invoice\u202efdp.exe" };
  const plain = { schema: "db3", name: "invoicefdp.exe" };
  const first = mount(ws({ tabs: [keyTab("t1", plain)] }), plain);
  const plainKey = screen.getByLabelText(d.key).textContent;
  const plainCommand = command();
  first.unmount();
  mount(ws({ tabs: [keyTab("t1", spoofed), keyTab("t2", plain)] }), spoofed);
  expect(screen.getByLabelText(d.key).textContent).toBe("invoice\\xe2\\x80\\xaefdp.exe");
  expect(command()).toBe('UNLINK "invoice\\xe2\\x80\\xaefdp.exe"');
  expect(screen.getByLabelText(d.key).textContent).not.toBe(plainKey);
  expect(command()).not.toBe(plainCommand);
  expect(screen.getByRole("dialog").textContent).not.toMatch(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f]/);
  fireEvent.click(confirmButton());
  await waitFor(() => expect(tabIds()).toEqual(["t2"]));
  expect(vi.mocked(ipc.keyDelete).mock.calls[0][1]).toEqual(spoofed);
});

test("is named by its title and described by the target sentence, not the command", () => {
  mount();
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveAccessibleName(d.title);
  const description = dialog.getAttribute("aria-describedby");
  expect(description).toBeTruthy();
  expect(dialog).toHaveAccessibleDescription(expect.stringContaining("db3"));
  expect(dialog).not.toHaveAccessibleDescription(expect.stringContaining("UNLINK"));
});

// #772 / #812: tabs of the deleted key with pending changes are asked about BEFORE the delete.
const dirty = (tabId: string, object: ObjectRef) =>
  usePendingChanges.getState().setCell(tabId, object, [["id", { t: "int", v: 1 }]], "v", { t: "text", v: "b" }, [{ t: "int", v: 1 }, { t: "text", v: "a" }], ["id", "v"]);
const OTHER: ObjectRef = { schema: "db3", name: "other" };
const mountDirty = (dirtyIds: string[]) => {
  vi.mocked(ipc.keyDelete).mockResolvedValue(true);
  const tabs = [keyTab("t1", KEY), keyTab("t2", KEY), keyTab("t3", KEY), keyTab("o1", OTHER)];
  const view = mount(ws({ tabs, activeTabId: "t1", mru: ["t1", "t2", "t3", "o1"] }));
  for (const id of dirtyIds) dirty(id, KEY);
  dirty("o1", OTHER);
  return view;
};
const discardButton = () => screen.getByRole("button", { name: d.discardConfirm });

test("dirty tabs: the question names the key and the tab count BEFORE any delete; Cancel deletes nothing and closes nothing", () => {
  const { onCancel, onDone } = mountDirty(["t1", "t2"]);
  fireEvent.click(confirmButton());
  expect(screen.getByRole("alert")).toHaveTextContent(d.discardAsk("shop:cart:42", 2, 2));
  expect(ipc.keyDelete).not.toHaveBeenCalled();
  fireEvent.click(cancelButton());
  expect(onCancel).toHaveBeenCalled();
  expect(onDone).not.toHaveBeenCalled();
  expect(ipc.keyDelete).not.toHaveBeenCalled();
  expect(tabIds()).toEqual(["t1", "t2", "t3", "o1"]);
  expect(usePendingChanges.getState().count("t1")).toBe(1);
  expect(usePendingChanges.getState().count("t2")).toBe(1);
});

test("dirty tabs: Discard closes them (and the clean one) and sends the delete once; the other key's tab stays", async () => {
  const { onDone } = mountDirty(["t1", "t2"]);
  fireEvent.click(confirmButton());
  fireEvent.click(discardButton());
  await waitFor(() => expect(onDone).toHaveBeenCalled());
  expect(ipc.keyDelete).toHaveBeenCalledTimes(1);
  expect(tabIds()).toEqual(["o1"]);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(usePendingChanges.getState().count("o1")).toBe(1);
});

test("a single dirty tab: the question counts one tab; Discard deletes and closes it", async () => {
  const { onDone } = mountDirty(["t2"]);
  fireEvent.click(confirmButton());
  expect(screen.getByRole("alert")).toHaveTextContent(d.discardAsk("shop:cart:42", 1, 1));
  fireEvent.click(discardButton());
  await waitFor(() => expect(onDone).toHaveBeenCalled());
  expect(ipc.keyDelete).toHaveBeenCalledTimes(1);
  expect(tabIds()).toEqual(["o1"]);
});

test("only clean tabs: no question, the delete is sent and the tabs close after it succeeded", async () => {
  const gate = deferred<boolean>();
  vi.mocked(ipc.keyDelete).mockReturnValue(gate.promise);
  const tabs = [keyTab("t1", KEY), keyTab("t2", KEY), keyTab("o1", OTHER)];
  const { onDone } = mount(ws({ tabs, activeTabId: "t1", mru: ["t1", "t2", "o1"] }));
  fireEvent.click(confirmButton());
  expect(screen.queryByRole("alert")).toBeNull();
  expect(ipc.keyDelete).toHaveBeenCalledTimes(1);
  expect(tabIds()).toEqual(["t1", "t2", "o1"]);
  await act(async () => gate.resolve(true));
  await waitFor(() => expect(onDone).toHaveBeenCalled());
  expect(tabIds()).toEqual(["o1"]);
});

test("a delete in flight over another modal consumes Escape: the modal below stays open", async () => {
  const flight = deferred<boolean>();
  vi.mocked(ipc.keyDelete).mockReturnValue(flight.promise);
  const below = vi.fn();
  const workspace = ws();
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: workspace.id });
  function Below() {
    const ref = useRef<HTMLDivElement>(null);
    useModalFocus(ref, undefined, below);
    return <div ref={ref} role="dialog" aria-modal="true" aria-label="below" />;
  }
  render(
    <>
      <Below />
      <KeyDeleteDialog workspace={workspace} object={KEY} onDone={vi.fn()} onCancel={vi.fn()} />
    </>,
  );
  fireEvent.click(confirmButton());
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(below).not.toHaveBeenCalled();
  await act(async () => flight.resolve(true));
});
