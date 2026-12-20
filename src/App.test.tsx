import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import App from "./App";
import * as ipc from "./lib/ipc";
import { strings } from "./lib/strings";
import type { ConnectionConfig } from "./lib/types";
import { useConnections } from "./stores/connections";
import { useFlags } from "./stores/flags";
import type { SessionSnapshot } from "./stores/session";
import { useQueryRuns } from "./stores/queryRuns";
import { sqlCapabilities, useWorkspaces } from "./stores/workspaces";

vi.mock("./lib/ipc");
vi.mock("./features/grid/TableDataTab", () => ({
  TableDataTab: ({ workspaceId }: { workspaceId: string }) => <p>{`table data in ${workspaceId}`}</p>,
}));
vi.mock("./features/editor/QueryTab", () => ({
  QueryTab: ({ workspace }: { workspace: { id: string } }) => <p>{`query editor in ${workspace.id}`}</p>,
}));

// Node's process (vitest runs on Node); typed locally since the app has no @types/node.
type Listener = (reason: unknown) => void;
const proc = (globalThis as unknown as {
  process: { on(e: string, f: Listener): void; off(e: string, f: Listener): void };
}).process;
const unhandled: unknown[] = [];
const onUnhandled = (reason: unknown) => unhandled.push(reason);

const cfg = (over: Partial<ConnectionConfig> = {}): ConnectionConfig => ({
  id: "c1",
  name: "Prod PG",
  color: "swatch-1",
  envTag: "prod",
  kind: "postgres",
  host: "db.internal",
  port: 5432,
  user: "u",
  database: "app",
  sqlitePath: null,
  passwordMode: "ask",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
  ...over,
});

const session: SessionSnapshot = {
  version: 1,
  activeWorkspaceIndex: 0,
  workspaces: [
    {
      connectionId: "c1",
      currentSchema: "public",
      database: "app",
      activeTabIndex: 0,
      tabs: [
        { kind: "table", object: { schema: "public", name: "users" }, preview: false },
        { kind: "query", title: "Query 1", sql: "select 1" },
      ],
    },
  ],
};

const info = {
  workspaceId: "w1",
  security: { tls: "unknown" as const, sshTunnel: false },
  connectionId: "c1",
  dialect: "postgres" as const,
  serverVersion: "16",
  target: "server-1",
  database: "app",
  capabilities: sqlCapabilities("postgres"),
};
const passwordRequired = { kind: "auth", message: "password required" };

beforeEach(() => {
  vi.resetAllMocks();
  unhandled.length = 0;
  proc.on("unhandledRejection", onUnhandled);
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useFlags.setState({ sqlserver: false, redis: false, clickhouse: false });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, connectRequest: null, queryTabAsk: null, queryTabPending: null });
  useConnections.setState({ items: [] });
  vi.mocked(ipc.connectionsList).mockResolvedValue([cfg()]);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(session));
  vi.mocked(ipc.sessionSave).mockResolvedValue(undefined);
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  vi.mocked(ipc.objectsList).mockResolvedValue([]);
  vi.mocked(ipc.routinesList).mockResolvedValue([]);
  vi.mocked(ipc.databasesList).mockResolvedValue([]);
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
  vi.mocked(ipc.appVersion).mockResolvedValue("1.2.3");
});
afterEach(async () => {
  // Let pending promise callbacks settle before checking for unhandled rejections.
  await new Promise((r) => setTimeout(r, 0));
  proc.off("unhandledRejection", onUnhandled);
  vi.restoreAllMocks();
  expect(unhandled).toEqual([]);
});

const tab = (name: string) => screen.getByRole("tab", { name });
const reconnect = () => screen.queryByRole("button", { name: strings.session.reconnect });

test("restored_workspace_connects_on_activation", async () => {
  const user = userEvent.setup();
  render(<App />);
  // Tabs come back, the restored workspace is shown disconnected, nothing connects.
  expect(await screen.findByRole("tab", { name: "users" })).toBeInTheDocument();
  expect(tab("Query 1")).toBeInTheDocument();
  expect(screen.getByText(strings.session.disconnected)).toBeInTheDocument();
  expect(reconnect()).toBeInTheDocument();
  expect(screen.queryByText(/table data/)).toBeNull();
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();

  // Activating a tab runs the usual flow: the Ask password is prompted for.
  vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce(passwordRequired);
  await user.click(tab("Query 1"));
  const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
  expect(ipc.workspaceOpen).toHaveBeenCalledWith("c1", null, null, null);

  // Cancel leaves the tabs in place with a Reconnect button.
  await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.cancel }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(reconnect()).toBeInTheDocument();
  expect(screen.getAllByRole("tab")).toHaveLength(2);
  expect(useWorkspaces.getState().workspaces[0].status).toBe("disconnected");
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);

  // Reconnect asks again; the typed password connects the workspace in place.
  vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce(passwordRequired).mockResolvedValueOnce(info);
  await user.click(reconnect()!);
  const again = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
  await user.type(within(again).getByLabelText(strings.secretPrompt.password.label), "pw");
  await user.click(within(again).getByRole("button", { name: strings.secretPrompt.ok }));
  expect(await screen.findByText("query editor in w1")).toBeInTheDocument();
  expect(ipc.workspaceOpen).toHaveBeenLastCalledWith("c1", "pw", null, null);
  expect(reconnect()).toBeNull();
  expect(useWorkspaces.getState().workspaces).toHaveLength(1);
  expect(useWorkspaces.getState().workspaces[0]).toMatchObject({ id: "w1", status: "connected" });
  // The password typed at the prompt is in no store.
  expect(JSON.stringify(useWorkspaces.getState())).not.toContain("pw\"");

  await user.click(tab("users"));
  expect(await screen.findByText("table data in w1")).toBeInTheDocument();
});

test("No password in the prompt saves the connection without one and connects; it is not asked again (#608)", async () => {
  const user = userEvent.setup();
  render(<App />);
  expect(await screen.findByRole("tab", { name: "users" })).toBeInTheDocument();
  vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce(passwordRequired).mockResolvedValueOnce(info);
  vi.mocked(ipc.connectionSave).mockImplementation(async (c) => c);
  await user.click(tab("Query 1"));
  const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
  await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.noPassword }));
  expect(await screen.findByText("query editor in w1")).toBeInTheDocument();
  expect(ipc.connectionSave).toHaveBeenCalledTimes(1);
  expect(vi.mocked(ipc.connectionSave).mock.calls[0]).toEqual([expect.objectContaining({ id: "c1", passwordMode: "none" }), null, null]);
  expect(ipc.workspaceOpen).toHaveBeenLastCalledWith("c1", null, null, null);
  expect(useConnections.getState().items.find((c) => c.id === "c1")?.passwordMode).toBe("none");
});

test("an SSH workspace asks to trust an unknown host key on activation; cancel keeps it", async () => {
  vi.mocked(ipc.connectionsList).mockResolvedValue([
    cfg({
      passwordMode: "keyring",
      ssh: { host: "bastion", port: 22, user: "me", auth: "password", keyFile: null, secretMode: "keyring" },
    }),
  ]);
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();

  vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({
    kind: "hostKeyUnknown",
    message: "SHA256:abc",
    host: "bastion:22",
  });
  await user.click(tab("users"));
  const prompt = await screen.findByRole("dialog", { name: strings.ssh.unknownHostTitle });
  await user.click(within(prompt).getByRole("button", { name: strings.ssh.cancel }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(reconnect()).toBeInTheDocument();
  expect(screen.getAllByRole("tab")).toHaveLength(2);
});

test("a connect error is shown in the disconnected workspace", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
  await user.click(reconnect()!);
  expect(await screen.findByText("connection refused")).toBeInTheDocument();
  expect(reconnect()).toBeInTheDocument();
});

describe("a SQL tab asked for on a disconnected workspace offers to connect first (#371)", () => {
  const sqlButton = () => screen.getByRole("button", { name: strings.toolbar.sql });
  const wsTabs = () => useWorkspaces.getState().workspaces[0].tabs.length;
  const offer = () => screen.queryByRole("dialog", { name: strings.workspace.connectForTabTitle });

  test("Cancel opens no tab, connects nothing and puts the focus back on the button", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    await user.click(sqlButton());
    const ask = await screen.findByRole("dialog", { name: strings.workspace.connectForTabTitle });
    expect(ask).toHaveTextContent(strings.workspace.connectForTabMessage("Prod PG"));
    expect(wsTabs()).toBe(2);
    expect(ipc.workspaceOpen).not.toHaveBeenCalled();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(offer()).toBeNull());
    expect(sqlButton()).toHaveFocus();
    expect(wsTabs()).toBe(2);
    expect(ipc.workspaceOpen).not.toHaveBeenCalled();
  });

  test("Connect runs the normal connect flow (its password prompt), then opens the new tab", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    await user.keyboard("{Control>}t{/Control}");
    const ask = await screen.findByRole("dialog", { name: strings.workspace.connectForTabTitle });
    vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce(passwordRequired).mockResolvedValueOnce(info);
    await user.click(within(ask).getByRole("button", { name: strings.workspace.connectForTabOk }));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    expect(wsTabs()).toBe(2);
    await user.type(within(prompt).getByLabelText(strings.secretPrompt.password.label), "pw");
    await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.ok }));
    expect(await screen.findByRole("tab", { name: "Query 2" })).toHaveAttribute("aria-selected", "true");
    expect(wsTabs()).toBe(3);
    expect(useWorkspaces.getState().workspaces[0]).toMatchObject({ id: "w1", status: "connected" });
  });

  test("a cancelled prompt drops the request: no tab now, none on a later connect", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    await user.click(sqlButton());
    vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce(passwordRequired);
    await user.click(within(offer()!).getByRole("button", { name: strings.workspace.connectForTabOk }));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.cancel }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(wsTabs()).toBe(2);
    // Connecting later for another reason opens nothing extra.
    vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce(info);
    await user.click(reconnect()!);
    expect(await screen.findByText("table data in w1")).toBeInTheDocument();
    expect(wsTabs()).toBe(2);
  });

  test("a connect superseded by another connect of the workspace drops the request", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    await user.click(sqlButton());
    vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce(passwordRequired);
    await user.click(within(offer()!).getByRole("button", { name: strings.workspace.connectForTabOk }));
    await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    // Another connect of it (its Reconnect, a tab activated) supersedes the one at its prompt.
    vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce(info);
    const id = useWorkspaces.getState().workspaces[0].id;
    act(() => useWorkspaces.getState().requestConnect(id));
    expect(await screen.findByText("table data in w1")).toBeInTheDocument();
    expect(useWorkspaces.getState().queryTabPending).toBeNull();
    expect(wsTabs()).toBe(2);
  });

  test("the offer closes when its workspace is closed", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    await user.click(sqlButton());
    expect(offer()).not.toBeNull();
    await act(() => useWorkspaces.getState().closeWorkspace(useWorkspaces.getState().workspaces[0].id));
    expect(offer()).toBeNull();
    expect(useWorkspaces.getState().queryTabAsk).toBeNull();
  });

  test("a failed connect shows its error in the workspace and opens no tab", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    await user.click(sqlButton());
    vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
    await user.click(within(offer()!).getByRole("button", { name: strings.workspace.connectForTabOk }));
    expect(await screen.findByText("connection refused")).toBeInTheDocument();
    expect(wsTabs()).toBe(2);
    expect(useWorkspaces.getState().workspaces[0].status).toBe("disconnected");
    vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce(info);
    await user.click(reconnect()!);
    expect(await screen.findByText("table data in w1")).toBeInTheDocument();
    expect(wsTabs()).toBe(2);
  });
});

const fire = (target: EventTarget, ev: Event) => {
  act(() => {
    target.dispatchEvent(ev);
  });
  return ev.defaultPrevented;
};
const keyEvent = (init: KeyboardEventInit) => new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
const menuEvent = () => new MouseEvent("contextmenu", { bubbles: true, cancelable: true });

test("browser_defaults_linux: WebKitGTK has no browser keys, nothing cancelled; its context menu (Reload) is", async () => {
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  expect(fire(document.body, keyEvent({ key: "F5", code: "F5" }))).toBe(false);
  expect(fire(tab("users"), menuEvent())).toBe(true);
});

test("browser_defaults_windows: WebView2's own keys are cancelled, the app's shortcuts on them still act", async () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce(info);
  await user.click(tab("users"));
  expect(await screen.findByText("table data in w1")).toBeInTheDocument();
  expect(fire(document.body, keyEvent({ key: "F5", code: "F5" }))).toBe(true);
  expect(fire(document.body, keyEvent({ key: "j", code: "KeyJ", ctrlKey: true }))).toBe(true);
  expect(fire(document.body, keyEvent({ key: "c", code: "KeyC", ctrlKey: true }))).toBe(false);
  expect(fire(tab("users"), menuEvent())).toBe(true);
  // Ctrl+Shift+R is the app's Reconnect and WebView2's hard reload: the first acts, not the second.
  vi.mocked(ipc.workspaceReconnect).mockResolvedValueOnce(info);
  expect(fire(document.body, keyEvent({ key: "R", code: "KeyR", ctrlKey: true, shiftKey: true }))).toBe(true);
  expect(ipc.workspaceReconnect).toHaveBeenCalledWith("w1");
  expect(await screen.findByText("table data in w1")).toBeInTheDocument();
});

test("Ctrl+Shift+R reconnects a connected workspace in place, tabs kept (#123)", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce(info);
  await user.click(tab("users"));
  expect(await screen.findByText("table data in w1")).toBeInTheDocument();

  let done!: (v: typeof info) => void;
  vi.mocked(ipc.workspaceReconnect).mockReturnValueOnce(new Promise((r) => (done = r)));
  await user.keyboard("{Control>}{Shift>}r{/Shift}{/Control}");
  expect(ipc.workspaceReconnect).toHaveBeenCalledWith("w1");
  // Visible while it reconnects; the tab's content comes back (and loads again) after.
  expect(await screen.findByText(strings.session.connecting)).toBeInTheDocument();
  expect(screen.queryByText("table data in w1")).toBeNull();
  await act(async () => done({ ...info, serverVersion: "17" }));
  expect(await screen.findByText("table data in w1")).toBeInTheDocument();
  expect(tab("users")).toBeInTheDocument();
  expect(tab("Query 1")).toBeInTheDocument();
  expect(useWorkspaces.getState().workspaces[0]).toMatchObject({ id: "w1", status: "connected", serverVersion: "17" });
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
  expect(ipc.workspaceClose).not.toHaveBeenCalled();

  // A running query: asked first; Cancel changes nothing.
  const queryTab = useWorkspaces.getState().workspaces[0].tabs[1].id;
  act(() => useQueryRuns.getState().start(queryTab, ["select 1"]));
  await user.keyboard("{Control>}{Shift>}r{/Shift}{/Control}");
  const ask = await screen.findByRole("dialog", { name: strings.workspace.reconnectTitle });
  expect(ask).toHaveTextContent(strings.workspace.reconnectMessage("Prod PG", 1, 1));
  await user.click(within(ask).getByRole("button", { name: strings.workspace.reconnectCancel }));
  expect(ipc.workspaceReconnect).toHaveBeenCalledTimes(1);
  act(() => useQueryRuns.getState().drop(queryTab));

  // A failure: disconnected, the error shown; Reconnect then runs the connect flow.
  vi.mocked(ipc.workspaceReconnect).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
  await user.keyboard("{Control>}{Shift>}r{/Shift}{/Control}");
  expect(await screen.findByText("connection refused")).toBeInTheDocument();
  expect(ipc.workspaceClose).toHaveBeenCalledWith("w1");
  expect(useWorkspaces.getState().workspaces[0].status).toBe("disconnected");
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(2);
  vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce({ ...info, workspaceId: "w2" });
  await user.click(reconnect()!);
  expect(await screen.findByText("table data in w2")).toBeInTheDocument();
  expect(ipc.workspaceReconnect).toHaveBeenCalledTimes(2);
});

/** Renders App with the restored workspace connected as w1. */
const connectedApp = async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce(info);
  await user.click(tab("users"));
  expect(await screen.findByText("table data in w1")).toBeInTheDocument();
  return user;
};

test("a reconnect that meets a changed host key shows the warning, not the bare fingerprint (#123)", async () => {
  const user = await connectedApp();
  vi.mocked(ipc.workspaceReconnect).mockRejectedValueOnce({
    kind: "hostKeyChanged",
    message: "SHA256:x",
    host: "h:22",
  });
  await user.keyboard("{Control>}{Shift>}r{/Shift}{/Control}");
  expect(await screen.findByText(strings.ssh.hostKeyChanged("SHA256:x", "h:22"))).toBeInTheDocument();
  expect(useWorkspaces.getState().workspaces[0].status).toBe("disconnected");
  // Nothing is retried on its own after a changed key.
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
});

test("a reconnect whose secret is gone runs the connect flow, which asks for it (#123)", async () => {
  const user = await connectedApp();
  vi.mocked(ipc.workspaceReconnect).mockRejectedValueOnce(passwordRequired);
  vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce({ ...info, workspaceId: "w2" });
  await user.keyboard("{Control>}{Shift>}r{/Shift}{/Control}");
  // The flow starts at the prompt: no attempt without the secret first (#597).
  const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
  await user.type(within(prompt).getByLabelText(strings.secretPrompt.password.label), "pw");
  await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.ok }));
  expect(await screen.findByText("table data in w2")).toBeInTheDocument();
  expect(ipc.workspaceOpen).toHaveBeenLastCalledWith("c1", "pw", null, null);
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(2);
  expect(screen.queryByText(passwordRequired.message)).toBeNull();
});

test("a reconnect refused by the server asks for the password at once: the refused one is not tried again (#597)", async () => {
  const user = await connectedApp();
  const refused = { kind: "auth", message: 'password authentication failed for user "app"' };
  vi.mocked(ipc.workspaceReconnect).mockRejectedValueOnce(refused);
  vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce({ ...info, workspaceId: "w2" });
  await user.keyboard("{Control>}{Shift>}r{/Shift}{/Control}");
  const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
  expect(within(prompt).getByText(refused.message)).toBeInTheDocument();
  // Only the first open of the test ran: no automatic login with the refused password.
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
  await user.type(within(prompt).getByLabelText(strings.secretPrompt.password.label), "new-pw");
  await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.ok }));
  expect(await screen.findByText("table data in w2")).toBeInTheDocument();
  expect(ipc.workspaceOpen).toHaveBeenLastCalledWith("c1", "new-pw", null, null);
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(2);
});

test("a restored workspace whose connection was deleted says so and offers Close, not a dead Reconnect", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  expect(screen.queryByText(strings.session.connectionDeleted)).toBeNull();
  // Deleted from the connections screen while the workspace stays open.
  act(() => useConnections.setState({ items: [] }));
  expect(await screen.findByText(strings.session.connectionDeleted)).toBeInTheDocument();
  expect(reconnect()).toBeNull();
  await user.click(screen.getByRole("button", { name: strings.session.closeWorkspace }));
  expect(useWorkspaces.getState().workspaces).toEqual([]);
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
});

test("selecting a disconnected workspace in the connections column connects it", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce(info);
  await user.click(screen.getByRole("button", { name: "Prod PG" }));
  expect(await screen.findByText("table data in w1")).toBeInTheDocument();
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
});

test("closing a never-connected workspace does not call the backend", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  await user.click(screen.getByRole("button", { name: strings.connectionsColumn.close("Prod PG") }));
  expect(useWorkspaces.getState().workspaces).toEqual([]);
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();
});

test("corrupt_session_is_ignored at startup: empty start, the file is not overwritten", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  try {
    vi.mocked(ipc.sessionLoad).mockResolvedValue("{\"version\":1,\"workspaces\":");
    render(<App />);
    expect(await screen.findByText("Prod PG")).toBeInTheDocument();
    expect(screen.queryByRole("navigation", { name: strings.connectionsColumn.label })).toBeNull();
    await vi.advanceTimersByTimeAsync(5000);
    expect(useWorkspaces.getState().workspaces).toEqual([]);
    expect(screen.queryByRole("tab")).toBeNull();
    expect(ipc.sessionSave).not.toHaveBeenCalled();
  } finally {
    vi.useRealTimers();
  }
});

/** The connection's row in the connection list (not its workspace button in the column). */
const listRow = (name: string) => screen.getByRole("option", { name });

test("a restored connection reopened from the connection list shows why it failed", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  await user.click(screen.getByRole("button", { name: strings.connectionsColumn.connections }));
  vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
  await user.dblClick(listRow("Prod PG"));
  expect(await screen.findByText("connection refused")).toBeInTheDocument();
  expect(useWorkspaces.getState().workspaces[0].status).toBe("disconnected");
});

test("a changed SSH host key on a restored connection opened from the list is shown", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  await user.click(screen.getByRole("button", { name: strings.connectionsColumn.connections }));
  vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({
    kind: "hostKeyChanged",
    message: "SHA256:evil",
    host: "bastion:22",
  });
  await user.dblClick(listRow("Prod PG"));
  expect(
    await screen.findByText(strings.ssh.hostKeyChanged("SHA256:evil", "bastion:22")),
  ).toBeInTheDocument();
});

describe("a connection refused for its TLS, opened from the list (#588)", () => {
  const UNTRUSTED =
    "The server's certificate is not issued by an authority this computer trusts (it may be self-signed).";
  const NO_TLS = "The server, or something on the network path, refused an encrypted connection (TLS).";
  const remote = cfg({ host: "db.example.test", passwordMode: "keyring", ssl: { ...cfg().ssl, mode: "verifyFull" } });

  /** The connection list on screen (the restored workspace stays behind it). */
  const showList = async () => {
    vi.mocked(ipc.connectionsList).mockResolvedValue([remote]);
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    await user.click(screen.getByRole("button", { name: strings.connectionsColumn.connections }));
    return user;
  };

  test("Connect without verifying saves Require (with the password the save asks for) and opens once more", async () => {
    const user = await showList();
    vi.mocked(ipc.workspaceOpen)
      .mockRejectedValueOnce({ kind: "certificateUntrusted", message: UNTRUSTED })
      .mockResolvedValueOnce(info);
    // A weaker mode does not take the stored password along (#597): the save wants it again.
    vi.mocked(ipc.connectionSave).mockRejectedValueOnce(passwordRequired).mockImplementationOnce(async (c) => c);
    await user.dblClick(listRow("Prod PG"));
    const dialog = await screen.findByRole("dialog", { name: strings.tls.certificateTitle });
    expect(within(dialog).getByText(UNTRUSTED)).toBeInTheDocument();
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    await user.click(within(dialog).getByRole("button", { name: strings.tls.connectUnverified }));
    const prompt = await screen.findByRole("dialog", { name: strings.secretPrompt.password.title });
    // Asked once, saying why (#597); the answer goes to the save, then to the open.
    expect(within(prompt).getByText(strings.form.passwordWeakerTls)).toBeInTheDocument();
    await user.type(within(prompt).getByLabelText(strings.secretPrompt.password.label), "pw");
    await user.click(within(prompt).getByRole("button", { name: strings.secretPrompt.ok }));
    expect(await screen.findByText("table data in w1")).toBeInTheDocument();
    const saves = vi.mocked(ipc.connectionSave).mock.calls;
    expect(saves).toHaveLength(2);
    expect(saves[1][0]).toEqual({ ...remote, ssl: { ...remote.ssl, mode: "require" } });
    expect(saves[1].slice(1)).toEqual(["pw", null]);
    expect(useConnections.getState().items[0].ssl.mode).toBe("require");
    expect(ipc.workspaceOpen).toHaveBeenCalledTimes(2);
    expect(ipc.workspaceOpen).toHaveBeenLastCalledWith("c1", "pw", null, null);
  });

  test("a server without TLS: Cancel changes nothing; Connect without encryption saves Disable", async () => {
    const user = await showList();
    vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({ kind: "tlsUnavailable", message: NO_TLS });
    await user.dblClick(listRow("Prod PG"));
    let dialog = await screen.findByRole("dialog", { name: strings.tls.unavailableTitle });
    await user.keyboard("{Enter}"); // Cancel has the focus
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);

    vi.mocked(ipc.workspaceOpen)
      .mockRejectedValueOnce({ kind: "tlsUnavailable", message: NO_TLS })
      .mockResolvedValueOnce(info);
    vi.mocked(ipc.connectionSave).mockImplementationOnce(async (c) => c);
    await user.dblClick(listRow("Prod PG"));
    dialog = await screen.findByRole("dialog", { name: strings.tls.unavailableTitle });
    await user.click(within(dialog).getByRole("button", { name: strings.tls.connectUnencrypted }));
    expect(await screen.findByText("table data in w1")).toBeInTheDocument();
    expect(vi.mocked(ipc.connectionSave).mock.calls[0][0].ssl.mode).toBe("disable");
    expect(ipc.workspaceOpen).toHaveBeenCalledTimes(3);
  });

  test("Provide the CA certificate opens the connection's form with its CA… button focused", async () => {
    const user = await showList();
    vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({ kind: "certificateUntrusted", message: UNTRUSTED });
    await user.dblClick(listRow("Prod PG"));
    const dialog = await screen.findByRole("dialog", { name: strings.tls.certificateTitle });
    await user.click(within(dialog).getByRole("button", { name: strings.tls.provideCa }));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: strings.ssl.browseFor(strings.ssl.caFile) })).toHaveFocus(),
    );
    expect((screen.getByLabelText("SSL mode") as HTMLSelectElement).value).toBe("verifyFull");
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
  });
});

test("prod_title_kept: no environment banner, the pill badge and the window title say PROD", async () => {
  vi.mocked(ipc.windowSetTitle).mockResolvedValue(undefined);
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  // The title is set in an effect, which may run after the tab shows (#58: red on a loaded CI).
  await waitFor(() => expect(ipc.windowSetTitle).toHaveBeenLastCalledWith("TableMax — Prod PG [PROD]"));
  const header = screen.getByRole("banner");
  expect(within(header).getByText(strings.statusPill.tags.prod)).toBeInTheDocument();
  // The old banner is gone.
  expect(screen.queryByRole("status", { name: "Environment" })).toBeNull();
});

test("Ctrl+Shift+K shows the connection list from a workspace, its search focused", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  await user.keyboard("{Control>}{Shift>}k{/Shift}{/Control}");
  expect(await screen.findByRole("option", { name: "Prod PG" })).toBeInTheDocument();
  expect(screen.getByRole("searchbox", { name: strings.connections.searchLabel })).toHaveFocus();
  expect(screen.getByRole("region", { name: strings.connections.welcomeLabel })).toBeInTheDocument();
});

test("the palette's Show connections shows the connection list from a workspace (#119)", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  await user.keyboard("{Control>}p{/Control}");
  const dialog = await screen.findByRole("dialog", { name: strings.palette.label });
  await user.type(within(dialog).getByRole("combobox"), ">show connections");
  await user.click(within(dialog).getByText(strings.palette.action.showConnections));
  expect(await screen.findByRole("option", { name: "Prod PG" })).toBeInTheDocument();
  await waitFor(() => expect(screen.getByRole("searchbox", { name: strings.connections.searchLabel })).toHaveFocus());
});

test("Ctrl+N opens a new connection's form; its back button returns to the list", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  render(<App />);
  await screen.findByRole("option", { name: "Prod PG" });
  await user.keyboard("{Control>}n{/Control}");
  expect(screen.getByRole("heading", { name: strings.form.newTitle })).toBeInTheDocument();
  expect(screen.queryByRole("option", { name: "Prod PG" })).toBeNull();
  await user.click(screen.getByRole("button", { name: strings.connections.back }));
  expect(screen.getByRole("option", { name: "Prod PG" })).toBeInTheDocument();
});

test("SQL Server is offered only when the backend says its experimental flag is on; off by default and on a failed read (#327)", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  const drivers = () =>
    [...(screen.getByLabelText(strings.form.driver) as HTMLSelectElement).options].map((o) => o.value);
  /** The app with a new connection's form open; returns what closes it. */
  const openForm = async () => {
    const { unmount } = render(<App />);
    await screen.findByRole("option", { name: "Prod PG" });
    await waitFor(() => expect(ipc.appFlags).toHaveBeenCalled());
    await user.keyboard("{Control>}n{/Control}");
    await screen.findByLabelText(strings.form.driver);
    return unmount;
  };
  // The flags not read yet (the mock answers nothing): the stable engines only (MongoDB is one, #76).
  let close = await openForm();
  expect(drivers()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "mongoDb"]);
  close();
  // Off, with another experimental engine on.
  vi.mocked(ipc.appFlags).mockResolvedValue({ sqlserver: false, redis: false, clickhouse: false });
  close = await openForm();
  await waitFor(() => expect(drivers()).toContain("mongoDb"));
  expect(drivers()).not.toContain("sqlServer");
  close();
  // A backend that does not know the flag yet answers without it: off.
  vi.mocked(ipc.appFlags).mockResolvedValue({ redis: false } as never);
  close = await openForm();
  expect(drivers()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "mongoDb"]);
  close();
  // A failed read leaves it off.
  vi.mocked(ipc.appFlags).mockRejectedValue({ kind: "io", message: "no backend" });
  close = await openForm();
  expect(drivers()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "mongoDb"]);
  close();
  vi.mocked(ipc.appFlags).mockResolvedValue({ sqlserver: true, redis: false, clickhouse: false });
  await openForm();
  await waitFor(() => expect(drivers()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "sqlServer", "mongoDb"]));
  // And its URL is taken by Import from URL… (off, the dialog refuses it: UrlImportDialog.test.tsx).
  await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
  const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
  await user.type(within(dialog).getByLabelText(strings.url.label), "sqlserver://sa@db.example.com/shop");
  expect(within(dialog).queryByRole("alert")).toBeNull();
  expect(within(dialog).getByRole("button", { name: strings.url.open })).toBeEnabled();
});

test("mongo_visible_without_flag: MongoDB is offered in every build, before the flags arrive, without them, on a failed read (#76)", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  const drivers = () =>
    [...(screen.getByLabelText(strings.form.driver) as HTMLSelectElement).options].map((o) => o.value);
  const { unmount } = render(<App />);
  await screen.findByRole("option", { name: "Prod PG" });
  await user.keyboard("{Control>}n{/Control}");
  expect(drivers()).toContain("mongoDb");
  unmount();
  vi.mocked(ipc.appFlags).mockRejectedValue({ kind: "io", message: "no flags" });
  const failed = render(<App />);
  await screen.findByRole("option", { name: "Prod PG" });
  await waitFor(() => expect(ipc.appFlags).toHaveBeenCalled());
  await user.keyboard("{Control>}n{/Control}");
  expect(drivers()).toContain("mongoDb");
  // Its URI is taken by Import from URL… with every experimental flag off.
  await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
  const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
  await user.type(within(dialog).getByLabelText(strings.url.label), "mongodb://app@db.example.com/shop");
  expect(within(dialog).queryByRole("alert")).toBeNull();
  expect(within(dialog).getByRole("button", { name: strings.url.open })).toBeEnabled();
  failed.unmount();
  vi.mocked(ipc.appFlags).mockResolvedValue({ sqlserver: false, redis: false, clickhouse: false });
  render(<App />);
  await screen.findByRole("option", { name: "Prod PG" });
  await waitFor(() => expect(ipc.appFlags).toHaveBeenCalled());
  await user.keyboard("{Control>}n{/Control}");
  await waitFor(() => expect(drivers()).toContain("mongoDb"));
});

test("Redis is offered only when the backend says its experimental flag is on; off by default, off on a failed read (#297)", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  const drivers = () =>
    [...(screen.getByLabelText(strings.form.driver) as HTMLSelectElement).options].map((o) => o.value);
  const openForm = async () => {
    const view = render(<App />);
    await screen.findByRole("option", { name: "Prod PG" });
    await waitFor(() => expect(ipc.appFlags).toHaveBeenCalled());
    await user.keyboard("{Control>}n{/Control}");
    return view;
  };
  // No answer, an answer without the flag, the other flags alone, a failed read: no Redis anywhere.
  const off: (() => void)[] = [
    () => {},
    () => vi.mocked(ipc.appFlags).mockResolvedValue({ sqlserver: false, redis: false, clickhouse: false }),
    () => vi.mocked(ipc.appFlags).mockResolvedValue({ sqlserver: true, redis: false, clickhouse: false }),
    () => vi.mocked(ipc.appFlags).mockRejectedValue({ kind: "io", message: "no flags" }),
  ];
  for (const [i, arrange] of off.entries()) {
    arrange();
    const { unmount } = await openForm();
    expect(drivers(), `${i}`).not.toContain("redis");
    expect(document.body.textContent, `${i}`).not.toMatch(/redis/i);
    await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    await user.type(within(dialog).getByLabelText(strings.url.label), "redis://localhost");
    expect(within(dialog).getByRole("alert"), `${i}`).toHaveTextContent(strings.url.invalid);
    expect(document.body.textContent, `${i}`).not.toMatch(/redis/i);
    expect(within(dialog).getByRole("button", { name: strings.url.open }), `${i}`).toBeDisabled();
    unmount();
    vi.mocked(ipc.appFlags).mockClear();
  }
  vi.mocked(ipc.appFlags).mockResolvedValue({ sqlserver: false, redis: true, clickhouse: false });
  await openForm();
  await waitFor(() => expect(drivers()).toContain("redis"));
  expect(drivers()).toContain("mongoDb");
});

test("ClickHouse is offered only when the backend says its experimental flag is on; off before it answers and on a failed read", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  const drivers = () =>
    [...(screen.getByLabelText(strings.form.driver) as HTMLSelectElement).options].map((o) => o.value);
  const openForm = async () => {
    const view = render(<App />);
    await screen.findByRole("option", { name: "Prod PG" });
    await waitFor(() => expect(ipc.appFlags).toHaveBeenCalled());
    await user.keyboard("{Control>}n{/Control}");
    return view;
  };
  // No answer yet, an answer without the flag, the other flags alone, a failed read: no ClickHouse anywhere.
  const off: (() => void)[] = [
    () => {},
    () => vi.mocked(ipc.appFlags).mockResolvedValue({ redis: false, sqlserver: false } as never),
    () => vi.mocked(ipc.appFlags).mockResolvedValue({ sqlserver: true, redis: true, clickhouse: false }),
    () => vi.mocked(ipc.appFlags).mockRejectedValue({ kind: "io", message: "no flags" }),
  ];
  for (const [i, arrange] of off.entries()) {
    arrange();
    const { unmount } = await openForm();
    expect(drivers(), `${i}`).not.toContain("clickHouse");
    expect(document.body.textContent, `${i}`).not.toMatch(/clickhouse/i);
    await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
    const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
    await user.type(within(dialog).getByLabelText(strings.url.label), "clickhouse://localhost");
    expect(within(dialog).getByRole("alert"), `${i}`).toHaveTextContent(strings.url.invalid);
    expect(document.body.textContent, `${i}`).not.toMatch(/clickhouse/i);
    unmount();
    vi.mocked(ipc.appFlags).mockClear();
  }
  vi.mocked(ipc.appFlags).mockResolvedValue({ sqlserver: false, redis: false, clickhouse: true });
  await openForm();
  await waitFor(() => expect(drivers()).toEqual(["postgres", "mySql", "mariaDb", "sqlite", "clickHouse", "mongoDb"]));
  await user.click(screen.getByRole("button", { name: strings.form.importUrl }));
  const dialog = screen.getByRole("dialog", { name: strings.url.dialogTitle });
  await user.type(within(dialog).getByLabelText(strings.url.label), "clickhouse://analyst@ch.example.com/events");
  expect(within(dialog).queryByRole("alert")).toBeNull();
  expect(within(dialog).getByRole("button", { name: strings.url.open })).toBeEnabled();
});

test("the row menu's Edit… opens the connection's form; Create connection… a new one", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  render(<App />);
  const row = await screen.findByRole("option", { name: "Prod PG" });
  row.focus();
  await user.keyboard("{Shift>}{F10}{/Shift}");
  await user.click(screen.getByRole("menuitem", { name: strings.connections.edit }));
  expect(screen.getByRole("heading", { name: strings.form.editTitle })).toBeInTheDocument();
  expect(screen.getByLabelText(strings.form.name)).toHaveValue("Prod PG");
  await user.click(screen.getByRole("button", { name: strings.connections.back }));
  await user.click(screen.getByRole("button", { name: strings.connections.create }));
  expect(screen.getByRole("heading", { name: strings.form.newTitle })).toBeInTheDocument();
});

describe("unsaved edits in the connection form are never dropped silently", () => {
  const dev = cfg({ id: "c2", name: "Dev PG", envTag: "dev" });
  const discardDialog = () => screen.queryByRole("dialog", { name: strings.connections.discardTitle });
  const editRow = async (user: ReturnType<typeof userEvent.setup>, name: string) => {
    screen.getByRole("option", { name }).focus();
    await user.keyboard("{Shift>}{F10}{/Shift}");
    await user.click(screen.getByRole("menuitem", { name: strings.connections.edit }));
  };
  const nameField = () => screen.getByLabelText(strings.form.name) as HTMLInputElement;

  beforeEach(() => {
    vi.mocked(ipc.connectionsList).mockResolvedValue([cfg(), dev]);
    vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  });

  test("clean: back, Ctrl+N and Ctrl+Shift+K go at once; the focus lands on the row, Driver, the search", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("option", { name: "Dev PG" });
    await editRow(user, "Dev PG");
    expect(nameField()).toHaveFocus();
    await user.click(screen.getByRole("button", { name: strings.connections.back }));
    expect(discardDialog()).toBeNull();
    expect(screen.getByRole("option", { name: "Dev PG" })).toHaveFocus();
    await user.keyboard("{Control>}n{/Control}");
    expect(screen.getByRole("heading", { name: strings.form.newTitle })).toBeInTheDocument();
    expect(screen.getByLabelText(strings.form.driver)).toHaveFocus();
    await user.keyboard("{Control>}{Shift>}k{/Shift}{/Control}");
    expect(discardDialog()).toBeNull();
    expect(screen.getByRole("searchbox", { name: strings.connections.searchLabel })).toHaveFocus();
  });

  test("back with no row selected puts the focus in the search", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("option", { name: "Dev PG" });
    await user.click(screen.getByRole("button", { name: strings.connections.create }));
    await user.click(screen.getByRole("button", { name: strings.connections.back }));
    expect(screen.getByRole("searchbox", { name: strings.connections.searchLabel })).toHaveFocus();
  });

  test("Ctrl+Shift+K with the list already shown focuses its search at once", async () => {
    const user = userEvent.setup();
    render(<App />);
    const row = await screen.findByRole("option", { name: "Dev PG" });
    row.focus();
    await user.keyboard("{Control>}{Shift>}k{/Shift}{/Control}");
    expect(screen.getByRole("searchbox", { name: strings.connections.searchLabel })).toHaveFocus();
  });

  test("dirty: back and Ctrl+Shift+K ask; Cancel keeps the edits, Discard drops them", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("option", { name: "Dev PG" });
    await editRow(user, "Dev PG");
    await user.type(nameField(), " 2");
    const back = screen.getByRole("button", { name: strings.connections.back });
    await user.click(back);
    const ask = discardDialog() as HTMLElement;
    expect(within(ask).getByText(strings.connections.discardMessage("Dev PG"))).toBeInTheDocument();
    await user.click(within(ask).getByRole("button", { name: strings.connections.discardCancel }));
    expect(discardDialog()).toBeNull();
    expect(nameField()).toHaveValue("Dev PG 2");
    expect(back).toHaveFocus();
    await user.keyboard("{Control>}{Shift>}k{/Shift}{/Control}");
    await user.click(within(discardDialog() as HTMLElement).getByRole("button", { name: strings.connections.discardOk }));
    expect(screen.getByRole("option", { name: "Dev PG" })).toBeInTheDocument();
    expect(screen.getByRole("searchbox", { name: strings.connections.searchLabel })).toHaveFocus();
    expect(ipc.connectionSave).not.toHaveBeenCalled();
  });

  test("dirty: Ctrl+N and the palette's New connection ask before replacing the form", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("option", { name: "Dev PG" });
    await editRow(user, "Dev PG");
    await user.type(nameField(), " 2");
    await user.keyboard("{Control>}n{/Control}");
    await user.click(within(discardDialog() as HTMLElement).getByRole("button", { name: strings.connections.discardCancel }));
    expect(nameField()).toHaveValue("Dev PG 2");
    await user.keyboard("{Control>}p{/Control}");
    await user.type(within(await screen.findByRole("dialog", { name: strings.palette.label })).getByRole("combobox"), ">");
    await user.click(await screen.findByText(strings.palette.action.newConnection));
    await user.click(within(await screen.findByRole("dialog", { name: strings.connections.discardTitle })).getByRole("button", { name: strings.connections.discardOk }));
    expect(screen.getByRole("heading", { name: strings.form.newTitle })).toBeInTheDocument();
    expect(nameField()).toHaveValue("");
  });

  test("Cancel after the palette's Show connections puts the focus back in the form, not on the body (#42)", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("option", { name: "Dev PG" });
    await editRow(user, "Dev PG");
    await user.type(nameField(), " 2");
    await user.keyboard("{Control>}p{/Control}");
    await user.type(within(await screen.findByRole("dialog", { name: strings.palette.label })).getByRole("combobox"), ">");
    await user.click(await screen.findByText(strings.palette.action.showConnections));
    const ask = await screen.findByRole("dialog", { name: strings.connections.discardTitle });
    // The opener (the palette's field) is gone by now.
    expect(screen.queryByRole("dialog", { name: strings.palette.label })).toBeNull();
    await user.click(within(ask).getByRole("button", { name: strings.connections.discardCancel }));
    expect(discardDialog()).toBeNull();
    expect(nameField()).toHaveValue("Dev PG 2");
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
    expect(document.activeElement).not.toBe(document.body);
    expect(document.querySelector("form[data-connection-form]")).toContainElement(document.activeElement as HTMLElement);
  });

  test("Escape on a clean form returns to the list at once: focus on the selected row, else the search (#118)", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("option", { name: "Dev PG" });
    await editRow(user, "Dev PG");
    expect(nameField()).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(discardDialog()).toBeNull();
    expect(screen.getByRole("option", { name: "Dev PG" })).toHaveFocus();
    await user.click(screen.getByRole("button", { name: strings.connections.create }));
    expect(screen.getByLabelText(strings.form.driver)).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(screen.getByRole("option", { name: "Dev PG" })).toHaveFocus();
  });

  test("Escape on a new form with no row selected puts the focus in the search (#118)", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("option", { name: "Dev PG" });
    await user.click(screen.getByRole("button", { name: strings.connections.create }));
    await user.keyboard("{Escape}");
    expect(screen.getByRole("searchbox", { name: strings.connections.searchLabel })).toHaveFocus();
  });

  test("Escape on a dirty form asks; Escape in the question keeps the form and its edits; Discard drops them (#118)", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("option", { name: "Dev PG" });
    await editRow(user, "Dev PG");
    await user.type(nameField(), " 2");
    await user.keyboard("{Escape}");
    const ask = discardDialog() as HTMLElement;
    expect(within(ask).getByText(strings.connections.discardMessage("Dev PG"))).toBeInTheDocument();
    // Escape in the question is the question's Cancel, nothing more.
    await user.keyboard("{Escape}");
    expect(discardDialog()).toBeNull();
    expect(nameField()).toHaveValue("Dev PG 2");
    expect(nameField()).toHaveFocus();
    await user.keyboard("{Escape}");
    await user.click(within(discardDialog() as HTMLElement).getByRole("button", { name: strings.connections.discardCancel }));
    expect(nameField()).toHaveValue("Dev PG 2");
    expect(nameField()).toHaveFocus();
    await user.keyboard("{Escape}");
    await user.click(within(discardDialog() as HTMLElement).getByRole("button", { name: strings.connections.discardOk }));
    expect(screen.queryByLabelText(strings.form.name)).toBeNull();
    expect(screen.getByRole("option", { name: "Dev PG" })).toHaveFocus();
    expect(ipc.connectionSave).not.toHaveBeenCalled();
  });

  test("Escape over the form in an app modal (Settings, the palette) closes only that modal (#118)", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("option", { name: "Dev PG" });
    await editRow(user, "Dev PG");
    await user.keyboard("{Control>},{/Control}");
    await screen.findByRole("dialog", { name: strings.settings.title });
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", { name: strings.settings.title })).toBeNull();
    expect(nameField()).toHaveValue("Dev PG");
    await user.keyboard("{Control>}p{/Control}");
    await screen.findByRole("dialog", { name: strings.palette.label });
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", { name: strings.palette.label })).toBeNull();
    expect(nameField()).toHaveValue("Dev PG");
    expect(discardDialog()).toBeNull();
  });

  test("the form kept behind a workspace ignores Escape (#118)", async () => {
    vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(session));
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    await user.click(screen.getByRole("button", { name: strings.connectionsColumn.connections }));
    await editRow(user, "Dev PG");
    await user.type(nameField(), " 2");
    vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
    await user.click(screen.getByRole("button", { name: "Prod PG" }));
    await screen.findByRole("tab", { name: "users" });
    act(() => (document.activeElement as HTMLElement | null)?.blur());
    await user.keyboard("{Escape}");
    expect(discardDialog()).toBeNull();
    expect(screen.getByRole("tab", { name: "users" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: strings.connectionsColumn.connections }));
    expect(nameField()).toHaveValue("Dev PG 2");
  });

  test("a Test prompt arriving behind a workspace leaves the shortcuts working and shows on return", async () => {
    vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(session));
    let failTest: (e: unknown) => void = () => {};
    vi.mocked(ipc.connectionTest).mockReturnValueOnce(new Promise((_, reject) => (failTest = reject)));
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    await user.click(screen.getByRole("button", { name: strings.connectionsColumn.connections }));
    await editRow(user, "Dev PG");
    await user.type(nameField(), " 2");
    await user.click(screen.getByRole("button", { name: "Test" }));
    // Off to the workspace while Test runs; then the host key prompt comes in.
    vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
    await user.click(screen.getByRole("button", { name: "Prod PG" }));
    await screen.findByRole("tab", { name: "users" });
    await act(async () => failTest({ kind: "hostKeyUnknown", message: "SHA256:abc", host: "bastion:22" }));
    expect(document.querySelector('[aria-modal="true"]')).toBeNull();
    // Shortcuts still act: Ctrl+Shift+K asks about the form's edits.
    await user.keyboard("{Control>}{Shift>}k{/Shift}{/Control}");
    await user.click(within(discardDialog() as HTMLElement).getByRole("button", { name: strings.connections.discardCancel }));
    // Back on the connections screen, the prompt is there.
    await user.click(screen.getByRole("button", { name: strings.connectionsColumn.connections }));
    expect(screen.getByRole("dialog", { name: strings.ssh.unknownHostTitle })).toBeInTheDocument();
    expect(nameField()).toHaveValue("Dev PG 2");
  });

  test("the pill's Edit: at once when clean, after Discard when the open form has edits", async () => {
    vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(session));
    const user = userEvent.setup();
    render(<App />);
    await screen.findByRole("tab", { name: "users" });
    const pillEdit = async () => {
      await user.click(within(screen.getByRole("banner")).getByRole("button", { name: /^PROD \|/ }));
      await user.click(screen.getByRole("button", { name: strings.connectionPopover.edit }));
    };
    // Clean: the connection's form at once.
    await pillEdit();
    expect(discardDialog()).toBeNull();
    expect(nameField()).toHaveValue("Prod PG");
    // Dirty form of another connection, left for the workspace (it stays, hidden).
    await user.click(screen.getByRole("button", { name: strings.connections.back }));
    await editRow(user, "Dev PG");
    await user.type(nameField(), " 2");
    vi.mocked(ipc.workspaceOpen).mockRejectedValueOnce({ kind: "connection", message: "connection refused" });
    await user.click(screen.getByRole("button", { name: "Prod PG" }));
    await screen.findByRole("tab", { name: "users" });
    // Really hidden behind the workspace: out of the accessibility tree and the tab order.
    expect(nameField().closest("main")).toHaveAttribute("hidden");
    expect(screen.queryByRole("textbox", { name: strings.form.name })).toBeNull();
    await pillEdit();
    await user.click(within(discardDialog() as HTMLElement).getByRole("button", { name: strings.connections.discardCancel }));
    // Cancel: still in the workspace; the edits wait on the connections screen.
    expect(screen.getByRole("tab", { name: "users" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: strings.connectionsColumn.connections }));
    expect(nameField()).toHaveValue("Dev PG 2");
    await user.click(screen.getByRole("button", { name: "Prod PG" }));
    await screen.findByRole("tab", { name: "users" });
    await pillEdit();
    await user.click(within(discardDialog() as HTMLElement).getByRole("button", { name: strings.connections.discardOk }));
    expect(nameField()).toHaveValue("Prod PG");
  });
});

describe("Open SQLite file… (#117)", () => {
  const sqliteInfo = { ...info, connectionId: "s1", dialect: "sqlite" as const, database: null };
  const stored = cfg({
    id: "s1",
    name: "app",
    envTag: "local",
    kind: "sqlite",
    host: "localhost",
    user: "",
    database: null,
    sqlitePath: "/data/app.db",
    passwordMode: "none",
  });
  const openSqlite = () => screen.getByRole("button", { name: strings.connections.openSqlite });
  const newForm = () => screen.queryByRole("heading", { name: strings.form.newTitle });

  beforeEach(() => {
    vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  });

  test("the welcome pane's action picks a SQLite file and fills a new connection's form; Connect opens it", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.filePick).mockResolvedValue("/data/app.db");
    vi.mocked(ipc.connectionSave).mockResolvedValue(stored);
    vi.mocked(ipc.workspaceOpen).mockResolvedValue(sqliteInfo);
    render(<App />);
    await screen.findByRole("option", { name: "Prod PG" });
    await user.click(openSqlite());
    expect(ipc.filePick).toHaveBeenCalledWith("sqlite");
    expect(await screen.findByRole("heading", { name: strings.form.newTitle })).toBeInTheDocument();
    expect(screen.getByLabelText(strings.form.driver)).toHaveValue("sqlite");
    expect(screen.getByLabelText(strings.form.name)).toHaveValue("app");
    expect(screen.getByLabelText(strings.form.sqlitePath)).toHaveValue("/data/app.db");
    // Nothing is written before the user's Connect (or Save).
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: strings.form.connect }));
    await waitFor(() => expect(ipc.workspaceOpen).toHaveBeenCalledWith("s1", null, null, null));
    expect(vi.mocked(ipc.connectionSave).mock.calls[0][0]).toMatchObject({
      id: "",
      kind: "sqlite",
      sqlitePath: "/data/app.db",
    });
    await waitFor(() => expect(newForm()).toBeNull());
    expect(useWorkspaces.getState().activeWorkspaceId).toBe("w1");
  });

  test("cancelling the picker does nothing", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.filePick).mockResolvedValue(null);
    render(<App />);
    await screen.findByRole("option", { name: "Prod PG" });
    await user.click(openSqlite());
    expect(ipc.filePick).toHaveBeenCalledWith("sqlite");
    await act(async () => {});
    expect(newForm()).toBeNull();
    expect(screen.getByRole("option", { name: "Prod PG" })).toBeInTheDocument();
    expect(ipc.connectionSave).not.toHaveBeenCalled();
    expect(ipc.workspaceOpen).not.toHaveBeenCalled();
  });

  test("a picker failure is shown on the connections screen", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.filePick).mockRejectedValue({ kind: "io", message: "no file dialog" });
    render(<App />);
    await screen.findByRole("option", { name: "Prod PG" });
    await user.click(openSqlite());
    expect(await screen.findByText("no file dialog")).toBeInTheDocument();
    expect(newForm()).toBeNull();
  });

  test("a file that does not open shows the connect error over the form, which stays", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.filePick).mockResolvedValue("/data/app.db");
    vi.mocked(ipc.connectionSave).mockResolvedValue(stored);
    vi.mocked(ipc.workspaceOpen).mockRejectedValue({ kind: "connection", message: "file is not a database" });
    render(<App />);
    await screen.findByRole("option", { name: "Prod PG" });
    await user.click(openSqlite());
    await user.click(await screen.findByRole("button", { name: strings.form.connect }));
    expect(await screen.findByText("file is not a database")).toBeInTheDocument();
    expect(screen.getByLabelText(strings.form.sqlitePath)).toHaveValue("/data/app.db");
    expect(useWorkspaces.getState().workspaces).toEqual([]);
  });

  test("Cancel of a running Connect stops the open in the backend; one that finished anyway is closed (#608)", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.filePick).mockResolvedValue("/data/app.db");
    vi.mocked(ipc.connectionSave).mockResolvedValue(stored);
    let finish!: (v: typeof sqliteInfo) => void;
    vi.mocked(ipc.workspaceOpen).mockReturnValueOnce(new Promise((resolve) => (finish = resolve)));
    vi.mocked(ipc.workspaceOpenCancel).mockResolvedValue();
    vi.mocked(ipc.workspaceClose).mockResolvedValue();
    render(<App />);
    await screen.findByRole("option", { name: "Prod PG" });
    await user.click(openSqlite());
    await user.click(await screen.findByRole("button", { name: strings.form.connect }));
    await waitFor(() => expect(ipc.workspaceOpen).toHaveBeenCalledWith("s1", null, null, null));
    await user.click(screen.getByRole("button", { name: strings.form.cancelConnect }));
    expect(ipc.workspaceOpenCancel).toHaveBeenCalledWith("s1");
    await waitFor(() => expect(screen.getByRole("button", { name: strings.form.connect })).toBeEnabled());
    expect(screen.getByLabelText(strings.form.sqlitePath)).toHaveValue("/data/app.db");
    // The backend had opened it before the cancel reached it: closed when its answer lands.
    await act(async () => finish(sqliteInfo));
    await waitFor(() => expect(ipc.workspaceClose).toHaveBeenCalledWith(sqliteInfo.workspaceId));
    await waitFor(() => expect(useWorkspaces.getState().workspaces).toEqual([]));
    expect(screen.getByLabelText(strings.form.sqlitePath)).toBeInTheDocument();
  });

  test("the palette's Open SQLite file… asks before dropping a form's edits, then picks", async () => {
    const user = userEvent.setup();
    vi.mocked(ipc.filePick).mockResolvedValue("/data/app.db");
    render(<App />);
    await screen.findByRole("option", { name: "Prod PG" });
    await user.keyboard("{Control>}n{/Control}");
    await user.type(screen.getByLabelText(strings.form.name), "draft");
    await user.keyboard("{Control>}p{/Control}");
    await user.type(within(await screen.findByRole("dialog", { name: strings.palette.label })).getByRole("combobox"), ">");
    await user.click(await screen.findByText(strings.palette.action.openSqliteFile));
    const ask = await screen.findByRole("dialog", { name: strings.connections.discardTitle });
    expect(ipc.filePick).not.toHaveBeenCalled();
    await user.click(within(ask).getByRole("button", { name: strings.connections.discardOk }));
    await waitFor(() => expect(screen.getByLabelText(strings.form.name)).toHaveValue("app"));
    expect(ipc.filePick).toHaveBeenCalledWith("sqlite");
  });
});
