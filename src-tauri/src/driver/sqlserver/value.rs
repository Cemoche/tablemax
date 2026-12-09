//! SQL Server values as cells (spec decision 14). Not built yet: plan Task 10 writes
//! `value::cell` here. Nothing reads a value before then: every statement that would
//! return rows answers `Invalid` (`exec.rs`).
