//! The web (browser) build's print queue: one owner, one list (decision D2, packet P4).
//!
//! [`WebQueue`] in `reyin-editor-core` owns the queue and the contract; this module is its
//! browser side. The iOS app uses the same queue: its text is kept in a file in the app folder,
//! Print all and Continue ask in a native alert, and one editor instance owns the queue through
//! a lock file (see `mod owner`), so a second instance sends nothing.
//!
//! * **Storage** (Q2): the queue is kept in the browser's local storage as one text in the v2
//!   format. A v1 value (the old `print-queue`) is discarded with a notice, never guessed at.
//!   `crash_recovery` is declared: a reloaded queue comes back idle with its revision bumped, so
//!   an old token cannot release it (Q15). A copy in flight when the tab closes is ambiguous
//!   (it may already have printed), so the person is told to check the last label.
//! * **Sending** (Q9): one loop, here, sends one copy at a time through the existing WebUSB /
//!   print-server path ([`crate::print::send`]). The queue decides what may go out and with
//!   what adjustments ([`reyin_model::queue::PrintAdjust::resolve`], via
//!   [`PrinterRanges`] over the device profile); this module only carries the bytes.
//! * **Confirmation** (Q1, Q15): Print all and Continue ask the person in the browser's own
//!   `window.confirm`, built only from the queue's sanitised display data. The token carries
//!   the revision read **before** the window; if the queue changed meanwhile the release
//!   answers `Changed` and nothing is sent.
//! * **Capabilities** (Q11): pictures, per-printer pause, roll changes and crash recovery.
//!   Labels, packs, batches, secrets and native confirmation are declared missing and the
//!   drawer says so;
//!   a label with a Secret field is refused in [`WebQueueApi::queue_add_picture`] before it
//!   reaches the queue.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use dioxus::prelude::*;
use reyin_editor_core::queue::{PrinterRanges, QueueLoadError, WebCopy, WebQueue, WebStep};
use reyin_editor_core::screens::pack::api::PackRunRef;
use reyin_editor_core::screens::pack::send::{SendOptions, SendOutcome};
use reyin_editor_core::screens::queue::{
    GroupEntry, GroupStateView, GroupView, ItemStateView, PictureRequest, PrintScopeView,
    QueueItemRef, QueueItemView, QueueKindView, QueueLimitHit, QueueRelease, QueueTotals,
    QueueView, ShareView,
};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, DisplayText, Page, PageRequest, PrinterChoice, display_text,
};
use reyin_model::capabilities::IntRange;
use reyin_model::driver::Driver;
use reyin_model::ids::PrinterId;
use reyin_model::media::MediaSize;
use reyin_model::queue::{
    ConfirmationToken, GroupPause, GroupState, PictureJob, PrintAdjust, PrintScope, QueueItemId,
    QueueItemState, QueueRevision, ReleaseOutcome,
};
use reyin_model::units::{Dpi, Um};

use crate::print::options::Adjust;
// The drawer's controller exists only where the web build draws it; the headless `native-api`
// build reaches this module for the queue adapter, not for a component.
#[cfg(not(feature = "native-api"))]
use crate::screens::queue::{QueueEvent, QueueScreen, QueueSection, act};
use reyin_editor_core::screens::queue::QUEUE_PAGE;

/// What the drawer says when the browser holds a queue from the old editor.
pub(crate) const QUEUE_V1_DISCARDED: &str = "The print queue from the previous version was cleared. Old queue entries are not carried over; nothing was sent.";
/// What the drawer says when the stored queue cannot be read.
pub(crate) const QUEUE_DAMAGED: &str =
    "The saved print queue could not be read, so the queue starts empty. Nothing was sent.";
/// What the drawer says when the browser refuses to read its storage.
pub(crate) const QUEUE_UNREADABLE: &str =
    "The browser refused to read its storage, so the queue starts empty.";
/// What the drawer says when the queue could not be saved.
pub(crate) fn save_problem(why: &str) -> String {
    format!(
        "The queue could not be saved ({why}). It still works, but closing the page would lose it."
    )
}

/// The sentence that surfaces the missing capabilities (Q11). The headless `native-api` build
/// has no web drawer, so only the builds that draw it carry the text.
#[cfg(not(feature = "native-api"))]
pub const CAPABILITY_NOTES: [&str; 3] = [
    "Label packs and batches are in the desktop app.",
    if cfg!(kind_mobile) {
        "This app keeps the history; if it closes while printing, check the last label."
    } else {
        "Your computer keeps the history; if the page closes while printing, check the last label."
    },
    "Labels with secret fields can only be queued in the desktop app.",
];

/// The browser confirm's question for a release (built only from queue display data: no label
/// values, no HTML).
#[must_use]
pub(crate) fn confirm_text(view: &QueueView, scope: PrintScopeView, continuing: bool) -> String {
    let mut items = 0u64;
    let mut prints = 0u64;
    let mut printers = 0u64;
    let mut lines: Vec<String> = Vec::new();
    for group in &view.groups {
        if !in_scope(scope, group.printer) {
            continue;
        }
        let mut lines_for_printer = 0u64;
        for entry in &group.entries {
            let remaining = entry.release_prints(!continuing);
            if remaining == 0 {
                continue;
            }
            items += 1;
            prints += remaining;
            lines_for_printer += 1;
            lines.push(format!(
                "{}. {} \u{2014} {} on {}",
                entry.number,
                entry.title,
                copies_sentence(remaining),
                group.name
            ));
        }
        if lines_for_printer > 0 {
            printers += 1;
        }
    }
    let action = if continuing {
        "Continue printing"
    } else {
        "Print"
    };
    let mut text = format!(
        "{action} {}, {}, on {}?",
        plural(items, "item", "items"),
        plural(prints, "label", "labels"),
        plural(printers, "printer", "printers")
    );
    if !lines.is_empty() {
        text.push_str("\n\n");
        text.push_str(&lines.join("\n"));
    }
    text
}

fn in_scope(scope: PrintScopeView, printer: PrinterChoice) -> bool {
    match scope {
        PrintScopeView::All => true,
        PrintScopeView::Printer(only) => only == printer,
    }
}

fn plural(count: u64, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

fn copies_sentence(copies: u64) -> String {
    if copies == 1 {
        "1 copy".to_string()
    } else {
        format!("{copies} copies")
    }
}

/// Ask the person in the system's own window: the browser's `window.confirm` on the web, a native
/// alert in the phone app. In a host test build a test hook answers; with no window to ask, the
/// answer is "no", so nothing is ever sent unseen.
async fn ask(text: &str, continuing: bool) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = continuing;
        web_sys::window()
            .and_then(|window| window.confirm_with_message(text).ok())
            .unwrap_or(false)
    }
    #[cfg(all(kind_mobile, not(test)))]
    {
        let (title, yes) = if continuing {
            ("Continue printing", "Continue")
        } else {
            ("Print labels", "Print")
        };
        crate::mobile_native::confirm(title, text, yes).await
    }
    #[cfg(all(not(target_arch = "wasm32"), test))]
    {
        let _ = continuing;
        TEST_CONFIRM.with(|answer| {
            answer
                .borrow_mut()
                .as_mut()
                .is_some_and(|answer| answer(text))
        })
    }
    #[cfg(all(not(target_arch = "wasm32"), not(test), not(kind_mobile)))]
    {
        // A host build without a browser cannot ask a person: nothing is sent unseen.
        let _ = (text, continuing);
        false
    }
}

/// What a browser window would answer in a host test.
#[cfg(test)]
type TestAnswer = Box<dyn FnMut(&str) -> bool>;

#[cfg(test)]
thread_local! {
    /// The answer a host test's "browser window" gives, with the text it was shown.
    pub(crate) static TEST_CONFIRM: RefCell<Option<TestAnswer>> = const { RefCell::new(None) };
}

/// The queue's printer ranges: the device profile's, for a WebUSB printer; a print server
/// reports none.
struct BrowserRanges;

impl PrinterRanges for BrowserRanges {
    fn ranges(&self, printer: &PrinterId) -> (Option<IntRange>, Option<IntRange>) {
        let Some(profile) = crate::raster_job::profile_of_choice(&printer.0) else {
            // A print server takes the picture and ignores the adjustments.
            return (None, None);
        };
        let caps = reyin_driver_tspl::TsplDriver.capabilities(profile);
        (caps.tear_offset, caps.media_offset)
    }
}

/// The storage key and its sender have one exclusive owner for the lifetime of a page.
#[cfg(target_arch = "wasm32")]
pub(crate) fn launch_with_queue_lock() {
    use js_sys::{Function, Object, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    spawn_local(async {
        let acquired = std::rc::Rc::new(std::cell::Cell::new(false));
        let callback_entered = acquired.clone();
        let callback = Closure::once(move |lock: JsValue| -> JsValue {
            callback_entered.set(true);
            if lock.is_null() || lock.is_undefined() {
                dioxus::launch(crate::App);
                return JsValue::UNDEFINED;
            }
            QUEUE_LOCK_HELD.set(true);
            dioxus::launch(crate::App);
            // The browser releases the lock when this page is destroyed.
            Promise::new(&mut |_, _| {}).into()
        });
        let request = || -> Result<Promise, JsValue> {
            let window = web_sys::window().ok_or(JsValue::UNDEFINED)?;
            // web-sys gates the typed Web Locks bindings behind unstable APIs.
            let navigator = Reflect::get(&window, &"navigator".into())?;
            let locks = Reflect::get(&navigator, &"locks".into())?;
            let request: Function = Reflect::get(&locks, &"request".into())?.dyn_into()?;
            let options = Object::new();
            Reflect::set(&options, &"ifAvailable".into(), &JsValue::TRUE)?;
            request
                .call3(
                    &locks,
                    &"reyin.print-queue".into(),
                    &options,
                    callback.as_ref(),
                )?
                .dyn_into()
        };
        if let Ok(result) = request() {
            let _ = JsFuture::from(result).await;
        }
        QUEUE_LOCK_HELD.set(false);
        if !acquired.get() {
            dioxus::launch(crate::App);
        }
    });
}

/// Capture mode: the queue lives in memory only (the storage stand-in), asks for no Web Lock and
/// opens no channel shared with other tabs, so a capture tab never blocks a real editor tab.
#[cfg(target_arch = "wasm32")]
pub(crate) fn launch_without_queue_lock() {
    // The memory-only queue has no other owner, so this page may use it.
    QUEUE_LOCK_HELD.set(true);
    dioxus::launch(crate::App);
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static QUEUE_LOCK_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn queue_lock_held() -> bool {
    #[cfg(target_arch = "wasm32")]
    return QUEUE_LOCK_HELD.get();
    #[cfg(kind_mobile)]
    return owner::held_here();
    #[cfg(all(not(target_arch = "wasm32"), not(kind_mobile)))]
    true
}

/// The phone app's form of the browser's Web Lock. One flag per process and an exclusive lock on
/// a file in the app's folder: the first thread to ask takes both and keeps them until the
/// process ends, and every other asker finds the queue taken and sends nothing. The answer is
/// cached per thread (`HELD_HERE`), so it is the thread that asked first that owns the queue.
/// On iOS the app has one scene and one UI thread, so that is the editor. On Android the app
/// declares every configuration change itself and opens once, in a task of its own, so nothing
/// recreates the activity; and when Android does destroy it, the framework ends the whole
/// process, which the system frees the lock with. So there is never a second editor instance in
/// a process, and no ownership per instance is built. The process-wide flag and the lock stay
/// the guard, in case that ever stops being true. The process ending is an observation, not a
/// mitigation: a restart is a new process that reads the saved queue and comes back idle.
#[cfg(kind_mobile)]
mod owner {
    use std::cell::Cell;
    use std::fs::File;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// What a process keeps to be the owner: the flag and the locked file.
    pub(super) struct QueueOwner {
        taken: AtomicBool,
        file: Mutex<Option<File>>,
    }

    impl QueueOwner {
        pub(super) const fn new() -> Self {
            Self {
                taken: AtomicBool::new(false),
                file: Mutex::new(None),
            }
        }

        /// Takes ownership: this instance's flag, then an exclusive lock on `print-queue.lock`
        /// in `support`. `false` when either is already taken or the file cannot be locked
        /// (it fails closed: an owner nobody can prove is no owner).
        pub(super) fn acquire(&self, support: &Path) -> bool {
            if self.taken.swap(true, Ordering::SeqCst) {
                return false;
            }
            let locked = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(support.join("print-queue.lock"))
                .ok()
                .and_then(|file| file.try_lock().is_ok().then_some(file));
            match locked {
                Some(file) => {
                    *self.file.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
                    true
                }
                None => {
                    self.taken.store(false, Ordering::SeqCst);
                    false
                }
            }
        }

        /// Gives ownership up (tests only: the real owner holds until the process ends).
        #[cfg(test)]
        pub(super) fn release(&self) {
            *self.file.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.taken.store(false, Ordering::SeqCst);
        }
    }

    #[cfg_attr(test, allow(dead_code))]
    static PROCESS: QueueOwner = QueueOwner::new();

    thread_local! {
        /// Whether the editor on this thread (the one UI thread of an app) owns the queue.
        static HELD_HERE: Cell<Option<bool>> = const { Cell::new(None) };
        /// What a host test's "process" answers; tests have no app folder to lock.
        #[cfg(test)]
        pub(super) static TEST_OWNER: Cell<bool> = const { Cell::new(true) };
    }

    /// Whether this thread owns the queue. The first question takes it (or finds it taken), so
    /// whatever asks first, the host or a screen, gets the same answer for the whole run.
    pub(super) fn held_here() -> bool {
        if let Some(known) = HELD_HERE.get() {
            return known;
        }
        #[cfg(test)]
        let got = TEST_OWNER.get();
        #[cfg(not(test))]
        let got = crate::mobile_native::roots().is_ok_and(|roots| PROCESS.acquire(&roots.support));
        HELD_HERE.set(Some(got));
        got
    }

    #[cfg(test)]
    pub(super) fn forget_here() {
        HELD_HERE.set(None);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn folder(name: &str) -> std::path::PathBuf {
            let dir =
                std::env::temp_dir().join(format!("reyin-owner-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("folder");
            dir
        }

        #[test]
        fn a_second_owner_in_the_process_does_not_get_the_queue() {
            let dir = folder("flag");
            let first = QueueOwner::new();
            assert!(first.acquire(&dir));
            assert!(!first.acquire(&dir), "the flag is taken");
            first.release();
            assert!(first.acquire(&dir), "released: the next one may own it");
            first.release();
        }

        #[test]
        fn the_file_lock_stops_a_second_instance_that_has_its_own_flag() {
            let dir = folder("file");
            let one = QueueOwner::new();
            let two = QueueOwner::new();
            assert!(one.acquire(&dir));
            assert!(!two.acquire(&dir), "the file is locked by the first");
            one.release();
            assert!(two.acquire(&dir));
            two.release();
        }

        #[test]
        fn an_unusable_folder_means_no_owner() {
            let missing = std::env::temp_dir().join("reyin-owner-missing/none/at/all");
            assert!(!QueueOwner::new().acquire(&missing));
        }
    }
}

fn require_queue_lock() -> Result<(), ApiError> {
    if queue_lock_held() {
        Ok(())
    } else {
        Err(unavailable().with_code("queue_unavailable"))
    }
}

#[cfg(kind_mobile)]
const QUEUE_UNAVAILABLE: &str =
    "The print queue is in use by another Reyin window. Close it and open Reyin again.";

#[cfg(not(kind_mobile))]
const QUEUE_UNAVAILABLE: &str = "The print queue needs exclusive access. Close other Reyin tabs and reload this page in a browser that supports Web Locks.";

/// The one web queue and its browser side (storage and sending).
pub(crate) struct WebHost {
    queue: Rc<WebQueue>,
    /// The text the queue had when the page opened, kept only to report it.
    load_notice: String,
}

impl WebHost {
    fn build() -> Rc<Self> {
        let queue = Rc::new(WebQueue::with_ranges(Rc::new(BrowserRanges)));
        if !queue_lock_held() {
            return Rc::new(Self {
                queue,
                load_notice: QUEUE_UNAVAILABLE.to_string(),
            });
        }
        let mut load_notice = String::new();
        match crate::storage::read_print_queue() {
            Ok(None) => {}
            Ok(Some(text)) => match queue.restore(&text) {
                Ok(()) => {
                    // Rewrite older v2 failure reasons after the owner has replaced them
                    // with fixed text. Only the tab with the lock reaches this path.
                    if queue
                        .list()
                        .is_ok_and(|items| items.iter().any(|item| item.failure.is_some()))
                        && let Err(error) = write_queue(&queue)
                    {
                        load_notice = save_problem(&error);
                    }
                }
                Err(QueueLoadError::OldVersion) => {
                    // The rule: discard the old queue with a notice.
                    load_notice = QUEUE_V1_DISCARDED.to_string();
                    let _ = write_queue(&queue);
                }
                Err(_) => {
                    let kept = crate::storage::set_aside_print_queue();
                    load_notice = format!("{QUEUE_DAMAGED} {kept}");
                    let _ = write_queue(&queue);
                }
            },
            Err(error) => load_notice = format!("{QUEUE_UNREADABLE} ({error})"),
        }
        Rc::new(Self { queue, load_notice })
    }

    /// Keep the queue in the browser's storage.
    fn save(&self) {
        if !queue_lock_held() {
            return;
        }
        let problem = match write_queue(&self.queue) {
            Ok(()) => String::new(),
            Err(error) => save_problem(&error),
        };
        if *QUEUE_STORAGE_PROBLEM.peek() != problem {
            *QUEUE_STORAGE_PROBLEM.write() = problem;
        }
    }

    fn update_count(&self) {
        let count = u32::try_from(self.queue.totals().map_or(0, |t| t.items)).unwrap_or(u32::MAX);
        if *QUEUE_COUNT.peek() != count {
            *QUEUE_COUNT.write() = count;
        }
    }

    fn is_sending(&self) -> bool {
        // A tracked read, not `peek`: the Print screen draws "The print queue is running" from
        // this, and must draw again when the flag clears. Its own send sets the flag from an
        // effect after the render that ends the send, so an untracked read kept the message
        // until something else redrew the screen (MO-3b).
        SCREEN_SENDING()
            || self
                .queue
                .list()
                .is_ok_and(|items| items.iter().any(|i| i.state == QueueItemState::Running))
    }

    /// The one sending loop (Q9): ask the queue for the next copy, send it, report back.
    /// Nothing here decides by itself; a pause, a refusal or a failure stops it.
    async fn pump(&self) {
        // Only the one owner sends: a second editor instance finds nothing it may send.
        if !queue_lock_held() {
            return;
        }
        let _sending = SendingFlag::start();
        let mut usb = BTreeMap::new();
        while let WebStep::Send(copy) = self.queue.next_copy() {
            match send_copy(&copy, &mut usb).await {
                Ok(()) => self.queue.copy_sent(&copy.item, &copy.printer),
                Err(reason) => self.queue.copy_failed(&copy.item, &copy.printer, &reason),
            }
            self.save();
            self.update_count();
        }
    }
}

/// Send one copy through the one send path. A host test replaces the transport with
/// [`TEST_SEND`] so the loop itself (success, failure, storage and count) is exercised without
/// a browser or a printer.
async fn send_copy(
    copy: &WebCopy,
    usb: &mut BTreeMap<QueueItemId, Option<crate::web_print::UsbSelection>>,
) -> Result<(), String> {
    #[cfg(test)]
    {
        let answer = TEST_SEND.with(|answers| {
            answers
                .borrow_mut()
                .as_mut()
                .and_then(|answers| (!answers.is_empty()).then(|| answers.remove(0)))
        });
        if let Some(result) = answer {
            return result;
        }
    }
    let usb = match usb.entry(copy.item.clone()) {
        std::collections::btree_map::Entry::Occupied(known) => known.into_mut(),
        std::collections::btree_map::Entry::Vacant(new) => {
            new.insert(crate::web_print::queued_usb_for(&copy.printer.0).await?)
        }
    };
    let adjust = Adjust {
        extra_feed_um: copy.adjust.tear_offset.map_or(0, |um| um.0),
        shift_right_um: copy.adjust.media_left_offset.map_or(0, |um| um.0),
        shift_down_um: copy.adjust.media_top_offset.map_or(0, |um| um.0),
    };
    let length = copy.media.length.map_or(0, |um| um.0);
    crate::print::send::send(
        copy.printer.0.clone(),
        std::sync::Arc::from(&copy.png[..]),
        copy.media.width.0,
        length,
        adjust,
        usb.as_ref(),
    )
    .await
    .map(|_| ())
}

#[cfg(test)]
thread_local! {
    /// What a host test's fake sender answers, one result per copy; `None` uses the real path.
    pub(crate) static TEST_SEND: RefCell<Option<Vec<Result<(), String>>>> =
        const { RefCell::new(None) };
}

/// Write the queue's text, without touching a signal (the host may be built from one).
fn write_queue(queue: &WebQueue) -> Result<(), String> {
    crate::storage::write_print_queue(&queue.to_json())
}

thread_local! {
    /// The process-wide web queue (one per page; tests get one per thread).
    static HOST: RefCell<Option<Rc<WebHost>>> = const { RefCell::new(None) };
}

/// The one web queue. The first call reads the browser's storage.
pub(crate) fn host() -> Rc<WebHost> {
    HOST.with(|cell| {
        let mut cell = cell.borrow_mut();
        if cell.is_none() {
            let built = WebHost::build();
            *cell = Some(built);
        }
        cell.as_ref().map(Rc::clone).expect("the host was built")
    })
}

/// Forget the web queue and its notices (tests only).
#[cfg(test)]
pub(crate) fn reset_for_tests() {
    // Initialise the signals first: writing one runs its initializer, which builds the host.
    *QUEUE_LOAD_PROBLEM.write() = String::new();
    *QUEUE_STORAGE_PROBLEM.write() = String::new();
    *QUEUE_COUNT.write() = 0;
    *SCREEN_SENDING.write() = false;
    HOST.with(|cell| *cell.borrow_mut() = None);
    #[cfg(kind_mobile)]
    owner::forget_here();
    TEST_CONFIRM.with(|answer| *answer.borrow_mut() = None);
}

/// How many items wait (the toolbar's count).
pub(crate) static QUEUE_COUNT: GlobalSignal<u32> =
    Signal::global(|| host().queue.totals().map_or(0, |t| t.items as u32));

/// The queue could not be saved; cleared by the next save that works.
pub(crate) static QUEUE_STORAGE_PROBLEM: GlobalSignal<String> = Signal::global(String::new);

/// The stored queue could not be used when the page started; shown for the rest of the run.
pub(crate) static QUEUE_LOAD_PROBLEM: GlobalSignal<String> =
    Signal::global(|| host().load_notice.clone());

/// The Print screen is sending a label of its own; the queue waits for it.
pub(crate) static SCREEN_SENDING: GlobalSignal<bool> = Signal::global(|| false);

/// Sets [`SCREEN_SENDING`] while a release runs, however it ends.
struct SendingFlag;

impl SendingFlag {
    fn start() -> Self {
        *SCREEN_SENDING.write() = true;
        Self
    }
}

impl Drop for SendingFlag {
    fn drop(&mut self) {
        *SCREEN_SENDING.write() = false;
    }
}

/// Everything the person should know about the queue's storage, in one text.
pub(crate) fn storage_notice() -> String {
    let load = QUEUE_LOAD_PROBLEM();
    let save = QUEUE_STORAGE_PROBLEM();
    match (load.is_empty(), save.is_empty()) {
        (true, _) => save,
        (false, true) => load,
        (false, false) => format!("{load} {save}"),
    }
}

/// The drawer header's summary: "3 items, 7 labels".
pub(crate) fn summary() -> String {
    let host = host();
    let queue = &host.queue;
    let items = queue.totals().map_or(0, |t| t.items);
    let labels = queue.list().map_or(0u64, |items| {
        items.iter().map(|i| u64::from(i.copies)).sum()
    });
    summary_text(u64::try_from(items).unwrap_or(u64::MAX), labels)
}

/// "1 item, 1 label": `plural` already writes the count, so it is not repeated here.
fn summary_text(items: u64, labels: u64) -> String {
    format!(
        "{}, {}",
        plural(items, "item", "items"),
        plural(labels, "label", "labels")
    )
}

/// Whether the queue is sending now (the Print screen's one-sender guard).
pub(crate) fn is_sending() -> bool {
    host().is_sending()
}

/// The Print screen sent a label of this size on this printer: the queue's roll question
/// starts from what is really loaded (Q5).
pub(crate) fn note_single_print(printer: &str, width_um: i32, length_um: i32) {
    if !queue_lock_held() {
        return;
    }
    let Ok(size) = media_size(width_um, length_um) else {
        return;
    };
    let host = host();
    let result = host
        .queue
        .note_loaded(&PrinterId(printer.to_string()), size);
    if result.is_ok() {
        host.save();
    }
}

/// The label size, or `None` for a size that cannot be printed.
fn media_size(width_um: i32, length_um: i32) -> Result<MediaSize, ()> {
    if width_um <= 0 || length_um < 0 {
        return Err(());
    }
    Ok(MediaSize {
        width: Um(width_um),
        length: (length_um > 0).then_some(Um(length_um)),
    })
}

/// The sentence shown when a label with a Secret field is added on the web build.
pub(crate) const SECRET_LABEL_REFUSED: &str =
    "Labels with secret fields can only be queued in the desktop app. Nothing was sent.";

/// The map from the page's numbers to the queue's own ids, and back. The page never names an
/// item or a printer of the owner.
#[derive(Default)]
struct Numbers {
    items: RefCell<BTreeMap<u64, String>>,
    next_item: Cell<u64>,
    printers: RefCell<BTreeMap<u32, PrinterId>>,
    next_printer: Cell<u32>,
}

impl Numbers {
    fn item_number(&self, id: &str) -> u64 {
        let mut items = self.items.borrow_mut();
        if let Some((number, _)) = items.iter().find(|(_, value)| value.as_str() == id) {
            return *number;
        }
        let number = self.next_item.get().max(1);
        self.next_item.set(number + 1);
        items.insert(number, id.to_string());
        number
    }

    fn item_id(&self, item: QueueItemRef) -> Result<String, ApiError> {
        self.items
            .borrow()
            .get(&item.id())
            .cloned()
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }

    fn printer_number(&self, id: &PrinterId) -> u32 {
        let mut printers = self.printers.borrow_mut();
        if let Some((number, _)) = printers.iter().find(|(_, value)| *value == id) {
            return *number;
        }
        let number = self.next_printer.get().max(1);
        self.next_printer.set(number + 1);
        printers.insert(number, id.clone());
        number
    }

    fn printer_id(&self, choice: PrinterChoice) -> Result<PrinterId, ApiError> {
        self.printers
            .borrow()
            .get(&choice.index())
            .cloned()
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }
}

fn unavailable() -> ApiError {
    ApiError::new(ApiErrorKind::Unavailable)
}

fn refused(code: &'static str) -> ApiError {
    ApiError::new(ApiErrorKind::Refused).with_code(code)
}

fn not_found() -> ApiError {
    ApiError::new(ApiErrorKind::NotFound)
}

fn queue_error(error: &reyin_model::queue::QueueError) -> ApiError {
    use reyin_model::queue::QueueError as E;
    match error {
        E::UnknownItem { .. } => not_found(),
        E::TooLarge { limit } => {
            let code = match limit {
                reyin_model::queue::QueueLimit::Items => "queue_items",
                reyin_model::queue::QueueLimit::Prints => "queue_prints",
                reyin_model::queue::QueueLimit::Spool => "queue_spool",
                reyin_model::queue::QueueLimit::Copies => "queue_copies",
                _ => "queue_picture_bytes",
            };
            ApiError::new(ApiErrorKind::Limit).with_code(code)
        }
        E::CopiesBelowSent { .. } => refused("copies_below_sent"),
        E::Unsupported { .. } => refused("not_supported"),
        E::InvalidState { .. } => refused("not_allowed"),
        _ => unavailable(),
    }
}

fn state_view(state: QueueItemState) -> ItemStateView {
    match state {
        QueueItemState::Pending => ItemStateView::Waiting,
        QueueItemState::AwaitingSecret => ItemStateView::NeedsKey,
        QueueItemState::Running => ItemStateView::Printing,
        QueueItemState::Completed => ItemStateView::Done,
        QueueItemState::Failed => ItemStateView::Failed,
        QueueItemState::Canceled => ItemStateView::Canceled,
        QueueItemState::NotResumable => ItemStateView::NotResumable,
        // `Paused`, and a state a later owner adds: nothing prints until a person acts.
        _ => ItemStateView::Paused,
    }
}

fn share_end(state: QueueItemState) -> bool {
    state.ended()
}

/// One read of the queue: the revision first, so a change after it is never released unseen.
struct Read {
    revision: QueueRevision,
    items: Vec<reyin_model::queue::QueueItem>,
    groups: Vec<reyin_model::queue::QueueGroup>,
}

/// The web build's [`QueueApi`](reyin_editor_core::screens::queue::QueueApi): the same trait
/// the desktop drawer uses, over the web owner.
pub(crate) struct WebQueueApi {
    host: Rc<WebHost>,
    numbers: Numbers,
}

impl WebQueueApi {
    pub(crate) fn new() -> Self {
        Self {
            host: host(),
            numbers: Numbers::default(),
        }
    }

    fn read(&self) -> Result<Read, ApiError> {
        let queue = &self.host.queue;
        // The revision first (Q1): a change after this read makes the release token stale.
        let revision = queue.revision();
        let items = queue.list().map_err(|e| queue_error(&e))?;
        let groups = queue.groups().map_err(|e| queue_error(&e))?;
        Ok(Read {
            revision,
            items,
            groups,
        })
    }

    fn printer_view(&self, id: &PrinterId) -> (PrinterChoice, DisplayText) {
        let name = crate::print::discovery::printer_display(&id.0);
        (
            PrinterChoice::issue(self.numbers.printer_number(id)),
            display_text(&name, 80),
        )
    }

    fn number_in_queue(&self, read: &Read, id: &QueueItemId) -> u32 {
        read.items
            .iter()
            .position(|i| i.id == *id)
            .map_or(0, |at| u32::try_from(at + 1).unwrap_or(u32::MAX))
    }

    fn views(&self, read: &Read) -> (Vec<QueueItemView>, Vec<GroupView>, QueueTotals) {
        let items: Vec<QueueItemView> = read
            .items
            .iter()
            .enumerate()
            .map(|(at, item)| QueueItemView {
                item: QueueItemRef::issue(self.numbers.item_number(item.id.as_str())),
                number: u32::try_from(at + 1).unwrap_or(u32::MAX),
                kind: QueueKindView::Picture,
                title: display_text(&item.title, 80),
                copies: item.copies,
                sent: u32::try_from(item.shares.iter().map(|s| s.sent).sum::<u64>())
                    .unwrap_or(u32::MAX),
                prints: item.shares.iter().map(|s| s.prints).sum(),
                shares: item
                    .shares
                    .iter()
                    .map(|share| {
                        let (printer, printer_name) = self.printer_view(&share.printer);
                        ShareView {
                            printer,
                            printer_name,
                            prints: share.prints,
                            sent: u32::try_from(share.sent).unwrap_or(u32::MAX),
                            state: state_view(share.state),
                        }
                    })
                    .collect(),
                state: state_view(item.state),
                counter_when_printing: false,
                secret_present: item.secret,
                failure: item.failure.as_deref().map(|r| display_text(r, 200)),
                kept_by_clear: false,
            })
            .collect();
        let groups: Vec<GroupView> = read
            .groups
            .iter()
            .map(|group| {
                let (printer, name) = self.printer_view(&group.printer);
                GroupView {
                    printer,
                    name,
                    state: match &group.state {
                        GroupState::Paused { pause } => match pause {
                            GroupPause::User => GroupStateView::ByPerson,
                            GroupPause::Error => GroupStateView::AfterFailure,
                            GroupPause::RollChange { item, size } => GroupStateView::MediaChange {
                                item_number: self.number_in_queue(read, item),
                                size: display_text(
                                    &reyin_editor_core::queue::size_text(
                                        size.width.0,
                                        size.length.map(|l| l.0),
                                    ),
                                    40,
                                ),
                            },
                            GroupPause::NeedsSecret { item } => GroupStateView::NeedsKey {
                                item_number: self.number_in_queue(read, item),
                            },
                            _ => GroupStateView::Other,
                        },
                        // Idle reads as "Ready": nothing is held.
                        GroupState::Running | GroupState::Idle => GroupStateView::Running,
                        _ => GroupStateView::Other,
                    },
                    entries: group
                        .items
                        .iter()
                        .filter_map(|id| {
                            let item = read.items.iter().find(|i| &i.id == id)?;
                            let share = item.shares.iter().find(|s| s.printer == group.printer);
                            Some(GroupEntry {
                                item: QueueItemRef::issue(
                                    self.numbers.item_number(item.id.as_str()),
                                ),
                                number: self.number_in_queue(read, id),
                                kind: QueueKindView::Picture,
                                title: display_text(&item.title, 80),
                                copies: item.copies,
                                sent: u32::try_from(share.map_or(item.copies as u64, |s| s.sent))
                                    .unwrap_or(u32::MAX),
                                prints: share.map_or(u64::from(item.copies), |s| s.prints),
                                state: state_view(share.map_or(item.state, |s| s.state)),
                                counter_when_printing: false,
                                secret_present: item.secret,
                                failure: item.failure.as_deref().map(|r| display_text(r, 200)),
                                kept_by_clear: false,
                            })
                        })
                        .collect(),
                }
            })
            .collect();
        let done = read
            .items
            .iter()
            .filter(|i| i.state == QueueItemState::Completed)
            .count();
        let movable = read
            .items
            .iter()
            .filter(|i| i.state == QueueItemState::Pending)
            .count();
        let totals = QueueTotals {
            items: u32::try_from(read.items.iter().filter(|i| !share_end(i.state)).count())
                .unwrap_or(u32::MAX),
            pending_prints: groups.iter().map(GroupView::pending_prints).sum(),
            movable: u32::try_from(movable).unwrap_or(u32::MAX),
            done: u32::try_from(done).unwrap_or(u32::MAX),
        };
        (items, groups, totals)
    }

    fn view_of(&self, read: &Read, page: PageRequest) -> QueueView {
        let (items, groups, totals) = self.views(read);
        let page_len = items.len().min(QUEUE_PAGE as usize);
        let more = items.len() > page_len;
        let mut items = items;
        items.truncate(page_len);
        let _ = page;
        QueueView {
            items,
            more,
            groups,
            totals,
        }
    }

    fn contract_scope(&self, scope: PrintScopeView) -> Result<PrintScope, ApiError> {
        match scope {
            PrintScopeView::All => Ok(PrintScope::All),
            PrintScopeView::Printer(choice) => {
                self.numbers.printer_id(choice).map(PrintScope::Printer)
            }
        }
    }

    /// Print all or one printer: read, ask, mint the token from the revision the person was
    /// shown, release, then send (Q1, Q15).
    async fn release(
        &self,
        scope: PrintScopeView,
        checked_paper: bool,
        continuing: bool,
    ) -> Result<QueueRelease, ApiError> {
        require_queue_lock()?;
        // A tracked read (see `WebHost::is_sending`); from an action it only reads the flag.
        if self.host.is_sending() {
            return Err(ApiError::new(ApiErrorKind::Busy).with_code("printer_busy"));
        }
        let read = self.read()?;
        let view = self.view_of(&read, PageRequest::new(QUEUE_PAGE, QUEUE_PAGE));
        let pending: u64 = view
            .groups
            .iter()
            .filter(|group| in_scope(scope, group.printer))
            .flat_map(|group| &group.entries)
            .map(|entry| entry.release_prints(!continuing))
            .sum();
        if pending == 0 {
            return Err(refused("nothing_to_print"));
        }
        // The same large-release rule as the desktop: the interface only draws the box.
        if !continuing
            && reyin_editor_core::screens::batch::run_step::needs_large_confirmation(pending)
            && !checked_paper
        {
            return Err(refused("large_needs_check"));
        }
        // The person is shown the queue that was read, then confirms in the browser's window.
        // Page script can open the window but only a person can answer it.
        if !ask(&confirm_text(&view, scope, continuing), continuing).await {
            return Ok(QueueRelease::Declined);
        }
        let queue = &self.host.queue;
        let token = ConfirmationToken::new(read.revision);
        let outcome = if continuing {
            let printer = match scope {
                PrintScopeView::Printer(choice) => self.numbers.printer_id(choice)?,
                PrintScopeView::All => return Err(refused("not_supported")),
            };
            queue
                .continue_group(&printer, token)
                .map_err(|e| queue_error(&e))?
        } else {
            let scope = self.contract_scope(scope)?;
            queue.print_all(scope, token).map_err(|e| queue_error(&e))?
        };
        match outcome {
            ReleaseOutcome::Changed => {
                self.host.save();
                return Ok(QueueRelease::Changed);
            }
            ReleaseOutcome::Released => {}
            _ => return Err(unavailable()),
        }
        self.host.pump().await;
        self.host.save();
        self.host.update_count();
        Ok(QueueRelease::Released)
    }
}

#[async_trait::async_trait(?Send)]
impl reyin_editor_core::screens::queue::QueueApi for WebQueueApi {
    async fn queue_add_pack(
        &self,
        _plan: reyin_editor_core::screens::pack::api::PackPlanHandle,
        _options: SendOptions,
    ) -> Result<SendOutcome, ApiError> {
        // Packs and batches are desktop-only (Q11): nothing is queued here.
        Err(unavailable().with_code("not_supported"))
    }

    async fn queue_add_picture(&self, picture: PictureRequest) -> Result<QueueItemRef, ApiError> {
        require_queue_lock()?;
        // The rule: a secret label cannot be queued where it would reach storage.
        if picture.secret_present {
            return Err(ApiError::new(ApiErrorKind::Refused).with_code("secret_label"));
        }
        let Ok(media) = media_size(picture.width_um, picture.length_um) else {
            return Err(refused("bad_size"));
        };
        let job = PictureJob::new(
            bytes::Bytes::from(picture.png),
            media,
            Dpi {
                x: u16::try_from(picture.dpi).unwrap_or(203),
                y: u16::try_from(picture.dpi).unwrap_or(203),
            },
            picture.copies,
            picture.title,
            PrinterId(picture.printer),
        )
        .with_contains_secrets(false)
        .with_adjust(PrintAdjust::new(
            picture.adjust.extra_feed_um,
            picture.adjust.shift_right_um,
            picture.adjust.shift_down_um,
        ));
        let id = self
            .host
            .queue
            .add_picture(job)
            .map_err(|e| queue_error(&e))?;
        self.host.save();
        self.host.update_count();
        Ok(QueueItemRef::issue(self.numbers.item_number(id.as_str())))
    }

    async fn queue_note_loaded(
        &self,
        printer: String,
        width_um: i32,
        length_um: i32,
    ) -> Result<(), ApiError> {
        note_single_print(&printer, width_um, length_um);
        Ok(())
    }

    async fn queue_sending(&self) -> Result<bool, ApiError> {
        // A tracked read (see `WebHost::is_sending`); a caller in a render redraws when it clears.
        Ok(self.host.is_sending())
    }

    async fn queue_len(&self) -> Result<u32, ApiError> {
        Ok(self
            .host
            .queue
            .totals()
            .map_or(0, |t| u32::try_from(t.items).unwrap_or(u32::MAX)))
    }

    async fn queue_list(
        &self,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<QueueItemView>, ApiError> {
        let read = self.read()?;
        let (items, _, _) = self.views(&read);
        let start = usize::try_from(from).unwrap_or(usize::MAX).min(items.len());
        let rest = items[start..].to_vec();
        let total = u64::try_from(items.len()).ok();
        Ok(Page::new(rest, page, None, total))
    }

    async fn queue_view(&self, page: PageRequest) -> Result<QueueView, ApiError> {
        let read = self.read()?;
        Ok(self.view_of(&read, page))
    }

    async fn queue_groups(&self) -> Result<Vec<GroupView>, ApiError> {
        let read = self.read()?;
        Ok(self.views(&read).1)
    }

    async fn queue_totals(&self) -> Result<QueueTotals, ApiError> {
        let read = self.read()?;
        Ok(self.views(&read).2)
    }

    async fn queue_move(
        &self,
        item: QueueItemRef,
        before: Option<QueueItemRef>,
    ) -> Result<(), ApiError> {
        require_queue_lock()?;
        let id = QueueItemId(self.numbers.item_id(item)?);
        let before = before
            .map(|b| self.numbers.item_id(b).map(QueueItemId))
            .transpose()?;
        self.host
            .queue
            .move_item(&id, before.as_ref())
            .map_err(|e| queue_error(&e))?;
        self.host.save();
        Ok(())
    }

    async fn queue_remove(&self, item: QueueItemRef) -> Result<(), ApiError> {
        require_queue_lock()?;
        let id = QueueItemId(self.numbers.item_id(item)?);
        self.host.queue.remove(&id).map_err(|e| queue_error(&e))?;
        self.host.save();
        self.host.update_count();
        Ok(())
    }

    async fn queue_clear(&self) -> Result<(), ApiError> {
        require_queue_lock()?;
        self.host.queue.clear().map_err(|e| queue_error(&e))?;
        self.host.save();
        self.host.update_count();
        Ok(())
    }

    async fn queue_clear_done(&self) -> Result<(), ApiError> {
        require_queue_lock()?;
        self.host.queue.clear_done().map_err(|e| queue_error(&e))?;
        self.host.save();
        self.host.update_count();
        Ok(())
    }

    async fn queue_pause(&self) -> Result<(), ApiError> {
        require_queue_lock()?;
        self.host.queue.pause_all().map_err(|e| queue_error(&e))?;
        self.host.save();
        Ok(())
    }

    async fn queue_pause_group(&self, printer: PrinterChoice) -> Result<(), ApiError> {
        require_queue_lock()?;
        let printer = self.numbers.printer_id(printer)?;
        self.host
            .queue
            .pause_group(&printer)
            .map_err(|e| queue_error(&e))?;
        self.host.save();
        Ok(())
    }

    async fn queue_set_copies(&self, item: QueueItemRef, copies: u32) -> Result<bool, ApiError> {
        require_queue_lock()?;
        let id = QueueItemId(self.numbers.item_id(item)?);
        let change = self
            .host
            .queue
            .set_copies(&id, copies)
            .map_err(|e| queue_error(&e))?;
        self.host.save();
        Ok(change.counter_gap)
    }

    async fn queue_resume_item(&self, item: QueueItemRef) -> Result<(), ApiError> {
        require_queue_lock()?;
        let id = QueueItemId(self.numbers.item_id(item)?);
        self.host
            .queue
            .resume_item(&id)
            .map_err(|e| queue_error(&e))?;
        self.host.save();
        Ok(())
    }

    async fn queue_print_all(
        &self,
        scope: PrintScopeView,
        checked_paper: bool,
    ) -> Result<QueueRelease, ApiError> {
        self.release(scope, checked_paper, false).await
    }

    async fn queue_continue_group(&self, printer: PrinterChoice) -> Result<QueueRelease, ApiError> {
        self.release(PrintScopeView::Printer(printer), true, true)
            .await
    }

    async fn queue_open(&self, _item: QueueItemRef) -> Result<PackRunRef, ApiError> {
        Err(unavailable().with_code("not_open"))
    }
}

/// The web drawer's controller: it reads the queue through [`QueueApi`] and turns the list's
/// events into calls. The same `QueueSection` component the desktop draws renders it, so the
/// web shows the contract's list, not a second one.
#[cfg(not(feature = "native-api"))]
#[component]
pub(crate) fn WebQueueSection() -> Element {
    let api: Rc<dyn reyin_editor_core::screens::queue::QueueApi> = use_hook(|| {
        Rc::new(WebQueueApi::new()) as Rc<dyn reyin_editor_core::screens::queue::QueueApi>
    });
    let mut screen = use_signal(QueueScreen::default);
    let mode = crate::layout::use_layout();
    use_hook({
        let api = Rc::clone(&api);
        move || {
            spawn(async move {
                refresh(&*api, screen).await;
            });
        }
    });
    use_effect(move || {
        let narrow = mode().narrow_screens();
        if screen.peek().narrow != narrow {
            screen.write().narrow = narrow;
        }
    });
    let current = screen();
    if !current.loaded {
        return rsx! {};
    }
    let api_for_event = Rc::clone(&api);
    rsx! {
        section { class: "cq-web", "aria-label": "Web print queue",
            p { class: "hint cq-capability", "{CAPABILITY_NOTES[0]}" }
            p { class: "hint cq-capability", "{CAPABILITY_NOTES[1]}" }
            p { class: "hint cq-capability", "{CAPABILITY_NOTES[2]}" }
            if !storage_notice().is_empty() {
                p { class: "hint cq-notice", role: "status", "{storage_notice()}" }
            }
            QueueSection {
                screen: current,
                on_event: move |event| {
                    let api = Rc::clone(&api_for_event);
                    spawn(async move {
                        handle(&*api, screen, event).await;
                    });
                },
            }
        }
    }
}

#[cfg(not(feature = "native-api"))]
async fn refresh(
    api: &dyn reyin_editor_core::screens::queue::QueueApi,
    mut screen: Signal<QueueScreen>,
) {
    match api
        .queue_view(PageRequest::new(QUEUE_PAGE, QUEUE_PAGE))
        .await
    {
        Ok(view) => {
            let mut state = screen.write();
            state.active = state.active.min(view.items.len().saturating_sub(1));
            state.view = view;
            state.loaded = true;
            state.labels_running = false;
        }
        Err(error) => {
            let mut state = screen.write();
            state.notice = Some(failure_sentence(&error));
            state.loaded = true;
        }
    }
}

#[cfg(not(feature = "native-api"))]
async fn handle(
    api: &dyn reyin_editor_core::screens::queue::QueueApi,
    mut screen: Signal<QueueScreen>,
    event: QueueEvent,
) {
    let result = match event {
        QueueEvent::Checked(on) => {
            screen.write().checked_paper = on;
            return;
        }
        QueueEvent::Step(by) => {
            let mut state = screen.write();
            let last = state.view.items.len().saturating_sub(1);
            let next = i64::try_from(state.active).unwrap_or(0) + i64::from(by);
            state.active = usize::try_from(next.max(0)).unwrap_or(0).min(last);
            return;
        }
        // Packs, batches and their runs are desktop-only: the list never holds one here.
        QueueEvent::Open(_) => return,
        action => {
            let (view, checked) = {
                let state = screen.peek();
                (state.view.clone(), state.checked_paper)
            };
            match act(api, &action, &view, checked).await {
                Some(result) => result,
                None => return,
            }
        }
    };
    match result {
        Ok(notice) => {
            screen.write().notice = notice;
        }
        Err(error) => {
            screen.write().notice = Some(failure_sentence(&error));
        }
    }
    refresh(api, screen).await;
}

/// The sentence for a refusal of the web queue.
fn failure_sentence(error: &ApiError) -> &'static str {
    match (error.kind, error.code) {
        (ApiErrorKind::Busy, _) => "The queue is sending. Wait until it has finished.",
        (_, Some("nothing_to_print")) => "Nothing is waiting to print here.",
        (_, Some("copies_below_sent")) => {
            "More copies were already sent than that. Choose at least the number already sent."
        }
        (_, Some("secret_label")) => {
            "Labels with secret fields can only be queued in the desktop app."
        }
        (_, Some("large_needs_check")) => {
            "Tick \u{201c}I checked the printers and paper\u{201d} to print this many labels."
        }
        (_, Some("printer_busy")) => {
            "A label is being sent from the Print screen. Press Print all when it is done."
        }
        _ => "Reyin could not do that. Nothing was sent.",
    }
}

/// The editor's own Add to queue on the web: keep the label for later, never send it. A
/// Counter's copies are several requests, kept all or none. Returns the sentence the Print
/// screen shows.
pub(crate) async fn add_to_queue(
    requests: Vec<PictureRequest>,
    contains_secrets: bool,
    added: &crate::print_tab::Added,
) -> Result<String, String> {
    if contains_secrets || requests.iter().any(|r| r.secret_present) {
        return Err(SECRET_LABEL_REFUSED.to_string());
    }
    let api = WebQueueApi::new();
    match crate::print_tab::add_all_or_none(&api, requests).await {
        Ok(_) => Ok(added.sentence()),
        Err(e) if e.error.code == Some("secret_label") => Err(SECRET_LABEL_REFUSED.to_string()),
        Err(e) => Err(format!("{} {}", add_error_sentence(&e.error), e.outcome())),
    }
}

fn add_error_sentence(error: &ApiError) -> String {
    match error.code {
        Some("queue_unavailable") => QUEUE_UNAVAILABLE.to_string(),
        Some("queue_items") | Some("queue_prints") | Some("queue_spool") => {
            match QueueLimitHit::of_code(error.code.unwrap_or_default()) {
                Some(hit) => hit.sentence().to_string(),
                None => failure_sentence(error).to_string(),
            }
        }
        Some("queue_copies") => "Choose 1 to 99 copies.".to_string(),
        Some("queue_picture_bytes") => {
            "This label's picture is too large for the web queue.".to_string()
        }
        Some("bad_size") => "This label's size cannot be queued.".to_string(),
        _ => "The queue could not keep this label. Nothing was sent.".to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use reyin_editor_core::screens::queue::QueueApi;

    #[test]
    fn queue_summary_writes_each_count_once() {
        assert_eq!(summary_text(1, 1), "1 item, 1 label");
        assert_eq!(summary_text(0, 0), "0 items, 0 labels");
        assert_eq!(summary_text(2, 5), "2 items, 5 labels");
    }

    thread_local! {
        static SCREEN_BUSY: std::cell::Cell<Option<Signal<bool>>> = const { std::cell::Cell::new(None) };
    }

    /// The Print screen's part, as `print_tab` has it: its own send sets the shared flag from an
    /// effect, and the screen draws the queue state from `is_sending`.
    #[component]
    fn PrintScreenModel() -> Element {
        let busy = use_signal(|| false);
        SCREEN_BUSY.with(|cell| cell.set(Some(busy)));
        use_effect(move || {
            let busy = busy();
            if *SCREEN_SENDING.peek() != busy {
                *SCREEN_SENDING.write() = busy;
            }
        });
        let shown = if is_sending() {
            "queue running"
        } else {
            "queue idle"
        };
        rsx! { p { "{shown}" } }
    }

    fn settle(dom: &mut VirtualDom) {
        for _ in 0..8 {
            dom.process_events();
            let _ = dom.render_immediate_to_vec();
        }
    }

    #[test]
    fn the_print_screen_stops_saying_the_queue_runs_when_its_send_ends() {
        // The queue's host reads the process-wide test storage when it starts.
        let _storage = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut dom = VirtualDom::new(PrintScreenModel);
        dom.rebuild_in_place();
        dom.in_runtime(reset_for_tests);
        settle(&mut dom);
        assert!(dioxus_ssr::render(&dom).contains("queue idle"));
        let busy = SCREEN_BUSY.with(std::cell::Cell::get).expect("rendered");
        let mut set = |value: bool| {
            let mut busy = busy;
            dom.in_runtime(|| busy.set(value));
            settle(&mut dom);
            dioxus_ssr::render(&dom)
        };
        assert!(set(true).contains("queue running"), "a send in progress");
        assert!(
            set(false).contains("queue idle"),
            "the message clears when the send ends, without another redraw"
        );
    }

    /// The signals of the queue need a Dioxus runtime; a host test gives each test its own.
    fn in_runtime<R>(f: impl FnOnce() -> R) -> R {
        let mut dom = VirtualDom::new(|| rsx! { span { "queue" } });
        dom.rebuild_in_place();
        dom.in_scope(dioxus::core::ScopeId::ROOT, f)
    }

    fn request(title: &str, secret: bool) -> PictureRequest {
        PictureRequest {
            png: b"\x89PNG\r\n\x1a\n".to_vec(),
            width_um: 50_000,
            length_um: 30_000,
            dpi: 203,
            copies: 1,
            title: title.to_string(),
            printer: "http://127.0.0.1:8632".to_string(),
            adjust: PrintAdjust::default(),
            secret_present: secret,
        }
    }

    /// A tiny block_on for the immediate futures of the adapter (no timers, no I/O).
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let mut future = std::pin::pin!(future);
        let mut context = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
                return value;
            }
        }
    }

    /// An empty queue, and the storage lock for the rest of the test: the native test storage is
    /// process-wide, and a test that saves the queue while another reads it fails at random.
    fn reset_storage() -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        reset_for_tests();
        crate::storage::write_print_queue("").unwrap();
        guard
    }

    fn view_with_two_items() -> QueueView {
        let api = WebQueueApi::new();
        let queue = &api.host.queue;
        for (title, copies) in [("Shelf label", 2), ("Return address", 1)] {
            let job = PictureJob::new(
                bytes::Bytes::from_static(b"\x89PNG\r\n\x1a\n"),
                MediaSize {
                    width: Um::from_mm(50),
                    length: Some(Um::from_mm(30)),
                },
                Dpi { x: 203, y: 203 },
                copies,
                title,
                PrinterId("http://127.0.0.1:8632".to_string()),
            )
            .with_contains_secrets(false);
            queue.add_picture(job).unwrap();
        }
        let read = api.read().unwrap();
        api.view_of(&read, PageRequest::new(QUEUE_PAGE, QUEUE_PAGE))
    }

    #[test]
    fn a_counter_that_does_not_fit_is_not_queued_half_way() {
        in_runtime(|| {
            let _storage = reset_storage();
            let api = WebQueueApi::new();
            let tiny = |title: &str| PictureRequest {
                png: b"\x89PNG\r\n\x1a\n".to_vec(),
                width_um: 50_000,
                length_um: 30_000,
                dpi: 203,
                copies: 1,
                title: title.to_string(),
                printer: "http://127.0.0.1:8632".to_string(),
                adjust: PrintAdjust::default(),
                secret_present: false,
            };
            for n in 0..(reyin_editor_core::queue::MAX_JOBS - 2) {
                block_on(api.queue_add_picture(tiny(&format!("fill {n}")))).unwrap();
            }
            let items = |api: &WebQueueApi| api.read().unwrap().items.len();
            let before = items(&api);
            let three = (1..=3).map(|n| tiny(&format!("t ({n} of 3)"))).collect();
            let refused = block_on(crate::print_tab::add_all_or_none(&api, three));
            assert!(refused.is_err(), "three do not fit in two places");
            assert_eq!(items(&api), before, "the first two were taken out again");
            let two = (1..=2).map(|n| tiny(&format!("t ({n} of 2)"))).collect();
            assert_eq!(
                block_on(crate::print_tab::add_all_or_none(&api, two)).unwrap(),
                2
            );
            assert_eq!(items(&api), before + 2);
            crate::storage::write_print_queue("").unwrap();
        });
    }

    #[test]
    fn the_confirm_text_states_items_prints_printers_and_titles() {
        in_runtime(|| {
            let _storage = reset_storage();
            let view = view_with_two_items();
            let text = confirm_text(&view, PrintScopeView::All, false);
            assert!(
                text.starts_with("Print 2 items, 3 labels, on 1 printer?"),
                "{text}"
            );
            assert!(text.contains("1. Shelf label"), "{text}");
            assert!(text.contains("2 copies"), "{text}");
            assert!(text.contains("2. Return address"), "{text}");
            assert!(
                !text.contains('<') && !text.contains('>'),
                "no HTML: {text}"
            );
            let printer = view.groups[0].printer;
            let one = confirm_text(&view, PrintScopeView::Printer(printer), false);
            assert!(one.contains("2 items"), "{one}");
            let again = confirm_text(&view, PrintScopeView::All, true);
            assert!(again.starts_with("Continue printing"), "{again}");
            let mut view = view;
            let failed = &mut view.groups[0].entries[0];
            failed.state = ItemStateView::Failed;
            failed.sent = 1;
            let mixed = confirm_text(&view, PrintScopeView::All, false);
            assert!(mixed.starts_with("Print 2 items, 2 labels"), "{mixed}");
            assert!(mixed.contains("Shelf label"), "{mixed}");
            view.groups[0].entries.truncate(1);
            let failed_only = confirm_text(&view, PrintScopeView::All, false);
            assert!(
                failed_only.starts_with("Print 1 item, 1 label"),
                "{failed_only}"
            );
            let continuing = confirm_text(&view, PrintScopeView::All, true);
            assert!(
                continuing.starts_with("Continue printing 0 items"),
                "{continuing}"
            );
            reset_for_tests();
            crate::storage::write_print_queue("").unwrap();
        });
    }

    #[test]
    fn a_secret_label_is_refused_before_it_reaches_the_queue() {
        in_runtime(|| {
            let _storage = reset_storage();
            let api = WebQueueApi::new();
            let result = block_on(QueueApi::queue_add_picture(&api, request("Secret", true)));
            assert!(result.is_err(), "a secret label is refused");
            assert!(api.host.queue.list().unwrap().is_empty());
            reset_for_tests();
            crate::storage::write_print_queue("").unwrap();
        });
    }

    #[test]
    fn a_stale_revision_releases_nothing() {
        in_runtime(|| {
            let _storage = reset_storage();
            let api = Rc::new(WebQueueApi::new());
            block_on(QueueApi::queue_add_picture(&*api, request("One", false))).unwrap();
            // The window is answered, but the queue changes before the answer is acted on: the
            // token carries the revision read before the window, so nothing is released.
            let window_api = Rc::clone(&api);
            TEST_CONFIRM.with(move |answer| {
                *answer.borrow_mut() = Some(Box::new(move |_text| {
                    block_on(QueueApi::queue_add_picture(
                        &*window_api,
                        request("Two", false),
                    ))
                    .unwrap();
                    true
                }));
            });
            let outcome =
                block_on(QueueApi::queue_print_all(&*api, PrintScopeView::All, true)).unwrap();
            assert_eq!(outcome, QueueRelease::Changed);
            assert!(
                api.host
                    .queue
                    .list()
                    .unwrap()
                    .iter()
                    .all(|i| i.state == QueueItemState::Pending)
            );
            reset_for_tests();
            crate::storage::write_print_queue("").unwrap();
        });
    }

    #[test]
    fn a_declined_window_sends_nothing() {
        in_runtime(|| {
            let _storage = reset_storage();
            let api = WebQueueApi::new();
            block_on(QueueApi::queue_add_picture(&api, request("One", false))).unwrap();
            TEST_CONFIRM.with(|answer| *answer.borrow_mut() = Some(Box::new(|_| false)));
            let outcome =
                block_on(QueueApi::queue_print_all(&api, PrintScopeView::All, true)).unwrap();
            assert_eq!(outcome, QueueRelease::Declined);
            assert_eq!(
                api.host.queue.list().unwrap()[0].state,
                QueueItemState::Pending
            );
            reset_for_tests();
            crate::storage::write_print_queue("").unwrap();
        });
    }

    /// A second editor instance in the same process (not expected on a phone, but the guard stays) finds
    /// the queue taken: its loop sends nothing and its screens are refused.
    #[cfg(kind_mobile)]
    #[test]
    fn a_second_editor_instance_finds_the_queue_taken_and_sends_nothing() {
        in_runtime(|| {
            let _storage = reset_storage();
            let first = host();
            assert!(queue_lock_held(), "the first instance owns the queue");
            drop(first);

            // The second instance: the process already has an owner.
            reset_for_tests();
            owner::TEST_OWNER.set(false);
            let second = host();
            assert!(!queue_lock_held());
            assert_eq!(second.load_notice, QUEUE_UNAVAILABLE);
            let api = WebQueueApi::new();
            let added = block_on(QueueApi::queue_add_picture(&api, request("One", false)));
            assert!(
                added.is_err(),
                "the queue is unavailable to a second instance"
            );
            // Even if something were released, its loop sends nothing.
            TEST_SEND.with(|answers| *answers.borrow_mut() = Some(vec![Ok(())]));
            block_on(second.pump());
            TEST_SEND.with(|answers| {
                assert_eq!(
                    answers.borrow().as_ref().map(Vec::len),
                    Some(1),
                    "no copy was handed to the sender"
                );
                *answers.borrow_mut() = None;
            });

            owner::TEST_OWNER.set(true);
            reset_for_tests();
            crate::storage::write_print_queue("").unwrap();
        });
    }

    #[test]
    fn a_v1_stored_queue_is_discarded_with_a_notice() {
        in_runtime(|| {
            let _storage = reset_storage();
            crate::storage::write_print_queue("{\"version\":1,\"nextId\":2,\"jobs\":[]}").unwrap();
            let host = host();
            assert!(
                host.load_notice.contains("previous version"),
                "{}",
                host.load_notice
            );
            assert!(host.queue.list().unwrap().is_empty());
            // The old value is replaced by an empty v2 queue, never read again.
            let stored = crate::storage::read_print_queue().unwrap().unwrap();
            assert!(stored.contains("\"version\":2"), "{stored}");
            reset_for_tests();
            crate::storage::write_print_queue("").unwrap();
        });
    }

    #[test]
    fn the_sending_loop_reports_success_and_failure() {
        in_runtime(|| {
            // The loop saves the queue, and the native test storage is process-wide: hold the
            // settings lock so this test cannot race the other storage tests.
            let _guard = crate::storage::TEST_SETTINGS_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            reset_for_tests();
            crate::storage::write_print_queue("").unwrap();
            let host = host();
            let printer = "http://127.0.0.1:8632";
            for title in ["First", "Second"] {
                host.queue
                    .add_picture(
                        PictureJob::new(
                            bytes::Bytes::from_static(b"\x89PNG\r\n\x1a\n"),
                            MediaSize {
                                width: Um::from_mm(50),
                                length: Some(Um::from_mm(30)),
                            },
                            Dpi { x: 203, y: 203 },
                            1,
                            title,
                            PrinterId(printer.to_string()),
                        )
                        .with_contains_secrets(false),
                    )
                    .unwrap();
            }
            // A person released both; the loop sends the first, then the second fails.
            host.queue
                .print_all(
                    PrintScope::All,
                    ConfirmationToken::new(host.queue.revision()),
                )
                .unwrap();
            TEST_SEND.with(|answers| {
                *answers.borrow_mut() =
                    Some(vec![Ok(()), Err("remote-response-marker".to_string())]);
            });
            block_on(host.pump());
            let items = host.queue.list().unwrap();
            assert_eq!(items[0].state, QueueItemState::Completed);
            assert_eq!(items[1].state, QueueItemState::Failed);
            assert_eq!(
                items[1].failure.as_deref(),
                Some("The printer could not send this copy.")
            );
            assert!(!host.queue.to_json().contains("remote-response-marker"));
            assert!(!host.is_sending(), "the loop cleared its sending flag");
            TEST_SEND.with(|answers| *answers.borrow_mut() = None);
            reset_for_tests();
            crate::storage::write_print_queue("").unwrap();
        });
    }

    /// Android ends the whole process when it destroys the activity, so a restart is a new process
    /// reading the saved queue. Three labels were waiting and the first was on its way when it
    /// ended: the new queue lists three, none of them done, and sends nothing until a person
    /// releases it, with a token made after the restart.
    #[test]
    fn a_restarted_queue_lists_what_was_queued_and_sends_nothing_without_a_tap() {
        in_runtime(|| {
            let _storage = reset_storage();
            let before = host();
            for title in ["One", "Two", "Three"] {
                let job = PictureJob::new(
                    bytes::Bytes::from_static(b"\x89PNG\r\n\x1a\n"),
                    MediaSize {
                        width: Um::from_mm(50),
                        length: Some(Um::from_mm(30)),
                    },
                    Dpi { x: 203, y: 203 },
                    1,
                    title,
                    PrinterId("http://127.0.0.1:8632".to_string()),
                )
                .with_contains_secrets(false);
                before.queue.add_picture(job).unwrap();
            }
            let old = before.queue.revision();
            before
                .queue
                .print_all(PrintScope::All, ConfirmationToken::new(old))
                .unwrap();
            assert!(matches!(before.queue.next_copy(), WebStep::Send(_)));
            before.save();

            // The restart: a new process reads what the old one saved.
            reset_for_tests();
            let after = host();
            let items = after.queue.list().unwrap();
            assert_eq!(items.len(), 3, "all three are still listed");
            assert!(
                items.iter().all(|i| i.state == QueueItemState::Pending),
                "the copy that was on its way is not shown as printed: {items:?}"
            );
            assert!(
                after.queue.revision() != old,
                "an old answer is out of date"
            );

            TEST_SEND.with(|answers| *answers.borrow_mut() = Some(vec![Ok(()); 3]));
            block_on(after.pump());
            // A release made before the restart does not release anything after it.
            let _ = after
                .queue
                .print_all(PrintScope::All, ConfirmationToken::new(old));
            block_on(after.pump());
            TEST_SEND.with(|answers| {
                assert_eq!(
                    answers.borrow().as_ref().map(Vec::len),
                    Some(3),
                    "no copy was handed to the sender"
                );
                *answers.borrow_mut() = None;
            });
            reset_for_tests();
            crate::storage::write_print_queue("").unwrap();
        });
    }

    #[test]
    fn the_limits_are_the_web_ones() {
        assert_eq!(reyin_editor_core::queue::MAX_JOBS, 100);
        assert_eq!(reyin_editor_core::queue::MAX_COPIES, 99);
        assert_eq!(reyin_editor_core::queue::MAX_SNAPSHOT_BYTES, 2 << 20);
        let _ = WebQueue::new();
    }
}
