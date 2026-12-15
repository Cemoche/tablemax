import { beforeEach, describe, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { useChrome } from "./chrome";
import { useSavedQueries } from "./savedQueries";
import { type Workspace, useWorkspaces } from "./workspaces";

// #667: a saved query opened or run on a workspace that is not connected follows the rule of
// #371 (PR #665): the user is offered the connection first; nothing connects or runs before.

vi.mock("../lib/ipc");

type Status = Workspace["status"];

const setup = (status: Status, linked: boolean) => {
  useWorkspaces.setState({
    workspaces: [
      {
        id: "w1",
        connectionId: "c1",
        name: "Prod",
        color: "swatch-1",
        envTag: "prod",
        dialect: "postgres",
        status,
        database: null,
        schemas: ["public"],
        currentSchema: "public",
        tabs: linked
          ? [{ id: "t1", kind: "query", title: "q", sql: "delete from t", sqlSessionId: null, savedName: "q", savedSql: "delete from t" }]
          : [],
        activeTabId: linked ? "t1" : null,
        mru: linked ? ["t1"] : [],
      } as Workspace,
    ],
    activeWorkspaceId: "w1",
    connectRequest: null,
    queryTabAsk: null,
    queryTabPending: null,
  });
};
const ws = () => useWorkspaces.getState().workspaces[0];
const runs = () => useChrome.getState().runRequests;

beforeEach(() => {
  vi.resetAllMocks();
  useChrome.setState({ runRequests: {} });
  vi.mocked(ipc.savedQueryRead).mockResolvedValue("delete from t");
});

describe.each([true, false])("saved query, linked tab: %s", (linked) => {
  describe.each(["open", "run"] as const)("%s", (action) => {
    const act = () => useSavedQueries.getState().open("w1", "q", action === "run" ? { run: true } : undefined);

    test("disconnected (or connection failed): the offer first, nothing connects, opens or runs", async () => {
      setup("disconnected", linked);
      await act();
      expect(useWorkspaces.getState().queryTabAsk).toEqual({
        wsId: "w1",
        request: { sql: "delete from t", savedName: "q", run: action === "run" ? true : undefined },
      });
      expect(useWorkspaces.getState().connectRequest).toBeNull();
      expect(ws().tabs).toHaveLength(linked ? 1 : 0);
      expect(runs()).toEqual({});
    });

    test("declined: nothing opens, connects or runs", async () => {
      setup("disconnected", linked);
      await act();
      useWorkspaces.getState().cancelQueryTab();
      expect(useWorkspaces.getState().queryTabAsk).toBeNull();
      expect(useWorkspaces.getState().connectRequest).toBeNull();
      expect(useWorkspaces.getState().queryTabPending).toBeNull();
      expect(ws().tabs).toHaveLength(linked ? 1 : 0);
      expect(runs()).toEqual({});
    });

    test("accepted: the connect starts, the query opens once connected and runs only for Run, once", async () => {
      setup("disconnected", linked);
      await act();
      await act(); // a second press while the offer is open
      useWorkspaces.getState().confirmQueryTab();
      expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: "w1" });
      expect(runs()).toEqual({});
      useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, status: "connected" as const })) }));
      useWorkspaces.getState().settleQueryTab("c1", true);
      expect(ws().tabs.filter((t) => t.kind === "query" && t.savedName === "q")).toHaveLength(1);
      const id = ws().activeTabId!;
      expect(runs()[id]).toBe(action === "run" ? 1 : undefined);
    });

    test("accepted but the connect fails: nothing opens or runs", async () => {
      setup("disconnected", linked);
      await act();
      useWorkspaces.getState().confirmQueryTab();
      useWorkspaces.getState().settleQueryTab("c1", false);
      expect(ws().tabs).toHaveLength(linked ? 1 : 0);
      expect(runs()).toEqual({});
    });

    test.each(["connected", "connecting"] as const)("%s: no offer, as before", async (status) => {
      setup(status, linked);
      await act();
      expect(useWorkspaces.getState().queryTabAsk).toBeNull();
      expect(ws().tabs.filter((t) => t.kind === "query" && t.savedName === "q")).toHaveLength(1);
      expect(Object.keys(runs()).length).toBe(action === "run" ? 1 : 0);
    });
  });
});
