import { describe, expect, test } from "vitest";
import { type Token, identName, tokenize } from "./sqlLexer";

/** `kind:text` of every token, a `!` after the ones cut by the end of the text. */
const lex = (sql: string, dialect: Parameters<typeof tokenize>[1] = "sqlServer") =>
  tokenize(sql, dialect).map((t) => `${t.kind}:${sql.slice(t.from, t.to)}${t.closed ? "" : "!"}`);

describe("T-SQL tokens (SQL Server)", () => {
  test("tsql_tokens", () => {
    expect(lex("[a]]b]")).toEqual(["qident:[a]]b]"]);
    expect(lex("N'it''s'")).toEqual(["string:N'it''s'"]);
    expect(lex("/* a /* b */ c */")).toEqual(["blockComment:/* a /* b */ c */"]);
    expect(lex("@x")).toEqual(["word:@x"]);
    expect(lex("@@ROWCOUNT")).toEqual(["word:@@ROWCOUNT"]);
    expect(lex("#tmp")).toEqual(["word:#tmp"]);
  });

  test("a bracketed name holds anything up to its closing bracket, `]]` included", () => {
    expect(lex("select [a;b], [it's], [a]]b] from [dbo].[t]")).toEqual([
      "word:select",
      "qident:[a;b]",
      "punct:,",
      "qident:[it's]",
      "punct:,",
      "qident:[a]]b]",
      "word:from",
      "qident:[dbo]",
      "punct:.",
      "qident:[t]",
    ]);
    // Quotes, comment marks, line breaks and an opening bracket are plain characters in it.
    expect(lex("[a -- b\n/* c ' \" [ ]")).toEqual(["qident:[a -- b\n/* c ' \" [ ]"]);
    expect(lex("[]]]")).toEqual(["qident:[]]]"]);
    expect(lex("[a]]]b]")).toEqual(["qident:[a]]]", "word:b", "punct:]"]);
  });

  test("identName unquotes `]]` and `\"\"`", () => {
    const name = (sql: string) => identName(sql, tokenize(sql, "sqlServer")[0] as Token);
    expect(name("[a]]b]")).toEqual({ name: "a]b", quoted: true });
    expect(name('"a""b"')).toEqual({ name: 'a"b', quoted: true });
    expect(name("[order]")).toEqual({ name: "order", quoted: true });
    expect(name("#tmp")).toEqual({ name: "#tmp", quoted: false });
  });

  test('"…" is a name (QUOTED_IDENTIFIER ON), with "" doubling', () => {
    expect(lex('select "a;b", "x""y" from t')).toEqual([
      "word:select",
      'qident:"a;b"',
      "punct:,",
      'qident:"x""y"',
      "word:from",
      "word:t",
    ]);
  });

  test("strings double their quote and know no backslash escape", () => {
    expect(lex("'a\\'; 'b'")).toEqual(["string:'a\\'", "punct:;", "string:'b'"]);
    expect(lex("'it''s;'")).toEqual(["string:'it''s;'"]);
    expect(lex("n'x' N'' @N'y'")).toEqual(["string:n'x'", "string:N''", "word:@N", "string:'y'"]);
    // Only a lone N is a prefix: the N of a longer word is not.
    expect(lex("xN'a'")).toEqual(["word:xN", "string:'a'"]);
    expect(lex("'a\nb -- c /* d'")).toEqual(["string:'a\nb -- c /* d'"]);
  });

  test("line comments end at a line feed or a carriage return", () => {
    expect(lex("select 1 -- a; b\nselect 2")).toEqual([
      "word:select",
      "number:1",
      "lineComment:-- a; b",
      "word:select",
      "number:2",
    ]);
    expect(lex("-- a\rdrop")).toEqual(["lineComment:-- a", "word:drop"]);
    expect(lex("--a\r\nx")).toEqual(["lineComment:--a", "word:x"]);
    // No space is needed after the dashes, and `#` opens no comment.
    expect(lex("1--2\n#t")).toEqual(["number:1", "lineComment:--2", "word:#t"]);
  });

  test("block comments nest, and know neither strings nor line comments", () => {
    expect(lex("/* /* */ delete */ select 1")).toEqual(["blockComment:/* /* */ delete */", "word:select", "number:1"]);
    expect(lex("/* '/*' */ */ x")).toEqual(["blockComment:/* '/*' */ */", "word:x"]);
    expect(lex("/* -- */ x")).toEqual(["blockComment:/* -- */", "word:x"]);
    expect(lex("/**/x/***/y")).toEqual(["blockComment:/**/", "word:x", "blockComment:/***/", "word:y"]);
    expect(lex("/*/ x */ y")).toEqual(["blockComment:/*/ x */", "word:y"]);
  });

  test("names: @variables, @@globals, #temp, ##global, $ and # inside, $action", () => {
    expect(lex("@a @@b #c ##d a$b a#b a@b _x $action $identity")).toEqual([
      "word:@a",
      "word:@@b",
      "word:#c",
      "word:##d",
      "word:a$b",
      "word:a#b",
      "word:a@b",
      "word:_x",
      "word:$action",
      "word:$identity",
    ]);
    expect(lex("@x=1")).toEqual(["word:@x", "punct:=", "number:1"]);
    expect(lex("é1 ñ")).toEqual(["word:é1", "word:ñ"]);
  });

  test("numbers end where their digits end", () => {
    expect(lex("0x1F 0X 0xabz 1.5 .5 1e5 1.5E-3 $1.5")).toEqual([
      "number:0x1F",
      "number:0X",
      "number:0xab",
      "word:z",
      "number:1.5",
      "number:.5",
      "number:1e5",
      "number:1.5E-3",
      "number:$1.5",
    ]);
    // T-SQL reads `1FROM t` as a number then a keyword: a keyword glued to a number is seen.
    expect(lex("select 1from t")).toEqual(["word:select", "number:1", "word:from", "word:t"]);
    expect(lex("1into 2drop 3else")).toEqual([
      "number:1",
      "word:into",
      "number:2",
      "word:drop",
      "number:3",
      "word:else",
    ]);
    expect(lex("a.b 1.x")).toEqual(["word:a", "punct:.", "word:b", "number:1.", "word:x"]);
  });

  test("a backtick and a backslash quote nothing", () => {
    expect(lex("`a;b`")).toEqual(["punct:`", "word:a", "punct:;", "word:b", "punct:`"]);
    expect(lex("a\\b")).toEqual(["word:a", "punct:\\", "word:b"]);
  });

  test("control characters and Unicode spaces separate tokens", () => {
    expect(lex("select 1　drop\u0001table\u0085t")).toEqual([
      "word:select",
      "number:1",
      "word:drop",
      "word:table",
      "word:t",
    ]);
    expect(lex(" \t\r\n\f\v  ")).toEqual([]);
  });

  test("what is not closed runs to the end of the text, never closed for the user", () => {
    expect(lex("select [a; drop table t\nGO\n")).toEqual(["word:select", "qident:[a; drop table t\nGO\n!"]);
    expect(lex("select 'a; go\nGO")).toEqual(["word:select", "string:'a; go\nGO!"]);
    expect(lex("select N'a")).toEqual(["word:select", "string:N'a!"]);
    expect(lex('select "a')).toEqual(["word:select", 'qident:"a!']);
    expect(lex("select 1 /* /* */ x")).toEqual(["word:select", "number:1", "blockComment:/* /* */ x!"]);
    expect(lex("[a]]")).toEqual(["qident:[a]]!"]);
    expect(lex("'a''")).toEqual(["string:'a''!"]);
    expect(lex("[")).toEqual(["qident:[!"]);
    expect(lex("/*")).toEqual(["blockComment:/*!"]);
    expect(lex("/*/")).toEqual(["blockComment:/*/!"]);
  });
});

describe("the other dialects read their text as before", () => {
  test("brackets: SQLite only, without doubling", () => {
    expect(lex("[a;b] x", "sqlite")).toEqual(["qident:[a;b]", "word:x"]);
    expect(lex("[a]]b]", "sqlite")).toEqual(["qident:[a]", "punct:]", "word:b", "punct:]"]);
    expect(lex("[a]", "postgres")).toEqual(["punct:[", "word:a", "punct:]"]);
    expect(lex("[a]", "mySql")).toEqual(["punct:[", "word:a", "punct:]"]);
  });

  test("comments, quotes, numbers and names", () => {
    expect(lex("/* a /* b */ c */", "postgres")).toEqual(["blockComment:/* a /* b */ c */"]);
    expect(lex("/* a /* b */ c */", "mySql")).toEqual(["blockComment:/* a /* b */", "word:c", "punct:*", "punct:/"]);
    expect(lex("# x\n'a\\'b' `c`", "mySql")).toEqual(["lineComment:# x", "string:'a\\'b'", "qident:`c`"]);
    expect(lex("N'a' @x #t 1from", "postgres")).toEqual([
      "word:N",
      "string:'a'",
      "punct:@",
      "word:x",
      "punct:#",
      "word:t",
      "number:1from",
    ]);
    expect(lex("E'a\\'b' $$x;$$ $1", "postgres")).toEqual(["string:E'a\\'b'", "string:$$x;$$", "word:$1"]);
    expect(lex("-- a\rb\nc", "sqlite")).toEqual(["lineComment:-- a\rb", "word:c"]);
  });
});

describe("ClickHouse tokens (server rules, clickhouseCorpus.json)", () => {
  const ch = (sql: string) => lex(sql, "clickHouse");

  test("lexes_clickhouse_strings_comments_heredocs_params", () => {
    expect(ch("'a\\';b' 'it''s' x'41' b'01'")).toEqual(["string:'a\\';b'", "string:'it''s'", "string:x'41'", "string:b'01'"]);
    expect(ch('`a\\`;b` "c\\";d" `e``f`')).toEqual(['qident:`a\\`;b`', 'qident:"c\\";d"', "qident:`e``f`"]);
    expect(ch("1 -- a\r;b\n2 --c\n3 # d\n4 #!e\n5 // f\n6")).toEqual([
      "number:1",
      "lineComment:-- a\r;b",
      "number:2",
      "lineComment:--c",
      "number:3",
      "lineComment:# d",
      "number:4",
      "lineComment:#!e",
      "number:5",
      "lineComment:// f",
      "number:6",
    ]);
    // `#` before anything else is no comment (an error token on the server).
    expect(ch("1 #x; 2")).toEqual(["number:1", "punct:#", "word:x", "punct:;", "number:2"]);
    expect(ch("/* a /* b /* c */ */ */ x")).toEqual(["blockComment:/* a /* b /* c */ */ */", "word:x"]);
    expect(ch("$$a;$$ $t$b$T$;$t$ $1$c$1$ $x$a$$b$x$")).toEqual([
      "string:$$a;$$",
      "string:$t$b$T$;$t$",
      "string:$1$c$1$",
      "string:$x$a$$b$x$",
    ]);
    expect(ch("{p:Enum8('a}' = 1)} { p /* } */ : UInt8 } {p:Map(String, Array(UInt8))}")).toEqual([
      "param:{p:Enum8('a}' = 1)}",
      "param:{ p /* } */ : UInt8 }",
      "param:{p:Map(String, Array(UInt8))}",
    ]);
  });

  test("a heredoc starts at any token start but never inside a word", () => {
    expect(ch("a$x$;$x$")).toEqual(["word:a$x$", "punct:;", "string:$x$!"]);
    expect(ch("1$x$;$x$ 1abc$y$;$y$ 0x1F$z$;$z$")).toEqual([
      "number:1",
      "string:$x$;$x$",
      "word:1abc",
      "string:$y$;$y$",
      "number:0x1F",
      "string:$z$;$z$",
    ]);
    expect(ch("$a b$ $ $x")).toEqual(["word:$a", "word:b$", "punct:$", "word:$x"]);
    // Words are ASCII: `é` is a token of its own, and a heredoc may follow it.
    expect(ch("é$x$;$x$")).toEqual(["punct:é", "string:$x$;$x$"]);
  });

  test("numbers take the sign of their exponent, and digits after a dot are an integer", () => {
    expect(ch("1e--5")).toEqual(["number:1e-", "punct:-", "number:5"]);
    expect(ch("0x1p--3")).toEqual(["number:0x1p-", "punct:-", "number:3"]);
    expect(ch("t.1.2 (.5e-3)")).toEqual([
      "word:t",
      "punct:.",
      "number:1",
      "punct:.",
      "number:2",
      "punct:(",
      "number:.5e-3",
      "punct:)",
    ]);
    // After a number, a `.` is a dot even after a space: `2 .5e--3` is `2`, `.`, `5e` and a comment.
    expect(ch("2 .5e--3")).toEqual(["number:2", "punct:.", "word:5e", "lineComment:--3"]);
  });

  test("what is not closed runs to the end of the text", () => {
    expect(ch("'a\\'; b")).toEqual(["string:'a\\'; b!"]);
    expect(ch("x'4g'; b")).toEqual(["string:x'4g'; b!"]);
    expect(ch("/* /* */ ; b")).toEqual(["blockComment:/* /* */ ; b!"]);
    expect(ch("$x$a; b")).toEqual(["string:$x$a; b!"]);
    // A `;` or a `{` before the closing brace: no parameter.
    expect(ch("{p:UInt8; 1}")).toEqual(["punct:{", "word:p", "punct::", "word:UInt8", "punct:;", "number:1", "punct:}"]);
  });

  test("identName decodes the backslash escapes of a quoted name", () => {
    const name = (sql: string) => identName(sql, tokenize(sql, "clickHouse")[0] as Token, "clickHouse");
    expect(name("`a\\x41\\Nb\\tc`")).toEqual({ name: "aAb\tc", quoted: true });
    expect(name('"a\\"b""c\\q"')).toEqual({ name: 'a"b"c\\q', quoted: true });
    expect(name("`\\xC3\\xA9t\\xC3\\xA9`")).toEqual({ name: "été", quoted: true });
    // Other dialects keep the backslash.
    expect(identName('"a\\x41"', tokenize('"a\\x41"', "postgres")[0] as Token)).toEqual({ name: "a\\x41", quoted: true });
  });
});

describe("ClickHouse Unicode quotes (Lexer.cpp, quotedStringWithUnicodeQuotes)", () => {
  const ch = (sql: string) => lex(sql, "clickHouse");

  test("a ‘…’ is a string and a “…” a quoted name, up to the first matching closer", () => {
    expect(ch("select ‘a; b’; select 2")).toEqual([
      "word:select",
      "string:‘a; b’",
      "punct:;",
      "word:select",
      "number:2",
    ]);
    expect(ch("select “a; b”")).toEqual(["word:select", "qident:“a; b”"]);
    // No escape: a backslash and the doubled closer do not continue the token.
    expect(ch("‘a\\’b’")).toEqual(["string:‘a\\’", "word:b", "punct:’"]);
    expect(ch("‘a’’b’")).toEqual(["string:‘a’", "punct:’", "word:b", "punct:’"]);
    // The opener of the same kind, or the other kind's closer, does not end it.
    expect(ch("‘a‘b’")).toEqual(["string:‘a‘b’"]);
    expect(ch("‘a”b’")).toEqual(["string:‘a”b’"]);
    expect(ch("“a’b”")).toEqual(["qident:“a’b”"]);
    expect(ch("‘’ “”")).toEqual(["string:‘’", "qident:“”"]);
  });

  test("a closing quote without an opening one is a plain character", () => {
    expect(ch("select 1’; select 2")).toEqual(["word:select", "number:1", "punct:’", "punct:;", "word:select", "number:2"]);
    expect(ch("select ”x”; select 2")).toEqual([
      "word:select",
      "punct:”",
      "word:x",
      "punct:”",
      "punct:;",
      "word:select",
      "number:2",
    ]);
  });

  test("an ASCII quote does not close one, nor does a Unicode quote close an ASCII one", () => {
    expect(ch("select ‘a'; drop table t; ")).toEqual(["word:select", "string:‘a'; drop table t; !"]);
    expect(ch("select ‘a\"; b")).toEqual(["word:select", "string:‘a\"; b!"]);
    expect(ch("select 'a’; b'; c")).toEqual(["word:select", "string:'a’; b'", "punct:;", "word:c"]);
    expect(ch("select `a”; b` ; c")).toEqual(["word:select", "qident:`a”; b`", "punct:;", "word:c"]);
  });

  test("; -- /* $$ inside are text; an unterminated one runs to the end", () => {
    expect(ch("‘a; b -- c /* d $$ e’ f")).toEqual(["string:‘a; b -- c /* d $$ e’", "word:f"]);
    expect(ch("“a; b -- c /* d $$ e” f")).toEqual(["qident:“a; b -- c /* d $$ e”", "word:f"]);
    expect(ch("select ‘x; drop table t; ")).toEqual(["word:select", "string:‘x; drop table t; !"]);
    expect(ch("select “x; drop table t; ")).toEqual(["word:select", "qident:“x; drop table t; !"]);
  });

  test("an opener with fewer than 3 bytes after it is no string (the server's 6-byte rule)", () => {
    // `‘a` is 4 bytes and `‘ab` 5: the server lexes neither as a string.
    expect(ch("‘a")).toEqual(["punct:‘", "word:a"]);
    expect(ch("‘ab")).toEqual(["punct:‘", "word:ab"]);
    expect(ch("‘abc")).toEqual(["string:‘abc!"]);
    expect(ch("‘é")).toEqual(["punct:‘", "punct:é"]); // 3 + 2 bytes
    expect(ch("‘éa")).toEqual(["string:‘éa!"]); // 3 + 3 bytes
  });

  test("the other dialects do not read them", () => {
    for (const d of ["postgres", "mySql", "sqlite", "sqlServer"] as const) {
      expect(lex("select ‘a; b’", d).some((t) => t.startsWith("string:‘")), d).toBe(false);
    }
  });
});
