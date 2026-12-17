import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { UpdateStatus } from "../../lib/types";
import { DEFAULT_SETTINGS, __resetSettingsQueueForTests, useSettings } from "../../stores/settings";
import { __resetUpdatesForTests } from "../../stores/updates";
import { UpdateQuestion } from "./UpdateQuestion";

vi.mock("../../lib/ipc");

const U = strings.updates;

const status = (over: Partial<UpdateStatus> = {}): UpdateStatus => ({
  policy: "ask",
  lastCheck: null,
  askNow: true,
  currentVersion: "0.2.0",
  ...over,
});

beforeEach(() => {
  cleanup();
  vi.resetAllMocks();
  __resetUpdatesForTests();
  __resetSettingsQueueForTests();
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS, loaded: true, error: null });
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
});

test("question_shown_once_when_ask_now: says what is sent, once per session", async () => {
  vi.mocked(ipc.updateStatus).mockResolvedValue(status());
  render(<UpdateQuestion />);
  const dialog = await screen.findByRole("dialog", { name: U.questionTitle });
  expect(dialog).toHaveTextContent(/public file on GitHub/);
  expect(dialog).toHaveTextContent(/nothing about you or your databases/);
  expect(within(dialog).getByRole("button", { name: U.checkAutomatically })).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  // Mounted again in the same session (another render of the page): not asked again.
  cleanup();
  render(<UpdateQuestion />);
  await vi.waitFor(() => expect(ipc.updateStatus).toHaveBeenCalledTimes(2));
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("no question under auto or off, nor before the second launch", async () => {
  for (const s of [status({ askNow: false }), status({ askNow: false, policy: "auto" })]) {
    cleanup();
    __resetUpdatesForTests();
    vi.mocked(ipc.updateStatus).mockResolvedValue(s);
    render(<UpdateQuestion />);
    await vi.waitFor(() => expect(ipc.updateStatus).toHaveBeenCalled());
    expect(screen.queryByRole("dialog")).toBeNull();
  }
});

test("question_buttons_set_policy: Check Automatically saves auto, Don't Check saves off", async () => {
  vi.mocked(ipc.updateStatus).mockResolvedValue(status());
  render(<UpdateQuestion />);
  await userEvent.click(await screen.findByRole("button", { name: U.checkAutomatically }));
  expect(screen.queryByRole("dialog")).toBeNull();
  await vi.waitFor(() => expect(useSettings.getState().confirmed.updateCheck).toBe("auto"));

  cleanup();
  __resetUpdatesForTests();
  render(<UpdateQuestion />);
  await userEvent.click(await screen.findByRole("button", { name: U.dontCheck }));
  expect(screen.queryByRole("dialog")).toBeNull();
  await vi.waitFor(() => expect(useSettings.getState().confirmed.updateCheck).toBe("off"));
});

test("escape_keeps_ask_without_nagging: Escape closes without answering", async () => {
  vi.mocked(ipc.updateStatus).mockResolvedValue(status());
  render(
    <>
      <button type="button">behind</button>
      <UpdateQuestion />
    </>,
  );
  await screen.findByRole("dialog", { name: U.questionTitle });
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  // The policy stays "ask": the next launch asks again (the backend decides `askNow`).
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  expect(useSettings.getState().settings.updateCheck).toBe("ask");
});
