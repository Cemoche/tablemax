import { expect, test, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { strings } from "../../lib/strings";
import { UrlImportDialog } from "./UrlImportDialog";

test("shows warnings and returns the config and password", async () => {
  const user = userEvent.setup();
  const onResult = vi.fn();
  render(<UrlImportDialog onResult={onResult} onCancel={vi.fn()} />);
  expect(screen.getByRole("button", { name: strings.url.open })).toBeDisabled();
  await user.type(screen.getByLabelText("Connection URL"), "mysql://root:pw@127.0.0.1/app?foo=1");
  expect(screen.getByText('unknown parameter "foo"')).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: strings.url.open }));
  expect(onResult).toHaveBeenCalledWith(expect.objectContaining({ kind: "mySql", port: 3306 }), "pw", false);
});

test("an invalid URL shows an error and cannot be opened", async () => {
  const user = userEvent.setup();
  render(<UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText("Connection URL"), "redis://x");
  expect(screen.getByRole("alert")).toHaveTextContent("Not a valid connection URL");
  expect(screen.getByRole("button", { name: strings.url.open })).toBeDisabled();
});

test("Escape cancels and takes the press (the connection form behind ignores it, #118)", () => {
  const onCancel = vi.fn();
  render(<UrlImportDialog onResult={vi.fn()} onCancel={onCancel} />);
  expect(fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" })).toBe(false);
  expect(onCancel).toHaveBeenCalledTimes(1);
});

test("the URL field masks the password until Show is pressed (#28)", async () => {
  const user = userEvent.setup();
  const { container } = render(<UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />);
  const field = screen.getByLabelText(strings.url.label) as HTMLInputElement;
  await user.type(field, "postgresql://me:s3cret@localhost/app");
  // The control is masked: the browser draws bullets, the DOM text has no password.
  expect(field.type).toBe("password");
  expect(container.textContent).not.toContain("s3cret");
  expect(screen.queryByDisplayValue("s3cret")).toBeNull();
  const toggle = screen.getByRole("button", { name: strings.url.show });
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  await user.click(toggle);
  expect(field.type).toBe("text");
  expect(screen.getByRole("button", { name: strings.url.hide })).toHaveAttribute("aria-pressed", "true");
  await user.click(screen.getByRole("button", { name: strings.url.hide }));
  expect(field.type).toBe("password");
});

test("the password never appears in the warnings or the note (#28)", async () => {
  const user = userEvent.setup();
  const { container } = render(<UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText(strings.url.label), "mysql://root:s3cret@127.0.0.1/app?foo=1");
  expect(screen.getByText(strings.url.passwordNote)).toBeInTheDocument();
  expect(container.textContent).not.toContain("s3cret");
});
