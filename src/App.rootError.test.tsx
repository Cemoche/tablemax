import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import App from "./App";
import { RootErrorBoundary } from "./features/chrome/RootErrorBoundary";
import * as ipc from "./lib/ipc";
import { reloadWindow } from "./lib/reloadWindow";
import { strings } from "./lib/strings";
import { expectRootFailure } from "./test/tabFailures";
import { useChrome } from "./stores/chrome";
import { useConnections } from "./stores/connections";
import { useFlags } from "./stores/flags";
import { useWorkspaces } from "./stores/workspaces";

// #581: a render error outside a tab — the connection list (sidebar), a dialog (portalled to
// the body), the command palette — shows the window's panel, as the app is mounted in main.tsx.

vi.mock("./lib/ipc");
vi.mock("./lib/reloadWindow", () => ({ reloadWindow: vi.fn(() => new Promise<void>(() => {})) }));

/** Where the next render throws. */
const crash = vi.hoisted(() => ({ in: null as null | "list" | "dialog" | "palette" }));

vi.mock("./features/connections/ConnectionList", () => ({
  ConnectionList: () => {
    if (crash.in === "list") throw new Error("connection list broke");
    return <p>connection list</p>;
  },
}));
vi.mock("./features/settings/SettingsDialog", async () => {
  const { createPortal } = await import("react-dom");
  function Boom(): never {
    throw new Error("dialog broke");
  }
  return { SettingsDialog: () => createPortal(<div role="dialog">{crash.in === "dialog" && <Boom />}</div>, document.body) };
});
vi.mock("./features/palette/CommandPalette", async () => {
  const { useChrome } = await import("./stores/chrome");
  return {
    CommandPalette: () => {
      const request = useChrome((s) => s.paletteRequest);
      if (request && crash.in === "palette") throw new Error("palette broke");
      return null;
    },
  };
});

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(reloadWindow).mockReturnValue(new Promise<void>(() => {}));
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  vi.spyOn(console, "error").mockImplementation(() => {});
  crash.in = null;
  useFlags.setState({ mongodb: false, sqlserver: false, redis: false, clickhouse: false });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, connectRequest: null });
  useConnections.setState({ items: [] });
  vi.mocked(ipc.connectionsList).mockResolvedValue([]);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  vi.mocked(ipc.sessionSave).mockResolvedValue(undefined);
  vi.mocked(ipc.appVersion).mockResolvedValue("1.2.3");
  vi.mocked(ipc.windowClose).mockResolvedValue(undefined);
  vi.mocked(ipc.windowStartDrag).mockResolvedValue(undefined);
  expectRootFailure();
});

const mount = () =>
  render(
    <RootErrorBoundary>
      <App />
    </RootErrorBoundary>,
  );

/** The panel is up, its window controls work, Reload window takes the reload path once. */
async function expectWindowPanel() {
  const panel = await screen.findByRole("alert");
  expect(panel).toHaveTextContent(strings.window.failed);
  await userEvent.pointer({ keys: "[MouseLeft>]", target: screen.getByTestId("root-error-bar") });
  expect(ipc.windowStartDrag).toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: strings.window.failedCloseWindow }));
  expect(ipc.windowClose).toHaveBeenCalledTimes(1);
  await userEvent.click(screen.getByRole("button", { name: strings.window.failedReload }));
  expect(reloadWindow).toHaveBeenCalledTimes(1);
}

test("root_error_in_sidebar: the connection list throws", async () => {
  crash.in = "list";
  mount();
  await expectWindowPanel();
});

test("root_error_in_dialog: a portalled dialog throws", async () => {
  crash.in = "dialog";
  mount();
  expect(await screen.findByText("connection list")).toBeInTheDocument();
  act(() => useChrome.getState().requestSettings());
  await expectWindowPanel();
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("root_error_in_palette: the command palette throws", async () => {
  crash.in = "palette";
  mount();
  expect(await screen.findByText("connection list")).toBeInTheDocument();
  act(() => useChrome.getState().requestPalette("all"));
  await expectWindowPanel();
});
