import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useRef, useState } from "react";
import { expect, test, vi } from "vitest";
import { useModalFocus } from "../../lib/useModalFocus";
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
          onClose={(reason, pressed) => {
            setOpen(false);
            restoreFocusOnClose(reason, () => row.current?.focus(), pressed);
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

/** A press as WebKit on macOS delivers it on a button: the events, and no focus change. */
const pressLikeWebKit = (el: Element) => {
  fireEvent.mouseDown(el);
  fireEvent.mouseUp(el);
  fireEvent.click(el);
};
const settle = () => act(() => new Promise((r) => setTimeout(r, 20)));

test("outside_press_focus_follows_the_pressed_control: a button WebKit leaves unfocused takes the focus, not the row (#158)", async () => {
  render(<Row />);
  const row = screen.getByRole("button", { name: "row" });
  const after = screen.getByRole("button", { name: "after" });
  await userEvent.click(row);
  expect(screen.getByRole("menuitem", { name: "Open" })).toHaveFocus();
  const focused: string[] = [];
  row.addEventListener("focus", () => focused.push("row"));
  after.addEventListener("focus", () => focused.push("after"));
  pressLikeWebKit(after);
  expect(screen.queryByRole("menu")).toBeNull();
  await settle();
  // The pressed control has the focus, and the row never took it on the way.
  expect(after).toHaveFocus();
  expect(focused).toEqual(["after"]);
});

test("an outside press inside a control focuses the control (its icon was pressed)", async () => {
  render(
    <>
      <Row />
      <button type="button" aria-label="with icon">
        <svg data-testid="glyph" />
      </button>
    </>,
  );
  await userEvent.click(screen.getByRole("button", { name: "row" }));
  pressLikeWebKit(screen.getByTestId("glyph"));
  await settle();
  expect(screen.getByRole("button", { name: "with icon" })).toHaveFocus();
});

test("an outside press on a control that cannot take the focus gives it back to the row", async () => {
  render(
    <>
      <Row />
      <button type="button" disabled>
        off
      </button>
    </>,
  );
  const row = screen.getByRole("button", { name: "row" });
  await userEvent.click(row);
  pressLikeWebKit(screen.getByRole("button", { name: "off" }));
  await settle();
  expect(row).toHaveFocus();
});

test("an outside press on a control removed by its own press gives the focus back to the row", async () => {
  function Vanishing() {
    const [shown, setShown] = useState(true);
    return shown ? (
      <button type="button" onMouseDown={() => setShown(false)}>
        gone
      </button>
    ) : null;
  }
  render(
    <>
      <Row />
      <Vanishing />
    </>,
  );
  const row = screen.getByRole("button", { name: "row" });
  await userEvent.click(row);
  fireEvent.mouseDown(screen.getByRole("button", { name: "gone" }));
  await settle();
  expect(row).toHaveFocus();
});

test("a control that took the focus itself keeps it: the pressed control is not forced over it", async () => {
  // The press on "opens a field" moves the focus to a field (as a button opening a popover
  // does on click): the menu must not pull it back to the pressed button.
  function Opener() {
    const field = useRef<HTMLInputElement>(null);
    return (
      <>
        <button type="button" onMouseDown={() => field.current?.focus()}>
          opens a field
        </button>
        <input ref={field} aria-label="field" />
      </>
    );
  }
  render(
    <>
      <Row />
      <Opener />
    </>,
  );
  await userEvent.click(screen.getByRole("button", { name: "row" }));
  fireEvent.mouseDown(screen.getByRole("button", { name: "opens a field" }));
  await settle();
  expect(screen.getByRole("textbox", { name: "field" })).toHaveFocus();
});

test("a control that refuses the focus (its press prevents the default) is not focused: back to the row", async () => {
  render(
    <>
      <Row />
      <button type="button" onMouseDown={(e) => e.preventDefault()}>
        keeps the focus away
      </button>
    </>,
  );
  const row = screen.getByRole("button", { name: "row" });
  await userEvent.click(row);
  pressLikeWebKit(screen.getByRole("button", { name: "keeps the focus away" }));
  await settle();
  expect(row).toHaveFocus();
});

test("a dialog opened over the menu keeps the focus: a press on one of its buttons gives nothing back to the row", async () => {
  function Dialog() {
    const ref = useRef<HTMLDivElement>(null);
    useModalFocus(ref);
    return (
      <div ref={ref} role="dialog" aria-modal="true" aria-label="dialog">
        <button type="button" autoFocus>
          ok
        </button>
        <button type="button">other</button>
      </div>
    );
  }
  render(<Row />);
  const row = screen.getByRole("button", { name: "row" });
  await userEvent.click(row);
  expect(screen.getByRole("menuitem", { name: "Open" })).toHaveFocus();
  // A modal opens while the menu is still up (a shortcut, an answer from the backend).
  render(<Dialog />);
  const dialog = screen.getByRole("dialog", { name: "dialog" });
  expect(screen.getByRole("button", { name: "ok" })).toHaveFocus();
  const focused: string[] = [];
  row.addEventListener("focus", () => focused.push("row"));
  // WebKit on macOS: the pressed button takes no focus. The dialog already holds it, so the
  // closing menu has nothing to hand over, to the row or to the pressed button.
  pressLikeWebKit(screen.getByRole("button", { name: "other" }));
  await settle();
  expect(screen.queryByRole("menu")).toBeNull();
  expect(dialog).toContainElement(document.activeElement as HTMLElement);
  expect(screen.getByRole("button", { name: "ok" })).toHaveFocus();
  expect(focused).toEqual([]);
});

test("restoreFocusOnClose: only an outside press follows a pressed control", async () => {
  render(
    <>
      <button type="button">opener</button>
      <button type="button">pressed</button>
    </>,
  );
  const opener = screen.getByRole("button", { name: "opener" });
  const pressed = screen.getByRole("button", { name: "pressed" });
  // Escape, Tab and an item give the focus back at once, whatever was pressed before.
  for (const reason of ["escape", "tab", "item"] as const) {
    (document.activeElement as HTMLElement | null)?.blur();
    restoreFocusOnClose(reason, () => opener.focus(), pressed);
    expect(opener).toHaveFocus();
  }
  // An outside close without a press (the lists reloaded under the menu): back to the opener.
  (document.activeElement as HTMLElement).blur();
  restoreFocusOnClose("outside", () => opener.focus());
  await settle();
  expect(opener).toHaveFocus();
  // A press on what takes no focus at all (the page's background): back to the opener too.
  (document.activeElement as HTMLElement).blur();
  restoreFocusOnClose("outside", () => opener.focus(), document.body);
  await settle();
  expect(opener).toHaveFocus();
});
