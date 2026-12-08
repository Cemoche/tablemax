import { expect, test } from "vitest";
import { fuzzyScore, rank } from "./fuzzy";

const order = (query: string, names: string[]) => rank(names, query, (n) => n, 100).items;

test("an empty query matches everything alike; no match scores 0", () => {
  expect(fuzzyScore("", "users")).toBe(1);
  expect(fuzzyScore("   ", "users")).toBe(1);
  expect(fuzzyScore("xyz", "users")).toBe(0);
  expect(fuzzyScore("usersx", "users")).toBe(0);
});

test("exact beats prefix beats substring beats in-order letters, case aside", () => {
  const exact = fuzzyScore("Users", "users");
  const prefix = fuzzyScore("use", "users");
  const inside = fuzzyScore("ser", "users");
  const letters = fuzzyScore("urs", "users");
  expect(exact).toBeGreaterThan(prefix);
  expect(prefix).toBeGreaterThan(inside);
  expect(inside).toBeGreaterThan(letters);
  expect(letters).toBeGreaterThan(0);
  // Shorter wins within a tier.
  expect(fuzzyScore("use", "users")).toBeGreaterThan(fuzzyScore("use", "users_archive"));
});

test("user_acc_space: a space, _ or - in the query matches any of them in the name (#41)", () => {
  expect(fuzzyScore("user acc", "user_account")).toBeGreaterThan(0);
  expect(fuzzyScore("user_acc", "user account")).toBeGreaterThan(0);
  expect(fuzzyScore("user-acc", "user__account")).toBeGreaterThan(0);
  // As good as typing the name's own separator.
  expect(fuzzyScore("user acc", "user_account")).toBe(fuzzyScore("user_acc", "user_account"));
  expect(order("user acc", ["account_user", "user_account", "users"])).toEqual(["user_account"]);
  // A space may also match a word start (camelCase) or nothing.
  expect(order("user acc", ["account_user", "userAccount", "useraccount"])).toEqual(["userAccount", "useraccount"]);
});

test("a query of separators only is no empty query: it finds the names holding it (#41)", () => {
  expect(fuzzyScore("_", "users")).toBe(0);
  expect(fuzzyScore("_", "user_account")).toBeGreaterThan(0);
  expect(order("_", ["users", "order_items", "orders"])).toEqual(["order_items"]);
  expect(fuzzyScore("-", "user_account")).toBe(0);
});

test("word_boundary: letters starting the name's words rank first (#41)", () => {
  // "ua": u-ser a-ccount (both word starts) before u-rb-a-n.
  expect(order("ua", ["urban", "user_account"])).toEqual(["user_account", "urban"]);
  // A letter inside a word counts less than one starting it.
  expect(order("ua", ["user_xaccount", "user_account"])).toEqual(["user_account", "user_xaccount"]);
  // camelCase and digits start words too.
  expect(order("oi", ["ordinal", "orderItems"])).toEqual(["orderItems", "ordinal"]);
  // A substring at a word start beats one inside a word.
  expect(order("item", ["xitems", "order_items"])).toEqual(["order_items", "xitems"]);
  expect(fuzzyScore("acc", "user_account")).toBeGreaterThan(fuzzyScore("acc", "useraccount"));
  // Word starts help, they never lift a match above a better tier.
  expect(fuzzyScore("ua", "uaxx")).toBeGreaterThan(fuzzyScore("ua", "user_account"));
});

test("rank keeps the best `limit`, best first, ties in input order, and counts every match", () => {
  const r = rank(["b_x", "a_x", "x", "zzz"], "x", (n) => n, 2);
  expect(r.items).toEqual(["x", "b_x"]);
  expect(r.total).toBe(3);
  expect(rank(["b", "a"], "", (n) => n, 10).items).toEqual(["b", "a"]);
});
