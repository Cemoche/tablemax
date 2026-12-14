import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { DocExportRequest, DocumentQuery, TransferEvent } from "../../lib/types";
import { __resetTransfersForTests, useTransfers } from "../../stores/transfers";
import { ExportDialog } from "./ExportDialog";

vi.mock("../../lib/ipc");

const S = strings.documents.export;
const T = strings.transfer;
const orders = { schema: "shop", name: "orders" };
const query: DocumentQuery = {
  filter: "{status: 'paid'}",
  project: "",
  sort: "",
  collation: "",
  hint: "",
  skip: null,
  limit: null,
  maxTimeMs: null,
};

function dialog(onClose = vi.fn()) {
  render(
    <ExportDialog
      workspaceId="w"
      object={orders}
      query={query}
      offset={300}
      pageSize={300}
      pageRows={120}
      columns={["_id", "status", "odd‮name"]}
      onClose={onClose}
    />,
  );
  return onClose;
}

beforeEach(() => {
  vi.resetAllMocks();
  __resetTransfersForTests();
  vi.mocked(ipc.transferCancel).mockResolvedValue(undefined);
});

test("export_dialog_progress_and_cancel", async () => {
  const user = userEvent.setup();
  let emit: (e: TransferEvent) => void = () => {};
  vi.mocked(ipc.documentsExport).mockImplementation(async (_w, _r, onEvent) => {
    emit = onEvent;
    return { jobId: "j1", fileName: "orders.json", path: "/home/demo/orders.json" };
  });
  dialog();
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(ipc.documentsExport).toHaveBeenCalledWith(
    "w",
    { object: orders, query, scope: { kind: "all" }, format: { kind: "jsonRelaxed" } } satisfies DocExportRequest,
    expect.any(Function),
  );
  // The running job shows in the dialog: progress, then Cancel.
  expect(await screen.findByRole("progressbar")).toBeInTheDocument();
  expect(screen.getByText("orders.json")).toBeInTheDocument();
  act(() => emit({ event: "progress", data: { rows: 1000, bytes: 65536, totalBytes: null } }));
  await user.click(screen.getByRole("button", { name: T.cancel }));
  expect(ipc.transferCancel).toHaveBeenCalledWith("j1");
  act(() => emit({ event: "cancelled", data: { rows: 1000 } }));
  expect(await screen.findByText(T.noFileExport)).toBeInTheDocument();
  expect(useTransfers.getState().transfers[0]).toMatchObject({ jobId: "j1", status: "cancelled", kind: "export" });
});

test("CSV columns start checked, the page scope is the page shown", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.documentsExport).mockResolvedValue(null);
  dialog();
  await user.click(screen.getByLabelText(S.scopePage("120")));
  await user.click(screen.getByLabelText(S.csv));
  // Names are text, hidden characters written out.
  const odd = screen.getByLabelText("odd\\xe2\\x80\\xaename");
  expect(odd).toBeChecked();
  await user.click(screen.getByLabelText("status"));
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(ipc.documentsExport).toHaveBeenCalledWith(
    "w",
    {
      object: orders,
      query,
      scope: { kind: "page", offset: 300, limit: 300 },
      format: { kind: "csv", fields: ["_id", "odd‮name"] },
    },
    expect.any(Function),
  );
  // The save dialog was cancelled: the choices stay, nothing started.
  expect(screen.getByLabelText(S.csv)).toBeChecked();
  expect(useTransfers.getState().transfers).toHaveLength(0);

  // No column: nothing is sent, and the reason is said.
  vi.mocked(ipc.documentsExport).mockClear();
  await user.click(screen.getByRole("button", { name: S.selectNone }));
  expect(screen.getByText(S.noFields)).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(ipc.documentsExport).not.toHaveBeenCalled();
});

test("a refusal is shown and Escape closes", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.documentsExport).mockRejectedValue({ kind: "invalid", message: "filter: unknown operator" });
  const onClose = dialog();
  await user.click(screen.getByLabelText(S.jsonCanonical));
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(await screen.findByRole("alert")).toHaveTextContent("filter: unknown operator");
  expect(vi.mocked(ipc.documentsExport).mock.calls[0][1].format).toEqual({ kind: "jsonCanonical" });
  await user.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalled();
});
