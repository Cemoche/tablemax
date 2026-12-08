import { createRef, useState } from "react";
import { expect, test, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { SecretInput } from "./SecretInput";

const RING = "outline-none focus-visible:focus-ring";

/** A parent holding the secret in state, as the forms do, with a button that empties it. */
function Holder({ start = "", revealed = false }: { start?: string; revealed?: boolean }) {
  const [secret, setSecret] = useState(start);
  return (
    <>
      <SecretInput aria-label="Secret" className={RING} value={secret} onValueChange={setSecret} revealed={revealed} />
      <button type="button" className={RING} onClick={() => setSecret("")}>
        Clear
      </button>
      <output aria-label="Length">{secret.length}</output>
    </>
  );
}

test("a typed secret reaches the parent but no attribute: the markup never holds it (#372)", async () => {
  const user = userEvent.setup();
  const onValueChange = vi.fn();
  const { container } = render(<SecretInput aria-label="Secret" className={RING} value="" onValueChange={onValueChange} />);
  const field = screen.getByLabelText("Secret") as HTMLInputElement;
  await user.type(field, "s3cret");
  expect(onValueChange).toHaveBeenLastCalledWith("s3cret");
  expect(field.value).toBe("s3cret");
  expect(field.hasAttribute("value")).toBe(false);
  expect(container.innerHTML).not.toContain("s3cret");
});

test("the field follows its value: typed, emptied by the parent, given at mount (#372)", async () => {
  const user = userEvent.setup();
  const { container, unmount } = render(<Holder />);
  const field = screen.getByLabelText("Secret") as HTMLInputElement;
  await user.type(field, "hunter2");
  expect(screen.getByLabelText("Length")).toHaveTextContent("7");
  expect(container.innerHTML).not.toContain("hunter2");
  await user.click(screen.getByRole("button", { name: "Clear" }));
  expect(field.value).toBe("");
  unmount();
  // A value given by the parent (a URL import's password) is in the field, not in the markup.
  const second = render(<Holder start="from-url" />);
  expect((screen.getByLabelText("Secret") as HTMLInputElement).value).toBe("from-url");
  expect(second.container.innerHTML).not.toContain("from-url");
});

test("masked, without autofill or spell checking; revealed shows it as text, still out of the markup", async () => {
  const user = userEvent.setup();
  const { container, rerender } = render(<Holder start="pw" />);
  const field = screen.getByLabelText("Secret") as HTMLInputElement;
  expect(field).toHaveAttribute("type", "password");
  expect(field).toHaveAttribute("autocomplete", "off");
  expect(field).toHaveAttribute("spellcheck", "false");
  rerender(<Holder start="pw" revealed />);
  expect(field).toHaveAttribute("type", "text");
  await user.type(field, "-shown");
  expect(field.value).toBe("pw-shown");
  expect(container.innerHTML).not.toContain("pw-shown");
});

test("passes its other props and its ref to the input", () => {
  const ref = createRef<HTMLInputElement>();
  render(
    <SecretInput
      ref={ref}
      id="s"
      aria-label="Secret"
      placeholder="Stored in keyring"
      className={RING}
      autoFocus
      value=""
      onValueChange={vi.fn()}
    />,
  );
  const field = screen.getByLabelText("Secret");
  expect(ref.current).toBe(field);
  expect(field).toHaveAttribute("id", "s");
  expect(field).toHaveAttribute("placeholder", "Stored in keyring");
  expect(field).toHaveClass("focus-visible:focus-ring");
  expect(field).toHaveFocus();
});
