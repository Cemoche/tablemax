import { render, screen } from "@testing-library/react";
import { expect, test } from "vitest";
import { menuItems, moveMenuFocus } from "./menuFocus";

const setup = () => {
  render(
    <div role="menu" data-testid="menu">
      <button type="button" role="menuitem">
        a
      </button>
      <button type="button" role="menuitem" disabled>
        off
      </button>
      <button type="button" role="menuitemradio" aria-checked="false">
        b
      </button>
      <div role="separator" />
      <button type="button" role="menuitemcheckbox" aria-checked="true">
        c
      </button>
    </div>,
  );
  return menuItems(screen.getByTestId("menu"));
};
const key = (k: string, mods: { ctrlKey?: boolean; altKey?: boolean; metaKey?: boolean } = {}) => ({ key: k, ...mods });

test("menuItems lists the enabled items of every menu item role, in order", () => {
  expect(setup().map((el) => el.textContent)).toEqual(["a", "b", "c"]);
  expect(menuItems(null)).toEqual([]);
});

test("arrows move and wrap, Home and End go to the ends", () => {
  const items = setup();
  const [a, b, c] = items;
  expect(moveMenuFocus(key("ArrowDown"), items)).toBe(true);
  expect(a).toHaveFocus();
  moveMenuFocus(key("ArrowDown"), items);
  expect(b).toHaveFocus();
  moveMenuFocus(key("End"), items);
  expect(c).toHaveFocus();
  moveMenuFocus(key("ArrowDown"), items);
  expect(a).toHaveFocus();
  moveMenuFocus(key("ArrowUp"), items);
  expect(c).toHaveFocus();
  moveMenuFocus(key("Home"), items);
  expect(a).toHaveFocus();
});

test("from outside the menu, ArrowUp goes to the last item", () => {
  const items = setup();
  moveMenuFocus(key("ArrowUp"), items);
  expect(items[2]).toHaveFocus();
});

test("other keys, modified keys and an empty menu are not handled", () => {
  const items = setup();
  items[0].focus();
  expect(moveMenuFocus(key("Enter"), items)).toBe(false);
  expect(moveMenuFocus(key("Tab"), items)).toBe(false);
  expect(moveMenuFocus(key("ArrowDown", { ctrlKey: true }), items)).toBe(false);
  expect(moveMenuFocus(key("End", { altKey: true }), items)).toBe(false);
  expect(moveMenuFocus(key("Home", { metaKey: true }), items)).toBe(false);
  expect(items[0]).toHaveFocus();
  expect(moveMenuFocus(key("ArrowDown"), [])).toBe(false);
});
