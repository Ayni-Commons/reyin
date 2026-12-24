//! The in-process batch engine of the editor: one long-lived [`Manager`] and its
//! [`BlockingBatchService`], built when the first call needs them and shut down when the host goes.
//!
//! **Where it runs.** The engine runs in the editor's process on the
//! platform's data directory ([`super::control::data_dir`]), because a batch the person starts must
//! be started by the person's own program (BAT-78): the background service only starts unattended
//! batches. A manager takes `<data dir>/manager.lock` exclusively, so while the background service
//! (`reyind`) runs, the editor cannot build its own: the call then fails with `Busy` and the code
//! `data_dir_locked`, and the screen says that the background service holds the data folder and offers
//! "Check again". The Print tab is not affected: it builds a scratch manager per call, as before.
//!
//! The engine is built lazily (the editor starts without touching the data directory) and **let go
//! of as soon as nothing needs it**: leaving step 4, a new file, or the end of the batch workspace
//! shuts the manager and its service down, which frees the data directory's lock for the background
//! service (`PreviewHost::leave`). A failed build is not remembered: the next call tries again. A
//! batch that has not finished pins the engine: [`Engine::release_if_idle`] then keeps it
//! up, and the engine goes when the application ends or after the last batch finished. Building waits up to two seconds for the
//! lock and runs on a blocking thread, never on the UI thread. Starting the batch service runs the
//! journal's recovery and the retention prune on the data folder each time the engine is built
//! (recorded in BA-23).

use super::control::data_dir;
use reyin::batch::PackSettings;
use reyin::batch::Settings;
use reyin::blocking::{BlockingBatchService, BlockingPackService, Manager};
use reyin::{Drivers, ErrorCode, ManagerBuilder};
use reyin_editor_core::screens::batch::preview_step::CODE_DATA_DIR_LOCKED;
use reyin_editor_core::screens::{ApiError, ApiErrorKind};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

/// How the manager is made on a data directory: its drivers and transports. The real one gives
/// every driver and the USB and network transports (Bluetooth asks the person for permission and
/// is left to the Print tab); tests give the simulator.
pub type MakeBuilder = Rc<dyn Fn(PathBuf) -> ManagerBuilder>;

/// The manager and the service built on it. Shared with the blocking threads that call it.
pub struct Running {
    manager: Manager,
    service: BlockingBatchService,
    /// The pack service and the queue, built when the first pack call needs them: one
    /// per manager, on the same journal as the batch service.
    packs: std::sync::Mutex<Option<Arc<BlockingPackService>>>,
    /// Where the queue keeps picture items without a secret, so they survive a restart
    /// (`picture-queue` in the data directory). A picture with a secret stays in memory.
    picture_store: Option<PathBuf>,
}

/// The folder of the data directory where the queue keeps its non-secret pictures.
pub const PICTURE_STORE_DIR: &str = "picture-queue";

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Running")
    }
}

impl Running {
    /// The manager (printers, discovery).
    #[must_use]
    pub fn manager(&self) -> &Manager {
        &self.manager
    }

    /// The batch service.
    #[must_use]
    pub fn service(&self) -> &BlockingBatchService {
        &self.service
    }

    /// The pack service and the queue, started on the first call (it recovers the journal's pack
    /// runs and queue items, paused: a restart is never a resume).
    ///
    /// # Errors
    /// The service could not start.
    pub fn packs(&self) -> Result<Arc<BlockingPackService>, ApiError> {
        let mut slot = self
            .packs
            .lock()
            .map_err(|_| ApiError::new(ApiErrorKind::Unavailable))?;
        if let Some(service) = slot.as_ref() {
            return Ok(Arc::clone(service));
        }
        let service = Arc::new(
            self.manager
                .pack_service({
                    let mut settings = PackSettings::default();
                    settings.picture_store.clone_from(&self.picture_store);
                    settings
                })
                .map_err(|_| ApiError::new(ApiErrorKind::Unavailable))?,
        );
        *slot = Some(Arc::clone(&service));
        Ok(service)
    }

    /// Stop the pack service if it was started (running pack runs are left paused).
    fn shutdown_packs(&self) {
        if let Ok(mut slot) = self.packs.lock()
            && let Some(service) = slot.take()
        {
            let _ = service.shutdown();
        }
    }
}

/// The engine of the host.
pub struct Engine {
    data_dir: Option<PathBuf>,
    make: MakeBuilder,
    running: RefCell<Option<Arc<Running>>>,
    /// Held while a build runs, so two first calls build one engine, not two.
    building: tokio::sync::Mutex<()>,
    /// Counts the shutdowns. A build that ends after one was asked for is not kept: leaving step 4
    /// while the engine is still being built must not leave it (and the lock) up.
    released: std::cell::Cell<u64>,
    /// How many batches of this engine have not finished: while any has not, the engine stays up
    /// (a batch that is printing must not lose its manager when step 4 is left).
    pins: std::cell::Cell<usize>,
    /// How many times a caller was handed the engine.
    uses: std::cell::Cell<u64>,
}

/// The builder of this build: every driver, USB and network.
fn real_builder(dir: PathBuf) -> ManagerBuilder {
    let mut builder = reyin::Manager::builder().data_dir(dir);
    for driver in Drivers::all() {
        builder = builder.driver(driver);
    }
    // Bluetooth asks the person for permission the first time: left to the Print tab.
    for transport in reyin::Transports::all() {
        if matches!(
            transport.kind(),
            reyin::TransportKind::Usb | reyin::TransportKind::Tcp
        ) {
            builder = builder.transport(transport);
        }
    }
    builder
}

/// A build error as the screens get it. The data directory lock is the one error that is not a
/// fault: another Reyin program holds it, and the person can wait or stop it.
fn map_build_error(error: &reyin::Error) -> ApiError {
    if error.code == ErrorCode::EJournal && error.message.contains("another reyin manager") {
        return ApiError::new(ApiErrorKind::Busy).with_code(CODE_DATA_DIR_LOCKED);
    }
    ApiError::new(ApiErrorKind::Unavailable)
}

impl Engine {
    /// The engine of this build, on the platform's data directory.
    #[must_use]
    pub fn native() -> Self {
        Self::with(data_dir(), Rc::new(real_builder))
    }

    /// An engine on its own data directory and builder (tests). `None` is a platform with no
    /// data directory: the engine is unavailable.
    #[must_use]
    pub fn with(data_dir: Option<PathBuf>, make: MakeBuilder) -> Self {
        Self {
            data_dir,
            make,
            running: RefCell::new(None),
            building: tokio::sync::Mutex::new(()),
            released: std::cell::Cell::new(0),
            pins: std::cell::Cell::new(0),
            uses: std::cell::Cell::new(0),
        }
    }

    /// The data directory the engine runs on, if the platform has one.
    #[must_use]
    pub fn data_dir(&self) -> Option<&std::path::Path> {
        self.data_dir.as_deref()
    }

    /// Whether an engine ever ran on the data directory: without a journal there is nothing to
    /// recover.
    #[must_use]
    pub fn has_journal(&self) -> bool {
        self.data_dir
            .as_ref()
            .is_some_and(|dir| dir.join("journal.sqlite").exists())
    }

    /// How many times a caller was handed the engine. A caller that built it only to look can
    /// tell whether anyone else took it meanwhile.
    #[must_use]
    pub fn uses(&self) -> u64 {
        self.uses.get()
    }

    /// A batch of this engine is not finished: [`Engine::release_if_idle`] keeps the engine up.
    pub fn pin(&self) {
        self.pins.set(self.pins.get() + 1);
    }

    /// A pinned batch finished (or was lost).
    pub fn unpin(&self) {
        self.pins.set(self.pins.get().saturating_sub(1));
    }

    /// How many unfinished batches hold the engine up.
    #[must_use]
    pub fn pinned(&self) -> usize {
        self.pins.get()
    }

    /// Let go of the engine and the data folder's lock, unless an unfinished batch holds it up. A
    /// batch that is printing keeps its manager; it is let go of by [`Engine::shutdown`] when the
    /// application ends (which pauses running batches) or after the last batch finished.
    pub fn release_if_idle(&self) {
        if self.pins.get() == 0 {
            self.shutdown();
        }
    }

    /// Whether the engine is built (not before the first call needs it).
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running.borrow().is_some()
    }

    /// The running engine, building it first when this is the first call.
    ///
    /// # Errors
    /// `Busy` with the code `data_dir_locked` when another Reyin program holds the data directory;
    /// `Unavailable` when there is no data directory or the engine cannot start.
    pub async fn get(&self) -> Result<Arc<Running>, ApiError> {
        if let Some(running) = self.running.borrow().clone() {
            self.uses.set(self.uses.get() + 1);
            return Ok(running);
        }
        let _build = self.building.lock().await;
        if let Some(running) = self.running.borrow().clone() {
            self.uses.set(self.uses.get() + 1);
            return Ok(running);
        }
        let dir = self
            .data_dir
            .clone()
            .ok_or_else(|| ApiError::new(ApiErrorKind::Unavailable))?;
        let store = dir.join(PICTURE_STORE_DIR);
        let builder = (self.make)(dir);
        let asked_at = self.released.get();
        let built = tokio::task::spawn_blocking(move || {
            let manager = Manager::from_builder(builder)?;
            match manager.batch_service(Settings::default()) {
                Ok(service) => Ok(Running {
                    manager,
                    service,
                    packs: std::sync::Mutex::new(None),
                    picture_store: Some(store),
                }),
                Err(e) => {
                    let _ = manager.shutdown();
                    Err(e)
                }
            }
        })
        .await
        .map_err(|_| ApiError::new(ApiErrorKind::Unavailable))?
        .map_err(|e| map_build_error(&e))?;
        let running = Arc::new(built);
        if self.released.get() != asked_at {
            // Released while it was being built: let go of it at once.
            running.shutdown_packs();
            let _ = running.service.shutdown();
            let _ = running.manager.shutdown();
            return Err(ApiError::new(ApiErrorKind::Unavailable));
        }
        *self.running.borrow_mut() = Some(Arc::clone(&running));
        self.uses.set(self.uses.get() + 1);
        Ok(running)
    }

    /// Stop the service and the manager and let go of the data directory. Safe twice, and safe
    /// before the first call.
    pub fn shutdown(&self) {
        self.released.set(self.released.get() + 1);
        if let Some(running) = self.running.borrow_mut().take() {
            running.shutdown_packs();
            let _ = running.service.shutdown();
            let _ = running.manager.shutdown();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// A builder with every driver and no transport (tests of other host files).
#[cfg(test)]
pub(crate) fn quiet_builder_for_tests() -> MakeBuilder {
    tests::quiet_builder()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;

    fn run<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    /// A builder with every driver and no transport: nothing touches a device.
    pub(crate) fn quiet_builder() -> MakeBuilder {
        Rc::new(|dir| {
            let mut builder = reyin::Manager::builder().data_dir(dir);
            for driver in Drivers::all() {
                builder = builder.driver(driver);
            }
            builder
        })
    }

    #[test]
    fn engine_starts_lazily_and_shuts_down() {
        let dir = tempfile::tempdir().expect("dir");
        let engine = Engine::with(Some(dir.path().to_owned()), quiet_builder());
        // Nothing is built, and the data directory has no lock file, before the first call.
        assert!(!engine.is_running());
        assert!(!dir.path().join("manager.lock").exists());
        assert!(!engine.has_journal());
        let first = run(engine.get()).expect("starts");
        assert!(engine.is_running());
        assert!(dir.path().join("manager.lock").exists());
        assert!(engine.has_journal());
        // The second call is the same engine.
        let second = run(engine.get()).expect("same");
        assert!(Arc::ptr_eq(&first, &second));
        drop((first, second));
        engine.shutdown();
        assert!(!engine.is_running());
        // The directory is free again: another manager can take it, and shutdown is safe twice.
        engine.shutdown();
        let again = Manager::from_builder(quiet_builder()(dir.path().to_owned()));
        assert!(again.is_ok(), "the lock was released");
        let _ = again.map(|m| m.shutdown());
    }

    #[test]
    fn a_held_lock_maps_to_data_dir_locked() {
        let dir = tempfile::tempdir().expect("dir");
        // Another manager, as the background service would be, holds the directory.
        let other = Manager::from_builder(quiet_builder()(dir.path().to_owned())).expect("first");
        let engine = Engine::with(Some(dir.path().to_owned()), quiet_builder());
        let error = run(engine.get()).expect_err("refused");
        assert_eq!(error.kind, ApiErrorKind::Busy);
        assert_eq!(error.code, Some(CODE_DATA_DIR_LOCKED));
        // The refusal is not remembered, and it names nothing of the other program.
        assert!(!engine.is_running());
        assert!(!format!("{error:?}").contains(dir.path().to_str().expect("utf8")));
        // When the other one lets go, the next call works ("Check again").
        other.shutdown().expect("shutdown");
        drop(other);
        assert!(run(engine.get()).is_ok());
        engine.shutdown();
    }

    #[test]
    fn no_data_directory_is_unavailable_not_locked() {
        let engine = Engine::with(None, quiet_builder());
        let error = run(engine.get()).expect_err("refused");
        assert_eq!(error.kind, ApiErrorKind::Unavailable);
        assert_eq!(error.code, None);
    }
}
