//! The session's one TDS connection, and every call made on it.
//!
//! A tiberius `Client` runs one request at a time and needs `&mut`: it lives in a tokio
//! mutex ([`Conn`]) that a call holds for its whole request and response
//! ([`SqlServerSession::call`]); no `std::sync::Mutex` guard is ever held across an
//! `.await`. The session is lost ([`SqlServerSession::is_lost`], every later call is
//! `ConnectionLost` at once) and its client dropped, which closes the stream:
//!
//! - when a call fails with an I/O, protocol or TLS error (`errors::is_connection_error`);
//! - when a call's future is dropped before it finished (a caller that gave up): the
//!   request may be half sent or its response half read, and the next call would read the
//!   rest as its own answer;
//! - when a cancel's attention is not acknowledged (below).
//!
//! A server error (`Error::Server`) leaves the session usable: tiberius reports it once
//! the response was read to its end.
//!
//! # Cancel by attention (spec decision 11)
//!
//! Every call gets an id and a [`CallCancel`]; the session's canceller ([`canceller`])
//! cancels the call in flight when it is asked, and nothing when no call runs (a cancel
//! never reaches the next call). A [`StatementCancel`] is armed with a canceller of its own
//! call only. Once cancelled, a call:
//!
//! 1. finishes sending its request: the request is never cut (a half-sent message would
//!    poison the connection); the stream says when nothing is left unflushed
//!    (`guard::Watch::sending`), bounded by [`ATTENTION_BOUND`]. Still sending past it, the
//!    call is dropped mid-write: no attention is sent (it would land inside the half-sent
//!    message), the call is `Cancelled` and the session lost;
//! 2. may still end on its own within [`STOP_GRACE`]: a reader checks its cancel between
//!    two items and stops there ([`CallCancel::stop`]), so the response is left at a token
//!    boundary; a call that completed meanwhile returns its result (the cancel came too
//!    late);
//! 3. otherwise its future is dropped, usually while it waits for the server between two
//!    tokens. Dropped in the middle of a token (a large value spanning packets on a slow
//!    link), the connection cannot find the acknowledgement: the vendored tiberius-ng
//!    refuses the attention, and the call is `Cancelled` and the session lost (nothing read
//!    from the middle of a value). Otherwise `Client::cancel_query` sends the attention on the same connection and reads up to
//!    the server's acknowledgement, at most [`ATTENTION_BOUND`], decoding what comes before
//!    it (the vendored tiberius-ng reads past the end of the interrupted response, #330).
//!    Acknowledged: the call is `Cancelled` and the session usable; not acknowledged,
//!    failed or poisoned: the call is `Cancelled` and the session lost.
//!
//! A cancel therefore returns within about 10.1 s at worst: [`ATTENTION_BOUND`] for the
//! request to be sent, [`STOP_GRACE`], then [`ATTENTION_BOUND`] for the acknowledgement.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard as StdGuard};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::TryStreamExt;
use tiberius::{QueryItem, QueryStream, ToSql};
use tokio::sync::{Mutex, MutexGuard, Notify};
use tokio_util::compat::Compat;

use super::SqlServerSession;
use super::errors;
use super::guard::{Guarded, Watch};
use crate::driver::Canceller;
use crate::driver::cancel::{self, StatementCancel};
use crate::driver::query::SqlParam;
use crate::error::AppResult;
use crate::value::MAX_RESULT_ROWS;

/// The client of a session.
pub(crate) type TdsClient = tiberius::Client<Compat<Guarded>>;

/// What a [`SqlServerSession::call`] runs on the client.
pub(crate) type ClientFuture<'c, T> =
    Pin<Box<dyn Future<Output = Result<T, tiberius::error::Error>> + Send + 'c>>;

/// How long `close` waits for a call in flight, then for the stream to close.
pub(crate) const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// How long a cancel waits for the request to be sent, then for the server to
/// acknowledge its attention; past it the session is lost.
pub const ATTENTION_BOUND: Duration = Duration::from_secs(5);

/// How long a cancelled call may still run to stop between two items of its response.
pub(crate) const STOP_GRACE: Duration = Duration::from_millis(100);

/// How often a cancel looks whether the request is sent.
const SEND_POLL: Duration = Duration::from_millis(5);

/// The connection of a session: its client while it is usable, whether it is lost, the
/// call in flight and the stream's watch.
pub(crate) struct Conn {
    client: Mutex<Option<TdsClient>>,
    lost: AtomicBool,
    calls: Arc<Calls>,
    watch: Arc<Watch>,
}

impl Conn {
    pub(crate) fn new(client: TdsClient, watch: Arc<Watch>) -> Conn {
        Conn {
            client: Mutex::new(Some(client)),
            lost: AtomicBool::new(false),
            calls: Arc::default(),
            watch,
        }
    }

    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }
}

/// The cancel of one call.
pub(crate) struct CallCancel {
    id: u64,
    requested: AtomicBool,
    stopped: AtomicBool,
    notify: Notify,
}

impl CallCancel {
    fn new(id: u64) -> CallCancel {
        CallCancel {
            id,
            requested: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    /// Whether the call was cancelled: a reader checks it between two items.
    pub(crate) fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// A reader stops here, its response not read to the end: the call sends an attention
    /// whatever it returns.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Cancels the call; again does nothing.
    fn request(&self) {
        if !self.requested.swap(true, Ordering::SeqCst) {
            self.notify.notify_waiters();
        }
    }

    /// Returns once the call is cancelled.
    async fn requested(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_requested() {
                return;
            }
            notified.await;
        }
    }
}

/// The calls of a session: the next id and the one in flight.
#[derive(Default)]
pub(crate) struct Calls {
    next: AtomicU64,
    current: StdMutex<Option<Arc<CallCancel>>>,
}

impl Calls {
    fn current(&self) -> StdGuard<'_, Option<Arc<CallCancel>>> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a new call in flight.
    fn start(&self) -> Arc<CallCancel> {
        let call = Arc::new(CallCancel::new(self.next.fetch_add(1, Ordering::SeqCst) + 1));
        *self.current() = Some(call.clone());
        call
    }
}

/// The call is no longer in flight once this is dropped: no cancel reaches it after.
struct InFlight<'a>(&'a Calls);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        *self.0.current() = None;
    }
}

/// The rows of a statement's first result set, at most a cap of them.
pub struct Rows {
    pub rows: Vec<tiberius::Row>,
    /// True when the result set had more rows than the cap (they were read and dropped).
    pub truncated: bool,
}

/// A call holding the client. Dropped before [`Call::finish`], the call was abandoned:
/// the session is lost. Once the session is lost (here or by `close`), the client is
/// dropped with the call, which closes the stream.
struct Call<'a> {
    slot: MutexGuard<'a, Option<TdsClient>>,
    lost: &'a AtomicBool,
    finished: bool,
}

impl Call<'_> {
    fn finish(mut self) {
        self.finished = true;
    }
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.lost.store(true, Ordering::SeqCst);
        }
        if self.lost.load(Ordering::SeqCst) {
            self.slot.take();
        }
    }
}

/// How a call ended.
enum Outcome<T> {
    Done(Result<T, tiberius::error::Error>),
    /// Cancelled; whether the server acknowledged the attention.
    Cancelled { acknowledged: bool },
}

impl SqlServerSession {
    /// Runs `f` with the session's client, alone on the connection: other calls wait.
    /// `f`'s error is mapped (`errors::map_error`); one that breaks the connection, or
    /// dropping this future before it ends, makes the session lost. `f` gets its call's
    /// cancel, to check between the items it reads (module docs); `arm`: a statement's cancel, armed for this call only once it holds
    /// the connection, and disarmed before it releases it.
    pub(crate) async fn call<T, F>(&self, arm: Option<&StatementCancel>, f: F) -> AppResult<T>
    where
        T: Send,
        F: for<'c> FnOnce(&'c mut TdsClient, &'c CallCancel) -> ClientFuture<'c, T> + Send,
    {
        if self.conn.is_lost() {
            return Err(errors::lost());
        }
        let slot = self.conn.client.lock().await;
        let mut call = Call {
            slot,
            lost: &self.conn.lost,
            finished: false,
        };
        let client = match call.slot.as_mut() {
            Some(client) if !self.conn.is_lost() => client,
            _ => {
                call.finish();
                return Err(errors::lost());
            }
        };
        let this = self.conn.calls.start();
        let in_flight = InFlight(&self.conn.calls);
        if let Some(statement) = arm {
            let own = Arc::new(SqlServerCanceller {
                calls: self.conn.calls.clone(),
                only: Some(this.id),
            });
            if let Err(e) = statement.arm(own) {
                drop(in_flight);
                call.finish();
                return Err(e);
            }
        }
        let outcome = run(client, &this, &self.conn.watch, f).await;
        drop(in_flight);
        let result = match outcome {
            Outcome::Done(result) => {
                if let Err(e) = &result
                    && errors::is_connection_error(e)
                {
                    self.conn.lost.store(true, Ordering::SeqCst);
                }
                result.map_err(errors::map_error)
            }
            Outcome::Cancelled { acknowledged } => {
                if !acknowledged {
                    self.conn.lost.store(true, Ordering::SeqCst);
                }
                Err(cancel::cancelled())
            }
        };
        if let Some(statement) = arm {
            statement.disarm().await;
        }
        call.finish();
        result
    }

    /// The first result set of `sql` with `params` bound in order (`@P1`, `@P2`…: text as
    /// `nvarchar`, bytes as `varbinary`), at most `MAX_RESULT_ROWS` rows. Runs through
    /// `sp_executesql`, so a `SET` inside `sql` ends with it.
    pub async fn rows(&self, sql: &str, params: &[SqlParam]) -> AppResult<Rows> {
        self.rows_capped(sql, params, MAX_RESULT_ROWS).await
    }

    /// [`Self::rows`] with at most `cap` rows kept.
    pub(crate) async fn rows_capped(
        &self,
        sql: &str,
        params: &[SqlParam],
        cap: usize,
    ) -> AppResult<Rows> {
        let sql = sql.to_owned();
        let params = params.to_vec();
        self.call(None, move |client, this| {
            Box::pin(async move {
                let bound = bind(&params);
                let mut stream = client.query(sql.as_str(), &bound).await?;
                first_set(&mut stream, cap, this).await
            })
        })
        .await
    }

    /// Whether the connection is known to be gone (see the module docs).
    pub(crate) fn conn_is_lost(&self) -> bool {
        self.conn.is_lost()
    }

    /// No call holds the client, and a lost session's client was dropped.
    #[cfg(test)]
    pub(crate) fn client_is_released(&self) -> bool {
        match self.conn.client.try_lock() {
            Ok(slot) => !self.conn.is_lost() || slot.is_none(),
            Err(_) => false,
        }
    }

    /// Ends the session: it is lost from now on, and its stream is closed once no call
    /// holds it (a call in flight drops it when it ends); waits [`CLOSE_GRACE`] at most
    /// for each step.
    pub(crate) async fn close_conn(&self) -> AppResult<()> {
        self.conn.lost.store(true, Ordering::SeqCst);
        if let Ok(mut slot) = tokio::time::timeout(CLOSE_GRACE, self.conn.client.lock()).await
            && let Some(client) = slot.take()
        {
            drop(slot);
            let _ = tokio::time::timeout(CLOSE_GRACE, client.close()).await;
        }
        Ok(())
    }
}

/// Parameters as tiberius values, in order: text as `nvarchar`, bytes as `varbinary`.
pub(crate) fn bind(params: &[SqlParam]) -> Vec<&dyn ToSql> {
    params
        .iter()
        .map(|p| match p {
            SqlParam::Text(text) => text as &dyn ToSql,
            SqlParam::Bytes(bytes) => bytes as &dyn ToSql,
        })
        .collect()
}

/// Runs `f` on `client` until it ends or is cancelled (module docs).
async fn run<T, F>(client: &mut TdsClient, this: &CallCancel, watch: &Watch, f: F) -> Outcome<T>
where
    F: for<'c> FnOnce(&'c mut TdsClient, &'c CallCancel) -> ClientFuture<'c, T>,
{
    let mut running = f(&mut *client, this);
    let early = tokio::select! {
        biased;
        result = &mut running => Some(result),
        () = this.requested() => None,
    };
    let ended = match early {
        Some(result) => Some(result),
        None => settle(&mut running, watch).await,
    };
    drop(running);
    match ended {
        Some(result) if !this.stopped() => Outcome::Done(result),
        Some(Err(e)) if errors::is_connection_error(&e) => Outcome::Done(Err(e)),
        // Still writing the request past the bound: dropped mid-write, the connection is
        // poisoned and an attention would land inside the half-sent message.
        _ if watch.sending() => Outcome::Cancelled {
            acknowledged: false,
        },
        _ => {
            let acknowledged = matches!(
                tokio::time::timeout(ATTENTION_BOUND, client.cancel_query()).await,
                Ok(Ok(()))
            );
            Outcome::Cancelled { acknowledged }
        }
    }
}

/// A cancelled call: lets it finish sending its request, then gives it [`STOP_GRACE`] to
/// end at an item boundary. Its result when it ended meanwhile.
async fn settle<F: Future + Unpin>(running: &mut F, watch: &Watch) -> Option<F::Output> {
    let start = tokio::time::Instant::now();
    while watch.sending() && start.elapsed() < ATTENTION_BOUND {
        if let Ok(result) = tokio::time::timeout(SEND_POLL, &mut *running).await {
            return Some(result);
        }
    }
    tokio::time::timeout(STOP_GRACE, running).await.ok()
}

/// Reads a whole response, keeping the rows of its first result set (at most `cap`);
/// stops between two items once `this` is cancelled.
async fn first_set(
    stream: &mut QueryStream<'_>,
    cap: usize,
    this: &CallCancel,
) -> Result<Rows, tiberius::error::Error> {
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut sets = 0usize;
    while let Some(item) = stream.try_next().await? {
        if this.is_requested() {
            this.stop();
            break;
        }
        match item {
            QueryItem::Metadata(_) => sets += 1,
            QueryItem::Row(row) if sets <= 1 => {
                if rows.len() < cap {
                    rows.push(row);
                } else {
                    truncated = true;
                }
            }
            QueryItem::Row(_) => {}
        }
    }
    Ok(Rows { rows, truncated })
}

/// The session's canceller: cancels the call in flight when it is asked, if any.
pub(crate) fn canceller(session: &SqlServerSession) -> Arc<dyn Canceller> {
    Arc::new(SqlServerCanceller {
        calls: session.conn.calls.clone(),
        only: None,
    })
}

/// Cancels the call in flight; `only`: when it is that call.
pub(crate) struct SqlServerCanceller {
    calls: Arc<Calls>,
    only: Option<u64>,
}

#[async_trait]
impl Canceller for SqlServerCanceller {
    async fn cancel(&self) -> AppResult<()> {
        let current = self.calls.current().clone();
        if let Some(call) = current
            && self.only.is_none_or(|id| id == call.id)
        {
            call.request();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::sqlserver::fake::{self, Script};
    use crate::error::ErrorKind;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A call that the server never answers.
    async fn unanswered(session: &SqlServerSession) {
        let call = session.rows("SELECT 1", &[]);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), call)
                .await
                .is_err(),
            "the server does not answer"
        );
    }

    /// The server end sees the stream closed (EOF) within a second.
    async fn closed(server: &mut tokio::io::DuplexStream) {
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), server.read_to_end(&mut rest))
            .await
            .expect("the client closed its end")
            .unwrap();
    }

    #[tokio::test]
    async fn a_dropped_call_loses_the_session() {
        let (session, mut server) = fake::session().await;
        let serve = tokio::spawn(async move {
            fake::read_message(&mut server).await.unwrap();
            server
        });
        unanswered(&session).await;
        assert!(session.conn_is_lost());
        let mut server = serve.await.unwrap();
        closed(&mut server).await;
        // Later calls do not touch the stream.
        let e = session.rows("SELECT 2", &[]).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
    }

    #[tokio::test]
    async fn a_call_dropped_mid_response_loses_the_session() {
        let (session, mut server) = fake::session().await;
        let serve = tokio::spawn(async move {
            fake::read_message(&mut server).await.unwrap();
            // A header announcing 100 bytes, then 10 of them.
            let mut half = vec![4u8, 1, 0, 100, 0, 0, 1, 0];
            half.extend_from_slice(&[0xFD; 10]);
            server.write_all(&half).await.unwrap();
            server
        });
        unanswered(&session).await;
        assert!(session.conn_is_lost());
        let mut server = serve.await.unwrap();
        closed(&mut server).await;
        assert_eq!(
            session.rows("SELECT 2", &[]).await.err().unwrap().kind,
            ErrorKind::ConnectionLost
        );
    }

    #[tokio::test]
    async fn an_io_error_loses_the_session() {
        let (session, server) = fake::session().await;
        drop(server);
        let e = session.rows("SELECT 1", &[]).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
        assert!(session.conn_is_lost());
        let again = session.rows("SELECT 1", &[]).await.err().unwrap();
        assert_eq!(again.message, errors::LOST);
    }

    #[tokio::test]
    async fn a_server_error_keeps_the_session() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::error_answer(208, 2, "Invalid object name 'x'."),
                fake::done_answer(),
            ],
        );
        let e = session.rows("SELECT * FROM x", &[]).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Query);
        assert_eq!(e.message, "Invalid object name 'x'. (error 208, line 2)");
        assert_eq!(e.code, Some(208));
        assert!(!session.conn_is_lost());
        let rows = session.rows("SELECT 1", &[]).await.unwrap();
        assert!(rows.rows.is_empty());
        script.finish().await;
    }

    #[tokio::test]
    async fn rows_keep_the_first_set_up_to_the_cap() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![
                fake::int_sets_answer(&[&[1, 2, 3], &[9]]),
                fake::int_sets_answer(&[&[1, 2, 3]]),
            ],
        );
        let all = session.rows("SELECT 1", &[]).await.unwrap();
        let read = |rows: &Rows| -> Vec<i32> {
            rows.rows
                .iter()
                .map(|r| r.try_get::<i32, _>(0).unwrap().unwrap())
                .collect()
        };
        assert_eq!(read(&all), [1, 2, 3], "the second set is read, not kept");
        assert!(!all.truncated);
        let capped = session.rows_capped("SELECT 1", &[], 2).await.unwrap();
        assert_eq!(read(&capped), [1, 2]);
        assert!(capped.truncated);
        assert!(!session.conn_is_lost(), "the whole response was read");
        script.finish().await;
    }

    #[tokio::test]
    async fn parameters_are_sent_as_values() {
        let (session, server) = fake::session().await;
        let script = Script::run(server, vec![fake::done_answer()]);
        let name = "x'] ; DROP TABLE t --";
        session
            .rows(
                "SELECT 1 WHERE @P1 = @P1 AND @P2 = @P2",
                &[SqlParam::Text(name.into()), SqlParam::Bytes(vec![0xAB])],
            )
            .await
            .unwrap();
        let received = script.finish().await;
        let (kind, payload) = &received[0];
        assert_eq!(*kind, 0x03, "an RPC (sp_executesql), not a SQL batch");
        let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let statement = utf16("SELECT 1 WHERE @P1 = @P1 AND @P2 = @P2");
        let find = |needle: &[u8]| payload.windows(needle.len()).position(|w| w == needle);
        let at_statement = find(&statement).expect("the statement text");
        let at_value = find(&utf16(name)).expect("the value, apart");
        assert!(at_value > at_statement + statement.len());
    }

    #[tokio::test]
    async fn calls_run_one_at_a_time() {
        let (session, server) = fake::session().await;
        let script = Script::run(server, vec![fake::done_answer(); 4]);
        let inside = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let call = || {
            let (inside, most) = (inside.clone(), most.clone());
            let session = &session;
            async move {
                session
                    .call(None, move |client, _| {
                        Box::pin(async move {
                            let n = inside.fetch_add(1, Ordering::SeqCst) + 1;
                            most.fetch_max(n, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            client.simple_query("SELECT 1").await?.into_results().await?;
                            inside.fetch_sub(1, Ordering::SeqCst);
                            Ok(())
                        })
                    })
                    .await
                    .unwrap()
            }
        };
        tokio::join!(call(), call(), call(), call());
        assert_eq!(most.load(Ordering::SeqCst), 1);
        script.finish().await;
    }

    #[tokio::test]
    async fn close_loses_the_session_and_closes_the_stream() {
        let (session, mut server) = fake::session().await;
        session.close_conn().await.unwrap();
        assert!(session.conn_is_lost());
        closed(&mut server).await;
        assert_eq!(
            session.rows("SELECT 1", &[]).await.err().unwrap().kind,
            ErrorKind::ConnectionLost
        );
        // Closing again is fine.
        session.close_conn().await.unwrap();
    }

    #[tokio::test]
    async fn close_during_a_call_drops_the_client_when_it_ends() {
        let (session, mut server) = fake::session().await;
        let session = Arc::new(session);
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.rows("SELECT 1", &[]).await })
        };
        fake::read_message(&mut server).await.unwrap();
        tokio::time::pause();
        let closing = {
            let session = session.clone();
            tokio::spawn(async move { session.close_conn().await })
        };
        closing.await.unwrap().unwrap();
        tokio::time::resume();
        assert!(session.conn_is_lost());
        server.write_all(&fake::done_answer()).await.unwrap();
        running.await.unwrap().unwrap();
        closed(&mut server).await;
    }

    #[tokio::test]
    async fn a_cancel_without_a_call_does_nothing() {
        let (session, _server) = fake::session().await;
        canceller(&session).cancel().await.unwrap();
        assert!(!session.conn_is_lost());
    }
}
