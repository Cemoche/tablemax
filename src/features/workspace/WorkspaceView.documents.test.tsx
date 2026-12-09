import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { ConnectionConfig } from "../../lib/types";
import { useConnections } from "../../stores/connections";
import { useDocumentTabs } from "../../stores/documentTabs";
import { useFlags } from "../../stores/flags";
import { usePendingChanges } from "../../stores/pendingChanges";
import { type Workspace, documentCapabilities, useWorkspaces } from "../../stores/workspaces";
import { WorkspaceView } from "./WorkspaceView";

vi.mock("../../lib/ipc");
vi.mock("./ObjectSidebar", () => ({ ObjectSidebar: () => null }));
vi.mock("../grid/TableDataTab", () => ({ TableDataTab: () => <div data-testid="sql-grid" /> }));
vi.mock("../documents/DocumentTab", () => ({
  DocumentTab: (p: { tabId: string }) => <div data-testid="document-tab">{p.tabId}</div>,
}));

/** A MongoDB workspace with one collection tab. */
const mongo = (extra: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "Mongo",
  color: "swatch-1",
  envTag: "local",
  dialect: null,
  kind: "mongoDb",
  capabilities: documentCapabilities,
  status: "connected",
  database: null,
  schemas: ["shop"],
  currentSchema: "shop",
  tabs: [{ id: "t1", kind: "table", object: { schema: "shop", name: "orders" }, title: "orders", preview: false }],
  activeTabId: "t1",
  mru: ["t1"],
  ...extra,
});

const press = (init: KeyboardEventInit) =>
  act(() => {
    window.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  });

beforeEach(() => {
  vi.resetAllMocks();
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useFlags.setState({ mongodb: false, sqlserver: false, redis: false, clickhouse: false });
  useConnections.setState({ items: [{ id: "c1", name: "Mongo", kind: "mongoDb" } as ConnectionConfig] });
  useDocumentTabs.setState({ tabs: {}, queries: {} });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

test("a collection tab is a DocumentTab, with the MongoDB flag and the documents capability", () => {
  useFlags.setState({ mongodb: true });
  const ws = mongo();
  useWorkspaces.setState({ workspaces: [ws], activeWorkspaceId: "w1" });
  render(<WorkspaceView workspace={ws} />);
  expect(screen.getByTestId("document-tab")).toHaveTextContent("t1");
  // Never the SQL grid on a connection without SQL.
  expect(screen.queryByTestId("sql-grid")).toBeNull();
});

test("without the flag nothing of it shows, connected or restored", () => {
  const ws = mongo();
  useWorkspaces.setState({ workspaces: [ws], activeWorkspaceId: "w1" });
  const r = render(<WorkspaceView workspace={ws} />);
  expect(screen.queryByTestId("document-tab")).toBeNull();
  expect(screen.queryByTestId("sql-grid")).toBeNull();
  r.unmount();
  // A restored workspace: no capabilities yet, its driver says documents.
  const restored = mongo({ id: "restored:x", status: "disconnected", capabilities: undefined });
  useWorkspaces.setState({ workspaces: [restored], activeWorkspaceId: "restored:x" });
  render(<WorkspaceView workspace={restored} />);
  expect(screen.queryByTestId("document-tab")).toBeNull();
  expect(screen.queryByRole("search", { name: strings.documents.queryBar })).toBeNull();
  expect(screen.queryByRole("button", { name: strings.queryHistory.button })).toBeNull();
  expect(screen.getByText(strings.session.disconnected)).toBeInTheDocument();
});

test("Mod+S commits nothing on a collection tab", () => {
  useFlags.setState({ mongodb: true });
  const commit = vi.fn(async () => true);
  usePendingChanges.setState({ commit });
  const ws = mongo();
  useWorkspaces.setState({ workspaces: [ws], activeWorkspaceId: "w1" });
  render(<WorkspaceView workspace={ws} />);
  press({ code: "KeyS", key: "s", ctrlKey: true });
  expect(commit).not.toHaveBeenCalled();
  expect(ipc.changesApply).not.toHaveBeenCalled();
});

test("closing a collection tab drops its results and cancels its read", () => {
  const ws = mongo();
  useWorkspaces.setState({ workspaces: [ws], activeWorkspaceId: "w1" });
  useDocumentTabs.getState().ensure("t1", "w1", { schema: "shop", name: "orders" });
  useDocumentTabs.getState().update("t1", () => ({ requestId: 7 }));
  useDocumentTabs.getState().setQuery("t1", { ...useDocumentTabs.getState().tabs.t1.applied, filter: "{a: 1}" });
  vi.mocked(ipc.documentsCancel).mockResolvedValue();
  useWorkspaces.getState().closeTab("w1", "t1");
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", { schema: "shop", name: "orders" });
  expect(useDocumentTabs.getState().tabs.t1).toBeUndefined();
  expect(useDocumentTabs.getState().queries.t1).toBeUndefined();
});

test("a collection tab holds no changes: the reconnect does not ask", () => {
  const ws = mongo();
  useWorkspaces.setState({ workspaces: [ws], activeWorkspaceId: "w1", reconnectAsk: null, connectRequest: null });
  useDocumentTabs.getState().ensure("t1", "w1", { schema: "shop", name: "orders" });
  useDocumentTabs.getState().update("t1", () => ({ requestId: 3 }));
  useWorkspaces.getState().reconnect("w1");
  expect(useWorkspaces.getState().reconnectAsk).toBeNull();
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: "w1", live: true });
});
