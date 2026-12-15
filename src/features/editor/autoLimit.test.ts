import { describe, expect, test } from "vitest";
import type { Dialect } from "../../lib/types";
import { applyAutoLimit } from "./autoLimit";

const pg = (sql: string, limit = 1000) => applyAutoLimit(sql, "postgres", limit);

describe("applyAutoLimit adds a LIMIT to a top-level SELECT", () => {
  test("simple SELECT", () => {
    expect(pg("select * from t")).toBe("select * from t LIMIT 1000");
    expect(pg("SELECT 1", 50)).toBe("SELECT 1 LIMIT 50");
  });

  test("before a final semicolon", () => {
    expect(pg("select * from t;")).toBe("select * from t LIMIT 1000;");
    expect(pg("select * from t ;  ")).toBe("select * from t LIMIT 1000 ;  ");
  });

  test("before trailing comments, which stay in place", () => {
    expect(pg("select * from t -- note")).toBe("select * from t LIMIT 1000 -- note");
    expect(pg("select * from t /* a */ ; -- b")).toBe("select * from t LIMIT 1000 /* a */ ; -- b");
    expect(pg("select 1 -- limit 5")).toBe("select 1 LIMIT 1000 -- limit 5");
    expect(applyAutoLimit("select 1 # limit 5", "mySql", 1000)).toBe("select 1 LIMIT 1000 # limit 5");
    expect(pg("-- head\nselect 1")).toBe("-- head\nselect 1 LIMIT 1000");
  });

  test("CTE whose main statement is a SELECT", () => {
    expect(pg("with x as (select 1 limit 5) select * from x")).toBe(
      "with x as (select 1 limit 5) select * from x LIMIT 1000",
    );
    expect(pg("WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r) SELECT n FROM r")).toBe(
      "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r) SELECT n FROM r LIMIT 1000",
    );
    expect(pg("with a as materialized (select 1), b as (select 2) select * from a, b")).toBe(
      "with a as materialized (select 1), b as (select 2) select * from a, b LIMIT 1000",
    );
  });

  test("a LIMIT inside a subquery does not count", () => {
    expect(pg("select * from (select * from t limit 5) s")).toBe(
      "select * from (select * from t limit 5) s LIMIT 1000",
    );
    expect(pg("select * from t where a in (select a from u fetch first 1 row only)")).toBe(
      "select * from t where a in (select a from u fetch first 1 row only) LIMIT 1000",
    );
  });

  test("a whole UNION is limited", () => {
    expect(pg("select 1 union select 2")).toBe("select 1 union select 2 LIMIT 1000");
  });

  test("before OFFSET and locking clauses", () => {
    expect(pg("select * from t offset 5")).toBe("select * from t LIMIT 1000 offset 5");
    expect(pg("select * from t for update")).toBe("select * from t LIMIT 1000 for update");
    expect(pg("select * from t for no key update of t nowait;")).toBe(
      "select * from t LIMIT 1000 for no key update of t nowait;",
    );
    expect(pg("select * from t for share")).toBe("select * from t LIMIT 1000 for share");
    expect(applyAutoLimit("select * from t lock in share mode", "mySql", 1000)).toBe(
      "select * from t LIMIT 1000 lock in share mode",
    );
  });

  test("strings, quoted identifiers and dollar quotes do not confuse the scanner", () => {
    expect(pg("select 'limit 1;' from t")).toBe("select 'limit 1;' from t LIMIT 1000");
    expect(pg('select "limit" from t')).toBe('select "limit" from t LIMIT 1000');
    expect(pg("select $$ limit 1; ) $$ as x")).toBe("select $$ limit 1; ) $$ as x LIMIT 1000");
    expect(pg("select E'it\\'s (limit' from t")).toBe("select E'it\\'s (limit' from t LIMIT 1000");
    expect(applyAutoLimit("select `limit` from t", "mySql", 1000)).toBe("select `limit` from t LIMIT 1000");
    expect(applyAutoLimit("select 'a\\' limit 1' from t", "mySql", 1000)).toBe(
      "select 'a\\' limit 1' from t LIMIT 1000",
    );
    expect(applyAutoLimit("select [limit] from t", "sqlite", 1000)).toBe("select [limit] from t LIMIT 1000");
  });

  test("same syntax for every dialect", () => {
    for (const d of ["postgres", "mySql", "sqlite"] as Dialect[]) {
      expect(applyAutoLimit("select * from t", d, 1000)).toBe("select * from t LIMIT 1000");
    }
  });
});

describe("applyAutoLimit leaves other statements unchanged", () => {
  const same = (sql: string, dialect: Dialect = "postgres") =>
    expect(applyAutoLimit(sql, dialect, 1000)).toBe(sql);

  test("already limited", () => {
    same("select * from t limit 10");
    same("select * from t LIMIT 10 OFFSET 5;");
    same("select * from t limit 5, 10", "mySql");
    same("select * from t order by a fetch first 5 rows only");
    same("select * from t offset 5 rows fetch next 5 rows only");
  });

  test("non-SELECT statements", () => {
    same("update t set a = 1");
    same("insert into t select * from u");
    same("delete from t");
    same("explain select * from t");
    same("with x as (select 1) insert into t select * from x");
    same("with x as (select 1) delete from t");
    same("create table t (a int)");
    same("values (1), (2)");
    same("(select 1) union (select 2)");
    same("");
    same("-- only a comment");
  });

  test("SELECT … INTO", () => {
    same("select a into b from t");
    same("select a from t into @x", "mySql");
    same("select * into outfile '/tmp/x' from t", "mySql");
  });

  test("anything the scanner cannot vouch for", () => {
    same("select (1 from t");
    same("select 1; select 2");
    same("select 1 /*! limit 1 */", "mySql");
    same("select 'unterminated");
  });
});

describe("applyAutoLimit never mistakes an identifier for a clause", () => {
  const al = (sql: string, dialect: Dialect) => applyAutoLimit(sql, dialect, 1000);

  test("offset used as a column is left alone (fail safe) or limited at the end", () => {
    expect(al("select offset, id from t", "mySql")).toBe("select offset, id from t");
    expect(al("select offset from t", "sqlite")).toBe("select offset from t");
    expect(al("select * from t order by offset", "mySql")).toBe("select * from t order by offset");
    expect(al("select * from t where offset = 1", "sqlite")).toBe("select * from t where offset = 1");
    for (const d of ["postgres", "mySql", "sqlite"] as Dialect[]) {
      expect(al("select t.offset from t", d)).toBe("select t.offset from t LIMIT 1000");
      expect(al("select t.limit, t.fetch, t.into from t", d)).toBe("select t.limit, t.fetch, t.into from t LIMIT 1000");
    }
  });

  test("OFFSET with a value is still a clause", () => {
    expect(al("select * from t offset $1", "postgres")).toBe("select * from t LIMIT 1000 offset $1");
    expect(al("select * from t offset (2 * 5)", "postgres")).toBe("select * from t LIMIT 1000 offset (2 * 5)");
    expect(al("select * from t offset :n", "sqlite")).toBe("select * from t LIMIT 1000 offset :n");
    expect(al("select * from t offset ?", "sqlite")).toBe("select * from t LIMIT 1000 offset ?");
  });

  test("lock and for used as identifiers", () => {
    expect(al("select * from t where lock in (1,2)", "postgres")).toBe("select * from t where lock in (1,2) LIMIT 1000");
    expect(al("select * from t where lock in (1,2)", "sqlite")).toBe("select * from t where lock in (1,2) LIMIT 1000");
    expect(al("select * from t where lock in (1,2)", "mySql")).toBe("select * from t where lock in (1,2) LIMIT 1000");
    expect(al("select t.lock, t.for from t", "mySql")).toBe("select t.lock, t.for from t LIMIT 1000");
    expect(al("select * from t for key share", "postgres")).toBe("select * from t LIMIT 1000 for key share");
  });

  test("a locking clause before OFFSET leaves the statement alone", () => {
    expect(al("select * from t for update offset 5", "postgres")).toBe("select * from t for update offset 5");
    expect(al("select * from t offset 5 for update", "postgres")).toBe("select * from t LIMIT 1000 offset 5 for update");
  });
});

describe("SQL Server: an automatic TOP, never a LIMIT (T-SQL has none)", () => {
  const top = (sql: string) => applyAutoLimit(sql, "sqlServer", 300);
  const same = (sql: string) => expect(top(sql), sql).toBe(sql);

  test("tsql_auto_top", () => {
    expect(top("SELECT a FROM t")).toBe("SELECT TOP (300) a FROM t");
    expect(top("SELECT DISTINCT a FROM t")).toBe("SELECT DISTINCT TOP (300) a FROM t");
    expect(top("select all a from t")).toBe("select all TOP (300) a from t");
    expect(top("WITH c AS (SELECT a FROM t) SELECT a FROM c")).toBe("WITH c AS (SELECT a FROM t) SELECT TOP (300) a FROM c");
    same("SELECT TOP 5 a FROM t");
    same("SELECT DISTINCT TOP (5) PERCENT a FROM t");
    same("SELECT a FROM t ORDER BY a OFFSET 10 ROWS FETCH NEXT 5 ROWS ONLY");
    same("SELECT a FROM t UNION SELECT a FROM u");
    same("SELECT a FROM t UNION ALL SELECT a FROM u");
    same("SELECT a FROM t EXCEPT SELECT a FROM u");
    same("SELECT a FROM t INTERSECT SELECT a FROM u");
    same("SELECT a INTO #copy FROM t");
    same("SELECT a INTO dbo.copy FROM t");
  });

  test("the clause goes after SELECT, whatever is around it", () => {
    expect(top("select * from [dbo].[t] where a = 1;")).toBe("select TOP (300) * from [dbo].[t] where a = 1;");
    expect(top("-- rows\nselect*from t -- all\n;")).toBe("-- rows\nselect TOP (300)*from t -- all\n;");
    expect(top("select /* c */ distinct /* d */ a from t")).toBe("select /* c */ distinct TOP (300) /* d */ a from t");
    expect(top(";with c (a) as (select 1), d as (select 2 as b) select a, b from c, d;")).toBe(
      ";with c (a) as (select 1), d as (select 2 as b) select TOP (300) a, b from c, d;",
    );
    expect(top("select a from t with (nolock) where a in (select top 1 b from u) order by a option (recompile)")).toBe(
      "select TOP (300) a from t with (nolock) where a in (select top 1 b from u) order by a option (recompile)",
    );
    expect(top("select case when a = 1 then 'x' else 'y' end, count(*) over (partition by b) from t group by a, b")).toBe(
      "select TOP (300) case when a = 1 then 'x' else 'y' end, count(*) over (partition by b) from t group by a, b",
    );
    expect(top("select * from openquery(srv, 'select 1')")).toBe("select TOP (300) * from openquery(srv, 'select 1')");
  });

  test("never inside a CTE body, a subquery or the SELECT of another statement", () => {
    expect(top("with c as (select a from t) select * from c")).toBe("with c as (select a from t) select TOP (300) * from c");
    expect(top("select * from (select a from t) as s")).toBe("select TOP (300) * from (select a from t) as s");
    same("insert into t select a from u");
    same("insert into t (a) select a from u");
    same("with c as (select 1 as a) insert into t select a from c");
    same("with c as (select 1 as a) delete from t where a in (select a from c)");
    same("with c as (select 1 as a) update t set a = 2");
    same("with c as (select 1 as a) merge t using c on 1 = 1 when matched then delete;");
    same("(select a from t)");
    same("create view v as select a from t");
    same("declare @x int = 1; select @x");
    same("exec sp_who");
    same("update t set a = (select max(a) from u)");
  });

  test("not when the text holds more than one statement, with or without `;`", () => {
    same("select 1; select 2");
    same("select a from t; delete from t");
    same("select a from t delete from t");
    same("select a from t drop table t");
    same("select a from t\nselect b from u");
    same("select a from t exec sp_who");
    same("select a from t exec ..sp_who");
    same("select a from t if @@rowcount > 0 print 'x'");
    same("select a from t set nocount on");
    same("select a from t\nGO\nselect b from u");
    same("select a from t\nGO");
    same("select 1 truncate table t");
    same("select 1 use other");
    same("select 1 waitfor delay '00:00:01'");
    // A keyword glued to a number is still that keyword.
    same("select 1into #t from u");
    same("select 1union select 2");
    same("select 1drop table t");
    same("select a from t where b = 1delete from t");
    // A line comment ends at a carriage return too: what follows it is code.
    same("select a from t -- x\rdelete from t");
    // A Unicode space separates words on the server: the DROP is seen.
    same("select a from t\u00a0drop table t");
  });

  test("Service Broker and signature statements are statements too", () => {
    same("select a from t send on conversation @h message type m");
    same("select a from t receive top (1) * from q");
    same("select a from t move conversation @h to @g");
    same("select a from t get conversation group @g from q");
    same("select a from t add signature to p by certificate c");
    same("select a from t end conversation @h");
    same("select case when a = 1 then 2 end conversation from t");
    // A lone END closes a CASE of the select list.
    expect(top("select case when a = 1 then 2 end from t")).toBe("select TOP (300) case when a = 1 then 2 end from t");
    expect(top("select case when a = 1 then 2 end as conversation from t")).toBe(
      "select TOP (300) case when a = 1 then 2 end as conversation from t",
    );
  });

  test("fail closed on a character that is neither ASCII nor a letter, outside strings, names and comments", () => {
    // A currency sign starts a money constant on the server: the DROP is a statement.
    same("select £1drop table t");
    same("select €5delete from t");
    same("select ¥drop table t");
    same("select ₹1 from t");
    // Spaces the lexer cannot vouch for: no-break, zero-width, line and paragraph separators.
    same("select a\u00a0from t");
    same("select a from t\u200b");
    same("select a\u2028from t");
    same("select a\u0085from t");
    same("select a\u3000from t");
    same("select 😀 from t");
    same("select a from t where b = ١");
    // Letters are names, and anything goes inside a string, a delimited name or a comment.
    expect(top("select é, ñandú, 名前 from t")).toBe("select TOP (300) é, ñandú, 名前 from t");
    expect(top("select '£1', N'€\u00a0😀', [¥ \u200b], \"₹\" from t -- £\u2028 /* € */")).toBe(
      "select TOP (300) '£1', N'€\u00a0😀', [¥ \u200b], \"₹\" from t -- £\u2028 /* € */",
    );
    expect(top("/* £ */ select a from t")).toBe("/* £ */ select TOP (300) a from t");
  });

  test("not when a TOP would change what the SELECT means", () => {
    same("select a from t for xml path('r')");
    same("select a, b from t for json auto");
    same("select a from t for browse");
    same("select @x = a from t");
    same("select @s += name from t");
    same("select @a = 1, @b = 2");
    // A comparison with a variable is no assignment.
    expect(top("select a from t where @x = a")).toBe("select TOP (300) a from t where @x = a");
    expect(top("select @x as x, @@version")).toBe("select TOP (300) @x as x, @@version");
  });

  test("a comment, a string or a bracketed name holding `select` or `top` does not fool it", () => {
    expect(top("select [top], [into], [select], [union] from t")).toBe("select TOP (300) [top], [into], [select], [union] from t");
    expect(top('select "top", "offset" from "select"')).toBe('select TOP (300) "top", "offset" from "select"');
    expect(top("select 'top', N'union select', 'into' from t")).toBe("select TOP (300) 'top', N'union select', 'into' from t");
    expect(top("select a /* top 5 */ from t -- union select 1")).toBe("select TOP (300) a /* top 5 */ from t -- union select 1");
    expect(top("/* select /* top */ */ select a from t")).toBe("/* select /* top */ */ select TOP (300) a from t");
    expect(top("select t.top, t.[offset], offset.x from t")).toBe("select TOP (300) t.top, t.[offset], offset.x from t");
    expect(top("select topper, intoxicated, #top.a, @top from #top")).toBe("select TOP (300) topper, intoxicated, #top.a, @top from #top");
    // The bracketed name is the whole name: `]]` does not end it, `;` and quotes are inside it.
    expect(top("select [a]]; drop table t; --] from t")).toBe("select TOP (300) [a]]; drop table t; --] from t");
    expect(top("select [it's] from t")).toBe("select TOP (300) [it's] from t");
    same("select [select] from t union select [top] from u");
    same("-- select a from t\ndelete from t");
    same("/* select */ delete from t");
    same("[select] a from t");
    same("'select a from t'");
  });

  test("anything the scanner cannot vouch for", () => {
    same("select (a from t");
    same("select a) from t");
    same("select [a from t");
    same("select 'a from t");
    same("select N'a from t");
    same('select "a from t');
    same("select a from t /* /* */");
    same("select");
    same("select distinct");
    same("with c as (select 1)");
    same("");
    same(";");
    same("-- only a comment");
  });

  test("the number of rows is the one asked for", () => {
    expect(applyAutoLimit("select a from t", "sqlServer", 1)).toBe("select TOP (1) a from t");
    expect(applyAutoLimit("select a from t", "sqlServer", 100000)).toBe("select TOP (100000) a from t");
  });
});

describe("ClickHouse: LIMIT before SETTINGS and FORMAT (server-checked cases: clickhouseCorpus.json)", () => {
  const ch = (sql: string) => applyAutoLimit(sql, "clickHouse", 300);
  const same = (sql: string) => expect(ch(sql), sql).toBe(sql);

  test("auto_limit_before_settings_and_format", () => {
    expect(ch("SELECT * FROM t SETTINGS max_threads = 1")).toBe("SELECT * FROM t LIMIT 300 SETTINGS max_threads = 1");
    expect(ch("SELECT * FROM t FORMAT JSON")).toBe("SELECT * FROM t LIMIT 300 FORMAT JSON");
    expect(ch("SELECT * FROM t FORMAT JSON SETTINGS a = 1;")).toBe("SELECT * FROM t LIMIT 300 FORMAT JSON SETTINGS a = 1;");
    expect(ch("SELECT * FROM t SETTINGS a = 1 FORMAT JSON")).toBe("SELECT * FROM t LIMIT 300 SETTINGS a = 1 FORMAT JSON");
    expect(ch("SELECT * FROM t INTO OUTFILE 'f' FORMAT CSV")).toBe("SELECT * FROM t LIMIT 300 INTO OUTFILE 'f' FORMAT CSV");
    expect(ch("SELECT * FROM t OFFSET 10")).toBe("SELECT * FROM t LIMIT 300 OFFSET 10");
    expect(ch("SELECT * FROM t -- note")).toBe("SELECT * FROM t LIMIT 300 -- note");
    expect(ch("WITH x AS (SELECT 1 LIMIT 5) SELECT * FROM x")).toBe("WITH x AS (SELECT 1 LIMIT 5) SELECT * FROM x LIMIT 300");
    // In a subquery, a SETTINGS, FORMAT or LIMIT is not the statement's.
    expect(ch("SELECT * FROM (SELECT * FROM t LIMIT 5 SETTINGS a = 1)")).toBe(
      "SELECT * FROM (SELECT * FROM t LIMIT 5 SETTINGS a = 1) LIMIT 300",
    );
  });

  test("names spelled like clauses are names", () => {
    expect(ch("SELECT format FROM t")).toBe("SELECT format FROM t LIMIT 300");
    expect(ch("SELECT a FROM t ORDER BY format FORMAT CSV")).toBe("SELECT a FROM t ORDER BY format LIMIT 300 FORMAT CSV");
    expect(ch("SELECT settings FROM t WHERE settings = 1")).toBe("SELECT settings FROM t WHERE settings = 1 LIMIT 300");
    expect(ch("SELECT format('{}', a) FROM t")).toBe("SELECT format('{}', a) FROM t LIMIT 300");
    expect(ch("SELECT a AS format FROM t FORMAT CSV")).toBe("SELECT a AS format FROM t LIMIT 300 FORMAT CSV");
    expect(ch("WITH 1 AS limit SELECT a + limit FROM t")).toBe("WITH 1 AS limit SELECT a + limit FROM t LIMIT 300");
    expect(ch("SELECT t.offset FROM t")).toBe("SELECT t.offset FROM t LIMIT 300");
    // Strings, quoted names, comments and heredocs are never clauses.
    expect(ch("SELECT 'limit 1', `format`, $$ SETTINGS a = 1 $$ FROM t # FORMAT JSON")).toBe(
      "SELECT 'limit 1', `format`, $$ SETTINGS a = 1 $$ FROM t LIMIT 300 # FORMAT JSON",
    );
    // When it cannot be told, nothing is added.
    same("SELECT DISTINCT format JSON");
    same("SELECT a FROM t GROUP BY ALL OFFSET 5");
    same("SELECT a FROM t GROUP BY ALL limit");
    expect(ch("SELECT limit FROM t")).toBe("SELECT limit FROM t LIMIT 300");
  });

  test("auto_limit_ignores_limit_by", () => {
    expect(ch("SELECT * FROM t LIMIT 2 BY a")).toBe("SELECT * FROM t LIMIT 2 BY a LIMIT 300");
    expect(ch("SELECT * FROM t LIMIT 1 OFFSET 1 BY a, b FORMAT CSV")).toBe("SELECT * FROM t LIMIT 1 OFFSET 1 BY a, b LIMIT 300 FORMAT CSV");
    expect(ch("SELECT * FROM t LIMIT 1, 2 BY a SETTINGS x = 1")).toBe("SELECT * FROM t LIMIT 1, 2 BY a LIMIT 300 SETTINGS x = 1");
    same("SELECT * FROM t LIMIT 2 BY a LIMIT 10");
  });

  test("auto_limit_keeps_existing_limit_and_skips_writes", () => {
    same("SELECT * FROM t LIMIT 10");
    same("SELECT * FROM t LIMIT 10, 20");
    same("SELECT * FROM t LIMIT 10 OFFSET 20 FORMAT CSV");
    same("SELECT * FROM t ORDER BY a LIMIT 10 WITH TIES");
    same("SELECT * FROM t LIMIT {n:UInt32}");
    same("SELECT TOP 10 * FROM t");
    same("SELECT * FROM t ORDER BY a OFFSET 5 ROWS FETCH FIRST 10 ROWS ONLY");
    same("SELECT * FROM t OFFSET 5 ROWS");
    // A trailing LIMIT would cut the last SELECT only.
    same("SELECT 1 UNION ALL SELECT 2");
    same("SELECT 1 EXCEPT SELECT 2");
    // Not a SELECT.
    for (const sql of [
      "INSERT INTO t SELECT * FROM s",
      "EXPLAIN SELECT * FROM t",
      "SHOW TABLES",
      "DESCRIBE TABLE t",
      "EXISTS TABLE t",
      "ALTER TABLE t DELETE WHERE 1",
      "WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x",
    ]) {
      same(sql);
    }
    // Anything the scanner cannot vouch for.
    same("SELECT 'unterminated");
    same("SELECT 1 /* open");
    same("SELECT (1");
    same("SELECT 1; SELECT 2");
  });

  test("the SAMPLE clause's OFFSET is the sample's", () => {
    expect(ch("SELECT * FROM t SAMPLE 1/10 OFFSET 1/2 WHERE a")).toBe("SELECT * FROM t SAMPLE 1/10 OFFSET 1/2 WHERE a LIMIT 300");
    expect(ch("SELECT * EXCEPT (b) FROM t")).toBe("SELECT * EXCEPT (b) FROM t LIMIT 300");
  });
});

describe("ClickHouse: a quoted setting name still ends the statement's body", () => {
  // ParserSetQuery.cpp reads a setting name with ParserCompoundIdentifier, which takes
  // backtick- and double-quoted names, so the LIMIT goes before SETTINGS here too.
  const ch = (sql: string) => applyAutoLimit(sql, "clickHouse", 300);

  test("auto_limit_before_settings_with_a_quoted_name", () => {
    expect(ch("select * from t settings max_threads = 1")).toBe("select * from t LIMIT 300 settings max_threads = 1");
    expect(ch("select * from t settings `max_threads` = 1")).toBe("select * from t LIMIT 300 settings `max_threads` = 1");
    expect(ch('select * from t settings "max_threads" = 1')).toBe('select * from t LIMIT 300 settings "max_threads" = 1');
    expect(ch("select * from t format JSON settings `a` = 1;")).toBe("select * from t LIMIT 300 format JSON settings `a` = 1;");
    // A quoted word after SETTINGS without `=` is still a name (an alias).
    expect(ch("select a settings from t")).toBe("select a settings from t LIMIT 300");
  });
});
