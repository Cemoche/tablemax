import { expect, test } from "vitest";
import {
  bytesLiteral,
  firstRowsSql,
  isReservedWord,
  qualifiedName,
  qualifiedObject,
  quoteIdent,
  quoteIdentIfNeeded,
  quoteString,
} from "./sqlIdent";

test("quoteIdent doubles the dialect's quote character", () => {
  expect(quoteIdent("postgres", 'we"ird')).toBe('"we""ird"');
  expect(quoteIdent("sqlite", 'we"ird')).toBe('"we""ird"');
  expect(quoteIdent("mySql", "we`ird")).toBe("`we``ird`");
  expect(quoteIdent("mySql", 'a"b')).toBe('`a"b`');
});

test("qualifiedName prefixes the schema, except SQLite main", () => {
  expect(qualifiedName("postgres", "pub lic", "t")).toBe('"pub lic"."t"');
  expect(qualifiedName("mySql", "db", "t")).toBe("`db`.`t`");
  expect(qualifiedName("sqlite", "main", "t")).toBe('"t"');
  expect(qualifiedName("sqlite", "aux", "t")).toBe('"aux"."t"');
  expect(qualifiedName("postgres", null, "t")).toBe('"t"');
});

test("quoteIdentIfNeeded leaves plain names bare and quotes the rest", () => {
  // PostgreSQL folds unquoted names to lower case: any upper-case letter needs quotes.
  expect(quoteIdentIfNeeded("postgres", "users")).toBe("users");
  expect(quoteIdentIfNeeded("postgres", "user_2")).toBe("user_2");
  expect(quoteIdentIfNeeded("postgres", "MyCol")).toBe('"MyCol"');
  expect(quoteIdentIfNeeded("mySql", "MyCol")).toBe("MyCol");
  expect(quoteIdentIfNeeded("sqlite", "MyCol")).toBe("MyCol");
  // Special characters, a leading digit, an empty name.
  expect(quoteIdentIfNeeded("postgres", "a b")).toBe('"a b"');
  expect(quoteIdentIfNeeded("mySql", "my table")).toBe("`my table`");
  expect(quoteIdentIfNeeded("sqlite", "a-b")).toBe('"a-b"');
  expect(quoteIdentIfNeeded("postgres", "1st")).toBe('"1st"');
  expect(quoteIdentIfNeeded("postgres", "été")).toBe('"été"');
  expect(quoteIdentIfNeeded("postgres", "")).toBe('""');
  expect(quoteIdentIfNeeded("postgres", 'a"b')).toBe('"a""b"');
  // Reserved words of the dialect, whatever their case.
  expect(quoteIdentIfNeeded("postgres", "order")).toBe('"order"');
  expect(quoteIdentIfNeeded("postgres", "user")).toBe('"user"');
  expect(quoteIdentIfNeeded("mySql", "select")).toBe("`select`");
  expect(quoteIdentIfNeeded("mySql", "Key")).toBe("`Key`");
  expect(quoteIdentIfNeeded("sqlite", "group")).toBe('"group"');
  // Non-reserved keywords stay bare.
  expect(quoteIdentIfNeeded("postgres", "name")).toBe("name");
  expect(quoteIdentIfNeeded("mySql", "status")).toBe("status");
  expect(quoteIdentIfNeeded("postgres", "key")).toBe("key");
});

// Same cases as quote_ident_brackets_for_sql_server and quote_literal_per_dialect_and_mode
// (driver/sql.rs) and display_literal (driver/query.rs).
test("quotes_sql_server_identifiers_and_literals", () => {
  expect(quoteIdent("sqlServer", "a]b")).toBe("[a]]b]");
  expect(quoteIdent("sqlServer", "we]ird")).toBe("[we]]ird]");
  // Only `]` is doubled: `[`, `"` and a backtick are ordinary characters between brackets.
  expect(quoteIdent("sqlServer", 'a[b"c`')).toBe('[a[b"c`]');
  expect(quoteIdent("sqlServer", "]")).toBe("[]]]");
  expect(quoteIdent("sqlServer", "")).toBe("[]");
  expect(qualifiedName("sqlServer", "dbo", "t")).toBe("[dbo].[t]");
  expect(qualifiedName("sqlServer", null, "t]")).toBe("[t]]]");
  // No schema is left out on SQL Server (`main` is SQLite's).
  expect(qualifiedName("sqlServer", "main", "t")).toBe("[main].[t]");
  expect(qualifiedObject("sqlServer", { schema: "s", name: "t" })).toBe("[s].[t]");
  expect(qualifiedObject("sqlServer", { schema: null, name: "t]" })).toBe("[t]]]");
  // N'…' with `'` doubled; `\` is an ordinary character in T-SQL.
  expect(quoteString("sqlServer", "it's")).toBe("N'it''s'");
  expect(quoteString("sqlServer", "a\\b")).toBe("N'a\\b'");
  expect(quoteString("sqlServer", "\\'")).toBe("N'\\'''");
  expect(quoteString("sqlServer", "")).toBe("N''");
  expect(quoteString("sqlServer", 'é ] [ "')).toBe(`N'é ] [ "'`);
  expect(bytesLiteral("sqlServer", "0aff")).toBe("0x0aff");
  expect(bytesLiteral("sqlServer", "")).toBe("0x");
});

test("sql_server_reserved_words_are_quoted", () => {
  expect(quoteIdentIfNeeded("sqlServer", "order")).toBe("[order]");
  expect(quoteIdentIfNeeded("sqlServer", "user")).toBe("[user]");
  expect(quoteIdentIfNeeded("sqlServer", "User")).toBe("[User]");
  expect(quoteIdentIfNeeded("sqlServer", "TOP")).toBe("[TOP]");
  expect(quoteIdentIfNeeded("sqlServer", "key")).toBe("[key]");
  expect(quoteIdentIfNeeded("sqlServer", "merge")).toBe("[merge]");
  // Not reserved in T-SQL: bare, and the case is kept (no folding).
  expect(quoteIdentIfNeeded("sqlServer", "name")).toBe("name");
  expect(quoteIdentIfNeeded("sqlServer", "status")).toBe("status");
  expect(quoteIdentIfNeeded("sqlServer", "limit")).toBe("limit");
  expect(quoteIdentIfNeeded("sqlServer", "MyCol")).toBe("MyCol");
  // Anything that is not a plain name.
  expect(quoteIdentIfNeeded("sqlServer", "my table")).toBe("[my table]");
  expect(quoteIdentIfNeeded("sqlServer", "a]b")).toBe("[a]]b]");
  expect(quoteIdentIfNeeded("sqlServer", "1st")).toBe("[1st]");
  expect(quoteIdentIfNeeded("sqlServer", "")).toBe("[]");
  // Each dialect keeps its own list.
  expect(isReservedWord("sqlServer", "ilike")).toBe(false);
  expect(isReservedWord("postgres", "top")).toBe(false);
  expect(isReservedWord("sqlServer", "within")).toBe(true);
});

test("first_rows_sql_per_dialect", () => {
  expect(firstRowsSql("postgres", "public", "t", 100)).toBe('SELECT * FROM "public"."t" LIMIT 100;');
  expect(firstRowsSql("mySql", "shop", "t", 100)).toBe("SELECT * FROM `shop`.`t` LIMIT 100;");
  expect(firstRowsSql("sqlite", "main", "t", 100)).toBe('SELECT * FROM "t" LIMIT 100;');
  expect(firstRowsSql("sqlServer", "dbo", "we]ird", 100)).toBe("SELECT TOP 100 * FROM [dbo].[we]]ird];");
  expect(firstRowsSql("sqlServer", null, "t", 5)).toBe("SELECT TOP 5 * FROM [t];");
});

test("qualifiedObject keeps the schema, SQLite main included, like the backend", () => {
  expect(qualifiedObject("postgres", { schema: "public", name: "t" })).toBe('"public"."t"');
  expect(qualifiedObject("mySql", { schema: "db", name: "t" })).toBe("`db`.`t`");
  expect(qualifiedObject("sqlite", { schema: "main", name: "t" })).toBe('"main"."t"');
  expect(qualifiedObject("sqlite", { schema: null, name: "t" })).toBe('"t"');
});

test("quoteString doubles single quotes everywhere", () => {
  expect(quoteString("postgres", "it's")).toBe("'it''s'");
  expect(quoteString("sqlite", "it's")).toBe("'it''s'");
});

test("quoteString handles backslashes per dialect", () => {
  expect(quoteString("mySql", "a\\b'c")).toBe("'a\\\\b''c'");
  expect(quoteString("postgres", "a\\b'c")).toBe("E'a\\\\b''c'");
  expect(quoteString("postgres", "plain")).toBe("'plain'");
  expect(quoteString("sqlite", "a\\b")).toBe("'a\\b'");
});

test("bytesLiteral per dialect", () => {
  expect(bytesLiteral("postgres", "00ff")).toBe("E'\\\\x00ff'");
  expect(bytesLiteral("mySql", "00ff")).toBe("X'00ff'");
  expect(bytesLiteral("sqlite", "00ff")).toBe("X'00ff'");
});

test("quote_ident_and_literals_clickhouse", () => {
  // Same examples as `quote_ident_clickhouse` of sql.rs (Task 3): backslash escapes.
  expect(quoteIdent("clickHouse", "we`ird\\x")).toBe("`we\\`ird\\\\x`");
  expect(quoteIdent("clickHouse", "plain")).toBe("`plain`");
  expect(quoteIdent("clickHouse", 'a"b')).toBe('`a"b`');
  expect(qualifiedName("clickHouse", "db", "t")).toBe("`db`.`t`");
  expect(quoteString("clickHouse", "it's a\\b")).toBe("'it\\'s a\\\\b'");
  expect(quoteString("clickHouse", "")).toBe("''");
  expect(bytesLiteral("clickHouse", "0aff")).toBe("unhex('0aff')");
  expect(firstRowsSql("clickHouse", "db", "t", 5)).toBe("SELECT * FROM `db`.`t` LIMIT 5;");
});

test("reserved_words_clickhouse", () => {
  for (const w of ["select", "FORMAT", "final", "prewhere", "settings"]) expect(isReservedWord("clickHouse", w), w).toBe(true);
  expect(isReservedWord("clickHouse", "events")).toBe(false);
  expect(quoteIdentIfNeeded("clickHouse", "format")).toBe("`format`");
  expect(quoteIdentIfNeeded("clickHouse", "Events_2")).toBe("Events_2");
  expect(quoteIdentIfNeeded("clickHouse", "a-b")).toBe("`a-b`");
});

test("clickhouse_writes_nul_as_backslash_zero", () => {
  expect(quoteIdent("clickHouse", "nul\0")).toBe("`nul\\0`");
  expect(quoteString("clickHouse", "nul\0")).toBe("'nul\\0'");
  // The backslash is doubled first: a real backslash then zero stays two characters.
  expect(quoteString("clickHouse", "a\\0\0")).toBe("'a\\\\0\\0'");
});
