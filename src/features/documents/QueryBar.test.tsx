import { EditorView } from "@codemirror/view";
import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { DocumentQuery } from "../../lib/types";
import { EMPTY_DRAFT, type QueryDraft, type QueryField } from "../../stores/documentTabs";
import { QueryBar, toQuery } from "./QueryBar";

const S = strings.documents;

// CodeMirror measures text ranges (its placeholder, the cursor), which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

/** The CodeMirror view of the JSON input labelled `label`. */
function inputView(label: string): EditorView {
  const content = document.querySelector<HTMLElement>(
    `.cm-content[aria-labelledby="${screen.getByText(label, { selector: "span" }).id}"]`,
  );
  const view = content && EditorView.findFromDOM(content);
  if (!view) throw new Error(`no input ${label}`);
  return view;
}
const typeIn = (view: EditorView, text: string) =>
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } }));
const pressEnter = async (view: EditorView) => {
  await act(async () => {
    view.focus();
    fireEvent.keyDown(view.contentDOM, { key: "Enter", code: "Enter", keyCode: 13 });
  });
};

interface Harness {
  onRun: ReturnType<typeof vi.fn<(q: DocumentQuery) => void>>;
  onInvalid: ReturnType<typeof vi.fn<(e: Partial<Record<QueryField, string>>) => void>>;
  onReset: ReturnType<typeof vi.fn<() => void>>;
  onCancel: ReturnType<typeof vi.fn<() => void>>;
  onNeedFields: ReturnType<typeof vi.fn<() => void>>;
}

/** The draft's setter of the mounted bar: a change from outside (recall, "Filter by this value"). */
let setDraftFromOutside: (p: Partial<QueryDraft>) => void = () => {};

/** The bar with its draft held like the tab holds it. */
function setup(props: { errors?: Partial<Record<QueryField, string>>; running?: boolean; draft?: Partial<QueryDraft> } = {}) {
  const h: Harness = {
    onRun: vi.fn(),
    onInvalid: vi.fn(),
    onReset: vi.fn(),
    onCancel: vi.fn(),
    onNeedFields: vi.fn(),
  };
  function Host() {
    const [draft, setDraft] = useState<QueryDraft>({ ...EMPTY_DRAFT, ...props.draft });
    const [open, setOpen] = useState(false);
    setDraftFromOutside = (p) => setDraft((d) => ({ ...d, ...p }));
    return (
      <QueryBar
        draft={draft}
        onDraft={(p) => setDraft((d) => ({ ...d, ...p }))}
        onRun={h.onRun}
        onInvalid={h.onInvalid}
        onReset={h.onReset}
        onCancel={h.onCancel}
        running={props.running ?? false}
        errors={props.errors ?? {}}
        optionsOpen={open || Object.keys(props.errors ?? {}).some((f) => f !== "filter")}
        onOptionsOpen={setOpen}
        fields={() => ["status", "a.b"]}
        onNeedFields={h.onNeedFields}
      />
    );
  }
  render(<Host />);
  return h;
}

beforeEach(() => {
  vi.resetAllMocks();
});

test("runs_query_on_enter with the texts as typed", async () => {
  const h = setup();
  const filter = inputView(S.fields.filter);
  // JSON5 the frontend never reads: unquoted keys, single quotes, a trailing comma.
  typeIn(filter, "{status: 'paid', total: {$gt: 100},}");
  await pressEnter(filter);
  expect(h.onRun).toHaveBeenCalledTimes(1);
  expect(h.onRun.mock.calls[0][0]).toEqual({
    filter: "{status: 'paid', total: {$gt: 100},}",
    project: "",
    sort: "",
    collation: "",
    hint: "",
    skip: null,
    limit: null,
    maxTimeMs: null,
  });
  // Text that is not JSON at all is sent too: the backend says what is wrong.
  typeIn(filter, "{ not json ]");
  await userEvent.click(screen.getByRole("button", { name: S.find }));
  expect(h.onRun.mock.calls[1][0].filter).toBe("{ not json ]");
});

test("options_collapsed_by_default and reachable from the keyboard", async () => {
  setup();
  const toggle = screen.getByRole("button", { name: S.options });
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  const options = document.getElementById(toggle.getAttribute("aria-controls")!)!;
  expect(options).not.toBeVisible();
  toggle.focus();
  await userEvent.keyboard("{Enter}");
  expect(toggle).toHaveAttribute("aria-expanded", "true");
  expect(options).toBeVisible();
  expect(screen.getByLabelText(S.fields.skip)).toBeVisible();
  expect(screen.getByLabelText(S.fields.maxTimeMS)).toHaveAttribute("placeholder", "60000");
});

test("field_error_shown_under_the_right_input and tied to it", () => {
  setup({
    errors: {
      sort: "sort: expected an object, found an array",
      maxTimeMS: "maxTimeMS: must be between 1 and 3600000 milliseconds",
    },
    draft: { sort: "[1]", maxTimeMS: "0" },
  });
  const sort = inputView(S.fields.sort);
  const sortError = screen.getByText("sort: expected an object, found an array");
  expect(sort.contentDOM).toHaveAttribute("aria-describedby", sortError.id);
  expect(sort.contentDOM).toHaveAttribute("aria-invalid", "true");
  // The user's text stays as typed.
  expect(sort.state.doc.toString()).toBe("[1]");
  const time = screen.getByLabelText(S.fields.maxTimeMS);
  expect(time).toHaveAccessibleDescription("maxTimeMS: must be between 1 and 3600000 milliseconds");
  expect(time).toHaveValue("0");
  // Nothing under the inputs without an error.
  expect(inputView(S.fields.filter).contentDOM).not.toHaveAttribute("aria-describedby");
});

test("numbers are read, and one that is not a number is not sent", async () => {
  const h = setup();
  await userEvent.click(screen.getByRole("button", { name: S.options }));
  await userEvent.type(screen.getByLabelText(S.fields.skip), "20");
  await userEvent.type(screen.getByLabelText(S.fields.limit), "-5");
  await userEvent.click(screen.getByRole("button", { name: S.find }));
  expect(h.onRun).not.toHaveBeenCalled();
  expect(h.onInvalid).toHaveBeenCalledWith({ limit: S.notCount("limit") });
  await userEvent.clear(screen.getByLabelText(S.fields.limit));
  await userEvent.type(screen.getByLabelText(S.fields.limit), "50{Enter}");
  expect(h.onRun).toHaveBeenCalledWith(expect.objectContaining({ skip: 20, limit: 50, maxTimeMs: null }));
});

test("toQuery: empty numbers are none, big ones are refused before they lose digits", () => {
  expect(toQuery({ ...EMPTY_DRAFT, maxTimeMS: "60000" })).toEqual({
    query: expect.objectContaining({ maxTimeMs: 60000, skip: null, limit: null }),
  });
  expect(toQuery({ ...EMPTY_DRAFT, skip: "9007199254740993" })).toEqual({ errors: { skip: S.notCount("skip") } });
  expect(toQuery({ ...EMPTY_DRAFT, skip: "1.5" })).toEqual({ errors: { skip: S.notCount("skip") } });
  // The JSON inputs are never trimmed nor read.
  expect(toQuery({ ...EMPTY_DRAFT, filter: "  {a:1}  " })).toEqual({ query: expect.objectContaining({ filter: "  {a:1}  " }) });
});

test("Cancel shows while a page loads; Reset empties and runs", async () => {
  const h = setup({ running: true });
  await userEvent.click(screen.getByRole("button", { name: S.cancel }));
  expect(h.onCancel).toHaveBeenCalledTimes(1);
  await userEvent.click(screen.getByRole("button", { name: S.reset }));
  expect(h.onReset).toHaveBeenCalledTimes(1);
});

test("folded options holding text say how many", async () => {
  setup({ draft: { sort: "{a: 1}", limit: "5" } });
  expect(screen.getByRole("button", { name: S.optionsSet(2) })).toBeInTheDocument();
});

test("draft_set_from_outside_shows_at_once, even right after typing (#626)", async () => {
  const h = setup();
  const filter = inputView(S.fields.filter);
  typeIn(filter, "{total: {$gt: 5}}");
  // "Filter by this value", a recall: the new text is in the bar now, not once typing settles.
  act(() => setDraftFromOutside({ filter: '{"total": {"$gt": 5}, "status": "paid"}' }));
  expect(filter.state.doc.toString()).toBe('{"total": {"$gt": 5}, "status": "paid"}');
  // Typing on from there edits that text, and the draft follows what the bar shows.
  typeIn(filter, "{status: 'void'}");
  expect(filter.state.doc.toString()).toBe("{status: 'void'}");
  await pressEnter(filter);
  expect(h.onRun).toHaveBeenLastCalledWith(expect.objectContaining({ filter: "{status: 'void'}" }));
});
