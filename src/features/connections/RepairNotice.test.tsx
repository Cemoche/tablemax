import { beforeEach, expect, test, vi } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { RepairNotice } from "./RepairNotice";

vi.mock("../../lib/ipc");

beforeEach(() => {
  cleanup();
  vi.resetAllMocks();
});

test("names the repaired connections and those to check, says to change the password, then goes on Dismiss", async () => {
  vi.mocked(ipc.connectionsRepairNotice).mockResolvedValue({ repaired: ["Prod", "Billing"], check: ["Legacy"] });
  render(<RepairNotice />);
  const status = await screen.findByRole("status");
  expect(status).toHaveTextContent(strings.secretRepair.repaired(["Prod", "Billing"]));
  expect(status).toHaveTextContent(strings.secretRepair.check(["Legacy"]));
  expect(strings.secretRepair.repaired(["x"])).toMatch(/change it/i);
  await userEvent.click(screen.getByRole("button", { name: strings.secretRepair.dismiss }));
  expect(screen.queryByRole("status")).toBeNull();
  expect(ipc.connectionsRepairNotice).toHaveBeenCalledTimes(1);
});

test("many or long names: five at most, each cut, then how many more", async () => {
  const names = Array.from({ length: 8 }, (_, i) => `${i}${"x".repeat(200)}`);
  vi.mocked(ipc.connectionsRepairNotice).mockResolvedValue({ repaired: names, check: [] });
  render(<RepairNotice />);
  const text = (await screen.findByRole("status")).textContent ?? "";
  expect(text).toContain("and 3 more");
  expect(text).not.toContain("x".repeat(61));
  expect(text).not.toContain("5xx");
});

test("nothing to say: nothing shown, and a failed call shows nothing either", async () => {
  vi.mocked(ipc.connectionsRepairNotice).mockResolvedValue({ repaired: [], check: [] });
  const { container, unmount } = render(<RepairNotice />);
  await Promise.resolve();
  expect(container.innerHTML).toBe("");
  unmount();
  vi.mocked(ipc.connectionsRepairNotice).mockRejectedValue({ kind: "Io", message: "x" });
  const second = render(<RepairNotice />);
  await Promise.resolve();
  expect(second.container.innerHTML).toBe("");
});
