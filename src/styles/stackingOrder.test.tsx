import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import { ConfirmRunDialog } from "../features/safety/ConfirmRunDialog";
import { popoverBox } from "../features/grid/PagePopover";
import { ContextMenu } from "../features/sidebar/ContextMenu";
import { TransferCenter } from "../features/transfer/TransferCenter";
import { ConfirmDialog } from "../features/workspace/ConfirmDialog";
import { strings } from "../lib/strings";
import { __resetTransfersForTests, useTransfers } from "../stores/transfers";
import { zLayer } from "../test/zLayer";

// Ordering of real overlays by their layer (#708), not by class name: what must sit above what.
vi.mock("../lib/ipc");

/** The layer of the overlay that holds `el`: the nearest ancestor (or itself) carrying one. */
const layerOf = (el: HTMLElement) => zLayer(el.closest<HTMLElement>("[class*='z-']") as HTMLElement);

beforeEach(() => {
  vi.resetAllMocks();
  __resetTransfersForTests();
});

test("a toolbar popover sits under a dialog; a menu and a confirmation sit above it", async () => {
  render(
    <>
      <ConfirmRunDialog connectionName="Shop DB" envTag="prod" statements={["DELETE FROM t"]} flagged={[0]} onRun={vi.fn()} onCancel={vi.fn()} />
      <ContextMenu label="Row menu" anchor={{ x: 1, y: 1 }} items={[{ label: "Open", run: vi.fn() }]} onClose={vi.fn()} />
      <ConfirmDialog title="Discard?" message="m" confirmLabel="Yes" cancelLabel="No" onConfirm={vi.fn()} onCancel={vi.fn()} />
      <TransferCenter />
    </>,
  );
  act(() => useTransfers.getState().started({ workspaceId: "w1", kind: "export", title: "Export a" }, { jobId: "a", fileName: "a.csv", path: "/home/u/a.csv" }));
  await userEvent.click(screen.getByRole("button", { name: strings.transfer.centerLabel(1) }));
  const popover = screen.getByRole("dialog", { name: strings.transfer.list });
  const run = layerOf(screen.getByRole("button", { name: strings.safety.confirmRun }));
  const menu = layerOf(screen.getByRole("menu"));
  const confirm = layerOf(screen.getByText("Discard?"));
  expect(layerOf(popover)).toBeLessThan(run);
  expect(run).toBeLessThan(menu);
  expect(menu).toBeLessThan(confirm);
});

test("the bottom-bar popovers sit under every dialog", () => {
  const { container } = render(<div className={popoverBox} />);
  const box = container.firstElementChild as HTMLElement;
  render(<ConfirmRunDialog connectionName="Shop DB" envTag="prod" statements={["DELETE FROM t"]} flagged={[0]} onRun={vi.fn()} onCancel={vi.fn()} />);
  expect(zLayer(box)).toBeLessThan(layerOf(screen.getByRole("button", { name: strings.safety.confirmRun })));
});
