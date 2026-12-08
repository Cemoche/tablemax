import { expect, test, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { strings } from "../../lib/strings";
import { UrlImportDialog } from "./UrlImportDialog";
import { expectModalFocus } from "../../test/modalFocus";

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

test("a SQL Server URL is refused while the experimental flag is off, and taken with it", async () => {
  const user = userEvent.setup();
  const onResult = vi.fn();
  const off = render(<UrlImportDialog onResult={onResult} onCancel={vi.fn()} />);
  for (const url of ["sqlserver://sa@db.example.com/shop", "  MSSQL://sa:pw@db.example.com:1433/shop"]) {
    await user.clear(screen.getByLabelText(strings.url.label));
    await user.type(screen.getByLabelText(strings.url.label), url);
    // The same answer as any unknown scheme: nothing names the engine.
    expect(screen.getByRole("alert")).toHaveTextContent(strings.url.invalid);
    expect(screen.getByRole("alert")).not.toHaveTextContent(/sql server/i);
    expect(screen.getByRole("button", { name: strings.url.open })).toBeDisabled();
  }
  expect(onResult).not.toHaveBeenCalled();
  off.unmount();
  render(<UrlImportDialog sqlserver onResult={onResult} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText(strings.url.label), "mssql://sa:pw@db.example.com/shop");
  expect(screen.queryByRole("alert")).toBeNull();
  await user.click(screen.getByRole("button", { name: strings.url.open }));
  expect(onResult).toHaveBeenCalledWith(
    expect.objectContaining({ kind: "sqlServer", host: "db.example.com", port: 1433, database: "shop" }),
    "pw",
    false,
  );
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
  // The control is masked (the webview draws bullets), and the URL is in no text or attribute.
  expect(field.type).toBe("password");
  expect(container.innerHTML).not.toContain("s3cret");
  const toggle = screen.getByRole("button", { name: strings.url.show });
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  expect(toggle).toHaveAttribute("data-tooltip", strings.url.show);
  await user.click(toggle);
  expect(field.type).toBe("text");
  expect(field.value).toBe("postgresql://me:s3cret@localhost/app");
  // A toggle keeps its name; only aria-pressed changes.
  expect(screen.getByRole("button", { name: strings.url.show })).toHaveAttribute("aria-pressed", "true");
  await user.click(toggle);
  expect(field.type).toBe("password");
  expect(toggle).toHaveAttribute("aria-pressed", "false");
});

test("the password never appears in the warnings or the note (#28)", async () => {
  const user = userEvent.setup();
  const { container } = render(<UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText(strings.url.label), "mysql://root:s3cret@127.0.0.1/app?foo=1&sslmode=allow");
  expect(screen.getByText(strings.url.passwordNote)).toBeInTheDocument();
  expect(screen.getByText('unknown parameter "foo"')).toBeInTheDocument();
  expect(container.innerHTML).not.toContain("s3cret");
});

test("a MongoDB URI is refused while MongoDB is experimental and off, taken when on (#70)", async () => {
  const user = userEvent.setup();
  const onResult = vi.fn();
  const { unmount } = render(<UrlImportDialog onResult={onResult} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText("Connection URL"), "mongodb://db.example.com/shop");
  expect(screen.getByRole("alert")).toHaveTextContent(strings.url.mongoOff);
  expect(screen.getByRole("button", { name: strings.url.open })).toBeDisabled();
  unmount();
  render(<UrlImportDialog mongodb onResult={onResult} onCancel={vi.fn()} />);
  await user.type(screen.getByLabelText("Connection URL"), "mongodb://db.example.com/shop");
  await user.click(screen.getByRole("button", { name: strings.url.open }));
  expect(onResult).toHaveBeenCalledWith(expect.objectContaining({ kind: "mongoDb", host: "db.example.com" }), null, true);
});

test("focus: Tab and Shift+Tab stay inside, even from the body, and closing gives the focus back to the opener (#42)", async () => {
  await expectModalFocus(
    <UrlImportDialog onResult={vi.fn()} onCancel={vi.fn()} />,
  );
});
