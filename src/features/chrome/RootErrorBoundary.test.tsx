import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createPortal } from "react-dom";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { ERROR_TEXT_MAX_CHARS } from "../../lib/errorPanel";
import { reloadWindow } from "../../lib/reloadWindow";
import { strings } from "../../lib/strings";
import { SYSTEM_TITLE_BAR_GLOBAL } from "../../lib/windowFrame";
import { useWorkspaces } from "../../stores/workspaces";
import { TabErrorBoundary } from "../workspace/TabErrorBoundary";
import { RootErrorBoundary } from "./RootErrorBoundary";

vi.mock("../../lib/ipc");
vi.mock("../../lib/reloadWindow", () => ({ reloadWindow: vi.fn(() => new Promise<void>(() => {})) }));

const S = strings.window;
const globals = window as unknown as Record<string, unknown>;

let consoleError: ReturnType<typeof vi.spyOn>;
beforeEach(() => {
  vi.mocked(reloadWindow).mockClear();
  vi.mocked(ipc.windowClose).mockResolvedValue(undefined);
  vi.mocked(ipc.windowStartDrag).mockResolvedValue(undefined);
  consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
});
afterEach(() => {
  delete globals[SYSTEM_TITLE_BAR_GLOBAL];
  vi.restoreAllMocks();
});

function Throws({ value }: { value: unknown }): never {
  throw value;
}

const panel = () => screen.getByRole("alert");

test("root_error_shows_panel: a child that throws shows the window panel, logged, focus on Reload window", () => {
  render(
    <RootErrorBoundary>
      <Throws value={new Error('Unexpected token in JSON at position 3: {"password":"x"}')} />
    </RootErrorBoundary>,
  );
  expect(panel()).toHaveTextContent(S.failed);
  expect(panel()).toHaveTextContent(S.failedLost);
  // The raw message may quote data: not in the default view.
  expect(panel()).not.toHaveTextContent("password");
  expect(screen.getByRole("button", { name: S.failedReload })).toHaveFocus();
  expect(screen.getByRole("button", { name: S.failedCloseWindow })).toBeInTheDocument();
  expect(consoleError).toHaveBeenCalledWith(S.failedLog, expect.any(Error), expect.anything());
});

test("root_error_details_bounded_text: Show details reveals the message, cut and as text", async () => {
  const html = '<img src="x" onerror="alert(1)">';
  render(
    <RootErrorBoundary>
      <Throws value={new Error(html + "x".repeat(5000))} />
    </RootErrorBoundary>,
  );
  expect(screen.queryByTestId("root-error-details")).toBeNull();
  const toggle = screen.getByRole("button", { name: S.failedShowDetails });
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  await userEvent.click(toggle);
  const details = screen.getByTestId("root-error-details");
  expect(details.textContent?.startsWith(html)).toBe(true);
  expect(details.textContent).toHaveLength(ERROR_TEXT_MAX_CHARS + 1);
  expect(details.textContent?.endsWith("…")).toBe(true);
  expect(details).toHaveClass("select-text");
  expect(document.querySelector("img")).toBeNull();
  const hide = screen.getByRole("button", { name: S.failedHideDetails });
  expect(hide).toHaveAttribute("aria-expanded", "true");
  await userEvent.click(hide);
  expect(screen.queryByTestId("root-error-details")).toBeNull();
});

test("root_error_any_value: a thrown value with no text shows the placeholder in its details", async () => {
  render(
    <RootErrorBoundary>
      <Throws value={Object.create(null)} />
    </RootErrorBoundary>,
  );
  await userEvent.click(screen.getByRole("button", { name: S.failedShowDetails }));
  expect(screen.getByTestId("root-error-details")).toHaveTextContent(S.failedUnknown);
});

test("root_error_portal_child: a portalled child (dialog, popover) that throws is caught too", () => {
  render(
    <RootErrorBoundary>
      <p>toolbar</p>
      {createPortal(<Throws value={new Error("dialog broke")} />, document.body)}
    </RootErrorBoundary>,
  );
  expect(panel()).toHaveTextContent(S.failed);
  expect(screen.queryByText("toolbar")).toBeNull();
});

test("root_error_tab_keeps_its_own_panel: a tab that throws shows the tab's error, not the window's", () => {
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  render(
    <RootErrorBoundary>
      <p>toolbar</p>
      <TabErrorBoundary workspaceId="w1" tabId="a">
        <Throws value={new Error("tab broke")} />
      </TabErrorBoundary>
    </RootErrorBoundary>,
  );
  expect(panel()).toHaveTextContent(strings.workspace.tabFailed);
  expect(screen.getByText("toolbar")).toBeInTheDocument();
  expect(screen.queryByText(S.failed)).toBeNull();
});

test("root_error_reload: Reload window takes the reload path once, however often it is pressed", async () => {
  render(
    <RootErrorBoundary>
      <Throws value={new Error("boom")} />
    </RootErrorBoundary>,
  );
  const reload = screen.getByRole("button", { name: S.failedReload });
  await userEvent.click(reload);
  await userEvent.click(reload);
  expect(reloadWindow).toHaveBeenCalledTimes(1);
  expect(ipc.windowClose).not.toHaveBeenCalled();
});

test("root_error_close: Close window takes the system close path", async () => {
  render(
    <RootErrorBoundary>
      <Throws value={new Error("boom")} />
    </RootErrorBoundary>,
  );
  await userEvent.click(screen.getByRole("button", { name: S.failedCloseWindow }));
  expect(ipc.windowClose).toHaveBeenCalledTimes(1);
  expect(reloadWindow).not.toHaveBeenCalled();
});

test("root_error_drag: on a frameless window the panel's top bar moves the window", async () => {
  render(
    <RootErrorBoundary>
      <Throws value={new Error("boom")} />
    </RootErrorBoundary>,
  );
  await userEvent.pointer({ keys: "[MouseLeft>]", target: screen.getByTestId("root-error-bar") });
  expect(ipc.windowStartDrag).toHaveBeenCalledTimes(1);
});

test("root_error_system_title_bar: with the system title bar there is no bar of ours", () => {
  globals[SYSTEM_TITLE_BAR_GLOBAL] = true;
  render(
    <RootErrorBoundary>
      <Throws value={new Error("boom")} />
    </RootErrorBoundary>,
  );
  expect(screen.queryByTestId("root-error-bar")).toBeNull();
  expect(panel()).toHaveTextContent(S.failed);
});

test("root_error_healthy_child: content that renders is shown as it is", () => {
  render(
    <RootErrorBoundary>
      <p>fine</p>
    </RootErrorBoundary>,
  );
  expect(screen.getByText("fine")).toBeInTheDocument();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(consoleError).not.toHaveBeenCalled();
});
