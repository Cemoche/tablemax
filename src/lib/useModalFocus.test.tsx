import { StrictMode, useRef, useState } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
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

// Escape: the topmost open modal owns it (#426).
function EscDialog({ name, onEscape, children }: { name: string; onEscape: () => void; children?: React.ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref, undefined, onEscape);
  return (
    <div ref={ref} role="dialog" aria-modal="true" aria-label={name}>
      <button type="button" autoFocus>
        {name} button
      </button>
      {children}
    </div>
  );
}

function Stack({ onLow, onTop, top = true }: { onLow: () => void; onTop: () => void; top?: boolean }) {
  return (
    <>
      <EscDialog name="low" onEscape={onLow} />
      {top && <EscDialog name="top" onEscape={onTop} />}
    </>
  );
}

test("Escape with two stacked modals closes only the topmost, focus inside it", async () => {
  const low = vi.fn();
  const top = vi.fn();
  render(<Stack onLow={low} onTop={top} />);
  expect(screen.getByRole("button", { name: "top button" })).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  expect(top).toHaveBeenCalledOnce();
  expect(low).not.toHaveBeenCalled();
});

test("Escape with the focus on the body still reaches the topmost modal only", () => {
  const low = vi.fn();
  const top = vi.fn();
  render(<Stack onLow={low} onTop={top} />);
  (document.activeElement as HTMLElement).blur();
  expect(document.body).toHaveFocus();
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(top).toHaveBeenCalledOnce();
  expect(low).not.toHaveBeenCalled();
});

test("once the top modal is gone, the next Escape closes the one below", () => {
  const low = vi.fn();
  const top = vi.fn();
  const { rerender } = render(<Stack onLow={low} onTop={top} />);
  fireEvent.keyDown(document.body, { key: "Escape" });
  rerender(<Stack onLow={low} onTop={top} top={false} />);
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(top).toHaveBeenCalledOnce();
  expect(low).toHaveBeenCalledOnce();
});

test("a lone modal closes on Escape, once per press (a held key's repeats are consumed)", () => {
  const only = vi.fn();
  render(<EscDialog name="only" onEscape={only} />);
  fireEvent.keyDown(document.body, { key: "Escape" });
  fireEvent.keyDown(document.body, { key: "Escape", repeat: true });
  expect(only).toHaveBeenCalledOnce();
});

test("a modal that refuses to close still consumes the press: the one below stays open", () => {
  const low = vi.fn();
  const busy = vi.fn(); // busy: its handler does nothing
  render(<Stack onLow={low} onTop={busy} />);
  const ev = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
  document.body.dispatchEvent(ev);
  expect(busy).toHaveBeenCalledOnce();
  expect(low).not.toHaveBeenCalled();
  expect(ev.defaultPrevented).toBe(true);
});

test("a popover or menu inside the modal keeps its own Escape: it closes first, the modal stays", async () => {
  const modal = vi.fn();
  function WithMenu() {
    const [open, setOpen] = useState(true);
    return (
      <EscDialog name="m" onEscape={modal}>
        {open && (
          <div
            role="menu"
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                e.stopPropagation();
                setOpen(false);
              }
            }}
          >
            <button type="button" role="menuitem">
              item
            </button>
          </div>
        )}
      </EscDialog>
    );
  }
  render(<WithMenu />);
  screen.getByRole("menuitem").focus();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("menu")).toBeNull();
  expect(modal).not.toHaveBeenCalled();
  await userEvent.keyboard("{Escape}");
  expect(modal).toHaveBeenCalledOnce();
});

test("an Escape already taken (defaultPrevented) is not the modal's", () => {
  const modal = vi.fn();
  render(
    <EscDialog name="m" onEscape={modal}>
      <input aria-label="field" onKeyDown={(e) => e.preventDefault()} />
    </EscDialog>,
  );
  fireEvent.keyDown(screen.getByRole("textbox", { name: "field" }), { key: "Escape" });
  expect(modal).not.toHaveBeenCalled();
});

test("an open menu (document-level Escape) closes before the modal", () => {
  const modal = vi.fn();
  render(
    <EscDialog name="m" onEscape={modal}>
      <div role="menu" />
    </EscDialog>,
  );
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(modal).not.toHaveBeenCalled();
});

test("Escape is taken from window listeners (the modal answers it alone)", () => {
  const seen = vi.fn();
  window.addEventListener("keydown", seen);
  try {
    render(<EscDialog name="m" onEscape={() => {}} />);
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(seen).not.toHaveBeenCalled();
  } finally {
    window.removeEventListener("keydown", seen);
  }
});

test("an Escape of an IME composition (WebKit: isComposing false, keyCode 229) never closes a modal", () => {
  const modal = vi.fn();
  render(<EscDialog name="m" onEscape={modal} />);
  fireEvent.keyDown(document.body, { key: "Escape", keyCode: 229 });
  fireEvent.keyDown(document.body, { key: "Escape", isComposing: true });
  expect(modal).not.toHaveBeenCalled();
});

test("a modal under [hidden] is not the top: the one below answers", () => {
  const low = vi.fn();
  const top = vi.fn();
  render(
    <>
      <EscDialog name="low" onEscape={low} />
      <div hidden>
        <EscDialog name="top" onEscape={top} />
      </div>
    </>,
  );
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(low).toHaveBeenCalledOnce();
  expect(top).not.toHaveBeenCalled();
});

test("under StrictMode Escape runs the handler once, for the top modal", () => {
  const low = vi.fn();
  const top = vi.fn();
  render(
    <StrictMode>
      <Stack onLow={low} onTop={top} />
    </StrictMode>,
  );
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(top).toHaveBeenCalledOnce();
  expect(low).not.toHaveBeenCalled();
});

test("a top modal closed then opened again is the top again, once", () => {
  const low = vi.fn();
  const top = vi.fn();
  const { rerender } = render(<Stack onLow={low} onTop={top} />);
  rerender(<Stack onLow={low} onTop={top} top={false} />);
  rerender(<Stack onLow={low} onTop={top} />);
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(top).toHaveBeenCalledOnce();
  expect(low).not.toHaveBeenCalled();
});
