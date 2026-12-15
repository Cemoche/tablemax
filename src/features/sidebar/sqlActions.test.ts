import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { useChrome } from "../../stores/chrome";
import { useSavedQueries } from "../../stores/savedQueries";
import { type Workspace, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { insertSql, openSqlTab, runSqlInNewTab } from "./sqlActions";

vi.mock("../../lib/ipc");

const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "dev",
  dialect: "postgres",
  capabilities: sqlCapabilities("postgres"),
  status: "connected",
  database: null,
  schemas: ["public"],
  currentSchema: "public",
  tabs: [{ id: "t1", kind: "table", object: { schema: "public", name: "users" }, title: "users", preview: false }],
  activeTabId: "t1",
  mru: ["t1"],
  ...over,
});
const tabs = () => useWorkspaces.getState().workspaces[0].tabs;
const ask = () => useWorkspaces.getState().queryTabAsk;

beforeEach(() => {
  vi.resetAllMocks();
  useWorkspaces.setState({ workspaces: [ws()], activeWorkspaceId: "w1", queryTabAsk: null, connectRequest: null });
  useChrome.setState({ runRequests: {} });
});

// #371: History's Open / Run / Insert and Queries' Open / Run, on a connected and a disconnected workspace.

test("on a connected workspace History's Open, Run and Insert (no SQL tab on screen) open the tab at once", () => {
  openSqlTab("w1", "select 1");
  expect(tabs()[tabs().length - 1]).toMatchObject({ kind: "query", sql: "select 1" });
  runSqlInNewTab("w1", "select 2");
  const ran = tabs()[tabs().length - 1];
  expect(ran).toMatchObject({ kind: "query", sql: "select 2" });
  expect(useChrome.getState().runRequests[ran.id]).toBe(1);
  useWorkspaces.getState().activateTab("w1", "t1");
  insertSql("w1", "select 3");
  expect(tabs()[tabs().length - 1]).toMatchObject({ kind: "query", sql: "select 3" });
  expect(ask()).toBeNull();
});

test("on a disconnected workspace they open no tab, run nothing and offer to connect with the text", () => {
  useWorkspaces.setState({ workspaces: [ws({ status: "disconnected" })] });
  openSqlTab("w1", "select 1");
  expect(ask()).toEqual({ wsId: "w1", request: { sql: "select 1" } });
  runSqlInNewTab("w1", "select 2");
  expect(ask()).toEqual({ wsId: "w1", request: { sql: "select 2", run: true } });
  insertSql("w1", "select 3");
  expect(ask()).toEqual({ wsId: "w1", request: { sql: "select 3" } });
  expect(tabs()).toHaveLength(1);
  expect(useChrome.getState().runRequests).toEqual({});
  expect(useWorkspaces.getState().connectRequest).toBeNull();
});

test("a saved query opened or run on a disconnected workspace offers to connect, linked to its name", async () => {
  useWorkspaces.setState({ workspaces: [ws({ status: "disconnected" })] });
  vi.mocked(ipc.savedQueryRead).mockResolvedValue("select 4");
  await useSavedQueries.getState().open("w1", "Daily");
  expect(ask()).toEqual({ wsId: "w1", request: { sql: "select 4", savedName: "Daily", run: undefined } });
  await useSavedQueries.getState().open("w1", "Daily", { run: true });
  expect(ask()).toEqual({ wsId: "w1", request: { sql: "select 4", savedName: "Daily", run: true } });
  expect(tabs()).toHaveLength(1);
  expect(useChrome.getState().runRequests).toEqual({});
});

test("a saved query run on a connected workspace opens its linked tab and runs it", async () => {
  vi.mocked(ipc.savedQueryRead).mockResolvedValue("select 4");
  await useSavedQueries.getState().open("w1", "Daily", { run: true });
  const tab = tabs()[tabs().length - 1];
  expect(tab).toMatchObject({ kind: "query", title: "Daily", savedName: "Daily", sql: "select 4" });
  expect(useChrome.getState().runRequests[tab.id]).toBe(1);
});
