import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { type WindowCloseRequest, useWindowClose } from "../../stores/windowClose";
import { zLayer } from "../../test/zLayer";
import { useWorkspaces } from "../../stores/workspaces";
import { CloseConfirm } from "./CloseConfirm";
import * as focus from "./focusActiveTab";

vi.mock("../../lib/ipc");
vi.mock("./focusActiveTab", async (importOriginal) => {
  const real = await importOriginal<typeof import("./focusActiveTab")>();
  return { ...real, guardFocusRestore: vi.fn(real.guardFocusRestore) };
});

const w = strings.session.windowClose;
const req = (over: Partial<WindowCloseRequest> = {}): WindowCloseRequest => ({
  quitting: false,
  count: 3,
  tabs: 2,
  unsure: false,
  tables: ["public.orders", "public.items"],
  queries: 0,
  transfers: 0,
  saveFailed: false,
  ...over,
});

/** Opens the question like the close flow does and returns what it resolved with. */
const ask = (r: WindowCloseRequest) => {
  const answered = vi.fn();
  void useWindowClose.getState().ask(r).then(answered);
  return answered;
};

beforeEach(() => {
  vi.mocked(focus.guardFocusRestore).mockClear();
  useWindowClose.setState({ request: null });
  useWorkspaces.setState({ closeRequest: null });
});

test("nothing shows without a question", () => {
  render(<CloseConfirm />);
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("close_wording_otherwise: names what is lost, Cancel has the focus, the other button discards", async () => {
  const answered = ask(req());
  render(<CloseConfirm />);
  const dialog = await screen.findByRole("dialog", { name: w.closeTitle });
  expect(w.closeTitle).toBe("Close this window?");
  expect(dialog).toHaveTextContent(
    "3 pending changes in 2 tabs (public.orders, public.items) are not committed and will be discarded.",
  );
  // The message is the dialog's description.
  const described = dialog.getAttribute("aria-describedby");
  expect(described && document.getElementById(described)).toHaveTextContent(/3 pending changes/);
  expect(screen.getByRole("button", { name: w.cancel })).toHaveFocus();
  await userEvent.click(screen.getByRole("button", { name: "Discard and Close" }));
  await vi.waitFor(() => expect(answered).toHaveBeenCalledWith(true));
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("quit_wording_when_quitting", async () => {
  ask(req({ quitting: true }));
  render(<CloseConfirm />);
  expect(await screen.findByRole("dialog", { name: "Quit TableMax?" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Discard and Quit" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: w.cancel })).toBeInTheDocument();
});

test("system_request_says_the_log_out_was_stopped: one more sentence, only for the system's quit", async () => {
  // A log out, restart or shut down of macOS that a question interrupted does not resume
  // after the answer (#585): the question says so, after what would be lost.
  ask(req({ quitting: true, systemRequest: true }));
  const { unmount } = render(<CloseConfirm />);
  const dialog = await screen.findByRole("dialog", { name: "Quit TableMax?" });
  expect(w.systemStopped).toMatch(/log out, restart or shut down/);
  expect(dialog).toHaveTextContent(
    `3 pending changes in 2 tabs (public.orders, public.items) are not committed and will be discarded. ${w.systemStopped}`,
  );
  const described = dialog.getAttribute("aria-describedby");
  expect(described && document.getElementById(described)).toHaveTextContent(w.systemStopped);
  expect(screen.getByRole("button", { name: "Discard and Quit" })).toBeInTheDocument();
  act(() => useWindowClose.getState().cancel());
  unmount();

  // The user's own Quit, or a window close: not a word of it.
  for (const r of [req({ quitting: true }), req({ quitting: true, systemRequest: false }), req({ systemRequest: true })]) {
    ask(r);
    const { unmount: done } = render(<CloseConfirm />);
    const shown = await screen.findByRole("dialog");
    expect(shown).not.toHaveTextContent(w.systemStopped);
    act(() => useWindowClose.getState().cancel());
    done();
  }
});

test("escape_cancels: once, and the question closes", async () => {
  const answered = ask(req());
  render(<CloseConfirm />);
  await screen.findByRole("dialog");
  await userEvent.keyboard("{Escape}");
  await vi.waitFor(() => expect(answered).toHaveBeenCalledTimes(1));
  expect(answered).toHaveBeenCalledWith(false);
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("Cancel answers false", async () => {
  const answered = ask(req());
  render(<CloseConfirm />);
  await userEvent.click(await screen.findByRole("button", { name: w.cancel }));
  await vi.waitFor(() => expect(answered).toHaveBeenCalledWith(false));
});

test("a held Enter never presses a button, even Discard", async () => {
  const answered = ask(req());
  render(<CloseConfirm />);
  const discard = await screen.findByRole("button", { name: "Discard and Close" });
  discard.focus();
  // The repeat of a held Enter is cancelled before the button can turn it into a click.
  expect(fireEvent.keyDown(discard, { key: "Enter", repeat: true })).toBe(false);
  expect(fireEvent.keyDown(discard, { key: "Enter" })).toBe(true);
  await act(async () => {});
  expect(answered).not.toHaveBeenCalled();
  expect(screen.getByRole("dialog")).toBeInTheDocument();
});

test("a running commit is not worded as a discard, and the button says so", async () => {
  ask(req({ unsure: true }));
  render(<CloseConfirm />);
  const dialog = await screen.findByRole("dialog");
  expect(dialog).toHaveTextContent(/a commit is still running/);
  expect(dialog).not.toHaveTextContent(/will be discarded/);
  expect(screen.getByRole("button", { name: w.closeOkUnsure })).toBeInTheDocument();
});

test("lists running queries, transfers in flight, and a failed session write", async () => {
  ask(req({ count: 0, tabs: 0, tables: [], queries: 2, transfers: 1, saveFailed: true }));
  render(<CloseConfirm />);
  const dialog = await screen.findByRole("dialog");
  expect(dialog).toHaveTextContent("2 queries are still running and will be cancelled.");
  expect(dialog).toHaveTextContent("1 import or export is still in progress and will be cancelled.");
  expect(dialog).toHaveTextContent(w.saveFailed);
  expect(dialog).not.toHaveTextContent(/pending change/);
  expect(screen.getByRole("button", { name: w.closeOkUnsure })).toBeInTheDocument();
});

test("more than three tables: the first ones, then how many more", async () => {
  ask(req({ tables: ["a", "b", "c", "d", "e"], count: 5, tabs: 5 }));
  render(<CloseConfirm />);
  expect(await screen.findByRole("dialog")).toHaveTextContent("(a, b, c and 2 more)");
});

test("sits above Settings and the other modal dialogs, and after the tab question in the document", async () => {
  useWorkspaces.setState({ closeRequest: { wsId: "w1", tabId: null, count: 1, tabs: 1 } });
  ask(req());
  render(
    <div>
      <div className="fixed inset-0 z-modal" data-testid="settings" />
      <CloseConfirm />
    </div>,
  );
  const dialogs = await screen.findAllByRole("dialog");
  expect(dialogs).toHaveLength(2);
  const overlay = (el: HTMLElement) => el.parentElement as HTMLElement;
  const window_ = dialogs.find((d) => d.getAttribute("aria-labelledby") && d.querySelector("h2")?.textContent === w.closeTitle) as HTMLElement;
  const tab = dialogs.find((d) => d !== window_) as HTMLElement;
  // The window question has its own layer, above the tab question's confirmation layer (and
  // Settings' modal layer); the scale's order is checked in zIndex.test.ts.
  expect(overlay(window_)).toHaveClass("z-system");
  expect(overlay(tab)).toHaveClass("z-confirm");
  // Numerically: window question > tab question > Settings.
  expect(zLayer(overlay(window_))).toBeGreaterThan(zLayer(overlay(tab)));
  expect(zLayer(overlay(tab))).toBeGreaterThan(zLayer(screen.getByTestId("settings")));
  expect(overlay(tab).compareDocumentPosition(overlay(window_)) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

test("Escape cancels only the topmost question: the tab question under it stays", async () => {
  useWorkspaces.setState({ closeRequest: { wsId: "w1", tabId: null, count: 1, tabs: 1 } });
  const answered = ask(req());
  render(<CloseConfirm />);
  await screen.findAllByRole("dialog");
  await userEvent.keyboard("{Escape}");
  await vi.waitFor(() => expect(answered).toHaveBeenCalledWith(false));
  expect(useWorkspaces.getState().closeRequest).not.toBeNull();
  expect(screen.getAllByRole("dialog")).toHaveLength(1);
});

test("cancel gives the focus back through guardFocusRestore (the focused pane in a split view)", async () => {
  const opener = document.createElement("button");
  document.body.append(opener);
  opener.focus();
  ask(req());
  render(<CloseConfirm />);
  await userEvent.click(await screen.findByRole("button", { name: w.cancel }));
  await vi.waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(focus.guardFocusRestore).toHaveBeenCalled();
  expect(opener).toHaveFocus();
  opener.remove();
});

test("a huge or hostile table name is cut, isolated and wrapped", async () => {
  const huge = "x".repeat(1024 * 1024);
  const hostile = "a\u202Eb\u2067c";
  ask(req({ tables: [huge, hostile], count: 2, tabs: 2 }));
  render(<CloseConfirm />);
  const dialog = await screen.findByRole("dialog");
  const text = dialog.getAttribute("aria-describedby");
  const message = (text && document.getElementById(text)?.textContent) || "";
  expect(message.length).toBeLessThan(300);
  // The direction controls the name carried are gone; the cut name (it holds "…") is isolated.
  expect(message).not.toMatch(/[\u202A-\u202E\u2066\u2067]/);
  expect(message).toContain(", abc");
  expect(message).toMatch(/\u2068x+…\u2069/);
  expect(document.getElementById(text as string)).toHaveClass("break-words");
});

test("the tab question bounds its table name the same way", () => {
  const msg = strings.grid.discardConfirm(1, "y".repeat(5000));
  expect(msg.length).toBeLessThan(120);
  expect(strings.grid.discardConfirm(2, "public.orders")).toBe("Discard 2 pending changes to public.orders?");
});

test("a set of tabs (#767): one question names the changes and the tabs; Escape cancels and keeps all; focus returns to the opener", async () => {
  const opener = document.createElement("button");
  document.body.append(opener);
  opener.focus();
  useWorkspaces.setState({ closeRequest: { wsId: "w1", tabId: null, count: 5, tabs: 3, tabIds: ["a", "b", "c"] } });
  render(<CloseConfirm />);
  const dialog = await screen.findByRole("dialog", { name: strings.grid.discardTitle });
  expect(dialog).toHaveTextContent("Discard 5 pending changes in 3 tabs?");
  expect(screen.getByRole("button", { name: strings.grid.discardOk })).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  await vi.waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(opener).toHaveFocus();
  opener.remove();
});
