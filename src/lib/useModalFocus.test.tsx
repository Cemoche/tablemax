import { useRef } from "react";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { onModalOpen, tabStops, useFocusTrap, useModalFocus } from "./useModalFocus";

function Dialog({ name, children }: { name: string; children?: React.ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  return (
    <div ref={ref} role="dialog" aria-modal="true" aria-label={name}>
      {children ?? (
        <>
          <button type="button" autoFocus>
            first
          </button>
          <button type="button">last</button>
        </>
      )}
    </div>
  );
}

function Page({ open, children }: { open: boolean; children?: React.ReactNode }) {
  return (
    <>
      <button type="button">behind</button>
      {open && <Dialog name="d">{children}</Dialog>}
      <button type="button">after</button>
    </>
  );
}

test("Tab and Shift+Tab wrap inside the dialog", async () => {
  render(<Page open />);
  const first = screen.getByRole("button", { name: "first" });
  const last = screen.getByRole("button", { name: "last" });
  expect(first).toHaveFocus();
  await userEvent.tab();
  expect(last).toHaveFocus();
  await userEvent.tab();
  expect(first).toHaveFocus();
  await userEvent.tab({ shift: true });
  expect(last).toHaveFocus();
});

test("after a click on the background (focus on body), Tab and Shift+Tab enter at the element the dialog focused first", async () => {
  render(<Page open />);
  const first = screen.getByRole("button", { name: "first" });
  await userEvent.tab();
  (document.activeElement as HTMLElement).blur();
  expect(document.body).toHaveFocus();
  await userEvent.tab();
  expect(first).toHaveFocus();
  (document.activeElement as HTMLElement).blur();
  // Never the last button first (a destructive one sits there): the dialog's own default.
  await userEvent.tab({ shift: true });
  expect(first).toHaveFocus();
});

test("a dialog that focused nothing on open is entered at its last stop going back; that stop becomes its default", async () => {
  function Bare() {
    const ref = useRef<HTMLDivElement>(null);
    useModalFocus(ref);
    return (
      <div ref={ref} role="dialog" aria-modal="true" aria-label="bare">
        <button type="button">one</button>
        <button type="button">two</button>
      </div>
    );
  }
  render(<Bare />);
  await userEvent.tab({ shift: true });
  expect(screen.getByRole("button", { name: "two" })).toHaveFocus();
  (document.activeElement as HTMLElement).blur();
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "two" })).toHaveFocus();
});

test("a dialog with no stop keeps the focus on itself, never behind it", async () => {
  render(
    <Page open>
      <p>Saving…</p>
    </Page>,
  );
  const dialog = screen.getByRole("dialog");
  await userEvent.tab();
  expect(dialog).toHaveFocus();
  expect(dialog).toHaveAttribute("tabindex", "-1");
  await userEvent.tab({ shift: true });
  expect(dialog).toHaveFocus();
});

test("focus left behind the dialog is brought back by Tab", async () => {
  render(<Page open />);
  screen.getByRole("button", { name: "behind" }).focus();
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "first" })).toHaveFocus();
});

test("skips disabled, hidden and tabindex=-1 controls; a radio group is one stop (its checked radio)", async () => {
  render(
    <Page open>
      <input aria-label="name" autoFocus />
      <button type="button" disabled>
        off
      </button>
      <button type="button" tabIndex={-1}>
        roving
      </button>
      <div hidden>
        <button type="button">hidden</button>
      </div>
      <input type="radio" name="t" aria-label="r1" />
      <input type="radio" name="t" aria-label="r2" defaultChecked />
      <input type="radio" name="t" aria-label="r3" />
      <button type="button" aria-disabled="true">
        soft off
      </button>
    </Page>,
  );
  const dialog = screen.getByRole("dialog");
  expect(tabStops(dialog).map((el) => el.getAttribute("aria-label") ?? el.textContent)).toEqual([
    "name",
    "r2",
    "soft off",
  ]);
  await userEvent.tab();
  expect(screen.getByRole("radio", { name: "r2" })).toHaveFocus();
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "soft off" })).toHaveFocus();
  await userEvent.tab();
  expect(screen.getByRole("textbox", { name: "name" })).toHaveFocus();
});

test("from a focused element that is not a stop, Tab goes to the next stop after it", async () => {
  render(
    <Page open>
      <button type="button">a</button>
      <pre tabIndex={-1} data-testid="body" />
      <button type="button">b</button>
    </Page>,
  );
  screen.getByTestId("body").focus();
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "b" })).toHaveFocus();
  screen.getByTestId("body").focus();
  await userEvent.tab({ shift: true });
  expect(screen.getByRole("button", { name: "a" })).toHaveFocus();
});

test("only the topmost dialog traps Tab; closing it gives the focus back to the dialog under it", async () => {
  function Stack({ top }: { top: boolean }) {
    return (
      <>
        <Dialog name="under">
          <button type="button" autoFocus>
            u1
          </button>
          <button type="button">u2</button>
        </Dialog>
        {top && (
          <Dialog name="over">
            <button type="button" autoFocus>
              o1
            </button>
            <button type="button">o2</button>
          </Dialog>
        )}
      </>
    );
  }
  const { rerender } = render(<Stack top={false} />);
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "u2" })).toHaveFocus();
  rerender(<Stack top />);
  expect(screen.getByRole("button", { name: "o1" })).toHaveFocus();
  await userEvent.tab();
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "o1" })).toHaveFocus();
  rerender(<Stack top={false} />);
  expect(screen.getByRole("button", { name: "u2" })).toHaveFocus();
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "u1" })).toHaveFocus();
});

test("closing a dialog under another one never gives the focus behind the one still open", async () => {
  function Two({ a, b }: { a: boolean; b: boolean }) {
    return (
      <>
        <button type="button">opener of a</button>
        {a && <Dialog name="a" />}
        {b && (
          <Dialog name="b">
            <button type="button" autoFocus>
              b default
            </button>
            <button type="button">b other</button>
          </Dialog>
        )}
      </>
    );
  }
  const { rerender } = render(<Two a={false} b={false} />);
  screen.getByRole("button", { name: "opener of a" }).focus();
  rerender(<Two a b={false} />);
  rerender(<Two a b />);
  expect(screen.getByRole("button", { name: "b default" })).toHaveFocus();
  // A press on b's background, then a closes (its own timer, a store change…).
  (document.activeElement as HTMLElement).blur();
  rerender(<Two a={false} b />);
  expect(screen.getByRole("button", { name: "b default" })).toHaveFocus();
});

test("an opener that is gone gives way to the dialog still open, else to the caller's fallback", async () => {
  function WithFallback() {
    const ref = useRef<HTMLDivElement>(null);
    useModalFocus(ref, () => document.getElementById("fallback"));
    return (
      <div ref={ref} role="dialog" aria-modal="true" aria-label="ask">
        <button type="button" autoFocus>
          cancel
        </button>
      </div>
    );
  }
  function App({ opener, ask, under }: { opener: boolean; ask: boolean; under: boolean }) {
    return (
      <>
        {opener && <input aria-label="palette field" />}
        <button type="button" id="fallback">
          form field
        </button>
        {under && (
          <Dialog name="under">
            <button type="button" autoFocus>
              under default
            </button>
          </Dialog>
        )}
        {ask && <WithFallback />}
      </>
    );
  }
  const { rerender } = render(<App opener ask={false} under={false} />);
  screen.getByRole("textbox", { name: "palette field" }).focus();
  // The palette closes in the same commit that opens the question.
  rerender(<App opener={false} ask under={false} />);
  rerender(<App opener={false} ask={false} under={false} />);
  expect(screen.getByRole("button", { name: "form field" })).toHaveFocus();

  rerender(<App opener under ask={false} />);
  screen.getByRole("textbox", { name: "palette field" }).focus();
  rerender(<App opener={false} under ask />);
  rerender(<App opener={false} under ask={false} />);
  expect(screen.getByRole("button", { name: "under default" })).toHaveFocus();
});

test("closing the dialog gives the focus back to its opener", async () => {
  const { rerender } = render(<Page open={false} />);
  screen.getByRole("button", { name: "behind" }).focus();
  rerender(<Page open />);
  expect(screen.getByRole("button", { name: "first" })).toHaveFocus();
  rerender(<Page open={false} />);
  expect(screen.getByRole("button", { name: "behind" })).toHaveFocus();
});

test("once the dialog is gone, Tab moves on normally", async () => {
  const { rerender } = render(<Page open />);
  rerender(<Page open={false} />);
  screen.getByRole("button", { name: "behind" }).focus();
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "after" })).toHaveFocus();
});

test("Tab with Ctrl, Alt or Meta is left alone (Ctrl+Tab is the tab switcher's)", async () => {
  render(<Page open />);
  const prevented: boolean[] = [];
  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Tab") prevented.push(e.defaultPrevented);
  };
  window.addEventListener("keydown", onKey);
  try {
    await userEvent.keyboard("{Control>}{Tab}{/Control}{Alt>}{Tab}{/Alt}{Meta>}{Tab}{/Meta}{Tab}");
    expect(prevented).toEqual([false, false, false, true]);
  } finally {
    window.removeEventListener("keydown", onKey);
  }
});

test("an inactive trap does nothing; a trap that becomes active tells the modal listeners", async () => {
  const opened = vi.fn();
  const stop = onModalOpen(opened);
  function Palette({ open }: { open: boolean }) {
    const ref = useRef<HTMLDivElement>(null);
    useFocusTrap(ref, open);
    return (
      <div ref={ref}>
        <input aria-label="search" />
      </div>
    );
  }
  try {
    const { rerender } = render(
      <>
        <Palette open={false} />
        <button type="button">next</button>
      </>,
    );
    expect(opened).not.toHaveBeenCalled();
    screen.getByRole("textbox", { name: "search" }).focus();
    await userEvent.tab();
    expect(screen.getByRole("button", { name: "next" })).toHaveFocus();
    rerender(
      <>
        <Palette open />
        <button type="button">next</button>
      </>,
    );
    expect(opened).toHaveBeenCalledOnce();
    screen.getByRole("textbox", { name: "search" }).focus();
    await userEvent.tab();
    expect(screen.getByRole("textbox", { name: "search" })).toHaveFocus();
  } finally {
    stop();
  }
});
