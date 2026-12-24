//! Save and open label files, the unsaved indicator and the last-saved path
//!. Desktop saves under Documents/Reyin and shows the path; the
//! web build offers the file as a download. Opening reuses the one label parser
//! in the core (8 MB cap and structural validation), never a second parser.

use crate::Tab;
#[cfg(feature = "desktop")]
use crate::close_guard::CLOSE_PENDING;
use dioxus::prelude::*;
use reyin_editor_core::store::{
    NotKeptReason, StoreError, file_name_for, label_file_json, label_to_json, open_label_file,
    storable_values,
};
use reyin_editor_core::{DataRecord, Editor};
use reyin_model::label::LabelDocument;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// A label read from a file, waiting for "Replace the current label?":
/// (file name, desktop path when known, document, the values saved with it).
pub(crate) type OpenPending = (String, Option<String>, LabelDocument, DataRecord);

/// The label waiting for Open's confirmation.
pub(crate) static OPEN_PENDING: GlobalSignal<Option<OpenPending>> = Signal::global(|| None);
/// Reject responses from older pickers and reads after a new Open or New request.
pub(crate) static OPEN_REQUEST: GlobalSignal<u64> = Signal::global(|| 0);
/// Whether File > New is waiting for the person to replace unsaved edits.
pub(crate) static NEW_PENDING: GlobalSignal<bool> = Signal::global(|| false);
/// The last thing the file controls have to say (text, is it an error).
pub(crate) static FILE_NOTE: GlobalSignal<(String, bool)> =
    Signal::global(|| (String::new(), false));
/// The label as last saved or opened. A label whose file text would differ has unsaved
/// edits; so does one whose other values changed while some of them are not saved.
pub(crate) static SAVED: GlobalSignal<Option<Snapshot>> = Signal::global(|| None);
/// The path of the last saved or opened label (desktop). Kept between runs.
pub(crate) static LAST_SAVED: GlobalSignal<String> = Signal::global(load_last_saved);
/// The web build's current save as (file name, data: href, saved snapshot).
static WEB_DOWNLOAD: GlobalSignal<Option<(String, String, Snapshot)>> = Signal::global(|| None);

/// What "saved" means for one state of the label: the hash of the file text Save writes
/// (document and kept values), and the [`fingerprint`] of everything typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    file: u64,
    label: u64,
}

impl Snapshot {
    /// The snapshot of the label as it stands. A label too large to save gets no file
    /// hash, so it never counts as saved.
    pub(crate) fn of(editor: &Editor) -> Self {
        Self {
            file: file_text(editor).map_or(0, |(_, hash)| hash),
            label: fingerprint(editor),
        }
    }
}

/// Counts the times the whole label was swapped for another (New, Open, a template),
/// so screens can drop what belonged to the old one.
pub(crate) static LABEL_EPOCH: GlobalSignal<u64> = Signal::global(|| 0);

/// A different label is now being edited: the zoom is fitted again and screens that
/// keep notes about the old label (the Print screen) start fresh.
pub(crate) fn label_replaced() {
    *crate::menu_bar::ZOOM_CHOICE.write() = 0;
    *LABEL_EPOCH.write() += 1;
    crate::variables::forget_typed_numbers();
}

const LAST_SAVED_SETTING: &str = "last-label-path";
/// The folder last used in the Save dialog, so the next Save opens there.
#[cfg(feature = "desktop")]
const LAST_DIR_SETTING: &str = "last-label-dir";
/// The error copy from F-01 for a file that is not a Reyin label.
pub(crate) const NOT_A_LABEL: &str = "This file is not a Reyin label. Choose a .reyin.json file.";
/// The refusal of a label saved by a newer Reyin: it is a label, this app cannot read it yet.
pub(crate) const NEWER_LABEL: &str =
    "This label was saved by a newer Reyin. Update the app to open it.";
/// The error copy from F-01 when a save fails (a phone says its own words: it has no folder to
/// check).
#[cfg(not(kind_mobile))]
pub(crate) const SAVE_FAILED: &str =
    "Not saved: the folder could not be written. Check the folder and try again.";

fn load_last_saved() -> String {
    crate::storage::read_setting(LAST_SAVED_SETTING).unwrap_or_default()
}

/// Forget where a label was last saved or opened, and the folder of the last Save
/// (Settings > Data). The files themselves stay where they are.
pub(crate) fn forget_last_paths() {
    crate::storage::write_setting(LAST_SAVED_SETTING, "");
    #[cfg(feature = "desktop")]
    crate::storage::write_setting(LAST_DIR_SETTING, "");
    *LAST_SAVED.write() = String::new();
}

/// Read a label file's text into the pending-open state (or say why not).
#[cfg(test)]
pub(crate) fn offer_label(file_name: String, read: Result<String, String>) {
    offer_label_at(file_name, None, read);
}

/// Drop an offered Open: only one question is on the screen at a time.
#[cfg(feature = "desktop")]
pub(crate) fn cancel_pending_open() {
    invalidate_open_request();
}

/// Answers the Open question "no": the offered file is dropped, a read of a file still under way
/// is made stale, and the focus goes back to the canvas. The Cancel button and Back both use it.
pub(crate) fn dismiss_open_offer() {
    invalidate_open_request();
    crate::print::status::focus_mode_button();
}

fn invalidate_open_request() -> u64 {
    let ticket = (*OPEN_REQUEST.peek()).wrapping_add(1);
    *OPEN_REQUEST.write() = ticket;
    *OPEN_PENDING.write() = None;
    ticket
}

fn accept_open_request(ticket: u64, task: impl FnOnce()) {
    if *OPEN_REQUEST.peek() == ticket {
        task();
    }
}

/// Like offer_label, remembering the desktop path so Open can update the
/// last-saved path and a later Save can offer the same folder.
pub(crate) fn offer_label_at(
    file_name: String,
    path: Option<String>,
    read: Result<String, String>,
) {
    match read_label_file(&file_name, read) {
        Ok((doc, values)) => {
            *FILE_NOTE.write() = (String::new(), false);
            // One confirmation at a time: an offered Open replaces a pending New.
            *NEW_PENDING.write() = false;
            *OPEN_PENDING.write() = Some((file_name, path, doc, values));
        }
        Err(note) => *FILE_NOTE.write() = (note, true),
    }
}

/// The label and its saved values from a file's text, or the note that says why not. A file
/// the label reader refuses gets the plain sentence only: the reader's own words (a line and
/// column of the JSON) mean nothing to the person, and may quote the file.
fn read_label_file(
    file_name: &str,
    read: Result<String, String>,
) -> Result<(LabelDocument, DataRecord), String> {
    let text = read.map_err(|err| format!("{NOT_A_LABEL} ({file_name}: {err})"))?;
    open_label_file(&text).map_err(|err| match err {
        StoreError::Invalid(_) if saved_by_newer_reyin(&text) => NEWER_LABEL.to_string(),
        StoreError::Invalid(_) => NOT_A_LABEL.to_string(),
        // A file over the size limit says its size: that is not the reader's wording.
        other => format!("{NOT_A_LABEL} ({file_name}: {other})"),
    })
}

/// Whether the file names a label revision above the newest this build reads.
fn saved_by_newer_reyin(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|file| file.get("schemaVersion")?.as_u64())
        .is_some_and(|version| version > u64::from(reyin_model::label::LABEL_SCHEMA_VERSION))
}

/// Apply the pending Open: the file becomes the new baseline (not an undo
/// step) and the last-saved path follows a desktop file. Returns the opened file name.
pub(crate) fn apply_pending_open(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
) -> Option<String> {
    let (file_name, path, doc, values) = OPEN_PENDING.write().take()?;
    *NEW_PENDING.write() = false;
    *WEB_DOWNLOAD.write() = None;
    let back = values_back_note(&doc, &values);
    editor.set(Editor::with_values(doc, values));
    selected.set(None);
    label_replaced();
    // An opened file is its own label, not a copy of a template.
    crate::library::mine::forget_started_from();
    mark_saved(&editor.read());
    // Content past the margins is moved in (one undo step, the file counts as changed), and the
    // note says so.
    let pulled = crate::safe_area::move_inside(&mut editor.write());
    if let Some(path) = path {
        *LAST_SAVED.write() = path.clone();
        crate::storage::write_setting(LAST_SAVED_SETTING, &path);
    }
    let moved = pulled.message().map_or(String::new(), |m| format!(" {m}"));
    // A label saved without its values asks for them where they are typed.
    let missing = crate::missing_values_sentence(&editor.peek());
    if !missing.is_empty() {
        crate::shell::show_variables();
    }
    *FILE_NOTE.write() = (
        [format!("Opened {file_name}.{moved}"), back, missing]
            .iter()
            .filter(|part| !part.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" "),
        false,
    );
    Some(file_name)
}

/// What the Open note adds when values came back with the file. A date typed over a
/// rule (today plus three days) is named, because it no longer follows the rule.
fn values_back_note(doc: &LabelDocument, values: &DataRecord) -> String {
    use reyin_model::label::VariableKind;
    if values.is_empty() {
        return String::new();
    }
    let ruled_date = doc.variables.iter().any(|v| {
        matches!(v.kind, VariableKind::Date { rule: Some(_) }) && values.contains_key(&v.key)
    });
    let dates = if ruled_date { ", dates too" } else { "" };
    format!("The values saved with it are back in Variables{dates}. Check them before you print.")
}

fn open_in_design(editor: Signal<Editor>, selected: Signal<Option<usize>>, mut tab: Signal<Tab>) {
    if apply_pending_open(editor, selected).is_some() {
        crate::welcome::close_welcome();
        tab.set(Tab::Design);
        crate::focus_design_tab();
    }
}

/// The default size of a new label when the person has not asked Reyin to
/// remember one: the same 40 x 40 mm the app's own label uses.
pub(crate) const DEFAULT_NEW_WIDTH_MM: i32 = 40;
pub(crate) const DEFAULT_NEW_LENGTH_MM: i32 = 40;

/// A new, empty, untitled label at the default size: the remembered size when
/// "Remember these settings" is on, else 40 x 40 mm, with a fresh id.
pub(crate) fn new_label_document() -> LabelDocument {
    let base = reyin_editor_core::library::blank_document(
        "Untitled label",
        DEFAULT_NEW_WIDTH_MM,
        DEFAULT_NEW_LENGTH_MM,
    )
    .expect("the built-in blank label size is valid");
    let Some((width, length, dpi)) = crate::remembered_label() else {
        return base;
    };
    // The remembered size goes through the one resize path, which keeps the
    // length mode and media kind a valid pair and keeps fractional millimetres
    // in micrometres.
    let base_editor = Editor::new(base);
    let Some(next) = crate::inspector::label::label_size_edit(&base_editor, width, length) else {
        return base_editor.document().clone();
    };
    let mut doc = next.document().clone();
    if let Some(dpi) = dpi {
        doc.media.dpi = reyin_model::media::DpiChoice::Fixed(reyin_model::units::Dpi::square(dpi));
    }
    doc
}

/// Start the new label now: it becomes the saved baseline (not an undo step),
/// no file is attached to it yet, and any pending Open is dropped.
pub(crate) fn start_new_label(mut editor: Signal<Editor>, mut selected: Signal<Option<usize>>) {
    // Keep the old file's path in the note: the new label has no file, but the
    // person can still find the label they just left.
    let previous = LAST_SAVED.peek().clone();
    editor.set(Editor::new(new_label_document()));
    selected.set(None);
    label_replaced();
    crate::library::mine::forget_started_from();
    *NEW_PENDING.write() = false;
    invalidate_open_request();
    *LAST_SAVED.write() = String::new();
    crate::storage::write_setting(LAST_SAVED_SETTING, "");
    mark_saved(&editor.read());
    *FILE_NOTE.write() = (
        if previous.is_empty() {
            "Started a new label.".to_string()
        } else {
            format!("Started a new label. The last saved label is still at {previous}.")
        },
        false,
    );
    // The old label's confirmation or note must not describe the new one.
    *WEB_DOWNLOAD.write() = None;
}

/// File > New. Unsaved edits are never discarded silently: the confirmation in
/// the file strip offers Save first, Replace or Cancel; a clean label starts at
/// once.
pub(crate) fn request_new_label(editor: Signal<Editor>, selected: Signal<Option<usize>>) {
    if is_unsaved(&editor.read()) {
        invalidate_open_request();
        *NEW_PENDING.write() = true;
        // Move the keyboard onto the answer, not on the old label's canvas.
        crate::library_panel::focus_after_render("new-confirm-save");
    } else {
        start_new_label(editor, selected);
    }
}

/// Save the current label before starting a new one. Web users confirm Replace
/// after they keep the download.
fn save_then_new(editor: Signal<Editor>, selected: Signal<Option<usize>>) {
    save_then_replace(editor, move || {
        start_new_label(editor, selected);
        crate::focus_design_tab();
    });
}

fn save_then_open(editor: Signal<Editor>, selected: Signal<Option<usize>>, tab: Signal<Tab>) {
    save_then_replace(editor, move || open_in_design(editor, selected, tab));
}

/// Saves the label, then runs `replace` only if what was written is still the open label. A phone's
/// save window can stay open a long time, so the answer is awaited, never read at once.
fn save_then_replace(editor: Signal<Editor>, replace: impl FnOnce() + 'static) {
    spawn(async move { apply_before(save_before_replacing(editor).await, replace) });
}

/// What a "Save first" press found.
pub(crate) enum Before {
    /// The label was saved and is unchanged since: it may be replaced.
    Go,
    /// A browser download was offered; the person decides when it is kept.
    Download,
    /// The label stays as it is, for this reason.
    Stay(String),
}

/// What a finished Save means for a label that is about to be replaced.
pub(crate) fn settle(result: Result<SaveOutcome, String>, editor: &Editor) -> Before {
    match result {
        Ok(SaveOutcome::Saved { .. }) if !is_unsaved(editor) => Before::Go,
        Ok(SaveOutcome::Saved { .. }) => Before::Stay(
            "The label changed while it was being saved, so it was not replaced. Save again to keep the latest edits."
                .to_string(),
        ),
        Ok(SaveOutcome::Closed) => Before::Stay(SAVE_CLOSED.to_string()),
        Ok(SaveOutcome::DownloadOffered) => Before::Download,
        Err(note) => Before::Stay(note),
    }
}

/// Saves and settles, for every place that replaces the label after "Save first".
pub(crate) async fn save_before_replacing(editor: Signal<Editor>) -> Before {
    let result = save_now(editor).await;
    settle(result, &editor.peek())
}

/// "Save first" beside a template: true when the template may be applied now. Otherwise `note`
/// says why not, and `refocus` puts the keyboard back on the question.
pub(crate) async fn save_before_template(
    editor: Signal<Editor>,
    mut note: Signal<String>,
    refocus: fn(),
) -> bool {
    match save_before_replacing(editor).await {
        Before::Go => return true,
        Before::Download if trigger_web_download().await => note
            .set("Keep the downloaded label, then choose Replace to use the template.".to_string()),
        Before::Download => {
            note.set(
                "The download did not start, so the label is unchanged. Use Save and keep the file, then try again."
                    .to_string(),
            );
            refocus();
        }
        Before::Stay(why) => {
            note.set(why);
            refocus();
        }
    }
    false
}

/// Carries out what [`save_before_replacing`] found: replaces, or says why not.
pub(crate) fn apply_before(before: Before, replace: impl FnOnce()) {
    match before {
        Before::Go => replace(),
        Before::Download => {
            // A browser link cannot report whether the download was canceled.
            // Keep the confirmation open until the person chooses Replace.
            *FILE_NOTE.write() = (
                "Download the label file and keep it before choosing Replace.".to_string(),
                false,
            );
            crate::library_panel::focus_after_render("web-download");
        }
        Before::Stay(note) => *FILE_NOTE.write() = (note, true),
    }
}

/// The text Save writes for the label as it stands (the document and the values the file
/// keeps) and its hash, for every platform's Save. An error is the whole sentence to show.
pub(crate) fn file_text(editor: &Editor) -> Result<(String, u64), String> {
    let text = label_file_json(editor.document(), editor.variables()).map_err(|e| e.to_string())?;
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    Ok((text, hasher.finish()))
}

/// The names of the typed values the label file does not keep, as the Variables panel
/// shows them. Secret and Counter values are left out: the panel already says a secret
/// is never saved, and a counter's position is kept in the label itself.
pub(crate) fn not_kept_names(editor: &Editor) -> Vec<String> {
    let doc = editor.document();
    storable_values(doc, editor.variables())
        .1
        .into_iter()
        .filter(|n| !matches!(n.reason, NotKeptReason::Secret | NotKeptReason::Counter))
        .filter_map(|n| doc.variables.iter().find(|v| v.key == n.key))
        .map(crate::variable_name)
        .collect()
}

/// " Logo will not be saved in the file.", appended by every question that replaces the
/// label before its Save first button; empty when every typed value is kept.
pub(crate) fn not_kept_sentence(editor: &Editor) -> String {
    match not_kept_names(editor).as_slice() {
        [] => String::new(),
        names => format!(" {} will not be saved in the file.", crate::and_list(names)),
    }
}

/// The note a finished Save leaves: what it said (where the file went), then what the
/// file does not keep.
fn note_saved(editor: &Editor, said: String) {
    *FILE_NOTE.write() = (format!("{said}{}", saved_but_not_kept(editor)), false);
}

/// How a Save note ends when it names values the file does not keep.
pub(crate) const NOT_KEPT_END: &str = "not saved in the file.";

/// What a finished Save adds: "Logo is not saved in the file."
pub(crate) fn saved_but_not_kept(editor: &Editor) -> String {
    match not_kept_names(editor).as_slice() {
        [] => String::new(),
        [one] => format!(" {one} is {NOT_KEPT_END}"),
        names => format!(" {} are {NOT_KEPT_END}", crate::and_list(names)),
    }
}

/// A stable fingerprint of the document and the current template variable values,
/// for the checks that ask whether anything typed changed (the preset Undo guard,
/// the close baseline). Secret values are left out: Save never writes them, so typing
/// one is no unsaved edit, and no hash of it is kept.
pub(crate) fn fingerprint(editor: &Editor) -> u64 {
    let secret = |key: &str| {
        (editor.document().variables.iter()).any(|v| {
            v.key == key && matches!(v.kind, reyin_model::label::VariableKind::Secret { .. })
        })
    };
    let mut hasher = DefaultHasher::new();
    label_to_json(editor.document()).hash(&mut hasher);
    for (key, value) in editor.variables().iter().filter(|(k, _)| !secret(k)) {
        (key, value.to_string()).hash(&mut hasher);
    }
    hasher.finish()
}

/// Whether the label has changed since it was saved or opened: Save would write another
/// file, or a value the file does not keep changed (so the questions that replace the
/// label still ask before it is lost).
pub(crate) fn is_unsaved(editor: &Editor) -> bool {
    let Some(saved) = *SAVED.read() else {
        return true;
    };
    match file_text(editor) {
        // The cheap check first: most labels keep every value, and then the fingerprint,
        // a second pass over the whole label, is not needed (the window title asks on
        // every edit).
        Ok((_, file)) if file == saved.file => {
            !not_kept_names(editor).is_empty() && fingerprint(editor) != saved.label
        }
        _ => true,
    }
}

/// Note that the label is now on disk (or the download was confirmed).
pub(crate) fn mark_saved(editor: &Editor) {
    *SAVED.write() = Some(Snapshot::of(editor));
}

/// Write the label as it stands. Desktop: a new file under Documents/Reyin
/// (never over an existing one), the path is returned and the document is
/// marked saved. Web: the download is offered (Ok(None)) and the caller marks
/// the document saved only after it deals with the download; a failed Save
/// first therefore keeps the confirmation open.
/// Not built for Android, where nothing is written into the app's own folders: a label goes
/// through the system save window (see [`save_now`]).
#[cfg(not(all(kind_mobile, target_os = "android")))]
pub(crate) fn save_current(editor: &Editor) -> Result<Option<String>, SaveError> {
    let file_name = file_name_for(&editor.document().name);
    let (text, _) = file_text(editor).map_err(SaveError::Refused)?;
    #[cfg(any(feature = "desktop", kind_mobile))]
    {
        let path = crate::storage::save_label_file(&file_name, &text).map_err(SaveError::Write)?;
        *LAST_SAVED.write() = path.clone();
        crate::storage::write_setting(LAST_SAVED_SETTING, &path);
        mark_saved(editor);
        Ok(Some(path))
    }
    #[cfg(not(any(feature = "desktop", kind_mobile)))]
    {
        *WEB_DOWNLOAD.write() = Some((
            file_name,
            crate::storage::download_href(&text),
            Snapshot::of(editor),
        ));
        Ok(None)
    }
}

/// Why [`save_current`] wrote nothing.
#[cfg(not(all(kind_mobile, target_os = "android")))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SaveError {
    /// The label cannot be saved as it is (too large); the text is the whole sentence.
    Refused(String),
    /// The folder could not be written, for this reason.
    #[cfg_attr(not(any(feature = "desktop", kind_mobile)), allow(dead_code))]
    Write(String),
}

#[cfg(not(all(kind_mobile, target_os = "android")))]
impl SaveError {
    /// The sentence to show.
    pub(crate) fn note(&self) -> String {
        match self {
            Self::Refused(sentence) => sentence.clone(),
            Self::Write(why) => save_failed_note(why),
        }
    }
}

/// How a Save ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SaveOutcome {
    /// The label was written, and `name` is what to call the file when it is known.
    Saved { name: Option<String> },
    /// The person closed the save window: nothing was written and nothing is marked saved.
    #[cfg_attr(not(kind_mobile), allow(dead_code))]
    Closed,
    /// The browser was offered a download; only the person can say whether it was kept.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    DownloadOffered,
}

/// What a Save says when the person closed the save window.
pub(crate) const SAVE_CLOSED: &str = "Nothing was saved. The label is still open.";

/// What a failed Save says. A phone says no technical reason and sends nobody to a folder: the
/// app's own folders are not something a person can reach. (On Android the save's own error is
/// already the whole sentence.)
#[cfg(all(kind_mobile, not(target_os = "android")))]
pub(crate) fn save_failed_note(_why: &str) -> String {
    crate::mobile_native::SAVE_FAILED_PHONE.to_string()
}

/// What a failed Save says, with the reason.
#[cfg(not(kind_mobile))]
pub(crate) fn save_failed_note(why: &str) -> String {
    format!("{SAVE_FAILED}{why}")
}

/// Saves the label as it stands, for every place that saves from a button or a question. On
/// Android the save window is awaited; elsewhere this wraps [`save_current`]. An error is the
/// whole sentence to show.
pub(crate) async fn save_now(editor: Signal<Editor>) -> Result<SaveOutcome, String> {
    #[cfg(all(kind_mobile, target_os = "android"))]
    {
        save_phone(editor, |name, text| async move {
            crate::mobile_native::save_label(&name, &text).await
        })
        .await
    }
    #[cfg(not(all(kind_mobile, target_os = "android")))]
    {
        match save_current(&editor.peek()) {
            Ok(Some(path)) => Ok(SaveOutcome::Saved {
                name: std::path::Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned()),
            }),
            Ok(None) => Ok(SaveOutcome::DownloadOffered),
            Err(e) => Err(e.note()),
        }
    }
}

/// The phone's save: takes the text, the document id and the fingerprint, waits for `write`
/// (the system save window), and marks saved only what was written: the fingerprint taken
/// before the wait, and only if the same document is still open.
#[cfg(kind_mobile)]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
async fn save_phone<F, Fut>(editor: Signal<Editor>, write: F) -> Result<SaveOutcome, String>
where
    F: FnOnce(String, String) -> Fut,
    Fut: Future<Output = Result<crate::mobile_native::SavedLabel, String>>,
{
    use crate::mobile_native::SavedLabel;
    let (file_name, text, id, snapshot) = {
        let ed = editor.peek();
        (
            file_name_for(&ed.document().name),
            file_text(&ed)?.0,
            ed.document().id,
            Snapshot::of(&ed),
        )
    };
    match write(file_name, text).await? {
        SavedLabel::Closed => Ok(SaveOutcome::Closed),
        SavedLabel::Saved { name } => {
            if editor.peek().document().id == id {
                *SAVED.write() = Some(snapshot);
            }
            Ok(SaveOutcome::Saved { name })
        }
    }
}

/// A browser download request is complete only when the person confirms that copy.
fn confirm_download(editor: &Editor, snapshot: Snapshot) -> bool {
    if Snapshot::of(editor) != snapshot {
        return false;
    }
    *SAVED.write() = Some(snapshot);
    true
}

/// Desktop: ask where to save with the system dialog, write the file there, and
/// remember the folder for next time. Returns the chosen path (None = the user
/// cancelled, so nothing is marked saved).
#[cfg(feature = "desktop")]
pub(crate) async fn save_with_dialog(editor: Signal<Editor>) -> Result<Option<String>, SaveError> {
    let (file_name, text, id, snapshot) = {
        let ed = editor.read();
        (
            file_name_for(&ed.document().name),
            file_text(&ed).map_err(SaveError::Refused)?.0,
            ed.document().id,
            Snapshot::of(&ed),
        )
    };
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title("Save the label")
        .set_file_name(&file_name)
        .add_filter("Reyin label", &["json"]);
    if let Some(dir) = crate::storage::read_setting(LAST_DIR_SETTING) {
        dialog = dialog.set_directory(dir);
    }
    let Some(file) = dialog.save_file().await else {
        return Ok(None);
    };
    let path = file.path().to_path_buf();
    std::fs::write(&path, text.as_bytes()).map_err(|e| SaveError::Write(e.to_string()))?;
    let path_str = path.display().to_string();
    *LAST_SAVED.write() = path_str.clone();
    crate::storage::write_setting(LAST_SAVED_SETTING, &path_str);
    if let Some(parent) = path.parent() {
        crate::storage::write_setting(LAST_DIR_SETTING, &parent.display().to_string());
    }
    if editor.peek().document().id == id {
        *SAVED.write() = Some(snapshot);
    }
    Ok(Some(path_str))
}

/// Click the rendered download link (web) so Save first really hands the file
/// over before the preset replaces it. Returns whether the link was there and
/// was clicked.
#[cfg(not(feature = "desktop"))]
pub(crate) async fn trigger_web_download() -> bool {
    let download = WEB_DOWNLOAD
        .peek()
        .as_ref()
        .map(|(_, _, snapshot)| snapshot.file);
    let Some(snapshot) = download else {
        return false;
    };
    trigger_web_download_for(snapshot).await
}

#[cfg(not(feature = "desktop"))]
async fn trigger_web_download_for(snapshot: u64) -> bool {
    let script = format!("setTimeout(() => {{
        const a = document.getElementById('web-download');
        if (a?.dataset.snapshot === '{snapshot}') {{ const link = a.cloneNode(false); link.removeAttribute('id'); a.after(link); link.click(); link.remove(); dioxus.send(true); }} else {{ dioxus.send(false); }}
    }}, 30);
    await new Promise(() => {{}});");
    let mut eval = document::eval(&script);
    eval.recv::<bool>().await.unwrap_or(false)
}

/// Desktop has no download link to click.
#[cfg(feature = "desktop")]
pub(crate) async fn trigger_web_download() -> bool {
    false
}

/// Run File > Save from any workspace, including the current field draft.
pub(crate) fn request_save(editor: Signal<Editor>) {
    spawn(async move {
        crate::flush_active_field().await;
        #[cfg(feature = "desktop")]
        match save_with_dialog(editor).await {
            Ok(Some(path)) => note_saved(&editor.peek(), format!("Saved to {path}.")),
            // The person closed the dialog.
            Ok(None) => {}
            Err(SaveError::Refused(sentence)) => *FILE_NOTE.write() = (sentence, true),
            Err(SaveError::Write(e)) => *FILE_NOTE.write() = (format!("{SAVE_FAILED} ({e})"), true),
        }
        #[cfg(not(feature = "desktop"))]
        match save_now(editor).await {
            Ok(SaveOutcome::Saved { name }) => {
                note_saved(&editor.peek(), saved_note(name.as_deref()));
            }
            Ok(SaveOutcome::Closed) => *FILE_NOTE.write() = (SAVE_CLOSED.to_string(), false),
            Ok(SaveOutcome::DownloadOffered) => {
                *FILE_NOTE.write() = (
                    "Click the download link to save the label file.".to_string(),
                    false,
                );
                crate::library_panel::focus_after_render("web-download");
            }
            Err(note) => *FILE_NOTE.write() = (note, true),
        }
    });
}

/// What File > Save says on a phone. On iOS the file goes to the Files app; on
/// Android it is where the person chose, which Reyin cannot name beyond the file's own name.
#[cfg(not(feature = "desktop"))]
fn saved_note(name: Option<&str>) -> String {
    match name {
        None => "Saved where you chose.".to_string(),
        Some(name) if cfg!(kind_mobile) && !cfg!(target_os = "android") => {
            format!("Saved {name} to the Files app.")
        }
        Some(name) => format!("Saved {name}."),
    }
}

/// Open the browser file picker directly from the initiating click or key.
#[cfg(not(any(feature = "desktop", kind_mobile)))]
pub(crate) fn open_web_picker() {
    invalidate_open_request();
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::JsCast;
        if let Some(input) = web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| document.get_element_by_id("file-open-input"))
            .and_then(|element| element.dyn_into::<web_sys::HtmlInputElement>().ok())
        {
            input.click();
        }
    }
}

/// Whether the notice with its Dismiss button is on screen: not on a capture page, which shows
/// no interruption.
fn file_note_shown() -> bool {
    !crate::capture_mode() && !FILE_NOTE().0.is_empty()
}

/// The label's file picker and its confirmations, download link and status strip.
/// The name and the unsaved state live in the Label section of the Inspector.
#[component]
pub fn FileBar(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    tab: Signal<Tab>,
) -> Element {
    // Bumped after each read so the file box starts empty and the same file can be opened again.
    let mut requested_download = use_signal(|| None::<Snapshot>);
    let mut open_rev = use_signal(|| 0u32);
    use_effect(move || {
        let pending = OPEN_PENDING.read().is_some();
        if !pending {
            return;
        }
        let ticket = *OPEN_REQUEST.peek();
        spawn(async move {
            crate::flush_active_field().await;
            accept_open_request(ticket, || {
                if OPEN_PENDING.peek().is_none() {
                    return;
                }
                if is_unsaved(&editor.peek()) {
                    crate::library_panel::focus_after_render("open-confirm-save");
                } else {
                    open_in_design(editor, selected, tab);
                }
            });
        });
    });
    let cancel_open = dismiss_open_offer;

    // What Save first would leave out, said before the button.
    let left_out = not_kept_sentence(&editor.read());
    let visible = OPEN_PENDING().is_some()
        || NEW_PENDING()
        || close_pending()
        || WEB_DOWNLOAD().is_some()
        || file_note_shown();
    rsx! {
        div { class: if visible { "file-bar file-strip" } else { "file-bar" },
            // Reached by the browser menus, keyboard shortcut and Welcome card. The phone app
            // opens a file through the system picker instead (`open_with_native_picker`): the
            // framework's own file input never answers in its web view.
            if !cfg!(kind_mobile) {
            div { class: "file-host", hidden: true,
                input {
                    key: "{open_rev}",
                    id: "file-open-input",
                    r#type: "file",
                    tabindex: "-1",
                    accept: ".json,application/json",
                    onchange: move |e| {
                        let Some(file) = e.files().into_iter().next() else { return };
                        let ticket = *OPEN_REQUEST.peek();
                        // Reset even if the next selection names the same file.
                        open_rev += 1;
                        spawn(async move {
                            // Capture mode counts the document load as pending work.
                            #[cfg(not(feature = "desktop"))]
                            let _pending = crate::capture::pending_through_frame();
                            let limit = reyin_editor_core::store::MAX_FILE_BYTES;
                            let read = if file.size() > limit as u64 {
                                Err("the label file is larger than 8 MiB".to_string())
                            } else {
                                file.read_string().await.map_err(|err| format!("could not read the file: {err}"))
                            };
                            accept_open_request(ticket, || offer_label_at(file.name(), None, read));
                        });
                    },
                }
            }
            }
            if let Some((file_name, _, _, _)) = OPEN_PENDING() {
                span { class: "confirm", role: "group", "aria-labelledby": "open-confirm-prompt",
                    onkeydown: move |e: KeyboardEvent| {
                        if e.key() == Key::Escape {
                            e.prevent_default();
                            e.stop_propagation();
                            cancel_open();
                        }
                    },
                    span { id: "open-confirm-prompt", "Open {file_name}? The current label has unsaved changes.{left_out}" }
                    button {
                        id: "open-confirm-save",
                        class: "primary",
                        r#type: "button",
                        onclick: move |_| save_then_open(editor, selected, tab),
                        "Save first"
                    }
                    button {
                        class: "danger",
                        r#type: "button",
                        onclick: move |_| open_in_design(editor, selected, tab),
                        "Replace"
                    }
                    button { r#type: "button", onclick: move |_| cancel_open(), "Cancel" }
                }
            }
            if NEW_PENDING() {
                span {
                    class: "confirm",
                    role: "group",
                    "aria-live": "polite",
                    onkeydown: move |e: KeyboardEvent| {
                        if e.key() == Key::Escape {
                            e.prevent_default();
                            e.stop_propagation();
                            *NEW_PENDING.write() = false;
                        }
                    },
                    "Start a new label? The current label has unsaved changes.{left_out}"
                    button {
                        id: "new-confirm-save",
                        class: "primary",
                        r#type: "button",
                        autofocus: true,
                        onclick: move |_| save_then_new(editor, selected),
                        "Save first"
                    }
                    button {
                        class: "danger",
                        r#type: "button",
                        onclick: move |_| start_new_label(editor, selected),
                        "Replace"
                    }
                    button {
                        class: "text-button",
                        r#type: "button",
                        onclick: move |_| *NEW_PENDING.write() = false,
                        "Cancel"
                    }
                }
            }
            {close_question(editor)}
            if let Some((file_name, href, snapshot)) = WEB_DOWNLOAD() {
                a {
                    id: "web-download",
                    href: "{href}",
                    download: "{file_name}",
                    "data-snapshot": "{snapshot.file}",
                    onclick: move |_| {
                        let replacing = OPEN_PENDING.peek().is_some() || *NEW_PENDING.peek();
                        requested_download.set(Some(snapshot));
                        let note = if replacing {
                            "After the label file is saved, choose Replace to continue."
                        } else {
                            "Requested the label download."
                        };
                        *FILE_NOTE.write() = (note.to_string(), false);
                    },
                    "Download {file_name}"
                }
                if requested_download() == Some(snapshot) && OPEN_PENDING.read().is_none() && !NEW_PENDING() {
                    button {
                        r#type: "button",
                        onclick: move |_| {
                            if confirm_download(&editor.peek(), snapshot) {
                                note_saved(&editor.peek(), "Marked the downloaded label as saved.".into());
                            } else {
                                *FILE_NOTE.write() = ("The label has changed. Save again to keep the latest edits.".to_string(), false);
                            }
                            requested_download.set(None);
                            *WEB_DOWNLOAD.write() = None;
                        },
                        "I kept the file"
                    }
                }
            }
            if visible && cfg!(feature = "desktop") && !LAST_SAVED().is_empty() {
                span { class: "hint last-path", title: "Last saved label", "Last saved: {LAST_SAVED()}" }
            }
            if file_note_shown() {
                span { class: if FILE_NOTE().1 { "note bad" } else { "note" }, role: "status", "{FILE_NOTE().0}" }
                button {
                    r#type: "button",
                    class: "text-button",
                    onclick: move |_| *FILE_NOTE.write() = (String::new(), false),
                    "Dismiss"
                }
            }
        }
    }
}

/// Desktop: ask for a label file with the system dialog (File > Open).
#[cfg(feature = "desktop")]
pub(crate) async fn open_with_dialog() {
    let ticket = invalidate_open_request();
    let Some(file) = rfd::AsyncFileDialog::new()
        .set_title("Open a label")
        .add_filter("Reyin label", &["json"])
        .pick_file()
        .await
    else {
        return;
    };
    let name = file.file_name();
    let path = file.path().display().to_string();
    let file_path = file.path().to_path_buf();
    let text = tokio::task::spawn_blocking(move || {
        let bytes = crate::storage::read_bounded_file(
            &file_path,
            reyin_editor_core::store::MAX_FILE_BYTES as u64,
        )?;
        String::from_utf8(bytes).map_err(|_| "the file is not text".to_string())
    })
    .await
    .map_err(|_| "Reyin could not read that file.".to_string())
    .and_then(std::convert::identity);
    accept_open_request(ticket, || offer_label_at(name, Some(path), text));
}

/// The phone app: ask for a label file with the system picker (File > Open). The native side
/// hands back a copy; it is read with the size bound and deleted whatever happens.
#[cfg(kind_mobile)]
pub(crate) async fn open_with_native_picker() {
    use crate::mobile_native::{PickOutcome, pick_label};
    let ticket = invalidate_open_request();
    match pick_label().await {
        Ok(PickOutcome::Closed) => {}
        Ok(PickOutcome::File(file)) => {
            let text =
                String::from_utf8(file.bytes).map_err(|_| "the file is not text".to_string());
            accept_open_request(ticket, || offer_label_at(file.name, None, text));
        }
        Err(message) => accept_open_request(ticket, || *FILE_NOTE.write() = (message, true)),
    }
}

/// Whether the close question is showing (desktop only).
fn close_pending() -> bool {
    #[cfg(feature = "desktop")]
    {
        CLOSE_PENDING()
    }
    #[cfg(not(feature = "desktop"))]
    {
        false
    }
}

/// The close question of the desktop window (nothing in the other builds).
fn close_question(editor: Signal<Editor>) -> Element {
    #[cfg(feature = "desktop")]
    {
        rsx! { crate::close_guard::CloseQuestion { editor } }
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = editor;
        VNode::empty()
    }
}

/// Product / price with an Image variable "Logo" whose typed value the file does not keep,
/// for the tests of every question and note that has to name it.
#[cfg(test)]
pub(crate) fn test_editor_with_logo() -> Editor {
    let mut doc = reyin_templates::builtin::get("builtin:product-price").expect("template");
    doc.variables.push(
        serde_json::from_value(serde_json::json!({
            "key": "logo", "kind": {"type": "image"}, "label": "Logo"
        }))
        .expect("image variable"),
    );
    let mut values = reyin_templates::builtin::sample("builtin:product-price").expect("sample");
    values.insert(
        "logo".into(),
        serde_json::json!(format!("sha256:{}", "0".repeat(64))),
    );
    Editor::with_values(doc, values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        Editor::new(crate::test_label_document(40_000, 30_000))
    }

    /// Renders `app` and fails when it did not finish: the framework catches a panic in a
    /// component (a failed assertion included) and draws nothing for it, so the test looks
    /// for the "ok" the component returns last.
    fn run(app: fn() -> Element) {
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("<span>ok</span>"),
            "the component stopped: {html}"
        );
    }

    #[test]
    fn a_fresh_label_is_saved_and_edits_make_it_unsaved() {
        fn app() -> Element {
            let mut ed = editor();
            mark_saved(&ed);
            assert!(!is_unsaved(&ed), "a just-opened label is saved");
            ed.set_name("Better label");
            assert!(is_unsaved(&ed), "a rename is an unsaved change");
            mark_saved(&ed);
            assert!(!is_unsaved(&ed));
            ed.apply(reyin_editor_core::Command::AddElement {
                element: serde_json::from_value(serde_json::json!({
                    "type": "text", "id": "new", "text": "new",
                    "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
                }))
                .expect("text"),
                index: 0,
            })
            .expect("add");
            assert!(is_unsaved(&ed), "an element edit is an unsaved change");
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn fingerprints_differ_for_different_variable_values() {
        fn app() -> Element {
            let mut doc = crate::test_label_document(40_000, 30_000);
            doc.variables.push(
                serde_json::from_value(serde_json::json!({
                    "key": "name", "kind": {"type": "text"}, "label": "Name"
                }))
                .expect("text variable"),
            );
            let mut ed = Editor::new(doc);
            mark_saved(&ed);
            // A value for no declared variable is shown nowhere and never saved.
            ed.apply(reyin_editor_core::Command::SetVariable {
                name: "stray".into(),
                value: Some(serde_json::json!("x")),
            })
            .expect("variable");
            assert!(!is_unsaved(&ed));
            ed.apply(reyin_editor_core::Command::SetVariable {
                name: "name".into(),
                value: Some(serde_json::json!("Ana")),
            })
            .expect("variable");
            assert!(is_unsaved(&ed), "variable values are part of the file");
            rsx! { span { "ok" } }
        }
        run(app);
    }

    /// A file that is no label says the plain sentence and nothing of the reader's own words
    /// (a line and column of the JSON, "invalid label document"); a label of a newer Reyin
    /// says so instead of calling itself no label.
    #[test]
    fn a_file_that_is_no_label_gets_the_plain_sentence_only() {
        fn app() -> Element {
            offer_label("bad.reyin.json".into(), Ok("made-up text".into()));
            assert_eq!(FILE_NOTE(), (NOT_A_LABEL.to_string(), true));
            assert!(OPEN_PENDING.peek().is_none(), "nothing is offered to open");
            offer_label("n.reyin.json".into(), Ok("{\"schemaVersion\": 99}".into()));
            assert_eq!(FILE_NOTE(), (NEWER_LABEL.to_string(), true));
            rsx! { span { "ok" } }
        }
        run(app);
        for text in ["", "[]", "{}", "{\"schemaVersion\": \"5\"}"] {
            let note = read_label_file("x.reyin.json", Ok(text.into())).expect_err("no label");
            assert_eq!(note, NOT_A_LABEL, "{text}");
        }
    }

    #[test]
    fn opening_a_file_is_the_new_baseline_and_updates_the_last_path() {
        fn app() -> Element {
            let editor = use_signal(editor);
            let selected = use_signal(|| None::<usize>);
            let mut doc = crate::test_label_document(50_000, 30_000);
            doc.elements.clear();
            offer_label_at(
                "opened.reyin.json".to_string(),
                Some("/tmp/opened.reyin.json".to_string()),
                Ok(label_to_json(&doc)),
            );
            let opened = apply_pending_open(editor, selected).expect("pending open");
            assert_eq!(opened, "opened.reyin.json");
            assert!(
                !is_unsaved(&editor.read()),
                "the opened file is the baseline"
            );
            assert_eq!(LAST_SAVED(), "/tmp/opened.reyin.json");
            assert!(FILE_NOTE().0.contains("Opened"), "{}", FILE_NOTE().0);
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn opening_a_file_with_content_past_the_margins_moves_it_in_as_one_undo_step() {
        fn app() -> Element {
            let mut editor = use_signal(editor);
            let selected = use_signal(|| None::<usize>);
            // The test label's two text lines start 1 mm from the edge: inside the label, past
            // the 3 mm default margin.
            let doc = crate::test_label_document(50_000, 30_000);
            let count = doc.elements.len();
            offer_label_at("old.reyin.json".to_string(), None, Ok(label_to_json(&doc)));
            apply_pending_open(editor, selected).expect("pending open");
            assert!(crate::safe_area::outside(editor.read().document()).is_empty());
            assert!(is_unsaved(&editor.read()), "the move is a change to save");
            let note = FILE_NOTE().0;
            // Whether they are moved or made smaller depends on their size; both are said.
            assert!(
                note.contains(&format!("{count} items")) && note.contains("inside the margins"),
                "{note}"
            );
            // One undo step brings the file back as it was opened.
            editor.write().undo();
            assert_eq!(editor.read().document().elements, doc.elements);
            rsx! { span { "ok" } }
        }
        run(app);
    }

    // The browser save only: the phone and the desktop write a file and return its path.
    #[cfg(not(any(feature = "desktop", kind_mobile)))]
    #[test]
    fn a_save_on_a_capture_page_writes_no_last_saved_name() {
        fn app() -> Element {
            let _guard = crate::storage::TEST_SETTINGS_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            crate::storage::write_setting(LAST_SAVED_SETTING, "");
            crate::capture::set_for_test(Some(crate::capture::Capture {
                demo: None,
                theme: None,
            }));
            let ed = editor();
            let result = save_current(&ed).expect("offers a download");
            assert!(result.is_none(), "the web returns no path");
            assert!(WEB_DOWNLOAD().is_some(), "the download is still offered");
            assert!(LAST_SAVED().is_empty(), "no name is remembered");
            assert_eq!(
                crate::storage::read_setting(LAST_SAVED_SETTING),
                None,
                "and none is stored"
            );
            crate::capture::set_for_test(None);
            rsx! { span { "ok" } }
        }
        run(app);
    }

    // The browser save only: the phone and the desktop write a file and return its path.
    #[cfg(not(any(feature = "desktop", kind_mobile)))]
    #[test]
    fn a_web_save_does_not_mark_the_label_saved_before_the_download() {
        fn app() -> Element {
            let mut ed = editor();
            mark_saved(&ed);
            ed.set_name("Web label");
            let result = save_current(&ed).expect("offers a download");
            assert!(result.is_none(), "the web returns no path");
            assert!(WEB_DOWNLOAD().is_some(), "the link is ready");
            assert!(
                is_unsaved(&ed),
                "Save first must keep asking until the download is handled"
            );
            let snapshot = Snapshot::of(&ed);
            ed.set_name("Later edits");
            assert!(!confirm_download(&ed, snapshot));
            assert!(is_unsaved(&ed));
            ed.set_name("Web label");
            assert!(confirm_download(&ed, snapshot));
            assert!(!is_unsaved(&ed));
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn newer_or_canceled_open_requests_reject_stale_file_reads() {
        fn app() -> Element {
            let first = invalidate_open_request();
            let second = invalidate_open_request();
            let doc = crate::test_label_document(50_000, 30_000);
            let offer = || offer_label("picked.reyin.json".into(), Ok(label_to_json(&doc)));
            accept_open_request(first, || panic!("the first read is stale"));
            assert!(OPEN_PENDING().is_none());
            accept_open_request(second, offer);
            assert!(OPEN_PENDING().is_some());
            invalidate_open_request();
            accept_open_request(second, || panic!("the second read was canceled"));
            assert!(OPEN_PENDING().is_none());
            rsx! { span { "ok" } }
        }
        run(app);
    }

    // The browser save only: the phone and the desktop write a file and return its path.
    #[cfg(not(any(feature = "desktop", kind_mobile)))]
    #[test]
    fn web_save_first_keeps_the_label_and_waits_for_explicit_replace() {
        fn app() -> Element {
            let mut editor = use_signal(editor);
            mark_saved(&editor.peek());
            editor.write().set_name("Unsaved label");
            *NEW_PENDING.write() = true;
            // The web save needs no waiting: one poll finishes it.
            let mut save = Box::pin(save_before_replacing(editor));
            let std::task::Poll::Ready(before) = save
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
            else {
                panic!("the web save does not wait");
            };
            apply_before(before, || panic!("the download can still be canceled"));
            assert!(NEW_PENDING());
            assert!(WEB_DOWNLOAD().is_some());
            assert!(is_unsaved(&editor.peek()));
            assert_eq!(editor.peek().document().name, "Unsaved label");
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn a_new_label_is_empty_untitled_and_at_the_default_size() {
        fn app() -> Element {
            // The default size, not a remembered one.
            *crate::REMEMBER_LABEL.write() = false;
            let doc = new_label_document();
            assert_eq!(doc.name, "Untitled label");
            assert!(doc.elements.is_empty(), "a new label starts empty");
            assert_eq!(doc.media.size.width.0, DEFAULT_NEW_WIDTH_MM * 1_000);
            assert_eq!(
                doc.media.size.length.map(|l| l.0),
                Some(DEFAULT_NEW_LENGTH_MM * 1_000)
            );
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn a_new_label_uses_a_fractional_or_continuous_remembered_size() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                *crate::REMEMBER_LABEL.write() = true;
                crate::storage::write_setting("label-remember-width", "40.5");
                crate::storage::write_setting("label-remember-length", "30.25");
                crate::storage::write_setting("label-remember-dpi", "300");
                let fixed = new_label_document();
                assert_eq!(fixed.media.size.width.0, 40_500);
                assert_eq!(fixed.media.size.length.map(|l| l.0), Some(30_250));
                assert_eq!(
                    fixed.media.dpi,
                    reyin_model::media::DpiChoice::Fixed(reyin_model::units::Dpi::square(300))
                );
                // A blank remembered length is continuous stock, not 0 mm.
                crate::storage::write_setting("label-remember-length", "");
                let continuous = new_label_document();
                assert_eq!(continuous.media.size.width.0, 40_500);
                assert_eq!(continuous.media.size.length, None);
                assert_eq!(
                    continuous.media.kind,
                    reyin_model::media::MediaKind::Continuous
                );
                // Leave no remembered choice behind for the other tests.
                crate::storage::write_setting("label-remember", "0");
                crate::storage::write_setting("label-remember-width", "");
                crate::storage::write_setting("label-remember-length", "");
                crate::storage::write_setting("label-remember-dpi", "");
                *crate::REMEMBER_LABEL.write() = false;
            });
            rsx! { span { "remembered" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn starting_a_new_label_replaces_the_document_and_clears_its_file() {
        fn app() -> Element {
            let editor = use_signal(|| {
                let ed = Editor::new(crate::test_label_document(50_000, 30_000));
                mark_saved(&ed);
                ed
            });
            let selected = use_signal(|| Some(0usize));
            use_hook(move || {
                *crate::REMEMBER_LABEL.write() = false;
                *LAST_SAVED.write() = "/tmp/old.reyin.json".to_string();
                start_new_label(editor, selected);
                assert_eq!(editor.read().document().name, "Untitled label");
                assert!(editor.read().document().elements.is_empty());
                assert!(selected().is_none(), "the old selection is gone");
                assert!(!is_unsaved(&editor.read()), "a fresh label is the baseline");
                assert!(LAST_SAVED().is_empty(), "no file is attached yet");
                assert!(FILE_NOTE().0.contains("new label"), "{}", FILE_NOTE().0);
                assert!(
                    FILE_NOTE().0.contains("/tmp/old.reyin.json"),
                    "the old saved path stays findable: {}",
                    FILE_NOTE().0
                );
                assert!(!NEW_PENDING());
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn one_confirmation_replaces_the_other() {
        fn app() -> Element {
            let doc = crate::test_label_document(50_000, 30_000);
            use_hook(move || {
                *NEW_PENDING.write() = true;
                offer_label("opened.reyin.json".to_string(), Ok(label_to_json(&doc)));
                assert!(!NEW_PENDING(), "Open replaces a pending New");
                assert!(OPEN_PENDING().is_some());
                *OPEN_PENDING.write() = None;
                *NEW_PENDING.write() = true;
                *OPEN_PENDING.write() = None;
                assert!(NEW_PENDING());
                *NEW_PENDING.write() = false;
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn unsaved_edits_are_guarded_before_a_new_label() {
        fn app() -> Element {
            let editor = use_signal(|| {
                let mut ed = Editor::new(crate::test_label_document(50_000, 30_000));
                mark_saved(&ed);
                ed.set_name("Work in progress");
                ed
            });
            let selected = use_signal(|| None::<usize>);
            use_hook(move || {
                *crate::REMEMBER_LABEL.write() = false;
                assert!(is_unsaved(&editor.read()));
                request_new_label(editor, selected);
                assert!(NEW_PENDING(), "the label waits for an answer");
                assert_eq!(
                    editor.read().document().name,
                    "Work in progress",
                    "nothing is discarded before the answer"
                );
                // Cancel keeps it; Replace starts the empty label.
                *NEW_PENDING.write() = false;
                assert_eq!(editor.read().document().name, "Work in progress");
                start_new_label(editor, selected);
                assert_eq!(editor.read().document().name, "Untitled label");
                assert!(!NEW_PENDING());
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn a_clean_label_starts_a_new_one_without_a_question() {
        fn app() -> Element {
            let editor = use_signal(|| {
                let ed = Editor::new(crate::test_label_document(50_000, 30_000));
                mark_saved(&ed);
                ed
            });
            let selected = use_signal(|| None::<usize>);
            use_hook(move || {
                *crate::REMEMBER_LABEL.write() = false;
                request_new_label(editor, selected);
                assert!(!NEW_PENDING(), "no question when nothing would be lost");
                assert_eq!(editor.read().document().name, "Untitled label");
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_new_confirmation_offers_save_replace_and_cancel() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            use_hook(|| *NEW_PENDING.write() = true);
            let tab = use_signal(|| Tab::Design);
            rsx! { FileBar { editor, selected, tab } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        for needed in [
            "new-confirm-save",
            "Save first",
            "Replace",
            "Cancel",
            "Start a new label?",
            "autofocus",
        ] {
            assert!(html.contains(needed), "missing {needed}: {html}");
        }
    }

    #[test]
    fn typed_text_that_reached_the_document_is_guarded_before_new() {
        fn app() -> Element {
            let mut editor = use_signal(|| {
                let ed = Editor::new(crate::test_label_document(50_000, 30_000));
                mark_saved(&ed);
                ed
            });
            let selected = use_signal(|| None::<usize>);
            use_hook(move || {
                *crate::REMEMBER_LABEL.write() = false;
                // What the in-place field writes on blur/Enter before New runs.
                editor
                    .write()
                    .apply(reyin_editor_core::Command::PatchElement {
                        index: 0,
                        patch: reyin_editor_core::ElementPatch::Text {
                            text: "Typed in place".into(),
                        },
                    })
                    .expect("text patch");
                assert!(is_unsaved(&editor.read()));
                request_new_label(editor, selected);
                assert!(NEW_PENDING(), "the typed label asks before it is replaced");
                assert_eq!(
                    match &editor.read().document().elements[0] {
                        reyin_model::label::Element::Text(t) => t.text.clone(),
                        _ => panic!("text"),
                    },
                    "Typed in place",
                    "nothing typed is lost before the answer"
                );
                *NEW_PENDING.write() = false;
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    /// Product / price (revision 1) with the values a person typed.
    fn priced() -> Editor {
        let doc = reyin_templates::builtin::get("builtin:product-price").expect("template");
        let values = reyin_templates::builtin::sample("builtin:product-price").expect("sample");
        Editor::with_values(doc, values)
    }

    /// Opens `text` the way the file strip does, as the baseline.
    fn open_text(editor: Signal<Editor>, text: String) -> String {
        let selected = use_signal(|| None::<usize>);
        offer_label("saved.reyin.json".into(), Ok(text));
        apply_pending_open(editor, selected).expect("opens");
        FILE_NOTE().0
    }

    #[test]
    fn a_saved_label_opens_with_its_values_and_draws_the_same() {
        fn app() -> Element {
            let before = priced();
            let (text, hash) = file_text(&before).expect("saves");
            assert!(text.contains("\"schemaVersion\": 5"), "{text}");
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let note = open_text(editor, text);
            assert_eq!(editor.read().variables(), before.variables());
            assert!(note.contains("back in Variables"), "{note}");
            let (drawn, missing) = crate::resolve_for_view(&editor.read(), None).expect("draws");
            assert!(missing.is_empty(), "{missing}");
            assert_eq!(drawn, crate::resolve_at(&before, None).expect("draws"));
            // The opened label is saved: its own file text is the one that was written.
            assert_eq!(file_text(&editor.read()).expect("text").1, hash);
            assert!(!is_unsaved(&editor.read()));
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn clearing_the_values_gives_back_the_original_revision_1_file() {
        fn app() -> Element {
            let original = label_to_json(priced().document());
            let mut editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            open_text(editor, file_text(&priced()).expect("saves").0);
            let keys: Vec<String> = editor.read().variables().keys().cloned().collect();
            for name in keys {
                (editor.write())
                    .apply(reyin_editor_core::Command::SetVariable { name, value: None })
                    .expect("cleared");
            }
            assert!(
                is_unsaved(&editor.read()),
                "clearing the values is a change to save"
            );
            let (cleared, _) = file_text(&editor.read()).expect("saves");
            assert!(cleared.contains("\"schemaVersion\": 1"));
            assert_eq!(cleared, original, "byte for byte");
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn a_label_saved_without_values_shows_its_design_and_asks_for_them() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let note = open_text(editor, label_to_json(priced().document()));
            let ask =
                "Type a value for Product, Price and SKU in Variables to see the whole label.";
            assert!(note.contains(ask), "{note}");
            assert!(
                crate::shell::flyout_open("variables"),
                "the Variables panel opens"
            );
            let dpi = use_signal(|| None::<u16>);
            use_context_provider(move || crate::PrinterDpi(dpi));
            let view = crate::canvas::use_preview(editor).read().clone();
            assert_eq!(view.note, ask, "the canvas says it above the picture");
            assert!(view.failures.is_empty(), "{:?}", view.failures);
            let ed = editor.read();
            let (_, said) = crate::resolve_for_view(&ed, None).expect("the design draws");
            assert_eq!(said, ask);
            crate::props_panel::draws(&ed, None).expect("the properties check draws it");
            for element in &ed.document().elements {
                crate::fit::draws_alone(ed.document(), element).expect("each element fits");
            }
            let printed = crate::print_tab::render(&ed, None)
                .err()
                .expect("printing stays strict");
            assert_eq!(printed, ask);
            for text in [note, said, printed] {
                assert!(!text.contains("template resolve failed"), "{text}");
            }
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn a_missing_qr_value_says_where_it_comes_from() {
        let mut doc = priced().document().clone();
        doc.variables = vec![
            serde_json::from_value(serde_json::json!({
                "key": "wifi", "kind": {"type": "qr"}, "label": "Wi-Fi", "required": true
            }))
            .expect("qr variable"),
        ];
        let ed = Editor::new(doc);
        assert_eq!(
            crate::missing_values_sentence(&ed),
            "QR code is filled by its template or batch."
        );
    }

    #[test]
    fn a_value_the_file_does_not_keep_is_named_before_and_after_save() {
        fn app() -> Element {
            let mut doc = priced().document().clone();
            doc.variables.push(
                serde_json::from_value(serde_json::json!({
                    "key": "logo", "kind": {"type": "image"}, "label": "Logo"
                }))
                .expect("image variable"),
            );
            let mut editor = use_signal(|| Editor::with_values(doc, priced().variables().clone()));
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            use_hook(move || {
                mark_saved(&editor.peek());
                (editor.write())
                    .apply(reyin_editor_core::Command::SetVariable {
                        name: "logo".into(),
                        value: Some(serde_json::json!(format!("sha256:{}", "0".repeat(64)))),
                    })
                    .expect("typed");
                // The file text is the same, yet the label is not saved: the value would
                // be lost with no word if New or Open replaced it.
                assert!(is_unsaved(&editor.peek()));
                assert_eq!(
                    not_kept_sentence(&editor.peek()),
                    " Logo will not be saved in the file."
                );
                assert_eq!(
                    saved_but_not_kept(&editor.peek()),
                    " Logo is not saved in the file."
                );
                *NEW_PENDING.write() = true;
            });
            rsx! { FileBar { editor, selected, tab } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        let question = "Start a new label? The current label has unsaved changes. Logo will not be saved in the file.";
        assert!(html.contains(question), "{html}");
        let before_button = html.find(question).expect("question");
        assert!(before_button < html.find("Save first").expect("button"));
    }

    #[test]
    fn the_open_question_names_a_value_the_file_does_not_keep() {
        fn app() -> Element {
            let editor = use_signal(test_editor_with_logo);
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            use_hook(|| {
                offer_label(
                    "other.reyin.json".into(),
                    Ok(label_to_json(priced().document())),
                );
            });
            rsx! { FileBar { editor, selected, tab } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        let question = "Open other.reyin.json? The current label has unsaved changes. Logo will not be saved in the file.";
        let at = html.find(question).unwrap_or_else(|| panic!("{html}"));
        assert!(at < html.find("Save first").expect("button"), "{html}");
    }

    /// After a Save, the note and the label's settings both say what the file left out, so
    /// "Saved" never stands alone while a typed value is missing from the file.
    #[test]
    fn after_a_save_the_note_and_the_settings_name_what_the_file_left_out() {
        fn app() -> Element {
            let ed = use_signal(test_editor_with_logo);
            let selected = use_signal(|| None::<usize>);
            let dpi = use_signal(|| None::<u16>);
            use_context_provider(move || crate::PrinterDpi(dpi));
            use_hook(move || {
                // What every platform's Save does once the file is written.
                mark_saved(&ed.peek());
                assert!(!is_unsaved(&ed.peek()));
                note_saved(&ed.peek(), "Saved where you chose.".into());
                assert_eq!(
                    FILE_NOTE(),
                    (
                        "Saved where you chose. Logo is not saved in the file.".to_string(),
                        false
                    )
                );
            });
            rsx! { crate::LabelSettings { editor: ed, selected } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("Saved. Logo is not saved in the file."),
            "{html}"
        );
    }

    /// A label with a missing value and a value that does not fit says what is really wrong,
    /// not only "Type a value", so the second fault is not hidden until the first is fixed.
    #[test]
    fn a_real_error_is_not_hidden_behind_the_missing_values() {
        let mut doc = priced().document().clone();
        doc.variables.push(
            serde_json::from_value(serde_json::json!({
                "key": "note", "kind": {"type": "text", "maxLen": 3}, "label": "Note"
            }))
            .expect("text variable"),
        );
        let mut values = priced().variables().clone();
        values.remove("sku");
        values.insert("note".into(), serde_json::json!("too long"));
        let ed = Editor::with_values(doc, values);
        assert!(!crate::missing_values_sentence(&ed).is_empty());
        for said in [
            crate::resolve_for_view(&ed, None).expect_err("refused"),
            crate::props_panel::draws(&ed, None).expect_err("refused"),
        ] {
            assert!(said.contains("at most 3 fit"), "{said}");
        }
    }

    #[test]
    fn a_label_too_large_for_a_file_is_refused_in_plain_words() {
        let mut doc = priced().document().clone();
        doc.name = "n".repeat(reyin_editor_core::store::MAX_FILE_BYTES);
        let refused = file_text(&Editor::new(doc)).expect_err("too large");
        assert_eq!(
            refused,
            "This label is too large to save. Remove an image or some values."
        );
    }

    #[cfg(not(any(feature = "desktop", kind_mobile)))]
    #[test]
    fn the_web_download_holds_the_values_and_is_refused_when_too_large() {
        fn app() -> Element {
            use base64::Engine as _;
            let ed = priced();
            save_current(&ed).expect("offers a download");
            let (_, href, _) = WEB_DOWNLOAD().expect("the link");
            let encoded = href.split(',').nth(1).expect("base64");
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .expect("decodes");
            assert!(String::from_utf8(bytes).expect("text").contains("8.99"));
            let mut big = ed.document().clone();
            big.name = "n".repeat(reyin_editor_core::store::MAX_FILE_BYTES);
            let refused = save_current(&Editor::new(big)).expect_err("too large");
            assert_eq!(
                refused.note(),
                "This label is too large to save. Remove an image or some values."
            );
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn the_menu_buttons_and_download_id_exist() {
        let source = include_str!("file_bar.rs");
        for id in ["file-open-input", "web-download"] {
            assert!(source.contains(&format!("id: \"{id}\"")), "{id}");
        }
    }
}

/// The phone's Save, and what the flows that replace the label do with its answer. These run on
/// the Mac too (the `mobile` feature), with a scripted host.
#[cfg(all(test, kind_mobile))]
mod phone_tests {
    use super::*;
    use crate::mobile_native::SavedLabel;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Waker};

    fn editor() -> Editor {
        Editor::new(crate::test_label_document(40_000, 30_000))
    }

    /// Renders `app` and fails when it did not finish: the framework catches a panic in a
    /// component (a failed assertion included) and draws nothing for it, so the test looks
    /// for the "ok" the component returns last.
    fn run(app: fn() -> Element) {
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("<span>ok</span>"),
            "the component stopped: {html}"
        );
    }

    /// A save that answers `answer` once `gate` is set.
    async fn gated(
        gate: Arc<AtomicBool>,
        answer: Result<SavedLabel, String>,
    ) -> Result<SavedLabel, String> {
        std::future::poll_fn(|_| {
            if gate.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        answer
    }

    fn poll_once<T>(future: &mut std::pin::Pin<Box<impl Future<Output = T>>>) -> Poll<T> {
        future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn only_the_text_that_was_written_is_marked_saved() {
        fn app() -> Element {
            let mut ed = use_signal(editor);
            mark_saved(&ed.peek());
            ed.write().set_name("Edited before Save");
            let gate = Arc::new(AtomicBool::new(false));
            let mut save = Box::pin(save_phone(ed, {
                let gate = gate.clone();
                move |_, _| gated(gate, Ok(SavedLabel::Saved { name: None }))
            }));
            assert!(poll_once(&mut save).is_pending());
            // The person keeps editing while the system window is open.
            ed.write().set_name("A later edit");
            gate.store(true, Ordering::SeqCst);
            assert!(matches!(
                poll_once(&mut save),
                Poll::Ready(Ok(SaveOutcome::Saved { name: None }))
            ));
            assert!(is_unsaved(&ed.peek()), "the later edit is not saved");
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn an_untouched_label_is_marked_saved_and_a_closed_window_marks_nothing() {
        fn app() -> Element {
            let mut ed = use_signal(editor);
            mark_saved(&ed.peek());
            ed.write().set_name("Edited before Save");
            let mut closed = Box::pin(save_phone(ed, |_, _| async { Ok(SavedLabel::Closed) }));
            assert!(matches!(
                poll_once(&mut closed),
                Poll::Ready(Ok(SaveOutcome::Closed))
            ));
            assert!(is_unsaved(&ed.peek()), "a closed window saves nothing");
            let mut saved = Box::pin(save_phone(ed, |_, _| async {
                Ok(SavedLabel::Saved {
                    name: Some("a.reyin.json".into()),
                })
            }));
            assert!(matches!(poll_once(&mut saved), Poll::Ready(Ok(_))));
            assert!(!is_unsaved(&ed.peek()));
            assert!(LAST_SAVED().is_empty(), "a phone has no path to go back to");
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn a_label_is_replaced_only_after_a_save_of_what_is_still_open() {
        fn app() -> Element {
            let mut ed = use_signal(editor);
            mark_saved(&ed.peek());
            ed.write().set_name("Edited");
            let saved = || Ok(SaveOutcome::Saved { name: None });
            // The label still differs from what was written: the question stays open.
            assert!(matches!(settle(saved(), &ed.peek()), Before::Stay(_)));
            mark_saved(&ed.peek());
            assert!(matches!(settle(saved(), &ed.peek()), Before::Go));
            ed.write().set_name("Edited again");
            for not_saved in [Ok(SaveOutcome::Closed), Err("x".to_string())] {
                match settle(not_saved, &ed.peek()) {
                    Before::Stay(note) => {
                        assert!(!note.to_lowercase().contains("folder"), "{note}");
                    }
                    _ => panic!("a save that did not happen keeps the label"),
                }
            }
            assert!(matches!(
                settle(Ok(SaveOutcome::DownloadOffered), &ed.peek()),
                Before::Download
            ));
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn the_phone_writes_the_typed_values_and_marks_that_file_saved() {
        fn app() -> Element {
            let doc = reyin_templates::builtin::get("builtin:product-price").expect("template");
            let values = reyin_templates::builtin::sample("builtin:product-price").expect("sample");
            let ed = use_signal(|| Editor::with_values(doc, values));
            let written = Arc::new(std::sync::Mutex::new(String::new()));
            let mut save = Box::pin(save_phone(ed, {
                let written = written.clone();
                move |_, text| async move {
                    *written.lock().expect("lock") = text;
                    Ok(SavedLabel::Saved { name: None })
                }
            }));
            assert!(matches!(poll_once(&mut save), Poll::Ready(Ok(_))));
            let text = written.lock().expect("lock").clone();
            assert!(
                text.contains("8.99") && text.contains("\"schemaVersion\": 5"),
                "{text}"
            );
            assert!(!is_unsaved(&ed.peek()));
            // What was written opens with the same values.
            let (_, back) = reyin_editor_core::store::open_label_file(&text).expect("opens");
            assert_eq!(&back, ed.peek().variables());
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[test]
    fn the_phone_refuses_a_label_too_large_before_the_save_window() {
        fn app() -> Element {
            let mut doc = crate::test_label_document(40_000, 30_000);
            doc.name = "n".repeat(reyin_editor_core::store::MAX_FILE_BYTES);
            let ed = use_signal(|| Editor::new(doc));
            let opened = Arc::new(AtomicBool::new(false));
            let mut save = Box::pin(save_phone(ed, {
                let opened = opened.clone();
                move |_, _| async move {
                    opened.store(true, Ordering::SeqCst);
                    Ok(SavedLabel::Closed)
                }
            }));
            match poll_once(&mut save) {
                Poll::Ready(Err(note)) => assert_eq!(
                    note,
                    "This label is too large to save. Remove an image or some values."
                ),
                _ => panic!("refused at once"),
            }
            assert!(
                !opened.load(Ordering::SeqCst),
                "the save window never opened"
            );
            rsx! { span { "ok" } }
        }
        run(app);
    }

    /// Save can be pressed on a label that is already saved and unchanged: closing the window
    /// then must not call that label unsaved, and must not read like a failure.
    #[test]
    fn closing_the_save_window_says_nothing_about_the_label_being_unsaved() {
        let text = SAVE_CLOSED.to_lowercase();
        assert!(!text.contains("unsaved"), "{text}");
        assert!(text.starts_with("nothing was saved"), "{text}");
    }

    #[test]
    fn no_save_message_on_a_phone_sends_the_person_to_a_folder() {
        for text in [
            save_failed_note("could not write"),
            SAVE_CLOSED.to_string(),
            saved_note(None),
            saved_note(Some("label.reyin.json")),
        ] {
            assert!(!text.to_lowercase().contains("folder"), "{text}");
        }
    }
}
