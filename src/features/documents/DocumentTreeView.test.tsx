import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { CHILD_PAGE } from "./ejsonTree";
import { DocumentTreeView } from "./DocumentTreeView";
import type { DocEntry } from "./useLoadedDocs";
import type { MenuRequest } from "./ValueMenu";

const S = strings.documents;

const entry = (text: string | null, id = '{"$oid":"64b7f0c2a1b2c3d4e5f60718"}'): DocEntry => ({
  id,
  size: text?.length ?? 2_000_000,
  text,
  load: undefined,
});

const order = JSON.stringify(
  {
    _id: { $oid: "64b7f0c2a1b2c3d4e5f60718" },
    total: "TOTAL",
    placed: { $date: "2026-01-02T03:04:05.006Z" },
    customer: { name: "Ada", "a.b": 1 },
    items: [{ sku: "X1" }, { sku: "X2" }],
  },
  null,
  2,
  // A JavaScript number would round it: the text holds the digits, as the backend sends them.
).replace('"TOTAL"', "9007199254740993");

function setup(docs: DocEntry[], extra: { onLoad?: (id: string) => void; onMenu?: (r: MenuRequest) => void } = {}) {
  const onLoad = extra.onLoad ?? vi.fn();
  const onMenu = extra.onMenu ?? vi.fn();
  const r = render(<DocumentTreeView docs={docs} resetKey={PAGE} offset={0} onLoad={onLoad} onMenu={onMenu} />);
  return { ...r, onLoad, onMenu };
}
const PAGE = {};
const items = () => screen.queryAllByRole("treeitem");
const item = (name: RegExp | string) => screen.getByRole("treeitem", { name });

beforeEach(() => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS } });
});
afterEach(cleanup);

test("tree_shows_bson_types_and_expands_lazily", async () => {
  const user = userEvent.setup();
  setup([entry(order), entry(order)]);
  expect(screen.getByRole("tree", { name: S.tree.label })).toBeInTheDocument();
  // Closed documents: one row each, with their _id; nothing of their fields mounted.
  expect(items()).toHaveLength(2);
  const doc1 = item(new RegExp(`^${S.tree.document(1)} `));
  expect(doc1).toHaveAttribute("aria-expanded", "false");
  expect(doc1).toHaveTextContent(S.tree.idSummary("64b7f0c2a1b2c3d4e5f60718"));
  expect(screen.queryByText("total")).toBeNull();
  await user.click(doc1);
  expect(doc1).toHaveAttribute("aria-expanded", "true");
  // Each field with its BSON type; the Int64 past 2^53 with all its digits.
  expect(item(/^total 9007199254740993 Int64$/)).toHaveAttribute("aria-level", "2");
  expect(item(/^_id 64b7f0c2a1b2c3d4e5f60718 ObjectId$/)).toBeInTheDocument();
  expect(item(/^placed 2026-01-02T03:04:05.006Z Date$/)).toBeInTheDocument();
  const customer = item(new RegExp(`^customer ${escape(S.tree.fields(2))} ${S.types.document}$`));
  // Children only once opened.
  expect(screen.queryByText("Ada")).toBeNull();
  await user.click(customer);
  expect(item(/^name Ada String$/)).toHaveAttribute("aria-level", "3");
  expect(item(/^a\.b 1 /)).toBeInTheDocument();
  expect(item(new RegExp(`^items ${escape(S.tree.elements(2))} ${S.types.array}$`))).toBeInTheDocument();
});

const escape = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

test("keyboard: arrows, Home / End, Right opens then enters, Left closes then goes up, menu keys", () => {
  const { onMenu } = setup([entry(order), entry(order)]);
  const doc1 = item(new RegExp(`^${S.tree.document(1)} `));
  act(() => doc1.focus());
  expect(doc1).toHaveAttribute("tabindex", "0");
  fireEvent.keyDown(doc1, { key: "ArrowRight" });
  expect(doc1).toHaveAttribute("aria-expanded", "true");
  fireEvent.keyDown(doc1, { key: "ArrowRight" });
  expect(document.activeElement).toBe(item(/^_id /));
  fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
  expect(document.activeElement).toBe(item(/^total /));
  fireEvent.keyDown(document.activeElement!, { key: "ArrowLeft" });
  expect(document.activeElement).toBe(doc1);
  fireEvent.keyDown(doc1, { key: "ArrowLeft" });
  expect(doc1).toHaveAttribute("aria-expanded", "false");
  fireEvent.keyDown(doc1, { key: "End" });
  expect(document.activeElement).toBe(item(new RegExp(`^${S.tree.document(2)} `)));
  fireEvent.keyDown(document.activeElement!, { key: "Home" });
  expect(document.activeElement).toBe(doc1);
  fireEvent.keyDown(doc1, { key: "Enter" });
  expect(doc1).toHaveAttribute("aria-expanded", "true");
  // The value menu from the keyboard: the ContextMenu key and Shift+F10, on the focused value.
  const total = item(/^total /);
  act(() => total.focus());
  fireEvent.keyDown(total, { key: "ContextMenu" });
  expect(onMenu).toHaveBeenLastCalledWith(
    expect.objectContaining({ target: expect.objectContaining({ path: ["total"], inArray: [false] }) }),
  );
  fireEvent.keyDown(total, { key: "F10", shiftKey: true });
  expect(onMenu).toHaveBeenCalledTimes(2);
  // A right click on a nested element names its path, array indexes marked.
  fireEvent.keyDown(item(new RegExp(`^items `)), { key: "Enter" });
  fireEvent.keyDown(item(/^0 /), { key: "Enter" });
  fireEvent.contextMenu(item(/^sku X1 /));
  const calls = vi.mocked(onMenu).mock.calls;
  const last = calls[calls.length - 1][0];
  expect(last.target?.path).toEqual(["items", "0", "sku"]);
  expect(last.target?.inArray).toEqual([false, true, false]);
  const v = last.target!.value!;
  expect(v.src.slice(v.span.start, v.span.end)).toBe('"X1"');
  // The rows draw the focus ring token, inside them.
  expect(total.className).toContain("focus-visible:focus-ring-inset");
});

test("names and strings with hidden or bidi characters are shown as escapes, the menu gets them raw", () => {
  const { onMenu } = setup([entry(JSON.stringify({ "ev‮il": "x‮y​", "\u0000": 1 }))]);
  fireEvent.click(item(new RegExp(`^${S.tree.document(1)} `)));
  const row = item(/^ev\\xe2\\x80\\xaeil x\\xe2\\x80\\xaey\\xe2\\x80\\x8b String$/);
  expect(row.textContent).not.toMatch(/[‮​]/);
  expect(item(/^\\x00 1 /)).toBeInTheDocument();
  fireEvent.contextMenu(row);
  expect(vi.mocked(onMenu).mock.calls[0][0].target?.path).toEqual(["ev‮il"]);
});

test("big document bound: a 100,000-element array opens in pages, the rows mounted stay few", () => {
  const big = JSON.stringify({ arr: Array.from({ length: 100_000 }, (_, i) => i) });
  setup([entry(big), entry(order)]);
  fireEvent.click(item(new RegExp(`^${S.tree.document(1)} `)));
  const t0 = performance.now();
  fireEvent.click(item(/^arr /));
  expect(performance.now() - t0).toBeLessThan(2000);
  // Windowed: the DOM holds the rows in view (and some), not CHILD_PAGE of them.
  expect(items().length).toBeLessThan(80);
  expect(screen.getByRole("tree").firstElementChild).toHaveStyle({ height: `${(CHILD_PAGE + 4) * 24}px` });
  // Under the first page, a row says how many more, and shows the next page when activated.
  fireEvent.keyDown(items()[0], { key: "End" });
  fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
  expect(document.activeElement).toHaveAccessibleName(S.tree.more(100_000 - CHILD_PAGE));
  fireEvent.keyDown(document.activeElement!, { key: "Enter" });
  // Document 2 is the last row; the new "… N more" is just above it.
  fireEvent.keyDown(document.activeElement!, { key: "End" });
  fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
  expect(document.activeElement).toHaveAccessibleName(S.tree.more(100_000 - 2 * CHILD_PAGE));
  expect(items().length).toBeLessThan(80);
});

test("200 levels of nesting open one level at a time from the keyboard", () => {
  let deep = '"bottom"';
  for (let i = 0; i < 200; i++) deep = `{"l${i}": ${deep}}`;
  setup([entry(deep)]);
  const doc = item(new RegExp(`^${S.tree.document(1)} `));
  act(() => doc.focus());
  for (let i = 0; i < 200; i++) {
    fireEvent.keyDown(document.activeElement!, { key: "ArrowRight" });
    fireEvent.keyDown(document.activeElement!, { key: "ArrowRight" });
  }
  expect(document.activeElement).toHaveAccessibleName("l0 bottom String");
  expect(document.activeElement).toHaveAttribute("aria-level", "201");
  expect(items().length).toBeLessThan(80);
});

test("deferred_document_loads_on_demand: opening it asks for it, then shows it", () => {
  const onLoad = vi.fn();
  const { rerender } = setup([entry(null)], { onLoad });
  const doc = item(new RegExp(`^${S.tree.document(1)} `));
  expect(doc).toHaveTextContent(S.json.deferred("1.9 MB").slice(0, 20));
  fireEvent.click(doc);
  expect(onLoad).toHaveBeenCalledWith('{"$oid":"64b7f0c2a1b2c3d4e5f60718"}');
  rerender(<DocumentTreeView resetKey={PAGE} docs={[{ ...entry(null), load: { s: "loading" } }]} offset={0} onLoad={onLoad} onMenu={vi.fn()} />);
  expect(item(S.docLoading)).toBeInTheDocument();
  rerender(
    <DocumentTreeView resetKey={PAGE} docs={[{ ...entry(null), load: { s: "failed", message: "boom" } }]} offset={0} onLoad={onLoad} onMenu={vi.fn()} />,
  );
  fireEvent.keyDown(item(S.docLoadFailed("boom")), { key: "Enter" });
  expect(onLoad).toHaveBeenCalledTimes(2);
  const loadedDocs = [{ ...entry(order), load: { s: "ready", text: order } as const }];
  rerender(<DocumentTreeView docs={loadedDocs} resetKey={PAGE} offset={0} onLoad={onLoad} onMenu={vi.fn()} />);
  // Loaded: still open, its fields there.
  expect(item(/^total /)).toBeInTheDocument();
  // Another page: closed again.
  rerender(<DocumentTreeView docs={loadedDocs} resetKey={{}} offset={0} onLoad={onLoad} onMenu={vi.fn()} />);
  expect(items()).toHaveLength(1);
});

test("a malformed document shows why it cannot be read, not a partial tree (#616)", () => {
  setup([entry('{"a": tru}')]);
  const doc = item(new RegExp(`^${S.tree.document(1)}`));
  // Before #616 it opened as "{ 0 fields }"; now the row says why and does not open.
  expect(doc).toHaveTextContent(S.tree.unreadable(S.tree.notJson(7)));
  expect(doc).not.toHaveAttribute("aria-expanded");
  fireEvent.click(doc);
  expect(items()).toHaveLength(1);
});

test("duplicate keys: one row each, opened one at a time, no key clash", () => {
  const error = vi.spyOn(console, "error").mockImplementation(() => {});
  try {
    setup([entry('{"a": {"x": 1}, "a": {"y": 2}}')]);
    fireEvent.click(item(new RegExp(`^${S.tree.document(1)}`)));
    const rows = screen.getAllByRole("treeitem", { name: /^a / });
    expect(rows).toHaveLength(2);
    fireEvent.click(rows[1]);
    expect(item(/^y /)).toBeInTheDocument();
    expect(screen.queryByRole("treeitem", { name: /^x / })).toBeNull();
    expect(error).not.toHaveBeenCalled();
  } finally {
    error.mockRestore();
  }
});
