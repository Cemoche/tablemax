//! The on-demand SQL Server test stack: how its tests find the server and what they do when
//! it was not started (no database needed), then, when it was started, what the seed
//! promises about the `reader` login.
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

#[test]
fn only_one_asks_for_sql_server() {
    assert!(common::sqlserver_asked(Some("1")));
    assert!(!common::sqlserver_asked(None));
    assert!(!common::sqlserver_asked(Some("")));
}

/// `true`, `0` or a typo must not end in tests that skip without a word.
#[test]
#[should_panic(expected = "set it to 1")]
fn another_value_of_the_switch_is_refused() {
    common::sqlserver_asked(Some("true"));
}

/// Runs `query` with `sqlcmd` inside the test server's container (TableMax has no SQL Server
/// driver yet), as the login and in the database of `url`. Returns whether it succeeded and
/// what it printed.
fn sqlcmd(url: &str, query: &str) -> (bool, String) {
    let u = url::Url::parse(url).unwrap_or_else(|e| panic!("bad test url {url}: {e}"));
    let project =
        std::env::var("TABLEMAX_TEST_PROJECT").unwrap_or_else(|_| "tablemax-test".to_string());
    let compose = concat!(env!("CARGO_MANIFEST_DIR"), "/../docker-compose.test.yml");
    let out = std::process::Command::new("docker")
        .args([
            "compose", "-p", &project, "-f", compose, "exec", "-T", "mssql",
        ])
        .args(["/opt/mssql-tools18/bin/sqlcmd", "-C", "-S", "localhost"])
        .args([
            "-U",
            u.username(),
            "-P",
            u.password().expect("url password"),
        ])
        .args(["-d", u.path().trim_start_matches('/')])
        .args(["-b", "-h", "-1", "-W", "-Q", query])
        .output()
        .expect("docker compose exec in the SQL Server test container");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

#[test]
fn reader_reads_but_cannot_write() {
    let Some(url) = common::mssql_reader_url() else {
        return;
    };
    // It logs in and reads: the refusals below are about rights, not about the login.
    let (ok, out) = sqlcmd(&url, "SET NOCOUNT ON; SELECT COUNT(*) FROM fixture.orders");
    assert!(ok, "reader reads fixture.orders: {out}");
    assert_eq!(out.trim(), "4");

    // Each write sits in a transaction that is rolled back: a server that let one through
    // would still keep the fixture as seeded.
    for (verb, statement) in [
        (
            "INSERT",
            "INSERT INTO fixture.customers (id, name) VALUES (99, N'intruder')",
        ),
        (
            "UPDATE",
            "UPDATE fixture.orders SET status = N'paid' WHERE id = 2",
        ),
        ("DELETE", "DELETE FROM fixture.orders WHERE id = 4"),
    ] {
        let batch = format!("BEGIN TRANSACTION; {statement}; ROLLBACK TRANSACTION");
        let (ok, out) = sqlcmd(&url, &batch);
        assert!(!ok, "{verb} as reader must fail, it printed: {out}");
        assert!(
            out.contains(&format!("The {verb} permission was denied")),
            "{verb} as reader must fail on a permission error, it printed: {out}"
        );
    }
}

#[test]
fn reader_cannot_open_the_other_database() {
    let Some(url) = common::mssql_reader_url() else {
        return;
    };
    let other = url.replace("/tablemax_test", "/tablemax_other");
    let (ok, out) = sqlcmd(&other, "SELECT 1");
    assert!(
        !ok,
        "reader must not open tablemax_other, it printed: {out}"
    );
    assert!(
        out.contains("Cannot open database \"tablemax_other\""),
        "{out}"
    );
}
