import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useMemo, useState } from "react";
import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import { RowWindowNav, useRowWindow } from "./RowWindow";

const S = strings.users;

/** A list of `count` items drawn `size` at a time; `count` can change (a new list). */
function Harness({ initial, size }: { initial: number; size: number }) {
  const [count, setCount] = useState(initial);
  const items = useMemo(() => Array.from({ length: count }, (_, i) => `item${i}`), [count]);
  const w = useRowWindow(items, size);
  return (
    <>
      <button type="button" className="outline-none focus-visible:focus-ring" onClick={() => setCount((c) => c + 1)}>
        grow
      </button>
      <ul>
        {items.slice(w.start, w.end).map((item) => (
          <li key={item}>{item}</li>
        ))}
      </ul>
      <RowWindowNav window={w} />
    </>
  );
}

const drawn = () => [...document.querySelectorAll("li")].map((li) => li.textContent);
const status = () => screen.queryByRole("status");

test("nothing is said or offered when every item is drawn", () => {
  render(<Harness initial={10} size={10} />);
  expect(drawn()).toHaveLength(10);
  expect(status()).toBeNull();
  expect(screen.queryByRole("button", { name: S.nextRows })).toBeNull();
});

test("a_live_window: Showing X to Y of N is a polite status; Previous and Next move a whole window and stay focusable at the ends", async () => {
  const user = userEvent.setup();
  render(<Harness initial={25} size={10} />);
  expect(drawn()).toEqual(Array.from({ length: 10 }, (_, i) => `item${i}`));
  // A status region (polite) that says which items are drawn, and changes with them.
  expect(status()).toHaveTextContent(S.rowsShown(1, 10, 25));
  const previous = screen.getByRole("button", { name: S.previousRows });
  const next = screen.getByRole("button", { name: S.nextRows });
  expect(previous).toHaveAttribute("aria-disabled", "true");
  expect(next).not.toHaveAttribute("aria-disabled");
  await user.click(previous);
  expect(status()).toHaveTextContent(S.rowsShown(1, 10, 25));
  await user.click(next);
  expect(status()).toHaveTextContent(S.rowsShown(11, 20, 25));
  expect(drawn()[0]).toBe("item10");
  await user.click(next);
  expect(status()).toHaveTextContent(S.rowsShown(21, 25, 25));
  expect(drawn()).toEqual(["item20", "item21", "item22", "item23", "item24"]);
  // At the end Next is off, still a focusable button; pressing it changes nothing.
  expect(next).toHaveAttribute("aria-disabled", "true");
  next.focus();
  await user.keyboard("{Enter}");
  expect(next).toHaveFocus();
  expect(status()).toHaveTextContent(S.rowsShown(21, 25, 25));
  await user.click(previous);
  expect(status()).toHaveTextContent(S.rowsShown(11, 20, 25));
});

test("a new list starts at its top again", async () => {
  const user = userEvent.setup();
  render(<Harness initial={25} size={10} />);
  await user.click(screen.getByRole("button", { name: S.nextRows }));
  expect(status()).toHaveTextContent(S.rowsShown(11, 20, 25));
  await user.click(screen.getByRole("button", { name: "grow" }));
  expect(status()).toHaveTextContent(S.rowsShown(1, 10, 26));
  expect(drawn()[0]).toBe("item0");
});
