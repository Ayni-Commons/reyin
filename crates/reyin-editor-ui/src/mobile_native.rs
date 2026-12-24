//! The editor's side of the native host on iOS and Android.
//!
//! The app (`main`) installs one [`NativeHost`] before the first window. This module keeps it,
//! turns the app's folders into canonical paths the storage door uses, and runs the file picker:
//! the native side hands back the path of a copy of the chosen file, and Rust checks the path,
//! reads the copy with a size bound and deletes it on every outcome. Nothing a native call
//! returns is trusted.
//!
//! The save window is used on Android only (iOS saves into the app's Documents folder, which the
//! Files app shows), but its code builds on every phone build so the host tests run it.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use reyin_target::{AppPaths, ContentType, NativeError, NativeHost};

/// The folders of the app, canonical and created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Roots {
    /// Library, settings and the print queue (not visible to the person).
    pub(crate) support: PathBuf,
    /// Saved label files (visible in the Files app on iOS; unused on Android, which has no such
    /// folder and saves through the system save window).
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) documents: PathBuf,
    /// Where the picker puts the copy of a chosen file.
    pub(crate) picks: PathBuf,
}

static HOST: OnceLock<Arc<dyn NativeHost>> = OnceLock::new();
/// The Bluetooth side of the same native host. Nothing talks to it (and so nothing asks the
/// person for the Bluetooth permission) until they ask for Bluetooth printers.
static BLE: OnceLock<Arc<dyn reyin_transport_ble::HostBle>> = OnceLock::new();
static ROOTS: Mutex<Option<Roots>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    /// A test's own folders: tests run on their own threads and must not share one app folder.
    static TEST_ROOTS: std::cell::RefCell<Option<Roots>> = const { std::cell::RefCell::new(None) };
}

/// What the picker offers when a person opens a label.
const LABEL_TYPES: [ContentType; 1] = [ContentType::LabelJson];

/// What the picker offers when a person adds an image.
const IMAGE_TYPES: [ContentType; 2] = [ContentType::Png, ContentType::Jpeg];

/// Checks that each folder is absolute, creates it, and canonicalises it (iOS names one folder
/// both `/var/...` and `/private/var/...`).
pub(crate) fn roots_from(paths: &AppPaths) -> Result<Roots, String> {
    let ready = |path: &Path| -> Result<PathBuf, String> {
        if !path.is_absolute() {
            return Err("the app's folders are not usable".to_string());
        }
        std::fs::create_dir_all(path)
            .map_err(|_| "the app's folders are not usable".to_string())?;
        path.canonicalize()
            .map_err(|_| "the app's folders are not usable".to_string())
    };
    Ok(Roots {
        support: ready(&paths.support)?,
        documents: ready(&paths.documents)?,
        picks: ready(&paths.picks)?,
    })
}

/// Empties the picker's folder: copies left by an earlier run are never read again. Links are
/// removed as links, never followed.
fn sweep(picks: &Path) {
    let Ok(entries) = std::fs::read_dir(picks) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        let _ = if is_dir {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
    }
}

/// Installs the native host and learns the app's folders. Called once, by `main`, before the
/// window opens. The host answers `paths` on the calling thread (it is the one operation that
/// must work before the main loop runs), so waiting for it here cannot deadlock the UI.
///
/// # Errors
///
/// A sentence when the host was installed before, does not answer, or names unusable folders.
pub fn start(host: Arc<dyn NativeHost>) -> Result<(), String> {
    let paths = block_on(host.paths())
        .map_err(|e| format!("the app's folders could not be found ({e})"))?;
    let roots = roots_from(&paths)?;
    sweep(&roots.picks);
    HOST.set(host)
        .map_err(|_| "the native host is already installed".to_string())?;
    *ROOTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(roots);
    Ok(())
}

/// Installs the Bluetooth host, once, next to [`start`]. A second call changes nothing.
pub fn install_ble(ble: Arc<dyn reyin_transport_ble::HostBle>) {
    let _ = BLE.set(ble);
}

/// The Bluetooth host, when the app installed one.
pub(crate) fn ble() -> Option<Arc<dyn reyin_transport_ble::HostBle>> {
    BLE.get().cloned()
}

/// The app's folders; in a test build with no host, a throwaway folder per process.
pub(crate) fn roots() -> Result<Roots, String> {
    #[cfg(test)]
    if let Some(own) = TEST_ROOTS.with(|roots| roots.borrow().clone()) {
        return Ok(own);
    }
    let known = ROOTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(roots) = known {
        return Ok(roots);
    }
    #[cfg(test)]
    {
        // A test thread's own throwaway folders: tests must not share one app folder.
        let base = std::env::temp_dir().join(format!(
            "reyin-mobile-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let roots = roots_from(&AppPaths {
            support: base.join("support"),
            documents: base.join("documents"),
            picks: base.join("picks"),
        })?;
        TEST_ROOTS.with(|own| *own.borrow_mut() = Some(roots.clone()));
        Ok(roots)
    }
    #[cfg(not(test))]
    Err("the app's folders are not ready yet".to_string())
}

/// Points this test's folders somewhere else (tests only; the setting is per thread).
#[cfg(test)]
pub(crate) fn set_roots_for_tests(roots: Option<Roots>) {
    TEST_ROOTS.with(|own| *own.borrow_mut() = roots);
}

/// A minimal executor for the one launch-time call: polls, parking the thread between wakes.
fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    use std::task::{Context, Poll, Wake, Waker};
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
            return value;
        }
        std::thread::park();
    }
}

/// How many Back presses wait for the editor; more than this at once are dropped.
const BACK_QUEUE: usize = 2;

/// Back presses the editor has not read yet.
pub(crate) type BackEvents = tokio::sync::mpsc::Receiver<()>;

/// The listener for the native Back button and the queue it feeds. The listener runs on the
/// native main thread, so it only puts one message in the queue and returns: it never waits and
/// never touches a signal. A message that does not fit is dropped.
fn back_channel(
    on_gone: impl Fn() + Send + Sync + 'static,
) -> (Box<dyn Fn() + Send + Sync>, BackEvents) {
    let (sender, events) = tokio::sync::mpsc::channel(BACK_QUEUE);
    (
        Box::new(move || {
            // A full queue drops the press; a queue nobody reads any more must not turn Back into
            // a button that does nothing, so the app goes to the background as with no listener.
            if let Err(tokio::sync::mpsc::error::TrySendError::Closed(())) = sender.try_send(()) {
                on_gone();
            }
        }),
        events,
    )
}

/// The queue of Back presses, until the editor takes it.
static BACK_EVENTS: Mutex<Option<BackEvents>> = Mutex::new(None);

/// The listener the app registers with the native host for the Back button (`main`, on Android).
/// A press that comes before the editor reads the queue waits there (up to [`BACK_QUEUE`]). Call
/// it once.
pub fn back_listener() -> Box<dyn Fn() + Send + Sync> {
    let (listener, events) = back_channel(leave);
    *BACK_EVENTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(events);
    listener
}

/// The queue of Back presses; the editor takes it once, at start.
pub(crate) fn take_back_events() -> Option<BackEvents> {
    BACK_EVENTS.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Moves the app to the background, as Back does when nothing is open. It never ends the app:
/// Android ends the whole process when its activity is destroyed.
pub(crate) fn leave() {
    if let Some(host) = host() {
        host.leave();
    }
}

/// Tells the native side the page's colour so the system bars can match it (`0xRRGGBB`).
pub(crate) fn system_bars(page_rgb: u32) {
    if let Some(host) = host() {
        host.system_bars(page_rgb);
    }
}

/// The host, when the app installed one.
fn host() -> Option<&'static Arc<dyn NativeHost>> {
    HOST.get()
}

/// A file the person chose: its name for display and its bytes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Picked {
    pub(crate) name: String,
    pub(crate) bytes: Vec<u8>,
}

/// What a picker call gives back.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PickOutcome {
    /// The person closed the picker without a choice.
    Closed,
    /// The file, read and bounded.
    File(Picked),
}

/// The text shown when the picker or the copy fails. Never the native diagnostic.
pub(crate) const PICK_FAILED: &str = "Reyin could not open that file.";

/// Shows the system picker for label files and reads the chosen one.
pub(crate) async fn pick_label() -> Result<PickOutcome, String> {
    pick(&LABEL_TYPES).await
}

/// Shows the system picker for a PNG or JPEG and reads the chosen one (the caller checks the
/// picture itself).
pub(crate) async fn pick_image() -> Result<PickOutcome, String> {
    pick(&IMAGE_TYPES).await
}

async fn pick(types: &[ContentType]) -> Result<PickOutcome, String> {
    let Some(host) = host() else {
        return Err(PICK_FAILED.to_string());
    };
    let roots = roots()?;
    let pending = host.pick_file(types);
    // Dropping the future (the screen closed) cancels the native picker.
    match pending.answer.await {
        Ok(None) => Ok(PickOutcome::Closed),
        Ok(Some(path)) => read_pick(&roots.picks, &path).map(PickOutcome::File),
        Err(NativeError::Cancelled) => Ok(PickOutcome::Closed),
        Err(_) => Err(PICK_FAILED.to_string()),
    }
}

/// What a phone says when a label could not be written: no technical text, and never a folder
/// to check (a person cannot reach the app's own folders).
pub(crate) const SAVE_FAILED_PHONE: &str =
    "Not saved. Reyin could not write the label file. Try again.";
const SAVE_BUSY: &str = "Not saved. Another window is open: finish or close it, then save again.";
/// The suggested name when the label's own file name is not one the host accepts.
const FALLBACK_SAVE_NAME: &str = "label.reyin.json";

/// How a save window ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SavedLabel {
    /// The person closed the window: nothing was written.
    Closed,
    /// The label is where the person chose; `name` is the document's final name when the host
    /// gave an acceptable one.
    Saved { name: Option<String> },
}

/// A file Rust wrote for the host to copy. It is deleted when this is dropped, whether the save
/// ended or its future was dropped while the window was open.
struct Offered(PathBuf);

impl Drop for Offered {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Writes `text` to a new file in `picks`, for the host to copy where the person chooses.
fn offer(picks: &Path, text: &str) -> Result<Offered, String> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let path = picks.join(format!(
        "save-{}-{nanos}-{}.json",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    // `create_new` refuses an existing file or link, so nothing else is ever written through.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| SAVE_FAILED_PHONE.to_string())?;
    let offered = Offered(path);
    file.write_all(text.as_bytes())
        .map_err(|_| SAVE_FAILED_PHONE.to_string())?;
    Ok(offered)
}

/// Saves a label through the system save window, to the place the person chooses.
pub(crate) async fn save_label(file_name: &str, text: &str) -> Result<SavedLabel, String> {
    let Some(host) = host() else {
        return Err(SAVE_FAILED_PHONE.to_string());
    };
    let picks = roots().map_err(|_| SAVE_FAILED_PHONE.to_string())?.picks;
    save_label_with(host.as_ref(), &picks, file_name, text).await
}

/// [`save_label`] over a given host and picks folder. The answer is the person's, and every
/// failure is one plain sentence: what the host says is never shown.
pub(crate) async fn save_label_with(
    host: &dyn NativeHost,
    picks: &Path,
    file_name: &str,
    text: &str,
) -> Result<SavedLabel, String> {
    // A label the opener would refuse is not written.
    if text.len() > reyin_editor_core::store::MAX_FILE_BYTES {
        return Err(SAVE_FAILED_PHONE.to_string());
    }
    let name = reyin_target::SaveName::new(file_name)
        .or_else(|| reyin_target::SaveName::new(FALLBACK_SAVE_NAME))
        .ok_or_else(|| SAVE_FAILED_PHONE.to_string())?;
    let offered = offer(picks, text)?;
    // Dropping this future (the screen closed) cancels the window, and the copy goes with it.
    let answer = host.save_file(&offered.0, &name).answer.await;
    match answer {
        Ok(reyin_target::SaveAnswer::Saved { name }) => Ok(SavedLabel::Saved { name }),
        Ok(reyin_target::SaveAnswer::Closed) | Err(NativeError::Cancelled) => {
            Ok(SavedLabel::Closed)
        }
        Err(NativeError::Busy) => Err(SAVE_BUSY.to_string()),
        Err(_) => Err(SAVE_FAILED_PHONE.to_string()),
    }
}

/// The text of a native alert: control and bidirectional characters removed (they can reorder
/// what a person reads) and the whole capped, cutting on a character boundary. Names in it can
/// come from a picked file or a Bluetooth advertisement.
pub(crate) fn alert_text(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let refused = (c.is_control() && c != '\n')
            || ('\u{202A}'..='\u{202E}').contains(&c)
            || ('\u{2066}'..='\u{2069}').contains(&c);
        if refused {
            continue;
        }
        if out.len() + c.len_utf8() > reyin_target::MAX_CONFIRM_TEXT_BYTES {
            break;
        }
        out.push(c);
    }
    out
}

/// Asks the person in a native alert; anything but a "yes" (a refusal, a cancel, a missing host,
/// an error) is "no", so nothing is ever sent unseen. The page cannot answer it: the request
/// goes from Rust to native code and back, never through the web view.
#[cfg_attr(test, allow(dead_code))]
pub(crate) async fn confirm(title: &str, text: &str, yes: &str) -> bool {
    match host() {
        Some(host) => confirm_with(host.as_ref(), title, text, yes).await,
        None => false,
    }
}

/// [`confirm`] over a given host.
pub(crate) async fn confirm_with(
    host: &dyn NativeHost,
    title: &str,
    text: &str,
    yes: &str,
) -> bool {
    let Some(request) = reyin_target::ConfirmRequest::new(title, &alert_text(text), yes, "Cancel")
    else {
        return false;
    };
    // Dropping this future (the screen closed) dismisses the alert.
    matches!(host.confirm(&request).answer.await, Ok(true))
}

/// Reads the copy the native side delivered: it must be a regular file directly inside the
/// picks folder, never a link. The copy is deleted whatever the outcome.
pub(crate) fn read_pick(picks: &Path, path: &Path) -> Result<Picked, String> {
    let outcome = read_pick_checked(picks, path);
    remove_pick(picks, path);
    outcome
}

fn inside(picks: &Path, path: &Path) -> bool {
    path.parent()
        .and_then(|parent| parent.canonicalize().ok())
        .is_some_and(|parent| parent == picks)
}

fn read_pick_checked(picks: &Path, path: &Path) -> Result<Picked, String> {
    if !path.is_absolute() || !inside(picks, path) {
        return Err(PICK_FAILED.to_string());
    }
    // The file is opened without following a link and checked on the open file (a regular file),
    // so nothing can be swapped in between a check and the read.
    let limit = reyin_editor_core::store::MAX_FILE_BYTES as u64;
    let bytes = crate::storage::read_bounded_file(path, limit)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Picked {
        name: display_name(&name),
        bytes,
    })
}

/// Deletes the copy when it is a regular file inside the picks folder.
fn remove_pick(picks: &Path, path: &Path) {
    if path.is_absolute()
        && inside(picks, path)
        && path.symlink_metadata().is_ok_and(|m| !m.is_dir())
    {
        let _ = std::fs::remove_file(path);
    }
}

/// The host adds a 36-character identifier and a dash in front of the name; the person sees the
/// name they chose.
fn display_name(stored: &str) -> String {
    match stored.get(..37) {
        Some(prefix)
            if prefix.ends_with('-')
                && prefix[..36]
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() || c == '-') =>
        {
            stored[37..].to_string()
        }
        _ => stored.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reyin-pick-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("folder");
        dir.canonicalize().expect("canonical")
    }

    #[test]
    fn a_picked_copy_is_read_named_and_deleted() {
        let picks = folder("ok");
        let copy = picks.join("0b8e5c1a-2f4d-4e6a-9c3b-1d2e3f4a5b6c-sample.reyin.json");
        std::fs::write(&copy, b"{}").expect("copy");
        let got = read_pick(&picks, &copy).expect("read");
        assert_eq!(got.name, "sample.reyin.json");
        assert_eq!(got.bytes, b"{}");
        assert!(!copy.exists());
    }

    #[test]
    fn a_path_outside_the_picks_folder_is_refused_and_left_alone() {
        let picks = folder("in");
        let other = folder("out");
        let file = other.join("secret.txt");
        std::fs::write(&file, b"x").expect("file");
        assert!(read_pick(&picks, &file).is_err());
        assert!(
            file.exists(),
            "a file outside the picks folder is never deleted"
        );
        assert!(read_pick(&picks, Path::new("relative.json")).is_err());
        // A path that climbs out of the folder is outside it.
        let climbing = picks
            .join("..")
            .join(other.file_name().expect("name"))
            .join("secret.txt");
        assert!(read_pick(&picks, &climbing).is_err());
        assert!(file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_refused_and_its_target_is_kept() {
        let picks = folder("link");
        let other = folder("link-target");
        let target = other.join("real.json");
        std::fs::write(&target, b"{}").expect("target");
        let link = picks.join("link.json");
        std::os::unix::fs::symlink(&target, &link).expect("link");
        assert!(read_pick(&picks, &link).is_err());
        assert!(target.exists());
    }

    #[test]
    fn a_file_over_the_bound_is_refused_and_deleted() {
        let picks = folder("big");
        let copy = picks.join("big.json");
        let big = vec![b' '; reyin_editor_core::store::MAX_FILE_BYTES + 1];
        std::fs::write(&copy, big).expect("big");
        assert!(read_pick(&picks, &copy).is_err());
        assert!(!copy.exists(), "an oversize copy is deleted");
    }

    #[test]
    fn launch_empties_the_picks_folder() {
        let picks = folder("sweep");
        std::fs::write(picks.join("old.json"), b"{}").expect("old");
        std::fs::create_dir(picks.join("dir")).expect("dir");
        std::fs::write(picks.join("dir").join("inner"), b"x").expect("inner");
        sweep(&picks);
        assert_eq!(std::fs::read_dir(&picks).expect("read").count(), 0);
    }

    #[test]
    fn the_alert_text_loses_controls_and_bidirectional_marks_and_is_capped() {
        let cleaned = alert_text("Print 1 item\u{202E}evil\u{0}\u{7}\n2. A\u{2066}B");
        assert_eq!(cleaned, "Print 1 itemevil\n2. AB");
        let long = "é".repeat(reyin_target::MAX_CONFIRM_TEXT_BYTES);
        let capped = alert_text(&long);
        assert!(capped.len() <= reyin_target::MAX_CONFIRM_TEXT_BYTES);
        assert!(capped.chars().all(|c| c == 'é'));
    }

    /// A scripted host that answers the confirmation as told.
    struct Answers(Result<bool, NativeError>);

    impl NativeHost for Answers {
        fn paths(&self) -> reyin_target::NativeFuture<'_, Result<AppPaths, NativeError>> {
            Box::pin(async { Err(NativeError::Internal) })
        }
        fn pick_file(
            &self,
            _: &[ContentType],
        ) -> reyin_target::Pending<'_, Result<Option<PathBuf>, NativeError>> {
            reyin_target::Pending {
                id: reyin_target::RequestId::new(1),
                answer: Box::pin(async { Ok(None) }),
            }
        }
        fn confirm(
            &self,
            _: &reyin_target::ConfirmRequest,
        ) -> reyin_target::Pending<'_, Result<bool, NativeError>> {
            let answer = self.0;
            reyin_target::Pending {
                id: reyin_target::RequestId::new(2),
                answer: Box::pin(async move { answer }),
            }
        }
        fn cancel(&self, _: reyin_target::RequestId) {}
        fn open_url(
            &self,
            _: &reyin_target::ExternalUrl,
        ) -> reyin_target::NativeFuture<'_, Result<(), NativeError>> {
            Box::pin(async { Ok(()) })
        }
        fn save_file(
            &self,
            _: &Path,
            _: &reyin_target::SaveName,
        ) -> reyin_target::Pending<'_, Result<reyin_target::SaveAnswer, NativeError>> {
            reyin_target::Pending {
                id: reyin_target::RequestId::new(3),
                answer: Box::pin(async { Ok(reyin_target::SaveAnswer::Closed) }),
            }
        }
        fn leave(&self) {}
    }

    /// A host for the save window: it reads the file it is given at once (as the real one
    /// would), then answers as told, or never answers.
    struct Saving {
        answer: Option<Result<reyin_target::SaveAnswer, NativeError>>,
        seen: Mutex<Option<(PathBuf, String, Vec<u8>)>>,
    }

    impl Saving {
        fn new(answer: Option<Result<reyin_target::SaveAnswer, NativeError>>) -> Self {
            Self {
                answer,
                seen: Mutex::new(None),
            }
        }
    }

    impl NativeHost for Saving {
        fn paths(&self) -> reyin_target::NativeFuture<'_, Result<AppPaths, NativeError>> {
            Box::pin(async { Err(NativeError::Internal) })
        }
        fn pick_file(
            &self,
            _: &[ContentType],
        ) -> reyin_target::Pending<'_, Result<Option<PathBuf>, NativeError>> {
            reyin_target::Pending {
                id: reyin_target::RequestId::new(1),
                answer: Box::pin(async { Ok(None) }),
            }
        }
        fn confirm(
            &self,
            _: &reyin_target::ConfirmRequest,
        ) -> reyin_target::Pending<'_, Result<bool, NativeError>> {
            reyin_target::Pending {
                id: reyin_target::RequestId::new(2),
                answer: Box::pin(async { Ok(false) }),
            }
        }
        fn cancel(&self, _: reyin_target::RequestId) {}
        fn open_url(
            &self,
            _: &reyin_target::ExternalUrl,
        ) -> reyin_target::NativeFuture<'_, Result<(), NativeError>> {
            Box::pin(async { Ok(()) })
        }
        fn save_file(
            &self,
            source: &Path,
            name: &reyin_target::SaveName,
        ) -> reyin_target::Pending<'_, Result<reyin_target::SaveAnswer, NativeError>> {
            let bytes = std::fs::read(source).unwrap_or_default();
            *self.seen.lock().expect("seen") =
                Some((source.to_path_buf(), name.as_str().to_string(), bytes));
            let answer = self.answer.clone();
            reyin_target::Pending {
                id: reyin_target::RequestId::new(3),
                answer: Box::pin(async move {
                    match answer {
                        Some(answer) => answer,
                        None => std::future::pending().await,
                    }
                }),
            }
        }
        fn leave(&self) {}
    }

    fn saved(name: Option<&str>) -> Result<reyin_target::SaveAnswer, NativeError> {
        Ok(reyin_target::SaveAnswer::Saved {
            name: name.map(str::to_string),
        })
    }

    #[test]
    fn a_save_hands_the_host_a_copy_of_the_text_and_deletes_it_after_every_outcome() {
        let picks = folder("save");
        for (answer, expected) in [
            (saved(Some("a.reyin.json")), Ok(Some("a.reyin.json"))),
            (saved(None), Ok(Some(""))),
            (Ok(reyin_target::SaveAnswer::Closed), Ok(None)),
            (Err(NativeError::Cancelled), Ok(None)),
            (Err(NativeError::Internal), Err(())),
            (Err(NativeError::Busy), Err(())),
        ] {
            let host = Saving::new(Some(answer));
            let got = block_on(save_label_with(&host, &picks, "my.reyin.json", "{\"a\":1}"));
            match (got, expected) {
                (Ok(SavedLabel::Saved { name }), Ok(Some(want))) => {
                    assert_eq!(name.unwrap_or_default(), want);
                }
                (Ok(SavedLabel::Closed), Ok(None)) => {}
                (Err(message), Err(())) => {
                    assert!(
                        !message.to_lowercase().contains("folder"),
                        "a phone user is never told to check a folder: {message}"
                    );
                    // A failure is never worded as the person closing the window.
                    assert!(message.starts_with("Not saved."), "{message}");
                }
                (got, want) => panic!("{got:?} against {want:?}"),
            }
            let (path, name, bytes) = host.seen.lock().expect("seen").take().expect("asked");
            assert_eq!(name, "my.reyin.json");
            assert_eq!(bytes, b"{\"a\":1}");
            assert_eq!(
                path.parent(),
                Some(picks.as_path()),
                "inside the picks folder"
            );
            assert!(!path.exists(), "the copy is gone");
        }
    }

    #[test]
    fn a_save_dropped_while_the_window_is_open_leaves_no_copy() {
        use std::task::{Context, Poll, Waker};
        let picks = folder("save-drop");
        let host = Saving::new(None);
        let mut future = Box::pin(save_label_with(&host, &picks, "x.reyin.json", "{}"));
        assert!(matches!(
            future
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Pending
        ));
        let (path, _, _) = host.seen.lock().expect("seen").take().expect("asked");
        assert!(
            path.exists(),
            "the host still needs it while the window is open"
        );
        drop(future);
        assert!(!path.exists(), "dropping the request deletes the copy");
    }

    #[test]
    fn a_name_the_host_cannot_take_becomes_the_plain_one_and_a_huge_label_is_refused() {
        let picks = folder("save-name");
        let host = Saving::new(Some(Ok(reyin_target::SaveAnswer::Closed)));
        block_on(save_label_with(&host, &picks, &"n".repeat(300), "{}")).expect("answered");
        let (_, name, _) = host.seen.lock().expect("seen").take().expect("asked");
        assert_eq!(name, "label.reyin.json");
        let big = " ".repeat(reyin_editor_core::store::MAX_FILE_BYTES + 1);
        let host = Saving::new(Some(Ok(reyin_target::SaveAnswer::Closed)));
        assert!(block_on(save_label_with(&host, &picks, "x.reyin.json", &big)).is_err());
        assert!(
            host.seen.lock().expect("seen").is_none(),
            "nothing was offered"
        );
        assert_eq!(std::fs::read_dir(&picks).expect("read").count(), 0);
    }

    #[test]
    fn only_a_yes_from_the_native_alert_is_a_yes() {
        assert!(block_on(confirm_with(
            &Answers(Ok(true)),
            "Print",
            "Print 1 label?",
            "Print"
        )));
        for answer in [
            Ok(false),
            Err(NativeError::Cancelled),
            Err(NativeError::Busy),
            Err(NativeError::Internal),
        ] {
            assert!(!block_on(confirm_with(
                &Answers(answer),
                "Print",
                "Print 1 label?",
                "Print"
            )));
        }
    }

    #[test]
    fn unusable_folders_are_refused() {
        let base = folder("roots");
        let bad = AppPaths {
            support: PathBuf::from("relative"),
            documents: base.join("d"),
            picks: base.join("p"),
        };
        assert!(roots_from(&bad).is_err());
        let good = AppPaths {
            support: base.join("s"),
            documents: base.join("d"),
            picks: base.join("p"),
        };
        let roots = roots_from(&good).expect("roots");
        assert!(roots.support.is_absolute() && roots.picks.is_dir());
    }

    #[test]
    fn back_presses_wait_a_few_deep_and_the_rest_are_dropped() {
        let (listener, mut events) = back_channel(|| {});
        for _ in 0..10 {
            listener();
        }
        let mut waiting = 0;
        while events.try_recv().is_ok() {
            waiting += 1;
        }
        assert_eq!(waiting, BACK_QUEUE);
        // The queue is free again once the editor has read it.
        listener();
        assert!(events.try_recv().is_ok());
    }

    /// A press counter for the "nobody reads" fallback.
    fn counted() -> (
        Arc<std::sync::atomic::AtomicUsize>,
        impl Fn() + Send + Sync + 'static,
    ) {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let again = count.clone();
        (count, move || {
            again.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
    }

    #[test]
    fn a_press_nobody_will_read_moves_the_app_to_the_background() {
        use std::sync::atomic::Ordering::SeqCst;
        let (left, on_left) = counted();
        let (listener, queue) = back_channel(on_left);
        listener();
        assert_eq!(left.load(SeqCst), 0, "the editor still reads");
        // The editor's reader is gone: Back must not become a button that does nothing.
        drop(queue);
        listener();
        assert_eq!(left.load(SeqCst), 1);
    }

    #[test]
    fn a_full_queue_drops_the_press_without_leaving() {
        use std::sync::atomic::Ordering::SeqCst;
        let (left, on_left) = counted();
        let (listener, _queue) = back_channel(on_left);
        for _ in 0..10 {
            listener();
        }
        assert_eq!(left.load(SeqCst), 0);
    }

    #[test]
    fn the_display_name_drops_only_the_host_prefix() {
        assert_eq!(display_name("plain.json"), "plain.json");
        assert_eq!(
            display_name("0b8e5c1a-2f4d-4e6a-9c3b-1d2e3f4a5b6c-a-b.json"),
            "a-b.json"
        );
    }
}
