//! The memory bound of a row stream (`Session::stream_rows`, file exports), counted in
//! BYTES: a [`ByteBudget`] the producer ([`RowSender::send`]) takes each batch's bytes
//! from before the batch enters the channel, and that the reader gives back only once
//! what it made of the batch is written ([`Held`], dropped by the file's writer thread).
//! A batch larger than the whole budget still goes, alone: it waits until nothing else
//! is held. Rows themselves are counted by [`row_bytes`]: the cells' sizes as the driver
//! holds them (a `Bytes` cell holds its hex digits, two per byte).

use std::mem::size_of;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use tokio::sync::{Notify, mpsc};

use super::RowBatch;
use crate::value::CellValue;

/// Bytes of one cell as held in memory: the enum itself plus its text.
pub fn cell_bytes(cell: &CellValue) -> usize {
    size_of::<CellValue>()
        + match cell {
            CellValue::BigInt(s)
            | CellValue::Decimal(s)
            | CellValue::Text(s)
            | CellValue::Json(s)
            | CellValue::Temporal(s)
            | CellValue::LongText { preview: s, .. }
            | CellValue::Bytes { hex_preview: s, .. } => s.len(),
            CellValue::Null
            | CellValue::Absent
            | CellValue::Bool(_)
            | CellValue::Int(_)
            | CellValue::Float(_) => 0,
        }
}

/// Bytes of one row as held in memory.
pub fn row_bytes(row: &[CellValue]) -> usize {
    size_of::<Vec<CellValue>>() + row.iter().map(cell_bytes).sum::<usize>()
}

impl RowBatch {
    /// Bytes the batch's rows hold (`Columns`: 0, it is not counted).
    pub fn bytes(&self) -> usize {
        match self {
            RowBatch::Columns(_) => 0,
            RowBatch::Rows(rows) => rows.iter().map(|r| row_bytes(r)).sum(),
        }
    }
}

/// The budget is closed: its reader went away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetClosed;

#[derive(Default)]
struct State {
    /// Bytes taken, each take capped at `cap` (what decides who waits).
    charged: usize,
    /// Bytes taken as they are (the true amount held).
    held: usize,
    /// Highest `held` seen.
    peak: usize,
    closed: bool,
}

/// Bytes in flight between a producer and the end of its reader's work. Taken by
/// [`Self::acquire`] (async) or [`Self::blocking_acquire`] (a blocking thread: SQLite),
/// given back by [`Held`]. A take of more than `cap` counts as `cap`: it waits until
/// nothing is held, then goes alone. [`Self::close`] wakes every waiter with an error.
pub struct ByteBudget {
    cap: usize,
    state: Mutex<State>,
    /// Blocking waiters.
    freed: Condvar,
    /// Async waiters.
    notify: Notify,
}

impl ByteBudget {
    pub fn new(cap: usize) -> Arc<ByteBudget> {
        Arc::new(ByteBudget {
            cap: cap.max(1),
            state: Mutex::default(),
            freed: Condvar::new(),
            notify: Notify::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes `bytes` when they fit; `None` when the caller must wait.
    fn try_take(&self, st: &mut State, bytes: usize) -> Option<Result<(), BudgetClosed>> {
        if st.closed {
            return Some(Err(BudgetClosed));
        }
        let charge = bytes.min(self.cap);
        if st.charged + charge > self.cap {
            return None;
        }
        st.charged += charge;
        st.held += bytes;
        st.peak = st.peak.max(st.held);
        Some(Ok(()))
    }

    /// Waits until `bytes` fit, then takes them. `Err` once the budget is closed.
    pub async fn acquire(&self, bytes: usize) -> Result<(), BudgetClosed> {
        loop {
            let freed = self.notify.notified();
            let mut freed = std::pin::pin!(freed);
            // Registered before looking: a release in between still wakes this waiter.
            freed.as_mut().enable();
            if let Some(taken) = self.try_take(&mut self.lock(), bytes) {
                return taken;
            }
            freed.await;
        }
    }

    /// [`Self::acquire`] for a blocking thread (never call it on the async runtime).
    pub fn blocking_acquire(&self, bytes: usize) -> Result<(), BudgetClosed> {
        let mut st = self.lock();
        loop {
            if let Some(taken) = self.try_take(&mut st, bytes) {
                return taken;
            }
            st = self.freed.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Gives back `bytes` taken by an acquire.
    fn release(&self, bytes: usize) {
        {
            let mut st = self.lock();
            st.charged = st.charged.saturating_sub(bytes.min(self.cap));
            st.held = st.held.saturating_sub(bytes);
        }
        self.notify.notify_waiters();
        self.freed.notify_all();
    }

    /// The reader went away: every waiter, now and later, gets `BudgetClosed`.
    pub fn close(&self) {
        self.lock().closed = true;
        self.notify.notify_waiters();
        self.freed.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// The most bytes held at once so far.
    pub fn peak(&self) -> usize {
        self.lock().peak
    }

    /// Bytes held now.
    pub fn held(&self) -> usize {
        self.lock().held
    }

    /// The reader's hold on `bytes` its producer acquired (a received batch's
    /// [`RowBatch::bytes`]): given back when dropped.
    pub fn held_for(self: &Arc<Self>, bytes: usize) -> Held {
        Held {
            budget: self.clone(),
            bytes,
        }
    }
}

/// Bytes of a [`ByteBudget`] still in flight; given back on drop.
pub struct Held {
    budget: Arc<ByteBudget>,
    bytes: usize,
}

impl Held {
    /// Adds `other` to this hold (one hold for several batches).
    pub fn merge(&mut self, mut other: Held) {
        self.bytes += std::mem::take(&mut other.bytes);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.budget.release(self.bytes);
        }
    }
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Held({})", self.bytes)
    }
}

/// The reader went away (its channel or its budget is closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReaderGone;

/// Where [`Session::stream_rows`](super::Session::stream_rows) sends its batches: a channel
/// bounded in batches and, with a budget, in bytes. When either is full the driver waits
/// (and the server with it), so a slow reader slows the read down instead of filling
/// memory. A reader given a budget gives each batch's bytes back once it is done with it
/// ([`ByteBudget::held_for`]), and closes the budget when it stops early.
#[derive(Clone)]
pub struct RowSender {
    tx: mpsc::Sender<RowBatch>,
    budget: Option<Arc<ByteBudget>>,
}

impl RowSender {
    /// A sender whose batches also take their bytes from `budget`.
    pub fn new(tx: mpsc::Sender<RowBatch>, budget: Arc<ByteBudget>) -> RowSender {
        RowSender {
            tx,
            budget: Some(budget),
        }
    }

    /// Sends `batch`, first waiting for its bytes in the budget.
    pub async fn send(&self, batch: RowBatch) -> Result<(), ReaderGone> {
        let bytes = batch.bytes();
        if let Some(budget) = &self.budget {
            budget.acquire(bytes).await.map_err(|_| ReaderGone)?;
        }
        self.tx.send(batch).await.map_err(|_| self.give_back(bytes))
    }

    /// [`Self::send`] for a blocking thread.
    pub fn blocking_send(&self, batch: RowBatch) -> Result<(), ReaderGone> {
        let bytes = batch.bytes();
        if let Some(budget) = &self.budget {
            budget.blocking_acquire(bytes).map_err(|_| ReaderGone)?;
        }
        self.tx.blocking_send(batch).map_err(|_| self.give_back(bytes))
    }

    /// The batch was not delivered: its bytes go back.
    fn give_back(&self, bytes: usize) -> ReaderGone {
        if let Some(budget) = &self.budget {
            budget.release(bytes);
        }
        ReaderGone
    }

    /// The reader is gone.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed() || self.budget.as_ref().is_some_and(|b| b.is_closed())
    }
}

/// A sender bounded in batches only (tests and readers that keep every row).
impl From<mpsc::Sender<RowBatch>> for RowSender {
    fn from(tx: mpsc::Sender<RowBatch>) -> RowSender {
        RowSender { tx, budget: None }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn text(n: usize) -> CellValue {
        CellValue::Text("x".repeat(n))
    }

    fn batch(n: usize) -> RowBatch {
        RowBatch::Rows(vec![vec![text(n)]])
    }

    #[test]
    fn sizes_count_the_text_held() {
        let base = size_of::<CellValue>();
        assert_eq!(cell_bytes(&CellValue::Int(7)), base);
        assert_eq!(cell_bytes(&text(10)), base + 10);
        let bytes = crate::value::bytes_whole(&[1, 2, 3]);
        assert_eq!(cell_bytes(&bytes), base + 6, "two hex digits a byte");
        let row = vec![text(10), CellValue::Null];
        assert_eq!(row_bytes(&row), size_of::<Vec<CellValue>>() + 2 * base + 10);
        assert_eq!(RowBatch::Columns(vec![]).bytes(), 0);
        assert_eq!(
            RowBatch::Rows(vec![row.clone(), row.clone()]).bytes(),
            2 * row_bytes(&row)
        );
    }

    /// The producer waits once the budget is full, and goes on when the reader gives
    /// bytes back.
    #[tokio::test]
    async fn send_waits_for_bytes() {
        let one = batch(1000).bytes();
        let budget = ByteBudget::new(2 * one);
        let (tx, mut rx) = mpsc::channel(16);
        let out = RowSender::new(tx, budget.clone());
        out.send(batch(1000)).await.unwrap();
        out.send(batch(1000)).await.unwrap();
        let third = out.send(batch(1000));
        let mut third = std::pin::pin!(third);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut third)
                .await
                .is_err(),
            "a third batch must wait: the budget holds two"
        );
        assert_eq!(budget.held(), 2 * one);
        let first = rx.recv().await.unwrap();
        drop(budget.held_for(first.bytes()));
        third.await.unwrap();
        assert_eq!(budget.peak(), 2 * one, "never more than the budget");
    }

    /// A batch larger than the whole budget still goes, alone.
    #[tokio::test]
    async fn an_oversized_batch_goes_alone() {
        let small = batch(100).bytes();
        let budget = ByteBudget::new(4 * small);
        let (tx, mut rx) = mpsc::channel(16);
        let out = RowSender::new(tx, budget.clone());
        out.send(batch(100)).await.unwrap();
        let big = out.send(batch(100_000));
        let mut big = std::pin::pin!(big);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut big)
                .await
                .is_err(),
            "the oversized batch waits until nothing is held"
        );
        let first = rx.recv().await.unwrap();
        drop(budget.held_for(first.bytes()));
        big.await.unwrap();
        let big_bytes = batch(100_000).bytes();
        assert_eq!(budget.held(), big_bytes);
        assert_eq!(budget.peak(), big_bytes, "alone");
        // Nothing else goes beside it.
        let next = out.send(batch(100));
        let mut next = std::pin::pin!(next);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut next)
                .await
                .is_err()
        );
        let second = rx.recv().await.unwrap();
        drop(budget.held_for(second.bytes()));
        next.await.unwrap();
    }

    /// A reader that goes away (closes the budget) stops a producer waiting for bytes,
    /// async or blocking.
    #[tokio::test]
    async fn close_wakes_waiting_producers() {
        let one = batch(1000).bytes();
        let budget = ByteBudget::new(one);
        let (tx, _rx) = mpsc::channel(16);
        let out = RowSender::new(tx, budget.clone());
        out.send(batch(1000)).await.unwrap();
        let waiting = tokio::spawn({
            let out = out.clone();
            async move { out.send(batch(1000)).await }
        });
        let blocking = tokio::task::spawn_blocking({
            let out = out.clone();
            move || out.blocking_send(batch(1000))
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished() && !blocking.is_finished());
        budget.close();
        assert_eq!(waiting.await.unwrap(), Err(ReaderGone));
        assert_eq!(blocking.await.unwrap(), Err(ReaderGone));
        assert!(out.is_closed());
    }

    /// A batch the channel refuses (reader gone) gives its bytes back.
    #[tokio::test]
    async fn undelivered_batch_gives_its_bytes_back() {
        let budget = ByteBudget::new(1 << 20);
        let (tx, rx) = mpsc::channel(16);
        let out = RowSender::new(tx, budget.clone());
        drop(rx);
        assert_eq!(out.send(batch(1000)).await, Err(ReaderGone));
        assert_eq!(budget.held(), 0);
        assert!(out.is_closed());
    }
}
