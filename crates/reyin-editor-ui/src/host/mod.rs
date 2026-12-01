//! The desktop host: the real `BatchApi` and
//! `AutomationApi`, and the only code that holds
//! authority (feature `native-api`; no webview code here, so it builds and tests headless).
//!
//! Page script can fire any click handler and send the host messages (the webview's IPC takes
//! `user_event` and `browser_open`), so **a click is not proof of a person** and nothing the
//! page can reach holds a credential. The rules, each enforced by a test in `tests/`:
//!
//! * [`control`] is the only file that names the control client, its token or `Need` (test
//!   `token_isolation::control_types_stay_in_host`). The token never leaves it: the screens see
//!   [`ApiInfo`](reyin_editor_core::screens::ApiInfo) and
//!   [`ApiError`](reyin_editor_core::screens::ApiError) only.
//! * [`origin`] is the one place that builds a person's start of a batch and the confirmation
//!   of a confirmed control call; both need the answer of a native dialog, which only
//!   [`confirm`] can make, and only from an operating-system dialog the page cannot click
//!   (test `mint_points::one_site_for_confirmation_and_person_start`).
//! * [`pick`] is the only place a data file becomes readable: it makes the
//!   [`FileHandle`](reyin_editor_core::screens::FileHandle) of a file the person chose in the
//!   native open dialog. A dropped path is only a hint for that dialog; the page can replay a drop
//!   for any path, so nothing is ever read from one (test `dropped_path_is_only_a_dialog_hint`).
//! * [`data`] reads the picked file, holds one table and pages its rows; [`templates`] ranks the
//!   editor library's templates against it and reads the saved mappings (read only).
//! * [`mapping`] proposes and edits the mapping of step 3, keeps it, and saves and reads the saved
//!   mappings (the folder `mapping-presets`). `exposure` is the one file that reads what a column of
//!   the table says (cells, samples, kinds, lengths, headers, the engine's typing): while a secret
//!   variable reads a column it answers with the mask or a neutral value, and every other file of
//!   this folder asks it (test `exposure::scan_tests::only_the_gate_reads_a_column`).
//! * [`engine`] is the editor's own batch engine: one long-lived manager and batch service on the
//!   platform's data directory, built when first needed, with a "locked" answer while the background
//!   service holds the directory (decision D2). [`preview`] plans a batch on it under the
//!   unattended origin and holds the rows of the plan; the gate reads the values of those rows too.
//! * [`batch`] composes them as the in-process batch engine. Step 5: `start` makes the whole
//!   start of a person's batch (native window, a second plan under the person's origin through
//!   [`origin::start_batch`], the comparison with the preview, a key that makes a second press return
//!   the batch that exists); [`run`] reads and controls the batches (this engine's, and the background
//!   service's through `control/batch.rs`), and asks the native window before the two calls that can print
//!   a label twice or start a flow's batch.
//! * [`control`] has one file per area of the Automations workspace (`control/hub.rs` for the hub)
//!   behind `control/session.rs`, the only place that calls the daemon.

pub mod batch;
#[cfg(test)]
mod capture_tests;
pub mod choices;
pub mod confirm;
pub mod control;
pub mod data;
mod drawing;
pub mod engine;
mod exposure;
#[cfg(test)]
mod invariant_tests;
pub mod mapping;
#[cfg(test)]
mod mapping_tests;
pub mod origin;
pub mod pack;
#[cfg(test)]
mod pack_drawing_tests;
mod pack_library;
#[cfg(test)]
mod pack_library_tests;
#[cfg(test)]
mod pack_tests;
pub mod pick;
#[cfg(test)]
mod picture_queue_tests;
pub mod preview;
#[cfg(test)]
mod preview_tests;
pub mod queue;
#[cfg(test)]
mod queue_tests;
pub mod run;
mod safe_file;
mod start;
pub mod templates;

use reyin_editor_core::screens::pack::library::PackLibraryApi;
use reyin_editor_core::screens::{AutomationApi, BatchApi, PackApi, QueueApi};
use std::cell::RefCell;
use std::rc::Rc;

/// What the desktop `main` installs for the screens to use.
#[derive(Clone)]
pub struct Host {
    /// The in-process batch engine.
    pub batch: Rc<dyn BatchApi>,
    /// The daemon's control API.
    pub automation: Rc<dyn AutomationApi>,
}

/// The label pack flow and the print queue: the same adapter as the batch engine in the
/// real host. Kept beside [`Host`] rather than in it, so a host built without them is unchanged.
#[derive(Clone)]
pub struct PackHostApis {
    /// The label pack flow.
    pub pack: Rc<dyn PackApi>,
    /// The print queue.
    pub queue: Rc<dyn QueueApi>,
    /// Make, edit, import, export, save and delete packs.
    pub library: Rc<dyn PackLibraryApi>,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    static PACKS: RefCell<Option<PackHostApis>> = const { RefCell::new(None) };
}

/// Install the pack flow and the queue for this (UI) thread. [`Host::native`] does it for the real
/// adapters; tests install fakes.
pub fn install_packs(apis: PackHostApis) {
    PACKS.with(|p| *p.borrow_mut() = Some(apis));
}

/// The installed pack flow and queue, if any.
#[must_use]
pub fn installed_packs() -> Option<PackHostApis> {
    PACKS.with(|p| p.borrow().clone())
}

/// Install the host for this (UI) thread. The desktop `main` calls it once; tests install
/// fakes. Without a host the screens stay in the state of the web build.
pub fn install(host: Host) {
    HOST.with(|h| *h.borrow_mut() = Some(host));
}

/// Remove the host (tests).
pub fn uninstall() {
    HOST.with(|h| *h.borrow_mut() = None);
    PACKS.with(|p| *p.borrow_mut() = None);
}

/// The installed host, if any.
#[must_use]
pub fn installed() -> Option<Host> {
    HOST.with(|h| h.borrow().clone())
}

/// The port the real adapters ask: the operating system's message box in a desktop build, and one
/// that never answers (so nothing that needs a person is sent) in a build without it. **It is
/// always behind the host's shared gate** ([`confirm::shared_gate`]): one window at a time and a
/// wait after each closes, for every kind of confirmation and, through [`pick::default_picker`],
/// for the file dialogs too. Every adapter takes its port from here (test
/// `the_hosts_port_and_pickers_go_through_one_gate`).
pub(crate) fn port() -> Rc<dyn confirm::ConfirmPort> {
    #[cfg(feature = "desktop")]
    let inner: Rc<dyn confirm::ConfirmPort> = Rc::new(confirm::NativeDialogPort);
    #[cfg(not(feature = "desktop"))]
    let inner: Rc<dyn confirm::ConfirmPort> = Rc::new(confirm::NoDialogPort);
    confirm::gated(inner)
}

#[cfg(test)]
mod gate_tests;

impl Host {
    /// Let go of what the host holds that another program needs: the batch engine and the data
    /// folder's lock. The engine is already let go of whenever step 4 is left, so this only matters
    /// for a plan that is still held when the application ends (the operating system frees the lock
    /// at process exit as well).
    pub fn shutdown(&self) {
        self.batch.shutdown();
    }

    /// The real adapters: the local batch engine and the control client of the platform's
    /// data directory.
    #[must_use]
    pub fn native() -> Self {
        let automation = Rc::new(control::ControlAutomationApi::from_environment(port()));
        let mut local = batch::LocalBatchApi::new();
        // The batches a flow made are the background service's: looked at over the same control
        // connection as the Automations screens.
        local.set_ports(port(), run::default_saver(), automation.batches());
        let local = Rc::new(local);
        install_packs(PackHostApis {
            pack: local.clone(),
            queue: local.clone(),
            library: local.clone(),
        });
        Self {
            batch: local,
            automation,
        }
    }
}
