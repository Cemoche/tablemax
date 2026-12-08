//! Reader and rewriter of a SQLite `CREATE TABLE` statement (the text of
//! `sqlite_schema.sql`), so that a table rebuild (`ddl::sqlite`) rewrites only the columns
//! it changes and copies everything else byte for byte. Arrives with Task 5 of the plan.
