import { afterEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { CellValue } from "../../lib/types";
import {
  COPY_LOAD_MAX_CELLS,
  COPY_LOAD_MAX_CHARS,
  type CutCell,
  PREVIEW_CHARS,
  SUPERSEDED,
  copyRefusal,
  loadWhole,
  writeWhenReady,
} from "./fullCopy";

const long = (len: number): CellValue => ({ t: "longText", v: { preview: "abc", len } });
const cut = (value: CellValue, load: CutCell["load"] = async () => ({ t: "text", v: "whole" })): CutCell => ({
  at: [0, 0],
  value,
  load,
});
const R = strings.grid.copyRefused;

test("copy_refusal: binary, not loadable (Copy anyway offered), too many cells, too many characters; else none", () => {
  expect(copyRefusal([])).toBeNull();
  expect(copyRefusal([cut(long(20_000))])).toBeNull();
  // Binary: refused, and never offered as "Copy anyway" (a cut hex string is not the value).
  const bin = cut({ t: "bytes", v: { len: 100, hexPreview: "00" } }, null);
  expect(copyRefusal([cut(long(20_000), null), bin])).toEqual({ text: R.binary(1), anyway: false });
  expect(copyRefusal([cut(long(20_000)), cut(long(20_000), null)])).toEqual({
    text: R.notLoadable(2, PREVIEW_CHARS),
    anyway: true,
  });
  expect(copyRefusal([cut(long(20_000), null)], true)).toEqual({
    text: `${R.notLoadable(1, PREVIEW_CHARS)} ${R.openTableHint}`,
    anyway: true,
  });
  const many = Array.from({ length: COPY_LOAD_MAX_CELLS + 1 }, () => cut(long(20_000)));
  expect(copyRefusal(many)).toEqual({ text: R.tooMany(COPY_LOAD_MAX_CELLS + 1, COPY_LOAD_MAX_CELLS), anyway: false });
  expect(copyRefusal([cut(long(COPY_LOAD_MAX_CHARS))])).toBeNull();
  expect(copyRefusal([cut(long(COPY_LOAD_MAX_CHARS)), cut(long(1))])).toEqual({
    text: R.tooLarge(2, COPY_LOAD_MAX_CHARS),
    anyway: false,
  });
  // No message points to an export (no export UI yet).
  for (const t of [R.binary(1), R.notLoadable(1, 1), R.tooMany(2, 1), R.tooLarge(1, 1), R.valueTooLarge, R.failed("x")]) {
    expect(t.toLowerCase()).not.toContain("export");
  }
});

test("load_whole: replaces each cut cell by its whole value, one read at a time", async () => {
  const rows: CellValue[][] = [
    [{ t: "int", v: 1 }, long(20_000)],
    [{ t: "int", v: 2 }, long(30_000)],
  ];
  let running = 0;
  const load = (v: string) => async (): Promise<CellValue> => {
    expect(running).toBe(0);
    running++;
    await Promise.resolve();
    running--;
    return { t: "text", v };
  };
  const out = await loadWhole(
    rows,
    [
      { at: [0, 1], value: rows[0][1], load: load("A") },
      { at: [1, 1], value: rows[1][1], load: load("B") },
    ],
    () => true,
  );
  expect(out[0][1]).toEqual({ t: "text", v: "A" });
  expect(out[1][1]).toEqual({ t: "text", v: "B" });
  expect(rows[0][1]).toEqual(long(20_000)); // the page's rows are not changed
});

test("load_whole: a superseded copy stops; a value that comes back cut fails", async () => {
  let alive = true;
  const second = vi.fn(async (): Promise<CellValue> => ({ t: "text", v: "B" }));
  const first = async (): Promise<CellValue> => {
    alive = false;
    return { t: "text", v: "A" };
  };
  const rows: CellValue[][] = [[long(20_000), long(20_000)]];
  await expect(
    loadWhole(rows, [{ at: [0, 0], value: long(1), load: first }, { at: [0, 1], value: long(1), load: second }], () => alive),
  ).rejects.toBe(SUPERSEDED);
  expect(second).not.toHaveBeenCalled();
  await expect(loadWhole(rows, [{ at: [0, 0], value: long(1), load: async () => long(5) }], () => true)).rejects.toThrow(
    strings.grid.copyStillTruncated,
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

test("write_when_ready: through a ClipboardItem promise when the engine has one (WebKit's gesture rule)", async () => {
  const items: unknown[] = [];
  class Item {
    constructor(public data: Record<string, Promise<Blob>>) {}
  }
  vi.stubGlobal("ClipboardItem", Item);
  const write = vi.fn(async (list: Item[]) => {
    items.push(await list[0].data["text/plain"].then((b) => b.text()));
  });
  const writeText = vi.fn();
  Object.defineProperty(navigator, "clipboard", { value: { write, writeText }, configurable: true });
  let resolve!: (s: string) => void;
  const done = writeWhenReady(new Promise<string>((r) => (resolve = r)));
  // write() is called at once (inside the gesture), before the text is known.
  expect(write).toHaveBeenCalledTimes(1);
  resolve("whole value");
  await done;
  expect(items).toEqual(["whole value"]);
  expect(writeText).not.toHaveBeenCalled();
});

test("write_when_ready: writeText after the load without ClipboardItem; a rejected text writes nothing", async () => {
  vi.stubGlobal("ClipboardItem", undefined);
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  await writeWhenReady(Promise.resolve("whole"));
  expect(writeText).toHaveBeenCalledWith("whole");
  writeText.mockClear();
  await expect(writeWhenReady(Promise.reject(SUPERSEDED))).rejects.toBe(SUPERSEDED);
  expect(writeText).not.toHaveBeenCalled();
});

test("write_when_ready: ClipboardItem throwing at once falls back to writeText after the load", async () => {
  vi.stubGlobal(
    "ClipboardItem",
    class {
      constructor() {
        throw new TypeError("promise values are not supported");
      }
    },
  );
  const write = vi.fn();
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { write, writeText }, configurable: true });
  await writeWhenReady(Promise.resolve("whole"));
  expect(write).not.toHaveBeenCalled();
  expect(writeText).toHaveBeenCalledWith("whole");
});

test("write_when_ready: an unsupported item (TypeError) falls back to writeText once; NotAllowedError writes nothing", async () => {
  class Item {
    constructor(public data: Record<string, Promise<Blob>>) {}
  }
  vi.stubGlobal("ClipboardItem", Item);
  let failure: unknown = new TypeError("promise values are not supported");
  const write = vi.fn(async (list: Item[]) => {
    await list[0].data["text/plain"];
    throw failure;
  });
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { write, writeText }, configurable: true });
  await writeWhenReady(Promise.resolve("whole"));
  expect(writeText).toHaveBeenCalledTimes(1);
  expect(writeText).toHaveBeenCalledWith("whole");
  writeText.mockClear();
  // WebKit: the clipboard changed during the load. Never overwrite that newer content.
  failure = new DOMException("the clipboard changed", "NotAllowedError");
  await expect(writeWhenReady(Promise.resolve("whole"))).rejects.toBe(failure);
  expect(writeText).not.toHaveBeenCalled();
  failure = new DOMException("unsupported", "NotSupportedError");
  await writeWhenReady(Promise.resolve("whole"));
  expect(writeText).toHaveBeenCalledTimes(1);
  writeText.mockClear();
  await expect(writeWhenReady(Promise.reject(SUPERSEDED))).rejects.toBe(SUPERSEDED);
  expect(writeText).not.toHaveBeenCalled();
});
