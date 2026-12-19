//! Sending again a statement that must get through on a working link: the `ROLLBACK` that
//! ends a transaction the app opened, or the `SET` that puts a session's own settings back
//! (#815, after #688 for the widgets' `ROLLBACK`).
//!
//! A cancel aimed at the statement before can still reach the server while this one runs
//! (MySQL / MariaDB `KILL QUERY` over a new connection, a PostgreSQL cancel request, the
//! manager's re-sent cancels, the user pressing Stop again) and the server then refuses it
//! as cancelled (MySQL / MariaDB 1317, PostgreSQL 57014), several times in a row when
//! several are on their way. Nothing it was meant to do is done: the transaction stays
//! open, the setting stays as it was. What refuses it is requests in flight, which a
//! pause lets arrive and die, so it is sent again for a TIME ([`INTERRUPTED_BOUND`]), not
//! a number of times. Any other failure (the link still up) is tried
//! [`OTHER_FAILURES`] times; a lost link is not retried. When it still did not get
//! through, the caller closes the connection: the server rolls back a transaction whose
//! connection went, and a session that kept the wrong settings is not handed back.
//!
//! Observed on the test servers (#815, `tests/mysql_driver.rs`
//! `mysql_kill_query_never_refuses_a_rollback`): MySQL 8.4 and MariaDB 11.4 never refuse a
//! `ROLLBACK` for a `KILL QUERY`, whether it reaches the idle connection just before or
//! lands while a long `ROLLBACK` runs (the `ROLLBACK` answers OK, no transaction left);
//! 300 racing attempts each gave no 1317 either. PostgreSQL does refuse one (57014, #676).
//! So on MySQL / MariaDB this mostly guards the `SET`s, other server versions and proxies;
//! the MySQL driver also stops its `KILL QUERY`s before what ends a transaction.

use std::time::Duration;

use futures_util::future::BoxFuture;

use crate::error::{AppResult, ErrorKind};

/// How long [`until_through`] keeps sending while the server refuses as cancelled.
pub const INTERRUPTED_BOUND: Duration = Duration::from_secs(2);

/// Pause after a refusal as cancelled, before the next attempt.
pub const INTERRUPTED_PAUSE: Duration = Duration::from_millis(10);

/// Failures of any other kind (the link still up) tried before giving up.
pub const OTHER_FAILURES: usize = 2;

/// Sends `sql` on `link` (`send`, e.g. `|c, sql| c.batch(sql)`) until it succeeds (see
/// the module docs). `Err` (the last failure) when it did not get through:
/// the link was lost, it was still refused as cancelled [`INTERRUPTED_BOUND`] after the
/// first refusal (the bound starts there: a slow statement refused once is always sent
/// again), or it failed [`OTHER_FAILURES`] times otherwise.
pub async fn until_through<L: ?Sized + Send>(
    link: &mut L,
    sql: &str,
    mut send: impl for<'a> FnMut(&'a mut L, &'a str) -> BoxFuture<'a, AppResult<()>> + Send,
) -> AppResult<()> {
    let mut deadline = None;
    let mut failures = 0;
    loop {
        let e = match send(link, sql).await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        match e.kind {
            ErrorKind::ConnectionLost => return Err(e),
            ErrorKind::Cancelled => {
                let now = tokio::time::Instant::now();
                if now >= *deadline.get_or_insert(now + INTERRUPTED_BOUND) {
                    return Err(e);
                }
                tokio::time::sleep(INTERRUPTED_PAUSE).await;
            }
            _ => {
                failures += 1;
                if failures == OTHER_FAILURES {
                    return Err(e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AppError;

    /// A link that refuses its first `refused` statements with `kind`, then takes them.
    struct Refusing {
        kind: ErrorKind,
        refused: usize,
        calls: usize,
        /// How long each statement takes before its answer.
        takes: Duration,
    }

    impl Refusing {
        fn new(kind: ErrorKind, refused: usize) -> Self {
            Self {
                kind,
                refused,
                calls: 0,
                takes: Duration::ZERO,
            }
        }

        async fn send(&mut self) -> AppResult<()> {
            tokio::time::sleep(self.takes).await;
            self.calls += 1;
            if self.calls <= self.refused {
                Err(AppError::new(self.kind, "refused"))
            } else {
                Ok(())
            }
        }
    }

    async fn run(link: &mut Refusing) -> AppResult<()> {
        until_through(link, "ROLLBACK", |l, _| Box::pin(l.send())).await
    }

    #[tokio::test(start_paused = true)]
    async fn refusals_as_cancelled_are_sent_again() {
        for refused in [1, 3, 5] {
            let mut link = Refusing::new(ErrorKind::Cancelled, refused);
            run(&mut link).await.unwrap();
            assert_eq!(link.calls, refused + 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn refusals_as_cancelled_past_the_bound_give_up() {
        let mut link = Refusing::new(ErrorKind::Cancelled, usize::MAX);
        let started = tokio::time::Instant::now();
        let e = run(&mut link).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(started.elapsed() >= INTERRUPTED_BOUND, "{:?}", started.elapsed());
        assert!(started.elapsed() < INTERRUPTED_BOUND + INTERRUPTED_PAUSE * 2);
        // Paced, not a busy loop: about one attempt per pause.
        let expected = (INTERRUPTED_BOUND.as_millis() / INTERRUPTED_PAUSE.as_millis()) as usize;
        assert!((expected..=expected + 2).contains(&link.calls), "{} calls", link.calls);
    }

    /// The bound starts at the first refusal: a statement that ran longer than the bound
    /// before it was refused is still sent again.
    #[tokio::test(start_paused = true)]
    async fn a_slow_statement_refused_once_is_sent_again() {
        let mut link = Refusing::new(ErrorKind::Cancelled, 1);
        link.takes = INTERRUPTED_BOUND * 2;
        run(&mut link).await.unwrap();
        assert_eq!(link.calls, 2);
    }

    #[tokio::test]
    async fn a_lost_link_is_not_retried() {
        let mut link = Refusing::new(ErrorKind::ConnectionLost, usize::MAX);
        assert_eq!(run(&mut link).await.unwrap_err().kind, ErrorKind::ConnectionLost);
        assert_eq!(link.calls, 1);
    }

    #[tokio::test]
    async fn other_failures_are_tried_a_fixed_number_of_times() {
        let mut link = Refusing::new(ErrorKind::Query, usize::MAX);
        assert_eq!(run(&mut link).await.unwrap_err().kind, ErrorKind::Query);
        assert_eq!(link.calls, OTHER_FAILURES);
        let mut link = Refusing::new(ErrorKind::Query, OTHER_FAILURES - 1);
        run(&mut link).await.unwrap();
        assert_eq!(link.calls, OTHER_FAILURES);
    }
}
