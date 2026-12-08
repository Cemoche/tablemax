import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import * as session from "../../stores/session";
import { QuitConfirm } from "./QuitConfirm";

vi.mock("../../lib/ipc");
vi.mock("../../stores/session", async (importOriginal) => {
  const real = await importOriginal<typeof import("../../stores/session")>();
  // Answering closes the question, like the real one (which also resumes the close).
  return {
    ...real,
    answerQuit: vi.fn(() => real.useQuitRequest.setState({ request: null })),
  };
});

beforeEach(() => {
  vi.mocked(session.answerQuit).mockClear();
  session.useQuitRequest.setState({ request: null });
});

test("nothing shows without a quit question", () => {
  render(<QuitConfirm />);
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("asks about the pending changes; Cancel (focused) keeps the window, the other button quits", async () => {
  const answer = vi.mocked(session.answerQuit);
  session.useQuitRequest.setState({ request: { count: 3, tabs: 2, unsure: false } });
  render(<QuitConfirm />);
  const dialog = screen.getByRole("dialog", { name: strings.session.quitTitle });
  expect(dialog).toHaveTextContent(strings.session.quitMessage(3, 2));
  expect(strings.session.quitMessage(3, 2)).toBe(
    "3 pending changes in 2 tabs are not committed. Quitting discards them.",
  );
  expect(screen.getByRole("button", { name: strings.session.quitCancel })).toHaveFocus();
  await userEvent.click(screen.getByRole("button", { name: strings.session.quitCancel }));
  expect(answer).toHaveBeenLastCalledWith(false);
  expect(screen.queryByRole("dialog")).toBeNull();
  session.useQuitRequest.setState({ request: { count: 1, tabs: 1, unsure: false } });
  expect(await screen.findByText(strings.session.quitMessage(1, 1))).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: strings.session.quitOk }));
  expect(answer).toHaveBeenLastCalledWith(true);
});

test("Escape cancels", async () => {
  const answer = vi.mocked(session.answerQuit);
  session.useQuitRequest.setState({ request: { count: 1, tabs: 1, unsure: false } });
  render(<QuitConfirm />);
  await userEvent.keyboard("{Escape}");
  expect(answer).toHaveBeenCalledWith(false);
});

test("while a commit runs (or lost its connection) it does not claim quitting discards the changes", async () => {
  const answer = vi.mocked(session.answerQuit);
  session.useQuitRequest.setState({ request: { count: 2, tabs: 1, unsure: true } });
  render(<QuitConfirm />);
  const dialog = screen.getByRole("dialog", { name: strings.session.quitTitle });
  expect(dialog).toHaveTextContent(strings.session.quitMessageUnsure(2, 1));
  expect(dialog).not.toHaveTextContent(/discards/);
  await userEvent.click(screen.getByRole("button", { name: strings.session.quitOkUnsure }));
  expect(answer).toHaveBeenCalledWith(true);
});
