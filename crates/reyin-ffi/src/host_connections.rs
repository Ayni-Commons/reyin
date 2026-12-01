//! Host connection generations, bounded notification queues and closing state.
#![forbid(unsafe_code)]
use crate::budget::{Budget, Reservation};
use futures_core::Stream;
use reyin_model::{Error, ErrorCode};
use std::{
    collections::{HashMap, VecDeque},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll, Waker},
};

/// Live connections per manager, including pending connects.
pub(crate) const MAX_CONNECTIONS: usize = 64;
/// Aggregate queued notification bytes per connection.
pub(crate) const MAX_AGGREGATE: usize = 64 * 1024;
/// Queued notification packet count per connection.
pub(crate) const MAX_PACKETS: usize = 1024;

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn gone() -> Error {
    Error::new(ErrorCode::ETransportGone, "FFI host connection is gone")
}
fn busy() -> Error {
    Error::retryable(
        ErrorCode::ETransportBusy,
        "FFI host connection admission is full",
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    Closing,
    Closed,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Pending,
    Open,
    Gone,
}

struct QueueState {
    packets: VecDeque<(Vec<u8>, Reservation)>,
    bytes: usize,
    down: bool,
    reader: Option<Waker>,
    disconnect: Option<Waker>,
}

/// Per-connection bounded packet queue. Storage charges are released on delivery.
pub(crate) struct Queue {
    state: Mutex<QueueState>,
}
impl Queue {
    fn new() -> Self {
        Self {
            state: Mutex::new(QueueState {
                packets: VecDeque::new(),
                bytes: 0,
                down: false,
                reader: None,
                disconnect: None,
            }),
        }
    }
    fn push(&self, packet: Vec<u8>, charge: Reservation) -> Result<(), Error> {
        let mut state = lock(&self.state);
        if state.down {
            return Err(gone());
        }
        if state.packets.len() == MAX_PACKETS
            || state
                .bytes
                .checked_add(packet.len())
                .is_none_or(|bytes| bytes > MAX_AGGREGATE)
        {
            state.down = true;
            let (reader, disconnect) = (state.reader.take(), state.disconnect.take());
            drop(state);
            if let Some(waker) = reader {
                waker.wake();
            }
            if let Some(waker) = disconnect {
                waker.wake();
            }
            return Err(busy());
        }
        state.bytes += packet.len();
        state.packets.push_back((packet, charge));
        let waker = state.reader.take();
        drop(state);
        if let Some(waker) = waker {
            waker.wake();
        }
        Ok(())
    }
    fn mark_down(&self) {
        let mut state = lock(&self.state);
        state.down = true;
        let (reader, disconnect) = (state.reader.take(), state.disconnect.take());
        drop(state);
        if let Some(waker) = reader {
            waker.wake();
        }
        if let Some(waker) = disconnect {
            waker.wake();
        }
    }
}
impl Stream for NotificationStream {
    type Item = Vec<u8>;
    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Vec<u8>>> {
        // Declared before the guard so an unused waker drops after the lock.
        let waker = context.waker().clone();
        let mut state = lock(&self.queue.state);
        if let Some((packet, _charge)) = state.packets.pop_front() {
            state.bytes -= packet.len();
            return Poll::Ready(Some(packet));
        }
        if state.down {
            return Poll::Ready(None);
        }
        state.reader = Some(waker);
        Poll::Pending
    }
}
pub(crate) struct NotificationStream {
    queue: Arc<Queue>,
}
impl Stream for DisconnectStream {
    type Item = ();
    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<()>> {
        if self.delivered {
            return Poll::Ready(None);
        }
        let waker = context.waker().clone();
        let down = {
            let mut state = lock(&self.queue.state);
            if state.down {
                true
            } else {
                state.disconnect = Some(waker);
                false
            }
        };
        if down {
            self.delivered = true;
            Poll::Ready(Some(()))
        } else {
            Poll::Pending
        }
    }
}
pub(crate) struct DisconnectStream {
    queue: Arc<Queue>,
    delivered: bool,
}

struct Entry {
    device_id: String,
    status: Status,
    queue: Arc<Queue>,
}
struct State {
    phase: Phase,
    entries: HashMap<u64, Entry>,
}

/// Manager-scoped connection table. One mutex serializes reserve, promote,
/// notification lookup, disconnect and closing so promotion cannot race close.
pub(crate) struct Connections {
    state: Mutex<State>,
    budget: Budget,
}
impl Connections {
    pub(crate) fn new(budget: Budget) -> Self {
        Self {
            state: Mutex::new(State {
                phase: Phase::Open,
                entries: HashMap::new(),
            }),
            budget,
        }
    }
    pub(crate) fn reserve(&self, device_id: &str) -> Result<(u64, Arc<Queue>), Error> {
        // fetch_update is the MSRV 1.97 API; it is deprecated on newer compilers
        // in favour of try_update, which 1.97 does not expose yet.
        #[allow(deprecated)]
        let id = NEXT_CONNECTION
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |id| id.checked_add(1))
            .map_err(|_| Error::new(ErrorCode::EInternal, "FFI host connection IDs exhausted"))?;
        let queue = Arc::new(Queue::new());
        let mut state = lock(&self.state);
        if state.phase != Phase::Open {
            return Err(gone());
        }
        if state.entries.len() >= MAX_CONNECTIONS {
            return Err(busy());
        }
        state.entries.insert(
            id,
            Entry {
                device_id: device_id.to_owned(),
                status: Status::Pending,
                queue: queue.clone(),
            },
        );
        Ok((id, queue))
    }
    /// Promotion requires both an open bridge and this pending generation.
    pub(crate) fn promote(&self, id: u64, device_id: &str) -> Result<Arc<Queue>, Error> {
        let mut state = lock(&self.state);
        let open = state.phase == Phase::Open;
        let entry = state.entries.get_mut(&id).ok_or_else(gone)?;
        if !open || entry.status != Status::Pending || entry.device_id != device_id {
            return Err(gone());
        }
        entry.status = Status::Open;
        Ok(entry.queue.clone())
    }
    pub(crate) fn fail(&self, id: u64) {
        let queue = {
            let mut state = lock(&self.state);
            match state.entries.get_mut(&id) {
                Some(entry) => {
                    entry.status = Status::Gone;
                    Some(entry.queue.clone())
                }
                None => None,
            }
        };
        if let Some(queue) = queue {
            queue.mark_down();
        }
    }
    pub(crate) fn remove(&self, id: u64) {
        lock(&self.state).entries.remove(&id);
    }
    pub(crate) fn lookup(&self, id: u64) -> Result<Arc<Queue>, Error> {
        let state = lock(&self.state);
        let entry = state.entries.get(&id).ok_or_else(gone)?;
        if entry.status != Status::Open {
            return Err(gone());
        }
        Ok(entry.queue.clone())
    }
    /// Copy and enqueue one notification. Zero-length input is a validated no-op
    /// for a live connection; closing rejects every notification.
    pub(crate) fn notify(&self, id: u64, data: &[u8]) -> Result<(), Error> {
        let queue = {
            let state = lock(&self.state);
            if state.phase != Phase::Open {
                return Err(gone());
            }
            let entry = state.entries.get(&id).ok_or_else(gone)?;
            if entry.status != Status::Open {
                return Err(gone());
            }
            entry.queue.clone()
        };
        if data.is_empty() {
            return Ok(());
        }
        if data.len() > MAX_AGGREGATE {
            queue.mark_down();
            self.fail(id);
            return Err(busy());
        }
        let charge = self.budget.reserve(data.len())?;
        let mut packet = Vec::new();
        packet.try_reserve_exact(data.len()).map_err(|_| busy())?;
        packet.extend_from_slice(data);
        if let Err(error) = queue.push(packet, charge) {
            self.fail(id);
            return Err(error);
        }
        Ok(())
    }
    /// Mark a live link down before routing its disconnect event.
    pub(crate) fn disconnected(&self, id: u64) -> Result<Arc<Queue>, Error> {
        let queue = {
            let mut state = lock(&self.state);
            let entry = state.entries.get_mut(&id).ok_or_else(gone)?;
            entry.status = Status::Gone;
            entry.queue.clone()
        };
        queue.mark_down();
        Ok(queue)
    }
    /// Whether this generation still exists and was not disconnected.
    pub(crate) fn live(&self, id: u64) -> bool {
        lock(&self.state)
            .entries
            .get(&id)
            .is_some_and(|entry| entry.status != Status::Gone)
    }
    pub(crate) fn streams(&self, queue: &Arc<Queue>) -> (NotificationStream, DisconnectStream) {
        (
            NotificationStream {
                queue: queue.clone(),
            },
            DisconnectStream {
                queue: queue.clone(),
                delivered: false,
            },
        )
    }
    pub(crate) fn is_open(&self) -> bool {
        lock(&self.state).phase == Phase::Open
    }
    pub(crate) fn begin_close(&self) {
        let mut state = lock(&self.state);
        if state.phase == Phase::Open {
            state.phase = Phase::Closing;
        }
    }
    pub(crate) fn finish_close(&self) -> Vec<Arc<Queue>> {
        let queues: Vec<_> = {
            let mut state = lock(&self.state);
            state.phase = Phase::Closed;
            state
                .entries
                .drain()
                .map(|(_, entry)| entry.queue)
                .collect()
        };
        for queue in &queues {
            queue.mark_down();
        }
        queues
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::budget::Counter;
    use std::task::Waker;

    fn connections() -> Connections {
        Connections::new(Budget::new(Counter::new(1 << 20), 1 << 20))
    }
    fn poll_next(stream: &mut NotificationStream) -> Poll<Option<Vec<u8>>> {
        let mut context = Context::from_waker(Waker::noop());
        Pin::new(stream).poll_next(&mut context)
    }
    fn poll_disconnect(stream: &mut DisconnectStream) -> Poll<Option<()>> {
        let mut context = Context::from_waker(Waker::noop());
        Pin::new(stream).poll_next(&mut context)
    }

    #[test]
    fn pending_promote_open_and_nonreused_ids() {
        let connections = connections();
        let (first, _) = connections.reserve("aa").unwrap();
        let (second, _) = connections.reserve("bb").unwrap();
        assert!(second > first);
        assert!(connections.lookup(first).is_err());
        assert!(connections.promote(first, "other").is_err());
        connections.promote(first, "aa").unwrap();
        connections.lookup(first).unwrap();
        assert!(connections.promote(first, "aa").is_err());
        connections.fail(second);
        assert!(connections.promote(second, "bb").is_err());
        connections.remove(second);
        let (third, _) = connections.reserve("cc").unwrap();
        assert!(third > second);
    }

    #[test]
    fn connection_capacity_is_bounded() {
        let connections = connections();
        for index in 0..MAX_CONNECTIONS {
            connections.reserve(&format!("d{index}")).unwrap();
        }
        assert_eq!(
            connections.reserve("overflow").err().unwrap().code,
            ErrorCode::ETransportBusy
        );
    }

    #[test]
    fn notifications_are_bounded_and_overflow_forces_disconnect() {
        let connections = connections();
        let (id, queue) = connections.reserve("aa").unwrap();
        connections.promote(id, "aa").unwrap();
        let (mut notifications, mut disconnects) = connections.streams(&queue);
        connections.notify(id, b"one").unwrap();
        assert!(matches!(
            poll_next(&mut notifications),
            Poll::Ready(Some(ref packet)) if packet == b"one"
        ));
        assert!(matches!(poll_disconnect(&mut disconnects), Poll::Pending));
        connections.notify(id, &[]).unwrap();
        for _ in 0..MAX_PACKETS {
            connections.notify(id, b"x").unwrap();
        }
        assert_eq!(
            connections.notify(id, b"x").err().unwrap().code,
            ErrorCode::ETransportBusy
        );
        assert!(matches!(
            poll_disconnect(&mut disconnects),
            Poll::Ready(Some(()))
        ));
        assert!(matches!(
            poll_disconnect(&mut disconnects),
            Poll::Ready(None)
        ));
        assert!(connections.notify(id, b"x").is_err());
    }

    #[test]
    fn aggregate_byte_overflow_and_zero_length_are_enforced() {
        let connections = connections();
        let (id, queue) = connections.reserve("aa").unwrap();
        connections.promote(id, "aa").unwrap();
        let (mut notifications, _) = connections.streams(&queue);
        let packet = vec![1_u8; 32 * 1024];
        connections.notify(id, &packet).unwrap();
        connections.notify(id, &packet).unwrap();
        assert_eq!(
            connections.notify(id, &packet).err().unwrap().code,
            ErrorCode::ETransportBusy
        );
        assert!(matches!(
            poll_next(&mut notifications),
            Poll::Ready(Some(_))
        ));
        assert!(matches!(
            poll_next(&mut notifications),
            Poll::Ready(Some(_))
        ));
        assert!(matches!(poll_next(&mut notifications), Poll::Ready(None)));
    }

    #[test]
    fn notification_wake_does_not_hold_the_queue_lock() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Probe {
            queue: Arc<Queue>,
            unlocked: AtomicBool,
        }
        impl std::task::Wake for Probe {
            fn wake(self: Arc<Self>) {
                self.unlocked
                    .store(self.queue.state.try_lock().is_ok(), Ordering::SeqCst);
            }
        }
        let connections = connections();
        let (id, queue) = connections.reserve("aa").unwrap();
        connections.promote(id, "aa").unwrap();
        let (mut notifications, _) = connections.streams(&queue);
        let probe = Arc::new(Probe {
            queue: queue.clone(),
            unlocked: AtomicBool::new(false),
        });
        let waker = Waker::from(probe.clone());
        let mut context = Context::from_waker(&waker);
        assert!(matches!(
            Pin::new(&mut notifications).poll_next(&mut context),
            Poll::Pending
        ));
        connections.notify(id, b"x").unwrap();
        assert!(
            probe.unlocked.load(Ordering::SeqCst),
            "wake must not run while the queue lock is held"
        );
        assert!(matches!(
            Pin::new(&mut notifications).poll_next(&mut context),
            Poll::Ready(Some(_))
        ));
    }

    #[test]
    fn closing_rejects_notifications_and_wakes_subscribers() {
        let connections = connections();
        let (id, queue) = connections.reserve("aa").unwrap();
        connections.promote(id, "aa").unwrap();
        let (mut notifications, mut disconnects) = connections.streams(&queue);
        connections.begin_close();
        assert!(connections.notify(id, b"x").is_err());
        assert!(matches!(poll_next(&mut notifications), Poll::Pending));
        connections.finish_close();
        assert!(matches!(poll_next(&mut notifications), Poll::Ready(None)));
        assert!(matches!(
            poll_disconnect(&mut disconnects),
            Poll::Ready(Some(()))
        ));
    }

    #[test]
    fn zero_length_notification_still_validates_the_connection() {
        let connections = connections();
        assert!(connections.notify(999, &[]).is_err());
        let (id, _) = connections.reserve("aa").unwrap();
        connections.promote(id, "aa").unwrap();
        connections.notify(id, &[]).unwrap();
    }

    #[test]
    fn closing_rejects_admission_and_wakes_every_connection() {
        let connections = connections();
        let (first, queue) = connections.reserve("aa").unwrap();
        let (_, mut disconnects) = connections.streams(&queue);
        connections.promote(first, "aa").unwrap();
        connections.begin_close();
        assert!(!connections.is_open());
        assert!(connections.reserve("bb").is_err());
        assert!(connections.promote(first, "aa").is_err());
        connections.finish_close();
        assert!(matches!(
            poll_disconnect(&mut disconnects),
            Poll::Ready(Some(()))
        ));
        assert!(connections.reserve("cc").is_err());
    }
}
