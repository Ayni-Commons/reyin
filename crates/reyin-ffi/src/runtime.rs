//! Owned facade and explicit external cleanup; public tokens are managed separately.
#![forbid(unsafe_code)]
use crate::{
    budget::{Budget, Counter, Reservation, global_bytes},
    callback,
    executor::{Executor, Lane},
    status,
};
use reyin_model::{Error, ErrorCode};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
type Outcome = Result<(), (ErrorCode, String, bool)>;
#[cfg(feature = "host-ble")]
type BridgeHandle = Arc<crate::host_bridge::Bridge>;
#[cfg(not(feature = "host-ble"))]
type BridgeHandle = ();
pub(crate) struct Manager {
    pub(crate) engine: reyin::blocking::Manager,
    executor: Executor,
    pub(crate) bytes: Budget,
    closing: Arc<AtomicBool>,
    subscriptions: Budget,
    outcome: Mutex<Option<Outcome>>,
    bridge: Option<BridgeHandle>,
    _resident: Arc<Reservation>,
}
fn resident_admission() -> &'static Budget {
    static ADMISSION: OnceLock<Budget> = OnceLock::new();
    ADMISSION.get_or_init(|| Budget::new(Counter::new(16), 16))
}
fn internal(message: &str) -> Error {
    Error::new(ErrorCode::EInternal, message)
}
fn restore(outcome: &Outcome) -> Result<(), Error> {
    outcome
        .as_ref()
        .map(|_| ())
        .map_err(|(code, message, retryable)| {
            let mut error = Error::new(*code, message.clone());
            error.retryable = *retryable;
            error
        })
}
impl Manager {
    pub(crate) fn from_builder(builder: reyin::ManagerBuilder) -> Result<Arc<Self>, Error> {
        Self::with_admission_and_bridge(builder, resident_admission(), None)
    }
    #[cfg(feature = "host-ble")]
    pub(crate) fn from_builder_with_bridge(
        builder: reyin::ManagerBuilder,
        bridge: Arc<crate::host_bridge::Bridge>,
    ) -> Result<Arc<Self>, Error> {
        Self::with_admission_and_bridge(builder, resident_admission(), Some(bridge))
    }
    fn with_admission(
        builder: reyin::ManagerBuilder,
        admission: &Budget,
    ) -> Result<Arc<Self>, Error> {
        Self::with_admission_and_bridge(builder, admission, None)
    }
    fn with_admission_and_bridge(
        builder: reyin::ManagerBuilder,
        admission: &Budget,
        bridge: Option<BridgeHandle>,
    ) -> Result<Arc<Self>, Error> {
        // Held before construction, after public invalidation, and through cleanup.
        let resident = Arc::new(admission.reserve(1).map_err(|_| {
            Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI resident-manager admission is full",
            )
        })?);
        let engine = reyin::blocking::Manager::from_builder(builder)?;
        let executor = Executor::with_resident(resident.clone())?;
        Ok(Arc::new(Self {
            engine,
            executor,
            bytes: Budget::new(global_bytes(), 128 * 1024 * 1024),
            closing: Arc::new(AtomicBool::new(false)),
            subscriptions: {
                static GLOBAL: OnceLock<Arc<Counter>> = OnceLock::new();
                Budget::new(GLOBAL.get_or_init(|| Counter::new(64)).clone(), 8)
            },
            outcome: Mutex::new(None),
            bridge,
            _resident: resident,
        }))
    }
    pub(crate) fn subscription_permit(&self) -> Result<Arc<Reservation>, Error> {
        self.ensure_open()?;
        self.subscriptions.reserve(1).map(Arc::new).map_err(|_| {
            Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI subscription admission is full",
            )
        })
    }
    pub(crate) fn closing(&self) -> Arc<AtomicBool> {
        self.closing.clone()
    }
    #[cfg(feature = "host-ble")]
    pub(crate) fn host_bridge(&self) -> Option<Arc<crate::host_bridge::Bridge>> {
        self.bridge.clone()
    }
    pub(crate) fn resident(&self) -> Arc<Reservation> {
        self._resident.clone()
    }
    pub(crate) fn ensure_open(&self) -> Result<(), Error> {
        if self.closing.load(Ordering::Acquire) {
            Err(internal("FFI manager is closing"))
        } else {
            Ok(())
        }
    }
    pub(crate) fn dispatch(
        &self,
        lane: Lane,
        task: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<(), Error> {
        self.ensure_open()?;
        self.executor.dispatch(lane, task)
    }
    /// Call before public token invalidation as well as before blocking cleanup.
    pub(crate) fn can_close(&self) -> Result<(), Error> {
        if callback::active() || self.executor.is_worker() {
            Err(Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI callback or operation worker cannot perform quiescent cleanup",
            ))
        } else {
            Ok(())
        }
    }
    /// Always release core waits BEFORE executor joins, including error/panic paths.
    /// The outcome lock makes concurrent callers wait for the same complete cleanup.
    pub(crate) fn close(&self) -> Result<(), Error> {
        self.can_close()?;
        let mut outcome = self
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(outcome) = outcome.as_ref() {
            return restore(outcome);
        }
        self.closing.store(true, Ordering::Release);
        #[cfg(feature = "host-ble")]
        if let Some(bridge) = &self.bridge {
            bridge.begin_close();
        }
        let engine = status::contain(|| self.engine.shutdown())
            .unwrap_or_else(|_| Err(internal("FFI core shutdown panicked")));
        // This must execute even when the preceding step failed or panicked.
        let executor = status::contain(|| self.executor.stop())
            .unwrap_or_else(|_| Err(internal("FFI executor shutdown panicked")));
        #[cfg(feature = "host-ble")]
        let bridge = self.bridge.as_ref().map(|bridge| {
            status::contain(|| bridge.finish_close())
                .map_err(|_| internal("FFI host bridge shutdown panicked"))
        });
        #[cfg(feature = "host-ble")]
        let result = engine
            .and(executor)
            .and(bridge.unwrap_or(Ok(())))
            .map_err(|error| (error.code, error.message, error.retryable));
        #[cfg(not(feature = "host-ble"))]
        let result = engine
            .and(executor)
            .map_err(|error| (error.code, error.message, error.retryable));
        let returned = restore(&result);
        *outcome = Some(result);
        returned
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
#[cfg(all(test, feature = "sim"))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use reyin::sim::{Emulator, Fault, SimDevice, SimProvider};
    use reyin::{Document, DocumentFormat, Event, MediaSize, PrintOptions, Um};
    use std::{sync::mpsc, time::Duration};
    fn builder(path: &std::path::Path, faults: Vec<Fault>) -> (reyin::ManagerBuilder, SimDevice) {
        let device =
            SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "ffi-runtime").with_faults(faults);
        let provider = SimProvider::new();
        provider.add(device.clone());
        let mut builder = reyin::Manager::builder()
            .data_dir(path)
            .transport(Arc::new(provider));
        for driver in reyin::Drivers::all() {
            builder = builder.driver(driver);
        }
        (builder, device)
    }
    fn submit(state: &Manager, copies: u32) -> reyin::JobId {
        let printer = state
            .engine
            .discover(Duration::from_millis(10))
            .unwrap()
            .remove(0);
        state
            .engine
            .printer(&printer.id)
            .unwrap()
            .submit(
                Document::Bytes {
                    format: DocumentFormat::Png,
                    data: reyin_fixtures::input("gradient_400x300.png").into(),
                },
                PrintOptions {
                    copies: Some(copies),
                    media_size: Some(MediaSize {
                        width: Um::from_mm(20),
                        length: Some(Um::from_mm(10)),
                    }),
                    ..Default::default()
                },
            )
            .unwrap()
    }
    #[test]
    fn printing_and_close_preserve_owned_runtime_and_closed_admission() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, device) = builder(dir.path(), vec![]);
        let state = Manager::from_builder(builder).unwrap();
        let job = submit(&state, 1);
        assert_eq!(
            state.engine.job_wait(&job).unwrap().state,
            reyin::JobState::Completed
        );
        assert_eq!(device.printed().len(), 1);
        state.close().unwrap();
        state.close().unwrap();
        assert!(state.ensure_open().is_err());
        assert!(state.dispatch(Lane::Ordinary, Box::new(|| {})).is_err());
    }
    #[test]
    fn residency_is_retained_after_close_until_ownership_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let admission = Budget::new(Counter::new(1), 1);
        let (first, _) = builder(&dir.path().join("first"), vec![]);
        let state = Manager::with_admission(first, &admission).unwrap();
        state.close().unwrap();
        let (second, _) = builder(&dir.path().join("second"), vec![]);
        assert!(
            matches!(Manager::with_admission(second, &admission), Err(error) if error.code == ErrorCode::ETransportBusy)
        );
        drop(state);
        let (second, _) = builder(&dir.path().join("second"), vec![]);
        Manager::with_admission(second, &admission)
            .unwrap()
            .close()
            .unwrap();
    }
    #[test]
    fn callback_and_self_worker_close_reject_before_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, _) = builder(dir.path(), vec![]);
        let state = Manager::from_builder(builder).unwrap();
        assert_eq!(
            callback::invoke(|| state.close().unwrap_err().code),
            ErrorCode::ETransportBusy
        );
        state.ensure_open().unwrap();
        let worker = state.clone();
        let (result, response) = mpsc::channel();
        state
            .dispatch(
                Lane::Urgent,
                Box::new(move || {
                    result.send(worker.close().unwrap_err().code).unwrap();
                }),
            )
            .unwrap();
        assert_eq!(
            response.recv_timeout(Duration::from_secs(10)).unwrap(),
            ErrorCode::ETransportBusy
        );
        state.ensure_open().unwrap();
        state.close().unwrap();
    }
    #[test]
    fn cleanup_releases_waiters_before_joining_executor_threads() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, _) = builder(dir.path(), vec![Fault::PaperOutAfterLabels(1)]);
        let state = Manager::from_builder(builder).unwrap();
        let events = state.engine.events().unwrap();
        let job = submit(&state, 3);
        loop {
            if matches!(
                events.recv_timeout(Duration::from_secs(10)).unwrap(),
                Event::JobPaused { .. }
            ) {
                break;
            }
        }
        let worker = state.clone();
        let (ready, readiness) = mpsc::channel();
        let (result, response) = mpsc::channel();
        state
            .dispatch(
                Lane::Ordinary,
                Box::new(move || {
                    ready.send(()).unwrap();
                    result.send(worker.engine.job_wait(&job)).unwrap();
                }),
            )
            .unwrap();
        readiness.recv_timeout(Duration::from_secs(10)).unwrap();
        let closer = state.clone();
        let (finished, completion) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let result = closer.close();
            finished.send(result).unwrap();
        });
        let outcome = completion.recv_timeout(Duration::from_secs(10));
        if outcome.is_err() {
            let _ = state.engine.job_cancel(&job);
        }
        outcome.unwrap().unwrap();
        thread.join().unwrap();
        assert!(
            response
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .is_err()
        );
    }
    #[test]
    fn resident_admission_covers_defensively_detached_sibling_work() {
        let dir = tempfile::tempdir().unwrap();
        let admission = Budget::new(Counter::new(1), 1);
        let (builder, _) = builder(dir.path(), vec![]);
        let state = Manager::with_admission(builder, &admission).unwrap();
        let weak = Arc::downgrade(&state);
        let (ready, readiness) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (done, completion) = mpsc::channel();
        state
            .dispatch(
                Lane::Ordinary,
                Box::new(move || {
                    ready.send(()).unwrap();
                    blocked.recv().unwrap();
                    done.send(()).unwrap();
                }),
            )
            .unwrap();
        readiness.recv_timeout(Duration::from_secs(10)).unwrap();
        let (start, gate) = mpsc::channel();
        let (dropped, destruction) = mpsc::channel();
        let last = state.clone();
        state
            .dispatch(
                Lane::Urgent,
                Box::new(move || {
                    gate.recv().unwrap();
                    drop(last);
                    dropped.send(()).unwrap();
                }),
            )
            .unwrap();
        drop(state);
        start.send(()).unwrap();
        destruction.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(weak.upgrade().is_none());
        let denied = admission.reserve(1).is_err();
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
                "resident admission did not release"
            );
            std::thread::yield_now();
        }
        assert!(
            denied,
            "resident admission escaped while sibling work remained blocked"
        );
    }
}
