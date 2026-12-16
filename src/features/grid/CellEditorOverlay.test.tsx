import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { CellEditorOverlay } from "./CellEditorOverlay";

test("edits the value and reports each change", async () => {
  const onChange = vi.fn();
  render(<CellEditorOverlay value="abc" onChange={onChange} />);
  const box = screen.getByRole("textbox", { name: strings.grid.editorLabel });
  expect(box).toHaveValue("abc");
  await userEvent.type(box, "d");
  expect(onChange).toHaveBeenLastCalledWith("abcd");
});

test("a truncated value is loaded in full before it can be edited", async () => {
  let resolve!: (s: string) => void;
  const load = vi.fn(() => new Promise<string>((r) => (resolve = r)));
  const onChange = vi.fn();
  render(<CellEditorOverlay value="preview" load={load} onChange={onChange} />);
  expect(screen.getByText(strings.grid.editorLoading)).toBeInTheDocument();
  expect(screen.queryByRole("textbox")).toBeNull();
  resolve("x".repeat(50_000));
  const box = await screen.findByRole("textbox", { name: strings.grid.editorLabel });
  expect((box as HTMLTextAreaElement).value).toHaveLength(50_000);
  expect(onChange).not.toHaveBeenCalled();
});

test("a failed load never offers the preview for editing", async () => {
  const load = vi.fn(() => Promise.reject({ kind: "notFound", message: "the row changed" }));
  render(<CellEditorOverlay value="preview" load={load} onChange={vi.fn()} />);
  expect(await screen.findByText(strings.grid.editorLoadFailed("the row changed"))).toBeInTheDocument();
  expect(screen.queryByRole("textbox")).toBeNull();
});

test("onMount runs when the editor opens and its cleanup when it closes", () => {
  const cleanup = vi.fn();
  const onMount = vi.fn(() => cleanup);
  const { unmount } = render(<CellEditorOverlay value="a" onChange={vi.fn()} onMount={onMount} />);
  expect(onMount).toHaveBeenCalledOnce();
  expect(cleanup).not.toHaveBeenCalled();
  unmount();
  expect(cleanup).toHaveBeenCalledOnce();
});

// A <textarea> reports its value with every line end as "\n" (#650, same as #438): the editor
// must not hand that to the grid in place of the stored line ends.
const box = () => screen.getByRole("textbox", { name: strings.grid.editorLabel }) as HTMLTextAreaElement;
const last = (fn: ReturnType<typeof vi.fn>) => fn.mock.calls[fn.mock.calls.length - 1]?.[0];

test.each([
  ["CRLF", "a\r\nb"],
  ["lone CR", "a\rb"],
  ["mixed", "a\r\nb\nc\rd"],
  ["LF", "a\nb"],
])("line_ends_kept (%s): opening and closing the editor reports no change", async (_n, v) => {
  const onChange = vi.fn();
  render(<CellEditorOverlay value={v} onChange={onChange} />);
  await userEvent.tab();
  expect(onChange).not.toHaveBeenCalled();
});

test.each([
  ["CRLF", "ab\r\ncd\r\nef"],
  ["lone CR", "ab\rcd\ref"],
  ["mixed", "ab\r\ncd\nef\rgh"],
  ["LF", "ab\ncd\nef"],
])("line_ends_kept (%s): an edit keeps every untouched line end", async (_n, v) => {
  const onChange = vi.fn();
  render(<CellEditorOverlay value={v} onChange={onChange} />);
  box().setSelectionRange(1, 1);
  await userEvent.keyboard("X");
  expect(last(onChange)).toBe(`${v.slice(0, 1)}X${v.slice(1)}`);
});

test("line_ends_kept: a line break typed in a CRLF value is CRLF, in a value with none LF", async () => {
  const a = vi.fn();
  const first = render(<CellEditorOverlay value={"ab\r\ncd"} onChange={a} />);
  box().setSelectionRange(1, 1);
  await userEvent.keyboard("{Enter}");
  expect(last(a)).toBe("a\r\nb\r\ncd");
  first.unmount();
  const b = vi.fn();
  render(<CellEditorOverlay value="hello" onChange={b} />);
  box().setSelectionRange(1, 1);
  await userEvent.keyboard("{Enter}");
  expect(last(b)).toBe("h\nello");
});

test("line_ends_kept: pasting text with CRLF into the editor keeps the stored line ends elsewhere", async () => {
  const onChange = vi.fn();
  render(<CellEditorOverlay value={"a\r\nb"} onChange={onChange} />);
  box().setSelectionRange(4, 4);
  await userEvent.paste("c\r\nd");
  expect(last(onChange)).toBe("a\r\nbc\r\nd");
});

test("line_ends_kept: a loaded CRLF value keeps its line ends too", async () => {
  const onChange = vi.fn();
  render(<CellEditorOverlay value="preview" load={() => Promise.resolve("a\r\nb")} onChange={onChange} />);
  await screen.findByRole("textbox");
  box().setSelectionRange(3, 3);
  await userEvent.keyboard("X");
  expect(last(onChange)).toBe("a\r\nbX");
});

test("line_ends_kept: typing a character and deleting it reports the original text", async () => {
  const onChange = vi.fn();
  render(<CellEditorOverlay value={"a\r\nb"} onChange={onChange} />);
  await userEvent.keyboard("x{Backspace}");
  expect(last(onChange)).toBe("a\r\nb");
});
