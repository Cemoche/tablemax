import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import type { UpdateEvent, UpdateInfo, UpdateStatus } from "../lib/types";
import { strings } from "../lib/strings";
import { flushSession } from "./session";
import { DEFAULT_SETTINGS, __resetSettingsQueueForTests, useSettings } from "./settings";
import { __resetUpdatesForTests, pendingWork, useUpdates } from "./updates";
import { sqlCapabilities, useWorkspaces, type Workspace } from "./workspaces";

vi.mock("../lib/ipc");
vi.mock("./session", async (orig) => ({
  ...(await orig<typeof import("./session")>()),
  flushSession: vi.fn(),
  windowCloseTotals: vi.fn(),
}));

const U = strings.updates;

const status = (over: Partial<UpdateStatus> = {}): UpdateStatus => ({
  policy: "ask",
  lastCheck: null,
  askNow: false,
  currentVersion: "0.2.0",
  ...over,
});

const INFO: UpdateInfo = {
  version: "0.3.0",
  currentVersion: "0.2.0",
  date: null,
  notes: "Fixes",
  install: { kind: "inPlace" },
};

beforeEach(async () => {
  vi.resetAllMocks();
  __resetUpdatesForTests();
  __resetSettingsQueueForTests();
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS, loaded: true, error: null });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
  vi.mocked(flushSession).mockResolvedValue(true);
  const { windowCloseTotals } = await import("./session");
  vi.mocked(windowCloseTotals).mockReturnValue({ count: 0, tabs: 0, unsure: false, tables: [], queries: 0, transfers: 0 });
});

test("question_shown_once_when_ask_now: the second launch asks once per session, never under auto or off", async () => {
  vi.mocked(ipc.updateStatus).mockResolvedValue(status({ askNow: true }));
  await useUpdates.getState().loadStatus();
  expect(useUpdates.getState().question).toBe(true);
  useUpdates.getState().dismissQuestion();
  // The page reads the status again (Settings opened): the question does not come back.
  await useUpdates.getState().loadStatus();
  expect(useUpdates.getState().question).toBe(false);

  __resetUpdatesForTests();
  vi.mocked(ipc.updateStatus).mockResolvedValue(status({ askNow: false, policy: "off" }));
  await useUpdates.getState().loadStatus();
  expect(useUpdates.getState().question).toBe(false);
});

test("question_buttons_set_policy (store): an answer saves the policy and closes the question", async () => {
  vi.mocked(ipc.updateStatus).mockResolvedValue(status({ askNow: true }));
  await useUpdates.getState().loadStatus();
  vi.mocked(ipc.updateStatus).mockResolvedValue(status({ policy: "auto" }));
  await useUpdates.getState().answerQuestion("auto");
  expect(useUpdates.getState().question).toBe(false);
  expect(useSettings.getState().settings.updateCheck).toBe("auto");
  expect(vi.mocked(ipc.settingsSet).mock.calls.slice(-1)[0]?.[0].updateCheck).toBe("auto");
});

test("a manual check with a dialog: checking, then up to date, or the update, or a readable error", async () => {
  vi.mocked(ipc.updateStatus).mockResolvedValue(status());
  let answer!: (v: UpdateInfo | null) => void;
  vi.mocked(ipc.updateCheck).mockReturnValue(new Promise((r) => (answer = r)));
  const done = useUpdates.getState().checkNow({ dialog: true });
  expect(useUpdates.getState().dialog).toEqual({ kind: "checking" });
  answer(null);
  expect(await done).toEqual({ kind: "upToDate", version: "0.2.0" });
  expect(ipc.updateCheck).toHaveBeenCalledWith(true);
  expect(useUpdates.getState().dialog).toEqual({ kind: "upToDate", version: "0.2.0" });

  vi.mocked(ipc.updateCheck).mockResolvedValue(INFO);
  await useUpdates.getState().checkNow({ dialog: true });
  expect(useUpdates.getState().dialog).toMatchObject({ kind: "available", info: INFO, download: { kind: "idle" } });

  useUpdates.getState().close();
  vi.mocked(ipc.updateCheck).mockRejectedValue({ kind: "connection", message: "offline" });
  expect(await useUpdates.getState().checkNow({ dialog: false })).toEqual({ kind: "failed", message: "offline" });
  // Without a dialog (Settings' Check Now) only an update opens one.
  expect(useUpdates.getState().dialog).toBeNull();
});

test("a check closed while it runs does not open its answer", async () => {
  vi.mocked(ipc.updateStatus).mockResolvedValue(status());
  let answer!: (v: UpdateInfo | null) => void;
  vi.mocked(ipc.updateCheck).mockReturnValue(new Promise((r) => (answer = r)));
  const done = useUpdates.getState().checkNow({ dialog: true });
  useUpdates.getState().close();
  answer(null);
  await done;
  expect(useUpdates.getState().dialog).toBeNull();
});

test("install_progress_then_restart (store): progress, ready, then the install", async () => {
  useUpdates.getState().announce(INFO);
  let send!: (e: UpdateEvent) => void;
  let finish!: () => void;
  vi.mocked(ipc.updateDownload).mockImplementation((onEvent) => {
    send = onEvent;
    return new Promise((r) => (finish = r));
  });
  const download = useUpdates.getState().startDownload();
  send({ event: "progress", data: { downloaded: 50, total: 200 } });
  expect(useUpdates.getState().dialog).toMatchObject({ download: { kind: "downloading", downloaded: 50, total: 200 } });
  send({ event: "ready" });
  finish();
  await download;
  expect(useUpdates.getState().dialog).toMatchObject({ download: { kind: "ready" } });
});

test("install_flushes_session_first: the session is written before update_install is called", async () => {
  useUpdates.getState().announce(INFO);
  useUpdates.setState({ dialog: { kind: "available", info: INFO, download: { kind: "ready" } } });
  vi.mocked(ipc.updateInstall).mockResolvedValue(undefined);
  await useUpdates.getState().install();
  expect(flushSession).toHaveBeenCalledTimes(1);
  expect(ipc.updateInstall).toHaveBeenCalledTimes(1);
  expect(vi.mocked(flushSession).mock.invocationCallOrder[0]).toBeLessThan(
    vi.mocked(ipc.updateInstall).mock.invocationCallOrder[0],
  );
});

test("a session that cannot be written stops the install", async () => {
  useUpdates.setState({ dialog: { kind: "available", info: INFO, download: { kind: "ready" } } });
  vi.mocked(flushSession).mockResolvedValue(false);
  await useUpdates.getState().install();
  expect(ipc.updateInstall).not.toHaveBeenCalled();
  expect(useUpdates.getState().dialog).toMatchObject({
    download: { kind: "failed", message: U.sessionSaveFailed, step: "install" },
  });
});

test("pendingWork counts the changes, the running queries and transfers, and the SQL sessions", async () => {
  const { windowCloseTotals } = await import("./session");
  vi.mocked(windowCloseTotals).mockReturnValue({ count: 3, tabs: 2, unsure: false, tables: [], queries: 1, transfers: 1 });
  const ws: Workspace = {
    id: "w1",
    connectionId: "c1",
    name: "PG",
    color: "swatch-1",
    envTag: "local",
    dialect: "postgres",
    status: "connected",
    database: "app",
    schemas: [],
    currentSchema: null,
    capabilities: sqlCapabilities("postgres"),
    tabs: [
      { id: "q1", kind: "query", title: "Q1", sql: "", sqlSessionId: "s1" },
      { id: "q2", kind: "query", title: "Q2", sql: "", sqlSessionId: null },
    ],
    activeTabId: "q1",
    mru: ["q1", "q2"],
  } as unknown as Workspace;
  useWorkspaces.setState({ workspaces: [ws], activeWorkspaceId: "w1" });
  expect(pendingWork()).toEqual({ tabs: 2, unsure: false, queries: 1, sessions: 1, transfers: 1 });
});
