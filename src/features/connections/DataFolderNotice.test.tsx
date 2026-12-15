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
  await userEvent.click(screen.getByRole("button", { name: strings.dataFolder.dismiss }));
  expect(screen.queryByRole("status")).toBeNull();
  expect(ipc.dataFolderNotice).toHaveBeenCalledTimes(1);
});

test("each problem has its own text", async () => {
  for (const problem of ["diskFull", "locked", "unreadable"] as const) {
    cleanup();
    vi.mocked(ipc.dataFolderNotice).mockResolvedValue({ problem, folder: FOLDER });
    render(<DataFolderNotice />);
    expect(await screen.findByRole("status")).toHaveTextContent(strings.dataFolder[problem](FOLDER));
  }
  expect(strings.dataFolder.diskFull(FOLDER)).toMatch(/full/);
  expect(strings.dataFolder.unreadable(FOLDER)).toMatch(/left untouched/);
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
