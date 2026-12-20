import { expect, test, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { strings } from "../../lib/strings";
import { SecretPrompt } from "./SecretPrompt";
import { expectModalFocus } from "../../test/modalFocus";

test("each variant has its own title and label, and focuses the field", () => {
  const { rerender } = render(
    <SecretPrompt kind="password" connectionName="Prod" onSubmit={vi.fn()} onCancel={vi.fn()} />,
  );
  expect(screen.getByRole("dialog", { name: "Password required" })).toBeInTheDocument();
  expect(screen.getByLabelText("Password")).toHaveFocus();

  rerender(<SecretPrompt kind="sshPassword" connectionName="Prod" onSubmit={vi.fn()} onCancel={vi.fn()} />);
  expect(screen.getByRole("dialog", { name: "SSH password required" })).toBeInTheDocument();
  expect(screen.getByLabelText("SSH password")).toBeInTheDocument();

  rerender(<SecretPrompt kind="sshPassphrase" connectionName="Prod" onSubmit={vi.fn()} onCancel={vi.fn()} />);
  expect(screen.getByRole("dialog", { name: "Key passphrase required" })).toBeInTheDocument();
  expect(screen.getByLabelText("Passphrase")).toBeInTheDocument();
});

test("submits the typed secret and shows the error", async () => {
  const user = userEvent.setup();
  const onSubmit = vi.fn();
  render(
    <SecretPrompt kind="sshPassphrase" connectionName="Prod" error="Wrong" onSubmit={onSubmit} onCancel={vi.fn()} />,
  );
  expect(screen.getByText("Wrong")).toBeInTheDocument();
  await user.type(screen.getByLabelText("Passphrase"), "pp{Enter}");
  expect(onSubmit).toHaveBeenCalledWith("pp");
});

test("the typed secret is in no attribute of the markup (#372)", async () => {
  const user = userEvent.setup();
  const onSubmit = vi.fn();
  const { container } = render(
    <SecretPrompt kind="password" connectionName="Prod" onSubmit={onSubmit} onCancel={vi.fn()} />,
  );
  const field = screen.getByLabelText("Password");
  await user.type(field, "hunter2");
  expect(field).toHaveAttribute("type", "password");
  expect(field).toHaveAttribute("autocomplete", "off");
  expect(container.innerHTML).not.toContain("hunter2");
  await user.keyboard("{Enter}");
  expect(onSubmit).toHaveBeenCalledWith("hunter2");
});

test("Escape cancels", () => {
  const onCancel = vi.fn();
  render(<SecretPrompt kind="password" connectionName="Prod" onSubmit={vi.fn()} onCancel={onCancel} />);
  // Taken (default prevented): the connection form behind ignores this press (#118).
  expect(fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" })).toBe(false);
  expect(onCancel).toHaveBeenCalledTimes(1);
});

test("focus: Tab and Shift+Tab stay inside, even from the body, and closing gives the focus back to the opener (#42)", async () => {
  await expectModalFocus(
    <SecretPrompt kind="password" connectionName="Prod" onSubmit={vi.fn()} onCancel={vi.fn()} />,
  );
});

test("a server's refusal is shown cut to 300 characters, without direction controls (#597)", () => {
  const long = `password authentication failed ‮${"x".repeat(500)}`;
  render(<SecretPrompt kind="password" connectionName="Prod" error={long} onSubmit={vi.fn()} onCancel={vi.fn()} />);
  const line = screen.getByText(/^password authentication failed/);
  expect([...line.textContent!]).toHaveLength(300);
  expect(line.textContent!.endsWith("…")).toBe(true);
  expect(line.textContent).not.toContain("‮");
});

test("No password, when offered, is its own choice; it is not there otherwise (#608)", async () => {
  const user = userEvent.setup();
  const onNoPassword = vi.fn();
  const onSubmit = vi.fn();
  const { rerender } = render(
    <SecretPrompt kind="password" connectionName="Prod" onSubmit={onSubmit} onCancel={vi.fn()} onNoPassword={onNoPassword} />,
  );
  await user.click(screen.getByRole("button", { name: strings.secretPrompt.noPassword }));
  expect(onNoPassword).toHaveBeenCalledTimes(1);
  expect(onSubmit).not.toHaveBeenCalled();
  rerender(<SecretPrompt kind="password" connectionName="Prod" onSubmit={onSubmit} onCancel={vi.fn()} />);
  expect(screen.queryByRole("button", { name: strings.secretPrompt.noPassword })).toBeNull();
});
