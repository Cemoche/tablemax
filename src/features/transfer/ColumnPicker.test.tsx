import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { expect, test } from "vitest";
import { formatShortcut } from "../../lib/platform";
import { strings } from "../../lib/strings";
import { type ColumnChoice, ColumnPicker } from "./ColumnPicker";

const S = strings.transfer.export;

let latest: ColumnChoice[] = [];
function Host({ start }: { start: ColumnChoice[] }) {
  const [value, setValue] = useState(start);
  latest = value;
  return <ColumnPicker value={value} onChange={setValue} />;
}
const names = () => latest.filter((c) => c.checked).map((c) => c.name);
const order = () => latest.map((c) => c.name);

test("toggle_all_none_and_reorder", async () => {
  const user = userEvent.setup();
  render(
    <Host
      start={[
        { name: "id", checked: true },
        { name: "total", checked: false },
        { name: "odd‮name", checked: true },
      ]}
    />,
  );
  // Names are data: hidden characters written out.
  const odd = screen.getByRole("checkbox", { name: "odd\\xe2\\x80\\xaename" });
  expect(odd).toBeChecked();
  expect(screen.getByRole("checkbox", { name: "total" })).not.toBeChecked();

  await user.click(screen.getByRole("checkbox", { name: "total" }));
  expect(names()).toEqual(["id", "total", "odd‮name"]);
  await user.click(screen.getByRole("button", { name: S.selectNone }));
  expect(names()).toEqual([]);
  await user.click(screen.getByRole("button", { name: S.selectAll }));
  expect(names()).toEqual(["id", "total", "odd‮name"]);

  // Keyboard: Alt+Up / Alt+Down move the focused column, the focus follows it.
  screen.getByRole("checkbox", { name: "id" }).focus();
  await user.keyboard("{Alt>}{ArrowDown}{/Alt}");
  expect(order()).toEqual(["total", "id", "odd‮name"]);
  expect(screen.getByRole("checkbox", { name: "id" })).toHaveFocus();
  await user.keyboard("{Alt>}{ArrowDown}{/Alt}{Alt>}{ArrowDown}{/Alt}");
  expect(order()).toEqual(["total", "odd‮name", "id"]);
  await user.keyboard("{Alt>}{ArrowUp}{/Alt}");
  expect(order()).toEqual(["total", "id", "odd‮name"]);
  // A move keeps what is checked.
  expect(names()).toEqual(["total", "id", "odd‮name"]);

  // The mouse: each row's move buttons (out of the Tab order, the keys do it from the box).
  const up = screen.getByRole("button", { name: S.moveUp("odd\\xe2\\x80\\xaename") });
  expect(up).toHaveAttribute("tabindex", "-1");
  await user.click(up);
  expect(order()).toEqual(["total", "odd‮name", "id"]);
  // The first row cannot go up, the last cannot go down.
  expect(screen.getByRole("button", { name: S.moveUp("total") })).toHaveAttribute("aria-disabled", "true");
  await user.click(screen.getByRole("button", { name: S.moveDown("id") }));
  expect(order()).toEqual(["total", "odd‮name", "id"]);
});

test("the hint describes the list, and a move is announced politely", async () => {
  const user = userEvent.setup();
  render(
    <Host
      start={[
        { name: "id", checked: true },
        { name: "total", checked: true },
      ]}
    />,
  );
  const hint = screen.getByText(S.columnsHint(formatShortcut("Alt+ArrowUp"), formatShortcut("Alt+ArrowDown")));
  expect(screen.getByRole("list")).toHaveAttribute("aria-describedby", hint.id);
  await user.click(screen.getByRole("checkbox", { name: "id" }));
  await user.keyboard("{Alt>}{ArrowDown}{/Alt}");
  expect(screen.getByRole("status")).toHaveTextContent(S.moved("id", 2, 2));
});
