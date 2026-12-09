//! The cancel of one statement (`Session::query_cancellable`), armed by the driver only
//! while that statement holds its connection alone: a cancel requested before it gets the
//! connection keeps it from running, one requested while it runs interrupts it and nothing
//! else (a commit it waited behind, a page queued after it), and none is sent once it has
//! returned. The driver disarms it before it releases the connection; disarming waits for
//! the cancel requests already being sent.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::Canceller;
use crate::error::{AppError, AppResult, ErrorKind};

/// How often `disarm` checks that the cancel requests being sent have ended.
const DISARM_POLL: Duration = Duration::from_millis(2);

/// Cheap to clone: the clones share one state.
#[derive(Clone, Default)]
pub struct StatementCancel(Arc<Mutex<Slot>>);

#[derive(Default)]
struct Slot {
    requested: bool,
    /// Interrupts the statement: set while it holds its connection alone.
    armed: Option<Arc<dyn Canceller>>,
    /// Cancel requests being sent now.
    in_flight: usize,
}

/// One cancel request being sent (counted until it ends, also when dropped unfinished).
struct InFlight<'a>(&'a StatementCancel);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.slot().in_flight -= 1;
    }
}

pub fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "query cancelled")
}

impl StatementCancel {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Asks for the cancel: the statement does not start (`arm` refuses it), and
    /// [`Self::send`] interrupts it while it runs.
    pub fn request(&self) {
        self.slot().requested = true;
    }

    pub fn is_requested(&self) -> bool {
        self.slot().requested
    }

    /// Whether the statement holds its connection now (tests).
    pub fn is_armed(&self) -> bool {
        self.slot().armed.is_some()
    }

    /// Driver: the statement now holds its connection alone, and `canceller` interrupts
    /// what runs there. `Cancelled` when the cancel was requested before: do not run it.
    pub fn arm(&self, canceller: Arc<dyn Canceller>) -> AppResult<()> {
        let mut slot = self.slot();
        if slot.requested {
            return Err(cancelled());
        }
        slot.armed = Some(canceller);
        Ok(())
    }

    /// Driver, before it releases the connection: no cancel is sent from now on, and the
    /// ones being sent have ended when this returns.
    pub async fn disarm(&self) {
        while self.disarmed_busy() {
            tokio::time::sleep(DISARM_POLL).await;
        }
    }

    /// [`Self::disarm`] on a blocking thread (SQLite).
    pub fn disarm_blocking(&self) {
        while self.disarmed_busy() {
            std::thread::sleep(DISARM_POLL);
        }
    }

    /// Disarms; whether cancel requests are still being sent.
    fn disarmed_busy(&self) -> bool {
        let mut slot = self.slot();
        slot.armed = None;
        slot.in_flight > 0
    }

    /// Sends the cancel when the statement is armed (`Ok(false)`, nothing sent, otherwise).
    pub async fn send(&self) -> AppResult<bool> {
        let canceller = {
            let mut slot = self.slot();
            let Some(canceller) = slot.armed.clone() else {
                return Ok(false);
            };
            slot.in_flight += 1;
            canceller
        };
        let _sending = InFlight(self);
        canceller.cancel().await.map(|()| true)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;

    use super::*;

    /// Counts its cancels; each takes `.1`.
    struct Slow(Arc<AtomicUsize>, Duration);

    #[async_trait]
    impl Canceller for Slow {
        async fn cancel(&self) -> AppResult<()> {
            tokio::time::sleep(self.1).await;
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn sends_only_while_armed() {
        let sent = Arc::new(AtomicUsize::new(0));
        let c = StatementCancel::default();
        // Not armed yet: nothing to interrupt.
        assert!(!c.send().await.unwrap());
        c.arm(Arc::new(Slow(sent.clone(), Duration::ZERO))).unwrap();
        assert!(c.is_armed());
        assert!(c.send().await.unwrap());
        c.disarm().await;
        assert!(!c.send().await.unwrap());
        assert_eq!(sent.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_cancel_requested_before_keeps_the_statement_from_running() {
        let c = StatementCancel::default();
        c.request();
        let e = c
            .arm(Arc::new(Slow(Arc::default(), Duration::ZERO)))
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(!c.is_armed());
    }

    #[tokio::test]
    async fn disarm_waits_for_the_cancel_being_sent() {
        let sent = Arc::new(AtomicUsize::new(0));
        let c = StatementCancel::default();
        c.arm(Arc::new(Slow(sent.clone(), Duration::from_millis(200))))
            .unwrap();
        let sending = {
            let c = c.clone();
            tokio::spawn(async move { c.send().await })
        };
        while c.slot().in_flight == 0 {
            tokio::task::yield_now().await;
        }
        c.disarm().await;
        // The request had ended before the connection could be released.
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        assert!(sending.await.unwrap().unwrap());
        // A send dropped unfinished is no longer counted.
        c.arm(Arc::new(Slow(sent.clone(), Duration::from_secs(60))))
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_millis(20), c.send()).await;
        tokio::time::timeout(Duration::from_secs(1), c.disarm())
            .await
            .expect("disarm waited for a dropped send");
    }
}
