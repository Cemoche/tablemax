import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { type Transfer, __resetTransfersForTests, useTransfers } from "../../stores/transfers";
import { TransferProgress } from "./TransferProgress";

vi.mock("../../lib/ipc");
const t = strings.transfer;

const make = (over: Partial<Transfer> = {}): Transfer => ({
  jobId: "j1",
  workspaceId: "w1",
  kind: "export",
  title: "Export orders",
  fileName: "orders.csv",
  path: "/home/u/out/orders.csv",
  status: "running",
  rows: 1234,
  bytes: 2048,
  totalBytes: null,
  line: null,
  error: null,
  notes: [],
  step: null,
  log: [],
  startedAt: Date.now() - 5000,
  endedAt: null,
  cancelling: false,
  cancelError: null,
  ...over,
});
/** Puts the transfer in the store (Cancel goes through it) and renders it. */
function show(over: Partial<Transfer> = {}, props: Partial<Parameters<typeof TransferProgress>[0]> = {}) {
  const tr = make(over);
  useTransfers.setState({ transfers: [tr] });
  const onClose = vi.fn();
  /** As the callers do: the transfer comes from the store, so it follows its events. */
  function Live() {
    const live = useTransfers((x) => x.transfers.find((y) => y.jobId === tr.jobId)) ?? tr;
    return <TransferProgress transfer={live} onClose={onClose} {...props} />;
  }
  render(<Live />);
  return { tr, onClose };
}

beforeEach(() => {
  vi.resetAllMocks();
  __resetTransfersForTests();
});

test("running_shows_rows_bytes_and_cancel", async () => {
  vi.mocked(ipc.transferCancel).mockResolvedValue(undefined);
  const onBackground = vi.fn();
  show({}, { onBackground });
  expect(screen.getByText(/1,234 rows · 2\.0 KB/)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: t.runInBackground }));
  expect(onBackground).toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: t.cancel }));
  expect(ipc.transferCancel).toHaveBeenCalledWith("j1");
});

test("the progress bar is indeterminate while the total is unknown", () => {
  show();
  const bar = screen.getByRole("progressbar", { name: "Export orders" });
  expect(bar).not.toHaveAttribute("aria-valuenow");
  expect(bar).toHaveAttribute("aria-valuetext", "1,234 rows");
});

test("percent_when_total_known", () => {
  show({ bytes: 500, totalBytes: 2000, rows: 10 });
  const bar = screen.getByRole("progressbar");
  expect(bar).toHaveAttribute("aria-valuenow", "25");
  expect(bar).toHaveAttribute("aria-valuemin", "0");
  expect(bar).toHaveAttribute("aria-valuemax", "100");
  expect(bar).toHaveAttribute("aria-valuetext", "25%, 10 rows");
});

test("a total of zero or a byte count past the total stays valid", () => {
  const { tr } = show({ bytes: 5, totalBytes: 0 });
  expect(screen.getByRole("progressbar")).not.toHaveAttribute("aria-valuenow");
  expect(tr.totalBytes).toBe(0);
});

test("cancel is soft-disabled with its reason while cancelling, and calls the backend once", async () => {
  vi.mocked(ipc.transferCancel).mockResolvedValue(undefined);
  show();
  const cancel = screen.getByRole("button", { name: t.cancel });
  await userEvent.click(cancel);
  await userEvent.click(cancel);
  expect(ipc.transferCancel).toHaveBeenCalledTimes(1);
  expect(screen.getByRole("button", { name: t.cancel })).toHaveAttribute("aria-disabled", "true");
  expect(screen.getByRole("button", { name: t.cancel })).not.toBeDisabled();
  expect(screen.getByRole("button", { name: t.cancel })).toHaveAttribute("data-tooltip", t.cancelWait);
  expect(screen.getByText(t.cancelling)).toBeInTheDocument();
});

test("finished_shows_path_and_copy", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  const { onClose } = show({ status: "finished", endedAt: Date.now(), notes: ["2 columns skipped"] });
  expect(screen.queryByRole("progressbar")).toBeNull();
  const shown = screen.getByText(`${t.pathLead}out/orders.csv`);
  expect(shown).toHaveAttribute("data-tooltip", "/home/u/out/orders.csv");
  expect(document.body.textContent).not.toContain("/home/u");
  expect(screen.getByText("2 columns skipped")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: t.copyPath }));
  expect(writeText).toHaveBeenCalledWith("/home/u/out/orders.csv");
  expect(await screen.findByRole("status")).toHaveTextContent(t.copied);
  await userEvent.click(screen.getByRole("button", { name: t.close }));
  expect(onClose).toHaveBeenCalled();
});

test("a failed cancel call is cleared when the transfer ends", () => {
  show({ cancelError: { kind: "io", message: "gone" } });
  act(() => useTransfers.getState().applyEvent("j1", { event: "finished", data: { rows: 1, bytes: 1, notes: [] } }));
  expect(screen.queryByText(t.cancelFailed("gone"))).toBeNull();
});

test("failed_shows_line", () => {
  show({ status: "failed", line: 42, error: { kind: "invalid", message: "value too long" }, endedAt: Date.now() });
  expect(screen.getByText("Line 42")).toBeInTheDocument();
  expect(screen.getByText("value too long")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: t.copyPath })).toBeNull();
});

test.each(["failed", "cancelled"] as const)("a %s export says no file was written and shows no path", (status) => {
  show({ status, error: { kind: "io", message: "disk full" }, endedAt: Date.now() });
  expect(screen.getByText(t.noFileExport)).toBeInTheDocument();
  expect(document.body.textContent).not.toContain("/home/u/out");
  expect(screen.queryByRole("button", { name: t.copyPath })).toBeNull();
});

test("a cancelled import says nothing was imported", () => {
  show({ kind: "import", status: "cancelled", endedAt: Date.now() });
  expect(screen.getByText(t.nothingImported)).toBeInTheDocument();
  expect(screen.queryByText(t.noFileExport)).toBeNull();
});

test("a finished export does not claim that no file was written", () => {
  show({ status: "finished", endedAt: Date.now() });
  expect(screen.queryByText(t.noFileExport)).toBeNull();
});

test("names from the file system and the database are text, never markup or a link", () => {
  const evil = `<img src=x onerror="alert(1)"><a href="javascript:alert(1)">x</a>`;
  show({ status: "finished", endedAt: Date.now(), title: evil, fileName: evil, path: `/tmp/${evil}`, notes: [evil] });
  expect(document.querySelector("img")).toBeNull();
  expect(document.querySelector("a")).toBeNull();
  // The text is escaped in the markup (the tooltip's copy is an attribute value).
  expect(screen.getAllByText(evil)[0].innerHTML).toBe(evil.replace(/</g, "&lt;").replace(/>/g, "&gt;"));
  expect(screen.getAllByText(evil).length).toBeGreaterThan(0);
});

test("long names are cut with a tooltip showing the whole name", () => {
  const name = `${"a".repeat(300)}.csv`;
  show({ title: name, fileName: name });
  const cut = screen.getAllByText(name);
  for (const el of cut) {
    expect(el).toHaveClass("truncate");
    expect(el).toHaveAttribute("data-tooltip", name);
    expect(el).toHaveAttribute("data-tooltip-overflow");
  }
});

test("the elapsed time advances while running", () => {
  vi.useFakeTimers();
  try {
    show({ startedAt: Date.now() });
    expect(screen.getByText(/· 0 s/)).toBeInTheDocument();
    act(() => void vi.advanceTimersByTime(3000));
    expect(screen.getByText(/· 3 s/)).toBeInTheDocument();
  } finally {
    vi.useRealTimers();
  }
});

test("a failed cancel call is shown", () => {
  show({ cancelError: { kind: "io", message: "gone" } });
  expect(screen.getByText(t.cancelFailed("gone"))).toBeInTheDocument();
});

test("backup_shows_step_not_rows", () => {
  show({ kind: "backup", title: "Back up app", rows: 0, bytes: 4000, totalBytes: null, step: "dumping table public.orders" });
  // A dump tool reports no row count: size and time only, and what it is doing.
  expect(screen.queryByText(/rows/)).toBeNull();
  expect(screen.getByText(/^4\.0 KB · /)).toBeInTheDocument();
  expect(screen.getByText("dumping table public.orders")).toBeInTheDocument();
  expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuetext", "4.0 KB");
  // A failed or cancelled backup wrote nothing under the chosen name either.
  cleanupAndShow({ kind: "backup", status: "cancelled", endedAt: Date.now() });
  expect(screen.getByText(t.noFileExport)).toBeInTheDocument();
});

test("log_disclosure", async () => {
  const log = ["pg_dump: dumping contents of table \"public.orders\"", "pg_dump: <b>not markup</b>"];
  cleanupAndShow({ kind: "backup", status: "finished", endedAt: Date.now(), log });
  // Folded at first; the button says whether it is open.
  const toggle = screen.getByRole("button", { name: t.showLog });
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("region", { name: t.logLabel })).toBeNull();
  await userEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-expanded", "true");
  expect(toggle).toHaveAccessibleName(t.hideLog);
  const region = screen.getByRole("region", { name: t.logLabel });
  expect(region.textContent).toBe(log.join("\n"));
  expect(region.querySelector("b")).toBeNull();
  await userEvent.click(toggle);
  expect(screen.queryByRole("region", { name: t.logLabel })).toBeNull();
  // A failed backup shows its log too; a running one or one without a log has no button.
  cleanupAndShow({ kind: "backup", status: "failed", endedAt: Date.now(), error: { kind: "io", message: "x" }, log });
  expect(screen.getByRole("button", { name: t.showLog })).toBeInTheDocument();
  cleanupAndShow({ kind: "backup", log });
  expect(screen.queryByRole("button", { name: t.showLog })).toBeNull();
  cleanupAndShow({ kind: "backup", status: "finished", endedAt: Date.now(), log: [] });
  expect(screen.queryByRole("button", { name: t.showLog })).toBeNull();
});

function cleanupAndShow(over: Partial<Transfer>) {
  cleanup();
  return show(over);
}
