import { act, cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { UpdateEvent, UpdateInfo } from "../../lib/types";
import { onUpdateAvailable } from "../../lib/updateEvents";
import { flushSession, windowCloseTotals } from "../../stores/session";
import { __resetUpdatesForTests, useUpdates } from "../../stores/updates";
import { useWorkspaces } from "../../stores/workspaces";
import { UpdateDialog } from "./UpdateDialog";

vi.mock("../../lib/ipc");
vi.mock("../../lib/updateEvents");
vi.mock("../../stores/session", async (orig) => ({
  ...(await orig<typeof import("../../stores/session")>()),
  flushSession: vi.fn(),
  windowCloseTotals: vi.fn(),
}));

const U = strings.updates;

const info = (over: Partial<UpdateInfo> = {}): UpdateInfo => ({
  version: "0.3.0",
  currentVersion: "0.2.0",
  date: null,
  notes: "Faster grids.\nFixes.",
  install: { kind: "inPlace" },
  ...over,
});

const NOTHING = { count: 0, tabs: 0, unsure: false, tables: [], queries: 0, transfers: 0 };

beforeEach(() => {
  cleanup();
  vi.resetAllMocks();
  __resetUpdatesForTests();
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  vi.mocked(onUpdateAvailable).mockResolvedValue(() => {});
  vi.mocked(flushSession).mockResolvedValue(true);
  vi.mocked(windowCloseTotals).mockReturnValue(NOTHING);
  vi.mocked(ipc.updateSkip).mockResolvedValue(undefined);
  vi.mocked(ipc.updateCancel).mockResolvedValue(undefined);
});

/** The dialog showing `i`, opened from a button that had the focus. */
const showing = async (i: UpdateInfo = info()) => {
  render(
    <>
      <button type="button">opener</button>
      <UpdateDialog />
    </>,
  );
  screen.getByRole("button", { name: "opener" }).focus();
  act(() => useUpdates.getState().announce(i));
  return screen.findByRole("dialog", { name: U.availableTitle });
};

test("available_dialog_shows_versions_and_plain_text_notes: markup in the notes is shown as text", async () => {
  const notes = '<img src=x onerror="alert(1)"><b>bold</b> **not markdown** [link](https://example.test)';
  const dialog = await showing(info({ notes }));
  expect(dialog).toHaveTextContent(U.available("0.3.0", "0.2.0"));
  const region = within(dialog).getByRole("region", { name: U.notes });
  expect(region.textContent).toBe(notes);
  expect(dialog.querySelector("img, b, a, script")).toBeNull();
  // Long notes scroll inside the dialog, and the region takes the focus to be scrolled.
  expect(region.tabIndex).toBe(0);
  expect(region.className).toMatch(/overflow-y-auto/);
});

test("skip_and_remind_later: Skip saves the version and closes; Remind Me Later and Escape close only", async () => {
  let dialog = await showing();
  await userEvent.click(within(dialog).getByRole("button", { name: U.skip }));
  expect(ipc.updateSkip).toHaveBeenCalledWith("0.3.0");
  expect(screen.queryByRole("dialog")).toBeNull();
  // The focus goes back to where it was.
  expect(screen.getByRole("button", { name: "opener" })).toHaveFocus();

  cleanup();
  dialog = await showing();
  await userEvent.click(within(dialog).getByRole("button", { name: U.remindLater }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.updateSkip).toHaveBeenCalledTimes(1);

  cleanup();
  await showing();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.updateSkip).toHaveBeenCalledTimes(1);
});

test("install_progress_then_restart: Install Update downloads with progress and Cancel, then Restart to Update installs", async () => {
  let send!: (e: UpdateEvent) => void;
  let finish!: () => void;
  vi.mocked(ipc.updateDownload).mockImplementation((onEvent) => {
    send = onEvent;
    return new Promise<void>((r) => (finish = r));
  });
  vi.mocked(ipc.updateInstall).mockReturnValue(new Promise(() => {}));
  const dialog = await showing();
  await userEvent.click(within(dialog).getByRole("button", { name: U.install }));
  expect(ipc.updateDownload).toHaveBeenCalledTimes(1);
  act(() => send({ event: "progress", data: { downloaded: 100, total: 400 } }));
  const bar = within(dialog).getByRole("progressbar", { name: U.progressLabel });
  expect(bar).toHaveAttribute("aria-valuenow", "25");
  expect(bar).toHaveAttribute("aria-valuemax", "100");
  expect(within(dialog).getByRole("button", { name: U.cancel })).toBeInTheDocument();
  expect(within(dialog).queryByRole("button", { name: U.install })).toBeNull();
  expect(await within(dialog).findByText(U.downloadMilestone(25))).toBeInTheDocument();
  act(() => {
    send({ event: "ready" });
    finish();
  });
  const restart = await within(dialog).findByRole("button", { name: U.restart });
  expect(restart).toHaveFocus();
  await userEvent.click(restart);
  expect(flushSession).toHaveBeenCalledTimes(1);
  expect(ipc.updateInstall).toHaveBeenCalledTimes(1);
  expect(await within(dialog).findByText(U.installing)).toBeInTheDocument();
});

test("Cancel stops the download and the dialog offers Install again", async () => {
  let send!: (e: UpdateEvent) => void;
  vi.mocked(ipc.updateDownload).mockImplementation(async (onEvent) => {
    send = onEvent;
    await new Promise<void>(() => {});
  });
  vi.mocked(ipc.updateCancel).mockImplementation(async () => send({ event: "cancelled" }));
  const dialog = await showing();
  await userEvent.click(within(dialog).getByRole("button", { name: U.install }));
  act(() => send({ event: "progress", data: { downloaded: 1, total: null } }));
  await userEvent.click(within(dialog).getByRole("button", { name: U.cancel }));
  expect(ipc.updateCancel).toHaveBeenCalledTimes(1);
  expect(await within(dialog).findByRole("button", { name: U.install })).toBeInTheDocument();
});

test("a failed download is said, and Try Again downloads again", async () => {
  vi.mocked(ipc.updateDownload).mockImplementation(async (onEvent) =>
    onEvent({ event: "failed", data: { error: { kind: "connection", message: "network down" } } }),
  );
  const dialog = await showing();
  await userEvent.click(within(dialog).getByRole("button", { name: U.install }));
  expect(await within(dialog).findByRole("alert")).toHaveTextContent(U.downloadFailed("network down"));
  await userEvent.click(within(dialog).getByRole("button", { name: U.tryAgain }));
  expect(ipc.updateDownload).toHaveBeenCalledTimes(2);
});

test("pending_changes_warned_before_restart: nothing is installed until the user agrees", async () => {
  vi.mocked(windowCloseTotals).mockReturnValue({ ...NOTHING, count: 4, tabs: 2, queries: 1 });
  vi.mocked(ipc.updateInstall).mockReturnValue(new Promise(() => {}));
  const dialog = await showing();
  act(() => useUpdates.setState({ dialog: { kind: "available", info: info(), download: { kind: "ready" } } }));
  await userEvent.click(within(dialog).getByRole("button", { name: U.restart }));
  const warn = await screen.findByRole("dialog", { name: U.warnTitle });
  expect(warn).toHaveTextContent(U.warnTabs(2));
  expect(warn).toHaveTextContent(U.warnQueries(1));
  expect(flushSession).not.toHaveBeenCalled();
  expect(ipc.updateInstall).not.toHaveBeenCalled();
  // Cancel: nothing happens, the update stays ready.
  await userEvent.click(within(warn).getByRole("button", { name: U.warnCancel }));
  expect(screen.queryByRole("dialog", { name: U.warnTitle })).toBeNull();
  expect(ipc.updateInstall).not.toHaveBeenCalled();
  // Agreed: flushed, then installed.
  await userEvent.click(within(dialog).getByRole("button", { name: U.restart }));
  await userEvent.click(within(await screen.findByRole("dialog", { name: U.warnTitle })).getByRole("button", {
    name: U.warnConfirm,
  }));
  expect(flushSession).toHaveBeenCalledTimes(1);
  expect(ipc.updateInstall).toHaveBeenCalledTimes(1);
});

test("deb_offers_download_link_not_install: the link is shown as selectable text and copied", async () => {
  const url = "https://github.com/Cemoche/tablemax/releases/tag/v0.3.0";
  const writeText = vi.fn().mockResolvedValue(undefined);
  const dialog = await showing(info({ install: { kind: "downloadPage", url } }));
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  expect(within(dialog).queryByRole("button", { name: U.install })).toBeNull();
  expect(within(dialog).getByText(url)).toBeInTheDocument();
  // Text, not a link: nothing opens from the page.
  expect(dialog.querySelector("a")).toBeNull();
  await userEvent.click(within(dialog).getByRole("button", { name: U.copyLink }));
  expect(writeText).toHaveBeenCalledWith(url);
  expect(await within(dialog).findByText(U.linkCopied)).toBeInTheDocument();
  expect(ipc.updateDownload).not.toHaveBeenCalled();
});

test("unsupported_shows_reason: no install button, the reason as text", async () => {
  const dialog = await showing(info({ install: { kind: "unsupported", reason: "development build" } }));
  expect(dialog).toHaveTextContent(U.unsupported);
  expect(dialog).toHaveTextContent("development build");
  expect(within(dialog).queryByRole("button", { name: U.install })).toBeNull();
  expect(within(dialog).queryByRole("button", { name: U.copyLink })).toBeNull();
  expect(within(dialog).getByRole("button", { name: U.skip })).toBeInTheDocument();
});

test("update_available_event_opens_dialog", async () => {
  let handler!: (i: UpdateInfo) => void;
  vi.mocked(onUpdateAvailable).mockImplementation(async (h) => {
    handler = h;
    return () => {};
  });
  render(<UpdateDialog />);
  await vi.waitFor(() => expect(onUpdateAvailable).toHaveBeenCalled());
  act(() => handler(info({ version: "0.4.0" })));
  const dialog = await screen.findByRole("dialog", { name: U.availableTitle });
  expect(dialog).toHaveTextContent(U.available("0.4.0", "0.2.0"));
});

test("up to date and failed checks show in the dialog", async () => {
  render(<UpdateDialog />);
  act(() => useUpdates.setState({ dialog: { kind: "upToDate", version: "0.2.0" } }));
  const dialog = await screen.findByRole("dialog", { name: U.dialogTitle });
  expect(dialog).toHaveTextContent(U.upToDate("0.2.0"));
  await userEvent.click(within(dialog).getByRole("button", { name: U.ok }));
  expect(screen.queryByRole("dialog")).toBeNull();

  act(() => useUpdates.setState({ dialog: { kind: "checkFailed", message: "offline" } }));
  expect(await screen.findByRole("alert")).toHaveTextContent(U.checkFailed("offline"));
});
