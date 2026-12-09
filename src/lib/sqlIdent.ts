import type { Dialect, ObjectRef } from "./types";

// Quoting for generated SQL. Mirrors src-tauri/src/driver/sql.rs (quote_ident, qualified)
// and the literal escaping of src-tauri/src/driver/dml.rs (render_preview). Keep them in sync.

/**
 * Always-quoted identifier for the dialect (closing quote character doubled): `"x"` on
 * PostgreSQL and SQLite, backticks on MySQL, `[x]` on SQL Server (only `]` is doubled).
 */
export function quoteIdent(dialect: Dialect, name: string): string {
  switch (dialect) {
    case "postgres":
    case "sqlite":
      return `"${name.split('"').join('""')}"`;
    case "mySql":
      return `\`${name.split("`").join("``")}\``;
    case "sqlServer":
      return `[${name.split("]").join("]]")}]`;
    case "clickHouse":
      return `\`${clickHouseEscape(name).split("`").join("\\`")}\``;
  }
}

/**
 * ClickHouse reads a quoted identifier like a string literal: a backslash starts an escape
 * (`\\` is one backslash, a backslash before the quote is the quote), so the backslash is
 * doubled BEFORE the quote is escaped, and NUL is always written `\0`, never raw (the same text as `push_clickhouse_quoted` in Rust). Mirror of `sql::quote_ident` for ClickHouse (docs:
 * SQL reference, "Syntax": identifiers; the escapes are those of string literals).
 */
const clickHouseEscape = (s: string): string => s.split("\\").join("\\\\").split("\0").join("\\0");

/** `schema.name` quoted for the dialect; SQLite's `main` schema is omitted. */
export function qualifiedName(dialect: Dialect, schema: string | null, name: string): string {
  const omit = schema === null || (dialect === "sqlite" && schema === "main");
  return omit ? quoteIdent(dialect, name) : `${quoteIdent(dialect, schema)}.${quoteIdent(dialect, name)}`;
}

/**
 * `schema.name` like the backend's `sql::qualified`: SQLite's `main` schema is KEPT
 * (unlike `qualifiedName`), the name alone when the object has no schema.
 */
export function qualifiedObject(dialect: Dialect, obj: ObjectRef): string {
  return obj.schema === null
    ? quoteIdent(dialect, obj.name)
    : `${quoteIdent(dialect, obj.schema)}.${quoteIdent(dialect, obj.name)}`;
}

/**
 * A text literal. `'` is doubled everywhere. PostgreSQL: a string with a backslash is
 * written `E'…'` with `\` doubled, so it reads the same whatever standard_conforming_strings
 * is; other strings stay `'…'`. MySQL doubles `\` (correct in the default sql_mode; under
 * NO_BACKSLASH_ESCAPES the doubled backslashes would be read literally). SQLite has no
 * escapes. SQL Server: `N'…'` (Unicode, whatever the database collation); `\` is an ordinary
 * character in T-SQL.
 */
export function quoteString(d: Dialect, s: string): string {
  const q = s.split("'").join("''");
  switch (d) {
    case "mySql":
      return `'${q.split("\\").join("\\\\")}'`;
    case "postgres":
      return s.includes("\\") ? `E'${q.split("\\").join("\\\\")}'` : `'${q}'`;
    case "sqlite":
      return `'${q}'`;
    case "sqlServer":
      return `N'${q}'`;
    case "clickHouse":
      // Backslash escapes (`\\`, `\'`); a doubled quote is not what the backend writes.
      return `'${clickHouseEscape(s).split("'").join("\\'")}'`;
  }
}

/**
 * A binary literal from hex digits: `E'\\x…'` on PostgreSQL (mode-independent), `X'…'` on
 * MySQL and SQLite, `0x…` on SQL Server.
 */
export function bytesLiteral(d: Dialect, hex: string): string {
  switch (d) {
    case "postgres":
      return `E'\\\\x${hex}'`;
    case "mySql":
    case "sqlite":
      return `X'${hex}'`;
    case "sqlServer":
      return `0x${hex}`;
    case "clickHouse":
      return `unhex('${hex}')`;
  }
}

/**
 * `SELECT` of the first `n` rows of a table, as the sidebar copies it: `LIMIT n`, and
 * `TOP n` on SQL Server (T-SQL has no LIMIT).
 */
export function firstRowsSql(dialect: Dialect, schema: string | null, name: string, n: number): string {
  const table = qualifiedName(dialect, schema, name);
  switch (dialect) {
    case "postgres":
    case "mySql":
    case "sqlite":
      return `SELECT * FROM ${table} LIMIT ${n};`;
    case "sqlServer":
      return `SELECT TOP ${n} * FROM ${table};`;
    case "clickHouse":
      return `SELECT * FROM ${table} LIMIT ${n};`;
  }
}

const words = (s: string) => new Set(s.trim().split(/\s+/));

/**
 * ClickHouse reserves almost nothing, but a bare identifier spelled like one of the keywords
 * below breaks a clause (`select`, `format`, `final`…): quote it. A conservative list, since
 * quoting a harmless name is free.
 */
export const CLICKHOUSE_RESERVED = words(`
  ALL ALTER AND ANTI ANY ARRAY AS ASC ASOF BETWEEN BOTH BY CASE CAST CLUSTER COLLATE CREATE
  CROSS CUBE CURRENT DATABASE DELETE DESC DESCRIBE DISTINCT DROP ELSE END EXCEPT EXISTS EXPLAIN
  FALSE FETCH FINAL FIRST FOR FORMAT FROM FULL GLOBAL GRANT GROUP HAVING IF ILIKE IN INF INNER
  INSERT INTERSECT INTERVAL INTO IS JOIN KILL LEADING LEFT LIKE LIMIT NAN NATURAL NOT NULL
  OFFSET ON OPTIMIZE OR ORDER OUTER OVER PARTITION PREWHERE PRIMARY RIGHT ROLLUP SAMPLE SELECT
  SEMI SET SETTINGS SHOW SYSTEM TABLE TABLES THEN TOP TOTALS TRAILING TRUE TRUNCATE UNION
  UPDATE USE USING VALUES VIEW WATCH WHEN WHERE WINDOW WITH
`);

/*
 * Reserved words: an identifier spelled like one of these must be quoted. Only the truly
 * reserved words are listed (non-reserved keywords such as `name`, `status` or `key` in
 * PostgreSQL work bare and are not quoted).
 */
const RESERVED: Record<Dialect, Set<string>> = {
  // PostgreSQL appendix C, "reserved" and "reserved (can be function or type)".
  postgres: words(`
    ALL ANALYSE ANALYZE AND ANY ARRAY AS ASC ASYMMETRIC AUTHORIZATION BINARY BOTH CASE CAST
    CHECK COLLATE COLLATION COLUMN CONCURRENTLY CONSTRAINT CREATE CROSS CURRENT_CATALOG
    CURRENT_DATE CURRENT_ROLE CURRENT_SCHEMA CURRENT_TIME CURRENT_TIMESTAMP CURRENT_USER
    DEFAULT DEFERRABLE DESC DISTINCT DO ELSE END EXCEPT FALSE FETCH FOR FOREIGN FREEZE FROM
    FULL GRANT GROUP HAVING ILIKE IN INITIALLY INNER INTERSECT INTO IS ISNULL JOIN LATERAL
    LEADING LEFT LIKE LIMIT LOCALTIME LOCALTIMESTAMP NATURAL NOT NOTNULL NULL OFFSET ON ONLY
    OR ORDER OUTER OVERLAPS PLACING PRIMARY REFERENCES RETURNING RIGHT SELECT SESSION_USER
    SIMILAR SOME SYMMETRIC SYSTEM_USER TABLE TABLESAMPLE THEN TO TRAILING TRUE UNION UNIQUE
    USER USING VARIADIC VERBOSE WHEN WHERE WINDOW WITH
  `),
  // MySQL 8 reserved words (the "(R)" entries of the keyword list).
  mySql: words(`
    ACCESSIBLE ADD ALL ALTER ANALYZE AND AS ASC ASENSITIVE BEFORE BETWEEN BIGINT BINARY BLOB
    BOTH BY CALL CASCADE CASE CHANGE CHAR CHARACTER CHECK COLLATE COLUMN CONDITION CONSTRAINT
    CONTINUE CONVERT CREATE CROSS CUBE CUME_DIST CURRENT_DATE CURRENT_TIME CURRENT_TIMESTAMP
    CURRENT_USER CURSOR DATABASE DATABASES DAY_HOUR DAY_MICROSECOND DAY_MINUTE DAY_SECOND DEC
    DECIMAL DECLARE DEFAULT DELAYED DELETE DENSE_RANK DESC DESCRIBE DETERMINISTIC DISTINCT
    DISTINCTROW DIV DOUBLE DROP DUAL EACH ELSE ELSEIF EMPTY ENCLOSED ESCAPED EXCEPT EXISTS EXIT
    EXPLAIN FALSE FETCH FIRST_VALUE FLOAT FLOAT4 FLOAT8 FOR FORCE FOREIGN FROM FULLTEXT
    FUNCTION GENERATED GET GRANT GROUP GROUPING GROUPS HAVING HIGH_PRIORITY HOUR_MICROSECOND
    HOUR_MINUTE HOUR_SECOND IF IGNORE IN INDEX INFILE INNER INOUT INSENSITIVE INSERT INT INT1
    INT2 INT3 INT4 INT8 INTEGER INTERSECT INTERVAL INTO IO_AFTER_GTIDS IO_BEFORE_GTIDS IS
    ITERATE JOIN JSON_TABLE KEY KEYS KILL LAG LAST_VALUE LATERAL LEAD LEADING LEAVE LEFT LIKE
    LIMIT LINEAR LINES LOAD LOCALTIME LOCALTIMESTAMP LOCK LONG LONGBLOB LONGTEXT LOOP
    LOW_PRIORITY MASTER_BIND MASTER_SSL_VERIFY_SERVER_CERT MATCH MAXVALUE MEDIUMBLOB MEDIUMINT
    MEDIUMTEXT MIDDLEINT MINUTE_MICROSECOND MINUTE_SECOND MOD MODIFIES NATURAL NOT
    NO_WRITE_TO_BINLOG NTH_VALUE NTILE NULL NUMERIC OF ON OPTIMIZE OPTIMIZER_COSTS OPTION
    OPTIONALLY OR ORDER OUT OUTER OUTFILE OVER PARTITION PERCENT_RANK PRECISION PRIMARY
    PROCEDURE PURGE RANGE RANK READ READS READ_WRITE REAL RECURSIVE REFERENCES REGEXP RELEASE
    RENAME REPEAT REPLACE REQUIRE RESIGNAL RESTRICT RETURN REVOKE RIGHT RLIKE ROW ROWS
    ROW_NUMBER SCHEMA SCHEMAS SECOND_MICROSECOND SELECT SENSITIVE SEPARATOR SET SHOW SIGNAL
    SMALLINT SPATIAL SPECIFIC SQL SQLEXCEPTION SQLSTATE SQLWARNING SQL_BIG_RESULT
    SQL_CALC_FOUND_ROWS SQL_SMALL_RESULT SSL STARTING STORED STRAIGHT_JOIN SYSTEM TABLE
    TERMINATED THEN TINYBLOB TINYINT TINYTEXT TO TRAILING TRIGGER TRUE UNDO UNION UNIQUE UNLOCK
    UNSIGNED UPDATE USAGE USE USING UTC_DATE UTC_TIME UTC_TIMESTAMP VALUES VARBINARY VARCHAR
    VARCHARACTER VARYING VIRTUAL WHEN WHERE WHILE WINDOW WITH WRITE XOR YEAR_MONTH ZEROFILL
  `),
  // SQLite keywords that cannot be used as a bare identifier in every position.
  sqlite: words(`
    ADD ALL ALTER AND AS AUTOINCREMENT BETWEEN CASE CHECK COLLATE COMMIT CONSTRAINT CREATE
    CROSS CURRENT_DATE CURRENT_TIME CURRENT_TIMESTAMP DEFAULT DEFERRABLE DELETE DISTINCT DROP
    ELSE ESCAPE EXCEPT EXISTS FOREIGN FROM FULL GLOB GROUP HAVING IN INDEX INNER INSERT
    INTERSECT INTO IS ISNULL JOIN LEFT LIKE LIMIT NATURAL NOT NOTNULL NULL ON OR ORDER OUTER
    PRIMARY REFERENCES RETURNING RIGHT SELECT SET TABLE THEN TO TRANSACTION UNION UNIQUE
    UPDATE USING VALUES WHEN WHERE WINDOW WITH
  `),
  // T-SQL "Reserved Keywords" (SQL Server list of the Microsoft documentation; WITHIN is
  // listed there as WITHIN GROUP).
  sqlServer: words(`
    ADD ALL ALTER AND ANY AS ASC AUTHORIZATION BACKUP BEGIN BETWEEN BREAK BROWSE BULK BY
    CASCADE CASE CHECK CHECKPOINT CLOSE CLUSTERED COALESCE COLLATE COLUMN COMMIT COMPUTE
    CONSTRAINT CONTAINS CONTAINSTABLE CONTINUE CONVERT CREATE CROSS CURRENT CURRENT_DATE
    CURRENT_TIME CURRENT_TIMESTAMP CURRENT_USER CURSOR DATABASE DBCC DEALLOCATE DECLARE
    DEFAULT DELETE DENY DESC DISK DISTINCT DISTRIBUTED DOUBLE DROP DUMP ELSE END ERRLVL ESCAPE
    EXCEPT EXEC EXECUTE EXISTS EXIT EXTERNAL FETCH FILE FILLFACTOR FOR FOREIGN FREETEXT
    FREETEXTTABLE FROM FULL FUNCTION GOTO GRANT GROUP HAVING HOLDLOCK IDENTITY IDENTITY_INSERT
    IDENTITYCOL IF IN INDEX INNER INSERT INTERSECT INTO IS JOIN KEY KILL LEFT LIKE LINENO LOAD
    MERGE NATIONAL NOCHECK NONCLUSTERED NOT NULL NULLIF OF OFF OFFSETS ON OPEN OPENDATASOURCE
    OPENQUERY OPENROWSET OPENXML OPTION OR ORDER OUTER OVER PERCENT PIVOT PLAN PRECISION
    PRIMARY PRINT PROC PROCEDURE PUBLIC RAISERROR READ READTEXT RECONFIGURE REFERENCES
    REPLICATION RESTORE RESTRICT RETURN REVERT REVOKE RIGHT ROLLBACK ROWCOUNT ROWGUIDCOL RULE
    SAVE SCHEMA SECURITYAUDIT SELECT SEMANTICKEYPHRASETABLE SEMANTICSIMILARITYDETAILSTABLE
    SEMANTICSIMILARITYTABLE SESSION_USER SET SETUSER SHUTDOWN SOME STATISTICS SYSTEM_USER
    TABLE TABLESAMPLE TEXTSIZE THEN TO TOP TRAN TRANSACTION TRIGGER TRUNCATE TRY_CONVERT
    TSEQUAL UNION UNIQUE UNPIVOT UPDATE UPDATETEXT USE USER VALUES VARYING VIEW WAITFOR WHEN
    WHERE WHILE WITH WITHIN WRITETEXT
  `),
  clickHouse: CLICKHOUSE_RESERVED,
};

export const isReservedWord = (dialect: Dialect, word: string): boolean =>
  RESERVED[dialect].has(word.toUpperCase());

/**
 * The identifier as it must be typed: bare when it can be (a plain name that is not a
 * reserved word, all lower case in PostgreSQL, which folds unquoted names), else quoted
 * with `quoteIdent`. The other dialects, SQL Server included, keep a bare name's case.
 */
export function quoteIdentIfNeeded(dialect: Dialect, name: string): string {
  const plain = dialect === "postgres" ? /^[a-z_][a-z0-9_]*$/ : /^[A-Za-z_][A-Za-z0-9_]*$/;
  return plain.test(name) && !isReservedWord(dialect, name) ? name : quoteIdent(dialect, name);
}
