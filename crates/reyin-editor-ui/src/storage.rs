//! Where the editor keeps the user's library and saved labels.
//!
//! - Desktop: the library is `<data dir>/Reyin/library.json`; a saved label goes to
//!   `<documents>/Reyin/<name>.reyin.json` (the path is shown to the user).
//! - Web: the library is in the browser's local storage; a saved label is offered
//!   as a download.
//! - Anywhere else (tests on the host with the web feature): an in-memory store.

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
use crate::capture::RawStore as _;
use reyin_editor_core::store::UserLibrary;

/// Load the user's library; a missing or unreadable library is an empty one
/// (the reason is returned so the UI can say it).
pub(crate) fn load_library() -> (UserLibrary, Option<String>) {
    match read_library_text() {
        Ok(text) => match UserLibrary::from_json(&text) {
            Ok(lib) => (lib, None),
            Err(e) => {
                // Keep the unreadable library: the next save would replace it.
                let kept = backup_library_text(&text);
                (
                    UserLibrary::new(),
                    Some(format!(
                        "Your saved presets could not be read ({e}). {kept}"
                    )),
                )
            }
        },
        Err(e) => (UserLibrary::new(), Some(e)),
    }
}

/// Read the user's library and change nothing: unlike [`load_library`], an
/// unreadable library is not backed up here, only reported. For a reader that
/// is not the library's owner (Settings shows the saved printer setups).
pub(crate) fn read_library() -> Result<UserLibrary, String> {
    let text = read_library_text()?;
    UserLibrary::from_json(&text).map_err(|e| e.to_string())
}

/// Opens `path` for reading without following a link in its last part, and only when what was
/// opened is a regular file (checked on the open file, so nothing can change between the check
/// and the read).
#[cfg(kind_mobile)]
pub(crate) fn open_regular(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

/// Reads a regular file of at most `limit` bytes as UTF-8 text; a longer file is an error.
#[cfg(kind_mobile)]
fn read_text_bounded(path: &std::path::Path, limit: u64) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut text = String::new();
    open_regular(path)?
        .take(limit.saturating_add(1))
        .read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the file is too large",
        ));
    }
    Ok(text)
}

/// The most a stored library, queue or setting file may hold.
#[cfg(kind_mobile)]
const MAX_STORED_BYTES: u64 = reyin_editor_core::store::MAX_FILE_BYTES as u64;

/// Read only up to the allowed bytes, even if a selected file grows.
#[cfg(any(feature = "desktop", kind_mobile))]
pub(crate) fn read_bounded_file(path: &std::path::Path, limit: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    #[cfg(kind_mobile)]
    let file = open_regular(path).map_err(|_| "Reyin could not open that file.")?;
    #[cfg(not(kind_mobile))]
    let file = std::fs::File::open(path).map_err(|_| "Reyin could not open that file.")?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| "Reyin could not read that file.")?;
    if bytes.len() as u64 > limit {
        return Err("The selected file is larger than 8 MiB.".into());
    }
    Ok(bytes)
}

/// Save the user's library.
pub(crate) fn save_library(lib: &UserLibrary) -> Result<(), String> {
    let text = lib.to_json();
    if text.len() > reyin_editor_core::store::MAX_FILE_BYTES {
        return Err(
            "The template library is full. Remove a template or use smaller images.".into(),
        );
    }
    write_library_text(&text)
}

#[cfg(all(feature = "desktop", test))]
thread_local! {
    /// Desktop tests point app data and documents at one throwaway directory. The root belongs
    /// to the test's own thread, so a test that holds no lock never writes into another test's folder.
    static TEST_ROOT: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(feature = "desktop", test))]
fn desktop_test_root() -> Option<std::path::PathBuf> {
    TEST_ROOT.with(|root| root.borrow().clone())
}

/// Point the desktop settings at a throwaway root for a test (tests only).
#[cfg(all(test, feature = "desktop"))]
pub(crate) fn set_test_root(root: Option<std::path::PathBuf>) {
    TEST_ROOT.with(|cell| *cell.borrow_mut() = root);
}

#[cfg(all(test, feature = "desktop"))]
thread_local! {
    /// Fails the next settings write after the temporary file is written and
    /// before the rename, so a test can prove an interrupted save keeps the old
    /// value (a truncating `fs::write` would already have destroyed it).
    static FAIL_BEFORE_SETTING_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Fail the next desktop settings write just before its rename (tests only).
#[cfg(all(test, feature = "desktop"))]
pub(crate) fn fail_next_setting_rename() {
    FAIL_BEFORE_SETTING_RENAME.with(|flag| flag.set(true));
}

#[cfg(all(test, feature = "desktop"))]
thread_local! {
    /// Fails the next library write after the temporary file is written and
    /// before the rename, so a test can prove a failed save keeps the old
    /// library file (a truncating `fs::write` would have destroyed it).
    static FAIL_BEFORE_LIBRARY_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Fail the next desktop library write just before its rename (tests only).
#[cfg(all(test, feature = "desktop"))]
pub(crate) fn fail_next_library_rename() {
    FAIL_BEFORE_LIBRARY_RENAME.with(|flag| flag.set(true));
}

/// Writes `text` to a temporary file beside `path` and renames it over `path`, so a crash or a
/// refused write never leaves half a file or destroys the old one. `interrupted` is a test hook
/// asked after the temporary file is written and before the rename.
#[cfg(any(feature = "desktop", kind_mobile))]
fn write_atomic(
    path: &std::path::Path,
    tmp_extension: &str,
    text: &str,
    interrupted: impl FnOnce() -> bool,
) -> Result<(), String> {
    use std::io::Write as _;
    // Two writers of one file (a test, a second thread) never share a temporary file.
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!(
        "{tmp_extension}.{}.{serial}.tmp",
        std::process::id()
    ));
    let written = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", tmp.display()));
    }
    if interrupted() {
        let _ = std::fs::remove_file(&tmp);
        return Err("the save was interrupted before the rename".to_string());
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot save {}: {e}", path.display())
    })?;
    // Make the rename itself durable (POSIX; a directory handle cannot be opened on Windows,
    // where the rename is already ordered): saved work must survive a power cut.
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Ok(dir) = std::fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Saves a label file in `dir`, never over an existing file (a `-2`, `-3`, ... is added);
/// returns where it went.
#[cfg(any(feature = "desktop", all(kind_mobile, not(target_os = "android"))))]
fn save_label_in(dir: &std::path::Path, file_name: &str, text: &str) -> Result<String, String> {
    use std::io::Write as _;
    let ext = format!(".{}", reyin_editor_core::store::LABEL_EXTENSION);
    let stem = file_name.strip_suffix(&ext).unwrap_or(file_name);
    for n in 1..1000 {
        let name = if n == 1 {
            format!("{stem}{ext}")
        } else {
            format!("{stem}-{n}{ext}")
        };
        let path = dir.join(name);
        // create_new refuses an existing file, so nothing is ever overwritten.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                f.write_all(text.as_bytes())
                    .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                return Ok(path.display().to_string());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot write {}: {e}", path.display())),
        }
    }
    Err("too many files with this name; rename the label".to_string())
}

#[cfg(feature = "desktop")]
fn reyin_dir(base: Option<std::path::PathBuf>, what: &str) -> Result<std::path::PathBuf, String> {
    #[cfg(test)]
    let base: Option<std::path::PathBuf> = desktop_test_root().or(base);
    let dir = base
        .ok_or_else(|| format!("this computer has no {what} folder"))?
        .join("Reyin");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

#[cfg(feature = "desktop")]
fn library_path() -> Result<std::path::PathBuf, String> {
    Ok(reyin_dir(dirs::data_dir(), "app data")?.join("library.json"))
}

#[cfg(feature = "desktop")]
fn read_library_text() -> Result<String, String> {
    let path = library_path()?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

#[cfg(feature = "desktop")]
fn write_library_text(text: &str) -> Result<(), String> {
    write_atomic(&library_path()?, "json", text, || {
        #[cfg(all(test, feature = "desktop"))]
        {
            FAIL_BEFORE_LIBRARY_RENAME.with(|flag| flag.replace(false))
        }
        #[cfg(not(all(test, feature = "desktop")))]
        false
    })
}

/// Copy an unreadable library aside; returns a sentence saying where.
#[cfg(feature = "desktop")]
fn backup_library_text(text: &str) -> String {
    match library_path() {
        Ok(path) => {
            let backup = path.with_extension("json.bak");
            match std::fs::write(&backup, text) {
                Ok(()) => format!("A copy was kept at {}.", backup.display()),
                Err(e) => format!("No copy could be kept ({e}); saving a preset will replace it."),
            }
        }
        Err(e) => format!("No copy could be kept ({e})."),
    }
}

/// Save a label file in `<documents>/Reyin`, never over an existing file (a
/// `-2`, `-3`, ... is added); returns where it went.
#[cfg(feature = "desktop")]
pub(crate) fn save_label_file(file_name: &str, text: &str) -> Result<String, String> {
    let dir = reyin_dir(dirs::document_dir().or_else(dirs::home_dir), "documents")?;
    save_label_in(&dir, file_name, text)
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
const LIBRARY_KEY: &str = "reyin.library";

/// What the web build keeps its settings, library and queue in: the browser's local storage, or,
/// on a capture page, an in-memory stand-in (see `capture`).
#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
type Store = crate::capture::Backend<web_sys::Storage>;

/// The one door to browser storage: every read and write of the web build goes through here, so
/// a capture page (which gets the stand-in, never an error) never reaches `Storage`.
#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn local_storage() -> Result<Store, String> {
    crate::capture::open_store(crate::capture::active(), || {
        web_sys::window().and_then(|w| w.local_storage().ok().flatten())
    })
    .ok_or_else(|| "this browser does not allow saving (local storage is off)".to_string())
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn read_library_text() -> Result<String, String> {
    Ok(local_storage()?
        .get_item(LIBRARY_KEY)
        .ok()
        .flatten()
        .unwrap_or_default())
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn backup_library_text(text: &str) -> String {
    match local_storage().and_then(|s| {
        s.set_item("reyin.library.bak", text)
            .map_err(|_| "storage full".to_string())
    }) {
        Ok(()) => "A copy was kept in this browser.".to_string(),
        Err(e) => format!("No copy could be kept ({e})."),
    }
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn write_library_text(text: &str) -> Result<(), String> {
    local_storage()?
        .set_item(LIBRARY_KEY, text)
        .map_err(|_| "the browser refused to save (storage full?)".to_string())
}

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
static MEMORY: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
fn read_library_text() -> Result<String, String> {
    Ok(MEMORY.lock().map(|g| g.clone()).unwrap_or_default())
}

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
fn backup_library_text(_text: &str) -> String {
    String::new()
}

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
fn write_library_text(text: &str) -> Result<(), String> {
    let mut guard = MEMORY
        .lock()
        .map_err(|_| "storage is unavailable".to_string())?;
    *guard = text.to_string();
    Ok(())
}

// ---- The iOS and Android app: files in the app's own folders ---------------------------------
//
// The folders come from the native host once at launch (`mobile_native`). Library, settings and
// the print queue live in the support folder, which the person never sees; saved labels go to
// the documents folder (the Files app on iOS). Documents can be changed from outside the app, so
// nothing read from it is trusted (a label is opened like any picked file).

#[cfg(kind_mobile)]
fn mobile_support() -> Result<std::path::PathBuf, String> {
    crate::mobile_native::roots().map(|roots| roots.support)
}

#[cfg(kind_mobile)]
fn read_library_text() -> Result<String, String> {
    let path = mobile_support()?.join("library.json");
    match read_text_bounded(&path, MAX_STORED_BYTES) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("cannot read the library: {e}")),
    }
}

#[cfg(kind_mobile)]
fn write_library_text(text: &str) -> Result<(), String> {
    write_atomic(
        &mobile_support()?.join("library.json"),
        "json",
        text,
        || false,
    )
}

#[cfg(kind_mobile)]
fn backup_library_text(text: &str) -> String {
    match mobile_support() {
        Ok(dir) => match std::fs::write(dir.join("library.json.bak"), text) {
            Ok(()) => "A copy was kept in the app's folder.".to_string(),
            Err(e) => format!("No copy could be kept ({e}); saving a preset will replace it."),
        },
        Err(e) => format!("No copy could be kept ({e})."),
    }
}

/// Save a label file in the documents folder, never over an existing file (a `-2`, `-3`, ...
/// is added); returns where it went.
///
/// Not built for Android: it has no documents folder the person can reach, so a label is saved
/// only through the system save window, to the place the person picks (`mobile_native`). No
/// label is ever written into the app's own folder, and the "last saved" setting stays empty.
#[cfg(all(kind_mobile, not(target_os = "android")))]
pub(crate) fn save_label_file(file_name: &str, text: &str) -> Result<String, String> {
    let documents = crate::mobile_native::roots()?.documents;
    save_label_in(&documents, file_name, text)
}

#[cfg(kind_mobile)]
fn read_print_queue_text() -> Result<Option<String>, String> {
    let path = mobile_support()?.join(PRINT_QUEUE_FILE);
    match read_text_bounded(&path, MAX_STORED_BYTES) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read the queue: {e}")),
    }
}

#[cfg(kind_mobile)]
fn set_aside_print_queue_text() -> String {
    let kept = mobile_support().and_then(|dir| {
        std::fs::copy(
            dir.join(PRINT_QUEUE_FILE),
            dir.join("print-queue.v2.json.bad"),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    });
    match kept {
        Ok(()) => "A copy was kept in the app's folder.".to_string(),
        Err(e) => format!("No copy could be kept ({e})."),
    }
}

#[cfg(kind_mobile)]
fn write_print_queue_text(text: &str) -> Result<(), String> {
    write_atomic(
        &mobile_support()?.join(PRINT_QUEUE_FILE),
        "json",
        text,
        || false,
    )
}

/// The print queue's file in the support folder (the web owner's v2 text).
#[cfg(kind_mobile)]
const PRINT_QUEUE_FILE: &str = "print-queue.v2.json";

/// A setting's file name: the name is ours, but a name with a separator never leaves the folder.
#[cfg(kind_mobile)]
fn mobile_setting_path(name: &str) -> Result<std::path::PathBuf, String> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) || name.starts_with('.') {
        return Err("that setting name is not allowed".to_string());
    }
    Ok(mobile_support()?.join(format!("{name}.setting")))
}

#[cfg(kind_mobile)]
fn read_setting_text(name: &str) -> Option<String> {
    read_text_bounded(&mobile_setting_path(name).ok()?, MAX_STORED_BYTES).ok()
}

#[cfg(kind_mobile)]
fn read_setting_text_checked(name: &str) -> Result<Option<String>, String> {
    let path = mobile_setting_path(name)?;
    match read_text_bounded(&path, MAX_STORED_BYTES) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // An I/O error, or content that is not UTF-8.
        Err(e) => Err(format!("cannot read the setting: {e}")),
    }
}

#[cfg(kind_mobile)]
fn write_setting_text(name: &str, value: &str) -> Result<(), String> {
    write_atomic(&mobile_setting_path(name)?, "setting", value, || false)
}

/// A `data:` link that downloads `text` as a file (web).
#[cfg(not(any(feature = "desktop", kind_mobile)))]
pub(crate) fn download_href(text: &str) -> String {
    use base64::Engine as _;
    format!(
        "data:application/json;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(text)
    )
}

// ---- The print queue ---------------------------------------------------------------------------
//
// The browser queue survives a reload through local storage. The desktop owner keeps
// its own records through the host.

/// The stored print queue: `Ok(None)` when there is none, `Err` when something
/// is stored but cannot be read (never treated as empty; the caller sets it
/// aside with [`set_aside_print_queue`] before the next save replaces it).
#[cfg(not(feature = "desktop"))]
pub(crate) fn read_print_queue() -> Result<Option<String>, String> {
    Ok(read_print_queue_text()?.filter(|text| !text.trim().is_empty()))
}

/// Keep a copy of a stored queue that cannot be used, so the next save does not
/// destroy it. Returns a sentence saying where the copy is, or that none was kept.
#[cfg(not(feature = "desktop"))]
pub(crate) fn set_aside_print_queue() -> String {
    set_aside_print_queue_text()
}

/// Keep the print queue. The error says why it could not be kept.
#[cfg(not(feature = "desktop"))]
pub(crate) fn write_print_queue(text: &str) -> Result<(), String> {
    write_print_queue_text(text)
}

/// Locate the retired desktop queue without opening it or creating an app-data folder.
#[cfg(feature = "desktop")]
pub(crate) fn retired_queue_file() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    let base = desktop_test_root();
    #[cfg(not(test))]
    let base = dirs::data_dir();
    let path = base?.join("Reyin").join("print-queue.json");
    match path.symlink_metadata() {
        Ok(_) => Some(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        // Keep the notice available if the file could not be checked.
        Err(_) => Some(path),
    }
}

#[cfg(feature = "desktop")]
pub(crate) fn discard_retired_queue(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
const PRINT_QUEUE_KEY: &str = "reyin.print-queue";

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn read_print_queue_text() -> Result<Option<String>, String> {
    local_storage()?
        .get_item(PRINT_QUEUE_KEY)
        .map_err(|_| "the browser refused to read its storage".to_string())
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn set_aside_print_queue_text() -> String {
    let kept = local_storage().and_then(|storage| {
        let text = storage
            .get_item(PRINT_QUEUE_KEY)
            .ok()
            .flatten()
            .unwrap_or_default();
        storage
            .set_item("reyin.print-queue.bad", &text)
            .map_err(|_| "storage full".to_string())
    });
    match kept {
        Ok(()) => "A copy was kept in this browser.".to_string(),
        Err(e) => format!("No copy could be kept ({e})."),
    }
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn write_print_queue_text(text: &str) -> Result<(), String> {
    local_storage()?
        .set_item(PRINT_QUEUE_KEY, text)
        .map_err(|_| "the browser refused to save (its storage may be full)".to_string())
}

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
static QUEUE_MEMORY: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
fn read_print_queue_text() -> Result<Option<String>, String> {
    QUEUE_MEMORY
        .lock()
        .map(|g| Some(g.clone()))
        .map_err(|_| "storage is unavailable".to_string())
}

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
fn set_aside_print_queue_text() -> String {
    String::new()
}

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
fn write_print_queue_text(text: &str) -> Result<(), String> {
    let mut guard = QUEUE_MEMORY
        .lock()
        .map_err(|_| "storage is unavailable".to_string())?;
    *guard = text.to_string();
    Ok(())
}

/// The settings storage is process-wide; tests that write it hold this lock.
#[cfg(test)]
pub(crate) static TEST_SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Read a small named setting (for example the UI scale); `None` when unset or unreadable.
pub(crate) fn read_setting(name: &str) -> Option<String> {
    read_setting_text(name).filter(|t| !t.trim().is_empty())
}

/// [`read_setting`] for a caller that must tell "nothing is stored" from "what
/// is stored could not be read" (a setting whose loss matters must not be
/// written over just because one read failed). `Ok(None)` when nothing is
/// stored (or only blank text); `Err` with the reason when the storage could
/// not be read or the content is not text.
pub(crate) fn read_setting_checked(name: &str) -> Result<Option<String>, String> {
    Ok(read_setting_text_checked(name)?.filter(|t| !t.trim().is_empty()))
}

/// Remember a small named setting between runs. Errors are ignored: a setting
/// that cannot be kept only means the default is used next time. A caller for
/// whom the default is not acceptable (the printer setup) uses
/// [`try_write_setting`] and says so.
pub(crate) fn write_setting(name: &str, value: &str) {
    let _ = try_write_setting(name, value);
}

/// [`write_setting`] with the reason it could not be kept, for a setting whose
/// loss the person must be told about.
pub(crate) fn try_write_setting(name: &str, value: &str) -> Result<(), String> {
    write_setting_text(name, value)
}

#[cfg(feature = "desktop")]
fn setting_path(name: &str) -> Result<std::path::PathBuf, String> {
    // Tests never touch the real settings folder: an unset test root falls back
    // to a throwaway directory, so a test run cannot leave a stored theme or
    // dark style behind for the app.
    #[cfg(test)]
    let base = Some(desktop_test_root().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("reyin-test-settings-{}", std::process::id()))
    }));
    #[cfg(not(test))]
    let base = dirs::data_dir();
    Ok(reyin_dir(base, "app data")?.join(format!("{name}.setting")))
}

#[cfg(feature = "desktop")]
fn read_setting_text(name: &str) -> Option<String> {
    std::fs::read_to_string(setting_path(name).ok()?).ok()
}

#[cfg(feature = "desktop")]
fn read_setting_text_checked(name: &str) -> Result<Option<String>, String> {
    let path = setting_path(name)?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // An I/O error, or content that is not UTF-8.
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

#[cfg(feature = "desktop")]
fn write_setting_text(name: &str, value: &str) -> Result<(), String> {
    // A temporary file and a rename, so an interrupted or refused write never leaves a half
    // setting or destroys the previous value: a printer setup must not be lost to a failed save.
    write_atomic(&setting_path(name)?, "setting", value, || {
        #[cfg(all(test, feature = "desktop"))]
        {
            FAIL_BEFORE_SETTING_RENAME.with(|flag| flag.replace(false))
        }
        #[cfg(not(all(test, feature = "desktop")))]
        false
    })
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn read_setting_text(name: &str) -> Option<String> {
    local_storage()
        .ok()?
        .get_item(&format!("reyin.{name}"))
        .ok()
        .flatten()
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn read_setting_text_checked(name: &str) -> Result<Option<String>, String> {
    local_storage()?
        .get_item(&format!("reyin.{name}"))
        .map_err(|_| "the browser refused to read what was saved".to_string())
}

#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
fn write_setting_text(name: &str, value: &str) -> Result<(), String> {
    local_storage()?
        .set_item(&format!("reyin.{name}"), value)
        .map_err(|_| "the browser refused to save".to_string())
}

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
static SETTINGS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
fn read_setting_text(name: &str) -> Option<String> {
    let g = SETTINGS.lock().ok()?;
    g.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
fn read_setting_text_checked(name: &str) -> Result<Option<String>, String> {
    let g = SETTINGS
        .lock()
        .map_err(|_| "storage is unavailable".to_string())?;
    Ok(g.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()))
}

#[cfg(all(
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
fn write_setting_text(name: &str, value: &str) -> Result<(), String> {
    let mut g = SETTINGS
        .lock()
        .map_err(|_| "storage is unavailable".to_string())?;
    g.retain(|(k, _)| k != name);
    g.push((name.to_string(), value.to_string()));
    Ok(())
}

#[cfg(all(
    test,
    not(feature = "desktop"),
    not(target_arch = "wasm32"),
    not(kind_mobile)
))]
mod tests {
    use super::*;

    /// The in-memory backend (the host test build) round-trips the existing
    /// library format and keeps a damaged file's message so the UI can say why
    /// it started empty. Desktop and browser use the same format and messages.
    #[test]
    fn the_library_round_trips_and_a_damaged_one_starts_empty() {
        {
            let mut lib = UserLibrary::new();
            lib.save_preset(
                "Test label",
                "round trip",
                crate::test_label_document(40_000, 30_000),
                Default::default(),
            )
            .expect("save a preset");
            save_library(&lib).expect("write the library");
            let (loaded, problem) = load_library();
            assert!(problem.is_none());
            assert_eq!(loaded.presets.len(), 1);
            assert_eq!(loaded.presets[0].name, "Test label");
            // A damaged file is not lost silently: the next load starts empty
            // and reports the problem (and keeps a backup where the platform can).
            write_library_text("{not json").expect("write damaged text");
            let (empty, problem) = load_library();
            assert!(empty.presets.is_empty());
            assert!(problem.is_some(), "the load problem is reported");
        }
    }
}

/// Desktop storage on a throwaway directory: the real file paths, atomic
/// library write, backup and never-overwrite label save.
#[cfg(all(test, feature = "desktop"))]
mod desktop_tests {
    use super::*;

    #[test]
    fn retiring_a_desktop_queue_discards_only_the_old_file() {
        let _guard = TEST_SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().expect("test app data");
        set_test_root(Some(root.path().to_path_buf()));
        let app = root.path().join("Reyin");
        assert!(retired_queue_file().is_none());
        assert!(!app.exists(), "looking for the old file is read-only");

        std::fs::create_dir(&app).expect("create app data");
        let old = app.join("print-queue.json");
        let library = app.join("library.json");
        std::fs::write(&library, "keep").expect("write current library");
        std::fs::create_dir(&old).expect("create a conflicting directory");
        assert_eq!(retired_queue_file().as_deref(), Some(old.as_path()));
        assert!(discard_retired_queue(&old).is_err(), "directory must stay");
        std::fs::remove_dir(&old).expect("remove the conflicting directory");

        std::fs::write(&old, "not a queue document").expect("write old queue");
        let path = retired_queue_file().expect("show the discard notice");
        discard_retired_queue(&path).expect("discard the old file");
        discard_retired_queue(&path).expect("repeated discard is safe");
        assert!(retired_queue_file().is_none(), "notice is now retired");
        assert_eq!(
            std::fs::read_to_string(&library).expect("read current library"),
            "keep"
        );
        set_test_root(None);
    }

    #[test]
    fn desktop_library_and_label_files_round_trip_in_a_temp_dir() {
        // The test root is process-wide; the read-only settings test uses it too.
        let _guard = TEST_SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root =
            std::env::temp_dir().join(format!("reyin-wp1205-storage-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp root");
        set_test_root(Some(root.clone()));

        let mut lib = UserLibrary::new();
        lib.save_preset(
            "Desktop test",
            "round trip",
            crate::test_label_document(40_000, 30_000),
            Default::default(),
        )
        .expect("save a preset");
        save_library(&lib).expect("write the library");
        let library_file = root.join("Reyin").join("library.json");
        assert!(library_file.is_file(), "the library file exists");
        let (loaded, problem) = load_library();
        assert!(problem.is_none());
        assert_eq!(loaded.presets.len(), 1);

        // A label file is never overwritten: the second save gets a -2 name.
        let first = save_label_file("label.reyin.json", "{}").expect("first save");
        let second = save_label_file("label.reyin.json", "{}").expect("second save");
        assert!(first.ends_with(".reyin.json"));
        assert!(second.contains("-2.reyin.json"), "{second}");
        assert!(std::path::Path::new(&first).is_file());
        assert!(std::path::Path::new(&second).is_file());

        // A damaged library is copied aside and the load reports it.
        std::fs::write(&library_file, "{not json").expect("damage the library");
        let (empty, problem) = load_library();
        assert!(empty.presets.is_empty());
        assert!(problem.is_some(), "the load problem is reported");
        assert!(root.join("Reyin").join("library.json.bak").is_file());

        set_test_root(None);
        std::fs::remove_dir_all(&root).ok();
        let _ = (first, second);
    }

    /// Reading the library writes nothing (startup must not touch the person's
    /// file), and a library save that fails keeps the old file byte for byte.
    #[test]
    fn loading_writes_nothing_and_a_failed_library_write_keeps_the_old_file() {
        let _guard = TEST_SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("reyin-library-fail-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp root");
        set_test_root(Some(root.clone()));
        let library_file = root.join("Reyin").join("library.json");

        // Startup with no library: reading does not create one.
        let (empty, problem) = load_library();
        assert!(problem.is_none());
        assert!(empty.presets.is_empty());
        assert!(!library_file.exists(), "a load creates no library file");

        // One save, then a save that fails before the rename.
        let mut lib = UserLibrary::new();
        lib.save_preset(
            "Kept",
            "",
            crate::test_label_document(40_000, 30_000),
            Default::default(),
        )
        .expect("saved");
        save_library(&lib).expect("write");
        let before = std::fs::read_to_string(&library_file).expect("read");
        lib.save_preset(
            "Second",
            "",
            crate::test_label_document(40_000, 30_000),
            Default::default(),
        )
        .expect("saved");
        fail_next_library_rename();
        assert!(save_library(&lib).is_err(), "the interrupted save fails");
        assert_eq!(
            std::fs::read_to_string(&library_file).expect("read"),
            before,
            "the old library file is whole"
        );
        // Reading it again writes nothing either.
        let (loaded, problem) = load_library();
        assert!(problem.is_none());
        assert_eq!(loaded.presets.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&library_file).expect("read"),
            before
        );
        // A later save is not blocked by the failure.
        assert!(save_library(&lib).is_ok());
        assert_eq!(load_library().0.presets.len(), 2);

        set_test_root(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A settings write that the app data folder refuses must not destroy the
    /// previous value, and the setup screen must say the choice was not kept. The
    /// write is a temp file plus rename, so the old setting stays whole.
    // Unix only: the refusal is a read-only folder (mode 0555), which Windows has no way to
    // make for a folder, so there the test would pass without proving anything.
    #[cfg(unix)]
    #[test]
    fn a_refused_setting_write_keeps_the_previous_value_and_the_setup_says_so() {
        let _guard = TEST_SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root =
            std::env::temp_dir().join(format!("reyin-wp1205-settings-{}", std::process::id()));
        let dir = root.join("Reyin");
        std::fs::create_dir_all(&dir).expect("temp root");
        set_test_root(Some(root.clone()));

        use crate::printer_picker::FIELD;
        let old = format!("n|setup-old{FIELD}usb{FIELD}1{FIELD}generic-tspl-203");
        let new =
            format!("b|ble:ble:setup-new{FIELD}ble{FIELD}ble:setup-new{FIELD}generic-tspl-203");
        assert!(crate::print::prefs::save_last_printer(&old));
        assert!(crate::print::prefs::last_printer_kept(&old));

        use std::os::unix::fs::PermissionsExt;
        let read_only = |mode: u32| {
            let mut perms = std::fs::metadata(&dir).expect("settings dir").permissions();
            perms.set_mode(mode);
            std::fs::set_permissions(&dir, perms).expect("chmod");
        };
        read_only(0o555);
        let refused = std::fs::File::create(dir.join("probe")).is_err();
        if refused {
            let mut app = String::new();
            assert!(crate::print_tab::apply_setup_draft(&new, &mut app));
            assert_eq!(app, new, "the choice applies for this session");
            assert!(
                !crate::print::prefs::last_printer_kept(&new),
                "the refused write is not reported as kept"
            );
            // The previous printer is still the one the next run restores.
            assert_eq!(
                crate::print::prefs::load_last_printer().as_deref(),
                Some(old.as_str())
            );
            assert_eq!(
                crate::print_tab::setup_keep_note(true, false, true),
                Some(crate::print_tab::NOT_KEPT_SENTENCE)
            );
            // Retrying in a writable folder keeps the new choice.
            read_only(0o755);
            assert!(crate::print::prefs::save_last_printer(&new));
            assert!(crate::print::prefs::last_printer_kept(&new));
            assert_eq!(crate::print_tab::setup_keep_note(true, true, true), None);
        } else {
            // Running as a user the filesystem ignores (root): nothing to test.
            let _ = std::fs::remove_file(dir.join("probe"));
            read_only(0o755);
        }

        set_test_root(None);
        std::fs::remove_dir_all(&root).ok();
    }

    /// An interrupted save (the temp file was written, the rename did not
    /// happen) must leave the previous printer whole. A truncating `fs::write`
    /// would already have destroyed it by this point.
    #[test]
    fn an_interrupted_setting_write_keeps_the_previous_value() {
        let _guard = TEST_SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root =
            std::env::temp_dir().join(format!("reyin-wp1205-interrupted-{}", std::process::id()));
        let dir = root.join("Reyin");
        std::fs::create_dir_all(&dir).expect("temp root");
        set_test_root(Some(root.clone()));

        use crate::printer_picker::FIELD;
        let old = format!("n|interrupted-old{FIELD}usb{FIELD}1{FIELD}generic-tspl-203");
        let new = format!(
            "b|ble:ble:interrupted-new{FIELD}ble{FIELD}ble:interrupted-new{FIELD}generic-tspl-203"
        );
        assert!(crate::print::prefs::save_last_printer(&old));
        fail_next_setting_rename();
        assert!(
            !crate::print::prefs::save_last_printer(&new),
            "the interrupted save fails"
        );
        // The old value is untouched and no half-written setting is left.
        assert_eq!(
            crate::print::prefs::load_last_printer().as_deref(),
            Some(old.as_str())
        );
        let half_written = std::fs::read_dir(&dir)
            .expect("settings dir")
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains(".tmp"));
        assert!(!half_written, "a half-written setting was left behind");
        // A later save is not blocked by the failure.
        assert!(crate::print::prefs::save_last_printer(&new));
        assert_eq!(
            crate::print::prefs::load_last_printer().as_deref(),
            Some(new.as_str())
        );

        set_test_root(None);
        std::fs::remove_dir_all(&root).ok();
    }
}

/// The iOS and Android storage on a throwaway folder: the real file code, with the folders the
/// native host would give.
#[cfg(all(test, kind_mobile))]
mod mobile_tests {
    use super::*;
    use crate::mobile_native::{Roots, set_roots_for_tests};

    fn with_roots<R>(name: &str, body: impl FnOnce(&Roots) -> R) -> R {
        let _guard = TEST_SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("reyin-mobile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let roots = crate::mobile_native::roots_from(&reyin_target::AppPaths {
            support: base.join("support"),
            documents: base.join("documents"),
            picks: base.join("picks"),
        })
        .expect("roots");
        set_roots_for_tests(Some(roots.clone()));
        let result = body(&roots);
        set_roots_for_tests(None);
        let _ = std::fs::remove_dir_all(&base);
        result
    }

    #[test]
    fn stored_files_are_read_only_when_regular_and_bounded() {
        with_roots("bounded", |roots| {
            let dir = &roots.support;
            let big = dir.join("big.setting");
            std::fs::write(&big, vec![b'x'; 16]).expect("file");
            // Within the limit it reads; one byte over is refused.
            assert_eq!(read_text_bounded(&big, 16).expect("fits").len(), 16);
            assert!(read_text_bounded(&big, 15).is_err());
            // A link is not followed, and a folder is not a file.
            let link = dir.join("link.setting");
            std::os::unix::fs::symlink(&big, &link).expect("link");
            assert!(read_text_bounded(&link, 100).is_err());
            assert!(open_regular(&link).is_err());
            assert!(open_regular(dir).is_err());
            // A missing file stays "not found", which the callers treat as empty.
            let missing = read_text_bounded(&dir.join("none.setting"), 100).expect_err("missing");
            assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
        });
    }

    #[test]
    fn the_library_round_trips_and_a_damaged_one_is_kept_aside() {
        with_roots("library", |roots| {
            let mut lib = UserLibrary::new();
            lib.save_preset(
                "Phone label",
                "round trip",
                crate::test_label_document(40_000, 30_000),
                Default::default(),
            )
            .expect("save a preset");
            save_library(&lib).expect("write the library");
            assert!(roots.support.join("library.json").is_file());
            let (loaded, problem) = load_library();
            assert!(problem.is_none());
            assert_eq!(loaded.presets.len(), 1);
            // Loading wrote nothing new.
            assert!(!roots.support.join("library.json.bak").exists());

            std::fs::write(roots.support.join("library.json"), "{not json").expect("damage");
            let (empty, problem) = load_library();
            assert!(empty.presets.is_empty());
            assert!(problem.is_some());
            assert_eq!(
                std::fs::read_to_string(roots.support.join("library.json.bak")).expect("backup"),
                "{not json"
            );
        });
    }

    #[test]
    fn a_label_file_is_never_overwritten_and_lands_in_documents() {
        with_roots("labels", |roots| {
            let first = save_label_file("label.reyin.json", "{}").expect("first");
            let second = save_label_file("label.reyin.json", "{}").expect("second");
            assert!(first.starts_with(&roots.documents.display().to_string()));
            assert!(second.contains("-2.reyin.json"), "{second}");
            assert!(std::path::Path::new(&first).is_file());
            // Nothing but labels is written to the documents folder.
            assert_eq!(std::fs::read_dir(&roots.documents).expect("dir").count(), 2);
        });
    }

    #[test]
    fn the_queue_text_and_settings_live_in_the_support_folder_only() {
        with_roots("queue", |roots| {
            assert_eq!(read_print_queue().expect("read"), None);
            write_print_queue("{\"v\":2}").expect("write");
            assert_eq!(
                read_print_queue().expect("read").as_deref(),
                Some("{\"v\":2}")
            );
            assert!(roots.support.join("print-queue.v2.json").is_file());
            let kept = set_aside_print_queue();
            assert!(kept.contains("kept"), "{kept}");
            assert!(roots.support.join("print-queue.v2.json.bad").is_file());

            assert_eq!(read_setting("theme"), None);
            try_write_setting("theme", "dark").expect("write");
            assert_eq!(read_setting("theme").as_deref(), Some("dark"));
            assert_eq!(
                read_setting_checked("theme").expect("read").as_deref(),
                Some("dark")
            );
            // A name that would leave the folder is refused, not followed.
            assert!(try_write_setting("../escape", "x").is_err());
            assert!(try_write_setting(".hidden", "x").is_err());
            assert_eq!(std::fs::read_dir(&roots.documents).expect("dir").count(), 0);
        });
    }

    #[test]
    fn an_interrupted_write_keeps_the_old_file_and_leaves_no_temporary_file() {
        with_roots("atomic", |roots| {
            let path = roots.support.join("kept.setting");
            write_atomic(&path, "setting", "old", || false).expect("first");
            let err = write_atomic(&path, "setting", "new", || true).expect_err("interrupted");
            assert!(err.contains("interrupted"));
            assert_eq!(std::fs::read_to_string(&path).expect("read"), "old");
            let leftovers = std::fs::read_dir(&roots.support)
                .expect("dir")
                .flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
            assert!(!leftovers);
        });
    }

    #[test]
    fn the_bounded_reader_refuses_an_oversize_file() {
        with_roots("bound", |roots| {
            let path = roots.support.join("big");
            std::fs::write(&path, vec![b'x'; 11]).expect("file");
            assert_eq!(read_bounded_file(&path, 11).expect("fits").len(), 11);
            assert!(read_bounded_file(&path, 10).is_err());
        });
    }
}
