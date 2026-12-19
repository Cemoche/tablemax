import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { ObjectRef } from "../../lib/types";
import { memberOf, rootSpan } from "./ejsonTree";
import { cellTarget, type DocTarget, type ValueTarget, ValueMenu } from "./ValueMenu";

vi.mock("../../lib/ipc");

const S = strings.documents.valueMenu;
const orders: ObjectRef = { schema: "shop", name: "orders" };
const text = `{
  "_id": {"$oid": "64b7f0c2a1b2c3d4e5f60718"},
  "total": 9007199254740993,
  "na‮me": "Ada​",
  "bin": {"$binary": {"base64": "AAEC", "subType": "00"}},
  "items": [
    {"a.b": 1}
  ],
  "sub": {
    "k": 1
  }
}`;
const doc: DocTarget = { id: '{"$oid":"64b7f0c2a1b2c3d4e5f60718"}', text };
const root = rootSpan(text)!;
const at = (name: string): ValueTarget => ({ path: [name], inArray: [false], value: { src: text, span: memberOf(text, root, name)! } });

let writeText: ReturnType<typeof vi.fn>;
beforeEach(() => {
  vi.resetAllMocks();
  writeText = vi.fn().mockResolvedValue(undefined);
});
afterEach(cleanup);

function open(target: ValueTarget | null, d: DocTarget = doc) {
  const onFilter = vi.fn();
  const onNotice = vi.fn();
  const onClose = vi.fn();
  // After userEvent.setup(), which puts its own clipboard in place.
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  render(
    <ValueMenu x={10} y={10} doc={d} target={target} workspaceId="w1" object={orders} onFilter={onFilter} onNotice={onNotice} onClose={onClose} />,
  );
  return { onFilter, onNotice, onClose };
}

test("filter by value: the value's own Extended JSON (an Int64 with all its digits) and its path", async () => {
  const user = userEvent.setup();
  const { onFilter, onClose } = open(at("total"));
  expect(screen.getByRole("menu", { name: S.label("total") })).toBeInTheDocument();
  await user.click(screen.getByRole("menuitem", { name: S.filter }));
  expect(onFilter).toHaveBeenCalledWith(["total"], "9007199254740993");
  expect(onClose).toHaveBeenCalled();
});

test("filter by value is off, with its reason, for what no filter can match", async () => {
  const user = userEvent.setup();
  // Binary (not a UUID): off.
  const { onFilter } = open(at("bin"));
  const off = screen.getByRole("menuitem", { name: S.filterOff(S.notFilterable(strings.documents.types.binary)) });
  expect(off).toHaveAttribute("aria-disabled", "true");
  await user.click(off);
  expect(onFilter).not.toHaveBeenCalled();
  cleanup();
  // An odd name inside an array: $getField would not look into it.
  const items = memberOf(text, root, "items")!;
  open({ path: ["items", "0", "a.b"], inArray: [false, true, false], value: { src: text, span: items } });
  expect(screen.getByRole("menuitem", { name: S.filterOff(S.oddNameInArray) })).toHaveAttribute("aria-disabled", "true");
  cleanup();
  // A table cell of an absent field, and of a document not loaded.
  open(cellTarget(text, "missing"));
  expect(screen.getByRole("menuitem", { name: S.filterOff(S.noValue) })).toBeInTheDocument();
  expect(screen.getByRole("menuitem", { name: `${S.copyValue} (${S.noValue})` })).toHaveAttribute("aria-disabled", "true");
  cleanup();
  open(cellTarget(null, "total"), { ...doc, text: null });
  expect(screen.getByRole("menuitem", { name: S.filterOff(S.notLoaded) })).toBeInTheDocument();
});

test("a top-level odd name is filterable: the backend reaches it with $getField", async () => {
  const user = userEvent.setup();
  const { onFilter } = open({ path: ["$x"], inArray: [false], value: { src: text, span: memberOf(text, root, "sub")! } });
  await user.click(screen.getByRole("menuitem", { name: S.filter }));
  expect(onFilter).toHaveBeenCalledWith(["$x"], '{\n    "k": 1\n  }');
});

test("copy value and copy field path: plain text, the raw characters, never the escaped display", async () => {
  const user = userEvent.setup();
  const { onNotice } = open(at("na‮me"));
  // The menu's title shows the escaped name.
  expect(screen.getByRole("menu", { name: S.label("na\\xe2\\x80\\xaeme") })).toBeInTheDocument();
  await user.click(screen.getByRole("menuitem", { name: S.copyValue }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("Ada​"));
  expect(onNotice).toHaveBeenCalledWith(S.copied);
  cleanup();
  // A path dot notation cannot write: a JSON array, indexes as numbers, and the notice says so.
  const second = open({ path: ["items", "0", "a.b"], inArray: [false, true, false], value: null });
  await user.click(screen.getByRole("menuitem", { name: S.copyPath }));
  await waitFor(() => expect(writeText).toHaveBeenLastCalledWith('["items",0,"a.b"]'));
  await waitFor(() => expect(second.onNotice).toHaveBeenCalledWith(S.copiedSegments));
  cleanup();
  const third = open({ path: ["items", "0", "sku"], inArray: [false, true, false], value: null });
  await user.click(screen.getByRole("menuitem", { name: S.copyPath }));
  await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("items.0.sku"));
  await waitFor(() => expect(third.onNotice).toHaveBeenCalledWith(S.copiedDotted));
  cleanup();
  open(at("sub"));
  await user.click(screen.getByRole("menuitem", { name: S.copyValue }));
  await waitFor(() => expect(writeText).toHaveBeenLastCalledWith('{\n  "k": 1\n}'));
});

test("copy_document_in_three_formats: relaxed from the page, canonical and shell from the server", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.documentGet).mockImplementation(async (_w, _o, _id, f) => `<${f}>`);
  open(null);
  expect(screen.getByRole("menu", { name: S.documentLabel })).toBeInTheDocument();
  expect(screen.queryByRole("menuitem", { name: S.filter })).toBeNull();
  await user.click(screen.getByRole("menuitem", { name: S.copyRelaxed }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith(text));
  expect(ipc.documentGet).not.toHaveBeenCalled();
  cleanup();
  open(null);
  await user.click(screen.getByRole("menuitem", { name: S.copyCanonical }));
  await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("<canonicalJson>"));
  expect(ipc.documentGet).toHaveBeenLastCalledWith("w1", orders, doc.id, "canonicalJson");
  cleanup();
  open(null);
  await user.click(screen.getByRole("menuitem", { name: S.copyShell }));
  await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("<shell>"));
  cleanup();
  // A deferred document: relaxed comes from the server too.
  open(null, { ...doc, text: null });
  await user.click(screen.getByRole("menuitem", { name: S.copyRelaxed }));
  await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("<relaxedJson>"));
  cleanup();
  // No _id in the result: only the page's own text can be copied.
  open(null, { id: "", text });
  expect(screen.getByRole("menuitem", { name: `${S.copyCanonical} (${S.noId})` })).toHaveAttribute("aria-disabled", "true");
  expect(screen.getByRole("menuitem", { name: S.copyRelaxed })).not.toHaveAttribute("aria-disabled");
});

test("a refused clipboard is reported", async () => {
  const user = userEvent.setup();
  writeText.mockRejectedValue({ kind: "io", message: "denied" });
  const { onNotice } = open(at("total"));
  await user.click(screen.getByRole("menuitem", { name: S.copyValue }));
  await waitFor(() => expect(onNotice).toHaveBeenCalledWith(S.copyFailed("denied")));
});
