import { describe, expect, test } from "vitest";
import { strings } from "../../lib/strings";
import { applyAutoLimit } from "./autoLimit";
import { type Statement, delimiterAt, splitBatches, splitStatements, statementAt } from "./splitStatements";
import { tokenize, tsqlWork } from "./sqlLexer";

const texts = (sql: string, d: Parameters<typeof splitStatements>[1] = "postgres") =>
  splitStatements(sql, d).map((s) => s.text);

test("splits on semicolons outside strings and comments", () => {
  expect(texts("select ';'; -- a;b\nselect 2")).toEqual(["select ';'", "-- a;b\nselect 2"]);
});

test("handles doubled quotes and quoted identifiers", () => {
  expect(texts(`select 'it''s;'; select "a;b"`)).toEqual([`select 'it''s;'`, `select "a;b"`]);
});

test("handles PG dollar quoting", () => {
  const sql = "create function f() returns int as $$ select 1; $$ language sql; select 2";
  expect(texts(sql)).toEqual([
    "create function f() returns int as $$ select 1; $$ language sql",
    "select 2",
  ]);
  expect(texts("do $fn$ begin x; $$ y; end $fn$; select 3")).toEqual([
    "do $fn$ begin x; $$ y; end $fn$",
    "select 3",
  ]);
});

test("dollar quoting is PG only and $1 params are not tags", () => {
  expect(texts("select $$a; select 2", "mySql")).toEqual(["select $$a", "select 2"]);
  expect(texts("select $1; select $2")).toEqual(["select $1", "select $2"]);
});

test("handles MySQL backticks, # comments and backslash escapes", () => {
  expect(texts("select `a;b`; select 1 # x; y\n; select 'a\\';b'", "mySql")).toEqual([
    "select `a;b`",
    "select 1 # x; y",
    "select 'a\\';b'",
  ]);
});

test("# is not a comment outside MySQL, backslash is not an escape outside MySQL", () => {
  expect(texts("select 1 # 2; select 3")).toEqual(["select 1 # 2", "select 3"]);
  expect(texts("select 'a\\'; select 2")).toEqual(["select 'a\\'", "select 2"]);
});

test("block comments hide semicolons", () => {
  expect(texts("select 1 /* ; */ ; select 2", "sqlite")).toEqual(["select 1 /* ; */", "select 2"]);
});

test("ignores empty statements, comment-only tails and empty input", () => {
  expect(texts("")).toEqual([]);
  expect(texts("  ;; ;\n")).toEqual([]);
  expect(texts("select 1; -- done")).toEqual(["select 1"]);
  expect(texts("select 1; /* x */")).toEqual(["select 1"]);
});

test("offsets point into the original string", () => {
  const sql = "  select 1 ;\n\n  select 2";
  const st = splitStatements(sql, "sqlite");
  expect(st).toEqual([
    { text: "select 1", from: 2, to: 10 },
    { text: "select 2", from: 16, to: 24 },
  ]);
  for (const s of st) expect(sql.slice(s.from, s.to)).toBe(s.text);
});

test("statementAt picks the statement under the cursor, else the previous one", () => {
  const sql = "select 1;\n\nselect 2;\n\n";
  const st = splitStatements(sql, "postgres");
  expect(statementAt(st, 3)?.text).toBe("select 1");
  expect(statementAt(st, 8)?.text).toBe("select 1"); // right before ';'
  expect(statementAt(st, 10)?.text).toBe("select 1"); // blank line between -> previous
  expect(statementAt(st, 12)?.text).toBe("select 2");
  expect(statementAt(st, sql.length)?.text).toBe("select 2");
  expect(statementAt([], 0)).toBeNull();
  expect(statementAt(splitStatements("\n\nselect 1", "postgres"), 0)).toBeNull();
});

test("MySQL executable comments are code, other block comments are not", () => {
  expect(texts("/*!40014 SET FOREIGN_KEY_CHECKS=0 */;", "mySql")).toEqual([
    "/*!40014 SET FOREIGN_KEY_CHECKS=0 */",
  ]);
  expect(texts("/*M!100101 SET x=1 */; select 1", "mySql")).toEqual([
    "/*M!100101 SET x=1 */",
    "select 1",
  ]);
  // Plain comments, and `/*!` outside MySQL, stay comment-only.
  expect(texts("/* note */; select 1", "mySql")).toEqual(["select 1"]);
  expect(texts("/*! not special */; select 1", "postgres")).toEqual(["select 1"]);
});

// ---- Plan 4 Task 8: DELIMITER and compound bodies ----

test("DELIMITER // procedure -> the 2 expected statements, without the DELIMITER lines", () => {
  const body = "CREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND";
  const sql = `DELIMITER //\n${body} //\nDELIMITER ;\nCALL p();\n`;
  const st = splitStatements(sql, "mySql");
  expect(st.map((s) => s.text)).toEqual([body, "CALL p()"]);
  for (const s of st) expect(sql.slice(s.from, s.to)).toBe(s.text);
});

test("DELIMITER is case-insensitive, may be indented and accepts any token", () => {
  const sql = "  delimiter $$\nselect 1; select 2 $$\n\tDeLiMiTeR ;\nselect 3";
  expect(texts(sql, "mySql")).toEqual(["select 1; select 2", "select 3"]);
  expect(texts("DELIMITER ;;\nselect 1;;\nselect 2;;", "mySql")).toEqual(["select 1", "select 2"]);
});

test("the custom delimiter is ignored inside strings, identifiers and comments", () => {
  const sql = "DELIMITER //\nselect '//', `a//b` /* // */ //\n-- //\nselect 2 //";
  expect(texts(sql, "mySql")).toEqual(["select '//', `a//b` /* // */", "-- //\nselect 2"]);
});

test("DELIMITER is MySQL only and only at the start of a statement", () => {
  expect(texts("DELIMITER //\nselect 1 //", "postgres")).toEqual(["DELIMITER //\nselect 1 //"]);
  // A column named `delimiter` at the start of a line is not the command.
  expect(texts("select a,\ndelimiter from t; select 2", "mySql")).toEqual([
    "select a,\ndelimiter from t",
    "select 2",
  ]);
  // Not followed by an argument: plain text.
  expect(texts("delimiter_x; select 1", "mySql")).toEqual(["delimiter_x", "select 1"]);
});

test("a compound body is kept whole with the default delimiter", () => {
  const proc =
    "CREATE DEFINER=`root`@`%` PROCEDURE p(IN n INT)\nBEGIN\n  DECLARE i INT DEFAULT 0;\n" +
    "  DECLARE CONTINUE HANDLER FOR SQLEXCEPTION BEGIN SET i = -1; END;\n" +
    "  lbl: WHILE i < n DO\n    SET i = i + 1;\n    IF i = 2 THEN ITERATE lbl; ELSEIF i > 5 THEN LEAVE lbl; ELSE SET @x = 1; END IF;\n" +
    "  END WHILE lbl;\n  REPEAT SET i = i - 1; UNTIL i <= 0 END REPEAT;\n" +
    "  CASE n WHEN 1 THEN SELECT CASE WHEN i THEN 1 ELSE 2 END; ELSE BEGIN SELECT 3; END; END CASE;\n" +
    "  inner_block: BEGIN SELECT IF(i, 1, 2), REPEAT('a', 2); END inner_block;\nEND";
  expect(texts(`${proc};\nCALL p(3);`, "mySql")).toEqual([proc, "CALL p(3)"]);
});

test("functions, triggers, events and MariaDB BEGIN NOT ATOMIC keep their bodies", () => {
  const fn = "CREATE FUNCTION f(x INT) RETURNS INT DETERMINISTIC\nBEGIN\n  DECLARE y INT;\n  SET y = x * 2;\n  RETURN y;\nEND";
  const trg =
    "CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW FOLLOWS other\nBEGIN\n  SET NEW.a = 1;\n  SET NEW.b = 2;\nEND";
  const ev = "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO BEGIN DELETE FROM t; INSERT INTO t VALUES (1); END";
  const anon = "BEGIN NOT ATOMIC\n  SELECT 1;\n  SELECT 2;\nEND";
  expect(texts([fn, trg, ev, anon, "select 9"].join(";\n"), "mySql")).toEqual([fn, trg, ev, anon, "select 9"]);
});

test("bodiless routines and other statements still split on ;", () => {
  expect(texts("CREATE PROCEDURE p() SELECT 1; SELECT 2", "mySql")).toEqual([
    "CREATE PROCEDURE p() SELECT 1",
    "SELECT 2",
  ]);
  expect(texts("BEGIN; select 1; COMMIT", "mySql")).toEqual(["BEGIN", "select 1", "COMMIT"]);
  expect(texts("create table function (begin int); select 1", "mySql")).toEqual([
    "create table function (begin int)",
    "select 1",
  ]);
});

test("SQLite triggers and PostgreSQL BEGIN ATOMIC bodies are kept whole", () => {
  const sqliteTrg =
    "CREATE TRIGGER t AFTER INSERT ON x WHEN new.a > 0 BEGIN\n  UPDATE y SET n = CASE WHEN n IS NULL THEN 1 ELSE n + 1 END;\n  DELETE FROM z;\nEND";
  expect(texts(`${sqliteTrg}; select 1`, "sqlite")).toEqual([sqliteTrg, "select 1"]);
  const pgProc = "CREATE PROCEDURE ins(a int) LANGUAGE SQL BEGIN ATOMIC INSERT INTO t VALUES (a); INSERT INTO t VALUES (a); END";
  expect(texts(`${pgProc}; select 1`)).toEqual([pgProc, "select 1"]);
});

test("compound offsets stay exact and statementAt finds the body", () => {
  const sql = "select 0;\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END;\nselect 3";
  const st = splitStatements(sql, "mySql");
  expect(st).toHaveLength(3);
  for (const s of st) expect(sql.slice(s.from, s.to)).toBe(s.text);
  expect(statementAt(st, sql.indexOf("SELECT 2"))?.text).toBe(st[1].text);
});

test("delimiterAt gives the delimiter in effect at an offset", () => {
  const sql = "select 1;\nDELIMITER //\nselect 2 //\nDELIMITER ;\nselect 3;";
  expect(delimiterAt(sql, 3, "mySql")).toBe(";");
  expect(delimiterAt(sql, sql.indexOf("select 2"), "mySql")).toBe("//");
  expect(delimiterAt(sql, sql.indexOf("select 3"), "mySql")).toBe(";");
  expect(delimiterAt(sql, sql.indexOf("select 2"), "postgres")).toBe(";");
  // A selection inside the `//` region splits with that delimiter.
  const sel = sql.slice(sql.indexOf("select 2"), sql.indexOf("DELIMITER ;"));
  expect(splitStatements(sel, "mySql", { delimiter: "//" }).map((s) => s.text)).toEqual(["select 2"]);
});

// ---- Review round 1: BEGIN / CASE outside a statement start never open a body ----

test("a BEGIN or CASE that is not at a statement start never glues the next statement", () => {
  const script1 = "create procedure p() begin set @case = 1; end;\ndrop table x;\ncreate procedure q() begin select 1; end;";
  expect(texts(script1, "mySql")).toEqual([
    "create procedure p() begin set @case = 1; end",
    "drop table x",
    "create procedure q() begin select 1; end",
  ]);
  const script2 = "create procedure p() update shifts set begin = now();\ndrop table x;\ncreate procedure q() begin select 1; end;";
  expect(texts(script2, "mySql")).toEqual([
    "create procedure p() update shifts set begin = now()",
    "drop table x",
    "create procedure q() begin select 1; end",
  ]);
  // The inputs that ran `DROP TABLE x` on the servers: the DROP is never in the CREATE.
  for (const sql of [
    "create procedure p() select begin from t; drop table x; end",
    "create procedure p() update t set begin = 1; drop table x; end",
    "create procedure p() set @begin = 1; drop table x; end",
    "create trigger tr before insert on y for each row insert into l select begin from t2; drop table x; end",
    "create event e on schedule every 1 day do select begin from t; drop table x; end",
    "create procedure p() begin declare continue handler for sqlexception select begin from t; end; drop table x; end",
    "create procedure p() begin set @case = 1; end; drop table x; end",
    "create procedure p() begin select t.case from t; end; drop table x; end",
  ]) {
    const st = texts(sql, "mySql");
    expect(st, sql).toContain("drop table x");
    expect(st.find((s) => /^create/i.test(s)), sql).not.toMatch(/drop table/i);
  }
});

test("routine characteristics and non-BEGIN compound bodies", () => {
  const fn =
    "CREATE FUNCTION f(a DECIMAL(10,2)) RETURNS VARCHAR(20) CHARACTER SET utf8mb4 COMMENT 'x; y' " +
    "NOT DETERMINISTIC READS SQL DATA SQL SECURITY INVOKER BEGIN DECLARE s VARCHAR(20); SET s = 'a'; RETURN s; END";
  const loop = "CREATE PROCEDURE p() MODIFIES SQL DATA lbl: LOOP SELECT 1; LEAVE lbl; END LOOP lbl";
  const iff = "CREATE PROCEDURE p() IF @a THEN SELECT 1; ELSE SELECT 2; END IF";
  expect(texts([fn, loop, iff, "select 9"].join(";\n"), "mySql")).toEqual([fn, loop, iff, "select 9"]);
});

// ---- Review round 2: every shape the tracker knows, alone and followed by a DROP ----

const ROUND2_SINGLES = [
  "create function f() returns int return (select 1)",
  "create function f() returns decimal(10,2) deterministic return 1",
  "create function f() returns varchar(10) charset utf8mb4 collate utf8mb4_bin return 'a'",
  "create procedure p() comment 'begin' select 1",
  "create procedure p() comment 'x;y' language sql not deterministic contains sql sql security invoker select 1",
  "create definer = root@localhost procedure p() select 1",
  "create definer=current_user() procedure p() select 1",
  "create definer=`a`@`%` trigger tr before insert on y for each row set new.a = 1",
  "create procedure if not exists p() select 1",
  "create trigger tr before insert on y for each row set new.a = 1",
  "create trigger tr before insert on y for each row follows other set new.a = 1",
  "create event e on schedule every 1 day do begin select 1; end",
  "create event e on schedule every 1 day do select 1",
  "create procedure p() begin end",
  "create procedure p() l: begin select 1; end l",
  "create procedure p() begin not atomic select 1; end",
  "create procedure p() begin if x then select case when a then 1 else 2 end from t; end if; end",
  "create procedure p() begin select case `end` when 1 then 2 end from t; end",
  "create procedure p() begin select t.`end` from t; end",
  "create procedure p() begin -- end;\n select 1; end",
  "create procedure p() begin /* end; */ select 1; end",
  "create procedure p() begin # end;\n select 1; end",
  "create procedure p() begin select 'end;'; end",
  "create procedure p() begin declare c cursor for select begin from t; end",
  "create procedure p() begin declare exit handler for sqlexception begin select 1; end; end",
  "create procedure p() begin repeat set @i = @i + 1; until @i > 3 end repeat; end",
];

test("round 2: each single statement stays whole, and a following DROP is never glued to it", () => {
  for (const single of ROUND2_SINGLES) {
    expect(texts(`${single};  \n`, "mySql"), single).toEqual([single]);
    const st = texts(`${single};\ndrop table x;\ncreate procedure q() begin select 1; end;`, "mySql");
    expect(st, single).toEqual([single, "drop table x", "create procedure q() begin select 1; end"]);
  }
});

// #51: the Rust driver refuses a second CREATE that follows a body without any separator
// (`round2_second_statements_are_refused`). The splitter must hand it over whole, never as
// two statements that would each run.
test("a second CREATE without a separator is not presented as a statement of its own", () => {
  const glued = "create procedure p() begin end create procedure q() begin end";
  expect(texts(glued, "mySql")).toEqual([glued]);
  expect(texts(`${glued};`, "mySql")).toEqual([glued]);
  // With a `;` in the second body the splitter gives up (plain statements): no piece is a
  // well-formed CREATE of `q`, and the driver refuses the first one.
  const st = texts("create procedure p() begin end create procedure q() begin select 1; end; select 2", "mySql");
  expect(st[0]).toBe("create procedure p() begin end create procedure q() begin select 1");
  expect(st.some((s) => /^create procedure q/i.test(s))).toBe(false);
});

// #51: `DO expr` is a statement (the Rust tracker and this one took it for a loop's DO and gave up).
test("a DO statement in a body does not break the body apart", () => {
  for (const single of [
    "create procedure p() begin do 1; do sleep(0), release_lock('x'); end",
    "create procedure p() begin if @a then do 1; else do 2; end if; end",
    "create procedure p() loop do 1; end loop",
    "create procedure p() begin while @a do do 1; end while; end",
    "create procedure p() do 1",
  ]) {
    expect(texts(`${single};\ndrop table x;`, "mySql"), single).toEqual([single, "drop table x"]);
  }
  // `do begin` is `DO` of a column named begin: no block, the DROP is its own statement.
  expect(texts("create procedure p() begin do begin; end; drop table x; end", "mySql")).toEqual([
    "create procedure p() begin do begin; end",
    "drop table x",
    "end",
  ]);
});

// ---- SQL Server: GO batches and T-SQL statements (SQL Server step 1, Task 6) ----

const batches = (sql: string) => splitBatches(sql).batches.map((s) => s.text);
const tsql = (sql: string) => texts(sql, "sqlServer");

test("go_separates_batches_only_on_its_own_line", () => {
  expect(batches("select 1\nGO\nselect 2")).toEqual(["select 1", "select 2"]);
  expect(batches("select 1\ngo\nselect 2\nGo\nselect 3\ngO")).toEqual(["select 1", "select 2", "select 3"]);
  expect(batches("select 1\r\n  GO  -- fin\r\nselect 2")).toEqual(["select 1", "select 2"]);
  expect(batches("select 1\n\tGO--x; select 9\nselect 2")).toEqual(["select 1", "select 2"]);
  expect(batches("GO\nselect 1\nGO")).toEqual(["select 1"]);
  // Comments may follow GO on its line: block comments that end there, then a `--` one.
  expect(batches("select 1\nGO /* x */\nselect 2\ngo/* a /* b */ */ /* c */ -- d\nselect 3\nGO 2 /* twice */")).toEqual([
    "select 1",
    "select 2",
    "select 3",
    "select 3",
  ]);
  // A GO line splits wherever the statement is: inside parentheses or a block too (SSMS).
  expect(batches("select (1\nGO\n)")).toEqual(["select (1", ")"]);
  expect(batches("begin\nselect 1;\nGO\nend")).toEqual(["begin\nselect 1;", "end"]);
  // Never inside a string, a bracketed or quoted name, or a block comment.
  const whole = [
    "select 'a\nGO\nb'",
    "select N'a\nGO\n'",
    "select 1 /* a\nGO\n*/",
    "select 1 /* /* */\nGO\n*/",
    "select [a\nGO\n] from t",
    'select "a\nGO\n" from t',
    "select [GO] from t",
    "select 1 /* GO */",
    "select 'GO'",
  ];
  for (const sql of whole) expect(batches(sql), sql).toEqual([sql]);
  // Not a GO line: another word, something else on the line, or no line break before it.
  const one = [
    "select 1\nGOTO done",
    "select 1 GO",
    "select 1\nGO select 2",
    "select 1\nGO;",
    "select 1\nGO /* x\n*/",
    "select 1\nGO /* x */ select 2",
    "select 1\nGO /* x",
    "select 1\n/* x */ GO",
    "select 1 /* x */ GO",
    "select 1\n/* x\n*/ GO",
    "select 1\n;GO",
    "select 1\nGO2",
    "select 1\nGO 2x",
    "select 1\nGO 2 3",
    "select 1\nGO -1",
    "select 1\nGO 1.5",
    "select 1\n[GO]",
    "select 1\n@GO",
    "select 1\nGO.x",
  ];
  for (const sql of one) expect(batches(sql), sql).toEqual([sql]);
  // The white space of a GO line is the lexer's: what it skips is never sent as a batch.
  expect(batches("select 1\n\u00a0GO\f\nselect 2")).toEqual(["select 1", "select 2"]);
  // What is not closed runs to the end of the text: a later GO line is inside it.
  expect(batches("select 1\nGO\nselect [a\nGO\nselect 2")).toEqual(["select 1", "select [a\nGO\nselect 2"]);
  expect(batches("select 'a\nGO\nselect 2")).toEqual(["select 'a\nGO\nselect 2"]);
  expect(batches("select 1 /* /* */\nGO\nselect 2")).toEqual(["select 1 /* /* */\nGO\nselect 2"]);
  // A line comment ends at its line: the GO line after it counts.
  expect(batches("select 1 -- 'a\nGO\nselect 2 -- [b\rGO")).toEqual(["select 1 -- 'a", "select 2 -- [b"]);
});

test("batches keep their offsets and their comments; batches without code are dropped", () => {
  const sql = "  -- first\nselect 1;\nGO\n\n-- only a comment\nGO\n;\nGO\n /* b */ select 2 -- end\nGO";
  const { batches: b, error } = splitBatches(sql);
  expect(error).toBeNull();
  expect(b.map((s) => s.text)).toEqual(["-- first\nselect 1;", "/* b */ select 2 -- end"]);
  for (const s of b) expect(sql.slice(s.from, s.to)).toBe(s.text);
  expect(splitBatches("").batches).toEqual([]);
  expect(splitBatches("GO\nGO 3\n  go").batches).toEqual([]);
});

test("go_count_repeats_the_batch", () => {
  const { batches: b, error } = splitBatches("insert into t default values\nGO 3\nselect 2\ngo 1 -- once");
  expect(error).toBeNull();
  expect(b.map((s) => s.text)).toEqual([
    "insert into t default values",
    "insert into t default values",
    "insert into t default values",
    "select 2",
  ]);
  expect(b[0]).toEqual({ text: "insert into t default values", from: 0, to: 28 });
  expect(b[2]).toEqual(b[0]);
  expect(splitBatches("select 1\nGO 1000").batches).toHaveLength(1000);
  expect(splitBatches("select 1\nGO 0010").batches).toHaveLength(10);
  // Out of range: an error and no batch at all, also for the batches before that line.
  for (const sql of ["select 1\nGO 1001", "select 0\nGO\nselect 1\nGO 99999999999999999999999\nselect 2", "select 1\nGO 0"]) {
    expect(splitBatches(sql), sql).toEqual({ batches: [], error: strings.sqlServer.editor.goCountTooLarge });
  }
  // The count of a GO line inside a comment or a string is no count.
  expect(splitBatches("select 1 /*\nGO 5000\n*/").error).toBeNull();
  // Many GO 1000 lines: bounded, with its own message.
  expect(splitBatches("select 1\nGO 1000\n".repeat(101))).toEqual({
    batches: [],
    error: strings.sqlServer.editor.tooManyBatches,
  });
  expect(splitBatches("select 1\nGO 1000\n".repeat(100)).batches).toHaveLength(100_000);
  // Repeated batches are bounded in size too: 1 MB under GO 1000 would be a gigabyte.
  const big = `select '${"x".repeat(1 << 20)}'`;
  expect(splitBatches(`${big}\nGO 1000`)).toEqual({ batches: [], error: strings.sqlServer.editor.batchesTooLarge });
  expect(splitBatches(`${big}\nGO 17`).error).toBe(strings.sqlServer.editor.batchesTooLarge);
  expect(splitBatches(`${big}\nGO 15`).batches).toHaveLength(15);
  // The copies are one object, not fifteen megabytes; a script without a count has no limit.
  expect(new Set(splitBatches(`${big}\nGO 15`).batches).size).toBe(1);
  expect(splitBatches(`${big}\nGO\n`.repeat(20)).batches).toHaveLength(20);
});

test("semicolons_split_inside_a_batch", () => {
  expect(tsql("select 1; select 2;\nGO\nselect 3; select 4")).toEqual(["select 1", "select 2", "select 3", "select 4"]);
  expect(tsql("select [a;b]; select 'c;d'; select \"e;f\"; select 1 -- g;h\n; select /* i;j */ 2")).toEqual([
    "select [a;b]",
    "select 'c;d'",
    'select "e;f"',
    "select 1 -- g;h",
    "select /* i;j */ 2",
  ]);
  expect(tsql("select [it's]; select [a]]b;]; select N'x;'';y'")).toEqual([
    "select [it's]",
    "select [a]]b;]",
    "select N'x;'';y'",
  ]);
  // No backslash escape, nested comments, and what is not closed runs to the end.
  expect(tsql("select 'a\\'; select 2")).toEqual(["select 'a\\'", "select 2"]);
  expect(tsql("select 1 /* /* ; */ ; */; select 2")).toEqual(["select 1 /* /* ; */ ; */", "select 2"]);
  expect(tsql("select 1; select [a; select 2;\nGO\nselect 3")).toEqual(["select 1", "select [a; select 2;\nGO\nselect 3"]);
  // Statements without `;` stay together: the backend reads the text as the batch it is.
  expect(tsql("select 1 drop table t\nselect 2")).toEqual(["select 1 drop table t\nselect 2"]);
  // A `;` in parentheses ends nothing; empty statements and comment-only ones are dropped.
  expect(tsql("select (1; 2); select 3")).toEqual(["select (1; 2)", "select 3"]);
  expect(tsql(";; select 1;;\n-- done\n;")).toEqual(["select 1"]);
  expect(tsql("select 1); select 2")).toEqual(["select 1)", "select 2"]);
  // DECLARE and its SELECT are two statements here (Run Current); one batch for Run All.
  expect(tsql("DECLARE @x int = 1; SELECT @x;")).toEqual(["DECLARE @x int = 1", "SELECT @x"]);
});

test("begin_end_block_is_one_statement", () => {
  const block = "BEGIN\n  SELECT 1;\n  SELECT 2;\nEND";
  expect(tsql(`${block}; SELECT 3;`)).toEqual([block, "SELECT 3"]);
  const tryCatch = "BEGIN TRY\n  SELECT 1/0;\nEND TRY\nBEGIN CATCH\n  SELECT ERROR_MESSAGE();\n  THROW;\nEND CATCH";
  expect(tsql(`${tryCatch}; SELECT 3;`)).toEqual([tryCatch, "SELECT 3"]);
  const nested = "IF @a = 1 BEGIN BEGIN TRY SELECT 1; BEGIN SELECT 2; END; END TRY BEGIN CATCH SELECT 3; END CATCH; END";
  expect(tsql(`${nested}; SELECT 4`)).toEqual([nested, "SELECT 4"]);
  const withCase = "BEGIN SELECT CASE WHEN a = 1 THEN 'x' ELSE 'y' END FROM t; UPDATE t SET a = CASE a WHEN 1 THEN 2 END; END";
  expect(tsql(`${withCase}; SELECT 2`)).toEqual([withCase, "SELECT 2"]);
  const loop = "WHILE @i < 3 BEGIN SET @i += 1; IF @i = 2 BEGIN BREAK; END; END";
  expect(tsql(`${loop}; SELECT @i`)).toEqual([loop, "SELECT @i"]);
  const atomic = "BEGIN ATOMIC WITH (LANGUAGE = N'us_english') SELECT 1; END";
  expect(tsql(`${atomic}; SELECT 2`)).toEqual([atomic, "SELECT 2"]);
  // A CASE outside a block: its END closes it, and the next `;` still ends the statement.
  expect(tsql("SELECT CASE WHEN a = 1 THEN 1 END FROM t; SELECT 2")).toEqual([
    "SELECT CASE WHEN a = 1 THEN 1 END FROM t",
    "SELECT 2",
  ]);
  // BEGIN TRAN and its family open no block.
  expect(tsql("BEGIN TRAN; UPDATE t SET a = 1; COMMIT;")).toEqual(["BEGIN TRAN", "UPDATE t SET a = 1", "COMMIT"]);
  for (const opener of [
    "BEGIN TRANSACTION",
    "begin tran t1 WITH MARK",
    "BEGIN /* x */ TRANSACTION",
    "BEGIN DISTRIBUTED TRANSACTION",
    "BEGIN DIALOG CONVERSATION @h FROM SERVICE a TO SERVICE 'b'",
    "BEGIN CONVERSATION TIMER (@h) TIMEOUT = 5",
  ]) {
    expect(tsql(`${opener}; SELECT 1; SELECT 2`), opener).toEqual([opener, "SELECT 1", "SELECT 2"]);
  }
  // END CONVERSATION is a statement: it closes no block.
  expect(tsql("BEGIN END CONVERSATION @h; SELECT 1; END; SELECT 2")).toEqual([
    "BEGIN END CONVERSATION @h; SELECT 1; END",
    "SELECT 2",
  ]);
});

test("END closes the right opener, and words that only look like keywords open nothing", () => {
  // `END catch`: the END of the CASE, then an alias; the CATCH block is still open.
  const alias = "BEGIN CATCH SELECT CASE WHEN 1 = 1 THEN 1 END catch; SELECT 2; END CATCH";
  expect(tsql(`${alias}; SELECT 3`)).toEqual([alias, "SELECT 3"]);
  // A plain END closes no TRY.
  expect(tsql("BEGIN TRY SELECT 1; END; SELECT 2; END TRY; SELECT 3")).toEqual([
    "BEGIN TRY SELECT 1; END; SELECT 2; END TRY",
    "SELECT 3",
  ]);
  // An END without a BEGIN closes nothing; a CASE left open ends with its statement.
  expect(tsql("END; SELECT 1; END TRY; SELECT 2")).toEqual(["END", "SELECT 1", "END TRY", "SELECT 2"]);
  expect(tsql("SELECT CASE WHEN a THEN 1; BEGIN SELECT 2; END; SELECT 3")).toEqual([
    "SELECT CASE WHEN a THEN 1",
    "BEGIN SELECT 2; END",
    "SELECT 3",
  ]);
  // Names, strings and comments are not keywords.
  for (const sql of [
    "SELECT [BEGIN] FROM t",
    'SELECT "begin" FROM t',
    "SELECT 'BEGIN'",
    "SELECT @begin, #begin.a, @@begin",
    "SELECT 1 /* BEGIN /* CASE */ */",
    "SELECT beginning, ended, cases FROM t",
    "SELECT [case], [end] FROM t",
  ]) {
    expect(tsql(`${sql}; SELECT 2`), sql).toEqual([sql, "SELECT 2"]);
  }
  expect(tsql("SELECT 1 -- BEGIN\n; SELECT 2 -- CASE\n; SELECT 3")).toEqual(["SELECT 1 -- BEGIN", "SELECT 2 -- CASE", "SELECT 3"]);
  // A block that is not closed runs to the end of its batch, not further.
  expect(tsql("BEGIN SELECT 1; SELECT 2;\nGO\nSELECT 3; SELECT 4")).toEqual([
    "BEGIN SELECT 1; SELECT 2;",
    "SELECT 3",
    "SELECT 4",
  ]);
});

test("a statement is never cut out of the block it is written in", () => {
  // A `;` inside parentheses ends nothing, and closes no CASE: its END is the CASE's, the
  // DELETE stays in its block (Run Current on it runs the block, with whatever guards it).
  const block = "begin select case when 1=1 then (select 1; ) end; delete from t; end";
  expect(tsql(block)).toEqual([block]);
  expect(tsql(`if @ok = 1 ${block}; select 2`)).toEqual([`if @ok = 1 ${block}`, "select 2"]);
  // Text that is not well formed keeps its block open to the end of the batch: nothing in it
  // becomes a statement of its own, and the server refuses the whole.
  for (const open of [
    "BEGIN SELECT (CASE WHEN a THEN 1; END; DELETE FROM t; END; SELECT 3", // CASE and ( left open
    "BEGIN SELECT CASE WHEN a THEN 1; DELETE FROM t; END; SELECT 3", // the END is the CASE's
    "BEGIN TRY BEGIN SELECT 1; END TRY; DELETE FROM t; SELECT 3", // END TRY before the inner END
    "BEGIN CATCH BEGIN TRY SELECT 1; END CATCH; DELETE FROM t; END TRY; SELECT 3",
    "BEGIN TRY SELECT 1; END CATCH; DELETE FROM t; SELECT 3",
    "BEGIN SELECT 1; END TRY; DELETE FROM t; SELECT 3",
  ]) {
    expect(tsql(`SELECT 0; ${open}\nGO\nSELECT 9`), open).toEqual(["SELECT 0", open, "SELECT 9"]);
  }
  // A CASE without END takes the next END: the DELETE is still inside the block.
  expect(tsql("BEGIN SELECT CASE WHEN a THEN 1; END; DELETE FROM t; END; SELECT 3")).toEqual([
    "BEGIN SELECT CASE WHEN a THEN 1; END; DELETE FROM t; END",
    "SELECT 3",
  ]);
  // A string that is not closed runs to the end of the text, GO lines included.
  const unclosed = "IF @a = 1 BEGIN DELETE FROM t; SELECT 'x; END; SELECT 3\nGO\nSELECT 9";
  expect(tsql(`SELECT 0; ${unclosed}`)).toEqual(["SELECT 0", unclosed]);
});

test("module_definition_runs_to_the_batch_end", () => {
  const proc = "CREATE PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END";
  expect(tsql(`${proc}\nGO\nSELECT 3; SELECT 4`)).toEqual([proc, "SELECT 3", "SELECT 4"]);
  expect(batches(`${proc}\nGO\nEXEC p`)).toEqual([proc, "EXEC p"]);
  for (const module of [
    "CREATE PROC p @a int AS SELECT 1; SELECT @a; RETURN 0",
    "create or alter procedure [dbo].[p] as set nocount on; select 1;",
    "ALTER PROCEDURE p AS SELECT 1; SELECT 2",
    "CREATE FUNCTION f (@a int) RETURNS int AS BEGIN DECLARE @b int = @a; RETURN @b; END;",
    "CREATE OR ALTER FUNCTION f () RETURNS TABLE AS RETURN (SELECT 1 AS a);",
    "CREATE TRIGGER tr ON t AFTER INSERT AS SET NOCOUNT ON; INSERT INTO log SELECT * FROM inserted;",
    "ALTER TRIGGER tr ON t AFTER UPDATE AS IF UPDATE(a) BEGIN SELECT 1; END; SELECT 2;",
    "CREATE VIEW v AS SELECT 1 AS a; SELECT 2",
    "CREATE /* c */ OR -- d\n ALTER VIEW v AS SELECT 1; SELECT 2",
    "-- header\nCREATE PROCEDURE p AS SELECT 1; SELECT 2",
  ]) {
    expect(tsql(`SELECT 0;\nGO\n${module}\nGO\nSELECT 9`), module).toEqual(["SELECT 0", module, "SELECT 9"]);
    // After a `;` in the same batch too: Run Current on it sends the whole definition.
    expect(tsql(`SELECT 0; ${module}`), module).toEqual(["SELECT 0", module]);
  }
  // Not modules: their `;` end them.
  for (const plain of [
    "CREATE TABLE t (a int)",
    "ALTER TABLE t ADD b int",
    "CREATE INDEX i ON t (a)",
    "CREATE PARTITION FUNCTION pf (int) AS RANGE LEFT FOR VALUES (1)",
    "GRANT CREATE PROCEDURE TO [user]",
    "DROP PROCEDURE p",
    "EXEC sp_rename 'a', 'b'",
    "SELECT [CREATE], 'PROCEDURE'",
  ]) {
    expect(tsql(`${plain}; SELECT 1; SELECT 2`), plain).toEqual([plain, "SELECT 1", "SELECT 2"]);
  }
});

test("else_glues_to_if", () => {
  expect(tsql("IF @a = 1 SELECT 1; ELSE SELECT 2; SELECT 3")).toEqual(["IF @a = 1 SELECT 1; ELSE SELECT 2", "SELECT 3"]);
  expect(tsql("IF @a = 1 SELECT 1; ELSE IF @a = 2 SELECT 2; else SELECT 3; SELECT 4")).toEqual([
    "IF @a = 1 SELECT 1; ELSE IF @a = 2 SELECT 2; else SELECT 3",
    "SELECT 4",
  ]);
  expect(tsql("IF @a = 1 BEGIN SELECT 1; END; -- no\nELSE BEGIN SELECT 2; END; SELECT 3")).toEqual([
    "IF @a = 1 BEGIN SELECT 1; END; -- no\nELSE BEGIN SELECT 2; END",
    "SELECT 3",
  ]);
  // No `;` before ELSE: nothing to glue. An ELSE that starts its batch stays alone.
  expect(tsql("IF @a = 1 SELECT 1 ELSE SELECT 2; SELECT 3")).toEqual(["IF @a = 1 SELECT 1 ELSE SELECT 2", "SELECT 3"]);
  expect(tsql("SELECT 1;\nGO\nELSE SELECT 2; SELECT 3")).toEqual(["SELECT 1", "ELSE SELECT 2", "SELECT 3"]);
  // The ELSE of a CASE and names are not that ELSE.
  expect(tsql("SELECT 1; SELECT CASE WHEN a THEN 1 ELSE 2 END; SELECT [else]; SELECT elsewhere")).toHaveLength(4);
  const glued = splitStatements("IF 1 = 1 SELECT 1;\nELSE SELECT 2;", "sqlServer");
  expect(glued).toEqual([{ text: "IF 1 = 1 SELECT 1;\nELSE SELECT 2", from: 0, to: 32 }]);
});

test("T-SQL statement offsets are exact and statementAt finds the statement under the cursor", () => {
  const sql = "select 1;\nBEGIN\n  select 2;\nEND;\nGO\nselect 3";
  const stmts = splitStatements(sql, "sqlServer");
  for (const s of stmts) expect(sql.slice(s.from, s.to)).toBe(s.text);
  expect(stmts.map((s) => s.text)).toEqual(["select 1", "BEGIN\n  select 2;\nEND", "select 3"]);
  expect(statementAt(stmts, sql.indexOf("select 2"))?.text).toBe("BEGIN\n  select 2;\nEND");
  expect(statementAt(stmts, sql.indexOf("GO") + 1)?.text).toBe("BEGIN\n  select 2;\nEND");
  expect(statementAt(stmts, sql.length)?.text).toBe("select 3");
  expect(delimiterAt(sql, 12, "sqlServer")).toBe(";");
});

test("the other dialects know neither GO lines nor T-SQL blocks", () => {
  for (const d of ["postgres", "mySql", "sqlite"] as const) {
    expect(texts("select 1\nGO\nselect 2; begin select 3; end; select [a;b]", d).length, d).toBeGreaterThanOrEqual(3);
    expect(texts("select 1\nGO\nselect 2", d), d).toEqual(["select 1\nGO\nselect 2"]);
    expect(texts("begin tran; select 1; commit", d), d).toEqual(["begin tran", "select 1", "commit"]);
  }
  expect(texts("begin select 1; end; select 2", "postgres")).toEqual(["begin select 1", "end", "select 2"]);
});

// ---- Properties (seeded generator: the repository has no property-testing library) ----

/** mulberry32: a small seeded generator, so a failure names its seed. */
function rng(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const PIECES = [
  ..."\n\n\n\r\t  ;;()[]'\"`\\/*-.,=@#$:",
  "GO", "go", "GO 3", "GO 0", "GO 2000", "\nGO\n", "\n go -- x\n", "\r\nGO 2\r\n", "\nGO /* c */", "GOTO", "--", "-- c", "/*", "*/", "/* x */", "''", "]]", '""',
  "N'", "[a]", "'s'", "BEGIN", "END", "TRY", "CATCH", "CASE", "WHEN", "ELSE", "IF", "WHILE", "TRAN", "TRANSACTION", "DISTRIBUTED",
  "CONVERSATION", "CREATE", "ALTER", "OR", "PROCEDURE", "VIEW", "FUNCTION", "TRIGGER", "AS", "SELECT", "DISTINCT", "TOP", "FROM", "INTO",
  "UNION", "WITH", "DELETE", "DROP", "EXEC", "@x", "@@y", "#t", "##g", "0x1F", "1", "2.5", "1e3", "a", "t", "é", " ", "　", "\u0001", "😀",
];

function randomSql(next: () => number): string {
  const n = 1 + Math.floor(next() * 40);
  let out = "";
  for (let i = 0; i < n; i++) {
    out += PIECES[Math.floor(next() * PIECES.length)];
    if (next() < 0.5) out += " ";
  }
  return out;
}

/** Is `line` a GO separator line? Written apart from the splitter, to check it. */
function isGoLine(line: string): boolean {
  const ws = "[\\u0000-\\u0020\\u0085\\s]";
  const head = new RegExp(`^${ws}*go(?:${ws}+\\d+)?`, "i").exec(line);
  if (!head) return false;
  let rest = line.slice(head[0].length);
  for (;;) {
    rest = rest.replace(new RegExp(`^${ws}+`), "");
    if (rest === "" || rest.startsWith("--")) return true;
    if (!rest.startsWith("/*")) return false;
    // One block comment, nested ones included.
    let depth = 0;
    let i = 0;
    do {
      if (rest.startsWith("/*", i)) {
        depth++;
        i += 2;
      } else if (rest.startsWith("*/", i)) {
        depth--;
        i += 2;
      } else i++;
    } while (depth > 0 && i < rest.length);
    if (depth > 0) return false;
    rest = rest.slice(i);
  }
}
const lineOf = (sql: string, pos: number) => {
  let a = pos;
  while (a > 0 && sql[a - 1] !== "\n" && sql[a - 1] !== "\r") a--;
  let b = pos;
  while (b < sql.length && sql[b] !== "\n" && sql[b] !== "\r") b++;
  return sql.slice(a, b);
};

/**
 * What must hold for any text: every part is an exact slice of the text, in order; putting
 * the parts back between the text around them gives the text again, byte for byte; and no
 * code is left outside the parts except `;` and GO lines.
 */
function checkParts(sql: string, parts: Statement[], seed: number) {
  let pos = 0;
  let rebuilt = "";
  const distinct = parts.filter((p, i) => i === 0 || p !== parts[i - 1]);
  for (const p of distinct) {
    expect(p.from, `seed ${seed}`).toBeGreaterThanOrEqual(pos);
    expect(p.to, `seed ${seed}`).toBeGreaterThan(p.from);
    expect(p.text, `seed ${seed}`).toBe(sql.slice(p.from, p.to));
    rebuilt += sql.slice(pos, p.from) + p.text;
    pos = p.to;
  }
  expect(rebuilt + sql.slice(pos), `seed ${seed}`).toBe(sql);
  let k = 0;
  for (const t of tokenize(sql, "sqlServer")) {
    if (t.kind === "lineComment" || t.kind === "blockComment") continue;
    while (k < distinct.length && distinct[k].to <= t.from) k++;
    const inside = k < distinct.length && distinct[k].from <= t.from && t.to <= distinct[k].to;
    if (inside) continue;
    if (t.kind === "punct" && sql[t.from] === ";") continue;
    expect(isGoLine(lineOf(sql, t.from)), `seed ${seed}: ${JSON.stringify(sql)} leaves code out at ${t.from}`).toBe(true);
  }
}

test("property: T-SQL splitting loses no byte, never throws, and splitting a part again gives that part", () => {
  for (let seed = 1; seed <= 3000; seed++) {
    const sql = randomSql(rng(seed));
    const tokens = tokenize(sql, "sqlServer");
    // Tokens: in order, not empty, apart only by white space, and only the last may be open.
    let at = 0;
    tokens.forEach((t, i) => {
      expect(t.from, `seed ${seed}`).toBeGreaterThanOrEqual(at);
      expect(t.to, `seed ${seed}`).toBeGreaterThan(t.from);
      expect(sql.slice(at, t.from), `seed ${seed}`).toMatch(/^[\u0000- \u0085\s]*$/);
      if (!t.closed) expect([i, t.to], `seed ${seed}`).toEqual([tokens.length - 1, sql.length]);
      at = t.to;
    });
    expect(sql.slice(at), `seed ${seed}`).toMatch(/^[\u0000- \u0085\s]*$/);

    const stmts = splitStatements(sql, "sqlServer");
    checkParts(sql, stmts, seed);
    for (const s of stmts) {
      // A `;` on a line that would be a GO line without it (`select 1; GO`, `GO /* c */;`):
      // no GO line in the script, one in the statement taken alone. The only parts that do
      // not split into themselves; the server refuses their GO.
      if (splitBatches(s.text).batches.length !== 1 || splitBatches(s.text).batches[0].text !== s.text) continue;
      expect(splitStatements(s.text, "sqlServer").map((x) => x.text), `seed ${seed}: ${JSON.stringify(sql)}`).toEqual([s.text]);
    }
    const { batches: b, error } = splitBatches(sql);
    if (error !== null) expect(b, `seed ${seed}`).toEqual([]);
    else {
      checkParts(sql, b, seed);
      for (const s of b) {
        expect(splitBatches(s.text), `seed ${seed}: ${JSON.stringify(sql)}`).toEqual({
          batches: [{ text: s.text, from: 0, to: s.text.length }],
          error: null,
        });
        // The statements of a batch are inside it.
        for (const x of splitStatements(s.text, "sqlServer")) expect(s.text.slice(x.from, x.to)).toBe(x.text);
      }
    }
    // The automatic TOP adds its clause or nothing: every other byte stays.
    const top = applyAutoLimit(sql, "sqlServer", 7);
    if (top !== sql) expect(top.replace(" TOP (7)", ""), `seed ${seed}`).toBe(sql);
  }
}, 120_000);

test("property: one megabyte of hostile T-SQL is read in linear time", () => {
  const MB = 1 << 20;
  const fill = (piece: string, n = MB) => piece.repeat(Math.ceil(n / piece.length)).slice(0, n);
  // Each shape feeds one loop of the lexer or of the splitters with its worst input.
  const shapes = [
    "[", "[]]", "'", "/*", "--\n", ";", "(", "\u00a0", "@", "1e", "0x", // lexer runs
    "GO\n", "GO ", " GO", "GO 2 -- x\n", "GO /* c */ ", "GO /* c */\n", "x\nGO 1000\n", "GO 1 2\n", // GO lines: before, after, counts
    "BEGIN ", "CASE ", "END TRY ", "BEGIN /* c */ ", "END -- c\n", "ELSE x; ", "CREATE OR ALTER ", // blocks, look-ahead, glue
    "select [a]]b], N'it''s' from t -- c\n",
  ].map((piece) => fill(piece));
  shapes.push(fill("BEGIN ", MB / 2) + fill("END TRY ", MB / 2), fill("BEGIN TRY CASE ", MB / 2) + fill("END CATCH END TRY ", MB / 2));
  /**
   * Loop steps per character of text. The scanner and the splitters count their own steps
   * (`tsqlWork`): the count depends on the text alone, not on the machine. The worst shape
   * takes 3 steps per character; a quadratic step would take hundreds of thousands.
   */
  const STEPS_PER_CHAR = 6;
  const steps = (run: () => unknown) => {
    tsqlWork.steps = 0;
    run();
    return tsqlWork.steps / MB;
  };
  let worst = 0;
  shapes.forEach((sql, i) => {
    expect(sql.length).toBe(MB);
    const used = [steps(() => splitStatements(sql, "sqlServer")), steps(() => splitBatches(sql))];
    for (const n of used) expect(n, `shape ${i}: ${JSON.stringify(sql.slice(0, 24))}`).toBeLessThan(STEPS_PER_CHAR);
    worst = Math.max(worst, ...used);
  });
  // The automatic TOP: one megabyte SELECT it rewrites, and texts it reads to the end to refuse.
  const select = `select ${fill("a, (b), [c], 'd', /* e */ ", MB - 14)} from t`;
  expect(steps(() => expect(applyAutoLimit(select, "sqlServer", 100)).toHaveLength(MB + 10))).toBeLessThan(STEPS_PER_CHAR);
  for (const refused of [`select ${fill("(", MB - 7)}`, `select ${fill("a ", MB - 8)}£`, `select ${fill("a, ", MB - 16)} into #t`]) {
    expect(steps(() => expect(applyAutoLimit(refused, "sqlServer", 100)).toBe(refused))).toBeLessThan(STEPS_PER_CHAR);
  }
  // The counter does count: the bound above is not met by counting nothing.
  expect(worst).toBeGreaterThan(1);
  // Twice the text, twice the steps (and not four times).
  const half = steps(() => splitStatements(fill("BEGIN TRY CASE x; END /* c */ ", MB / 2), "sqlServer"));
  const whole = steps(() => splitStatements(fill("BEGIN TRY CASE x; END /* c */ ", MB), "sqlServer"));
  expect(whole / half).toBeGreaterThan(1.9);
  expect(whole / half).toBeLessThan(2.1);
  // The hard cases give what they should, at that size too.
  expect(splitStatements(fill("["), "sqlServer")).toHaveLength(1);
  expect(splitStatements(fill("select 1;\n"), "sqlServer")).toHaveLength(Math.ceil(MB / 10));
  expect(splitBatches(fill("select 1\nGO\n")).batches).toHaveLength(Math.ceil(MB / 12));
  expect(splitBatches(fill("x\nGO 1000\n")).error).toBe(strings.sqlServer.editor.tooManyBatches);
}, 600_000);

test("splits_clickhouse_statements", () => {
  const ch = (sql: string) => texts(sql, "clickHouse");
  // Strings with escapes, line comments of every kind, heredocs: their `;` never cut.
  expect(ch("select 'a\\';b'; select 2")).toEqual(["select 'a\\';b'", "select 2"]);
  expect(ch("select 1 # a;b\n; select 2 // c;d\n; select 3 #!e;f\n")).toEqual([
    "select 1 # a;b",
    "select 2 // c;d",
    "select 3 #!e;f",
  ]);
  expect(ch("select $x$a;b$x$; select $1$c;d$1$; select 3")).toEqual(["select $x$a;b$x$", "select $1$c;d$1$", "select 3"]);
  expect(ch("select {p:Enum8('a;b' = 1)}; select 2")).toEqual(["select {p:Enum8('a;b' = 1)}", "select 2"]);
  // The server's own reading, not lang-sql's: `#x` and `a$x$` hide nothing.
  expect(ch("select 1 #x; select 2")).toEqual(["select 1 #x", "select 2"]);
  expect(ch("select a$x$; select 2; select $x$")).toEqual(["select a$x$", "select 2", "select $x$"]);
  // A number then a heredoc, `1e-` then `-`: what the server reads.
  expect(ch("select 1$x$; drop table t; $x$")).toEqual(["select 1$x$; drop table t; $x$"]);
  expect(ch("select 1e--; drop table t\n; select 2")).toEqual(["select 1e--", "drop table t", "select 2"]);
});

test("ClickHouse: what is not closed keeps the rest of the text in one statement", () => {
  for (const tail of ["'a\\'", "`a", '"a', "/* /* */", "x'4g'", "$x$a", "$$a"]) {
    const sql = `select 1; select ${tail}; drop table t; select 2`;
    expect(texts(sql, "clickHouse"), sql).toEqual(["select 1", `select ${tail}; drop table t; select 2`]);
  }
});

test("ClickHouse: INSERT data after FORMAT <name> is never split, before or after the SELECT", () => {
  const ch = (sql: string) => texts(sql, "clickHouse");
  expect(ch('insert into t format "CSV"\n\'a;b\';drop table t')).toHaveLength(1);
  expect(ch("insert into t format -- c\nCSV x;drop table t")).toHaveLength(1);
  expect(ch("insert into t select a from input('a String') format CSV\nx;drop table t")).toHaveLength(1);
  expect(ch("insert into t select x from s format CSV\n; drop table t")).toHaveLength(1);
  // A name, not the clause: the text splits at its `;`.
  expect(ch("insert into t select format from s; select 2")).toHaveLength(2);
  expect(ch("insert into t select s.format from s; select 2")).toHaveLength(2);
  expect(ch("insert into format format CSV\nx;y")).toEqual(["insert into format format CSV\nx;y"]);
  // VALUES rows end at their `;`.
  expect(ch("insert into t values ('a;b'), ($$c;d$$); select 2")).toEqual(["insert into t values ('a;b'), ($$c;d$$)", "select 2"]);
});

describe("ClickHouse Unicode quotes, \\G and EXPLAIN INSERT (server Lexer.cpp / parseQuery.cpp)", () => {
  const ch = (sql: string) => splitStatements(sql, "clickHouse").map((s) => s.text);

  test("a ; inside ‘…’ or “…” does not split", () => {
    expect(ch("select ‘a; b’; select 2")).toEqual(["select ‘a; b’", "select 2"]);
    expect(ch("select “a; b” from t; select 2")).toEqual(["select “a; b” from t", "select 2"]);
    // The text Run All would otherwise send as a statement of its own.
    expect(ch("select ‘x; drop table t; ’")).toEqual(["select ‘x; drop table t; ’"]);
    expect(ch("select ‘x; drop table t; ")).toEqual(["select ‘x; drop table t; "]);
    expect(ch("select ‘a'; drop table t; select 2")).toEqual(["select ‘a'; drop table t; select 2"]);
    expect(ch("select 1’; select 2")).toEqual(["select 1’", "select 2"]);
  });

  test("the statement under a cursor inside such a string is the whole statement", () => {
    const sql = "select 1; select ‘a; drop table t; b’; select 3";
    const st = splitStatements(sql, "clickHouse");
    expect(st.map((s) => s.text)).toEqual(["select 1", "select ‘a; drop table t; b’", "select 3"]);
    expect(statementAt(st, sql.indexOf("drop"))?.text).toBe("select ‘a; drop table t; b’");
  });

  test("\\G is a clickhouse-client suffix, not a delimiter of the server's multi-statement parsing", () => {
    // Server: only a Semicolon token ends a statement in parseQuery.cpp (the VerticalDelimiter
    // token of Lexer.cpp is read by no parser); ClientBase.cpp strips a trailing `\G` before it.
    expect(ch("select 1\\G select 2")).toEqual(["select 1\\G select 2"]);
    expect(ch("select 1\\G; select 2")).toEqual(["select 1\\G", "select 2"]);
  });

  test("EXPLAIN … INSERT … FORMAT <name> is followed by data like the INSERT itself", () => {
    // Not shown to be ignored by the server, so the safe reading: the rest is one statement
    // (splitting at a `;` of the data could send a part of it as a statement of its own).
    expect(ch("explain insert into t format CSV\n1;2")).toEqual(["explain insert into t format CSV\n1;2"]);
    expect(ch("explain pipeline insert into t format CSV\n1;2; drop table t")).toEqual([
      "explain pipeline insert into t format CSV\n1;2; drop table t",
    ]);
    // An EXPLAIN of a SELECT is cut as usual.
    expect(ch("explain select 1; select 2")).toEqual(["explain select 1", "select 2"]);
  });
});
