//! Activation-gated event workers with externally joined foreign invocations.
#![deny(unsafe_code)]
use crate::{budget::Reservation, callback, completion::Invocation, status};
use reyin_model::{Error, ErrorCode, event::Event};
use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::RecvTimeoutError,
    },
    thread::{self, JoinHandle, ThreadId},
    time::Duration,
};
pub(crate) trait Source: Send + 'static {
    fn next(&mut self, timeout: Duration) -> Result<Event, RecvTimeoutError>;
}
impl Source for std::sync::mpsc::Receiver<Event> {
    fn next(&mut self, timeout: Duration) -> Result<Event, RecvTimeoutError> {
        self.recv_timeout(timeout)
    }
}
#[cfg(feature = "runtime")]
impl Source for reyin::blocking::EventReceiver {
    fn next(&mut self, timeout: Duration) -> Result<Event, RecvTimeoutError> {
        self.recv_timeout(timeout)
    }
}
struct Control {
    active: Mutex<bool>,
    changed: Condvar,
    stop: AtomicBool,
}
struct Joined {
    handle: Option<JoinHandle<()>>,
    failed: Option<bool>,
}
pub(crate) struct Worker {
    control: Arc<Control>,
    closing: Arc<AtomicBool>,
    id: ThreadId,
    joined: Mutex<Joined>,
    // A closed subscription retains its handle/count until unsubscribe/free.
    _quota: Arc<Reservation>,
}
fn internal() -> Error {
    Error::new(ErrorCode::EInternal, "FFI subscription worker failed")
}
fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
impl Worker {
    pub(crate) fn start(
        source: Box<dyn Source>,
        invocation: Invocation,
        closing: Arc<AtomicBool>,
        resident: Arc<Reservation>,
        quota: Arc<Reservation>,
    ) -> Result<Self, Error> {
        let control = Arc::new(Control {
            active: Mutex::new(false),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let owned = control.clone();
        let close = closing.clone();
        let retained = quota.clone();
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let handle = thread::Builder::new()
            .name("reyin-ffi-events".into())
            .spawn(move || {
                callback::invoke(move || {
                    // Last to drop: residency/count cover source cancellation and callbacks.
                    let _resident = resident;
                    let _quota = retained;
                    let mut source = source;
                    let mut invocation = invocation;
                    let mut active = lock(&owned.active);
                    let _ = ready.send(());
                    while !*active && !owned.stop.load(Ordering::Acquire) {
                        active = owned
                            .changed
                            .wait(active)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    drop(active);
                    while !owned.stop.load(Ordering::Acquire) && !close.load(Ordering::Acquire) {
                        let event = status::contain(|| source.next(Duration::from_millis(10)));
                        if owned.stop.load(Ordering::Acquire) || close.load(Ordering::Acquire) {
                            break;
                        }
                        match event {
                            Ok(Ok(event)) => {
                                if invocation.run(|out| out.write(&event)) != 0 {
                                    break;
                                }
                            }
                            Ok(Err(RecvTimeoutError::Timeout)) => {}
                            Ok(Err(RecvTimeoutError::Disconnected)) => {
                                invocation.run(|_| {
                                    Err(Error::retryable(
                                        ErrorCode::ETransportBusy,
                                        "FFI event source closed or lagged",
                                    ))
                                });
                                break;
                            }
                            Err(()) => {
                                invocation.run(|_| Err(internal()));
                                break;
                            }
                        }
                    }
                })
            })
            .map_err(|_| {
                Error::retryable(
                    ErrorCode::ETransportBusy,
                    "FFI subscription thread admission failed",
                )
            })?;
        let id = handle.thread().id();
        if started.recv().is_err() {
            let _ = status::contain(|| {
                if let Err(payload) = handle.join() {
                    std::panic::resume_unwind(payload);
                }
            });
            return Err(internal());
        }
        Ok(Self {
            control,
            closing,
            id,
            joined: Mutex::new(Joined {
                handle: Some(handle),
                failed: None,
            }),
            _quota: quota,
        })
    }
    /// Only after successful registry publication. Stop/closing cannot be undone.
    pub(crate) fn activate(&self) -> Result<(), Error> {
        let mut active = lock(&self.control.active);
        if self.control.stop.load(Ordering::Acquire) || self.closing.load(Ordering::Acquire) {
            return Err(internal());
        }
        *active = true;
        self.control.changed.notify_all();
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn stopping(&self) -> bool {
        self.control.stop.load(Ordering::Acquire)
    }
    pub(crate) fn request_stop(&self) {
        // Use the waiter's mutex to prevent notification between check and wait.
        let _active = lock(&self.control.active);
        self.control.stop.store(true, Ordering::Release);
        self.control.changed.notify_all();
    }
    pub(crate) fn stop(&self) -> Result<(), Error> {
        if thread::current().id() == self.id {
            return Err(Error::retryable(
                ErrorCode::ETransportBusy,
                "subscription worker cannot join itself",
            ));
        }
        self.request_stop();
        let mut joined = lock(&self.joined);
        if let Some(failed) = joined.failed {
            return if failed { Err(internal()) } else { Ok(()) };
        }
        let failed = if let Some(handle) = joined.handle.take() {
            status::contain(|| {
                if let Err(payload) = handle.join() {
                    std::panic::resume_unwind(payload);
                }
            })
            .is_err()
        } else {
            false
        };
        joined.failed = Some(failed);
        if failed { Err(internal()) } else { Ok(()) }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if thread::current().id() == self.id {
            self.request_stop();
            // Defensive detach retains count/residency in the thread itself.
            drop(lock(&self.joined).handle.take());
        } else {
            let _ = self.stop();
        }
    }
}

#[cfg(test)]
#[allow(unsafe_code, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{
        budget::{Budget, Counter},
        types::ReyinCallback,
    };
    use std::{
        ffi::{CStr, c_char, c_void},
        sync::mpsc,
    };
    struct Sink {
        events: mpsc::Sender<(i32, String, bool)>,
        entered: mpsc::Sender<()>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }
    unsafe extern "C" fn record(user: *mut c_void, number: i32, json: *const c_char) {
        // SAFETY: Owner retains this Arc allocation until its worker has been stopped/joined.
        let sink = unsafe { &*user.cast::<Sink>() };
        let _ = sink.entered.send(());
        let (mutex, changed) = sink.gate.as_ref();
        let mut open = lock(mutex);
        while !*open {
            open = changed
                .wait(open)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        drop(open);
        status::clear();
        // SAFETY: invocation keeps borrowed JSON alive through return/reentry.
        let text = unsafe { CStr::from_ptr(json) }
            .to_string_lossy()
            .into_owned();
        let _ = sink.events.send((number, text, callback::active()));
    }
    struct Owner {
        worker: Arc<Worker>,
        sink: Arc<Sink>,
    }
    impl Drop for Owner {
        fn drop(&mut self) {
            let (mutex, changed) = self.sink.gate.as_ref();
            *lock(mutex) = true;
            changed.notify_all();
            let _ = self.worker.stop();
        }
    }
    fn budgets() -> (Budget, Budget, Budget) {
        (
            Budget::new(
                Counter::new(2 * crate::wire::MAX_JSON),
                2 * crate::wire::MAX_JSON,
            ),
            Budget::new(Counter::new(1), 1),
            Budget::new(Counter::new(1), 1),
        )
    }
    type Records = mpsc::Receiver<(i32, String, bool)>;
    fn owner(
        source: Box<dyn Source>,
        bytes: &Budget,
        resident: &Budget,
        count: &Budget,
        open: bool,
    ) -> (Owner, Records, mpsc::Receiver<()>) {
        let (events, received) = mpsc::channel();
        let (entered, started) = mpsc::channel();
        let sink = Arc::new(Sink {
            events,
            entered,
            gate: Arc::new((Mutex::new(open), Condvar::new())),
        });
        let user = Arc::as_ptr(&sink).cast_mut().cast();
        let function: ReyinCallback = Some(record);
        let invocation = Invocation::new(function, user, bytes).unwrap();
        let worker = Worker::start(
            source,
            invocation,
            Arc::new(AtomicBool::new(false)),
            Arc::new(resident.reserve(1).unwrap()),
            Arc::new(count.reserve(1).unwrap()),
        )
        .unwrap();
        (
            Owner {
                worker: Arc::new(worker),
                sink,
            },
            received,
            started,
        )
    }
    struct StopAttempt {
        handle: Option<JoinHandle<Result<(), Error>>>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }
    impl Drop for StopAttempt {
        fn drop(&mut self) {
            let (mutex, changed) = self.gate.as_ref();
            *lock(mutex) = true;
            changed.notify_all();
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }
    #[test]
    fn unpublished_worker_never_polls_or_calls_and_releases_all_admission() {
        struct Observed {
            input: mpsc::Receiver<Event>,
            polls: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl Source for Observed {
            fn next(&mut self, timeout: Duration) -> Result<Event, RecvTimeoutError> {
                self.polls.fetch_add(1, Ordering::SeqCst);
                self.input.recv_timeout(timeout)
            }
        }
        let (bytes, resident, count) = budgets();
        let (send, input) = mpsc::channel();
        send.send(Event::PrinterAdded {
            id: reyin_model::ids::PrinterId("fixture".into()),
        })
        .unwrap();
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (owner, received, _) = owner(
            Box::new(Observed {
                input,
                polls: polls.clone(),
            }),
            &bytes,
            &resident,
            &count,
            true,
        );
        drop(owner);
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(resident.reserve(1).is_ok());
        assert!(count.reserve(1).is_ok());
        assert!(bytes.reserve(2 * crate::wire::MAX_JSON).is_ok());
    }
    #[test]
    fn serial_events_and_one_terminal_lag_callback_use_reusable_owned_json() {
        let (bytes, resident, count) = budgets();
        let (send, input) = mpsc::channel();
        for id in ["one", "two"] {
            send.send(Event::PrinterAdded {
                id: reyin_model::ids::PrinterId(id.into()),
            })
            .unwrap();
        }
        drop(send);
        let (owner, received, _) = owner(Box::new(input), &bytes, &resident, &count, true);
        owner.worker.activate().unwrap();
        for name in ["one", "two"] {
            let (number, text, active) = received.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(number, 0);
            assert!(active);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&text).unwrap()["id"],
                name
            );
        }
        let (number, text, active) = received.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(number, 9);
        assert!(active);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap()["code"],
            "E_TRANSPORT_BUSY"
        );
        owner.worker.stop().unwrap();
        owner.worker.stop().unwrap();
        assert!(
            count.reserve(1).is_err(),
            "live closed handle still owns its count"
        );
        assert!(resident.reserve(1).is_ok());
        drop(owner);
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(count.reserve(1).is_ok());
    }
    #[test]
    fn stop_joins_a_foreign_invocation_before_releasing_residency() {
        let (bytes, resident, count) = budgets();
        let (send, input) = mpsc::channel();
        send.send(Event::PrinterAdded {
            id: reyin_model::ids::PrinterId("blocked".into()),
        })
        .unwrap();
        let (owner, received, entered) = owner(Box::new(input), &bytes, &resident, &count, false);
        owner.worker.activate().unwrap();
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(resident.reserve(1).is_err());
        let worker = owner.worker.clone();
        let (attempted, attempt) = mpsc::channel();
        let mut join = StopAttempt {
            handle: Some(thread::spawn(move || {
                let _ = attempted.send(());
                worker.stop()
            })),
            gate: owner.sink.gate.clone(),
        };
        attempt.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        let (mutex, changed) = owner.sink.gate.as_ref();
        *lock(mutex) = true;
        changed.notify_all();
        join.handle.take().unwrap().join().unwrap().unwrap();
        assert_eq!(received.recv_timeout(Duration::from_secs(5)).unwrap().0, 0);
        assert!(resident.reserve(1).is_ok());
        drop(owner);
        drop(send);
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }
    #[test]
    fn source_panic_destructor_keeps_cleanup_guard_and_completes_once() {
        struct Payload(Arc<AtomicBool>);
        impl Drop for Payload {
            fn drop(&mut self) {
                self.0.store(callback::active(), Ordering::SeqCst);
            }
        }
        struct Panics(Arc<AtomicBool>);
        impl Source for Panics {
            fn next(&mut self, _: Duration) -> Result<Event, RecvTimeoutError> {
                std::panic::panic_any(Payload(self.0.clone()));
            }
        }
        let (bytes, resident, count) = budgets();
        let active = Arc::new(AtomicBool::new(false));
        let (owner, received, _) = owner(
            Box::new(Panics(active.clone())),
            &bytes,
            &resident,
            &count,
            true,
        );
        owner.worker.activate().unwrap();
        assert_eq!(received.recv_timeout(Duration::from_secs(5)).unwrap().0, 23);
        owner.worker.stop().unwrap();
        assert!(active.load(Ordering::SeqCst));
        drop(owner);
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }
}
