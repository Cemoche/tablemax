//! The on-demand SQL Server test stack: how its tests find the server, and what they do
//! when it was not started. No database is needed here.
mod common;

const VAR: &str = "TABLEMAX_TEST_MSSQL_URLS";

#[test]
fn skips_locally_without_the_variable() {
    assert_eq!(common::urls_or_skip(VAR, None, false), None);
    // Set but empty is the same as absent.
    assert_eq!(common::urls_or_skip(VAR, Some(" , "), false), None);
}

/// The SQL Server workflow of the CI asks for the server (`TABLEMAX_TEST_SQLSERVER=1`): there
/// a missing URL is a failure, never a silent skip.
#[test]
#[should_panic(expected = "TABLEMAX_TEST_SQLSERVER=1")]
fn fails_in_ci_without_the_variable() {
    common::urls_or_skip(VAR, None, true);
}

#[test]
fn splits_and_trims_urls() {
    let raw = " sqlserver://sa:x@127.0.0.1:14331/tablemax_test , sqlserver://sa:x@127.0.0.1:14332/tablemax_test ,";
    let expected = vec![
        "sqlserver://sa:x@127.0.0.1:14331/tablemax_test".to_string(),
        "sqlserver://sa:x@127.0.0.1:14332/tablemax_test".to_string(),
    ];
    // The same list whether or not the server is required.
    assert_eq!(
        common::urls_or_skip(VAR, Some(raw), false),
        Some(expected.clone())
    );
    assert_eq!(common::urls_or_skip(VAR, Some(raw), true), Some(expected));
}
