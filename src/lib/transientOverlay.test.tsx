import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useRef, useState } from "react";
import { describe, expect, test } from "vitest";
import { MenuButton } from "../features/grid/MenuButton";
import { PagePopover } from "../features/grid/PagePopover";
import { useModalFocus } from "./useModalFocus";

function Dialog({ onClose }: { onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  return (
    <div ref={ref} role="dialog" aria-modal="true" aria-label="A dialog">
      <button type="button" autoFocus onClick={onClose}>
        Close dialog
      </button>
    </div>
  );
}

/** A toolbar with a menu button and a popover, and a button that opens a dialog (a shortcut stand-in). */
function Page() {
  const [dialog, setDialog] = useState(false);
  const [popover, setPopover] = useState(false);
  return (
    <>
      <MenuButton className="p-1" label="Columns" menuLabel="Columns menu" items={[{ label: "Id", onSelect: () => {} }]}>
        Columns
      </MenuButton>
      <div>
        <button type="button" aria-haspopup="dialog" aria-expanded={popover} onClick={() => setPopover(true)}>
          Page
        </button>
        {popover && (
          <PagePopover offset={0} limit={100} setting={100} onGo={() => true} onReset={() => true} onClose={() => setPopover(false)} />
        )}
      </div>
      <button type="button" onClick={() => setDialog(true)}>
        Open dialog
      </button>
      {dialog && <Dialog onClose={() => setDialog(false)} />}
    </>
  );
}

describe("a dialog opening closes the transient overlays (#743)", () => {
  test("a menu button's list closes; the focus comes back to its button", async () => {
    const user = userEvent.setup();
    render(<Page />);
    const button = screen.getByRole("button", { name: "Columns" });
    await user.click(button);
    expect(screen.getByRole("menu")).toBeInTheDocument();
    // The shortcut opens the dialog while the list holds the focus.
    screen.getByRole("button", { name: "Open dialog" }).click();
    expect(await screen.findByRole("dialog", { name: "A dialog" })).toBeInTheDocument();
    expect(screen.queryByRole("menu")).toBeNull();
    expect(screen.getByRole("button", { name: "Close dialog" })).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(button).toHaveFocus();
  });

  test("a popover closes; the focus comes back to its trigger", async () => {
    const user = userEvent.setup();
    render(<Page />);
    const trigger = screen.getByRole("button", { name: "Page" });
    await user.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    screen.getByRole("button", { name: "Open dialog" }).click();
    expect(await screen.findByRole("dialog", { name: "A dialog" })).toBeInTheDocument();
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    await user.keyboard("{Enter}");
    expect(trigger).toHaveFocus();
  });
});
