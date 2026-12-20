//! The grid's row changes in one transaction (plan Global Constraints, "Écriture"; Task 13).
//!
//! The whole commit is ONE call on the session's connection (`conn.rs`): nothing else runs
//! on it meanwhile (a grid page waits), and the session's canceller reaches it. In that call:
//!
//! 1. `SET NOCOUNT OFF; SET XACT_ABORT ON; SET TRANSACTION ISOLATION LEVEL READ COMMITTED;
//!    SET LOCK_TIMEOUT <ms>; BEGIN TRANSACTION` as a SQL batch (its `SET`s stay on the
//!    connection), after `SET DATEFORMAT ymd` when no grid statement sent it yet. The
//!    isolation level is pinned: a session left in `SNAPSHOT` or `SERIALIZABLE` by an earlier
//!    statement would change what the guard and the changes lock. `NOCOUNT OFF`: every change reports its own count even when the
//!    login, the server's `user options` or an earlier SQL statement on the session turned
//!    it on. `XACT_ABORT ON`: a run-time error, and an attention (cancel), roll the
//!    transaction back on the server itself. `LOCK_TIMEOUT`: a change waits at most
//!    `dml::apply_lock_timeout_secs()` for a row another session holds (error 1222, then
//!    everything is rolled back).
//! 2. With a guard (`Session::apply_guarded`, #791): [`guard_sql`], see "Table guard".
//! 3. Each change through `sp_executesql` with its bound parameters (`Client::execute`).
//!    Its count is the LAST count of its response: an AFTER trigger's statements report
//!    theirs first (DONEINPROC), the statement's own count ends the response (spec decision
//!    10, as the SQL tab's single DML statement). `@@ROWCOUNT` is not used: what it reads
//!    after a statement that fired a trigger is not documented. A trigger running
//!    `SET NOCOUNT ON` sends no count of its own. An UPDATE / DELETE that touched no row is
//!    probed in the same transaction (`dml::build_probe`): a row still there was skipped,
//!    else it is stale. An INSTEAD OF trigger is not seen: SQL Server counts the rows the
//!    statement handed to it, whatever the trigger did with them.
//! 4. `COMMIT TRANSACTION`; on any failure `IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION` (the
//!    transaction may already be gone: `XACT_ABORT`). Both end with `SET LOCK_TIMEOUT -1`,
//!    so later grid pages wait for locks as before (cancellable).
//!
//! A cancel stops the call (`conn.rs`): between two steps (also after the last change,
//! before `COMMIT`) the call rolls back itself; inside
//! a step the attention interrupts it, and with `XACT_ABORT ON` the server rolls the
//! transaction back; once the call is over, the rollback is sent again on the (still usable)
//! connection. A rollback the server refused, or that could not be sent, closes the
//! session: an open transaction never outlives the commit (the server rolls back a closed
//! connection's transaction). A cancel during `COMMIT` is an unknown outcome
//! (`dml::commit_failed`).
//!
//! # Table guard (#791)
//!
//! First thing in the transaction, before any change, the table is locked against `DROP` and
//! `ALTER` (both need a schema modification lock, `Sch-M`, which waits for every other lock
//! on the table, intent locks included) until the transaction ends, then its identity
//! (`meta.rs`: `object_id` plus `create_date`) is read again:
//!
//! `SELECT TOP (1) … WITH (REPEATABLEREAD) WHERE 1 = 0` reads no row and takes the table's
//! intent-shared (`IS`) lock, which `REPEATABLEREAD` keeps until the transaction ends (the
//! table lock of a locking read is taken even when no row can qualify: Microsoft's locking
//! guide holds a table that way with `WHERE 1 = 0`). `IS` is compatible with every lock but
//! `X` on the table: other sessions read and write every row meanwhile, a row another
//! transaction holds does not make the guard wait, and only `DROP` / `ALTER` (`Sch-M`) and
//! a whole-table `X` wait for the commit.
//!
//! The guard holds no row (#951): an earlier version read the first row that no other
//! transaction held (`TOP (1) … WITH (REPEATABLEREAD, READPAST)`) and kept its shared lock.
//! Two commits that both passed the guard then both held `S` on that row, and when both
//! updated it each waited for the other's `S`: a conversion deadlock (error 1205). An
//! update lock instead (`UPDLOCK`) would make the second guard skip that row and hold the
//! next one, which only moves the deadlock to two commits updating each other's guard rows.
//! A commit now holds no lock on a row it does not change, so two commits on the same rows
//! wait for each other as any two writers do.
//!
//! Nothing stronger is taken either (#949): an earlier version added
//! `WITH (TABLOCK, UPDLOCK, HOLDLOCK)` on an empty table, an `X` table lock on top of the
//! `IS`; two commits that both passed the first read each asked to convert their `IS` to
//! `X`, incompatible with the other's `IS`: a conversion deadlock too.
//!
//! What it misses: a change the identity does not cover (`meta.rs`, "Table identity": a
//! constraint, a default, a trigger, an index) passes, and the statements then run against
//! the table as it is now (a new constraint refuses them on the server). A table name that
//! no longer resolves (error 208) is a table gone: `dml::TABLE_REPLACED`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use super::SqlServerSession;
use super::conn::{TdsClient, bind};
use super::errors;
use super::meta::{self, Resolved};
use crate::driver::cancel;
use crate::driver::dml::{self, ApplyOutcome, TableGuard};
use crate::driver::query::Statement;
use crate::driver::sql::qualified;
use crate::driver::{Dialect, Session};
use crate::error::AppResult;

/// The SQL Server error of a name that does not resolve ("Invalid object name").
const INVALID_OBJECT_NAME: u16 = 208;

/// What ends the transaction when it is not committed.
pub(crate) const ROLLBACK_SQL: &str = "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION; SET LOCK_TIMEOUT -1";

/// What commits it.
pub(crate) const COMMIT_SQL: &str = "COMMIT TRANSACTION; SET LOCK_TIMEOUT -1";

/// The batch that opens the transaction (module docs, step 1); `dates`: `SET DATEFORMAT ymd`
/// first.
pub(crate) fn begin_sql(dates: bool, lock_timeout_secs: u64) -> String {
    let dates = if dates {
        format!("{}; ", super::exec::DATEFORMAT_YMD)
    } else {
        String::new()
    };
    format!(
        "{dates}SET NOCOUNT OFF; SET XACT_ABORT ON; SET TRANSACTION ISOLATION LEVEL READ COMMITTED; \
         SET LOCK_TIMEOUT {}; BEGIN TRANSACTION",
        lock_timeout_secs.saturating_mul(1000)
    )
}

/// The guard's statement (module docs, "Table guard"): the locks on `guard.object`, then its
/// row in `sys.objects` (`meta::OBJECT_SQL`'s columns and parameters).
pub fn guard_sql(guard: &TableGuard) -> (String, Vec<crate::driver::query::SqlParam>) {
    let table = qualified(Dialect::SqlServer, &guard.object);
    let (object_sql, params) = meta::object_statement(&guard.object);
    let sql = format!(
        "DECLARE @tablemax_guard int; \
         SELECT TOP (1) @tablemax_guard = 1 FROM {table} WITH (REPEATABLEREAD) WHERE 1 = 0; \
         {object_sql}"
    );
    (sql, params)
}

/// How far the call went, for what follows a call that did not end on its own.
const SETUP: u8 = 0;
const CHANGES: u8 = 1;
const COMMIT: u8 = 2;

/// A server error as the session's error; a connection error stays a tiberius error (the
/// call then loses the session).
fn split<T>(r: Result<T, tiberius::error::Error>) -> Result<AppResult<T>, tiberius::error::Error> {
    match r {
        Ok(v) => Ok(Ok(v)),
        Err(e) if errors::is_connection_error(&e) => Err(e),
        Err(e) => Ok(Err(errors::map_error(e))),
    }
}

/// Runs a SQL batch to its end.
async fn batch(client: &mut TdsClient, sql: &str) -> Result<(), tiberius::error::Error> {
    client.simple_query(sql).await?.into_results().await?;
    Ok(())
}

/// The rows of a statement's first result set.
async fn rows(
    client: &mut TdsClient,
    stmt: &Statement,
) -> Result<Vec<tiberius::Row>, tiberius::error::Error> {
    let bound = bind(&stmt.params);
    client.query(stmt.sql.as_str(), &bound).await?.into_first_result().await
}

/// What the guard found: the table's own identity, `None` when it is gone.
fn found_identity(rows: &[tiberius::Row]) -> AppResult<Option<String>> {
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(Resolved::from_row(row)?.identity()))
}

/// What the call shares with its caller.
struct Progress {
    stage: AtomicU8,
    /// The transaction may still be open on a connection that works: close the session.
    must_close: AtomicBool,
}

/// `Session::apply`: no probes, no guard.
pub(crate) async fn apply(
    s: &SqlServerSession,
    stmts: &[Statement],
    expect_one: &[bool],
) -> AppResult<ApplyOutcome> {
    apply_checked(s, stmts, expect_one, &[], None).await
}

/// `Session::apply_probed` and, with a `guard`, `Session::apply_guarded` (module docs).
pub(crate) async fn apply_checked(
    s: &SqlServerSession,
    stmts: &[Statement],
    expect_one: &[bool],
    probes: &[Option<Statement>],
    guard: Option<&TableGuard>,
) -> AppResult<ApplyOutcome> {
    dml::check_apply_args(stmts, expect_one)?;
    let dates = !s.dates_ymd.load(Ordering::SeqCst);
    let begin = begin_sql(dates, dml::apply_lock_timeout_secs());
    let guard = guard.map(|g| (g.clone(), guard_sql(g)));
    let server = s.server_identity().map(str::to_owned);
    let stmts = stmts.to_vec();
    let expect_one = expect_one.to_vec();
    let probes = probes.to_vec();
    let progress = Arc::new(Progress {
        stage: AtomicU8::new(SETUP),
        must_close: AtomicBool::new(false),
    });
    let shared = progress.clone();
    let result = s
        .call(None, move |client, this| {
            Box::pin(async move {
                let p = &shared;
                // Ends the transaction; a refused rollback closes the session afterwards.
                macro_rules! rollback {
                    () => {
                        if split(batch(client, ROLLBACK_SQL).await)?.is_err() {
                            p.must_close.store(true, Ordering::SeqCst);
                        }
                    };
                }
                if this.is_requested() {
                    return Ok(Err(cancel::cancelled()));
                }
                if let Err(e) = split(batch(client, &begin).await)? {
                    rollback!();
                    // No change was sent.
                    return Ok(dml::lost_before_sending(e));
                }
                if let Some((guard, (sql, params))) = &guard {
                    let stmt = Statement {
                        sql: sql.clone(),
                        params: params.clone(),
                    };
                    let checked = match split(rows(client, &stmt).await)? {
                        Ok(found) => found_identity(&found).and_then(|found| {
                            dml::check_identity(
                                Dialect::SqlServer,
                                guard,
                                server.as_deref(),
                                found.as_deref(),
                            )
                        }),
                        Err(e) if e.code == Some(INVALID_OBJECT_NAME) => dml::check_identity(
                            Dialect::SqlServer,
                            guard,
                            server.as_deref(),
                            None,
                        ),
                        Err(e) => Err(e),
                    };
                    if let Err(e) = checked {
                        rollback!();
                        return Ok(dml::lost_before_sending(e));
                    }
                }
                p.stage.store(CHANGES, Ordering::SeqCst);
                let mut affected = Vec::with_capacity(stmts.len());
                for (i, stmt) in stmts.iter().enumerate() {
                    if this.is_requested() {
                        rollback!();
                        return Ok(Err(cancel::cancelled()));
                    }
                    let bound = bind(&stmt.params);
                    let result = split(
                        client
                            .execute(stmt.sql.as_str(), &bound)
                            .await
                            .map(|done| done.rows_affected().last().copied().unwrap_or(0)),
                    )?;
                    let probe = probes.get(i).and_then(Option::as_ref);
                    let recorded = match probe.filter(|_| dml::untouched(expect_one[i], &result)) {
                        Some(probe) => {
                            let found = split(rows(client, probe).await)?.map(|r| !r.is_empty());
                            dml::record_probed(i, expect_one[i], result, found, &mut affected)
                        }
                        None => dml::record(i, expect_one[i], result, &mut affected),
                    };
                    if let Err(halt) = recorded {
                        rollback!();
                        return Ok(halt.into_result());
                    }
                }
                // A cancel during the last change: nothing is committed yet.
                if this.is_requested() {
                    rollback!();
                    return Ok(Err(cancel::cancelled()));
                }
                p.stage.store(COMMIT, Ordering::SeqCst);
                match split(batch(client, COMMIT_SQL).await)? {
                    Ok(()) => Ok(Ok(dml::applied(affected))),
                    Err(e) => {
                        rollback!();
                        Ok(dml::commit_failed(affected, e))
                    }
                }
            })
        })
        .await;
    let stage = progress.stage.load(Ordering::SeqCst);
    if stage > SETUP || result.as_ref().is_ok_and(|r| r.is_ok()) {
        s.dates_ymd.store(true, Ordering::SeqCst);
    }
    let outcome = match result {
        Ok(outcome) => outcome,
        // The call did not end on its own: cancelled (the attention was answered, the
        // session is usable) or lost.
        Err(e) => {
            if !s.conn_is_lost() && !rolled_back(s).await {
                progress.must_close.store(true, Ordering::SeqCst);
            }
            match stage {
                SETUP => dml::lost_before_sending(e),
                COMMIT => dml::commit_failed(Vec::new(), e),
                _ => Err(e),
            }
        }
    };
    if progress.must_close.load(Ordering::SeqCst) {
        let _ = s.close_conn().await;
    }
    outcome
}

/// Sends the rollback on its own call, after a call that was cancelled.
async fn rolled_back(s: &SqlServerSession) -> bool {
    s.call(None, |client, _| Box::pin(batch(client, ROLLBACK_SQL)))
        .await
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ObjectRef;
    use crate::driver::query::SqlParam;
    use crate::driver::sqlserver::fake::{self, Script};
    use crate::error::ErrorKind;

    /// The text of a request as the client sent it (UTF-16, either alignment).
    fn sent(payload: &[u8]) -> String {
        let decode = |bytes: &[u8]| {
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        };
        format!("{}\n{}", decode(payload), decode(payload.get(1..).unwrap_or_default()))
    }

    fn change(sql: &str) -> Statement {
        Statement {
            sql: sql.into(),
            params: vec![SqlParam::Text("x".into())],
        }
    }

    #[test]
    fn begin_sets_counts_abort_and_lock_bound() {
        assert_eq!(
            begin_sql(false, 30),
            "SET NOCOUNT OFF; SET XACT_ABORT ON; SET TRANSACTION ISOLATION LEVEL READ COMMITTED; \
             SET LOCK_TIMEOUT 30000; BEGIN TRANSACTION"
        );
        assert!(begin_sql(true, 1).starts_with("SET DATEFORMAT ymd; SET NOCOUNT OFF;"));
        assert!(begin_sql(true, 1).contains("SET LOCK_TIMEOUT 1000;"));
        assert!(ROLLBACK_SQL.starts_with("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION"));
        assert!(COMMIT_SQL.starts_with("COMMIT TRANSACTION"));
    }

    #[test]
    fn guard_locks_the_quoted_table_then_reads_its_identity() {
        let guard = TableGuard {
            object: ObjectRef {
                schema: Some("s]x".into()),
                name: "t".into(),
            },
            identity: "a/1:2".into(),
        };
        let (sql, params) = guard_sql(&guard);
        assert!(sql.contains("FROM [s]]x].[t] WITH (REPEATABLEREAD) WHERE 1 = 0;"), "{sql}");
        // #949: no second, stronger table lock (its conversion from the read's IS deadlocked);
        // #951: no row held (two commits updating it deadlocked).
        assert_eq!(sql.matches("FROM [s]]x].[t]").count(), 1, "{sql}");
        assert!(!sql.contains("TABLOCK") && !sql.contains("UPDLOCK"), "{sql}");
        assert!(!sql.contains("READPAST"), "{sql}");
        assert!(sql.ends_with(meta::OBJECT_SQL), "{sql}");
        assert_eq!(
            params,
            [SqlParam::Text("t".into()), SqlParam::Text("s]x".into())]
        );
    }

    #[tokio::test]
    async fn changes_run_in_one_transaction_with_their_own_counts() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::done_answer(),
                // A trigger reports 3 rows first; the statement's own count is the last.
                fake::counts_answer(&[3, 1]),
                fake::counts_answer(&[1]),
                fake::done_answer(),
            ],
        );
        let out = session
            .apply(&[change("UPDATE a"), change("DELETE b")], &[true, true])
            .await
            .unwrap();
        assert!(out.applied, "{out:?}");
        assert_eq!(out.affected, [1, 1]);
        let got = script.finish().await;
        assert_eq!(got[0].0, 0x01, "the opening batch is a SQL batch");
        assert!(sent(&got[0].1).contains(&begin_sql(true, dml::apply_lock_timeout_secs())));
        assert_eq!(got[1].0, 0x03, "a change is an RPC (sp_executesql)");
        assert!(sent(&got[1].1).contains("UPDATE a"));
        assert!(sent(&got[3].1).contains(COMMIT_SQL));
        assert!(session.dates_ymd.load(Ordering::SeqCst));
        assert!(!session.conn_is_lost());
    }

    #[tokio::test]
    async fn a_stale_row_rolls_back() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::done_answer(),
                fake::counts_answer(&[1]),
                fake::counts_answer(&[0]),
                fake::done_answer(),
            ],
        );
        let out = session
            .apply(&[change("UPDATE a"), change("UPDATE b")], &[true, true])
            .await
            .unwrap();
        assert!(!out.applied);
        assert_eq!(out.failed_index, Some(1));
        assert_eq!(out.error.unwrap().message, dml::STALE_ROW);
        let got = script.finish().await;
        assert!(sent(&got[3].1).contains(ROLLBACK_SQL));
        assert!(!session.conn_is_lost());
    }

    #[tokio::test]
    async fn an_untouched_row_still_there_was_skipped() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::done_answer(),
                fake::counts_answer(&[0]),
                fake::int_sets_answer(&[&[1]]),
                fake::done_answer(),
            ],
        );
        let s: &dyn Session = &session;
        let out = s
            .apply_probed(&[change("UPDATE a")], &[true], &[Some(change("SELECT 1"))])
            .await
            .unwrap();
        assert_eq!(out.error.unwrap().message, dml::SKIPPED_ROW);
        let got = script.finish().await;
        assert!(sent(&got[3].1).contains(ROLLBACK_SQL));
    }

    #[tokio::test]
    async fn a_server_error_names_the_change() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::done_answer(),
                fake::error_answer(2628, 1, "String or binary data would be truncated"),
                fake::done_answer(),
            ],
        );
        let out = session.apply(&[change("INSERT a")], &[false]).await.unwrap();
        assert!(!out.applied);
        assert_eq!(out.failed_index, Some(0));
        let e = out.error.unwrap();
        assert_eq!((e.kind, e.code), (ErrorKind::Query, Some(2628)));
        let got = script.finish().await;
        assert!(sent(&got[2].1).contains(ROLLBACK_SQL));
    }

    #[tokio::test]
    async fn a_table_gone_is_refused_before_any_change() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::done_answer(),
                fake::error_answer(208, 1, "Invalid object name 's.t'."),
                fake::done_answer(),
            ],
        );
        let guard = TableGuard {
            object: ObjectRef {
                schema: Some("s".into()),
                name: "t".into(),
            },
            identity: dml::bind_server(None, "1:2"),
        };
        let s: &dyn Session = &session;
        let e = s
            .apply_guarded(&[change("UPDATE a")], &[true], &[], &guard)
            .await
            .unwrap_err();
        assert!(dml::is_not_the_table_read(&e), "{e:?}");
        assert_eq!(e.message, dml::TABLE_REPLACED);
        let got = script.finish().await;
        assert_eq!(got.len(), 3, "no change was sent");
        assert!(sent(&got[1].1).contains("WITH (REPEATABLEREAD) WHERE 1 = 0"));
        assert!(sent(&got[2].1).contains(ROLLBACK_SQL));
    }

    /// Review of #944: a cancel that arrives while the last change runs ends before
    /// `COMMIT`: rolled back, "cancelled", never an unknown outcome.
    #[tokio::test]
    async fn a_cancel_during_the_last_change_is_cancelled_not_unknown() {
        use crate::driver::SessionBase;
        use tokio::io::AsyncWriteExt;
        let (session, mut server) = fake::session().await;
        let canceller = session.canceller();
        let serve = tokio::spawn(async move {
            let mut got = Vec::new();
            got.push(fake::read_message(&mut server).await.unwrap());
            server.write_all(&fake::done_answer()).await.unwrap();
            got.push(fake::read_message(&mut server).await.unwrap());
            // The change answers after the cancel, within the call's grace.
            tokio::time::sleep(std::time::Duration::from_millis(70)).await;
            server.write_all(&fake::counts_answer(&[1])).await.unwrap();
            got.push(fake::read_message(&mut server).await.unwrap());
            server.write_all(&fake::done_answer()).await.unwrap();
            got
        });
        let changes = [change("UPDATE a")];
        let apply = session.apply(&changes, &[true]);
        tokio::pin!(apply);
        let cancel = async {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            canceller.cancel().await.unwrap();
        };
        let (out, ()) = tokio::join!(&mut apply, cancel);
        assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
        let got = serve.await.unwrap();
        assert!(sent(&got[2].1).contains(ROLLBACK_SQL), "rolled back, no COMMIT");
        assert!(!session.conn_is_lost());
    }

    #[tokio::test]
    async fn a_lost_session_sent_nothing() {
        let (session, _server) = fake::session().await;
        session.close_conn().await.unwrap();
        let out = session.apply(&[change("UPDATE a")], &[true]).await.unwrap();
        assert!(dml::nothing_sent(&out), "{out:?}");
    }

    #[tokio::test]
    async fn one_flag_per_change() {
        let (session, _server) = fake::session().await;
        let e = session.apply(&[change("x")], &[]).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }
}
