//! Running SQL: the SQL tab's batches (`execute`) and the grid's parameterized statements
//! (`query`), values through `value.rs`, every call cancellable by attention (`conn.rs`).
//!
//! - A batch that is one DML statement (`safety::sql_server_single_dml`: `INSERT`,
//!   `UPDATE`, `DELETE`, `MERGE`, without `OUTPUT`) goes through `Client::execute`, whose
//!   last count is the statement's own (a trigger's counts come before it): spec decision
//!   10. Every other batch goes as a SQL batch (`simple_query`, its `SET`s, `USE`s and
//!   `#temp` tables stay in the session) and has no count.
//! - Its result sets: the first in `result`, the next ones in `more`, at most
//!   `MAX_RESULT_SETS` of them (the others read to the end and counted in `sets_dropped`);
//!   one budget of `MAX_RESULT_ROWS` rows for the whole batch, shared by its sets in order:
//!   the set that reaches it is `truncated`, the next ones keep their columns (`truncated`
//!   when they had rows). `more` is never filled when `result` is `None`.
//! - An error after result sets (`SELECT 1; SELECT 1/0;`) keeps the sets the server sent
//!   before it (`ExecFailure::received`), as SSMS shows them; never after a cancel or a
//!   lost connection.
//! - A grid statement (`query`) runs through `sp_executesql` with its parameters; the
//!   first one of a session is preceded by `SET DATEFORMAT ymd` as a batch of its own, so
//!   `2024-01-02` reads as January 2 whatever the login's language (spec "Dates"). The SQL
//!   tab (`execute`) never sends it: a script keeps the login's settings.
//!
//! None of these calls is bounded in time (the SQL editor's statements run until they end
//! or are cancelled); the browse reads are (`browse.rs`).

use std::sync::atomic::Ordering;
use std::time::Instant;

use futures_util::TryStreamExt;
use tiberius::{QueryItem, QueryStream};

use super::SqlServerSession;
use super::conn::{CallCancel, bind};
use super::value;
use crate::driver::cancel::{self, StatementCancel};
use crate::driver::query::Statement;
use crate::driver::{ExecFailure, ResultSet, StatementOutcome};
use crate::error::AppResult;
use crate::safety;
use crate::value::{MAX_RESULT_ROWS, MAX_RESULT_SETS};

/// What a grid connection sends once, before its first grid statement.
pub(crate) const DATEFORMAT_YMD: &str = "SET DATEFORMAT ymd";

/// The result sets of a response, kept within the caps.
#[derive(Debug, Default)]
struct Sets {
    sets: Vec<ResultSet>,
    dropped: u64,
}

impl Sets {
    fn into_outcome(self, rows_affected: Option<u64>, started: Instant) -> StatementOutcome {
        let mut sets = self.sets.into_iter();
        StatementOutcome {
            result: sets.next(),
            more: sets.collect(),
            sets_dropped: self.dropped,
            rows_affected,
            elapsed_ms: started.elapsed().as_millis() as u64,
        }
    }
}

/// Reads a whole response: at most `max_sets` result sets kept and `max_rows` rows for
/// them all (module docs). Stops between two items once `this` is cancelled. A server
/// error is returned with the sets read before it.
async fn read_sets(
    stream: &mut QueryStream<'_>,
    this: &CallCancel,
    full: bool,
    max_sets: usize,
    max_rows: usize,
) -> (Sets, Option<tiberius::error::Error>) {
    let mut out = Sets::default();
    let mut columns: Vec<tiberius::Column> = Vec::new();
    let mut keep = false;
    let mut kept = 0usize;
    loop {
        let item = match stream.try_next().await {
            Ok(Some(item)) => item,
            Ok(None) => return (out, None),
            Err(e) => return (out, Some(e)),
        };
        if this.is_requested() {
            this.stop();
            return (out, None);
        }
        match item {
            QueryItem::Metadata(meta) => {
                keep = out.sets.len() < max_sets;
                if keep {
                    columns = meta.columns().to_vec();
                    out.sets.push(ResultSet {
                        columns: columns.iter().map(value::column_meta).collect(),
                        rows: Vec::new(),
                        truncated: false,
                    });
                } else {
                    out.dropped += 1;
                }
            }
            QueryItem::Row(row) => {
                let Some(set) = out.sets.last_mut().filter(|_| keep) else {
                    continue;
                };
                if kept >= max_rows {
                    set.truncated = true;
                    continue;
                }
                set.rows.push(
                    columns
                        .iter()
                        .zip(row)
                        .map(|(column, data)| value::cell(column, data, full))
                        .collect(),
                );
                kept += 1;
            }
        }
    }
}

/// Runs a batch of the SQL tab.
pub(crate) async fn execute(s: &SqlServerSession, sql: &str) -> AppResult<StatementOutcome> {
    execute_with_received(s, sql).await.map_err(|f| f.error)
}

/// [`execute`] with the result sets sent before an error.
pub(crate) async fn execute_with_received(
    s: &SqlServerSession,
    sql: &str,
) -> Result<StatementOutcome, ExecFailure> {
    execute_capped(s, sql, MAX_RESULT_SETS, MAX_RESULT_ROWS).await
}

/// [`execute_with_received`] with its caps as parameters (tests).
async fn execute_capped(
    s: &SqlServerSession,
    sql: &str,
    max_sets: usize,
    max_rows: usize,
) -> Result<StatementOutcome, ExecFailure> {
    let started = Instant::now();
    let text = sql.to_owned();
    if safety::sql_server_single_dml(sql) {
        let counts = s
            .call(None, move |client, _| {
                Box::pin(async move {
                    let done = client.execute(text.as_str(), &[]).await?;
                    Ok(done.rows_affected().to_vec())
                })
            })
            .await?;
        return Ok(Sets::default().into_outcome(counts.last().copied(), started));
    }
    let (sets, error) = s
        .call(None, move |client, this| {
            Box::pin(async move {
                let mut stream = client.simple_query(text.as_str()).await?;
                let (sets, error) = read_sets(&mut stream, this, false, max_sets, max_rows).await;
                match error {
                    // Nothing came first, or the link broke: the error alone.
                    Some(e) if sets.sets.is_empty() || super::errors::is_connection_error(&e) => {
                        Err(e)
                    }
                    error => Ok((sets, error)),
                }
            })
        })
        .await?;
    match error {
        None => Ok(sets.into_outcome(None, started)),
        Some(e) => Err(ExecFailure {
            error: super::errors::map_error(e),
            received: Some(sets.into_outcome(None, started)),
        }),
    }
}

/// Runs a grid statement; `full`: text values whole.
pub(crate) async fn query(
    s: &SqlServerSession,
    stmt: &Statement,
    full: bool,
) -> AppResult<ResultSet> {
    run_query(s, stmt, full, None).await
}

/// [`query`] that `cancel` stops: armed once the statement holds the connection.
pub(crate) async fn query_cancellable(
    s: &SqlServerSession,
    stmt: &Statement,
    cancel: &StatementCancel,
) -> AppResult<ResultSet> {
    if cancel.is_requested() {
        return Err(cancel::cancelled());
    }
    run_query(s, stmt, false, Some(cancel)).await
}

async fn run_query(
    s: &SqlServerSession,
    stmt: &Statement,
    full: bool,
    cancel: Option<&StatementCancel>,
) -> AppResult<ResultSet> {
    let set_dates = !s.dates_ymd.load(Ordering::SeqCst);
    let sql = stmt.sql.clone();
    let params = stmt.params.clone();
    let set = s
        .call(cancel, move |client, this| {
            Box::pin(async move {
                if set_dates {
                    client.simple_query(DATEFORMAT_YMD).await?.into_results().await?;
                }
                let bound = bind(&params);
                let mut stream = client.query(sql.as_str(), &bound).await?;
                let (sets, error) = read_sets(&mut stream, this, full, 1, MAX_RESULT_ROWS).await;
                match error {
                    Some(e) => Err(e),
                    None => Ok(sets.sets.into_iter().next()),
                }
            })
        })
        .await?;
    if set_dates {
        s.dates_ymd.store(true, Ordering::SeqCst);
    }
    Ok(set.unwrap_or(ResultSet {
        columns: Vec::new(),
        rows: Vec::new(),
        truncated: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::sqlserver::fake::{self, Script};
    use crate::driver::{Session, SessionBase};
    use crate::driver::query::SqlParam;
    use crate::error::ErrorKind;
    use crate::value::CellValue;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    fn ints(set: &ResultSet) -> Vec<i64> {
        set.rows
            .iter()
            .map(|r| match r[0] {
                CellValue::Int(n) => n,
                ref other => panic!("{other:?}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn batch_returns_every_result_set() {
        let (session, server) = fake::session().await;
        let script = Script::run(server, vec![fake::int_sets_answer(&[&[1, 2], &[3]])]);
        let out = session.execute("SELECT 1 AS a; SELECT 2 AS b;").await.unwrap();
        let first = out.result.as_ref().unwrap();
        assert_eq!(first.columns[0].name, "n");
        assert_eq!(first.columns[0].type_name, "int");
        assert_eq!(ints(first), [1, 2]);
        assert_eq!(out.more.len(), 1);
        assert_eq!(ints(&out.more[0]), [3]);
        assert_eq!(out.rows_affected, None);
        assert_eq!(out.sets_dropped, 0);
        let received = script.finish().await;
        assert_eq!(received[0].0, 0x01, "a SQL batch, not sp_executesql");
    }

    #[tokio::test]
    async fn no_result_set_is_no_result() {
        let (session, server) = fake::session().await;
        let script = Script::run(server, vec![fake::done_answer()]);
        let out = session.execute("CREATE TABLE #t (a int)").await.unwrap();
        assert!(out.result.is_none() && out.more.is_empty());
        assert_eq!(out.rows_affected, None);
        script.finish().await;
    }

    #[tokio::test]
    async fn rows_and_sets_share_the_caps() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::int_sets_answer(&[&[1, 2], &[3, 4], &[], &[5]]),
                fake::int_sets_answer(&[&[1], &[2], &[3], &[4]]),
            ],
        );
        // Three rows for the batch: the second set reaches it, the fourth keeps its columns.
        let out = execute_capped(&session, "SELECT 1", 100, 3).await.unwrap();
        let sets: Vec<&ResultSet> = out.result.iter().chain(out.more.iter()).collect();
        assert_eq!(sets.len(), 4);
        assert_eq!(ints(sets[0]), [1, 2]);
        assert!(!sets[0].truncated);
        assert_eq!(ints(sets[1]), [3]);
        assert!(sets[1].truncated);
        assert!(sets[2].rows.is_empty() && !sets[2].truncated);
        assert!(sets[3].rows.is_empty() && sets[3].truncated);
        assert_eq!(sets[3].columns.len(), 1);
        // Two sets kept: the other two read and counted.
        let out = execute_capped(&session, "SELECT 1", 2, 100).await.unwrap();
        assert_eq!(out.more.len(), 1);
        assert_eq!(out.sets_dropped, 2);
        assert!(!session.is_lost(), "the whole response was read");
        script.finish().await;
    }

    #[tokio::test]
    async fn error_after_sets_keeps_them() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::sets_then_error_answer(&[&[1]], 8134, 2, "Divide by zero error encountered."),
                fake::error_answer(208, 1, "Invalid object name 'x'."),
            ],
        );
        let failed = session
            .execute_with_received("SELECT 1;\nSELECT 1/0;")
            .await
            .unwrap_err();
        assert_eq!(failed.error.kind, ErrorKind::Query);
        assert!(failed.error.message.contains("line 2"), "{}", failed.error.message);
        let received = failed.received.unwrap();
        assert_eq!(ints(received.result.as_ref().unwrap()), [1]);
        // An error with nothing before it: the error alone.
        let failed = session.execute_with_received("SELECT * FROM x").await.unwrap_err();
        assert!(failed.received.is_none());
        assert_eq!(failed.error.code, Some(208));
        assert!(!session.is_lost());
        script.finish().await;
    }

    #[tokio::test]
    async fn single_dml_reports_its_own_count() {
        let (session, server) = fake::session().await;
        // A trigger's count (DONEINPROC 2) then the statement's (DONE 1).
        let script = Script::run(server, vec![fake::counts_answer(&[2, 1])]);
        let out = session.execute("UPDATE t SET a = 1 WHERE id = 1").await.unwrap();
        assert_eq!(out.rows_affected, Some(1));
        assert!(out.result.is_none());
        let received = script.finish().await;
        assert_eq!(received[0].0, 0x03, "Client::execute (sp_executesql)");
    }

    #[tokio::test]
    async fn grid_statements_set_the_date_format_once() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::done_answer(),
                fake::int_sets_answer(&[&[7], &[8]]),
                fake::int_sets_answer(&[&[9]]),
            ],
        );
        let stmt = Statement {
            sql: "SELECT n FROM t WHERE d = @P1".into(),
            params: vec![SqlParam::Text("2024-01-02 10:00:00".into())],
        };
        let set = session.query(&stmt).await.unwrap();
        assert_eq!(ints(&set), [7], "the first set only");
        assert_eq!(ints(&session.query_full(&stmt).await.unwrap()), [9]);
        let received = script.finish().await;
        let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        assert_eq!(received[0].0, 0x01);
        assert!(received[0].1.ends_with(&utf16(DATEFORMAT_YMD)));
        assert_eq!(received[1].0, 0x03);
        assert_eq!(received[2].0, 0x03, "sent once per session");
    }

    #[tokio::test]
    async fn execute_never_sets_the_date_format() {
        let (session, server) = fake::session().await;
        let script = Script::run(server, vec![fake::done_answer(), fake::done_answer()]);
        session.execute("SELECT 1").await.unwrap();
        session.execute("SELECT 2").await.unwrap();
        assert_eq!(script.finish().await.len(), 2);
    }

    /// The server reads the request, sends `before`, then waits; once it gets an attention
    /// it sends the acknowledgement (`ack`) or nothing.
    async fn attention_server(
        far: tokio::io::DuplexStream,
        before: Vec<u8>,
        ack: bool,
    ) -> tokio::task::JoinHandle<(tokio::io::DuplexStream, Vec<u8>)> {
        let after = if ack { fake::attention_ack() } else { Vec::new() };
        answering_attention(far, before, after).await
    }

    /// [`attention_server`] that answers the attention with `after`.
    async fn answering_attention(
        mut far: tokio::io::DuplexStream,
        before: Vec<u8>,
        after: Vec<u8>,
    ) -> tokio::task::JoinHandle<(tokio::io::DuplexStream, Vec<u8>)> {
        tokio::spawn(async move {
            let mut kinds = Vec::new();
            let (kind, _) = fake::read_message(&mut far).await.unwrap();
            kinds.push(kind);
            far.write_all(&before).await.unwrap();
            let (kind, _) = fake::read_message(&mut far).await.unwrap();
            kinds.push(kind);
            far.write_all(&after).await.unwrap();
            (far, kinds)
        })
    }

    #[tokio::test]
    async fn cancel_sends_an_attention_and_keeps_the_session() {
        let (session, far) = fake::session().await;
        let session = Arc::new(session);
        let server = attention_server(far, Vec::new(), true).await;
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.execute("WAITFOR DELAY '00:01:00'").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = Instant::now();
        session.canceller().cancel().await.unwrap();
        // A second cancel during the attention does nothing more.
        session.canceller().cancel().await.unwrap();
        let e = running.await.unwrap().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(1));
        let (far, kinds) = server.await.unwrap();
        assert_eq!(kinds, [0x01, 0x06], "the batch, then one attention");
        assert!(!session.is_lost());
        let script = Script::run(far, vec![fake::int_sets_answer(&[&[1]])]);
        assert_eq!(ints(session.execute("SELECT 1").await.unwrap().result.as_ref().unwrap()), [1]);
        script.finish().await;
    }

    /// SQL Server ends an interrupted `WAITFOR` with a DONE of its own (ERROR bit), then
    /// sends the acknowledgement as the next message (captured on SQL Server 2022, #330).
    #[tokio::test]
    async fn ack_in_a_message_of_its_own_keeps_the_session() {
        let (session, far) = fake::session().await;
        let session = Arc::new(session);
        let mut after = fake::interrupted_answer();
        after.extend(fake::attention_ack());
        let server = answering_attention(far, Vec::new(), after).await;
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.execute("WAITFOR DELAY '00:01:00'").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        session.canceller().cancel().await.unwrap();
        assert_eq!(running.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
        let (far, _) = server.await.unwrap();
        assert!(!session.is_lost());
        // The acknowledgement was read: the next answer is the next statement's own.
        let script = Script::run(far, vec![fake::int_sets_answer(&[&[5]])]);
        assert_eq!(ints(session.execute("SELECT 5").await.unwrap().result.as_ref().unwrap()), [5]);
        script.finish().await;
    }

    /// The transaction descriptor a SQL batch carries (ALL_HEADERS: total length, header
    /// length, type 2, descriptor).
    fn descriptor(payload: &[u8]) -> [u8; 8] {
        assert_eq!(&payload[8..10], &2u16.to_le_bytes(), "a transaction descriptor header");
        payload[10..18].try_into().unwrap()
    }

    /// `XACT_ABORT` rolls the transaction back when the attention stops the batch: the
    /// ENVCHANGE that says so comes in the interrupted response, before the
    /// acknowledgement's own message, and must still reset the descriptor (#330 review).
    #[tokio::test]
    async fn rollback_before_the_ack_resets_the_transaction() {
        let (session, mut far) = fake::session().await;
        let session = Arc::new(session);
        let desc = [1, 2, 3, 4, 5, 6, 7, 8];
        let serve = tokio::spawn(async move {
            let mut got = Vec::new();
            got.push(fake::read_message(&mut far).await.unwrap());
            far.write_all(&fake::tokens_answer(fake::transaction_change(8, &desc, &[]), 0))
                .await
                .unwrap();
            got.push(fake::read_message(&mut far).await.unwrap());
            got.push(fake::read_message(&mut far).await.unwrap());
            let mut after =
                fake::tokens_answer(fake::transaction_change(10, &[], &desc), 0x02);
            after.extend(fake::attention_ack());
            far.write_all(&after).await.unwrap();
            got.push(fake::read_message(&mut far).await.unwrap());
            far.write_all(&fake::int_sets_answer(&[&[0]])).await.unwrap();
            got
        });
        session.execute("BEGIN TRAN").await.unwrap();
        let running = {
            let session = session.clone();
            tokio::spawn(async move {
                session.execute("SET XACT_ABORT ON; UPDATE t SET a = 1; WAITFOR DELAY '00:01:00'").await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        session.canceller().cancel().await.unwrap();
        assert_eq!(running.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
        assert!(!session.is_lost());
        session.execute("SELECT @@TRANCOUNT").await.unwrap();
        let got = serve.await.unwrap();
        assert_eq!(got[1].0, 0x01);
        assert_eq!(descriptor(&got[1].1), desc, "the batch ran in the transaction");
        assert_eq!(got[2].0, 0x06);
        assert_eq!(descriptor(&got[3].1), [0; 8], "the rolled back transaction is gone");
    }

    /// A reader dropped in the middle of a row (its value split over two packets, the second
    /// late): no attention is sent and the session is lost, rather than looking for the
    /// acknowledgement from inside the value, where `FD 20 00…` reads as a false one.
    #[tokio::test]
    async fn no_attention_from_the_middle_of_a_token() {
        let (session, mut far) = fake::session().await;
        let session = Arc::new(session);
        let serve = tokio::spawn(async move {
            fake::read_message(&mut far).await.unwrap();
            far.write_all(&fake::open_int_set_cut(&[1, 2])).await.unwrap();
            // An attention, if one comes, gets the rest of the row: a false acknowledgement.
            let attention =
                tokio::time::timeout(Duration::from_secs(1), fake::read_message(&mut far)).await;
            let attention = matches!(attention, Ok(Ok((0x06, _))));
            if attention {
                far.write_all(&fake::false_ack_rest()).await.unwrap();
            }
            attention
        });
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.execute("SELECT big FROM t").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        session.canceller().cancel().await.unwrap();
        assert_eq!(running.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
        assert!(session.is_lost(), "no acknowledgement can be trusted from there");
        assert!(!serve.await.unwrap(), "no attention was sent");
    }

    /// A request still being written when the send bound ends is dropped mid-write: no
    /// attention goes into the half-sent message, the session is lost.
    #[tokio::test]
    async fn no_attention_into_a_request_still_being_sent() {
        let (session, far) = fake::session().await;
        let session = Arc::new(session);
        let sql = format!("SELECT 1 --{}", "x".repeat(1_200_000));
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.execute(&sql).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        tokio::time::pause();
        session.canceller().cancel().await.unwrap();
        let e = running.await.unwrap().unwrap_err();
        tokio::time::resume();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(session.is_lost());
        // The server never read the request: nothing but its start was written.
        drop(far);
        assert_eq!(session.execute("SELECT 1").await.unwrap_err().kind, ErrorKind::ConnectionLost);
    }

    /// Rows still on their way when the attention leaves come before its acknowledgement, in
    /// the same message: they are read and dropped.
    #[tokio::test]
    async fn rows_in_flight_before_the_ack_are_skipped() {
        let (session, far) = fake::session().await;
        let session = Arc::new(session);
        let mut after = Vec::new();
        for _ in 0..200 {
            after.extend(fake::more_rows(&[7; 300]));
        }
        after.extend(fake::attention_ack());
        let server = answering_attention(far, fake::open_int_set(&[1, 2, 3]), after).await;
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.execute("SELECT n FROM big").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        session.canceller().cancel().await.unwrap();
        assert_eq!(running.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
        let (far, _) = server.await.unwrap();
        assert!(!session.is_lost());
        let script = Script::run(far, vec![fake::int_sets_answer(&[&[6]])]);
        assert_eq!(ints(session.execute("SELECT 6").await.unwrap().result.as_ref().unwrap()), [6]);
        script.finish().await;
    }

    #[tokio::test]
    async fn cancel_waits_for_the_request_to_be_sent() {
        let (session, mut far) = fake::session().await;
        let session = Arc::new(session);
        // Larger than the stream's buffer: the request is still being written when the
        // cancel comes, and the server reads it only later.
        let sql = format!("SELECT 1 --{}", "x".repeat(1_200_000));
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.execute(&sql).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        session.canceller().cancel().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (kind, payload) = fake::read_message(&mut far).await.unwrap();
        assert_eq!(kind, 0x01);
        assert!(payload.len() > 2_400_000, "the whole batch, never cut");
        let (kind, _) = fake::read_message(&mut far).await.unwrap();
        assert_eq!(kind, 0x06);
        far.write_all(&fake::attention_ack()).await.unwrap();
        assert_eq!(running.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
        assert!(!session.is_lost());
    }

    #[tokio::test]
    async fn cancel_while_rows_stream_stops_between_rows() {
        let (session, far) = fake::session().await;
        let session = Arc::new(session);
        // Rows arrive, then the server waits for the rest of its response.
        let partial = fake::open_int_set(&[1, 2, 3]);
        let server = attention_server(far, partial, true).await;
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.execute("SELECT n FROM big").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        session.canceller().cancel().await.unwrap();
        assert_eq!(running.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
        let (far, _) = server.await.unwrap();
        assert!(!session.is_lost());
        let script = Script::run(far, vec![fake::done_answer()]);
        session.execute("SELECT 1").await.unwrap();
        script.finish().await;
    }

    #[tokio::test]
    async fn unacknowledged_attention_loses_the_session() {
        let (session, far) = fake::session().await;
        let session = Arc::new(session);
        let server = attention_server(far, Vec::new(), false).await;
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.execute("WAITFOR DELAY '00:01:00'").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        tokio::time::pause();
        session.canceller().cancel().await.unwrap();
        let e = running.await.unwrap().unwrap_err();
        tokio::time::resume();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(session.is_lost());
        server.await.unwrap();
        assert_eq!(session.execute("SELECT 1").await.unwrap_err().kind, ErrorKind::ConnectionLost);
    }

    #[tokio::test]
    async fn stale_cancel_is_ignored() {
        let (session, server) = fake::session().await;
        let script = Script::run(server, vec![fake::int_sets_answer(&[&[1]]), fake::int_sets_answer(&[&[2]])]);
        let canceller = session.canceller();
        canceller.cancel().await.unwrap();
        assert_eq!(ints(session.execute("SELECT 1").await.unwrap().result.as_ref().unwrap()), [1]);
        canceller.cancel().await.unwrap();
        assert_eq!(ints(session.execute("SELECT 2").await.unwrap().result.as_ref().unwrap()), [2]);
        let received = script.finish().await;
        assert!(received.iter().all(|(kind, _)| *kind != 0x06), "no attention sent");
    }

    #[tokio::test]
    async fn statement_cancel_stops_its_own_query_only() {
        let (session, far) = fake::session().await;
        let session = Arc::new(session);
        session.dates_ymd.store(true, Ordering::SeqCst);
        let server = attention_server(far, Vec::new(), true).await;
        let cancel = StatementCancel::default();
        let stmt = Statement { sql: "SELECT 1".into(), params: vec![] };
        let running = {
            let (session, cancel, stmt) = (session.clone(), cancel.clone(), stmt.clone());
            tokio::spawn(async move { session.query_cancellable(&stmt, &cancel).await.map(drop) })
        };
        while !cancel.is_armed() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel.request();
        cancel.send().await.unwrap();
        assert_eq!(running.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
        assert!(!cancel.is_armed(), "disarmed before the connection was released");
        let (far, kinds) = server.await.unwrap();
        assert_eq!(kinds, [0x03, 0x06]);
        // Its canceller does not reach a later call.
        let script = Script::run(far, vec![fake::int_sets_answer(&[&[4]])]);
        cancel.send().await.unwrap();
        assert_eq!(ints(&session.query(&stmt).await.unwrap()), [4]);
        script.finish().await;
        // Requested before: nothing is sent.
        assert_eq!(
            session.query_cancellable(&stmt, &cancel).await.unwrap_err().kind,
            ErrorKind::Cancelled
        );
    }
}
