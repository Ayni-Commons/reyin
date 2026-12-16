//! The data file picker: the only way a file becomes readable.
//!
//! A [`FileHandle`] is made here and nowhere else (test
//! `file_handles_are_made_only_by_the_picker_and_fakes`), and only from a path that a
//! [`FilePicker`] returned, which is the answer of the operating system's open dialog. The page
//! can replay a drop for any path, so a dropped path never gets here: it becomes a
//! [`FileHint`] that sets where the dialog
//! starts and which name it offers, and the person still chooses the file.
//!
//! The port ([`FilePicker`]) is like the confirmation port: the real one needs a window system
//! (`rfd`, feature `desktop`, which cannot be built on a host without the webview libraries), and
//! tests use a scripted picker.

use async_trait::async_trait;
use reyin_editor_core::screens::batch::data_step::{FileHint, MAX_FILE_NAME_CHARS, PickedFile};
use reyin_editor_core::screens::{ApiError, ApiErrorKind, FileHandle, display_text};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Something that asks a person to choose a file in a window the page cannot click.
#[async_trait(?Send)]
pub trait FilePicker {
    /// Show the open dialog. `Ok(None)` means the person cancelled. `hint` only sets the start
    /// folder and the file name the dialog offers.
    ///
    /// # Errors
    /// An [`ApiError`] when there is no dialog to show.
    async fn pick(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError>;

    /// Show the open dialog for a **flow file** (JSON). Same rules as [`FilePicker::pick`]; the
    /// default is "no dialog".
    ///
    /// # Errors
    /// An [`ApiError`] when there is no dialog to show.
    async fn pick_flow(&self, _hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        Err(ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_NO_DIALOG))
    }

    /// Show the save dialog for an exported flow, offering `suggested` as the file name. `Ok(None)`
    /// means the person cancelled. The page never supplies a path: the host writes only to the path
    /// this dialog returns.
    ///
    /// # Errors
    /// An [`ApiError`] when there is no dialog to show.
    async fn save_flow(&self, _suggested: &str) -> Result<Option<PathBuf>, ApiError> {
        Err(ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_NO_DIALOG))
    }

    /// Show the open dialog for a **pack file** (`.reyin-pack.json`). Same rules as
    /// [`FilePicker::pick`]; the default is "no dialog".
    ///
    /// # Errors
    /// An [`ApiError`] when there is no dialog to show.
    async fn pick_pack(&self, _hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        Err(ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_NO_DIALOG))
    }

    /// Show the save dialog for an exported pack, offering `suggested`. `Ok(None)` means the person
    /// cancelled. The host writes only to the path this dialog returns.
    ///
    /// # Errors
    /// An [`ApiError`] when there is no dialog to show.
    async fn save_pack(&self, _suggested: &str) -> Result<Option<PathBuf>, ApiError> {
        Err(ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_NO_DIALOG))
    }

    /// The identity of the gate this picker goes through, `None` when it is not gated.
    fn gate_id(&self) -> Option<usize> {
        None
    }
}

/// A picker that goes through the host's [`Gate`](super::confirm::Gate): the file dialogs open one
/// at a time and wait the cool-down like every confirmation dialog. A dialog the gate refuses
/// answers as if the person had cancelled it.
pub struct GatedPicker {
    inner: std::rc::Rc<dyn FilePicker>,
    gate: std::rc::Rc<super::confirm::Gate>,
}

impl GatedPicker {
    /// Wrap `inner` on `gate`.
    #[must_use]
    pub fn on(inner: std::rc::Rc<dyn FilePicker>, gate: std::rc::Rc<super::confirm::Gate>) -> Self {
        Self { inner, gate }
    }
}

#[async_trait(?Send)]
impl FilePicker for GatedPicker {
    async fn pick(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        // The guard is held across the dialog and closes it in the gate when this future ends or is
        // dropped.
        let Some(_open) = self.gate.enter() else {
            return Ok(None);
        };
        self.inner.pick(hint).await
    }

    async fn pick_flow(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        let Some(_open) = self.gate.enter() else {
            return Ok(None);
        };
        self.inner.pick_flow(hint).await
    }

    async fn save_flow(&self, suggested: &str) -> Result<Option<PathBuf>, ApiError> {
        let Some(_open) = self.gate.enter() else {
            return Ok(None);
        };
        self.inner.save_flow(suggested).await
    }

    async fn pick_pack(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        let Some(_open) = self.gate.enter() else {
            return Ok(None);
        };
        self.inner.pick_pack(hint).await
    }

    async fn save_pack(&self, suggested: &str) -> Result<Option<PathBuf>, ApiError> {
        let Some(_open) = self.gate.enter() else {
            return Ok(None);
        };
        self.inner.save_pack(suggested).await
    }

    fn gate_id(&self) -> Option<usize> {
        Some(self.gate.id())
    }
}

/// The operating system's open dialog (desktop builds). Kept dumb on purpose: it sets the title,
/// the filter and the hint and returns the path. It cannot be built on a host without the webview
/// libraries, so it is a lab item to check by hand (see the pull request).
#[cfg(feature = "desktop")]
#[derive(Debug, Default)]
pub struct NativeFilePicker;

#[cfg(feature = "desktop")]
#[async_trait(?Send)]
impl FilePicker for NativeFilePicker {
    async fn pick(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title("Choose a data file")
            .add_filter(
                "Data files",
                &[
                    "csv", "tsv", "json", "ndjson", "jsonl", "txt", "xls", "xlsx", "ods",
                ],
            );
        if let Some(dir) = &hint.folder {
            dialog = dialog.set_directory(dir);
        }
        if let Some(name) = &hint.file_name {
            dialog = dialog.set_file_name(name.as_str());
        }
        Ok(dialog.pick_file().await.map(|f| f.path().to_path_buf()))
    }

    async fn pick_flow(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title("Choose a flow file")
            .add_filter("Flow files", &["json"]);
        if let Some(dir) = &hint.folder {
            dialog = dialog.set_directory(dir);
        }
        if let Some(name) = &hint.file_name {
            dialog = dialog.set_file_name(name.as_str());
        }
        Ok(dialog.pick_file().await.map(|f| f.path().to_path_buf()))
    }

    async fn save_flow(&self, suggested: &str) -> Result<Option<PathBuf>, ApiError> {
        Ok(rfd::AsyncFileDialog::new()
            .set_title("Save the flow as a file")
            .add_filter("Flow files", &["json"])
            .set_file_name(suggested)
            .save_file()
            .await
            .map(|f| f.path().to_path_buf()))
    }

    async fn pick_pack(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title("Choose a label pack file")
            .add_filter("Label pack files", &["json"]);
        if let Some(dir) = &hint.folder {
            dialog = dialog.set_directory(dir);
        }
        if let Some(name) = &hint.file_name {
            dialog = dialog.set_file_name(name.as_str());
        }
        Ok(dialog.pick_file().await.map(|f| f.path().to_path_buf()))
    }

    async fn save_pack(&self, suggested: &str) -> Result<Option<PathBuf>, ApiError> {
        Ok(rfd::AsyncFileDialog::new()
            .set_title("Save the label pack as a file")
            .add_filter("Label pack files", &["json"])
            .set_file_name(suggested)
            .save_file()
            .await
            .map(|f| f.path().to_path_buf()))
    }
}

/// The picker of a build without a window system: there is no dialog, so nothing can be chosen.
#[derive(Debug, Default)]
pub struct NoDialog;

#[async_trait(?Send)]
impl FilePicker for NoDialog {
    async fn pick(&self, _hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        Err(ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_NO_DIALOG))
    }
}

/// The picker the build has: the native dialog on the desktop, none elsewhere, behind the host's
/// shared gate (the same one as the confirmation dialogs).
#[must_use]
pub fn default_picker() -> std::rc::Rc<dyn FilePicker> {
    #[cfg(feature = "desktop")]
    let inner: std::rc::Rc<dyn FilePicker> = std::rc::Rc::new(NativeFilePicker);
    #[cfg(not(feature = "desktop"))]
    let inner: std::rc::Rc<dyn FilePicker> = std::rc::Rc::new(NoDialog);
    std::rc::Rc::new(GatedPicker::on(inner, super::confirm::shared_gate()))
}

/// A file the person chose: where it is and what it looked like when it was last read.
#[derive(Clone, Debug)]
pub(crate) struct FileEntry {
    pub(crate) path: PathBuf,
    pub(crate) len: u64,
    pub(crate) modified: Option<SystemTime>,
}

/// What the host knows about a picked data source. Never leaves the host. A bundled sample has no
/// path and no file, so every caller has to say what it does for each kind.
#[derive(Clone, Debug)]
pub(crate) enum PickedEntry {
    /// A file chosen in the open dialog.
    File(FileEntry),
    /// Bundled sample data, read from memory; it never changes.
    Sample {
        /// The name shown on screen.
        name: String,
        bytes: std::sync::Arc<[u8]>,
    },
}

/// The files the person picked in this session, by handle. The path of a handle is only known
/// here.
#[derive(Debug, Default)]
pub struct PickedFiles {
    next: Cell<u64>,
    entries: RefCell<HashMap<u64, PickedEntry>>,
}

/// The size and the modified time of a file now, or `None` if it cannot be looked at.
pub(crate) fn stat(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_file().then(|| (meta.len(), meta.modified().ok()))
}

/// [`stat`] on a blocking thread: a file on a slow or network disk must not stall the window.
pub(crate) async fn stat_blocking(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || stat(&path))
        .await
        .ok()
        .flatten()
}

impl PickedFiles {
    /// A table of picked files.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask `picker` and, if the person chose a file, remember it under a new handle. `Ok(None)`
    /// when the dialog was cancelled: nothing is registered and nothing is opened.
    ///
    /// # Errors
    /// The picker's error, or `NotFound` when the chosen path is not a regular file.
    pub async fn pick(
        &self,
        picker: &dyn FilePicker,
        hint: Option<FileHint>,
    ) -> Result<Option<PickedFile>, ApiError> {
        let hint = hint.unwrap_or_default();
        let Some(path) = picker.pick(&hint).await? else {
            return Ok(None);
        };
        self.register(&path).await.map(Some)
    }

    /// Remember a path a dialog returned, under a new handle (the one place a handle is made for a
    /// real file).
    async fn register(&self, path: &Path) -> Result<PickedFile, ApiError> {
        let (len, modified) = stat_blocking(path)
            .await
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound).with_code("E-IO"))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let id = self.next.get() + 1;
        self.next.set(id);
        // One picked file at a time: the job moved on from the one before, and its path goes.
        let mut entries = self.entries.borrow_mut();
        entries.clear();
        entries.insert(
            id,
            PickedEntry::File(FileEntry {
                path: path.to_path_buf(),
                len,
                modified,
            }),
        );
        Ok(PickedFile {
            // The one place a handle is made for a real file.
            handle: FileHandle::issue(id),
            name: display_text(&name, MAX_FILE_NAME_CHARS),
            size_bytes: Some(len),
        })
    }

    /// Hold bundled sample data as the one picked source, in place of a dialog. `name` is the
    /// preset's display name, chosen by the host (never from the page); the bytes stay in memory.
    pub fn register_sample(&self, name: &str, bytes: Vec<u8>) -> PickedFile {
        let id = self.next.get() + 1;
        self.next.set(id);
        let len = bytes.len() as u64;
        let mut entries = self.entries.borrow_mut();
        entries.clear();
        entries.insert(
            id,
            PickedEntry::Sample {
                name: name.to_owned(),
                bytes: bytes.into(),
            },
        );
        PickedFile {
            handle: FileHandle::issue(id),
            name: display_text(name, MAX_FILE_NAME_CHARS),
            size_bytes: Some(len),
        }
    }

    /// [`PickedFiles::pick`] for a flow file: the same table rules, the flow-file dialog. The table
    /// of flow files is its own, so choosing a flow never drops the data file of a batch.
    ///
    /// # Errors
    /// The picker's error, or `NotFound` when the chosen path is not a regular file.
    pub async fn pick_flow(
        &self,
        picker: &dyn FilePicker,
        hint: Option<FileHint>,
    ) -> Result<Option<PickedFile>, ApiError> {
        let hint = hint.unwrap_or_default();
        let Some(path) = picker.pick_flow(&hint).await? else {
            return Ok(None);
        };
        self.register(&path).await.map(Some)
    }

    /// The entry of a handle this table made.
    pub(crate) fn entry(&self, handle: FileHandle) -> Option<PickedEntry> {
        self.entries.borrow().get(&handle.id()).cloned()
    }

    /// Take a new look at the file: what it is now is what it is compared with from here on.
    pub(crate) async fn refresh(&self, handle: FileHandle) {
        let Some(PickedEntry::File(FileEntry { path, .. })) = self.entry(handle) else {
            return;
        };
        let Some((len, modified)) = stat_blocking(&path).await else {
            return;
        };
        if let Some(PickedEntry::File(entry)) = self.entries.borrow_mut().get_mut(&handle.id()) {
            entry.len = len;
            entry.modified = modified;
        }
    }

    /// Forget a file (its job ended): the path is not kept beyond need.
    pub(crate) fn forget(&self, id: u64) {
        self.entries.borrow_mut().remove(&id);
    }

    /// How many files were picked (tests).
    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.entries.borrow().len()
    }
}

/// A picker for tests: answers with a scripted path and records the hints it was given.
#[cfg(test)]
pub struct TestPicker {
    /// The path the "person" chooses; `None` is a cancelled dialog.
    pub answer: RefCell<Option<PathBuf>>,
    /// The hints the dialog was opened with.
    pub hints: RefCell<Vec<FileHint>>,
    /// The path the "person" saves an export to; `None` is a cancelled save dialog.
    pub save_to: RefCell<Option<PathBuf>>,
    /// How many times the save dialog was opened.
    pub saves: Cell<u32>,
    /// The file names the pack save dialog offered.
    pub suggested: RefCell<Vec<String>>,
}

#[cfg(test)]
impl TestPicker {
    /// A person who chooses `path`.
    pub fn choosing(path: &Path) -> Self {
        Self {
            answer: RefCell::new(Some(path.to_path_buf())),
            hints: RefCell::new(Vec::new()),
            save_to: RefCell::new(None),
            saves: Cell::new(0),
            suggested: RefCell::new(Vec::new()),
        }
    }

    /// A person who cancels the dialog.
    pub fn cancelling() -> Self {
        Self {
            answer: RefCell::new(None),
            hints: RefCell::new(Vec::new()),
            save_to: RefCell::new(None),
            saves: Cell::new(0),
            suggested: RefCell::new(Vec::new()),
        }
    }
}

#[cfg(test)]
#[async_trait(?Send)]
impl FilePicker for TestPicker {
    async fn pick(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        self.hints.borrow_mut().push(hint.clone());
        Ok(self.answer.borrow().clone())
    }

    async fn pick_flow(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        self.pick(hint).await
    }

    async fn save_flow(&self, _suggested: &str) -> Result<Option<PathBuf>, ApiError> {
        self.saves.set(self.saves.get() + 1);
        Ok(self.save_to.borrow().clone())
    }

    async fn pick_pack(&self, hint: &FileHint) -> Result<Option<PathBuf>, ApiError> {
        self.pick(hint).await
    }

    async fn save_pack(&self, suggested: &str) -> Result<Option<PathBuf>, ApiError> {
        self.suggested.borrow_mut().push(suggested.to_owned());
        self.saves.set(self.saves.get() + 1);
        Ok(self.save_to.borrow().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;

    fn ready<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    #[test]
    fn picker_none_reads_nothing() {
        // A cancelled dialog: no handle, nothing remembered, nothing opened.
        let files = PickedFiles::new();
        let picker = TestPicker::cancelling();
        let hint = FileHint {
            folder: Some(PathBuf::from("/definitely/not/there")),
            file_name: Some(display_text("x.csv", 80)),
        };
        assert_eq!(
            ready(files.pick(&picker, Some(hint.clone()))).expect("ok"),
            None
        );
        assert_eq!(files.count(), 0);
        // The hint reached the dialog as a hint (and a folder that does not exist is harmless).
        assert_eq!(picker.hints.borrow().as_slice(), [hint]);
        // No dialog at all is an error, not a silent pick.
        let error = ready(files.pick(&NoDialog, None)).expect_err("no dialog");
        assert_eq!(error.kind, ApiErrorKind::Unavailable);
        assert_eq!(error.code, Some(ApiError::CODE_NO_DIALOG));
        assert_eq!(files.count(), 0);
    }

    #[test]
    fn a_chosen_file_gets_a_handle_and_a_chosen_non_file_gets_none() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("orders.csv");
        std::fs::write(&path, "a,b\n1,2\n").expect("write");
        let files = PickedFiles::new();
        let picked = ready(files.pick(&TestPicker::choosing(&path), None))
            .expect("ok")
            .expect("a file");
        assert_eq!(picked.name.as_str(), "orders.csv");
        assert_eq!(picked.size_bytes, Some(8));
        assert!(matches!(
            files.entry(picked.handle),
            Some(PickedEntry::File(FileEntry { path: ref p, .. })) if *p == path
        ));
        // A second pick is a second handle.
        let again = ready(files.pick(&TestPicker::choosing(&path), None))
            .expect("ok")
            .expect("a file");
        assert_ne!(again.handle, picked.handle);
        // ...the first file is forgotten (one at a time), and a file goes when its job ends.
        assert!(files.entry(picked.handle).is_none());
        files.forget(again.handle.id());
        assert!(files.entry(again.handle).is_none());
        // A folder is not a file: it is refused, and no handle is made.
        let error = ready(files.pick(&TestPicker::choosing(dir.path()), None)).expect_err("dir");
        assert_eq!(error.kind, ApiErrorKind::NotFound);
        assert_eq!(files.count(), 0);
        // A handle this table did not make is unknown.
        assert!(files.entry(FileHandle::issue(99)).is_none());
    }
}
