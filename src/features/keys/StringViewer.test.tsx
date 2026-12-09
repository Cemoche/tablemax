import { EditorView } from "@codemirror/view";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR } from "../../lib/tooltip";
import type { ObjectRef, StringValue } from "../../lib/types";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { StringViewer } from "./StringViewer";
import { HEX_VIEW_BYTES, JSON_VIEW_BYTES, PREVIEW_BYTES, WHOLE_BYTES } from "./stringFormat";

vi.mock("../../lib/ipc");
/** The lengths of the texts given to prettyJson (the real one still runs). */
const indented = vi.hoisted(() => ({ lengths: [] as number[] }));
vi.mock("../grid/prettyJson", async (original) => {
  const real = await original<typeof import("../grid/prettyJson")>();
  return {
    prettyJson: (raw: string) => {
      indented.lengths.push(raw.length);
      return real.prettyJson(raw);
    },
  };
});
// CodeMirror measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const v = strings.keyTab.viewer;
const size = strings.keyTab.bytes;
const KEY: ObjectRef = { schema: "db3", name: "user:1" };

/** Base64 of raw bytes given one character per byte. */
const raw = (binary: string): string => btoa(binary);
const utf8 = (s: string): string => raw(String.fromCharCode(...new TextEncoder().encode(s)));
const reply = (base64: string, over: Partial<StringValue> = {}): StringValue => ({
  len: atob(base64).length,
  base64,
  truncated: false,
  ...over,
});

/** A promise settled by hand, to order the answers. */
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const mount = (object: ObjectRef = KEY, version = 1) => {
  const view = render(<StringViewer workspaceId="w1" object={object} version={version} />);
  return {
    ...view,
    show: (o: ObjectRef, ver = version, ws = "w1") => view.rerender(<StringViewer workspaceId={ws} object={o} version={ver} />),
  };
};
const formatTab = (f: "text" | "json" | "hex") => screen.getByRole("tab", { name: v.format[f] });
const selected = () => screen.getAllByRole("tab").find((t) => t.getAttribute("aria-selected") === "true")?.textContent;
/** The text of the read-only editor (the whole document, not only the lines drawn). */
const editorText = () => {
  const view = EditorView.findFromDOM(screen.getByRole("textbox", { name: v.value }));
  if (!view) throw new Error("no editor");
  return view.state.doc.toString();
};
const hexText = () => screen.getByLabelText(v.value).textContent ?? "";
const notes = () => screen.getByRole("status").textContent ?? "";

beforeEach(() => {
  vi.resetAllMocks();
  indented.lengths = [];
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
});

test("switches_text_json_hex: the view is chosen from the bytes, then by the user", async () => {
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(utf8('{"b":12345678901234567890,"a":[1]}')));
  mount();
  await waitFor(() => expect(selected()).toBe(v.format.json));
  expect(ipc.keyStringValue).toHaveBeenCalledWith("w1", KEY, false);
  expect(editorText()).toBe('{\n  "b": 12345678901234567890,\n  "a": [\n    1\n  ]\n}');
  fireEvent.click(formatTab("text"));
  expect(selected()).toBe(v.format.text);
  expect(editorText()).toBe('{"b":12345678901234567890,"a":[1]}');
  fireEvent.click(formatTab("hex"));
  expect(hexText().split("\n")[0]).toBe("00000000  7b 22 62 22 3a 31 32 33  34 35 36 37 38 39 30 31  |{\"b\":12345678901|");
  // The arrows move between the three views, the focus with them.
  fireEvent.keyDown(formatTab("hex"), { key: "ArrowRight" });
  expect(selected()).toBe(v.format.text);
  expect(formatTab("text")).toHaveFocus();
  fireEvent.keyDown(formatTab("text"), { key: "ArrowLeft" });
  expect(selected()).toBe(v.format.hex);
  // One tab stop: the selected view.
  expect(screen.getAllByRole("tab").map((t) => t.tabIndex)).toEqual([-1, -1, 0]);
  expect(screen.getByRole("tabpanel")).toHaveAccessibleName(v.format.hex);
});

test("plain text opens as Text, read-only and not editable; a scalar is not JSON", async () => {
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(utf8("42")));
  mount();
  await waitFor(() => expect(selected()).toBe(v.format.text));
  expect(editorText()).toBe("42");
  const box = screen.getByRole("textbox", { name: v.value });
  expect(box).toHaveAttribute("contenteditable", "false");
  expect(box).toHaveAttribute("aria-readonly", "true");
  expect(box).toHaveAttribute("tabindex", "0");
  // Asked for as JSON all the same: said, and shown as text.
  fireEvent.click(formatTab("json"));
  expect(notes()).toContain(v.notJson);
  expect(editorText()).toBe("42");
});

test("binary opens as Hex with the grid's binary wording; as Text its bytes are escaped, never lost", async () => {
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(raw("\x00\xffa\\b\n\xc3")));
  mount();
  await waitFor(() => expect(selected()).toBe(v.format.hex));
  expect(hexText()).toMatch(/^00000000 {2}00 ff 61 5c 62 0a c3 +\|\.\.a\\b\.\.\|$/);
  expect(notes()).toContain(strings.grid.binary(7, "00ff615c620ac3"));
  fireEvent.click(formatTab("text"));
  expect(editorText()).toBe("\\x00\\xffa\\\\b\\x0a\\xc3");
  expect(notes()).toContain(v.notUtf8);
});

test("markup_and_urls_are_text: a value is never parsed as HTML nor turned into a link", async () => {
  const hostile = '<img src=x onerror="alert(1)"><script>alert(2)</script> https://example.com/ <a href="javascript:1">x</a>';
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(utf8(hostile)));
  const { container } = mount();
  await waitFor(() => expect(selected()).toBe(v.format.text));
  expect(editorText()).toBe(hostile);
  expect(screen.getByRole("textbox", { name: v.value })).toHaveTextContent(hostile, { normalizeWhitespace: false });
  expect(container.querySelector("img, script, a, iframe")).toBeNull();
  fireEvent.click(formatTab("hex"));
  expect(container.querySelector("img, script, a, iframe")).toBeNull();
  fireEvent.click(formatTab("json"));
  expect(container.querySelector("img, script, a, iframe")).toBeNull();
});

test("no source of the key tab injects markup (no dangerouslySetInnerHTML, innerHTML or insertAdjacentHTML)", () => {
  const dir = join(process.cwd(), "src/features/keys");
  const sources = readdirSync(dir).filter((f) => /\.tsx?$/.test(f) && !/\.test\.tsx?$/.test(f));
  expect(sources).toEqual(expect.arrayContaining(["KeyTab.tsx", "KeyHeader.tsx", "StringViewer.tsx", "KeyDeleteDialog.tsx"]));
  for (const f of sources) {
    expect(readFileSync(join(dir, f), "utf8"), f).not.toMatch(/dangerouslySetInnerHTML|innerHTML|insertAdjacentHTML|document\.write/);
  }
});

test("truncated_note: the first MiB of a longer value says so and offers the whole value", async () => {
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(raw("a".repeat(PREVIEW_BYTES)), { len: 3 * PREVIEW_BYTES, truncated: true }));
  mount();
  await waitFor(() => expect(notes()).toContain(v.partial("1 MiB", "3 MiB")));
  expect(selected()).toBe(v.format.text);
  expect(editorText()).toHaveLength(PREVIEW_BYTES);
  expect(screen.getByRole("button", { name: v.loadWhole })).not.toHaveAttribute("aria-disabled");
});

test("load_whole_value: asked once with full, off with the reason while it loads, then the whole value", async () => {
  const whole = deferred<StringValue>();
  vi.mocked(ipc.keyStringValue).mockImplementation((_w, _o, full) =>
    full ? whole.promise : Promise.resolve(reply(raw("a".repeat(PREVIEW_BYTES)), { len: PREVIEW_BYTES + 5, truncated: true })),
  );
  mount();
  const button = await screen.findByRole("button", { name: v.loadWhole });
  fireEvent.click(button);
  expect(ipc.keyStringValue).toHaveBeenLastCalledWith("w1", KEY, true);
  expect(button).toHaveAttribute("aria-disabled", "true");
  expect(button.getAttribute(TIP_ATTR)).toBe(v.loadingWhole);
  expect(notes()).toBe(v.loadingWhole);
  // A second press while it loads sends nothing.
  fireEvent.click(button);
  fireEvent.click(button);
  expect(vi.mocked(ipc.keyStringValue).mock.calls.filter((c) => c[2])).toHaveLength(1);
  await act(async () => whole.resolve(reply(raw("a".repeat(PREVIEW_BYTES) + "tail!"))));
  expect(editorText()).toHaveLength(PREVIEW_BYTES + 5);
  expect(editorText().endsWith("tail!")).toBe(true);
  expect(screen.queryByRole("button", { name: v.loadWhole })).toBeNull();
  expect(notes()).toBe("");
});

test("never_more_than_the_cap: bytes beyond what was asked are neither kept nor drawn", async () => {
  // A reply longer than the first MiB it was asked for, and not marked truncated.
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(raw("a".repeat(PREVIEW_BYTES) + "b".repeat(4096))));
  mount();
  await waitFor(() => expect(selected()).toBe(v.format.text));
  expect(editorText()).toHaveLength(PREVIEW_BYTES);
  expect(editorText().includes("b")).toBe(false);
  expect(notes()).toContain(v.partial("1 MiB", size(PREVIEW_BYTES + 4096)));
  // The viewer asked for the first part only; the whole value needs the user's press.
  expect(vi.mocked(ipc.keyStringValue).mock.calls.map((c) => c[2])).toEqual([false]);
});

test("a value over 16 MiB keeps its first MiB only: a note, no Load whole value", async () => {
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(utf8("start"), { len: WHOLE_BYTES + 1, truncated: true }));
  mount();
  await waitFor(() => expect(notes()).toContain(v.tooLarge("16 MiB")));
  expect(screen.queryByRole("button", { name: v.loadWhole })).toBeNull();
  expect(ipc.keyStringValue).toHaveBeenCalledTimes(1);
});

test("the hex view draws its first 64 KiB only and says so", async () => {
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(raw("\xff".repeat(HEX_VIEW_BYTES + 100))));
  mount();
  await waitFor(() => expect(selected()).toBe(v.format.hex));
  const lines = hexText().split("\n");
  expect(lines).toHaveLength(HEX_VIEW_BYTES / 16);
  expect(lines[lines.length - 1].startsWith("0000fff0 ")).toBe(true);
  expect(notes()).toContain(v.hexPartial("64 KiB"));
});

test("a first part cut inside a character is still text, not binary", async () => {
  const bytes = new TextEncoder().encode("héllo é");
  // Cut after the first byte of the last "é".
  const cut = String.fromCharCode(...bytes.subarray(0, bytes.length - 1));
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(raw(cut), { len: 500, truncated: true }));
  mount();
  await waitFor(() => expect(selected()).toBe(v.format.text));
  expect(editorText()).toBe("héllo ");
});

test("an empty string says so; a reply that is not base64 is an alert, not a crash", async () => {
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(""));
  const { show } = mount();
  expect(await screen.findByText(v.empty)).toBeInTheDocument();
  vi.mocked(ipc.keyStringValue).mockResolvedValue({ len: 3, base64: "***", truncated: false });
  show({ schema: "db3", name: "other" });
  expect(await screen.findByRole("alert")).toHaveTextContent(v.loadFailed(v.undecodable));
});

test("late_value_is_dropped: the answer for a key left behind never shows under another key, db or workspace", async () => {
  const first = deferred<StringValue>();
  const second = deferred<StringValue>();
  const third = deferred<StringValue>();
  vi.mocked(ipc.keyStringValue)
    .mockReturnValueOnce(first.promise)
    .mockReturnValueOnce(second.promise)
    .mockReturnValueOnce(third.promise)
    .mockResolvedValue(reply(utf8("fourth")));
  const { show, unmount } = mount({ schema: "db0", name: "k" });
  // Same name in another database: another key.
  show({ schema: "db1", name: "k" });
  expect(ipc.keyStringValue).toHaveBeenLastCalledWith("w1", { schema: "db1", name: "k" }, false);
  await act(async () => second.resolve(reply(utf8("from db1"))));
  expect(editorText()).toBe("from db1");
  await act(async () => first.resolve(reply(utf8("from db0"))));
  expect(editorText()).toBe("from db1");
  // The workspace reconnected under a new id while a refresh was in flight.
  show({ schema: "db1", name: "k" }, 2);
  show({ schema: "db1", name: "k" }, 2, "w2");
  expect(screen.getByRole("status")).toHaveTextContent(v.loading);
  await act(async () => third.reject({ kind: "connection", message: "lost" }));
  expect(screen.queryByRole("alert")).toBeNull();
  await waitFor(() => expect(editorText()).toBe("fourth"));
  // Closed with a request in flight: its answer lands nowhere.
  const last = deferred<StringValue>();
  vi.mocked(ipc.keyStringValue).mockReturnValue(last.promise);
  show({ schema: "db1", name: "k" }, 3, "w2");
  unmount();
  await act(async () => last.resolve(reply(utf8("too late"))));
  expect(screen.queryByText("too late")).toBeNull();
});

test("a refresh reads the value again, keeps the view chosen and the whole value once loaded", async () => {
  vi.mocked(ipc.keyStringValue).mockImplementation((_w, _o, full) =>
    Promise.resolve(
      full ? reply(utf8('{"n":2}')) : reply(utf8('{"n":1}'), { len: 9, truncated: true }),
    ),
  );
  const { show } = mount(KEY, 1);
  await waitFor(() => expect(editorText()).toBe('{"n":1}'));
  fireEvent.click(formatTab("hex"));
  show(KEY, 2);
  await waitFor(() => expect(ipc.keyStringValue).toHaveBeenCalledTimes(2));
  expect(selected()).toBe(v.format.hex);
  fireEvent.click(screen.getByRole("button", { name: v.loadWhole }));
  await waitFor(() => expect(hexText()).toContain("|{\"n\":2}|"));
  show(KEY, 3);
  await waitFor(() => expect(ipc.keyStringValue).toHaveBeenCalledTimes(4));
  expect(ipc.keyStringValue).toHaveBeenLastCalledWith("w1", KEY, true);
  // Another key starts from its own bytes: the first part, the view they call for.
  show({ schema: "db3", name: "other" }, 3);
  await waitFor(() => expect(ipc.keyStringValue).toHaveBeenLastCalledWith("w1", { schema: "db3", name: "other" }, false));
  await waitFor(() => expect(selected()).toBe(v.format.text));
});

test("a failed load is an alert with Retry; a failed whole load keeps the part shown", async () => {
  vi.mocked(ipc.keyStringValue).mockRejectedValueOnce({ kind: "query", message: "NOPERM" });
  mount();
  expect(await screen.findByRole("alert")).toHaveTextContent(v.loadFailed("NOPERM"));
  vi.mocked(ipc.keyStringValue).mockImplementation((_w, _o, full) =>
    full ? Promise.reject({ kind: "connection", message: "lost" }) : Promise.resolve(reply(utf8("part"), { len: 9000, truncated: true })),
  );
  fireEvent.click(screen.getByRole("button", { name: v.retry }));
  await waitFor(() => expect(editorText()).toBe("part"));
  fireEvent.click(screen.getByRole("button", { name: v.loadWhole }));
  expect(await screen.findByRole("alert")).toHaveTextContent(v.loadFailed("lost"));
  expect(editorText()).toBe("part");
  // The button is back: the whole value can be asked for again.
  expect(screen.getByRole("button", { name: v.loadWhole })).not.toHaveAttribute("aria-disabled");
});

test(
  "big_json_is_not_parsed: a 16 MiB JSON value loaded whole opens on Text with a note and never reaches JSON.parse or prettyJson",
  { timeout: 120_000 },
  async () => {
    // A valid JSON array of exactly 16 MiB: fifteen strings of a mebibyte, a line each (few
    // lines: jsdom lays nothing out, so the editor would draw millions of them).
    const line = '"' + "a".repeat(PREVIEW_BYTES - 4) + '",\n';
    const json = "[\n" + line.repeat(15) + '"end"]';
    const text = json + " ".repeat(WHOLE_BYTES - json.length);
    expect(text).toHaveLength(WHOLE_BYTES);
    const whole = reply(raw(text));
    const first = reply(raw(text.slice(0, PREVIEW_BYTES)), { len: WHOLE_BYTES, truncated: true });
    vi.mocked(ipc.keyStringValue).mockImplementation((_w, _o, full) => Promise.resolve(full ? whole : first));
    const parse = vi.spyOn(JSON, "parse");
    try {
      mount();
      fireEvent.click(await screen.findByRole("button", { name: v.loadWhole }));
      await waitFor(() => expect(screen.queryByRole("button", { name: v.loadWhole })).toBeNull(), { timeout: 60_000 });
      expect(selected()).toBe(v.format.text);
      expect(notes()).toContain(v.jsonTooLarge(size(JSON_VIEW_BYTES)));
      const editor = EditorView.findFromDOM(screen.getByRole("textbox", { name: v.value }));
      expect(editor?.state.doc.length).toBe(WHOLE_BYTES);
      // Asked for as JSON: the same text and the same note, still nothing parsed.
      fireEvent.click(formatTab("json"));
      expect(notes()).toContain(v.jsonTooLarge(size(JSON_VIEW_BYTES)));
      expect(notes()).not.toContain(v.notJson);
      expect(indented.lengths).toEqual([]);
      expect(parse.mock.calls.filter((c) => String(c[0]).length > JSON_VIEW_BYTES)).toEqual([]);
    } finally {
      parse.mockRestore();
    }
  },
);

test("JSON up to the limit is still indented; just over it, it is text with the note", async () => {
  const fits = '{"a":[' + "1,".repeat(1000) + "1]}";
  vi.mocked(ipc.keyStringValue).mockResolvedValue(reply(utf8(fits)));
  const { show } = mount();
  await waitFor(() => expect(selected()).toBe(v.format.json));
  expect(indented.lengths).toEqual([fits.length]);
  // One byte over the limit, loaded whole (not a first part).
  const over = "[" + " ".repeat(JSON_VIEW_BYTES - 2) + "1]";
  expect(over).toHaveLength(JSON_VIEW_BYTES + 1);
  indented.lengths = [];
  vi.mocked(ipc.keyStringValue).mockImplementation((_w, _o, full) =>
    Promise.resolve(full ? reply(raw(over)) : reply(raw(over.slice(0, PREVIEW_BYTES)), { len: over.length, truncated: true })),
  );
  show({ schema: "db3", name: "over" });
  fireEvent.click(await screen.findByRole("button", { name: v.loadWhole }));
  await waitFor(() => expect(notes()).toContain(v.jsonTooLarge(size(JSON_VIEW_BYTES))));
  expect(selected()).toBe(v.format.text);
  expect(indented.lengths).toEqual([]);
});
