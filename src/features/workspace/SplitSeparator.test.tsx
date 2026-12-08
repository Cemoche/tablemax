import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { SplitDirection } from "../../stores/workspaces";
import { SplitSeparator } from "./SplitSeparator";

/** The separator between two boxes, its ratio kept like the store keeps it (clamped, to the hundredth). */
function Split({ direction = "right", start = 0.5, onRatio }: { direction?: SplitDirection; start?: number; onRatio?: (r: number) => void }) {
  const [ratio, setRatio] = useState(start);
  return (
    <div data-testid="container">
      <SplitSeparator
        direction={direction}
        ratio={ratio}
        onRatio={(r) => {
          onRatio?.(r);
          setRatio(Math.round(Math.min(0.8, Math.max(0.2, r)) * 100) / 100);
        }}
      />
    </div>
  );
}

const separator = () => screen.getByRole("separator", { name: strings.workspace.resizePanes });

test("separator_keyboard_and_aria: arrows move by 5, Home / End go to the bounds, double click back to 50", async () => {
  const user = userEvent.setup();
  render(<Split />);
  const sep = separator();
  expect(sep).toHaveAttribute("aria-orientation", "vertical");
  expect(sep).toHaveAttribute("aria-valuenow", "50");
  expect(sep).toHaveAttribute("aria-valuemin", "20");
  expect(sep).toHaveAttribute("aria-valuemax", "80");
  expect(sep).toHaveAttribute("tabindex", "0");
  expect(sep).toHaveClass("outline-none", "focus-visible:focus-ring");

  await user.tab();
  expect(sep).toHaveFocus();
  await user.keyboard("{ArrowRight}");
  expect(sep).toHaveAttribute("aria-valuenow", "55");
  await user.keyboard("{ArrowRight}{ArrowRight}");
  expect(sep).toHaveAttribute("aria-valuenow", "65");
  await user.keyboard("{ArrowLeft}");
  expect(sep).toHaveAttribute("aria-valuenow", "60");
  // Up / Down belong to a stacked split.
  await user.keyboard("{ArrowDown}");
  expect(sep).toHaveAttribute("aria-valuenow", "60");
  await user.keyboard("{Home}");
  expect(sep).toHaveAttribute("aria-valuenow", "20");
  await user.keyboard("{ArrowLeft}");
  expect(sep).toHaveAttribute("aria-valuenow", "20");
  await user.keyboard("{End}");
  expect(sep).toHaveAttribute("aria-valuenow", "80");
  await user.dblClick(sep);
  expect(sep).toHaveAttribute("aria-valuenow", "50");
});

test("a stacked split's separator is horizontal and moves with Up / Down", async () => {
  const user = userEvent.setup();
  render(<Split direction="down" />);
  const sep = separator();
  expect(sep).toHaveAttribute("aria-orientation", "horizontal");
  sep.focus();
  await user.keyboard("{ArrowDown}");
  expect(sep).toHaveAttribute("aria-valuenow", "55");
  await user.keyboard("{ArrowUp}{ArrowUp}");
  expect(sep).toHaveAttribute("aria-valuenow", "45");
  await user.keyboard("{ArrowRight}");
  expect(sep).toHaveAttribute("aria-valuenow", "45");
});

test("drag_updates_ratio: a drag moves the share by the pointer's travel over the container's size", () => {
  const onRatio = vi.fn();
  render(<Split onRatio={onRatio} />);
  const container = screen.getByTestId("container");
  container.getBoundingClientRect = () => new DOMRect(100, 0, 1000, 600);
  const sep = separator();
  fireEvent.pointerDown(sep, { button: 0, clientX: 600, clientY: 300 });
  fireEvent.pointerMove(window, { clientX: 700, clientY: 300 });
  expect(sep).toHaveAttribute("aria-valuenow", "60");
  fireEvent.pointerMove(window, { clientX: 450, clientY: 300 });
  expect(sep).toHaveAttribute("aria-valuenow", "35");
  fireEvent.pointerUp(window, { clientX: 450, clientY: 300 });
  // After the release the pointer no longer drags.
  const calls = onRatio.mock.calls.length;
  fireEvent.pointerMove(window, { clientX: 900, clientY: 300 });
  expect(onRatio).toHaveBeenCalledTimes(calls);
  expect(sep).toHaveAttribute("aria-valuenow", "35");
});

test("a stacked split drags along the height; a right click does not drag", () => {
  render(<Split direction="down" />);
  const container = screen.getByTestId("container");
  container.getBoundingClientRect = () => new DOMRect(0, 50, 800, 400);
  const sep = separator();
  fireEvent.pointerDown(sep, { button: 2, clientX: 0, clientY: 250 });
  fireEvent.pointerMove(window, { clientX: 0, clientY: 330 });
  expect(sep).toHaveAttribute("aria-valuenow", "50");
  fireEvent.pointerDown(sep, { button: 0, clientX: 0, clientY: 250 });
  fireEvent.pointerMove(window, { clientX: 300, clientY: 330 });
  expect(sep).toHaveAttribute("aria-valuenow", "70");
  fireEvent.pointerUp(window);
});
