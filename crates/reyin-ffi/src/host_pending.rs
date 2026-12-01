//! Host request ownership before dispatch, completion, cancellation and shutdown.
#![forbid(unsafe_code)]
use reyin_model::{Error, ErrorCode};
use std::{collections::HashMap, sync::Mutex, time::Duration};

/// Process-lifetime identity space, shared across every manager's request table.
struct Ids(Mutex<Option<u64>>);
static REQUEST_IDS: Ids = Ids::new();
impl Ids {
    const fn new() -> Self {
        Self(Mutex::new(Some(1)))
    }
    fn next(&self) -> Result<u64, Error> {
        let mut next = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = next.ok_or_else(|| Error::new(ErrorCode::EInternal, "FFI host IDs exhausted"))?;
        *next = id.checked_add(1);
        Ok(id)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Ordinary,
    Disconnect,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Open,
    Closing,
    Closed,
}
pub(crate) struct Entry<T> {
    pub(crate) id: u64,
    pub(crate) connection: Option<u64>,
    pub(crate) class: Class,
    pub(crate) deadline: Duration,
    pub(crate) value: T,
}
struct State<T> {
    phase: Phase,
    entries: HashMap<u64, Entry<T>>,
}
/// One table per host manager. Removing an entry transfers its complete ownership;
/// no sender/callback/panic-payload destructor runs while this table is locked.
pub(crate) struct Pending<T>(Mutex<State<T>>);
pub(crate) enum Completion<T> {
    Ready(Entry<T>),
    Expired(Entry<T>),
    Missing,
}
pub(crate) struct Rejected<T> {
    pub(crate) value: T,
    pub(crate) error: Error,
}
impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self(Mutex::new(State {
            phase: Phase::Open,
            entries: HashMap::new(),
        }))
    }
}
impl<T> Pending<T> {
    /// Call before dispatch; deadline is relative to a monotonic manager epoch.
    /// Clock acquisition stays outside this pure ownership module for fake-time tests.
    pub(crate) fn insert(
        &self,
        connection: Option<u64>,
        class: Class,
        now: Duration,
        timeout: Duration,
        value: T,
    ) -> Result<u64, Rejected<T>> {
        self.insert_with_ids(&REQUEST_IDS, connection, class, now, timeout, value)
    }
    fn insert_with_ids(
        &self,
        ids: &Ids,
        connection: Option<u64>,
        class: Class,
        now: Duration,
        timeout: Duration,
        value: T,
    ) -> Result<u64, Rejected<T>> {
        let prepare = || {
            let deadline = now
                .checked_add(timeout)
                .filter(|_| !timeout.is_zero() && timeout <= Duration::from_secs(30))
                .ok_or_else(|| {
                    Error::new(ErrorCode::EInvalidDocument, "invalid FFI host deadline")
                })?;
            let state = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.phase == Phase::Closed
                || (state.phase == Phase::Closing && class != Class::Disconnect)
            {
                return Err(Error::new(
                    ErrorCode::ETransportGone,
                    "FFI host manager is closing",
                ));
            }
            if state.entries.len() >= 64 {
                return Err(Error::retryable(
                    ErrorCode::ETransportBusy,
                    "FFI host pending admission is full",
                ));
            }
            let id = ids.next()?;
            if state.entries.contains_key(&id) {
                return Err(Error::new(ErrorCode::EInternal, "FFI host ID collision"));
            }
            Ok::<_, Error>((id, deadline, state))
        };
        match prepare() {
            Ok((id, deadline, mut state)) => {
                state.entries.insert(
                    id,
                    Entry {
                        id,
                        connection,
                        class,
                        deadline,
                        value,
                    },
                );
                Ok(id)
            }
            Err(error) => Err(Rejected { value, error }),
        }
    }
    /// One winner, including expired completions: callers must cancel/dispose the
    /// expired request, never parse it or promote a pending connection to live.
    pub(crate) fn complete(&self, id: u64, now: Duration) -> Completion<T> {
        let entry = self.cancel(id);
        match entry {
            Some(entry) if now < entry.deadline => Completion::Ready(entry),
            Some(entry) => Completion::Expired(entry),
            None => Completion::Missing,
        }
    }
    /// Used by future-drop/timeout guards. Returned entries are destroyed unlocked.
    pub(crate) fn cancel(&self, id: u64) -> Option<Entry<T>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .remove(&id)
    }
    fn drain(
        &self,
        change: impl FnOnce(&mut Phase),
        select: impl Fn(&Entry<T>) -> bool,
    ) -> Vec<Entry<T>> {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        change(&mut state.phase);
        let ids: Vec<_> = state
            .entries
            .iter()
            .filter_map(|(id, entry)| select(entry).then_some(*id))
            .collect();
        ids.into_iter()
            .filter_map(|id| state.entries.remove(&id))
            .collect()
    }
    /// Teardown disconnects remain admissible and completable until finish_close.
    pub(crate) fn begin_close(&self) -> Vec<Entry<T>> {
        self.drain(
            |phase| {
                if *phase == Phase::Open {
                    *phase = Phase::Closing;
                }
            },
            |entry| entry.class != Class::Disconnect,
        )
    }
    pub(crate) fn finish_close(&self) -> Vec<Entry<T>> {
        self.drain(|phase| *phase = Phase::Closed, |_| true)
    }
    /// Pending connects and every operation on a disconnected generation are gone.
    pub(crate) fn cancel_connection(&self, connection: u64) -> Vec<Entry<T>> {
        self.drain(|_| {}, |entry| entry.connection == Some(connection))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::sync::Arc;
    const TIMEOUT: Duration = Duration::from_secs(30);
    fn insert<T>(
        table: &Pending<T>,
        ids: &Ids,
        connection: Option<u64>,
        class: Class,
        value: T,
    ) -> u64 {
        table
            .insert_with_ids(ids, connection, class, Duration::ZERO, TIMEOUT, value)
            .unwrap_or_else(|_| panic!("fixture admission"))
    }
    #[test]
    fn completion_deadlines_duplicates_and_cross_manager_ids_are_checked() {
        let ids = Ids::new();
        let a = Pending::default();
        let b = Pending::default();
        let first = insert(&a, &ids, Some(17), Class::Ordinary, 1);
        let second = insert(&b, &ids, Some(18), Class::Ordinary, 2);
        assert!(second > first);
        assert!(matches!(
            b.complete(first, Duration::ZERO),
            Completion::Missing
        ));
        let Completion::Ready(value) = a.complete(first, TIMEOUT - Duration::from_nanos(1)) else {
            panic!("live completion");
        };
        assert_eq!(
            (value.id, value.connection, value.value),
            (first, Some(17), 1)
        );
        assert!(matches!(
            a.complete(first, Duration::ZERO),
            Completion::Missing
        ));
        let Completion::Expired(value) = b.complete(second, TIMEOUT) else {
            panic!("expired completion");
        };
        assert_eq!(value.value, 2);
        assert!(matches!(
            b.complete(second, Duration::ZERO),
            Completion::Missing
        ));
    }
    #[test]
    fn capacity_ids_and_invalid_deadlines_fail_without_losing_ownership() {
        let ids = Ids::new();
        let table = Pending::default();
        let retained: Vec<_> = (0..64)
            .map(|n| insert(&table, &ids, None, Class::Ordinary, n))
            .collect();
        let rejected = table
            .insert_with_ids(&ids, None, Class::Ordinary, Duration::ZERO, TIMEOUT, 64)
            .err()
            .unwrap();
        assert_eq!(rejected.value, 64);
        assert_eq!(rejected.error.code, ErrorCode::ETransportBusy);
        table.cancel(retained[0]).unwrap();
        assert_eq!(insert(&table, &ids, None, Class::Ordinary, 65), 65);
        table.finish_close();
        let fresh = Pending::default();
        assert!(
            fresh
                .insert_with_ids(&ids, None, Class::Ordinary, Duration::MAX, TIMEOUT, 1)
                .is_err()
        );
        assert!(
            fresh
                .insert_with_ids(
                    &ids,
                    None,
                    Class::Ordinary,
                    Duration::ZERO,
                    Duration::ZERO,
                    1
                )
                .is_err()
        );
        let exhausted = Ids(Mutex::new(Some(u64::MAX)));
        assert_eq!(
            insert(&fresh, &exhausted, None, Class::Ordinary, 1),
            u64::MAX
        );
        let error = fresh
            .insert_with_ids(
                &exhausted,
                None,
                Class::Ordinary,
                Duration::ZERO,
                TIMEOUT,
                2,
            )
            .err()
            .unwrap();
        assert_eq!(error.error.code, ErrorCode::EInternal);
        assert_eq!(error.value, 2);
    }
    #[test]
    fn shutdown_preserves_only_disconnects_and_never_reopens_closed_table() {
        let ids = Ids::new();
        let table = Pending::default();
        let ordinary = insert(&table, &ids, Some(1), Class::Ordinary, 1);
        let disconnect = insert(&table, &ids, Some(1), Class::Disconnect, 2);
        let removed = table.begin_close();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].id, ordinary);
        assert!(
            table
                .insert_with_ids(&ids, None, Class::Ordinary, Duration::ZERO, TIMEOUT, 3)
                .is_err()
        );
        let teardown = insert(&table, &ids, Some(2), Class::Disconnect, 4);
        assert!(matches!(
            table.complete(disconnect, Duration::ZERO),
            Completion::Ready(_)
        ));
        let final_entries = table.finish_close();
        assert_eq!(final_entries.len(), 1);
        assert_eq!(final_entries[0].id, teardown);
        assert!(table.begin_close().is_empty());
        assert!(
            table
                .insert_with_ids(&ids, None, Class::Disconnect, Duration::ZERO, TIMEOUT, 5)
                .is_err()
        );
        assert!(matches!(
            table.complete(teardown, Duration::ZERO),
            Completion::Missing
        ));
    }
    #[test]
    fn connection_cancellation_does_not_touch_other_generations() {
        let ids = Ids::new();
        let table = Pending::default();
        insert(&table, &ids, Some(1), Class::Ordinary, 1);
        insert(&table, &ids, Some(1), Class::Disconnect, 2);
        let other = insert(&table, &ids, Some(2), Class::Ordinary, 3);
        let scan = insert(&table, &ids, None, Class::Ordinary, 4);
        assert_eq!(table.cancel_connection(1).len(), 2);
        assert!(matches!(
            table.complete(other, Duration::ZERO),
            Completion::Ready(_)
        ));
        assert!(matches!(
            table.complete(scan, Duration::ZERO),
            Completion::Ready(_)
        ));
    }
    #[test]
    fn removed_or_rejected_values_are_dropped_outside_table_lock() {
        struct Probe(
            std::sync::Weak<Pending<Probe>>,
            Arc<std::sync::atomic::AtomicBool>,
        );
        impl Drop for Probe {
            fn drop(&mut self) {
                self.1.store(
                    self.0.upgrade().unwrap().0.try_lock().is_ok(),
                    std::sync::atomic::Ordering::SeqCst,
                );
            }
        }
        let ids = Ids::new();
        let table = Arc::new(Pending::default());
        let unlocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        insert(
            &table,
            &ids,
            None,
            Class::Ordinary,
            Probe(Arc::downgrade(&table), unlocked.clone()),
        );
        let removed = table.begin_close();
        assert!(!unlocked.load(std::sync::atomic::Ordering::SeqCst));
        drop(removed);
        assert!(unlocked.load(std::sync::atomic::Ordering::SeqCst));
        unlocked.store(false, std::sync::atomic::Ordering::SeqCst);
        let rejected = table.insert_with_ids(
            &ids,
            None,
            Class::Ordinary,
            Duration::ZERO,
            TIMEOUT,
            Probe(Arc::downgrade(&table), unlocked.clone()),
        );
        drop(rejected);
        assert!(unlocked.load(std::sync::atomic::Ordering::SeqCst));
    }
    #[test]
    fn racing_completion_cancellation_and_close_transfer_each_value_once() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        };
        let table = Arc::new(Pending::default());
        let id = table
            .insert(None, Class::Ordinary, Duration::ZERO, TIMEOUT, 123)
            .unwrap_or_else(|_| panic!("admission"));
        let barrier = Barrier::new(3);
        let winners = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                if matches!(table.complete(id, Duration::ZERO), Completion::Ready(_)) {
                    winners.fetch_add(1, Ordering::SeqCst);
                }
            });
            scope.spawn(|| {
                barrier.wait();
                if table.cancel(id).is_some() {
                    winners.fetch_add(1, Ordering::SeqCst);
                }
            });
            scope.spawn(|| {
                barrier.wait();
                winners.fetch_add(table.finish_close().len(), Ordering::SeqCst);
            });
        });
        assert_eq!(winners.load(Ordering::SeqCst), 1);
        assert!(matches!(
            table.complete(id, Duration::ZERO),
            Completion::Missing
        ));
    }
    #[test]
    fn invalid_timeout_and_defensive_id_collision_preserve_existing_request() {
        let table = Pending::default();
        let ids = Ids::new();
        let first = insert(&table, &ids, None, Class::Ordinary, 1);
        assert!(
            table
                .insert_with_ids(
                    &ids,
                    None,
                    Class::Ordinary,
                    Duration::ZERO,
                    Duration::from_secs(31),
                    2
                )
                .is_err()
        );
        let duplicate = Ids::new();
        let rejected = table
            .insert_with_ids(
                &duplicate,
                None,
                Class::Ordinary,
                Duration::ZERO,
                TIMEOUT,
                3,
            )
            .err()
            .unwrap();
        assert_eq!(rejected.error.code, ErrorCode::EInternal);
        assert_eq!(rejected.value, 3);
        let Completion::Ready(entry) = table.complete(first, Duration::ZERO) else {
            panic!("retained first request");
        };
        assert_eq!(entry.value, 1);
    }
}
