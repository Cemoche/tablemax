import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { MenuButton } from "./MenuButton";

const setup = () => {
  const pick = vi.fn();
  render(
    <>
      <MenuButton
        label="Mode"
        menuLabel="Modes"
        className="outline-none focus-visible:focus-ring"
        items={[
          { label: "One", checked: false, onSelect: vi.fn() },
          { label: "Two", checked: true, onSelect: pick },
          { label: "Three", checked: false, onSelect: vi.fn() },
        ]}
      >
        M
      </MenuButton>
      <button type="button">after</button>
    </>,
  );
  return { pick, button: screen.getByRole("button", { name: "Mode" }) };
};

test("opens on the checked item; arrows wrap, Home / End; Enter chooses and gives the focus back", async () => {
  const { pick, button } = setup();
  await userEvent.click(button);
  const item = (name: string) => screen.getByRole("menuitemradio", { name });
  expect(item("Two")).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}{ArrowDown}");
  expect(item("One")).toHaveFocus();
  await userEvent.keyboard("{ArrowUp}");
  expect(item("Three")).toHaveFocus();
  await userEvent.keyboard("{Home}");
  expect(item("One")).toHaveFocus();
  await userEvent.keyboard("{End}{ArrowUp}{Enter}");
  expect(pick).toHaveBeenCalledOnce();
  expect(screen.queryByRole("menu")).toBeNull();
  expect(button).toHaveFocus();
});

test("Escape, Tab and Shift+Tab close the menu and give the focus back to the button (#42)", async () => {
  const { button } = setup();
  for (const key of ["{Escape}", "{Tab}", "{Shift>}{Tab}{/Shift}"]) {
    await userEvent.click(button);
    expect(screen.getByRole("menu", { name: "Modes" })).toBeInTheDocument();
    await userEvent.keyboard(key);
    expect(screen.queryByRole("menu")).toBeNull();
    expect(button).toHaveFocus();
  }
});

test("an off item stays in the menu with its reason, takes the focus, and cannot be chosen", async () => {
  const refresh = vi.fn();
  render(
    <MenuButton
      label="Actions"
      menuLabel="Actions"
      className="outline-none focus-visible:focus-ring"
      items={[
        { label: "Refresh", off: "The board is paused", onSelect: refresh },
        { label: "Edit", onSelect: vi.fn() },
      ]}
    >
      A
    </MenuButton>,
  );
  await userEvent.click(screen.getByRole("button", { name: "Actions" }));
  const item = screen.getByRole("menuitem", { name: "Refresh" });
  expect(item).toHaveFocus();
  expect(item).toHaveAttribute("aria-disabled", "true");
  expect(item).toHaveAttribute("data-tooltip", "The board is paused");
  expect(item).not.toBeDisabled();
  await userEvent.click(item);
  await userEvent.keyboard("{Enter}");
  expect(refresh).not.toHaveBeenCalled();
  // The menu did not close on it; the other item is as before.
  expect(screen.getByRole("menu", { name: "Actions" })).toBeInTheDocument();
  expect(screen.getByRole("menuitem", { name: "Edit" })).not.toHaveAttribute("aria-disabled");
});
