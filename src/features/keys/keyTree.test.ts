import { expect, test } from "vitest";
import type { KeyEntry } from "../../lib/types";
import { type KeyNode, MAX_TREE_DEPTH, buildKeyTree, flattenTree, rowId, splitKey } from "./keyTree";

const entry = (key: string, kind = "string"): KeyEntry => ({ key, kind, ttlMs: null });
const tree = (keys: string[], separator = ":") => buildKeyTree(keys.map((k) => entry(k)), separator);
/** "name/" for a namespace, "name" for a key, in order. */
const names = (node: KeyNode) => node.children.map((c) => (c.key === null ? `${c.name}/` : c.name));
const child = (node: KeyNode, name: string, folder: boolean) =>
  node.children.find((c) => c.name === name && (c.key === null) === folder)!;

test("groups_by_separator_folders_first: namespaces before keys, each in name order", () => {
  const root = tree(["zeta", "user:2", "alpha", "user:1", "cart:9:items", "user:10"]);
  expect(names(root)).toEqual(["cart/", "user/", "alpha", "zeta"]);
  const user = child(root, "user", true);
  expect(names(user)).toEqual(["1", "10", "2"]);
  expect(user.path).toBe("user:");
  expect(names(child(child(root, "cart", true), "9", true))).toEqual(["items"]);
  // A key row holds the entry of the scan, whole name included.
  expect(child(user, "10", false).key).toEqual(entry("user:10"));
  expect(child(user, "10", false).path).toBe("user:10");
});

test("key_that_is_also_a_prefix: a namespace and a key of the same name", () => {
  const root = tree(["a:b", "a:b:c", "a"]);
  expect(names(root)).toEqual(["a/", "a"]);
  const a = child(root, "a", true);
  expect(names(a)).toEqual(["b/", "b"]);
  expect(child(a, "b", false).key?.key).toBe("a:b");
  expect(names(child(a, "b", true))).toEqual(["c"]);
  // Two rows, two ids.
  expect(rowId(child(a, "b", true))).not.toBe(rowId(child(a, "b", false)));
});

test("empty_segment_named: empty pieces are nodes of their own, apart from a piece spelled (empty)", () => {
  const root = tree(["a::b", "a:(empty):b", "a:", "", ":x"]);
  // The empty name sorts first; the key "" is a key row with an empty name.
  expect(names(root)).toEqual(["/", "a/", ""]);
  const a = child(root, "a", true);
  expect(names(a)).toEqual(["/", "(empty)/", ""]);
  expect(child(a, "", true).path).toBe("a::");
  expect(child(a, "", false).key?.key).toBe("a:");
  expect(child(root, "", false).key?.key).toBe("");
  // "a:" the namespace and "a:" the key share a path, not an id.
  expect(rowId(a)).toBe("f:a:");
  expect(rowId(child(a, "", false))).toBe("k:a:");
});

test("flat_without_separator: an empty separator (or one with a backslash) lists the keys as they are", () => {
  const root = tree(["b:1", "a:2", "a:1"], "");
  expect(names(root)).toEqual(["a:1", "a:2", "b:1"]);
  expect(names(tree(["b\\\\1", "a\\\\2"], "\\"))).toEqual(["a\\\\2", "b\\\\1"]);
});

test("a longer separator, and a separator found inside an escape, which is not in the key", () => {
  expect(names(tree(["a::b", "a::c", "a:d"], "::"))).toEqual(["a/", "a:d"]);
  // "\x00" holds no "x" and no "0" of the key; "\\" then "x" is a backslash and a real x.
  expect(splitKey("a\\x00b", "x", 8)).toEqual(["a\\x00b"]);
  expect(splitKey("a\\x00b", "0", 8)).toEqual(["a\\x00b"]);
  expect(splitKey("a\\x00a", "0a", 8)).toEqual(["a\\x00a"]);
  expect(splitKey("a\\\\xb", "x", 8)).toEqual(["a\\\\", "b"]);
  expect(splitKey("p\\x00:q:r\\xff:s", ":", 8)).toEqual(["p\\x00", "q", "r\\xff", "s"]);
});

test("counts_loaded_keys: a namespace counts the loaded keys under it", () => {
  const root = tree(["user:1", "user:2", "user:x:1", "cart:1", "solo"]);
  expect(root.count).toBe(5);
  expect(child(root, "user", true).count).toBe(3);
  expect(child(child(root, "user", true), "x", true).count).toBe(1);
  expect(child(root, "solo", false).count).toBe(1);
});

test("flatten_respects_expanded: closed namespaces hide their rows; level, set and parent of each row", () => {
  const root = tree(["user:1", "user:x:1", "cart:1", "solo"]);
  const label = (rows: ReturnType<typeof flattenTree>) => rows.map((r) => `${r.level} ${rowId(r.node)}`);
  expect(label(flattenTree(root, new Set()))).toEqual(["1 f:cart:", "1 f:user:", "1 k:solo"]);
  const rows = flattenTree(root, new Set(["user:", "user:x:"]));
  expect(label(rows)).toEqual(["1 f:cart:", "1 f:user:", "2 f:user:x:", "3 k:user:x:1", "2 k:user:1", "1 k:solo"]);
  expect(rows.map((r) => r.expanded)).toEqual([false, true, true, false, false, false]);
  expect(rows.map((r) => r.parent)).toEqual([-1, -1, 1, 2, 1, -1]);
  expect(rows.map((r) => `${r.posInSet}/${r.setSize}`)).toEqual(["1/3", "2/3", "1/2", "1/1", "2/2", "3/3"]);
  // An open namespace under a closed one stays hidden.
  expect(label(flattenTree(root, new Set(["user:x:"])))).toEqual(["1 f:cart:", "1 f:user:", "1 k:solo"]);
});

test("depth_is_capped: a:a:a:… × 10,000 gives a few levels, the rest stays in the key's name", () => {
  const deep = `${"a:".repeat(10_000)}a`;
  const root = tree([deep, "a:b"]);
  const everything = new Set<string>();
  for (let n = 1; n <= MAX_TREE_DEPTH; n++) everything.add("a:".repeat(n));
  const rows = flattenTree(root, everything);
  expect(Math.max(...rows.map((r) => r.level))).toBe(MAX_TREE_DEPTH + 1);
  expect(rows).toHaveLength(MAX_TREE_DEPTH + 2);
  const leaf = rows.find((r) => r.node.key?.key === deep)!;
  expect(leaf.level).toBe(MAX_TREE_DEPTH + 1);
  expect(leaf.node.name).toBe(`${"a:".repeat(10_000 - MAX_TREE_DEPTH)}a`);
  // Many such keys, megabyte names: still no deep nesting and no stack overflow.
  const many = Array.from({ length: 200 }, (_, i) => `${"a:".repeat(5_000)}${i}`);
  const big = tree([...many, `${"x".repeat(1_000_000)}:${"y:".repeat(100_000)}`]);
  const all = flattenTree(big, new Set(Array.from({ length: MAX_TREE_DEPTH }, (_, n) => "a:".repeat(n + 1))));
  expect(Math.max(...all.map((r) => r.level))).toBe(MAX_TREE_DEPTH + 1);
});

test("folders_are_capped: past the limit, keys are listed under the deepest namespace that exists", () => {
  const keys = ["c:2", "a:1", "b:1", "c:1", "a:x:2", "a:x:y:3"].map((k) => entry(k));
  const root = buildKeyTree(keys, ":", { maxFolders: 2 });
  // In name order a/ and a:x/ come first and are the two namespaces; the other keys keep
  // the rest of their name in their row.
  expect(names(root)).toEqual(["a/", "b:1", "c:1", "c:2"]);
  const a = child(root, "a", true);
  expect(names(a)).toEqual(["x/", "1"]);
  expect(names(child(a, "x", true))).toEqual(["2", "y:3"]);
  expect(child(child(a, "x", true), "y:3", false).key?.key).toBe("a:x:y:3");
  expect([root.count, a.count, child(a, "x", true).count]).toEqual([6, 3, 2]);
});

test("the order of the keys given does not matter, and the array is left as it was", () => {
  const given = ["user:2", "zeta", "user:1", "a-b:1", "a:1", "a", "user:x:1", "a:0"];
  const keys = given.map((k) => entry(k));
  const root = buildKeyTree(keys, ":");
  expect(keys.map((k) => k.key)).toEqual(given);
  // "a-b:" sorts before "a:" as a prefix, yet the namespaces are in name order.
  expect(names(root)).toEqual(["a/", "a-b/", "user/", "a", "zeta"]);
  expect(names(child(root, "a", true))).toEqual(["0", "1"]);
  expect(names(child(root, "user", true))).toEqual(["x/", "1", "2"]);
  expect(JSON.stringify(buildKeyTree([...keys].reverse(), ":"))).toBe(JSON.stringify(root));
});

test("a tree of 100,000 keys is built and flattened without recursion", () => {
  const keys = Array.from({ length: 100_000 }, (_, i) => entry(`ns${i % 1000}:sub${i % 7}:key${i}`));
  const root = buildKeyTree(keys, ":");
  expect(root.count).toBe(100_000);
  expect(root.children).toHaveLength(1000);
  const rows = flattenTree(root, new Set(root.children.map((c) => c.path)));
  expect(rows).toHaveLength(1000 + 7000);
});
