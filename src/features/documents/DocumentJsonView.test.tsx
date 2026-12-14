import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { DOCUMENT_RENDER_MAX } from "../grid/RowDetailPanel";
import { DocumentJsonView } from "./DocumentJsonView";
import type { DocEntry } from "./useLoadedDocs";

// CodeMirror measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const S = strings.documents;

const doc = (i: number): DocEntry => {
  const text = `{\n  "_id": ${i},\n  "big": 9007199254740993,\n  "name": "ev‮il"\n}`;
  return { id: `{"$numberInt":"${i}"}`, size: text.length, text, load: undefined };
};

beforeEach(() => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS } });
});
afterEach(cleanup);

test("json_view_is_read_only_and_virtualized: 300 documents, a few blocks mounted", () => {
  const docs = Array.from({ length: 300 }, (_, i) => doc(i));
  render(<DocumentJsonView docs={docs} offset={600} onLoad={vi.fn()} onMenu={vi.fn()} />);
  const region = screen.getByRole("region", { name: S.json.label });
  const blocks = screen.getAllByTestId("json-block");
  expect(blocks.length).toBeGreaterThan(0);
  expect(blocks.length).toBeLessThan(30);
  expect(document.querySelectorAll(".cm-editor").length).toBe(blocks.length);
  // Numbered from the page's offset.
  expect(screen.getByRole("region", { name: S.json.document(601) })).toBeInTheDocument();
  // Read only: the content is not editable, and says so.
  const content = blocks[0].querySelector(".cm-content")!;
  expect(content).toHaveAttribute("contenteditable", "false");
  expect(content).toHaveAttribute("aria-readonly", "true");
  // The text is the backend's, digits whole; the bidi override drawn as a mark, not applied.
  expect(content.textContent).toContain("9007199254740993");
  expect(content.textContent).not.toContain("‮");
  // Scrolled to the end: the last blocks are mounted, the first ones are gone.
  const height = parseFloat((region.firstElementChild as HTMLElement).style.height);
  Object.defineProperty(region, "scrollTop", { value: height - 400, configurable: true });
  fireEvent.scroll(region);
  expect(screen.getByRole("region", { name: S.json.document(900) })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: S.json.document(601) })).toBeNull();
  expect(screen.getAllByTestId("json-block").length).toBeLessThan(30);
});

test("a deferred document shows Load document; a huge one is drawn cut, with a note", () => {
  const onLoad = vi.fn();
  const huge = `{"s": "${"x".repeat(DOCUMENT_RENDER_MAX + 10)}"}`;
  const docs: DocEntry[] = [
    { id: '{"$oid":"a"}', size: 3_000_000, text: null, load: undefined },
    { id: '{"$oid":"b"}', size: 3_000_000, text: null, load: { s: "failed", message: "gone" } },
    { id: '{"$oid":"c"}', size: huge.length, text: huge, load: { s: "ready", text: huge } },
  ];
  render(<DocumentJsonView docs={docs} offset={0} onLoad={onLoad} onMenu={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: S.load }));
  expect(onLoad).toHaveBeenCalledWith('{"$oid":"a"}');
  expect(screen.getByRole("alert")).toHaveTextContent(S.docLoadFailed("gone"));
  fireEvent.click(screen.getByRole("button", { name: strings.grid.retry }));
  expect(onLoad).toHaveBeenLastCalledWith('{"$oid":"b"}');
  expect(screen.getByText(S.detail.cut(DOCUMENT_RENDER_MAX, huge.length))).toBeInTheDocument();
});

test("the copy button and a right click open the document's menu", () => {
  const onMenu = vi.fn();
  render(<DocumentJsonView docs={[doc(1)]} offset={0} onLoad={vi.fn()} onMenu={onMenu} />);
  fireEvent.click(screen.getByRole("button", { name: S.json.copyMenu }));
  expect(onMenu).toHaveBeenCalledWith(
    expect.objectContaining({ doc: { id: '{"$numberInt":"1"}', text: doc(1).text }, target: null }),
  );
  fireEvent.contextMenu(screen.getByRole("region", { name: S.json.document(1) }));
  expect(onMenu).toHaveBeenCalledTimes(2);
});
