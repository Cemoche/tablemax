import { beforeEach, expect, test } from "vitest";
import { CHILD_PAGE, DocReader, readerWork, type Span } from "./ejsonTree";

// The tree's cost, counted in characters the reader steps over (not wall time, which says
// nothing on a loaded machine). Each case opens what a user would open, the way
// DocumentTreeView asks for it: a level's first page of children, then each child's info.
// The bound: a small multiple of the document's length, whatever its shape.

const K = 4;

beforeEach(() => {
  readerWork.chars = 0;
});

/** Opens `span` as the tree does: its first page of children, and each one's info. */
function open(r: DocReader, span: Span, limit = CHILD_PAGE) {
  const { children, total } = r.children(span, limit);
  for (const c of children) r.info(c.value);
  return { children, total };
}

/** The document row (its `_id` and its info), then the root opened. */
function openRoot(r: DocReader) {
  const root = r.root!;
  expect(root).not.toBeNull();
  r.info(root);
  return open(r, root);
}

/** "… N more" clicked until every child of `span` is shown. */
function pageAll(r: DocReader, span: Span) {
  let limit = CHILD_PAGE;
  let { children, total } = open(r, span, limit);
  while (children.length < total) {
    limit += CHILD_PAGE;
    ({ children, total } = open(r, span, limit));
  }
  return total;
}

function report(name: string, src: string) {
  const ratio = readerWork.chars / src.length;
  // Kept in the test output: the PR quotes these numbers.
  console.info(`[cost] ${name}: ${readerWork.chars} chars read for ${src.length} (×${ratio.toFixed(2)})`);
  return ratio;
}

test("cost: 200 nested levels over a long string, every level opened", () => {
  let src = JSON.stringify("x".repeat(1 << 20));
  for (let i = 0; i < 200; i++) src = `{"a${i}": ${src}}`;
  const r = new DocReader(src);
  let { children } = openRoot(r);
  for (let i = 0; i < 199; i++) ({ children } = open(r, children[0].value));
  expect(children[0].value.kind).toBe("string");
  expect(report("deep 200 + 1 MiB string", src)).toBeLessThan(K);
});

test("cost: 50,000 keys at one level, every page shown", () => {
  const o: Record<string, number> = {};
  for (let i = 0; i < 50_000; i++) o[`k${i}`] = i;
  const src = JSON.stringify(o);
  const r = new DocReader(src);
  openRoot(r);
  expect(pageAll(r, r.root!)).toBe(50_000);
  expect(report("wide 50,000 keys", src)).toBeLessThan(K);
});

test("cost: a 100,000-element array, every page shown", () => {
  const src = JSON.stringify({ arr: Array.from({ length: 100_000 }, (_, i) => ({ i, s: "v" })) });
  const r = new DocReader(src);
  const { children } = openRoot(r);
  expect(pageAll(r, children[0].value)).toBe(100_000);
  expect(report("array 100,000", src)).toBeLessThan(K);
});

test("cost: deep × wide, 50 levels of 1,000 keys, the nested one opened at each level", () => {
  let inner: unknown = 1;
  for (let d = 0; d < 50; d++) {
    const o: Record<string, unknown> = { next: inner };
    for (let i = 0; i < 999; i++) o[`k${i}`] = "value";
    inner = o;
  }
  const src = JSON.stringify(inner);
  const r = new DocReader(src);
  let { children } = openRoot(r);
  for (let d = 0; d < 49; d++) ({ children } = open(r, children[0].value));
  expect(children[0].key).toBe("next");
  expect(report("deep 50 × wide 1,000", src)).toBeLessThan(K);
});

test("cost: long strings side by side", () => {
  const o: Record<string, string> = {};
  for (let i = 0; i < 50; i++) o[`s${i}`] = "y".repeat(200_000);
  const src = JSON.stringify({ wrap: o });
  const r = new DocReader(src);
  const { children } = openRoot(r);
  open(r, children[0].value);
  expect(report("50 strings of 200 KB", src)).toBeLessThan(K);
});
