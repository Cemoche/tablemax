import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { __resetTransfersForTests, useTransfers } from "../../stores/transfers";
import { TransferCenter } from "./TransferCenter";

vi.mock("../../lib/ipc");
const t = strings.transfer;

const start = (jobId: string, fileName = `${jobId}.csv`) => ({ jobId, fileName, path: `/home/u/${fileName}` });
const begin = (jobId: string, fileName?: string, title = `Export ${jobId}`) =>
  act(() => useTransfers.getState().started({ workspaceId: "w1", kind: "export", title }, start(jobId, fileName)));

beforeEach(() => {
  vi.resetAllMocks();
  __resetTransfersForTests();
});

test("hidden_without_transfers", () => {
  const { container } = render(<TransferCenter />);
  expect(container).toBeEmptyDOMElement();
});

test("badge_counts_running", () => {
  render(<TransferCenter />);
  begin("a");
  begin("b");
  expect(screen.getByRole("button", { name: t.centerLabel(2) })).toBeInTheDocument();
  expect(screen.getByTestId("transfer-count")).toHaveTextContent("2");
  act(() => useTransfers.getState().applyEvent("a", { event: "finished", data: { rows: 1, bytes: 1, notes: [] } }));
  expect(screen.getByTestId("transfer-count")).toHaveTextContent("1");
  act(() => useTransfers.getState().applyEvent("b", { event: "cancelled", data: { rows: 0 } }));
  expect(screen.queryByTestId("transfer-count")).toBeNull();
  // still there: ended transfers stay until dismissed
  expect(screen.getByRole("button", { name: t.centerLabel(0) })).toBeInTheDocument();
});

test("cancel_and_dismiss", async () => {
  vi.mocked(ipc.transferCancel).mockResolvedValue(undefined);
  const user = userEvent.setup();
  render(<TransferCenter />);
  begin("a");
  begin("b");
  await user.click(screen.getByRole("button", { name: t.centerLabel(2) }));
  const dialog = screen.getByRole("dialog", { name: t.list });
  // newest first
  const titles = within(dialog).getAllByRole("region").map((r) => r.getAttribute("aria-labelledby"));
  expect(titles).toHaveLength(2);
  expect(within(dialog).getAllByRole("region")[0]).toHaveAccessibleName("Export b");
  await user.click(within(within(dialog).getByRole("region", { name: "Export a" })).getByRole("button", { name: t.cancel }));
  expect(ipc.transferCancel).toHaveBeenCalledWith("a");
  act(() => useTransfers.getState().applyEvent("a", { event: "cancelled", data: { rows: 0 } }));
  await user.click(within(within(dialog).getByRole("region", { name: "Export a" })).getByRole("button", { name: t.dismiss }));
  expect(within(dialog).queryByRole("region", { name: "Export a" })).toBeNull();
  expect(within(dialog).getByRole("region", { name: "Export b" })).toBeInTheDocument();
  // the focus stayed in the popover
  expect(dialog.contains(document.activeElement)).toBe(true);
});

test("keyboard_and_focus", async () => {
  const user = userEvent.setup();
  render(
    <>
      <TransferCenter />
      <button type="button">after</button>
    </>,
  );
  begin("a");
  const button = screen.getByRole("button", { name: t.centerLabel(1) });
  await user.tab();
  expect(button).toHaveFocus();
  await user.keyboard("{Enter}");
  const dialog = screen.getByRole("dialog", { name: t.list });
  expect(button).toHaveAttribute("aria-expanded", "true");
  expect(dialog.contains(document.activeElement)).toBe(true);
  // Tab leaves the popover (it is not modal): from its last control to the page after it
  const buttons = within(dialog).getAllByRole("button");
  const last = buttons[buttons.length - 1];
  last.focus();
  await user.tab();
  expect(dialog.contains(document.activeElement)).toBe(false);
  expect(document.activeElement).not.toBe(document.body);
  button.focus();
  await user.keyboard("{Enter}");
  expect(screen.queryByRole("dialog")).toBeNull();
  await user.keyboard("{Enter}");
  expect(screen.getByRole("dialog")).toBeInTheDocument();
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(button).toHaveFocus();
});

test("a press outside closes it", async () => {
  const user = userEvent.setup();
  render(
    <>
      <TransferCenter />
      <p>outside</p>
    </>,
  );
  begin("a");
  await user.click(screen.getByRole("button", { name: t.centerLabel(1) }));
  await user.click(screen.getByText("outside"));
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("the end of a transfer is announced without moving the focus; a failure is an alert", () => {
  render(<TransferCenter />);
  begin("a", "orders.csv");
  begin("b", "users.csv");
  const status = screen.getByRole("status");
  const alert = screen.getByRole("alert");
  expect(status).toHaveTextContent("");
  act(() => useTransfers.getState().applyEvent("a", { event: "finished", data: { rows: 1, bytes: 1, notes: [] } }));
  expect(status).toHaveTextContent(t.announce.finished("orders.csv"));
  expect(alert).toHaveTextContent("");
  act(() =>
    useTransfers
      .getState()
      .applyEvent("b", { event: "failed", data: { rows: 0, line: null, error: { kind: "io", message: "disk full" } } }),
  );
  expect(alert).toHaveTextContent(t.announce.failed("users.csv"));
  expect(document.body).toHaveFocus();
});

test("dismissing a transfer does not announce an older end again", async () => {
  const user = userEvent.setup();
  render(<TransferCenter />);
  begin("a", "a.csv");
  begin("b", "b.csv");
  act(() => useTransfers.getState().applyEvent("a", { event: "finished", data: { rows: 1, bytes: 1, notes: [] } }));
  act(() => useTransfers.getState().applyEvent("b", { event: "cancelled", data: { rows: 1 } }));
  expect(screen.getByRole("status")).toHaveTextContent(t.announce.cancelled("b.csv"));
  await user.click(screen.getByRole("button", { name: t.centerLabel(0) }));
  const dialog = screen.getByRole("dialog");
  await user.click(within(within(dialog).getByRole("region", { name: "Export b" })).getByRole("button", { name: t.dismiss }));
  expect(screen.getByRole("status")).toHaveTextContent(t.announce.cancelled("b.csv"));
});

test("the center is per application: it shows transfers of every workspace", () => {
  render(<TransferCenter />);
  act(() => useTransfers.getState().started({ workspaceId: "w1", kind: "export", title: "A" }, start("a")));
  act(() => useTransfers.getState().started({ workspaceId: "w2", kind: "import", title: "B" }, start("b")));
  expect(screen.getByTestId("transfer-count")).toHaveTextContent("2");
});

test("dismissing the last transfer removes the button and a later one starts closed", async () => {
  const user = userEvent.setup();
  render(<TransferCenter />);
  begin("a");
  act(() => useTransfers.getState().applyEvent("a", { event: "cancelled", data: { rows: 0 } }));
  await user.click(screen.getByRole("button", { name: t.centerLabel(0) }));
  await user.click(screen.getByRole("button", { name: t.dismiss }));
  expect(screen.queryByRole("button", { name: /Transfers/ })).toBeNull();
  begin("b");
  expect(screen.queryByRole("dialog")).toBeNull();
});
