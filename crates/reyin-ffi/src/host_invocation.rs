//! Bounded foreign-work tickets, independent of host completion waiter ownership.
#![forbid(unsafe_code)]
use crate::host_pending::Class;
use reyin_model::{Error, ErrorCode};
use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    Closing,
    Closed,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Reserved,
    Queued,
    Dispatching,
    Returned,
    Suppressed,
    Cancelling,
}
struct Record<T> {
    class: Class,
    stage: Stage,
    value: Option<Arc<T>>,
    settled: bool,
    request_returned: bool,
    cancel_due: bool,
    cancel_returned: bool,
}
impl<T> Record<T> {
    fn cancel(&mut self) {
        if self.class == Class::Disconnect {
            // A published teardown must still reach the host: terminal close
            // cannot suppress it. Only an unpublished reservation is dropped.
            if self.stage == Stage::Reserved {
                self.stage = Stage::Suppressed;
            }
            return;
        }
        match self.stage {
            Stage::Reserved | Stage::Queued => {
                self.stage = Stage::Suppressed;
            }
            _ => {
                self.cancel_due = true;
            }
        }
    }
    fn retired(&self) -> bool {
        self.settled
            && match self.stage {
                Stage::Suppressed => true,
                // A request that entered the foreign call but never produced a
                // return receipt keeps the ticket alive even after a defensive
                // cancel returns: free must not proceed on unproven disposal.
                Stage::Returned => {
                    self.request_returned && (!self.cancel_due || self.cancel_returned)
                }
                _ => false,
            }
    }
}
struct State<T> {
    phase: Phase,
    next: Option<u64>,
    entries: BTreeMap<u64, Record<T>>,
}
struct Shared<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}
pub(crate) struct Scheduler<T>(Arc<Shared<T>>);
impl<T> Clone for Scheduler<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T> Default for Scheduler<T> {
    fn default() -> Self {
        Self(Arc::new(Shared {
            state: Mutex::new(State {
                phase: Phase::Open,
                next: Some(1),
                entries: BTreeMap::new(),
            }),
            changed: Condvar::new(),
        }))
    }
}
pub(crate) struct Ticket<T> {
    shared: Arc<Shared<T>>,
    id: u64,
    settled: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    Request,
    Cancel,
}
/// Only one worker can claim a ticket's current native invocation.
///
/// A claim is not a native return. Dropping an `Action` that never entered the
/// foreign call abandons the claim without any native work; dropping an
/// `Entered` without calling `returned` records an unproven return, so the
/// ticket never retires and close cannot proceed on unproven disposal.
pub(crate) struct Action<T> {
    shared: Arc<Shared<T>>,
    id: u64,
    pub(crate) work: Work,
    pub(crate) value: Arc<T>,
    entered: bool,
    finished: bool,
    _thread_bound: std::marker::PhantomData<*const ()>,
}
/// A claim committed to the foreign call. The only proof of native return is
/// [`Entered::returned`]; this type exists so a claim cannot be silently
/// treated as returned by destruction.
pub(crate) struct Entered<T> {
    action: Action<T>,
}
fn lock<T>(shared: &Shared<T>) -> std::sync::MutexGuard<'_, State<T>> {
    shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
fn prune<T>(state: &mut State<T>) -> Vec<Record<T>> {
    let ids: Vec<_> = state
        .entries
        .iter()
        .filter_map(|(id, value)| value.retired().then_some(*id))
        .collect();
    ids.into_iter()
        .filter_map(|id| state.entries.remove(&id))
        .collect()
}
impl<T> Scheduler<T> {
    pub(crate) fn reserve(&self, class: Class) -> Result<Ticket<T>, Error> {
        let mut state = lock(&self.0);
        if state.phase == Phase::Closed
            || (state.phase == Phase::Closing && class != Class::Disconnect)
        {
            return Err(Error::new(
                ErrorCode::ETransportGone,
                "FFI host dispatch is closing",
            ));
        }
        if state.entries.len() >= 64 {
            return Err(Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI host invocation tickets are full",
            ));
        }
        let id = state
            .next
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "FFI host ticket IDs exhausted"))?;
        state.next = id.checked_add(1);
        state.entries.insert(
            id,
            Record {
                class,
                stage: Stage::Reserved,
                value: None,
                settled: false,
                request_returned: false,
                cancel_due: false,
                cancel_returned: false,
            },
        );
        Ok(Ticket {
            shared: self.0.clone(),
            id,
            settled: false,
        })
    }
    fn select(&self, state: &mut State<T>) -> Option<Action<T>> {
        // Oldest control work first: ordinary refill cannot starve cancellation.
        let control = state.entries.iter().find_map(|(id, r)| {
            (r.stage == Stage::Returned && r.cancel_due && !r.cancel_returned).then_some(*id)
        });
        let id = control.or_else(|| {
            state
                .entries
                .iter()
                .find_map(|(id, r)| (r.stage == Stage::Queued).then_some(*id))
        })?;
        let record = state.entries.get_mut(&id)?;
        let work = if control.is_some() {
            Work::Cancel
        } else {
            Work::Request
        };
        let value = record.value.as_ref()?.clone();
        record.stage = if work == Work::Cancel {
            Stage::Cancelling
        } else {
            Stage::Dispatching
        };
        Some(Action {
            shared: self.0.clone(),
            id,
            work,
            value,
            entered: false,
            finished: false,
            _thread_bound: std::marker::PhantomData,
        })
    }
    /// Nonblocking claim for fake dispatchers and explicit work scans.
    pub(crate) fn claim(&self) -> Option<Action<T>> {
        self.select(&mut lock(&self.0))
    }
    /// Only native invocation OS workers may block here, never the facade runtime.
    pub(crate) fn wait(&self) -> Option<Action<T>> {
        let mut state = lock(&self.0);
        loop {
            if let Some(action) = self.select(&mut state) {
                return Some(action);
            }
            if state.phase == Phase::Closed && state.entries.is_empty() {
                return None;
            }
            state = self
                .0
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
    pub(crate) fn begin_close(&self) {
        let mut state = lock(&self.0);
        if state.phase == Phase::Open {
            state.phase = Phase::Closing;
        }
        for record in state.entries.values_mut() {
            if record.class == Class::Ordinary {
                record.cancel();
            }
        }
        let removed = prune(&mut state);
        drop(state);
        drop(removed);
        self.0.changed.notify_all();
    }
    /// After core/teardown cleanup, fail any remaining consumers and drain all
    /// native disposal. Late consumer acknowledgments/drops then become no-ops.
    pub(crate) fn finish_close(&self) {
        let mut state = lock(&self.0);
        state.phase = Phase::Closed;
        for record in state.entries.values_mut() {
            record.settled = true;
            record.cancel();
        }
        let removed = prune(&mut state);
        drop(state);
        drop(removed);
        self.0.changed.notify_all();
    }
}
impl<T> Ticket<T> {
    /// Publish only after request ID, pending waiter and all storage are admitted.
    /// A consumer that already acknowledged cannot publish a new native request.
    pub(crate) fn publish(&self, value: Arc<T>) -> Result<(), Error> {
        let mut state = lock(&self.shared);
        let record = state
            .entries
            .get_mut(&self.id)
            .filter(|r| r.stage == Stage::Reserved)
            .ok_or_else(|| Error::new(ErrorCode::ETransportGone, "FFI host ticket is closed"))?;
        record.value = Some(value);
        record.stage = Stage::Queued;
        drop(state);
        self.shared.changed.notify_all();
        Ok(())
    }
    /// Successful typed consumption. Connect callers acknowledge only AFTER
    /// successful generation promotion, retaining cancellation on intervening drop.
    pub(crate) fn acknowledge(&mut self) {
        self.settle(false);
    }
    fn settle(&mut self, cancel: bool) {
        if self.settled {
            return;
        }
        self.settled = true;
        let mut state = lock(&self.shared);
        if let Some(record) = state.entries.get_mut(&self.id) {
            record.settled = true;
            if cancel || record.stage == Stage::Reserved {
                record.cancel();
            }
        }
        let removed = prune(&mut state);
        drop(state);
        drop(removed);
        self.shared.changed.notify_all();
    }
}
impl<T> Drop for Ticket<T> {
    fn drop(&mut self) {
        self.settle(true);
    }
}
impl<T> Action<T> {
    /// Commit the claim to the foreign call immediately before invoking it.
    /// Infallible: the worker must have admitted every fallible input first and
    /// must call [`Entered::returned`] immediately after the foreign call
    /// returns, with no fallible work in between.
    #[must_use = "an entered claim must call returned() or be dropped deliberately"]
    pub(crate) fn enter(mut self) -> Entered<T> {
        self.entered = true;
        Entered { action: self }
    }
    /// Abandon a claim after the generation became invalid but before any
    /// foreign call: no native operation exists, so the request is suppressed.
    pub(crate) fn suppress(mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let mut state = lock(&self.shared);
        if let Some(record) = state.entries.get_mut(&self.id)
            && matches!(
                record.stage,
                Stage::Reserved | Stage::Queued | Stage::Dispatching
            )
        {
            record.stage = Stage::Suppressed;
        }
        let removed = prune(&mut state);
        drop(state);
        drop(removed);
        self.shared.changed.notify_all();
    }
    /// Record a foreign return receipt.
    fn returned(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let mut state = lock(&self.shared);
        if let Some(record) = state.entries.get_mut(&self.id) {
            record.stage = Stage::Returned;
            match self.work {
                Work::Request => record.request_returned = true,
                // The native cancel ran to completion: the obligation is met.
                Work::Cancel => record.cancel_returned = true,
            }
        }
        let removed = prune(&mut state);
        drop(state);
        drop(removed);
        self.shared.changed.notify_all();
    }
    /// A claim that entered the foreign call but has no return receipt. This is
    /// a worker contract violation (panics are contained inside the ABI worker
    /// loop), so it is handled fail-closed: the ticket never retires, and a
    /// defensive cancel is still dispatched for the native operation.
    fn unproven_return(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let mut state = lock(&self.shared);
        if let Some(record) = state.entries.get_mut(&self.id) {
            record.stage = Stage::Returned;
            record.cancel_due = true;
            if self.work == Work::Cancel {
                record.cancel_returned = false;
            }
        }
        let removed = prune(&mut state);
        drop(state);
        drop(removed);
        self.shared.changed.notify_all();
    }
    /// A claim abandoned before any foreign call. No native operation exists,
    /// so an ordinary request either returns to the ready queue or, when its
    /// consumer already settled, is suppressed entirely; a cancel claim is
    /// released so the still-due disposal obligation can be claimed again.
    fn abandoned(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let mut state = lock(&self.shared);
        if let Some(record) = state.entries.get_mut(&self.id) {
            match self.work {
                Work::Request => {
                    if record.stage == Stage::Dispatching {
                        // A published teardown is always retried; suppressing it
                        // would silently drop a native disconnection obligation.
                        record.stage = if record.class == Class::Disconnect {
                            Stage::Queued
                        } else if record.cancel_due || record.settled {
                            Stage::Suppressed
                        } else {
                            Stage::Queued
                        };
                    }
                }
                Work::Cancel => {
                    if record.stage == Stage::Cancelling {
                        // Keep cancel_due set and cancel_returned false: the
                        // exact-once cancel is still owed to the host.
                        record.stage = Stage::Returned;
                    }
                }
            }
        }
        let removed = prune(&mut state);
        drop(state);
        drop(removed);
        self.shared.changed.notify_all();
    }
}
impl<T> Entered<T> {
    /// Records the worker's native-return receipt. Consumes the claim so it
    /// cannot be returned twice; the worker must call it immediately after the
    /// foreign call returns, with no fallible work in between.
    pub(crate) fn returned(mut self) {
        self.action.returned();
    }
}
impl<T> Drop for Action<T> {
    fn drop(&mut self) {
        if self.entered {
            self.unproven_return();
        } else {
            self.abandoned();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::{
        sync::{
            Barrier, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        },
        thread,
    };

    fn queued(pool: &Scheduler<u8>, class: Class) -> Ticket<u8> {
        let ticket = pool.reserve(class).unwrap();
        ticket.publish(Arc::new(7)).unwrap();
        ticket
    }

    #[test]
    fn suppressed_requests_never_dispatch_and_claimed_cancel_waits_for_return() {
        let pool = Scheduler::default();
        drop(queued(&pool, Class::Ordinary));
        assert!(pool.claim().is_none());
        let ticket = queued(&pool, Class::Ordinary);
        let request = pool.claim().unwrap();
        assert_eq!(request.work, Work::Request);
        assert_eq!(*request.value, 7);
        drop(ticket);
        assert!(pool.claim().is_none());
        request.enter().returned();
        let cancel = pool.claim().unwrap();
        assert_eq!(cancel.work, Work::Cancel);
        assert!(pool.claim().is_none());
        cancel.enter().returned();
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn synchronous_completion_acknowledgment_cannot_retire_running_dispatch() {
        let pool = Scheduler::default();
        let mut ticket = queued(&pool, Class::Ordinary);
        let request = pool.claim().unwrap();
        ticket.acknowledge();
        drop(ticket);
        assert_eq!(lock(&pool.0).entries.len(), 1);
        assert!(pool.claim().is_none());
        request.enter().returned();
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn returned_connect_consumer_drop_still_cancels_and_control_precedes_refill() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        pool.claim().unwrap().enter().returned();
        drop(ticket);
        let other = queued(&pool, Class::Ordinary);
        let cancel = pool.claim().unwrap();
        assert_eq!(cancel.work, Work::Cancel);
        cancel.enter().returned();
        let request = pool.claim().unwrap();
        assert_eq!(request.work, Work::Request);
        drop(other);
        request.enter().returned();
        pool.claim().unwrap().enter().returned();
    }

    #[test]
    fn acknowledged_completed_connect_releases_without_extra_cancel() {
        let pool = Scheduler::default();
        let mut ticket = queued(&pool, Class::Ordinary);
        pool.claim().unwrap().enter().returned();
        ticket.acknowledge();
        drop(ticket);
        assert!(lock(&pool.0).entries.is_empty());
        assert!(pool.claim().is_none());
    }

    #[test]
    fn canceled_waiters_do_not_release_tickets_until_native_disposal_returns() {
        let pool = Scheduler::default();
        let mut actions = Vec::new();
        for _ in 0..64 {
            let ticket = queued(&pool, Class::Ordinary);
            actions.push(pool.claim().unwrap());
            drop(ticket);
        }
        assert_eq!(
            pool.reserve(Class::Ordinary).err().unwrap().code,
            ErrorCode::ETransportBusy
        );
        for action in actions {
            action.enter().returned();
        }
        let mut cancels = Vec::new();
        for _ in 0..64 {
            let cancel = pool.claim().unwrap();
            assert_eq!(cancel.work, Work::Cancel);
            cancels.push(cancel);
        }
        assert!(pool.reserve(Class::Ordinary).is_err());
        let mut cancels = cancels.into_iter();
        cancels.next().unwrap().enter().returned();
        // Exactly one ticket became reusable, and taking it refills the table.
        let replacement = pool.reserve(Class::Ordinary).unwrap();
        assert!(pool.reserve(Class::Ordinary).is_err());
        for cancel in cancels {
            cancel.enter().returned();
        }
        pool.finish_close();
        drop(replacement);
        while let Some(action) = pool.claim() {
            assert_eq!(action.work, Work::Cancel);
            action.enter().returned();
        }
        assert!(lock(&pool.0).entries.is_empty());
        assert!(pool.wait().is_none());
    }

    #[test]
    fn closing_admits_teardown_and_terminal_close_settles_late_consumers() {
        let pool = Scheduler::default();
        let pending = queued(&pool, Class::Ordinary);
        pool.begin_close();
        assert!(pool.reserve(Class::Ordinary).is_err());
        let teardown = queued(&pool, Class::Disconnect);
        let request = pool.claim().unwrap();
        assert_eq!(request.work, Work::Request);
        pool.finish_close();
        assert!(pool.claim().is_none());
        request.enter().returned();
        // A teardown completion never schedules a cancellation.
        assert!(pool.claim().is_none());
        assert!(pool.wait().is_none());
        drop(pending);
        drop(teardown);
        pool.begin_close();
        assert!(pool.reserve(Class::Disconnect).is_err());
    }

    #[test]
    fn abandoned_unentered_request_claim_is_retried_without_native_work() {
        let pool = Scheduler::default();
        let mut ticket = queued(&pool, Class::Ordinary);
        drop(pool.claim().unwrap());
        let request = pool
            .claim()
            .expect("a claim abandoned before entry must be retried");
        assert_eq!(request.work, Work::Request);
        request.enter().returned();
        ticket.acknowledge();
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn entered_request_dropped_without_receipt_schedules_one_defensive_cancel() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        drop(pool.claim().unwrap().enter());
        let cancel = pool.claim().unwrap();
        assert_eq!(cancel.work, Work::Cancel);
        cancel.enter().returned();
        assert!(pool.claim().is_none());
        drop(ticket);
        // The original request never produced a return receipt, so even a
        // returned defensive cancel must not let the ticket retire.
        assert_eq!(lock(&pool.0).entries.len(), 1);
        pool.finish_close();
        assert_eq!(lock(&pool.0).entries.len(), 1);
    }

    #[test]
    fn abandoned_unentered_request_claim_after_settlement_is_suppressed() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        let request = pool.claim().unwrap();
        drop(ticket);
        drop(request);
        assert!(lock(&pool.0).entries.is_empty());
        assert!(pool.claim().is_none());
    }

    #[test]
    fn entered_cancel_dropped_without_receipt_never_retires() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        pool.claim().unwrap().enter().returned();
        drop(ticket);
        let cancel = pool.claim().unwrap();
        assert_eq!(cancel.work, Work::Cancel);
        drop(cancel.enter());
        assert_eq!(lock(&pool.0).entries.len(), 1);
        let retry = pool
            .claim()
            .expect("an unproven native cancellation must stay claimable");
        assert_eq!(retry.work, Work::Cancel);
        retry.enter().returned();
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn dropping_cancel_claim_before_foreign_entry_does_not_retire_obligation() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        pool.claim().unwrap().enter().returned();
        drop(ticket);
        let cancel = pool.claim().unwrap();
        assert_eq!(cancel.work, Work::Cancel);
        drop(cancel); // e.g. control-message preparation failed; no native call ran
        assert_eq!(lock(&pool.0).entries.len(), 1);
        let retry = pool
            .claim()
            .expect("uninvoked disposal must remain claimable");
        assert_eq!(retry.work, Work::Cancel);
        retry.enter().returned();
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn cancel_is_not_claimable_before_request_return_and_only_once_after() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        let request = pool.claim().unwrap().enter();
        drop(ticket);
        thread::scope(|scope| {
            let barrier = Arc::new(Barrier::new(3));
            let pool = &pool;
            for _ in 0..2 {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    assert!(pool.claim().is_none());
                });
            }
            barrier.wait();
        });
        request.returned();
        let claimed = AtomicUsize::new(0);
        thread::scope(|scope| {
            let barrier = Arc::new(Barrier::new(3));
            let (pool, claimed) = (&pool, &claimed);
            for _ in 0..2 {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    if let Some(cancel) = pool.claim() {
                        assert_eq!(cancel.work, Work::Cancel);
                        cancel.enter().returned();
                        claimed.fetch_add(1, Ordering::SeqCst);
                    }
                });
            }
            barrier.wait();
        });
        assert_eq!(claimed.load(Ordering::SeqCst), 1);
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn a_held_cancel_claim_cannot_be_claimed_twice() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        pool.claim().unwrap().enter().returned();
        drop(ticket);
        let held = pool.claim().unwrap();
        assert_eq!(held.work, Work::Cancel);
        let held = held.enter();
        thread::scope(|scope| {
            let barrier = Arc::new(Barrier::new(3));
            let pool = &pool;
            for _ in 0..2 {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    assert!(pool.claim().is_none());
                });
            }
            barrier.wait();
        });
        held.returned();
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn two_workers_claim_each_ticket_once() {
        let pool = Scheduler::default();
        let mut tickets = Vec::new();
        for value in 0..64u8 {
            let ticket = pool.reserve(Class::Ordinary).unwrap();
            ticket.publish(Arc::new(value)).unwrap();
            tickets.push(ticket);
        }
        let values = Mutex::new(Vec::new());
        thread::scope(|scope| {
            let barrier = Arc::new(Barrier::new(5));
            let (pool, values) = (&pool, &values);
            for _ in 0..4 {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    while let Some(action) = pool.claim() {
                        values.lock().unwrap().push(*action.value);
                        action.enter().returned();
                    }
                });
            }
            barrier.wait();
        });
        let mut values = values.into_inner().unwrap();
        values.sort_unstable();
        assert_eq!(values, (0..64u8).collect::<Vec<_>>());
        drop(tickets);
    }

    #[test]
    fn idle_worker_wakes_for_request_cancel_and_shutdown() {
        let pool = Scheduler::default();
        let (sender, receiver) = mpsc::channel();
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                while let Some(action) = pool.wait() {
                    let work = action.work;
                    action.enter().returned();
                    if sender.send(work).is_err() {
                        break;
                    }
                }
            });
            let ticket = queued(&pool, Class::Ordinary);
            assert_eq!(receiver.recv().unwrap(), Work::Request);
            drop(ticket);
            assert_eq!(receiver.recv().unwrap(), Work::Cancel);
            pool.finish_close();
            worker.join().unwrap();
        });
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn terminal_close_does_not_free_until_dispatch_and_cancel_return() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        let request = pool.claim().unwrap().enter();
        drop(ticket);
        pool.finish_close();
        assert!(pool.claim().is_none());
        request.returned();
        let cancel = pool
            .claim()
            .expect("terminal close retains the disposal obligation");
        assert_eq!(cancel.work, Work::Cancel);
        cancel.enter().returned();
        assert!(lock(&pool.0).entries.is_empty());
        assert!(pool.wait().is_none());
    }

    #[test]
    fn late_consumer_calls_after_terminal_close_are_noops() {
        let pool = Scheduler::default();
        let mut ticket = queued(&pool, Class::Ordinary);
        let request = pool.claim().unwrap().enter();
        pool.finish_close();
        request.returned();
        let cancel = pool.claim().unwrap();
        cancel.enter().returned();
        ticket.acknowledge();
        ticket.acknowledge();
        drop(ticket);
        assert!(lock(&pool.0).entries.is_empty());
        assert!(pool.claim().is_none());
    }

    struct Probe {
        shared: std::sync::Weak<Shared<Probe>>,
        outside_lock: Arc<AtomicBool>,
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            if let Some(shared) = self.shared.upgrade() {
                self.outside_lock
                    .store(shared.state.try_lock().is_ok(), Ordering::SeqCst);
            }
        }
    }

    #[test]
    fn record_values_are_destroyed_outside_the_scheduler_lock() {
        let pool = Scheduler::<Probe>::default();
        let outside_lock = Arc::new(AtomicBool::new(false));
        let ticket = pool.reserve(Class::Ordinary).unwrap();
        ticket
            .publish(Arc::new(Probe {
                shared: Arc::downgrade(&pool.0),
                outside_lock: outside_lock.clone(),
            }))
            .unwrap();
        drop(ticket);
        assert!(lock(&pool.0).entries.is_empty());
        assert!(
            outside_lock.load(Ordering::SeqCst),
            "a retired record value must be destroyed outside the scheduler lock"
        );
    }

    #[test]
    fn unentered_cancel_drop_stays_claimable_while_closing() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        let request = pool.claim().unwrap().enter();
        drop(ticket);
        pool.begin_close();
        request.returned();
        let cancel = pool.claim().unwrap();
        assert_eq!(cancel.work, Work::Cancel);
        drop(cancel);
        assert_eq!(lock(&pool.0).entries.len(), 1);
        let retry = pool
            .claim()
            .expect("closing must not release an uninvoked cancel");
        assert_eq!(retry.work, Work::Cancel);
        retry.enter().returned();
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn unentered_request_claim_after_close_suppresses_without_native_work() {
        let pool = Scheduler::default();
        let ticket = queued(&pool, Class::Ordinary);
        let request = pool.claim().unwrap();
        drop(ticket);
        pool.begin_close();
        drop(request);
        assert!(lock(&pool.0).entries.is_empty());
        assert!(pool.claim().is_none());
        pool.finish_close();
        assert!(pool.wait().is_none());
    }

    #[test]
    fn queued_teardown_disconnect_survives_terminal_close() {
        let pool = Scheduler::default();
        let teardown = queued(&pool, Class::Disconnect);
        pool.begin_close();
        pool.finish_close();
        let action = pool
            .claim()
            .expect("a published teardown must not be suppressed by close");
        assert_eq!(action.work, Work::Request);
        action.enter().returned();
        assert!(lock(&pool.0).entries.is_empty());
        assert!(pool.wait().is_none());
        drop(teardown);
    }

    #[test]
    fn abandoned_unentered_teardown_claim_is_requeued_after_settlement() {
        let pool = Scheduler::default();
        let teardown = queued(&pool, Class::Disconnect);
        let request = pool.claim().unwrap();
        assert_eq!(request.work, Work::Request);
        drop(teardown);
        drop(request);
        assert_eq!(lock(&pool.0).entries.len(), 1);
        let retry = pool.claim().expect("a published teardown must be retried");
        assert_eq!(retry.work, Work::Request);
        retry.enter().returned();
        assert!(lock(&pool.0).entries.is_empty());
    }

    #[test]
    fn acknowledging_a_reserved_ticket_prevents_publication() {
        let pool = Scheduler::default();
        let mut ticket = pool.reserve(Class::Ordinary).unwrap();
        ticket.acknowledge();
        assert!(ticket.publish(Arc::new(7)).is_err());
        assert!(lock(&pool.0).entries.is_empty());
        assert!(pool.claim().is_none());
    }
}
