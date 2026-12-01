//! Bounded blocking operation lanes; callbacks are wrapped by the caller task.
#![forbid(unsafe_code)]
use crate::{budget::Reservation, status};
use reyin_model::{Error, ErrorCode};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle, ThreadId},
};
type Task = Box<dyn FnOnce() + Send + 'static>;
#[derive(Clone, Copy)]
pub(crate) enum Lane {
    Ordinary = 0,
    Mutation = 1,
    Urgent = 2,
}
pub(crate) struct Executor {
    lanes: [Mutex<Option<mpsc::SyncSender<Task>>>; 3],
    ids: Vec<ThreadId>,
    joined: Mutex<Option<Vec<JoinHandle<()>>>>,
}
fn internal(message: &str) -> Error {
    Error::new(ErrorCode::EInternal, message)
}
fn join(handle: JoinHandle<()>) {
    let _ = status::contain(|| {
        if let Err(payload) = handle.join() {
            std::panic::resume_unwind(payload);
        }
    });
}
impl Executor {
    #[cfg(test)]
    pub(crate) fn new() -> Result<Self, Error> {
        Self::start(None)
    }
    pub(crate) fn with_resident(resident: Arc<Reservation>) -> Result<Self, Error> {
        Self::start(Some(resident))
    }
    fn start(resident: Option<Arc<Reservation>>) -> Result<Self, Error> {
        let mut senders = Vec::new();
        let mut handles = Vec::new();
        for (lane, workers) in [2, 2, 1].into_iter().enumerate() {
            let (sender, receiver) = mpsc::sync_channel::<Task>(32);
            let receiver = Arc::new(Mutex::new(receiver));
            for worker in 0..workers {
                let receiver = receiver.clone();
                let resident = resident.clone();
                let handle = thread::Builder::new()
                    .name(format!("reyin-ffi-{lane}-{worker}"))
                    .spawn(move || {
                        // Retain residency through queued/running task cleanup,
                        // including the defensive worker-side detach path.
                        let _resident = resident;
                        loop {
                            let task = {
                                let receiver = receiver
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                receiver.recv()
                            };
                            match task {
                                Ok(task) => {
                                    let _ = status::contain(task);
                                }
                                Err(_) => break,
                            }
                        }
                    });
                match handle {
                    Ok(handle) => handles.push(handle),
                    Err(_) => {
                        drop(sender);
                        drop(senders);
                        for handle in handles {
                            join(handle);
                        }
                        return Err(internal("create FFI operation worker"));
                    }
                }
            }
            senders.push(Mutex::new(Some(sender)));
        }
        let ids = handles.iter().map(|handle| handle.thread().id()).collect();
        let lanes = senders
            .try_into()
            .map_err(|_| internal("FFI executor lane count"))?;
        Ok(Self {
            lanes,
            ids,
            joined: Mutex::new(Some(handles)),
        })
    }
    /// A successful return transfers exactly one task to a worker. No sender escapes.
    pub(crate) fn dispatch(&self, lane: Lane, task: Task) -> Result<(), Error> {
        // Rejected closures may own cleanup guards. Destroy them only after
        // releasing the lane lock, just as registry values drop outside locks.
        let outcome = {
            let sender = self.lanes[lane as usize]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match sender.as_ref() {
                Some(sender) => sender.try_send(task),
                None => Err(mpsc::TrySendError::Disconnected(task)),
            }
        };
        outcome.map_err(|error| match error {
            mpsc::TrySendError::Full(_) => {
                Error::retryable(ErrorCode::ETransportBusy, "FFI operation queue is full")
            }
            mpsc::TrySendError::Disconnected(_) => internal("FFI operation worker is closed"),
        })
    }

    fn close(&self) {
        for sender in &self.lanes {
            let removed = sender
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            drop(removed);
        }
    }
    /// Drain accepted tasks and join all workers. Caller first shuts down core to
    /// release blocked waits. Never call from one of this executor's own workers.
    pub(crate) fn is_worker(&self) -> bool {
        self.ids.contains(&thread::current().id())
    }
    pub(crate) fn stop(&self) -> Result<(), Error> {
        if self.is_worker() {
            return Err(Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI worker cannot join itself",
            ));
        }
        self.close();
        let mut handles = self
            .joined
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(handles) = handles.take() {
            for handle in handles {
                join(handle);
            }
        }
        Ok(())
    }
}
impl Drop for Executor {
    fn drop(&mut self) {
        self.close();
        let handles = self
            .joined
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(handles) = handles.take() {
            // A worker may own the final defensive Arc. Joining ANY sibling
            // could wait for a signal this task can send only after Drop returns.
            // Public manager free must use external stop() for quiescence.
            if !self.ids.contains(&thread::current().id()) {
                for handle in handles {
                    join(handle);
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    #[test]
    fn stalled_ordinary_and_mutation_work_cannot_exhaust_urgent_workers() {
        let executor = Executor::new().unwrap();
        let (ready, readiness) = mpsc::channel();
        let mut releases = Vec::new();
        for lane in [
            Lane::Ordinary,
            Lane::Ordinary,
            Lane::Mutation,
            Lane::Mutation,
        ] {
            let (release, blocked) = mpsc::channel();
            releases.push(release);
            let ready = ready.clone();
            executor
                .dispatch(
                    lane,
                    Box::new(move || {
                        ready.send(()).unwrap();
                        blocked.recv().unwrap();
                    }),
                )
                .unwrap();
        }
        for _ in 0..4 {
            readiness.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        let completed = Arc::new(AtomicUsize::new(0));
        for _ in 0..32 {
            let completed = completed.clone();
            executor
                .dispatch(
                    Lane::Ordinary,
                    Box::new(move || {
                        completed.fetch_add(1, Ordering::SeqCst);
                    }),
                )
                .unwrap();
        }
        let rejected = executor
            .dispatch(Lane::Ordinary, Box::new(|| {}))
            .unwrap_err();
        assert_eq!(rejected.code, ErrorCode::ETransportBusy);
        let (result, response) = mpsc::channel();
        executor
            .dispatch(
                Lane::Urgent,
                Box::new(move || {
                    result.send(()).unwrap();
                }),
            )
            .unwrap();
        response.recv_timeout(Duration::from_secs(10)).unwrap();
        for release in releases {
            release.send(()).unwrap();
        }
        executor.stop().unwrap();
        assert_eq!(completed.load(Ordering::SeqCst), 32);
        assert!(executor.dispatch(Lane::Urgent, Box::new(|| {})).is_err());
    }
    #[test]
    fn urgent_worker_survives_a_task_panic() {
        let executor = Executor::new().unwrap();
        executor
            .dispatch(
                Lane::Urgent,
                Box::new(|| panic!("injected operation panic")),
            )
            .unwrap();
        let (result, response) = mpsc::channel();
        executor
            .dispatch(
                Lane::Urgent,
                Box::new(move || {
                    result.send(()).unwrap();
                }),
            )
            .unwrap();
        response.recv_timeout(Duration::from_secs(10)).unwrap();
        executor.stop().unwrap();
    }
    #[test]
    fn simultaneous_stop_callers_wait_for_all_accepted_work() {
        let executor = Arc::new(Executor::new().unwrap());
        let completed = Arc::new(AtomicUsize::new(0));
        for _ in 0..16 {
            let completed = completed.clone();
            executor
                .dispatch(
                    Lane::Ordinary,
                    Box::new(move || {
                        completed.fetch_add(1, Ordering::SeqCst);
                    }),
                )
                .unwrap();
        }
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let executor = executor.clone();
                let completed = completed.clone();
                scope.spawn(move || {
                    executor.stop().unwrap();
                    assert_eq!(completed.load(Ordering::SeqCst), 16);
                });
            }
        });
        executor.stop().unwrap();
    }
    #[test]
    fn self_stop_returns_busy_before_closing_queues() {
        let executor = Arc::new(Executor::new().unwrap());
        let worker = executor.clone();
        let (result, response) = mpsc::channel();
        executor
            .dispatch(
                Lane::Urgent,
                Box::new(move || {
                    result.send(worker.stop().unwrap_err().code).unwrap();
                }),
            )
            .unwrap();
        assert_eq!(
            response.recv_timeout(Duration::from_secs(10)).unwrap(),
            ErrorCode::ETransportBusy
        );
        let (result, response) = mpsc::channel();
        executor
            .dispatch(
                Lane::Urgent,
                Box::new(move || {
                    result.send(()).unwrap();
                }),
            )
            .unwrap();
        response.recv_timeout(Duration::from_secs(10)).unwrap();
        executor.stop().unwrap();
    }
    #[test]
    fn rejected_closures_drop_after_releasing_the_lane_lock() {
        use std::sync::{Weak, atomic::AtomicBool};
        struct Probe(Weak<Executor>, Arc<AtomicBool>);
        impl Drop for Probe {
            fn drop(&mut self) {
                let executor = self.0.upgrade().unwrap();
                self.1.store(
                    executor.lanes[Lane::Ordinary as usize].try_lock().is_ok(),
                    Ordering::SeqCst,
                );
            }
        }
        let executor = Arc::new(Executor::new().unwrap());
        let (ready, readiness) = mpsc::channel();
        let mut releases = Vec::new();
        for _ in 0..2 {
            let (release, blocked) = mpsc::channel();
            releases.push(release);
            let ready = ready.clone();
            executor
                .dispatch(
                    Lane::Ordinary,
                    Box::new(move || {
                        ready.send(()).unwrap();
                        blocked.recv().unwrap();
                    }),
                )
                .unwrap();
        }
        for _ in 0..2 {
            readiness.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        for _ in 0..32 {
            executor.dispatch(Lane::Ordinary, Box::new(|| {})).unwrap();
        }
        let unlocked = Arc::new(AtomicBool::new(false));
        let probe = Probe(Arc::downgrade(&executor), unlocked.clone());
        assert_eq!(
            executor
                .dispatch(Lane::Ordinary, Box::new(move || drop(probe)))
                .unwrap_err()
                .code,
            ErrorCode::ETransportBusy
        );
        assert!(unlocked.load(Ordering::SeqCst));
        for release in releases {
            release.send(()).unwrap();
        }
        executor.stop().unwrap();
        unlocked.store(false, Ordering::SeqCst);
        let probe = Probe(Arc::downgrade(&executor), unlocked.clone());
        assert!(
            executor
                .dispatch(Lane::Ordinary, Box::new(move || drop(probe)))
                .is_err()
        );
        assert!(unlocked.load(Ordering::SeqCst));
    }
    #[test]
    fn final_worker_drop_does_not_join_a_sibling_waiting_on_that_task() {
        let admission = crate::budget::Budget::new(crate::budget::Counter::new(1), 1);
        let resident = Arc::new(admission.reserve(1).unwrap());
        let executor = Arc::new(Executor::with_resident(resident).unwrap());
        let (ready, readiness) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (finished, completed) = mpsc::channel();
        executor
            .dispatch(
                Lane::Ordinary,
                Box::new(move || {
                    ready.send(()).unwrap();
                    blocked.recv().unwrap();
                    finished.send(()).unwrap();
                }),
            )
            .unwrap();
        readiness.recv_timeout(Duration::from_secs(10)).unwrap();
        let (start, gate) = mpsc::channel();
        let (done, response) = mpsc::channel();
        let last = executor.clone();
        let signal = release.clone();
        executor
            .dispatch(
                Lane::Urgent,
                Box::new(move || {
                    gate.recv().unwrap();
                    drop(last);
                    signal.send(()).unwrap();
                    done.send(()).unwrap();
                }),
            )
            .unwrap();
        drop(executor);
        start.send(()).unwrap();
        let outcome = response.recv_timeout(Duration::from_secs(10));
        // Also release the sibling on a regression, so a failed test leaves no
        // permanently blocked task waiting for its own destructor to finish.
        if outcome.is_err() {
            let _ = release.send(());
        }
        outcome.unwrap();
        completed.recv_timeout(Duration::from_secs(10)).unwrap();
    }
    #[test]
    fn detached_workers_keep_the_resident_lease_until_task_cleanup() {
        let admission = crate::budget::Budget::new(crate::budget::Counter::new(1), 1);
        let executor =
            Arc::new(Executor::with_resident(Arc::new(admission.reserve(1).unwrap())).unwrap());
        let (ready, readiness) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (finished, completion) = mpsc::channel();
        executor
            .dispatch(
                Lane::Ordinary,
                Box::new(move || {
                    ready.send(()).unwrap();
                    blocked.recv().unwrap();
                    finished.send(()).unwrap();
                }),
            )
            .unwrap();
        readiness.recv_timeout(Duration::from_secs(10)).unwrap();
        let (start, gate) = mpsc::channel();
        let (done, response) = mpsc::channel();
        let last = executor.clone();
        executor
            .dispatch(
                Lane::Urgent,
                Box::new(move || {
                    gate.recv().unwrap();
                    drop(last);
                    done.send(()).unwrap();
                }),
            )
            .unwrap();
        drop(executor);
        start.send(()).unwrap();
        response.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(admission.reserve(1).is_err());
        release.send(()).unwrap();
        completion.recv_timeout(Duration::from_secs(10)).unwrap();
        let started = std::time::Instant::now();
        loop {
            if let Ok(permit) = admission.reserve(1) {
                drop(permit);
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "resident lease did not release"
            );
            std::thread::yield_now();
        }
    }
}
