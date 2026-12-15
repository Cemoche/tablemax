import { expect, test, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { strings } from "../../lib/strings";
import { HostKeyPrompt } from "./HostKeyPrompt";
import { expectModalFocus } from "../../test/modalFocus";

const FP = "SHA256:abcDEF0123456789abcDEF0123456789abcDEF01234";

test("shows the host and the fingerprint in monospace", () => {
  render(<HostKeyPrompt host="127.0.0.1:2222" fingerprint={FP} onTrust={vi.fn()} onCancel={vi.fn()} />);
  expect(screen.getByRole("dialog")).toBeInTheDocument();
  expect(screen.getByText("127.0.0.1:2222")).toBeInTheDocument();
  expect(screen.getByText(FP)).toHaveClass("font-mono");
  expect(screen.getByText(strings.ssh.unknownHostExplain)).toBeInTheDocument();
});

test("Trust and connect calls onTrust", async () => {
  const onTrust = vi.fn();
  render(<HostKeyPrompt host="h" fingerprint={FP} onTrust={onTrust} onCancel={vi.fn()} />);
  await userEvent.setup().click(screen.getByRole("button", { name: "Trust and connect" }));
  expect(onTrust).toHaveBeenCalledTimes(1);
});

test("Escape and Cancel call onCancel", async () => {
  const onCancel = vi.fn();
  render(<HostKeyPrompt host="h" fingerprint={FP} onTrust={vi.fn()} onCancel={onCancel} />);
  // Taken (default prevented): the connection form behind ignores this press (#118).
  expect(fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" })).toBe(false);
  expect(onCancel).toHaveBeenCalledTimes(1);
  await userEvent.setup().click(screen.getByRole("button", { name: "Cancel" }));
  expect(onCancel).toHaveBeenCalledTimes(2);
});

test("focus: Tab and Shift+Tab stay inside, even from the body, and closing gives the focus back to the opener (#42)", async () => {
  await expectModalFocus(
    <HostKeyPrompt host="h" fingerprint={FP} onTrust={vi.fn()} onCancel={vi.fn()} />,
  );
});

test("Enter never trusts the key: Cancel has the focus, also when Tab or Shift+Tab comes back from the body (#42)", async () => {
  const user = userEvent.setup();
  const onTrust = vi.fn();
  const onCancel = vi.fn();
  render(<HostKeyPrompt host="h" fingerprint={FP} onTrust={onTrust} onCancel={onCancel} />);
  const cancel = screen.getByRole("button", { name: strings.ssh.cancel });
  expect(cancel).toHaveFocus();
  for (const back of [false, true]) {
    (document.activeElement as HTMLElement).blur();
    await user.tab({ shift: back });
    expect(cancel).toHaveFocus();
  }
  await user.keyboard("{Enter}");
  expect(onCancel).toHaveBeenCalledOnce();
  expect(onTrust).not.toHaveBeenCalled();
});

test("is named by its title and described by the host and the explanation", () => {
  render(<HostKeyPrompt host="127.0.0.1:2222" fingerprint={FP} onTrust={vi.fn()} onCancel={vi.fn()} />);
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveAttribute("aria-labelledby");
  expect(dialog).toHaveAccessibleName(strings.ssh.unknownHostTitle);
  expect(dialog).toHaveAccessibleDescription(expect.stringContaining(strings.ssh.unknownHostExplain));
  expect(dialog).toHaveAccessibleDescription(expect.stringContaining("127.0.0.1:2222"));
});
