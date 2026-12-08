import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { expect, test, vi } from "vitest";
import { ConfirmDialog, NameDialog } from "./Dialogs";

/** A page with a button behind the dialog that opens it, like the SQL tab's Save. */
function Page({ busy = false, onSubmit = () => {} }: { busy?: boolean; onSubmit?: (name: string) => void }) {
  const [open, setOpen] = useState<"name" | "confirm" | null>(null);
  return (
    <>
      <button type="button" onClick={() => setOpen("name")}>
        open name
      </button>
      <button type="button" onClick={() => setOpen("confirm")}>
        open confirm
      </button>
      {open === "name" && (
        <NameDialog
          title="Save query"
          label="Name"
          confirm="Save"
          cancel="Cancel"
          busy={busy}
          onSubmit={onSubmit}
          onCancel={() => setOpen(null)}
        />
      )}
      {open === "confirm" && (
        <ConfirmDialog
          title="Delete?"
          body="It goes."
          confirm="Delete"
          cancel="Cancel"
          onConfirm={() => setOpen(null)}
          onCancel={() => setOpen(null)}
        />
      )}
      <button type="button">after</button>
    </>
  );
}

test("closing a dialog (Cancel, Escape, confirm) gives the focus back to its opener", async () => {
  render(<Page />);
  const openName = screen.getByRole("button", { name: "open name" });
  await userEvent.click(openName);
  expect(screen.getByRole("textbox", { name: "Name" })).toHaveFocus();
  await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(openName).toHaveFocus();

  await userEvent.keyboard("{Enter}");
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(openName).toHaveFocus();

  const openConfirm = screen.getByRole("button", { name: "open confirm" });
  await userEvent.click(openConfirm);
  expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();
  await userEvent.click(screen.getByRole("button", { name: "Delete" }));
  expect(openConfirm).toHaveFocus();
});

test("Tab and Shift+Tab stay in the dialog, even after the focus fell to the body", async () => {
  render(<Page />);
  await userEvent.click(screen.getByRole("button", { name: "open confirm" }));
  const cancel = screen.getByRole("button", { name: "Cancel" });
  const del = screen.getByRole("button", { name: "Delete" });
  await userEvent.tab();
  expect(del).toHaveFocus();
  await userEvent.tab();
  expect(cancel).toHaveFocus();
  await userEvent.click(screen.getByRole("alertdialog"));
  (document.activeElement as HTMLElement).blur();
  await userEvent.tab();
  expect(cancel).toHaveFocus();
  (document.activeElement as HTMLElement).blur();
  // The safe default (Cancel), never the destructive button first.
  await userEvent.tab({ shift: true });
  expect(cancel).toHaveFocus();
});

test("a busy NameDialog does not submit again (Enter or its button)", async () => {
  const onSubmit = vi.fn();
  const { rerender } = render(<Page onSubmit={onSubmit} />);
  await userEvent.click(screen.getByRole("button", { name: "open name" }));
  await userEvent.keyboard("report");
  rerender(<Page busy onSubmit={onSubmit} />);
  expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  await userEvent.keyboard("{Enter}");
  expect(onSubmit).not.toHaveBeenCalled();
  rerender(<Page onSubmit={onSubmit} />);
  await userEvent.keyboard("{Enter}");
  expect(onSubmit).toHaveBeenCalledExactlyOnceWith("report");
});
