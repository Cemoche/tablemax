import { expect, test, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { strings } from "../../lib/strings";
import { expectModalFocus } from "../../test/modalFocus";
import { TlsPrompt } from "./TlsPrompt";

const UNTRUSTED = "The server's certificate is not issued by an authority this computer trusts (it may be self-signed).";
const NO_TLS = "The server, or something on the network path, refused an encrypted connection (TLS).";

const handlers = () => ({ onLower: vi.fn(), onProvideCa: vi.fn(), onCancel: vi.fn() });

test("a certificate refusal: why, what Require means, and the three choices", () => {
  render(<TlsPrompt problem="certificate" message={UNTRUSTED} {...handlers()} />);
  expect(screen.getByRole("dialog", { name: strings.tls.certificateTitle })).toBeInTheDocument();
  expect(screen.getByText(UNTRUSTED)).toBeInTheDocument();
  expect(screen.getByText(strings.tls.certificateExplain)).toBeInTheDocument();
  expect(screen.getByRole("note")).toHaveTextContent(strings.tls.unverifiedConsequence);
  const names = screen.getAllByRole("button").map((b) => b.textContent);
  expect(names).toEqual([strings.tls.connectUnverified, strings.tls.cancel, strings.tls.provideCa]);
  // The lowering button reads as a danger, and is not the focused (default) one.
  const lower = screen.getByRole("button", { name: strings.tls.connectUnverified });
  expect(lower).toHaveClass("text-danger-text");
  expect(lower).not.toHaveFocus();
});

test("a server without TLS: why, the SSH hint, what Disable means, and two choices", () => {
  render(<TlsPrompt problem="unavailable" message={NO_TLS} {...handlers()} />);
  expect(screen.getByRole("dialog", { name: strings.tls.unavailableTitle })).toBeInTheDocument();
  expect(screen.getByText(NO_TLS)).toBeInTheDocument();
  expect(screen.getByText(strings.tls.sshHint)).toBeInTheDocument();
  expect(screen.getByRole("note")).toHaveTextContent(strings.tls.cleartextConsequence);
  const names = screen.getAllByRole("button").map((b) => b.textContent);
  expect(names).toEqual([strings.tls.connectUnencrypted, strings.tls.cancel]);
  expect(screen.getByRole("button", { name: strings.tls.connectUnencrypted })).toHaveClass("text-danger-text");
});

test("each button calls its own handler", async () => {
  const user = userEvent.setup();
  const h = handlers();
  render(<TlsPrompt problem="certificate" message={UNTRUSTED} {...h} />);
  await user.click(screen.getByRole("button", { name: strings.tls.provideCa }));
  expect(h.onProvideCa).toHaveBeenCalledOnce();
  await user.click(screen.getByRole("button", { name: strings.tls.connectUnverified }));
  expect(h.onLower).toHaveBeenCalledOnce();
  await user.click(screen.getByRole("button", { name: strings.tls.cancel }));
  expect(h.onCancel).toHaveBeenCalledOnce();
});

test("Enter and Escape never lower the mode: Cancel has the focus, also when Tab comes back from the body", async () => {
  const user = userEvent.setup();
  for (const problem of ["certificate", "unavailable"] as const) {
    const h = handlers();
    const { unmount } = render(<TlsPrompt problem={problem} message="x" {...h} />);
    const cancel = screen.getByRole("button", { name: strings.tls.cancel });
    expect(cancel).toHaveFocus();
    for (const back of [false, true]) {
      (document.activeElement as HTMLElement).blur();
      await user.tab({ shift: back });
      expect(cancel).toHaveFocus();
    }
    await user.keyboard("{Enter}");
    // Taken (default prevented): the connection form behind ignores this press.
    expect(fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" })).toBe(false);
    expect(h.onCancel).toHaveBeenCalledTimes(2);
    expect(h.onLower).not.toHaveBeenCalled();
    expect(h.onProvideCa).not.toHaveBeenCalled();
    unmount();
  }
});

test("focus: Tab and Shift+Tab stay inside, and closing gives the focus back to the opener", async () => {
  await expectModalFocus(<TlsPrompt problem="certificate" message="x" {...handlers()} />);
});

test("is named by its title and described by the reason, the explanation and the consequence", () => {
  render(<TlsPrompt problem="certificate" message={UNTRUSTED} {...handlers()} />);
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveAttribute("aria-labelledby");
  expect(dialog).toHaveAccessibleName(strings.tls.certificateTitle);
  expect(dialog).toHaveAccessibleDescription(expect.stringContaining(UNTRUSTED));
  expect(dialog).toHaveAccessibleDescription(expect.stringContaining(strings.tls.unverifiedConsequence));
});
