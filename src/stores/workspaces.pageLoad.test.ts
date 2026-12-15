import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import type { ConnectionConfig, WindowReady, WorkspaceInfo } from "../lib/types";
import type * as WorkspacesModule from "./workspaces";
import type * as ConnectionsModule from "./connections";
import type * as PageLoadModule from "../lib/pageLoad";
import { sqlCapabilities } from "./workspaces";

vi.mock("../lib/ipc");

const cfg: ConnectionConfig = {
  id: "c1",
  name: "Local PG",
  color: "swatch-1",
  envTag: "dev",
  kind: "postgres",
  host: "localhost",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
};
const info: WorkspaceInfo = {
  workspaceId: "w1",
  security: { tls: "unknown", sshTunnel: false },
  connectionId: "c1",
  dialect: "postgres",
  serverVersion: "16",
  database: null,
  target: "server-1",
  capabilities: { ...sqlCapabilities("postgres") },
};

/** A fresh page: its own pageLoad module and stores. */
let workspaces: typeof WorkspacesModule;
let pageLoad: typeof PageLoadModule;
let answer!: (r: WindowReady) => void;
beforeEach(async () => {
  vi.resetAllMocks();
  vi.resetModules();
  vi.mocked(ipc.windowReady).mockReturnValue(new Promise((r) => (answer = r)));
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info);
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  workspaces = await import("./workspaces");
  pageLoad = await import("../lib/pageLoad");
  const connections: typeof ConnectionsModule = await import("./connections");
  connections.useConnections.setState({ items: [cfg] });
});

/** Lets every pending promise callback run. */
const settle = () => new Promise((r) => setTimeout(r, 0));

test("open_waits_for_page_load (#695): no workspace opens before this page's windowReady answered", async () => {
  void pageLoad.pageReady();
  const opened = workspaces.useWorkspaces.getState().openWorkspace("c1");
  await settle();
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();
  answer({ label: "main", openConnection: null });
  await opened;
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
  expect(ipc.windowReady).toHaveBeenCalledTimes(1);
  expect(vi.mocked(ipc.windowReady).mock.invocationCallOrder[0]).toBeLessThan(
    vi.mocked(ipc.workspaceOpen).mock.invocationCallOrder[0],
  );
});

test("restored_connect_waits_for_page_load: a restored workspace connects in place after windowReady, which is sent once", async () => {
  const { useWorkspaces } = workspaces;
  useWorkspaces.getState().restoreWorkspaces(
    [
      {
        id: "restored:1",
        connectionId: "c1",
        name: "Local PG",
        color: "swatch-1",
        envTag: "dev",
        dialect: "postgres",
        status: "disconnected",
        database: null,
        schemas: ["public"],
        currentSchema: "public",
        tabs: [],
        activeTabId: null,
        mru: [],
      },
    ],
    "restored:1",
  );
  // Nothing started the page load yet: the open starts it.
  const opened = useWorkspaces.getState().openWorkspace("c1");
  await settle();
  expect(ipc.windowReady).toHaveBeenCalledTimes(1);
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();
  answer({ label: "main", openConnection: null });
  await opened;
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
  expect(useWorkspaces.getState().workspaces[0]).toMatchObject({ connectionId: "c1", status: "connected" });
  const id = useWorkspaces.getState().workspaces[0].id;
  // Later opens do not ask again.
  await useWorkspaces.getState().closeWorkspace(id);
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ipc.windowReady).toHaveBeenCalledTimes(1);
});
