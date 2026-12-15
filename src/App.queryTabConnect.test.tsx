import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import App from "./App";
import { runSqlInNewTab } from "./features/sidebar/sqlActions";
import * as ipc from "./lib/ipc";
import { strings } from "./lib/strings";
import type { ConnectionConfig } from "./lib/types";
import { useChrome } from "./stores/chrome";
import { useConnections } from "./stores/connections";
import { useFlags } from "./stores/flags";
import type { SessionSnapshot } from "./stores/session";
import { sqlCapabilities, useWorkspaces } from "./stores/workspaces";

// #371 end to end with the real SQL tab: a Run asked for on a disconnected workspace goes,
// once connected, through the tab's normal Run (safe mode asks before anything executes).

vi.mock("./lib/ipc");
vi.mock("./features/grid/TableDataTab", () => ({
  TableDataTab: () => <p>table data</p>,
}));
vi.mock("./features/grid/DataGrid", () => ({ DataGrid: () => <div data-testid="grid" /> }));
// CodeMirror does not lay out in jsdom: a textarea stands in for the editor.
vi.mock("./features/editor/SqlEditor", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./features/editor/SqlEditor")>();
  return {
    ...actual,
    SqlEditor: (p: { value: string; onChange: (v: string) => void }) => (
      <textarea aria-label="SQL editor" value={p.value} onChange={(e) => p.onChange(e.target.value)} />
    ),
  };
});

const cfg: ConnectionConfig = {
  id: "c1",
  name: "Prod PG",
  color: "swatch-1",
  envTag: "prod",
  safeMode: null,
  kind: "postgres",
  host: "db.internal",
  port: 5432,
  user: "u",
  database: "app",
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
};

const session: SessionSnapshot = {
  version: 1,
  activeWorkspaceIndex: 0,
  workspaces: [
    {
      connectionId: "c1",
      currentSchema: "public",
      database: "app",
      activeTabIndex: 0,
      tabs: [{ kind: "table", object: { schema: "public", name: "users" }, preview: false }],
    },
  ],
};

beforeEach(() => {
  vi.resetAllMocks();
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useFlags.setState({ mongodb: false, sqlserver: false, redis: false, clickhouse: false });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, connectRequest: null, queryTabAsk: null, queryTabPending: null });
  useConnections.setState({ items: [] });
  useChrome.setState({ runRequests: {} });
  vi.mocked(ipc.connectionsList).mockResolvedValue([cfg]);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(session));
  vi.mocked(ipc.sessionSave).mockResolvedValue(undefined);
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  vi.mocked(ipc.objectsList).mockResolvedValue([]);
  vi.mocked(ipc.routinesList).mockResolvedValue([]);
  vi.mocked(ipc.databasesList).mockResolvedValue([]);
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] });
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
  vi.mocked(ipc.appVersion).mockResolvedValue("1.2.3");
  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s1");
});

test("History's Run on a disconnected prod workspace: the offer says it runs; once connected the run asks first", async () => {
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("tab", { name: "users" });
  const wsId = useWorkspaces.getState().workspaces[0].id;
  act(() => runSqlInNewTab(wsId, "delete from t"));
  const ask = await screen.findByRole("dialog", { name: strings.workspace.connectForTabTitle });
  expect(ask).toHaveTextContent(strings.workspace.connectForTabRunMessage("Prod PG"));
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();
  expect(ipc.sqlExecute).not.toHaveBeenCalled();

  vi.mocked(ipc.workspaceOpen).mockResolvedValueOnce({
    workspaceId: "w1",
    security: { tls: "unknown", sshTunnel: false },
    connectionId: "c1",
    dialect: "postgres",
    serverVersion: "16",
    target: "server-1",
    database: "app",
    capabilities: sqlCapabilities("postgres"),
  });
  // The backend's safe mode refuses an unconfirmed write batch before running anything.
  vi.mocked(ipc.sqlExecute).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  await user.click(within(ask).getByRole("button", { name: strings.workspace.connectForTabOk }));

  await waitFor(() => expect(ipc.sqlExecute).toHaveBeenCalledTimes(1));
  const call = vi.mocked(ipc.sqlExecute).mock.calls[0];
  expect(call[0]).toBe("s1");
  expect(call[1]).toEqual(["delete from t"]);
  expect(call[3] ?? false).toBe(false);
  const confirm = await screen.findByRole("dialog");
  expect(confirm).toHaveTextContent("delete from t");
  expect(confirm).toHaveTextContent("PROD");
  // Nothing ran confirmed.
  expect(ipc.sqlExecute).toHaveBeenCalledTimes(1);
});
