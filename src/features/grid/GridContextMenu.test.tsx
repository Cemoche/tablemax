import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { GridContextMenu, joinMenuGroups } from "./GridContextMenu";

const setup = () => {
  const onClose = vi.fn();
  const a = vi.fn();
  render(
    <div>
      <button type="button">outside</button>
      <GridContextMenu
        x={10}
        y={20}
        label="Row actions"
        items={[
          { label: "Set NULL", onSelect: a },
          "separator",
          { label: "Not here", disabled: true, onSelect: vi.fn() },
        ]}
        onClose={onClose}
      />
    </div>,
  );
  return { onClose, a };
};

test("choosing an item runs it and closes the menu", async () => {
  const { onClose, a } = setup();
  expect(screen.getByRole("menu", { name: "Row actions" })).toBeInTheDocument();
  expect(screen.getByRole("menuitem", { name: "Not here" })).toBeDisabled();
  await userEvent.click(screen.getByRole("menuitem", { name: "Set NULL" }));
  expect(a).toHaveBeenCalledOnce();
  expect(onClose).toHaveBeenCalledOnce();
});

test("Escape and a click outside close the menu", async () => {
  const { onClose, a } = setup();
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
  await userEvent.click(screen.getByRole("button", { name: "outside" }));
  expect(onClose).toHaveBeenCalledTimes(2);
  expect(a).not.toHaveBeenCalled();
});

test("Tab and Shift+Tab close the menu and give the focus back to what had it (#42)", async () => {
  function Page({ open, onClose }: { open: boolean; onClose: () => void }) {
    return (
      <div>
        <button type="button">grid</button>
        {open && (
          <GridContextMenu x={10} y={20} label="Row actions" items={[{ label: "Set NULL", onSelect: vi.fn() }]} onClose={onClose} />
        )}
        <button type="button">after</button>
      </div>
    );
  }
  for (const shift of [false, true]) {
    const onClose = vi.fn();
    const { rerender, unmount } = render(<Page open={false} onClose={onClose} />);
    const grid = screen.getByRole("button", { name: "grid" });
    grid.focus();
    rerender(<Page open onClose={onClose} />);
    expect(screen.getByRole("menuitem", { name: "Set NULL" })).toHaveFocus();
    await userEvent.tab({ shift });
    expect(onClose).toHaveBeenCalledWith("tab");
    rerender(<Page open={false} onClose={onClose} />);
    expect(grid).toHaveFocus();
    unmount();
  }
});

test("the menu stays inside the window", () => {
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({ width: 200, height: 300 } as DOMRect);
  try {
    render(<GridContextMenu x={window.innerWidth - 10} y={window.innerHeight - 10} label="m" items={[]} onClose={vi.fn()} />);
    const menu = screen.getByRole("menu");
    expect(menu.style.left).toBe(`${window.innerWidth - 204}px`);
    expect(menu.style.top).toBe(`${window.innerHeight - 304}px`);
  } finally {
    vi.restoreAllMocks();
  }
});

test("joinMenuGroups puts one separator between non-empty groups", () => {
  const a = { label: "a", onSelect: () => {} };
  const b = { label: "b", onSelect: () => {} };
  expect(joinMenuGroups([[], [a], [], [b, a]])).toEqual([a, "separator", b, a]);
  expect(joinMenuGroups([[], []])).toEqual([]);
});

test("headings group items; arrows move between items, Escape closes", async () => {
  const onClose = vi.fn();
  const csv = vi.fn();
  render(
    <GridContextMenu
      x={10}
      y={20}
      label="Cell actions"
      items={[
        { label: "Quick Look", onSelect: vi.fn() },
        { heading: "Copy rows as" },
        { label: "TSV", ariaLabel: "Copy rows as TSV", onSelect: vi.fn(), indent: true },
        { label: "CSV", ariaLabel: "Copy rows as CSV", onSelect: csv, indent: true },
      ]}
      onClose={onClose}
    />,
  );
  expect(screen.getByText("Copy rows as")).toBeInTheDocument();
  expect(screen.getByRole("menuitem", { name: "Quick Look" })).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}{ArrowDown}");
  expect(screen.getByRole("menuitem", { name: "Copy rows as CSV" })).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}");
  expect(screen.getByRole("menuitem", { name: "Quick Look" })).toHaveFocus();
  await userEvent.keyboard("{End}{Enter}");
  expect(csv).toHaveBeenCalledOnce();
  expect(onClose).toHaveBeenCalledWith("item");
});

test("highlighted_row_contrast: hovered / focused rows are --accent-strong, the shortcut hint opaque there (#107)", () => {
  render(
    <GridContextMenu
      x={10}
      y={20}
      label="Cell actions"
      items={[{ label: "Copy", shortcut: "Mod+C", onSelect: vi.fn() }]}
      onClose={vi.fn()}
    />,
  );
  const item = screen.getByRole("menuitem", { name: "Copy" });
  expect(item).toHaveClass("group", "hover:bg-accent-strong", "focus-visible:bg-accent-strong", "hover:text-accent-contrast");
  expect(item.className).not.toMatch(/(^|\s)(hover|focus-visible):bg-accent(\s|$)/);
  const hint = item.querySelector("[aria-hidden='true']");
  expect(hint).toHaveClass("opacity-70", "group-enabled:group-hover:opacity-100", "group-focus-visible:opacity-100");
});

test("an entry with a checked state is a radio item: aria-checked, and the arrows reach it", async () => {
  const pick = vi.fn();
  render(
    <GridContextMenu
      x={10}
      y={20}
      label="Row actions"
      items={[
        { label: "Copy", onSelect: vi.fn() },
        { heading: "Sort" },
        { label: "Ascending", checked: false, indent: true, onSelect: vi.fn() },
        { label: "Descending", checked: true, indent: true, onSelect: pick },
      ]}
      onClose={vi.fn()}
    />,
  );
  expect(screen.getByRole("menuitemradio", { name: "Ascending" })).toHaveAttribute("aria-checked", "false");
  expect(screen.getByRole("menuitemradio", { name: "Descending" })).toHaveAttribute("aria-checked", "true");
  expect(screen.getByRole("menuitem", { name: "Copy" })).not.toHaveAttribute("aria-checked");
  await userEvent.keyboard("{ArrowDown}{ArrowDown}");
  expect(screen.getByRole("menuitemradio", { name: "Descending" })).toHaveFocus();
  await userEvent.keyboard("{Enter}");
  expect(pick).toHaveBeenCalledOnce();
});

test("an off entry that says why stays reachable by the arrow keys and does nothing (#44)", async () => {
  const onClose = vi.fn();
  const why = vi.fn();
  render(
    <GridContextMenu
      x={10}
      y={20}
      label="Row actions"
      items={[
        { label: "Quick Look", onSelect: vi.fn() },
        { label: "Open referenced row: a binary key cannot be matched", disabled: true, reachable: true, onSelect: why },
        { label: "Native off", disabled: true, onSelect: vi.fn() },
      ]}
      onClose={onClose}
    />,
  );
  const reason = screen.getByRole("menuitem", { name: /binary key/ });
  expect(reason).toHaveAttribute("aria-disabled", "true");
  expect(reason).not.toBeDisabled();
  expect(screen.getByRole("menuitem", { name: "Quick Look" })).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}");
  expect(reason).toHaveFocus();
  // The natively disabled one is skipped: back to the first.
  await userEvent.keyboard("{ArrowDown}");
  expect(screen.getByRole("menuitem", { name: "Quick Look" })).toHaveFocus();
  await userEvent.click(reason);
  reason.focus();
  await userEvent.keyboard("{Enter}{ }");
  expect(why).not.toHaveBeenCalled();
  expect(onClose).not.toHaveBeenCalled();
});
