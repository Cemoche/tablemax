import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import App from "./App";
import * as ipc from "./lib/ipc";
import type { ConnectionConfig } from "./lib/types";
import { useConnections } from "./stores/connections";
import { useFlags } from "./stores/flags";
import type { SessionSnapshot } from "./stores/session";
import { useWorkspaces } from "./stores/workspaces";

vi.mock("./lib/ipc");
vi.mock("./features/grid/TableDataTab", () => ({
  TableDataTab: ({ workspaceId }: { workspaceId: string }) => <p>{`table data in ${workspaceId}`}</p>,
}));
vi.mock("./features/editor/QueryTab", () => ({
  QueryTab: ({ workspace }: { workspace: { id: string } }) => <p>{`query editor in ${workspace.id}`}</p>,
}));

const cfg: ConnectionConfig = {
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
      tabs: [
        { kind: "table", object: { schema: "public", name: "users" }, preview: false },
        { kind: "query", title: "Query 1", sql: "select 1" },
      ],
    },
  ],
};

beforeEach(() => {
  vi.resetAllMocks();
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useFlags.setState({ mongodb: false, sqlserver: false, redis: false, clickhouse: false });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, connectRequest: null, queryTabAsk: null, queryTabPending: null });
  useConnections.setState({ items: [] });
  vi.mocked(ipc.connectionsList).mockResolvedValue([cfg]);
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
  await new Promise((r) => setTimeout(r, 0));
  vi.restoreAllMocks();
});

/** A tab's context menu opened on the tab "users", which had the focus before it. */
async function openTabMenu() {
  const user = userEvent.setup();
  render(<App />);
  const users = await screen.findByRole("tab", { name: "users" });
  users.focus();
  fireEvent.contextMenu(users);
  expect(await screen.findByRole("menu")).toBeInTheDocument();
  return { user, users };
}

describe("a global shortcut that opens a dialog closes the open context menu (#743)", () => {
  test("Open anything: the menu is gone, the palette holds the focus, closing it gives the focus back to the tab", async () => {
    const { user, users } = await openTabMenu();
    await user.keyboard("{Control>}p{/Control}");
    const palette = await screen.findByRole("dialog");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(palette.contains(document.activeElement)).toBe(true);
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(users).toHaveFocus();
  });

  test("Settings: the menu is gone, the dialog holds the focus, closing it gives the focus back to the tab", async () => {
    const { user, users } = await openTabMenu();
    await user.keyboard("{Control>},{/Control}");
    const dialog = await screen.findByRole("dialog");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(dialog.contains(document.activeElement)).toBe(true);
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(users).toHaveFocus();
  });

  test("the tab switcher: the menu is gone when its list opens", async () => {
    const { user } = await openTabMenu();
    await user.keyboard("{Control>}{Tab}");
    expect(screen.queryByRole("menu")).toBeNull();
    await user.keyboard("{/Control}");
  });
});
