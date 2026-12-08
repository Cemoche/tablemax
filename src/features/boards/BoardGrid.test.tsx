import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { BoardGrid, DRAG_HANDLE_PROPS } from "./BoardGrid";
import type { Rect } from "./layout";

const S = strings.boardLayout;
const TITLES: Record<string, string> = { sales: "Sales", users: "Users", load: "Load" };

/** Sales and Users side by side, Load under Sales. */
const START: Rect[] = [
  { id: "sales", x: 0, y: 0, w: 4, h: 2 },
  { id: "users", x: 4, y: 0, w: 4, h: 2 },
  { id: "load", x: 0, y: 2, w: 4, h: 2 },
];

function Harness({ locked = false, onChange }: { locked?: boolean; onChange: (items: Rect[]) => void }) {
  const [items, setItems] = useState(START);
  return (
    <BoardGrid
      items={items}
      locked={locked}
      titleOf={(id) => TITLES[id]}
      renderItem={(id) => (
        <div>
          <div {...DRAG_HANDLE_PROPS}>
            <span>{TITLES[id]}</span>
            <button type="button" className="outline-none focus-visible:focus-ring">{`menu ${id}`}</button>
          </div>
          <p>{`body ${id}`}</p>
        </div>
      )}
      onChange={(next) => {
        onChange(next);
        setItems(next);
      }}
    />
  );
}

const at = (items: Rect[], id: string) => items.find((r) => r.id === id);
const lastLayout = (spy: ReturnType<typeof vi.fn>) => spy.mock.lastCall?.[0] as Rect[];
const handle = (title: string) => screen.getByText(title).closest("[data-drag-handle]") as HTMLElement;

beforeEach(() => {
  // A 1200 px wide grid: 100 px columns, 80 px rows.
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
    x: 0,
    y: 0,
    left: 0,
    top: 0,
    width: 1200,
    height: 320,
    right: 1200,
    bottom: 320,
    toJSON: () => ({}),
  } as DOMRect);
});

afterEach(() => {
  vi.restoreAllMocks();
});

test("arrow_keys_move_and_announce", async () => {
  const onChange = vi.fn();
  render(<Harness onChange={onChange} />);
  const move = screen.getByRole("button", { name: S.move("Sales") });
  expect(move).toHaveAccessibleDescription(S.moveHint);
  move.focus();

  await userEvent.keyboard("{ArrowRight}");
  expect(onChange).toHaveBeenCalledTimes(1);
  expect(at(lastLayout(onChange), "sales")).toEqual({ id: "sales", x: 1, y: 0, w: 4, h: 2 });
  // Users is pushed under Sales; the order of the items is kept.
  expect(at(lastLayout(onChange), "users")?.y).toBe(2);
  expect(lastLayout(onChange).map((r) => r.id)).toEqual(["sales", "users", "load"]);
  expect(screen.getByRole("status")).toHaveTextContent(S.position("Sales", 2, 1));
  // The button keeps the focus across the new layout.
  expect(move).toHaveFocus();

  await userEvent.keyboard("{ArrowLeft}{ArrowDown}");
  expect(at(lastLayout(onChange), "sales")).toMatchObject({ x: 0, y: 2 });
  expect(at(lastLayout(onChange), "load")).toMatchObject({ x: 0, y: 0 });
  expect(screen.getByRole("status")).toHaveTextContent(S.position("Sales", 1, 3));

  // Against the left edge: nothing changes, the place is said again.
  onChange.mockClear();
  await userEvent.keyboard("{ArrowLeft}");
  expect(onChange).not.toHaveBeenCalled();
  expect(screen.getByRole("status")).toHaveTextContent(S.position("Sales", 1, 3));
  // Modified arrows are left to the shortcuts (Alt+Left is Back).
  await userEvent.keyboard("{Alt>}{ArrowRight}{/Alt}{Control>}{ArrowRight}{/Control}{Shift>}{ArrowRight}{/Shift}");
  expect(onChange).not.toHaveBeenCalled();
});

test("arrow_keys_resize_and_announce", async () => {
  const onChange = vi.fn();
  render(<Harness onChange={onChange} />);
  const resize = screen.getByRole("button", { name: S.resize("Sales") });
  expect(resize).toHaveAccessibleDescription(S.resizeHint);
  resize.focus();

  await userEvent.keyboard("{ArrowDown}");
  expect(at(lastLayout(onChange), "sales")).toEqual({ id: "sales", x: 0, y: 0, w: 4, h: 3 });
  expect(at(lastLayout(onChange), "load")?.y).toBe(3);
  expect(screen.getByRole("status")).toHaveTextContent(S.size("Sales", 4, 3));

  await userEvent.keyboard("{ArrowRight}");
  expect(at(lastLayout(onChange), "sales")).toEqual({ id: "sales", x: 0, y: 0, w: 5, h: 3 });
  expect(at(lastLayout(onChange), "users")?.y).toBe(3);
  expect(screen.getByRole("status")).toHaveTextContent(S.size("Sales", 5, 3));
  expect(resize).toHaveFocus();

  // At the smallest size: nothing changes, the size is said again.
  await userEvent.keyboard("{ArrowLeft}{ArrowLeft}{ArrowLeft}{ArrowUp}");
  onChange.mockClear();
  await userEvent.keyboard("{ArrowLeft}{ArrowUp}");
  expect(onChange).not.toHaveBeenCalled();
  expect(screen.getByRole("status")).toHaveTextContent(S.size("Sales", 2, 2));
});

test("the move and resize buttons draw the shared focus ring", () => {
  render(<Harness onChange={vi.fn()} />);
  for (const name of [S.move("Sales"), S.resize("Sales")]) {
    const button = screen.getByRole("button", { name });
    expect(button.className).toContain("outline-none");
    expect(button.className).toMatch(/focus-visible:focus-ring/);
  }
});

test("locked_hides_handles", () => {
  const onChange = vi.fn();
  render(<Harness locked onChange={onChange} />);
  expect(screen.queryByRole("button", { name: S.move("Sales") })).toBeNull();
  expect(screen.queryByRole("button", { name: S.resize("Sales") })).toBeNull();
  expect(screen.getByText("body sales")).toBeInTheDocument();
  // No gesture either.
  fireEvent.pointerDown(handle("Sales"), { clientX: 50, clientY: 20, button: 0, pointerId: 1 });
  fireEvent.pointerMove(window, { clientX: 850, clientY: 20, pointerId: 1 });
  expect(document.querySelector("[data-drop-preview]")).toBeNull();
  fireEvent.pointerUp(window, { clientX: 850, clientY: 20, pointerId: 1 });
  expect(onChange).not.toHaveBeenCalled();
});

test("pointer_drag_snaps_to_cells", () => {
  const onChange = vi.fn();
  render(<Harness onChange={onChange} />);
  fireEvent.pointerDown(handle("Sales"), { clientX: 50, clientY: 20, button: 0, pointerId: 1 });
  for (const x of [60, 300, 700]) fireEvent.pointerMove(window, { clientX: x, clientY: 30, pointerId: 1 });
  // 760 px right and 30 px down: eight columns, same row.
  fireEvent.pointerMove(window, { clientX: 810, clientY: 50, pointerId: 1 });
  const preview = document.querySelector("[data-drop-preview]") as HTMLElement;
  expect(preview).not.toBeNull();
  expect(preview.style.left).toBe(`${(8 / 12) * 100}%`);
  expect(preview.style.top).toBe("0px");
  expect(onChange).not.toHaveBeenCalled();
  fireEvent.pointerUp(window, { clientX: 810, clientY: 50, pointerId: 1 });
  expect(onChange).toHaveBeenCalledTimes(1);
  expect(lastLayout(onChange)).toEqual([
    { id: "sales", x: 8, y: 0, w: 4, h: 2 },
    { id: "users", x: 4, y: 0, w: 4, h: 2 },
    { id: "load", x: 0, y: 0, w: 4, h: 2 },
  ]);
  expect(document.querySelector("[data-drop-preview]")).toBeNull();
  expect(screen.getByRole("status")).toHaveTextContent(S.position("Sales", 9, 1));
});

test("a press without a drag, on a control of the header or cancelled with Escape changes nothing", () => {
  const onChange = vi.fn();
  render(<Harness onChange={onChange} />);
  // A click on the header.
  fireEvent.pointerDown(handle("Users"), { clientX: 450, clientY: 20, button: 0, pointerId: 1 });
  fireEvent.pointerMove(window, { clientX: 452, clientY: 21, pointerId: 1 });
  fireEvent.pointerUp(window, { clientX: 452, clientY: 21, pointerId: 1 });
  // A press on the header's own button.
  fireEvent.pointerDown(screen.getByRole("button", { name: "menu users" }), { clientX: 700, clientY: 20, button: 0, pointerId: 1 });
  fireEvent.pointerMove(window, { clientX: 100, clientY: 300, pointerId: 1 });
  fireEvent.pointerUp(window, { clientX: 100, clientY: 300, pointerId: 1 });
  // The right button.
  fireEvent.pointerDown(handle("Users"), { clientX: 450, clientY: 20, button: 2, pointerId: 1 });
  fireEvent.pointerMove(window, { clientX: 100, clientY: 300, pointerId: 1 });
  fireEvent.pointerUp(window, { clientX: 100, clientY: 300, pointerId: 1 });
  // Escape in the middle of a drag.
  fireEvent.pointerDown(handle("Users"), { clientX: 450, clientY: 20, button: 0, pointerId: 1 });
  fireEvent.pointerMove(window, { clientX: 100, clientY: 300, pointerId: 1 });
  expect(document.querySelector("[data-drop-preview]")).not.toBeNull();
  fireEvent.keyDown(window, { key: "Escape" });
  expect(document.querySelector("[data-drop-preview]")).toBeNull();
  fireEvent.pointerUp(window, { clientX: 100, clientY: 300, pointerId: 1 });
  expect(onChange).not.toHaveBeenCalled();
});

test("pointer_resize_snaps_to_cells", () => {
  const onChange = vi.fn();
  render(<Harness onChange={onChange} />);
  const corner = screen.getByRole("button", { name: S.resize("Sales") });
  // From Sales' bottom-right corner (400, 160): 230 px right and 95 px down.
  fireEvent.pointerDown(corner, { clientX: 395, clientY: 155, button: 0, pointerId: 1 });
  fireEvent.pointerMove(window, { clientX: 500, clientY: 200, pointerId: 1 });
  fireEvent.pointerMove(window, { clientX: 625, clientY: 250, pointerId: 1 });
  const preview = document.querySelector("[data-drop-preview]") as HTMLElement;
  expect(preview.style.width).toBe(`${(6 / 12) * 100}%`);
  expect(preview.style.height).toBe("240px");
  fireEvent.pointerUp(window, { clientX: 625, clientY: 250, pointerId: 1 });
  expect(onChange).toHaveBeenCalledTimes(1);
  const out = lastLayout(onChange);
  expect(at(out, "sales")).toEqual({ id: "sales", x: 0, y: 0, w: 6, h: 3 });
  // Users and Load were in the way: pushed down, nothing overlaps.
  expect(at(out, "users")).toEqual({ id: "users", x: 4, y: 3, w: 4, h: 2 });
  expect(at(out, "load")).toEqual({ id: "load", x: 0, y: 3, w: 4, h: 2 });
  expect(screen.getByRole("status")).toHaveTextContent(S.size("Sales", 6, 3));
  // Never smaller than the minimum.
  onChange.mockClear();
  fireEvent.pointerDown(corner, { clientX: 595, clientY: 235, button: 0, pointerId: 1 });
  fireEvent.pointerMove(window, { clientX: -400, clientY: -400, pointerId: 1 });
  fireEvent.pointerUp(window, { clientX: -400, clientY: -400, pointerId: 1 });
  expect(at(lastLayout(onChange), "sales")).toMatchObject({ w: 2, h: 2 });
});

test("an unmount in the middle of a drag drops the gesture", () => {
  const onChange = vi.fn();
  const view = render(<Harness onChange={onChange} />);
  fireEvent.pointerDown(handle("Sales"), { clientX: 50, clientY: 20, button: 0, pointerId: 1 });
  fireEvent.pointerMove(window, { clientX: 850, clientY: 20, pointerId: 1 });
  view.unmount();
  act(() => {
    fireEvent.pointerUp(window, { clientX: 850, clientY: 20, pointerId: 1 });
  });
  expect(onChange).not.toHaveBeenCalled();
  expect(document.body.style.cursor).toBe("");
});
