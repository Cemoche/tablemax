import { type Completion, CompletionContext, type CompletionResult } from "@codemirror/autocomplete";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { LABEL_MAX, QUERY_OPERATORS, REFUSED_OPERATORS, fieldKey, queryCompletionSource } from "./queryCompletion";

/** The completion at the end of `doc` (or at `|`). */
function complete(
  doc: string,
  opts: { fields?: string[]; operators?: boolean; explicit?: boolean; onAsk?: () => void } = {},
): CompletionResult | null {
  const pos = doc.includes("|") ? doc.indexOf("|") : doc.length;
  const text = doc.replace("|", "");
  const source = queryCompletionSource({
    fields: () => opts.fields ?? [],
    operators: opts.operators ?? true,
    onAsk: opts.onAsk,
  });
  return source(new CompletionContext(EditorState.create({ doc: text }), pos, opts.explicit ?? false)) as CompletionResult | null;
}

/** Applies `option` of `result` in an editor holding `doc` (cursor at `|` or the end): the text after. */
function applied(doc: string, result: CompletionResult, option: Completion): string {
  const pos = doc.includes("|") ? doc.indexOf("|") : doc.length;
  const view = new EditorView({ state: EditorState.create({ doc: doc.replace("|", ""), selection: { anchor: pos } }) });
  const apply = option.apply;
  if (typeof apply !== "function") throw new Error("apply is a function");
  apply(view, option, result.from, pos);
  const out = view.state.doc.toString();
  view.destroy();
  return out;
}

const labels = (r: CompletionResult | null) => r?.options.map((o) => o.label) ?? [];

test("completion_offers_fields_and_operators", () => {
  const onAsk = vi.fn();
  const r = complete("{ st", { fields: ["_id", "status", "total"], onAsk });
  expect(labels(r)).toEqual(expect.arrayContaining(["_id", "status", "total"]));
  expect(r?.from).toBe(2);
  // The field sample is fetched when a completion is asked for.
  expect(onAsk).toHaveBeenCalled();
  const ops = complete("{ total: { $g", { fields: ["total"] });
  expect(labels(ops)).toEqual(expect.arrayContaining(["$gt", "$gte", "$in", "$elemMatch", "$getField", "$mod"]));
  expect(ops?.from).toBe("{ total: { ".length);
  // The projection and the sort complete names only.
  expect(labels(complete("{ $", { fields: ["a"], operators: false }))).toEqual(["a"]);
});

test("the operators that run code are never offered", () => {
  expect(QUERY_OPERATORS.filter((o) => REFUSED_OPERATORS.includes(o))).toEqual([]);
  for (const typed of ["{ $", "{ $w", "{ $f", "{ $a", '{ "$']) {
    const offered = labels(complete(typed, { explicit: true }));
    for (const refused of ["$where", "$function", "$accumulator"]) expect(offered).not.toContain(refused);
  }
});

test("names are offered where a key starts, not in a value", () => {
  expect(complete("{ a: 1, b", { fields: ["bb"] })).not.toBeNull();
  expect(complete("{ a: b", { fields: ["bb"] })).toBeNull();
  expect(complete("{ a: 'b", { fields: ["bb"] })).toBeNull();
  // A closing quote is not taken for an opening one.
  expect(complete('{ "a": 1, b', { fields: ["bb"] })?.from).toBe('{ "a": 1, '.length);
  // Nothing typed yet: only on demand.
  expect(complete("{ ", { fields: ["a"] })).toBeNull();
  expect(labels(complete("{ ", { fields: ["a"], explicit: true }))).toContain("a");
});

test("a suggestion inserts a quoted key when the name needs one", () => {
  expect(fieldKey("status")).toBe("status");
  expect(fieldKey("_id")).toBe("_id");
  expect(fieldKey('a"b')).toBe('"a\\"b"');
  expect(fieldKey("line\nbreak")).toBe('"line\\nbreak"');
  expect(fieldKey("with space")).toBe('"with space"');
  expect(fieldKey("null")).toBe('"null"');
  expect(fieldKey("été")).toBe('"été"');
  // Every quoted key reads back as the very name.
  for (const name of ['a"b', "x\\y", "tab\tname", "\u2028", "🙂", "a-b"]) {
    expect(JSON.parse(fieldKey(name)!)).toBe(name);
  }
});

test("R2: names no key can stand for are never offered (a path, an operator, empty)", () => {
  // Mirrors needs_get_field (driver/mongo/input.rs): MongoDB reads `a.b` as the path a → b
  // and `$where` / `$expr` as operators, so inserting them would read something else.
  for (const name of ["a.b", "$where", "$expr", "$x", "", "bad\ud800"]) expect(fieldKey(name)).toBeNull();
  const r = complete("{ ", { fields: ["a.b", "$where", "$expr", "", "ok"], explicit: true });
  const fieldsOffered = r?.options.filter((o) => o.type === "property").map((o) => o.label);
  expect(fieldsOffered).toEqual(["ok"]);
  // `$expr` is offered as the bar's own operator, `$where` never.
  expect(labels(r)).not.toContain("$where");
  // Inside a quote too.
  expect(labels(complete('{ "', { fields: ["a.b", "ok"], explicit: true }))).toEqual(expect.not.arrayContaining(["a.b"]));
  // The filter's operators are the bar's own list, never a server name.
  expect(labels(complete("{ $", { fields: ["$where"] })).filter((l) => l === "$where")).toEqual([]);
});

test("a name made to break out of its key is inserted as one quoted key", () => {
  const evil = 'x": 1, "y\\": "z';
  const r = complete("{ ", { fields: [evil], explicit: true })!;
  const option = r.options.find((o) => o.label === evil)!;
  expect(applied("{ ", r, option)).toBe(`{ ${JSON.stringify(evil)}`);
});

test("hidden and reordering characters of a name are shown as escapes, the name inserted as it is", () => {
  const rlo = "ab\u202Ecd";
  const r = complete("{ ", { fields: [rlo, "z\u200Bw"], explicit: true })!;
  const option = r.options.find((o) => o.label === rlo)!;
  expect(option.displayLabel).toBe("ab\\xe2\\x80\\xaecd");
  expect(r.options.find((o) => o.label === "z\u200Bw")?.displayLabel).toBe("z\\xe2\\x80\\x8bw");
  expect(applied("{ ", r, option)).toBe(`{ ${JSON.stringify(rlo)}`);
});

test("applying a suggestion writes the key, quoted inside a key the user started with a quote", () => {
  const fields = ["a b", "plain", 'q"uote'];
  const bare = complete("{ a", { fields })!;
  const spaced = bare.options.find((o) => o.label === "a b")!;
  expect(applied("{ a", bare, spaced)).toBe('{ "a b"');
  const plain = bare.options.find((o) => o.label === "plain")!;
  expect(applied("{ a", bare, plain)).toBe("{ plain");
  const quoted = complete('{ "q|"', { fields })!;
  expect(quoted.from).toBe(3);
  const q = quoted.options.find((o) => o.label === 'q"uote')!;
  // The opening quote typed and the closing one after the cursor are replaced, not doubled.
  expect(applied('{ "q|"', quoted, q)).toBe('{ "q\\"uote"');
});

test("server names that look like object members are plain names", () => {
  const r = complete("{ ", { fields: ["__proto__", "constructor", "toString", "hasOwnProperty"], explicit: true });
  expect(labels(r)).toEqual(expect.arrayContaining(["__proto__", "constructor", "toString", "hasOwnProperty"]));
  const proto = r!.options.find((o) => o.label === "__proto__")!;
  expect(applied("{ ", r!, proto)).toBe("{ __proto__");
});

test("a very long name is shown cut and inserted whole", () => {
  const long = "f".repeat(1024 * 1024);
  const r = complete("{ f", { fields: [long, "f"] })!;
  const option = r.options.find((o) => o.label === long)!;
  expect(option.displayLabel).toBe(`${"f".repeat(LABEL_MAX)}${strings.documents.cutMark}`);
  expect(applied("{ f", r, option)).toBe(`{ ${long}`);
  // Duplicates (a sampled field that is also a column) are offered once.
  expect(labels(complete("{ f", { fields: ["f", "f"] }))).toEqual(["f"]);
});
