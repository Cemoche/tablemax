import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { TAB_ERROR_MAX_CHARS, TabErrorBoundary } from "./TabErrorBoundary";

const S = strings.workspace;

const workspace: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: ["public"],
  currentSchema: "public",
  tabs: [
    { id: "a", kind: "query", title: "Query 1", sql: "select 1", sqlSessionId: null },
    { id: "b", kind: "query", title: "Query 2", sql: "", sqlSessionId: null },
  ],
  activeTabId: "a",
  mru: ["a", "b"],
};

let consoleError: ReturnType<typeof vi.spyOn>;
beforeEach(() => {
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: "w1" });
  consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
});
afterEach(() => {
  vi.restoreAllMocks();
});

function Throws({ value }: { value: unknown }): never {
  throw value;
}

const panel = () => screen.getByRole("alert");

test("tab_error_contained: a tab whose content throws shows a panel with the message, logged, the rest kept", () => {
  render(
    <>
      <p>outside the tab</p>
      <TabErrorBoundary workspaceId="w1" tabId="a">
        <Throws value={new Error("SQL component on a connection without SQL")} />
      </TabErrorBoundary>
    </>,
  );
  expect(panel()).toHaveTextContent(S.tabFailed);
  expect(panel()).toHaveTextContent("SQL component on a connection without SQL");
  expect(screen.getByText("outside the tab")).toBeInTheDocument();
  // Not swallowed: the error is logged.
  expect(consoleError).toHaveBeenCalledWith(S.tabFailedLog, expect.any(Error), expect.anything());
  // No store is reset: the workspace and its tabs are as they were.
  expect(useWorkspaces.getState().workspaces).toEqual([workspace]);
});

test("tab_error_message_is_bounded_text: a long or HTML-looking message is cut and shown as text", () => {
  const html = '<img src="x" onerror="alert(1)">';
  render(
    <TabErrorBoundary workspaceId="w1" tabId="a">
      <Throws value={new Error(html + "x".repeat(5000))} />
    </TabErrorBoundary>,
  );
  const message = screen.getByTestId("tab-error-message");
  expect(message.textContent?.startsWith(html)).toBe(true);
  expect(message.textContent).toHaveLength(TAB_ERROR_MAX_CHARS + 1);
  expect(message.textContent?.endsWith("…")).toBe(true);
  expect(document.querySelector("img")).toBeNull();
});

test("tab_error_any_value: a thrown value that is not an Error shows its text; nothing at all, a placeholder", () => {
  const { unmount } = render(
    <TabErrorBoundary workspaceId="w1" tabId="a">
      <Throws value="plain string" />
    </TabErrorBoundary>,
  );
  expect(screen.getByTestId("tab-error-message")).toHaveTextContent("plain string");
  unmount();
  render(
    <TabErrorBoundary workspaceId="w1" tabId="a">
      <Throws value={undefined} />
    </TabErrorBoundary>,
  );
  expect(screen.getByTestId("tab-error-message")).toHaveTextContent(S.tabFailedUnknown);
});

test("tab_error_close_tab: Close tab closes that tab through the store, the others stay", async () => {
  render(
    <TabErrorBoundary workspaceId="w1" tabId="a">
      <Throws value={new Error("boom")} />
    </TabErrorBoundary>,
  );
  await userEvent.click(screen.getByRole("button", { name: S.tabFailedClose }));
  expect(useWorkspaces.getState().workspaces[0].tabs.map((t) => t.id)).toEqual(["b"]);
});

test("tab_error_healthy_child: content that renders is shown as it is", () => {
  render(
    <TabErrorBoundary workspaceId="w1" tabId="a">
      <p>fine</p>
    </TabErrorBoundary>,
  );
  expect(screen.getByText("fine")).toBeInTheDocument();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(consoleError).not.toHaveBeenCalled();
});
