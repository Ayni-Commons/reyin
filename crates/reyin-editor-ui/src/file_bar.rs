//! Save and open label files, the unsaved indicator and the last-saved path
//!. Desktop saves under Documents/Reyin and shows the path; the
//! web build offers the file as a download. Opening reuses the one label parser
//! in the core (8 MB cap and structural validation), never a second parser.

use crate::Tab;
#[cfg(feature = "desktop")]
use crate::close_guard::CLOSE_PENDING;
use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_editor_core::store::{file_name_for, label_from_json, label_to_json};
use reyin_model::label::LabelDocument;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// A label read from a file, waiting for "Replace the current label?":
/// (file name, desktop path when known, document).
pub(crate) type OpenPending = (String, Option<String>, reyin_model::label::LabelDocument);

/// The label waiting for Open's confirmation.
pub(crate) static OPEN_PENDING: GlobalSignal<Option<OpenPending>> = Signal::global(|| None);
/// Reject responses from older pickers and reads after a new Open or New request.
static OPEN_REQUEST: GlobalSignal<u64> = Signal::global(|| 0);
/// Whether File > New is waiting for the person to replace unsaved edits.
pub(crate) static NEW_PENDING: GlobalSignal<bool> = Signal::global(|| false);
/// The last thing the file controls have to say (text, is it an error).
pub(crate) static FILE_NOTE: GlobalSignal<(String, bool)> =
    Signal::global(|| (String::new(), false));
/// The fingerprint of the document as last saved or opened. A different current
/// fingerprint means there are unsaved edits.
pub(crate) static SAVED: GlobalSignal<Option<u64>> = Signal::global(|| None);
/// The path of the last saved or opened label (desktop). Kept between runs.
pub(crate) static LAST_SAVED: GlobalSignal<String> = Signal::global(load_last_saved);
/// The web build's current save as (file name, data: href, saved snapshot).
static WEB_DOWNLOAD: GlobalSignal<Option<(String, String, u64)>> = Signal::global(|| None);

/// Counts the times the whole label was swapped for another (New, Open, a template),
/// so screens can drop what belonged to the old one.
pub(crate) static LABEL_EPOCH: GlobalSignal<u64> = Signal::global(|| 0);

/// A different label is now being edited: the zoom is fitted again and screens that
/// keep notes about the old label (the Print screen) start fresh.
pub(crate) fn label_replaced() {
    *crate::menu_bar::ZOOM_CHOICE.write() = 0;
    *LABEL_EPOCH.write() += 1;
}

const LAST_SAVED_SETTING: &str = "last-label-path";
/// The folder last used in the Save dialog, so the next Save opens there.
#[cfg(feature = "desktop")]
const LAST_DIR_SETTING: &str = "last-label-dir";
/// The error copy from F-01 for a file that is not a Reyin label.
pub(crate) const NOT_A_LABEL: &str = "This file is not a Reyin label. Choose a .reyin.json file.";
/// The error copy from F-01 when a save fails.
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
    match read.and_then(|text| label_from_json(&text).map_err(|e| e.to_string())) {
        Ok(doc) => {
            *FILE_NOTE.write() = (String::new(), false);
            // One confirmation at a time: an offered Open replaces a pending New.
            *NEW_PENDING.write() = false;
            *OPEN_PENDING.write() = Some((file_name, path, doc));
        }
        Err(err) => {
            *FILE_NOTE.write() = (format!("{NOT_A_LABEL} ({file_name}: {err})"), true);
        }
    }
}

/// Apply the pending Open: the file becomes the new baseline (not an undo
/// step) and the last-saved path follows a desktop file. Returns the opened file name.
pub(crate) fn apply_pending_open(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
) -> Option<String> {
    let (file_name, path, doc) = OPEN_PENDING.write().take()?;
    *NEW_PENDING.write() = false;
    *WEB_DOWNLOAD.write() = None;
    editor.set(Editor::new(doc));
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
    *FILE_NOTE.write() = (format!("Opened {file_name}.{moved}"), false);
    Some(file_name)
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

fn save_then_replace(editor: Signal<Editor>, replace: impl FnOnce()) {
    let saved = save_current(&editor.peek());
    match saved {
        Ok(Some(_path)) => replace(),
        Ok(None) => {
            // A browser link cannot report whether the download was canceled.
            // Keep the confirmation open until the person chooses Replace.
            *FILE_NOTE.write() = (
                "Download the label file and keep it before choosing Replace.".to_string(),
                false,
            );
            crate::library_panel::focus_after_render("web-download");
        }
        Err(e) => {
            *FILE_NOTE.write() = (format!("{}{e}", SAVE_FAILED), true);
        }
    }
}

/// A stable fingerprint of the document and the current template variable values.
/// Two equal fingerprints mean no unsaved edits. Secret values are left out: Save
/// never writes them, so typing one is no unsaved edit, and no hash of it is kept.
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

/// Whether the label has changed since it was saved or opened.
pub(crate) fn is_unsaved(editor: &Editor) -> bool {
    let current = fingerprint(editor);
    SAVED.read().is_none_or(|saved| saved != current)
}

/// Note that the document is now on disk (or the download was confirmed).
pub(crate) fn mark_saved(editor: &Editor) {
    *SAVED.write() = Some(fingerprint(editor));
}

/// Write the label as it stands. Desktop: a new file under Documents/Reyin
/// (never over an existing one), the path is returned and the document is
/// marked saved. Web: the download is offered (Ok(None)) and the caller marks
/// the document saved only after it deals with the download; a failed Save
/// first therefore keeps the confirmation open.
pub(crate) fn save_current(editor: &Editor) -> Result<Option<String>, String> {
    let file_name = file_name_for(&editor.document().name);
    let text = label_to_json(editor.document());
    #[cfg(any(feature = "desktop", kind_mobile))]
    {
        let path = crate::storage::save_label_file(&file_name, &text)?;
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
            fingerprint(editor),
        ));
        Ok(None)
    }
}

/// A browser download request is complete only when the person confirms that copy.
fn confirm_download(editor: &Editor, snapshot: u64) -> bool {
    if fingerprint(editor) != snapshot {
        return false;
    }
    *SAVED.write() = Some(snapshot);
    true
}

/// Desktop: ask where to save with the system dialog, write the file there, and
/// remember the folder for next time. Returns the chosen path (None = the user
/// cancelled, so nothing is marked saved).
#[cfg(feature = "desktop")]
pub(crate) async fn save_with_dialog(editor: Signal<Editor>) -> Result<Option<String>, String> {
    let (file_name, text, id, snapshot) = {
        let ed = editor.read();
        (
            file_name_for(&ed.document().name),
            label_to_json(ed.document()),
            ed.document().id,
            fingerprint(&ed),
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
    std::fs::write(&path, text.as_bytes()).map_err(|e| e.to_string())?;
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
        .map(|(_, _, snapshot)| *snapshot);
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
        let result = save_with_dialog(editor).await;
        #[cfg(not(feature = "desktop"))]
        let result = save_current(&editor.peek());
        match result {
            Ok(Some(path)) => {
                *FILE_NOTE.write() = (saved_note(&path), false);
            }
            Ok(None) if !cfg!(feature = "desktop") => {
                *FILE_NOTE.write() = (
                    "Click the download link to save the label file.".to_string(),
                    false,
                );
                crate::library_panel::focus_after_render("web-download");
            }
            Ok(None) => {}
            Err(e) => *FILE_NOTE.write() = (format!("{SAVE_FAILED} ({e})"), true),
        }
    });
}

/// What File > Save says: on a phone the folder inside the app is not something a person can
/// type anywhere, so it names where to look instead.
fn saved_note(path: &str) -> String {
    if cfg!(kind_mobile) {
        let name = std::path::Path::new(path)
            .file_name()
            .map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
        format!("Saved {name}. Find it in the Files app, in the Reyin folder.")
    } else {
        format!("Saved to {path}.")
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
    let mut requested_download = use_signal(|| None::<u64>);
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
    let cancel_open = move || {
        invalidate_open_request();
        crate::print::status::focus_mode_button();
    };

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
            if let Some((file_name, _, _)) = OPEN_PENDING() {
                span { class: "confirm", role: "group", "aria-labelledby": "open-confirm-prompt",
                    onkeydown: move |e: KeyboardEvent| {
                        if e.key() == Key::Escape {
                            e.prevent_default();
                            e.stop_propagation();
                            cancel_open();
                        }
                    },
                    span { id: "open-confirm-prompt", "Open {file_name}? The current label has unsaved changes." }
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
                    "Start a new label? The current label has unsaved changes."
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
                    "data-snapshot": "{snapshot}",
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
                                *FILE_NOTE.write() = ("Marked the downloaded label as saved.".to_string(), false);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        Editor::new(crate::test_label_document(40_000, 30_000))
    }

    fn run(app: fn() -> Element) {
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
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
            let mut ed = editor();
            mark_saved(&ed);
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
            assert!(
                note.contains(&format!("Moved {count} items inside the margins")),
                "{note}"
            );
            // One undo step brings the file back as it was opened.
            editor.write().undo();
            assert_eq!(editor.read().document().elements, doc.elements);
            rsx! { span { "ok" } }
        }
        run(app);
    }

    #[cfg(not(feature = "desktop"))]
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

    #[cfg(not(feature = "desktop"))]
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
            let snapshot = fingerprint(&ed);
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

    #[cfg(not(feature = "desktop"))]
    #[test]
    fn web_save_first_keeps_the_label_and_waits_for_explicit_replace() {
        fn app() -> Element {
            let mut editor = use_signal(editor);
            mark_saved(&editor.peek());
            editor.write().set_name("Unsaved label");
            *NEW_PENDING.write() = true;
            save_then_replace(editor, || panic!("the download can still be canceled"));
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

    #[test]
    fn the_menu_buttons_and_download_id_exist() {
        let source = include_str!("file_bar.rs");
        for id in ["file-open-input", "web-download"] {
            assert!(source.contains(&format!("id: \"{id}\"")), "{id}");
        }
    }
}
