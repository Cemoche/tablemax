import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { AccountSummary } from "../../lib/types";
import {
  LABEL_MAX,
  MAX_ACCOUNTS,
  MAX_ATTRIBUTES,
  MAX_PRIVILEGE_ROWS,
  MESSAGE_MAX,
  accountLabel,
  attributeRows,
  cutText,
  filterAccounts,
  kindLabel,
  limitationNote,
  readAccountDetail,
  readAccountList,
  readAccountRef,
  sameAccount,
  shownHost,
  shownMessage,
  shownName,
  shownText,
  typeAheadIndex,
} from "./accountRows";

const S = strings.users;

const account = (name: string, host: string | null = null, over: Partial<AccountSummary> = {}): AccountSummary => ({
  account: { name, host },
  kind: "user",
  system: false,
  locked: false,
  ...over,
});

test("filters_by_text_and_hides_system", () => {
  const list = [
    account("app", "%"),
    account("app", "localhost"),
    account("Reporting", "10.0.0.%"),
    account("mysql.sys", "localhost", { system: true }),
    account("readers", null, { kind: "role" }),
  ];
  const names = (text: string, showSystem = false) => filterAccounts(list, text, showSystem).map((a) => accountLabel(a.account));
  // System accounts are hidden until asked for.
  expect(names("")).toEqual(["app@%", "app@localhost", "Reporting@10.0.0.%", "readers"]);
  expect(names("", true)).toHaveLength(5);
  // By name, by host, or across the two; case and surrounding spaces ignored.
  expect(names("  REPORT ")).toEqual(["Reporting@10.0.0.%"]);
  expect(names("localhost")).toEqual(["app@localhost"]);
  expect(names("localhost", true)).toEqual(["app@localhost", "mysql.sys@localhost"]);
  expect(names("app@l")).toEqual(["app@localhost"]);
  // A hidden system account is not found by its name either.
  expect(names("mysql")).toEqual([]);
  expect(names("nobody")).toEqual([]);
  // The input is not changed.
  expect(list).toHaveLength(5);
});

test("attribute_rows_use_labels_and_fall_back_to_key", () => {
  expect(
    attributeRows([
      { key: "superuser", value: "true" },
      { key: "canLogin", value: "false" },
      { key: "connectionLimit", value: null },
      { key: "validUntil", value: "2027-01-01 00:00:00+00" },
      { key: "authPlugin", value: "caching_sha2_password" },
      { key: "somethingNew", value: "42" },
      { key: "ssl", value: "" },
    ]),
  ).toEqual([
    { label: S.attribute.superuser, value: S.yes },
    { label: S.attribute.canLogin, value: S.no },
    { label: S.attribute.connectionLimit, value: S.none },
    { label: S.attribute.validUntil, value: "2027-01-01 00:00:00+00" },
    { label: S.attribute.authPlugin, value: "caching_sha2_password" },
    // An unknown key is shown as it came, with its value.
    { label: "somethingNew", value: "42" },
    { label: S.attribute.ssl, value: S.none },
  ]);
  // "true" is a boolean only for the keys known to be one.
  expect(attributeRows([{ key: "defaultRole", value: "true" }])).toEqual([{ label: S.attribute.defaultRole, value: "true" }]);
  expect(attributeRows([{ key: "somethingNew", value: "false" }])).toEqual([{ label: "somethingNew", value: "false" }]);
});

test("an attribute key is never looked up in inherited properties: __proto__, constructor and the like are shown as text", () => {
  const keys = ["__proto__", "constructor", "toString", "hasOwnProperty", "valueOf", "prototype"];
  const rows = attributeRows(keys.map((key) => ({ key, value: "x" })));
  expect(rows).toEqual(keys.map((key) => ({ label: key, value: "x" })));
  for (const r of rows) expect(typeof r.label).toBe("string");
  // The same for the other tables keyed by the server's words.
  for (const key of keys) {
    expect(kindLabel(key)).toBe(key);
    expect(limitationNote(key)).toBe(S.limitationOther(key));
  }
  expect(kindLabel("user")).toBe(S.kind.user);
  expect(kindLabel("role")).toBe(S.kind.role);
  expect(limitationNote("ownAccountOnly")).toBe(S.limitation.ownAccountOnly);
  // A key made of hidden characters, or an empty one, is still a visible row.
  expect(attributeRows([{ key: "a‮b", value: "1" }])[0].label).toBe("a\\u{202E}b");
  expect(attributeRows([{ key: "", value: "1" }])[0].label).toBe(S.none);
});

test("account_label_with_host", () => {
  expect(accountLabel({ name: "app", host: "%" })).toBe("app@%");
  expect(accountLabel({ name: "postgres", host: null })).toBe("postgres");
  // An empty host is a host (MySQL), not an absent one.
  expect(accountLabel({ name: "app", host: "" })).toBe("app@");
  // The anonymous account says so instead of showing nothing.
  expect(accountLabel({ name: "", host: "localhost" })).toBe(`${S.anonymous}@localhost`);
  expect(shownName({ name: "", host: null })).toBe(S.anonymous);
  // The two parts are shown apart, each as given: nothing is split on "@".
  expect(shownName({ name: "a@b", host: "c@d" })).toBe("a@b");
  expect(shownHost({ name: "a@b", host: "c@d" })).toBe("c@d");
  expect(shownHost({ name: "x", host: null })).toBeNull();
});

test("same_account compares both parts exactly", () => {
  expect(sameAccount({ name: "app", host: "%" }, { name: "app", host: "%" })).toBe(true);
  expect(sameAccount({ name: "app", host: "%" }, { name: "app", host: "localhost" })).toBe(false);
  expect(sameAccount({ name: "app", host: null }, { name: "app", host: "" })).toBe(false);
  expect(sameAccount({ name: "App", host: null }, { name: "app", host: null })).toBe(false);
  expect(sameAccount({ name: "app ", host: null }, { name: "app", host: null })).toBe(false);
  expect(sameAccount(null, { name: "app", host: null })).toBe(false);
  expect(sameAccount(null, null)).toBe(false);
});

test("hidden_characters_are_written_out: controls, bidirectional and zero-width characters cannot hide or reorder a name", () => {
  // A right-to-left override would show "admin" for another name.
  expect(shownText("‮nimda")).toBe("\\u{202E}nimda");
  expect(shownText("ad​min")).toBe("ad\\u{200B}min");
  expect(shownText("a\u0000b\u001Bc\u007F")).toBe("a\\u{0}b\\u{1B}c\\u{7F}");
  expect(shownText("line\nbreak\ttab")).toBe("line\\u{A}break\\u{9}tab");
  expect(shownText("⁦x⁩﻿")).toBe("\\u{2066}x\\u{2069}\\u{FEFF}");
  // A no-break space is not a space; spaces at the ends cannot be seen.
  expect(shownText("a b")).toBe("a\\u{A0}b");
  expect(shownText(" admin  ")).toBe("\\u{20}admin\\u{20}\\u{20}");
  // A lone surrogate and a tag character.
  expect(shownText("a\uD800b")).toBe("a\\u{D800}b");
  expect(shownText("a\u{E0041}b")).toBe("a\\u{E0041}b");
  // Ordinary text is untouched: accents, other scripts, emoji, inner spaces, punctuation.
  for (const plain of ["app", "Zoë Müller", "почта", "用户", "علي", "a b", "o'brien", `x"y<z>&`, "DOMAIN\\user", "🙂"]) {
    expect(shownText(plain), plain).toBe(plain);
  }
  // Nothing hidden is left in a label.
  expect(accountLabel({ name: "‮evil", host: "‏%" })).toBe("\\u{202E}evil@\\u{200F}%");
});

test("long_text_is_cut: the start, then how long the whole is, never half a character", () => {
  const long = "n".repeat(LABEL_MAX + 50);
  expect(cutText(long, LABEL_MAX)).toBe(S.cut("n".repeat(LABEL_MAX), LABEL_MAX + 50));
  expect(cutText("n".repeat(LABEL_MAX), LABEL_MAX)).toBe("n".repeat(LABEL_MAX));
  expect(shownName({ name: long, host: null })).toBe(S.cut("n".repeat(LABEL_MAX), long.length));
  // A megabyte name costs a bounded label.
  const huge = "x".repeat(2_000_000);
  expect(accountLabel({ name: huge, host: huge }).length).toBeLessThan(2 * LABEL_MAX + 100);
  // The cut never leaves a lone surrogate.
  const pair = "a".repeat(LABEL_MAX - 1) + "🙂" + "b";
  expect(cutText(pair, LABEL_MAX)).toBe(S.cut("a".repeat(LABEL_MAX - 1), pair.length));
  // An error message is one bounded line.
  expect(shownMessage("permission denied\n  for table\tuser")).toBe("permission denied for table user");
  expect(shownMessage("e".repeat(50_000)).length).toBeLessThan(MESSAGE_MAX + 60);
  expect(shownMessage("bad ‮ name")).toBe("bad \\u{202E} name");
});

test("type_ahead: a character goes to the next row that starts with it, a longer text narrows, the search wraps", () => {
  const labels = ["alice@%", "app@%", "app@localhost", "bob", "Zed"];
  expect(typeAheadIndex(labels, -1, "a")).toBe(0);
  expect(typeAheadIndex(labels, 0, "a")).toBe(1);
  expect(typeAheadIndex(labels, 2, "a")).toBe(0);
  // The same character again steps on.
  expect(typeAheadIndex(labels, 0, "aa")).toBe(1);
  // A longer text keeps the current row while it matches, else the next match.
  expect(typeAheadIndex(labels, 1, "ap")).toBe(1);
  expect(typeAheadIndex(labels, 0, "ap")).toBe(1);
  expect(typeAheadIndex(labels, 1, "app@l")).toBe(2);
  expect(typeAheadIndex(labels, 0, "z")).toBe(4);
  expect(typeAheadIndex(labels, 0, "q")).toBe(-1);
  expect(typeAheadIndex(labels, 0, "")).toBe(-1);
  expect(typeAheadIndex([], 0, "a")).toBe(-1);
});

// ---- Reading the answers ----

test("read_account_list keeps the known fields only, in new objects", () => {
  const raw = {
    accounts: [
      { account: { name: "app", host: "%", password: "hunter2" }, kind: "user", system: false, locked: true, password: "hunter2" },
      { account: { name: "readers", host: null }, kind: "role", system: true, locked: false, authenticationString: "*ABC" },
    ],
    limitations: ["ownAccountOnly", "ownAccountOnly", 7, "somethingNew"],
    secret: "hunter2",
  };
  const list = readAccountList(raw);
  expect(list).toEqual({
    accounts: [
      { account: { name: "app", host: "%" }, kind: "user", system: false, locked: true },
      { account: { name: "readers", host: null }, kind: "role", system: true, locked: false },
    ],
    limitations: ["ownAccountOnly", "somethingNew"],
    cut: false,
  });
  expect(JSON.stringify(list)).not.toMatch(/hunter2|ABC|password|secret/i);
  expect(list?.accounts[0]).not.toBe(raw.accounts[0]);
  expect(list?.accounts[0].account).not.toBe(raw.accounts[0].account);
});

test("read_account_list refuses what is not a list, skips what is not an account, and keeps a bounded number", () => {
  for (const bad of [null, undefined, "x", 3, [], {}, { accounts: "no" }, { accounts: null }]) {
    expect(readAccountList(bad), JSON.stringify(bad)).toBeNull();
  }
  const odd = readAccountList({
    accounts: [null, 4, "x", {}, { account: null }, { account: { name: 5 } }, { account: { name: "a", host: 5 } }, { account: { name: "ok" } }],
  });
  // A missing host is no host; flags default to off; no limitation list is none.
  expect(odd).toEqual({ accounts: [{ account: { name: "ok", host: null }, kind: "user", system: false, locked: false }], limitations: [], cut: false });

  const many = Array.from({ length: MAX_ACCOUNTS + 5 }, (_, i) => ({ account: { name: `u${i}`, host: null }, kind: "user" }));
  const kept = readAccountList({ accounts: many, limitations: [] });
  expect(kept?.accounts).toHaveLength(MAX_ACCOUNTS);
  expect(kept?.cut).toBe(true);
  expect(readAccountList({ accounts: many.slice(0, MAX_ACCOUNTS) })?.cut).toBe(false);
});

test("read_account_ref gives the two parts as they came", () => {
  expect(readAccountRef({ name: " a@b ", host: "c@d", extra: 1 })).toEqual({ name: " a@b ", host: "c@d" });
  expect(readAccountRef({ name: "", host: "" })).toEqual({ name: "", host: "" });
  expect(readAccountRef({ name: "x", host: null })).toEqual({ name: "x", host: null });
  expect(readAccountRef({ host: "h" })).toBeNull();
  expect(readAccountRef("x@h")).toBeNull();
});

test("read_account_detail keeps the known fields of the account asked for, and nothing of another one", () => {
  const asked = { name: "app", host: "%" };
  const raw = {
    account: { name: "app", host: "%", password: "hunter2" },
    kind: "user",
    attributes: [
      { key: "authPlugin", value: "caching_sha2_password", hash: "$A$005$abc" },
      { key: "maxUserConnections", value: 5 },
      { key: "locked", value: true },
      { key: "ssl", value: { nested: "x" } },
      { value: "no key" },
    ],
    memberOf: [{ role: { name: "readers", host: null, password: "x" }, admin: true }, { role: null }],
    members: [],
    privileges: [
      { scope: "table", object: "shop.orders", column: null, privilege: "SELECT", grantable: false, via: null, extra: "hunter2" },
      { scope: "galaxy", object: null, privilege: "WARP", grantable: true, via: "owner" },
      { scope: 5, privilege: "x" },
    ],
    truncated: false,
    database: null,
    limitations: ["routinesHidden"],
    authenticationString: "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19",
  };
  const detail = readAccountDetail(raw, asked);
  expect(detail).toEqual({
    account: { name: "app", host: "%" },
    kind: "user",
    attributes: [
      { key: "authPlugin", value: "caching_sha2_password" },
      { key: "maxUserConnections", value: "5" },
      { key: "locked", value: "true" },
      { key: "ssl", value: null },
    ],
    attributesCut: false,
    memberOf: [{ role: { name: "readers", host: null }, admin: true }],
    members: [],
    privileges: [
      { scope: "table", object: "shop.orders", column: null, privilege: "SELECT", grantable: false, via: null },
      // A scope this version does not know is kept as it came, for the Privileges tab to show.
      { scope: "galaxy", object: null, column: null, privilege: "WARP", grantable: true, via: "owner" },
    ],
    truncated: false,
    database: null,
    limitations: ["routinesHidden"],
  });
  // (`caching_sha2_password` is a plugin's name: the key `password` is what must not be kept.)
  expect(JSON.stringify(detail)).not.toMatch(/hunter2|2470C0|\$A\$|"password"|"hash"|"extra"|authenticationString/i);

  // The detail of another account (another host, another case) is refused whole.
  expect(readAccountDetail({ ...raw, account: { name: "app", host: "localhost" } }, asked)).toBeNull();
  expect(readAccountDetail({ ...raw, account: { name: "App", host: "%" } }, asked)).toBeNull();
  for (const bad of [null, "x", [], {}, { account: "app@%" }]) expect(readAccountDetail(bad, asked)).toBeNull();
});

test("read_account_detail bounds what it keeps and says so", () => {
  const asked = { name: "r", host: null };
  const attributes = Array.from({ length: MAX_ATTRIBUTES + 3 }, (_, i) => ({ key: `k${i}`, value: "v" }));
  const privileges = Array.from({ length: MAX_PRIVILEGE_ROWS + 1 }, () => ({ scope: "global", privilege: "SELECT" }));
  const detail = readAccountDetail({ account: asked, kind: "role", attributes, privileges, truncated: false }, asked);
  expect(detail?.attributes).toHaveLength(MAX_ATTRIBUTES);
  expect(detail?.attributesCut).toBe(true);
  expect(detail?.privileges).toHaveLength(MAX_PRIVILEGE_ROWS);
  // Cut here or by the backend: truncated either way.
  expect(detail?.truncated).toBe(true);
  expect(readAccountDetail({ account: asked, truncated: true }, asked)?.truncated).toBe(true);
  // Absent parts are empty, not an error: a partial answer is still shown.
  expect(readAccountDetail({ account: asked }, asked)).toMatchObject({
    kind: "user",
    attributes: [],
    memberOf: [],
    members: [],
    privileges: [],
    truncated: false,
    database: null,
    limitations: [],
  });
});
