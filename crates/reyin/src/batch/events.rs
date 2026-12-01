//! Change events of the batch service: bounded, lossy and never blocking.
//!
//! Each subscriber has its own small queue. The service's loop publishes with `try_send`: a
//! subscriber that does not keep up loses events (and can read how many), the loop never
//! waits for it. An event holds identifiers, a state and counts, never a row value.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, PoisonError};

use reyin_batch::{BatchError, BatchId, BatchState, RowCounts};
use tokio::sync::mpsc;

/// Events a subscriber may have waiting by default; further events are dropped and counted.
pub const EVENT_QUEUE: usize = 256;
/// Most events a subscriber may be allowed to have waiting.
pub const MAX_EVENT_QUEUE: usize = 4096;
/// Subscribers at once; one more is refused with `BatchError::Busy`.
pub const MAX_SUBSCRIBERS: usize = 16;

/// A batch changed: its state or its row counts.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchEvent {
    /// The batch.
    pub batch: BatchId,
    /// The state after the change.
    pub state: BatchState,
    /// The row counts after the change.
    pub counts: RowCounts,
    /// The batch's change counter (grows with each change the service sees).
    pub seq: u64,
}

enum Sink {
    Async(mpsc::Sender<BatchEvent>),
    #[cfg(feature = "blocking")]
    Std(std_mpsc::SyncSender<BatchEvent>),
}

struct Subscriber {
    sink: Sink,
    lost: Arc<AtomicU64>,
}

/// The subscribers of one service.
pub(crate) struct Hub {
    subscribers: Mutex<Vec<Subscriber>>,
    capacity: usize,
}

impl Hub {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            subscribers: Mutex::default(),
            capacity,
        }
    }

    fn add(&self, sink: Sink, lost: Arc<AtomicU64>) -> Result<(), BatchError> {
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A subscriber whose receiver is gone must not hold a slot until the next event.
        subs.retain(|s| match &s.sink {
            Sink::Async(tx) => !tx.is_closed(),
            // The receiver's handle holds the other count of `lost`.
            #[cfg(feature = "blocking")]
            Sink::Std(_) => Arc::strong_count(&s.lost) > 1,
        });
        if subs.len() >= MAX_SUBSCRIBERS {
            return Err(BatchError::Busy);
        }
        subs.push(Subscriber { sink, lost });
        Ok(())
    }

    /// An async subscriber.
    pub(crate) fn subscribe(&self) -> Result<BatchEvents, BatchError> {
        let (tx, rx) = mpsc::channel(self.capacity);
        let lost = Arc::new(AtomicU64::new(0));
        self.add(Sink::Async(tx), Arc::clone(&lost))?;
        Ok(BatchEvents { rx, lost })
    }

    /// A subscriber for a blocking handle.
    #[cfg(feature = "blocking")]
    pub(crate) fn subscribe_std(
        &self,
    ) -> Result<(std_mpsc::Receiver<BatchEvent>, Arc<AtomicU64>), BatchError> {
        let (tx, rx) = std_mpsc::sync_channel(self.capacity);
        let lost = Arc::new(AtomicU64::new(0));
        self.add(Sink::Std(tx), Arc::clone(&lost))?;
        Ok((rx, lost))
    }

    /// Hand an event to every subscriber without ever waiting for one.
    pub(crate) fn publish(&self, event: &BatchEvent) {
        let mut subs = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        subs.retain(|s| {
            let sent = match &s.sink {
                Sink::Async(tx) => tx
                    .try_send(event.clone())
                    .map_err(|e| matches!(e, mpsc::error::TrySendError::Closed(_))),
                #[cfg(feature = "blocking")]
                Sink::Std(tx) => tx
                    .try_send(event.clone())
                    .map_err(|e| matches!(e, std_mpsc::TrySendError::Disconnected(_))),
            };
            match sent {
                Ok(()) => true,
                Err(true) => false,
                Err(false) => {
                    s.lost.fetch_add(1, Ordering::Relaxed);
                    true
                }
            }
        });
    }

    /// Drop every subscriber, so receivers see the end of the stream.
    pub(crate) fn close(&self) {
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// A stream of [`BatchEvent`]s. It is lossy by design: when it falls behind, the oldest
/// unread events stay and newer ones are dropped; [`lost`](Self::lost) counts them. A reader
/// that sees a gap asks `status` instead.
pub struct BatchEvents {
    rx: mpsc::Receiver<BatchEvent>,
    lost: Arc<AtomicU64>,
}

impl BatchEvents {
    /// The next event, or `None` once the service has shut down and the queue is empty.
    pub async fn recv(&mut self) -> Option<BatchEvent> {
        self.rx.recv().await
    }

    /// The next event if one is waiting.
    pub fn try_recv(&mut self) -> Option<BatchEvent> {
        self.rx.try_recv().ok()
    }

    /// Events dropped because this stream was not read in time.
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }
}
