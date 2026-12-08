import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useRef, useState } from "react";
import { expect, test, vi } from "vitest";
import { ContextMenu, restoreFocusOnClose } from "./ContextMenu";

/** A row that opens the menu, and gives the focus back to itself as the real callers do. */
function Row({ onRun = () => {} }: { onRun?: () => void }) {
  const [open, setOpen] = useState(false);
  const row = useRef<HTMLButtonElement>(null);
  return (
    <>
      <button type="button" ref={row} onClick={() => setOpen(true)}>
        row
      </button>
      {open && (
        <ContextMenu
          label="Row menu"
          anchor={{ x: 10, y: 10 }}
          items={[
            { label: "Open", run: onRun },
            { heading: "Copy" },
            { label: "Name", ariaLabel: "Copy name", run: () => {}, indent: true },
          ]}
          onClose={(reason) => {
            setOpen(false);
            restoreFocusOnClose(reason, () => row.current?.focus());
          }}
        />
      )}
      <button type="button">after</button>
    </>
  );
}

test("opens on its first item; arrows wrap, Home / End; Enter runs and gives the focus back", async () => {
  const onRun = vi.fn();
  render(<Row onRun={onRun} />);
  const row = screen.getByRole("button", { name: "row" });
  await userEvent.click(row);
  const open = screen.getByRole("menuitem", { name: "Open" });
  const name = screen.getByRole("menuitem", { name: "Copy name" });
  expect(open).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}");
  expect(name).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}");
  expect(open).toHaveFocus();
  await userEvent.keyboard("{ArrowUp}");
  expect(name).toHaveFocus();
  await userEvent.keyboard("{Home}{Enter}");
  expect(onRun).toHaveBeenCalledOnce();
  expect(screen.queryByRole("menu")).toBeNull();
  expect(row).toHaveFocus();
});

test("Escape, Tab and Shift+Tab close the menu and give the focus back to the row (#42)", async () => {
  render(<Row />);
  const row = screen.getByRole("button", { name: "row" });
  for (const key of ["{Escape}", "{Tab}", "{Shift>}{Tab}{/Shift}"]) {
    await userEvent.click(row);
    await userEvent.keyboard("{End}");
    await userEvent.keyboard(key);
    expect(screen.queryByRole("menu")).toBeNull();
    expect(row).toHaveFocus();
  }
});

test("the menu stays inside the window and scrolls when taller than it", () => {
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({ width: 200, height: 300 } as DOMRect);
  try {
    render(
      <ContextMenu
        label="m"
        anchor={{ x: window.innerWidth - 10, y: window.innerHeight - 10 }}
        items={[{ label: "a", run: () => {} }]}
        onClose={vi.fn()}
      />,
    );
    const menu = screen.getByRole("menu");
    expect(menu.style.left).toBe(`${window.innerWidth - 204}px`);
    expect(menu.style.top).toBe(`${window.innerHeight - 304}px`);
    expect(menu).toHaveClass("max-h-[calc(100vh-8px)]", "overflow-y-auto");
  } finally {
    vi.restoreAllMocks();
  }
});
