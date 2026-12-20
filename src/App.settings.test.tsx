import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import App from "./App";
import { ConfirmRunDialog } from "./features/safety/ConfirmRunDialog";
import * as ipc from "./lib/ipc";
import { type MenuActionId, onMenuAction } from "./lib/macosMenu";
import { strings } from "./lib/strings";
import type { BackupToolsState } from "./lib/types";
import { useChrome } from "./stores/chrome";

vi.mock("./lib/ipc");
// Only the event listener is replaced: the test plays the backend's `menu-action` event.
vi.mock("./lib/macosMenu", async (original) => ({
  ...(await original<typeof import("./lib/macosMenu")>()),
  onMenuAction: vi.fn(),
}));

/** The listeners the app registered for the macOS menu's actions, and how many it removed. */
let menuListeners: ((id: MenuActionId) => void)[] = [];
let menuUnlistens = 0;

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(ipc.connectionsList).mockResolvedValue([]);
  vi.mocked(ipc.appVersion).mockResolvedValue("1.2.3");
  menuListeners = [];
  menuUnlistens = 0;
  vi.mocked(onMenuAction).mockImplementation(async (handler) => {
    menuListeners.push(handler);
    return () => {
      menuUnlistens += 1;
    };
  });
});
afterEach(() => {
  vi.restoreAllMocks();
});

const platform = (p: string) => vi.spyOn(navigator, "platform", "get").mockReturnValue(p);
const settingsDialog = () => screen.queryByRole("dialog", { name: strings.settings.title });

test("the gear button opens the settings dialog", async () => {
  render(<App />);
  await userEvent.click(screen.getByRole("button", { name: strings.settings.open }));
  expect(screen.getByRole("dialog", { name: strings.settings.title })).toBeInTheDocument();
});

test("Ctrl+, opens the settings dialog and Escape closes it", async () => {
  render(<App />);
  await userEvent.keyboard("{Control>}[Comma]{/Control}");
  expect(screen.getByRole("dialog", { name: strings.settings.title })).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("Mod+, is Ctrl+, on Linux: Meta+, does not open the settings", async () => {
  platform("Linux x86_64");
  render(<App />);
  await userEvent.keyboard("{Meta>}[Comma]{/Meta}");
  expect(settingsDialog()).toBeNull();
  await userEvent.keyboard("{Control>}[Comma]{/Control}");
  expect(settingsDialog()).toBeInTheDocument();
});

test("Mod+, is Cmd+, on macOS: Ctrl+, does not open the settings", async () => {
  platform("MacIntel");
  render(<App />);
  await userEvent.keyboard("{Control>}[Comma]{/Control}");
  expect(settingsDialog()).toBeNull();
  await userEvent.keyboard("{Meta>}[Comma]{/Meta}");
  expect(settingsDialog()).toBeInTheDocument();
});

test("Mod+, does nothing while another modal (the run confirmation) is open", async () => {
  platform("Linux x86_64");
  render(
    <>
      <App />
      <ConfirmRunDialog
        connectionName="prod"
        envTag="prod"
        statements={["delete from t"]}
        flagged={[0]}
        onRun={() => {}}
        onCancel={() => {}}
      />
    </>,
  );
  // Both the character and the physical key of Ctrl+,.
  window.dispatchEvent(new KeyboardEvent("keydown", { key: ",", code: "Comma", ctrlKey: true, cancelable: true }));
  await userEvent.keyboard("{Control>}[Comma]{/Control}");
  expect(settingsDialog()).toBeNull();
});

test("menu_action_settings_opens_settings: the macOS menu's Settings… opens the settings dialog", async () => {
  const view = render(<App />);
  await act(async () => {});
  expect(menuListeners).toHaveLength(1);
  expect(settingsDialog()).toBeNull();
  act(() => menuListeners[0]("settings.open"));
  expect(settingsDialog()).toBeInTheDocument();
  // Asked again while it is open: still one dialog.
  act(() => menuListeners[0]("settings.open"));
  expect(screen.getAllByRole("dialog")).toHaveLength(1);
  await userEvent.keyboard("{Escape}");
  expect(settingsDialog()).toBeNull();
  // The listener goes with the app.
  view.unmount();
  expect(menuUnlistens).toBe(1);
});

test("a menu action does nothing while another modal (the run confirmation) is open, like its shortcut", async () => {
  render(
    <>
      <App />
      <ConfirmRunDialog
        connectionName="prod"
        envTag="prod"
        statements={["delete from t"]}
        flagged={[0]}
        onRun={() => {}}
        onCancel={() => {}}
      />
    </>,
  );
  await act(async () => {});
  act(() => menuListeners[0]("settings.open"));
  expect(settingsDialog()).toBeNull();
});

test("a request for Backup Tools opens the settings on that section; the gear opens General", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue({ folders: [], tools: [] } as unknown as BackupToolsState);
  render(<App />);
  act(() => useChrome.getState().requestSettings("backupTools"));
  expect(await screen.findByRole("tab", { name: strings.settings.sections.backupTools })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await userEvent.keyboard("{Escape}");
  await userEvent.click(screen.getByRole("button", { name: strings.settings.open }));
  expect(screen.getByRole("tab", { name: strings.settings.sections.general })).toHaveAttribute("aria-selected", "true");
});
