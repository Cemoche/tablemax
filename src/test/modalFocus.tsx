import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { expect } from "vitest";

const OPENER = "test opener";
/** The page's buttons draw the shared ring like any app control (focusRing.test scans this file). */
const ring = "outline-none focus-visible:focus-ring";

/**
 * Checks the focus handling every modal dialog shares (#42, `useModalFocus`): rendered
 * between two page buttons, from an opener that had the focus, Tab and Shift+Tab never
 * leave it, also after the focus fell to the body (a press on its background), and closing
 * it gives the focus back to the opener. `dialog` must take the focus itself when it opens.
 */
export async function expectModalFocus(dialog: ReactElement): Promise<void> {
  function Page({ open }: { open: boolean }) {
    return (
      <>
        <button type="button" className={ring}>
          {OPENER}
        </button>
        {open && dialog}
        <button type="button" className={ring}>
          test after
        </button>
      </>
    );
  }
  const { rerender, unmount } = render(<Page open={false} />);
  const opener = screen.getByRole("button", { name: OPENER });
  act(() => opener.focus());
  rerender(<Page open />);
  const boxes = document.querySelectorAll<HTMLElement>('[role="dialog"], [role="alertdialog"]');
  expect(boxes.length).toBeGreaterThan(0);
  const box = boxes[boxes.length - 1];
  const inside = () => expect(box).toContainElement(document.activeElement as HTMLElement);
  inside();

  for (let i = 0; i < 8; i++) {
    await userEvent.tab();
    inside();
  }
  for (let i = 0; i < 8; i++) {
    await userEvent.tab({ shift: true });
    inside();
  }
  act(() => (document.activeElement as HTMLElement).blur());
  await userEvent.tab();
  inside();
  act(() => (document.activeElement as HTMLElement).blur());
  await userEvent.tab({ shift: true });
  inside();

  rerender(<Page open={false} />);
  expect(opener).toHaveFocus();
  unmount();
}
