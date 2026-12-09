-- How a real SQL Server reads the texts that safe mode has to classify
-- (src-tauri/src/safety/tsql.rs). Run as sa by .github/workflows/sqlserver.yml, once with
-- QUOTED_IDENTIFIER OFF (sqlcmd's default: "..." is a string) and once with it ON
-- (sqlcmd -I: "..." is a name); every expected outcome holds under both (sqlcmd -b;
-- by hand: the command of that step, once `TABLEMAX_TEST_SQLSERVER=1 scripts/test-dbs.sh up`
-- has started the server). It changes nothing on the server: it only writes to its own
-- temporary tables.
--
-- Each probe is a text built here (this file is pure ASCII: other characters are written
-- NCHAR(code)) and run with EXEC. It holds `insert #marks values (1)` at the place where a
-- reader that disagrees with the server would not see a statement. The outcome is
--   ran      the INSERT ran;
--   error    nothing ran and the server refused the text (the whole batch: a text that does
--            not compile runs nothing);
--   nothing  nothing ran and there was no error: the INSERT was inside a string, a name or
--            a comment.
-- A probe with an expected outcome is a fact the classifier relies on to call a text a read:
-- another outcome fails the job. A probe without one (`?`) is a question the classifier
-- does not depend on (it calls all of these texts writes): the answer is printed for the
-- next tasks of the SQL Server plan.
SET NOCOUNT ON;
CREATE TABLE #marks (id int NOT NULL);
CREATE TABLE #results (
  n int IDENTITY(1, 1) NOT NULL PRIMARY KEY,
  name varchar(60) NOT NULL,
  expected varchar(8) NULL,
  outcome varchar(8) NOT NULL,
  error varchar(120) NOT NULL
);
GO
CREATE PROCEDURE #probe @name varchar(60), @expected varchar(8), @sql nvarchar(max) AS
BEGIN
  SET NOCOUNT ON;
  DECLARE @error varchar(120) = '';
  DELETE FROM #marks;
  BEGIN TRY
    EXEC (@sql);
  END TRY
  BEGIN CATCH
    SET @error = CONCAT(ERROR_NUMBER(), ': ', LEFT(ERROR_MESSAGE(), 100));
  END CATCH;
  INSERT INTO #results (name, expected, outcome, error)
  VALUES (
    @name,
    @expected,
    CASE WHEN EXISTS (SELECT 1 FROM #marks) THEN 'ran' WHEN @error <> '' THEN 'error' ELSE 'nothing' END,
    @error
  );
END;
GO
DECLARE @m nvarchar(40) = N'insert #marks values (1)';
DECLARE @s nvarchar(max);

-- Facts the classifier relies on.
SET @s = N'declare @v int -- x' + NCHAR(10) + @m;
EXEC #probe 'LF ends a -- comment', 'ran', @s;
SET @s = N'declare @v int -- x' + NCHAR(13) + NCHAR(10) + @m;
EXEC #probe 'CR LF ends a -- comment', 'ran', @s;
SET @s = N'/* /* */ ' + @m + N' */ declare @v int';
EXEC #probe 'a nested comment hides what follows its end', 'nothing', @s;
SET @s = N'declare @v int /* /* */ select @v = len('' */ ' + @m + N' --'')';
EXEC #probe 'a comment ends at the */ of its depth', 'ran', @s;
SET @s = N'/* /* */ ' + @m;
EXEC #probe 'a nested comment left open is an error', 'error', @s;
SET @s = N'declare @v int /* '' */ ' + @m + N' --''';
EXEC #probe 'a quote in a comment opens no string', 'ran', @s;
SET @s = N'declare @v varchar(60) = ''a\'' ' + @m + N' --''';
EXEC #probe 'a backslash escapes no quote', 'ran', @s;
SET @s = N'declare @v varchar(60) = ''a'''' ' + @m + N' --''';
EXEC #probe 'a doubled quote stays in the string', 'nothing', @s;
SET @s = N'declare @v int select @v = 1 from (select 1 as x) as [t]] ' + @m + N' --]';
EXEC #probe 'a doubled ] stays in the name', 'nothing', @s;
SET @s = N'declare @v int select @v = 1 from (select 1 as x) as [t[u] ' + @m;
EXEC #probe 'brackets do not nest', 'ran', @s;
SET @s = N'declare @v int select @v = d.x from (select 1 as x, 2 as "t"" ' + @m + N' --") as d';
EXEC #probe 'a doubled " stays in the name or string', 'nothing', @s;
SET @s = N'declare @v nvarchar(60) = N''a' + NCHAR(8217) + N' ' + @m + N' --''';
EXEC #probe 'U+2019 ends no string', 'nothing', @s;
SET @s = N'declare @v nvarchar(60) = N''a' + NCHAR(700) + N' ' + @m + N' --''';
EXEC #probe 'U+02BC ends no string', 'nothing', @s;
SET @s = N'declare @v nvarchar(60) = N''a' + NCHAR(65287) + N' ' + @m + N' --''';
EXEC #probe 'U+FF07 ends no string', 'nothing', @s;
SET @s = N'declare @v int select @v = 1 from (select 1 as x) as [t' + NCHAR(65341) + N' ' + @m + N' --]';
EXEC #probe 'U+FF3D ends no bracketed name', 'nothing', @s;
SET @s = N'/* ' + NCHAR(65290) + NCHAR(65295) + N' ' + @m + N' */ declare @v int';
EXEC #probe 'U+FF0A U+FF0F ends no comment', 'nothing', @s;
SET @s = N'declare @v int /* --*/ ' + @m;
EXEC #probe 'a -- in a block comment hides no */', 'ran', @s;
SET @s = N'declare @v int /* -- /*' + NCHAR(10) + N' */ ' + @m + N' --*/';
EXEC #probe 'a -- in a block comment hides no /*', 'nothing', @s;
SET @s = N'declare @v$insert int select @v$insert = 1 ' + @m;
EXEC #probe '$ continues a variable name', 'ran', @s;
SET @s = N'declare @v int select @v = @@spidinsert #marks values (1)';
EXEC #probe 'letters continue a @@ name', 'error', @s;
SET @s = @m + N' select 1 from';
EXEC #probe 'a syntax error anywhere runs nothing', 'error', @s;
SET @s = @m + NCHAR(10) + N'sp_who';
EXEC #probe 'no procedure call without EXEC after the first statement', 'error', @s;
SET @s = N'declare @v int select @v = 1 ' + @m;
EXEC #probe 'a statement follows a SELECT without ;', 'ran', @s;

-- Questions (the classifier calls every one of these texts a write).
SET @s = N'declare @v int -- x' + NCHAR(13) + @m;
EXEC #probe 'CR alone ends a -- comment', NULL, @s;
SET @s = N'declare @v int -- x' + NCHAR(11) + @m;
EXEC #probe 'VT ends a -- comment', NULL, @s;
SET @s = N'declare @v int -- x' + NCHAR(12) + @m;
EXEC #probe 'FF ends a -- comment', NULL, @s;
SET @s = N'declare @v int -- x' + NCHAR(30) + @m;
EXEC #probe 'U+001E ends a -- comment', NULL, @s;
SET @s = N'declare @v int -- x' + NCHAR(133) + @m;
EXEC #probe 'U+0085 ends a -- comment', NULL, @s;
SET @s = N'declare @v int -- x' + NCHAR(8232) + @m;
EXEC #probe 'U+2028 ends a -- comment', NULL, @s;
SET @s = N'declare @v int -- x' + NCHAR(8233) + @m;
EXEC #probe 'U+2029 ends a -- comment', NULL, @s;
SET @s = N'declare @v int /*/ ' + @m + N' /*/ select @v = 1';
EXEC #probe '/*/ is a whole comment', NULL, @s;
SET @s = N'declare @v int /* /* */*/ ' + @m;
EXEC #probe '*/*/ closes two comments', NULL, @s;
SET @s = N'declare @v float select @v = 1' + @m;
EXEC #probe 'a keyword glued to 1 is a keyword', NULL, @s;
SET @s = N'declare @v float select @v = 1e' + @m;
EXEC #probe 'a keyword glued to 1e is a keyword', NULL, @s;
SET @s = N'declare @v float select @v = 1e1' + @m;
EXEC #probe 'a keyword glued to 1e1 is a keyword', NULL, @s;
SET @s = N'declare @v float select @v = 1.' + @m;
EXEC #probe 'a keyword glued to 1. is a keyword', NULL, @s;
SET @s = N'declare @v varbinary(8) select @v = 0x1' + @m;
EXEC #probe 'a keyword glued to 0x1 is a keyword', NULL, @s;
SET @s = N'declare @v int select @v = 1 insert#marks values (1)';
EXEC #probe 'a keyword before # is a keyword', NULL, @s;
SET @s = N'declare @v int, @q nvarchar(60) = N''' + @m + N''' select @v = 1 exec@q';
EXEC #probe 'a keyword before @ is a keyword (error 2812 if so)', NULL, @s;
SET @s = N'declare @v money select @v = ' + NCHAR(8364) + N'5' + @m;
EXEC #probe 'a keyword glued to a money constant is a keyword', NULL, @s;
SET @s = N'declare @v money select @v = ' + NCHAR(165) + @m;
EXEC #probe 'a currency sign alone is a constant', NULL, @s;
SET @s = N'declare @v money select @v = \ ' + @m;
EXEC #probe 'a backslash alone is a constant', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(160) + @m;
EXEC #probe 'U+00A0 separates words', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(8203) + @m;
EXEC #probe 'U+200B separates words', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(12288) + @m;
EXEC #probe 'U+3000 separates words', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(8232) + @m;
EXEC #probe 'U+2028 separates words', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(133) + @m;
EXEC #probe 'U+0085 separates words', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(65279) + @m;
EXEC #probe 'U+FEFF separates words', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(11) + @m;
EXEC #probe 'VT separates words', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(12) + @m;
EXEC #probe 'FF separates words', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(1) + @m;
EXEC #probe 'U+0001 separates words', NULL, @s;
SET @s = N'declare @v int select @v = 1' + NCHAR(31) + @m;
EXEC #probe 'U+001F separates words', NULL, @s;
SET @s = N'declare @v int ' + NCHAR(305) + N'nsert #marks values (1)';
EXEC #probe 'U+0131 (dotless i) is the I of a keyword', NULL, @s;
SET @s = N'declare @v int in' + NCHAR(383) + N'ert #marks values (1)';
EXEC #probe 'U+017F (long s) is the S of a keyword', NULL, @s;
SET @s = N'declare @v int ' + NCHAR(65321) + NCHAR(65326) + NCHAR(65331) + NCHAR(65317)
  + NCHAR(65330) + NCHAR(65332) + N' #marks values (1)';
EXEC #probe 'full-width letters spell a keyword', NULL, @s;
SET @s = N'declare @pr' + NCHAR(233) + N'nom int select @pr' + NCHAR(233) + N'nom = 1 ' + @m;
EXEC #probe 'a letter that is not ASCII is part of a name', NULL, @s;

-- Words that are not reserved, written as delimited names: `ran` means the server took
-- the name for the hint. The classifier calls a delimited name that is a lock hint a
-- write (compared in ASCII without case, spaces around it dropped), so the expected
-- outcomes below are the names it does NOT take for a hint, and `[throw]`, which it
-- takes for a name.
SET @s = N'declare @v int select @v = count(*) from #marks with ([xlock]) ' + @m;
EXEC #probe 'a bracketed table hint is a hint', NULL, @s;
SET @s = N'declare @v int select @v = count(*) from #marks ([tablockx]) ' + @m;
EXEC #probe 'a bracketed hint without WITH is a hint', NULL, @s;
SET @s = N'declare @v int select @v = count(*) from #marks ([no_such_hint]) ' + @m;
EXEC #probe 'any bracketed name without WITH is accepted', NULL, @s;
SET @s = N'declare @v int select @v = count(*) from #marks ([tablockx ]) ' + @m;
EXEC #probe 'a bracketed hint with a space after it is a hint', NULL, @s;
SET @s = N'declare @v int select @v = count(*) from #marks ([ tablockx]) ' + @m;
EXEC #probe 'a bracketed hint with a space before it is a hint', NULL, @s;
SET @s = N'declare @v int select @v = count(*) from #marks ([' + NCHAR(65332) + NCHAR(65313)
  + NCHAR(65314) + NCHAR(65324) + NCHAR(65327) + NCHAR(65315) + NCHAR(65323) + NCHAR(65336) + N']) ' + @m;
EXEC #probe 'a bracketed full-width hint is a hint', 'error', @s;
SET @s = N'declare @v int select @v = count(*) from #marks ([tabloc' + NCHAR(8490) + N'x]) ' + @m;
EXEC #probe 'a bracketed hint with U+212A for k is a hint', 'error', @s;
SET @s = N'declare @v int select @v = count(*) from #marks ([t' + NCHAR(224) + N'blockx]) ' + @m;
EXEC #probe 'a bracketed hint with an accent is a hint', 'error', @s;
SET @s = N'declare @v int select @v = count(*) from #marks ("tablockx") ' + @m;
EXEC #probe 'a double-quoted hint without WITH is a hint', NULL, @s;
SET @s = N'declare @v int select @v = count(*) from #marks with ("xlock") ' + @m;
EXEC #probe 'a double-quoted table hint is a hint', NULL, @s;
SET @s = N'declare @v int select @v = count(*) from #marks with (xlock) ' + @m;
EXEC #probe 'a bare table hint is a hint (compare the three above)', 'ran', @s;
SET @s = N'declare @v int; ' + @m + N'; [throw] 50000, ''probe'', 1';
EXEC #probe 'a bracketed THROW is THROW (ran, error 50000, if so)', 'error', @s;
SET @s = N'declare @v int; ' + @m + N'; throw 50000, ''probe'', 1';
EXEC #probe 'a bare THROW is THROW (the one above compares to this)', 'ran', @s;

SELECT @@OPTIONS & 256 AS quoted_identifier_on;
SELECT n, name, ISNULL(expected, '?') AS expected, outcome, error FROM #results ORDER BY n;

IF EXISTS (SELECT 1 FROM #results WHERE expected IS NOT NULL AND expected <> outcome)
  RAISERROR('SQL Server reads a text another way than src-tauri/src/safety/tsql.rs relies on: see the rows whose outcome is not the expected one.', 16, 1);
GO
