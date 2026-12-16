import { StrictMode } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { DataFolderNotice } from "./DataFolderNotice";

vi.mock("../../lib/ipc");

beforeEach(() => {
  cleanup();
  vi.resetAllMocks();
});

const FOLDER = "/home/demo/.local/share/app";

test("a read-only data folder is named, says nothing will be saved, then goes on Dismiss", async () => {
  vi.mocked(ipc.dataFolderNotice).mockResolvedValue({ problem: "readOnly", folder: FOLDER });
  render(<DataFolderNotice />);
  const status = await screen.findByRole("status");
  expect(status).toHaveTextContent(strings.dataFolder.readOnly(FOLDER));
  expect(status).toHaveTextContent(FOLDER);
  expect(status).toHaveTextContent(/nothing you change will be saved/);
  expect(status).toHaveTextContent(/app\.db/);
  expect(status).toHaveTextContent(/file or its folder is not writable/);
  expect(status.textContent).not.toMatch(/another user/);
  await userEvent.click(screen.getByRole("button", { name: strings.dataFolder.dismiss }));
  expect(screen.queryByRole("status")).toBeNull();
  expect(ipc.dataFolderNotice).toHaveBeenCalledTimes(1);
});

test("each problem has its own text", async () => {
  for (const problem of ["diskFull", "locked", "unreadable", "damaged"] as const) {
    cleanup();
    vi.mocked(ipc.dataFolderNotice).mockResolvedValue({ problem, folder: FOLDER });
    render(<DataFolderNotice />);
    expect(await screen.findByRole("status")).toHaveTextContent(strings.dataFolder[problem](FOLDER));
  }
  expect(strings.dataFolder.diskFull(FOLDER)).toMatch(/full/);
  expect(strings.dataFolder.unreadable(FOLDER)).not.toMatch(/untouched/);
  expect(strings.dataFolder.unreadable(FOLDER)).toMatch(/did not change your saved connections/);
  expect(strings.dataFolder.damaged(FOLDER)).toMatch(/is damaged/);
  expect(strings.dataFolder.damaged(FOLDER)).toMatch(/keeps no backup/);
  expect(strings.dataFolder.damaged(FOLDER)).toMatch(/restart TableMax/);
  expect(strings.dataFolder.damaged(FOLDER)).toContain(FOLDER);
  expect(strings.dataFolder.locked(FOLDER)).toMatch(/in use by another program/);
  expect(strings.dataFolder.locked(FOLDER)).toMatch(/restart TableMax/);
});

test("nothing when the folder is writable or the call fails", async () => {
  vi.mocked(ipc.dataFolderNotice).mockResolvedValue(null);
  const { container, unmount } = render(<DataFolderNotice />);
  await Promise.resolve();
  expect(container).toBeEmptyDOMElement();
  unmount();
  vi.mocked(ipc.dataFolderNotice).mockRejectedValue({ kind: "Io", message: "x" });
  const second = render(<DataFolderNotice />);
  await Promise.resolve();
  expect(second.container).toBeEmptyDOMElement();
});

test("the banner survives a StrictMode double effect (the first answer is not the only one)", async () => {
  // The backend answers every time: the effect that StrictMode runs, cleans up and runs
  // again gets the notice the second time too.
  vi.mocked(ipc.dataFolderNotice).mockResolvedValue({ problem: "readOnly", folder: FOLDER });
  render(
    <StrictMode>
      <DataFolderNotice />
    </StrictMode>,
  );
  expect(await screen.findByRole("status")).toHaveTextContent(FOLDER);
  expect(ipc.dataFolderNotice).toHaveBeenCalledTimes(2);
});

test("a window that loads again shows the banner again", async () => {
  vi.mocked(ipc.dataFolderNotice).mockResolvedValue({ problem: "locked", folder: FOLDER });
  const first = render(<DataFolderNotice />);
  await userEvent.click(await screen.findByRole("button", { name: strings.dataFolder.dismiss }));
  expect(screen.queryByRole("status")).toBeNull();
  first.unmount();
  render(<DataFolderNotice />);
  expect(await screen.findByRole("status")).toHaveTextContent(FOLDER);
});
