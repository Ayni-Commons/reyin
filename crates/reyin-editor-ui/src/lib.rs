//! Dioxus editor UI — the label editor wired onto `reyin-editor-core`.
#![forbid(unsafe_code)]

#[cfg(all(
    target_arch = "wasm32",
    feature = "wasm-public",
    feature = "native-api"
))]
compile_error!("wasm-public cannot be combined with native-api or desktop");

// The iOS and Android app is the web kind of the editor compiled natively: never the browser
// build, the desktop build or the native batch and automation screens. Checked on the
// phone targets only, so a host `--all-features` run still builds (the desktop kind wins there).
#[cfg(all(
    any(target_os = "ios", target_os = "android"),
    feature = "mobile",
    any(feature = "web", feature = "desktop", feature = "native-api")
))]
compile_error!("mobile cannot be combined with web, desktop or native-api");

// The build kinds of `build.rs` never hold together. `build.rs` sets at most one (`else if`),
// so this guards a later edit of it rather than any feature choice.
#[cfg(all(kind_browser, kind_mobile))]
compile_error!("kind_browser and kind_mobile are exclusive");

const PUBLIC_AUTOMATIONS_NOTICE: &str =
    "Automations run in the Reyin desktop app, not in the browser.";

/// A shortcut hint: the macOS app names its one modifier, `Cmd`; elsewhere both are named.
macro_rules! cmd_hint {
    ($before:literal, $after:literal) => {
        if cfg!(all(target_os = "macos", feature = "desktop")) {
            concat!($before, "Cmd", $after)
        } else {
            concat!($before, "Cmd/Ctrl", $after)
        }
    };
}

mod actions;
pub mod app_icon;
mod app_toolbar;
mod canvas;
#[cfg(not(feature = "desktop"))]
mod capture;
#[cfg(feature = "desktop")]
mod close_guard;
mod context_menu;
mod file_bar;
mod fit;
#[cfg(feature = "native-api")]
pub mod host;
mod i18n;
pub mod page;
mod safe_area;
#[cfg(not(feature = "desktop"))]
mod template_url;
// The screens are native-only, except the print queue list (`screens::queue`), which the
// web build draws through the same `QueueApi` and view model as the desktop.
mod screens;
mod settings;
mod settings_layout;
mod settings_printers;
mod shell;
mod ui;
// The collapsible-section primitive lives under ui/; the old crate
// path stays valid so the folders' call sites and tests do not move.
pub(crate) use ui::fold;
mod inspector;
#[cfg(test)]
mod inspector_tests;
mod label_images;
mod label_menu;
mod layers_panel;
mod layout;
mod library;
mod library_panel;
mod menu_bar;
#[cfg(kind_mobile)]
mod mobile_ble;
mod mobile_menu;
#[cfg(kind_mobile)]
pub mod mobile_native;
#[cfg(kind_mobile)]
mod mobile_net;
#[cfg(kind_mobile)]
mod mobile_tcp;
#[cfg(feature = "desktop")]
mod native_menu;
mod note_expiry;
mod palette;
mod panel_dock;
mod panel_resize;
mod paper_picker;
mod preview;
mod print;
mod rail_layout;
mod toolbar_layout;
mod toolbar_menu;
/// Launch the browser editor after checking whether this page can own the print queue.
#[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
pub fn launch_web() {
    // The page address is read first and once, before anything reads storage.
    let search = web_sys::window()
        .and_then(|window| window.location().search().ok())
        .unwrap_or_default();
    template_url::init(&search);
    if capture::init(&search).is_some() {
        // A capture page keeps its queue in memory and takes no lock.
        print::web_queue::launch_without_queue_lock();
    } else {
        print::web_queue::launch_with_queue_lock();
    }
}

/// Whether the page runs in capture mode. The desktop build has no capture mode.
#[cfg(not(feature = "desktop"))]
pub(crate) fn capture_mode() -> bool {
    capture::active()
}

/// Whether the page runs in capture mode. The desktop build has no capture mode.
#[cfg(feature = "desktop")]
pub(crate) const fn capture_mode() -> bool {
    false
}

/// The theme a capture page asks for (`System` when it names none); `None` outside capture mode.
#[cfg(not(feature = "desktop"))]
pub(crate) fn capture_theme() -> Option<ui::tokens::ThemeChoice> {
    capture::current().map(|capture| capture.theme.unwrap_or_default())
}

/// The theme a capture page asks for; the desktop build has no capture mode.
#[cfg(feature = "desktop")]
pub(crate) const fn capture_theme() -> Option<ui::tokens::ThemeChoice> {
    None
}

/// Whether the page opens a label from its address (a capture demo or `template=`), which starts
/// on the Design screen.
#[cfg(not(feature = "desktop"))]
fn opens_capture_demo() -> bool {
    capture::demo::opens_demo() || template_url::opens_template()
}

/// Whether a capture page opens a demo label; the desktop build has no capture mode.
#[cfg(feature = "desktop")]
const fn opens_capture_demo() -> bool {
    false
}

/// The capture-mode marker for the page (nothing outside capture mode and in the desktop build).
#[cfg(not(feature = "desktop"))]
fn capture_marker() -> Element {
    rsx! { capture::DemoMarker {} }
}

#[cfg(feature = "desktop")]
fn capture_marker() -> Element {
    rsx! {}
}
mod printer_detect;
mod props_panel;
mod variables;
pub(crate) use variables::VariableTable;
mod qr_panel;
// The pure print path of the browser build; the desktop build only tests it against its own.
#[cfg(test)]
mod corpus_harness;
#[cfg(any(not(feature = "desktop"), test))]
mod raster_job;
mod recent;
mod storage;
mod text_style;
mod title;
mod view_scale;
#[cfg(test)]
mod web_build_unchanged;
mod welcome;
// WebUSB for the browser build (a stub on the host); the desktop build only tests it.
#[cfg(any(not(feature = "desktop"), test))]
mod web_usb;
#[cfg(feature = "desktop")]
pub use print::PrintPanel;
#[cfg(not(feature = "desktop"))]
mod web_print;
#[cfg(not(feature = "desktop"))]
pub use web_print::WebPrintPanel;
#[cfg(any(feature = "desktop", kind_mobile))]
mod network_printer;
mod print_tab;
pub mod printer_picker;
pub mod printer_setup;
#[cfg(feature = "desktop")]
pub mod real_print;

/// The system menu bar for the desktop build (pass it to the window config).
#[cfg(feature = "desktop")]
pub fn native_menu() -> dioxus::desktop::muda::Menu {
    native_menu::build()
}

pub use canvas::{Canvas, Handle, hit_test, move_frame, px_to_um, resize_frame, um_to_px};
pub use preview::preview_png;
pub(crate) use preview::render_preview;
pub(crate) use preview::render_print_png;

use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_model::label::{LabelDocument, VariableDecl, VariableKind};

/// A sample template: one text element bound to a `name` variable.
fn sample_document() -> LabelDocument {
    let mut d = LabelDocument::from_json_slice(
        br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"sample",
            "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
            "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#,
    )
    .expect("sample label parses");
    d.variables = vec![VariableDecl {
        key: "name".into(),
        kind: VariableKind::Text { max_len: None },
        label: "Name".into(),
        required: true,
        default: Some(serde_json::Value::String("World".into())),
    }];
    d.elements = vec![
        serde_json::from_value(serde_json::json!({
            "type": "text",
            "id": "greeting",
            "text": "Hello, {{name}}",
            "frame": {"x": 3000, "y": 3000, "w": 30000, "h": 5000}
        }))
        .expect("text element parses"),
    ];
    d
}

/// The build surface this crate was compiled for (mirrors the `reyin-target` flag).
pub fn surface() -> reyin_target::Surface {
    // `desktop` wins when both features are on (the default `web` stays enabled); `kind_mobile`
    // is set only without `desktop` (see `build.rs`).
    if cfg!(feature = "desktop") {
        reyin_target::Surface::Desktop
    } else if cfg!(kind_mobile) {
        reyin_target::Surface::Mobile
    } else if cfg!(feature = "web") {
        reyin_target::Surface::Web
    } else {
        reyin_target::Surface::Server
    }
}

/// Under the resolution field: what it does and does not change.
const DPI_HINT: &str =
    "Changes the dot density used to draw and fit the label; the label size in mm stays the same.";

/// The stylesheets of the editor. The batch and automation screens add theirs (`screens::CSS`) in
/// the native build only.
const CSS: &str = concat!(
    include_str!("styles/tokens.css"),
    include_str!("styles/shell.css"),
    include_str!("styles/canvas.css"),
    include_str!("styles/inspector.css"),
    include_str!("styles/library.css"),
    include_str!("styles/print.css"),
    include_str!("styles/workspace.css"),
    include_str!("styles/welcome.css"),
);

/// The top row: Presets is a setup surface, Design and Print are the two modes. The native
/// build adds the Batch and Automations workspaces; the web build has neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Presets,
    Design,
    Print,
    #[cfg(feature = "native-api")]
    Batch,
    #[cfg(feature = "native-api")]
    Automations,
}

impl Tab {
    /// Whether the screen draws its own visible heading (the shell adds a hidden one otherwise).
    fn owns_heading(self) -> bool {
        match self {
            Self::Presets => true,
            #[cfg(feature = "native-api")]
            Self::Batch | Self::Automations => true,
            _ => false,
        }
    }
}

/// What the build and its surroundings offer. The web build has no batch or automation
/// workspace; the native build follows what the host found.
pub(crate) fn capabilities() -> reyin_editor_core::screens::Capabilities {
    #[cfg(feature = "native-api")]
    {
        screens::state::CAPS()
    }
    #[cfg(not(feature = "native-api"))]
    {
        reyin_editor_core::screens::Capabilities::web()
    }
}

/// The Print screen's "Batch print from data" link: it opens Batch where the host
/// can run it, and is absent otherwise.
fn batch_link(tab: Signal<Tab>) -> Option<EventHandler<()>> {
    #[cfg(feature = "native-api")]
    {
        let mut tab = tab;
        capabilities()
            .batch
            .is_ready()
            .then(|| EventHandler::new(move |()| tab.set(Tab::Batch)))
    }
    #[cfg(not(feature = "native-api"))]
    {
        let _ = tab;
        None
    }
}

/// The stylesheet the screens add: the batch and automation sheets on the native build, and the
/// shared print-queue sheet on the web (the web build draws the same `QueueSection` the desktop
/// does, D2 P4; `screens::CSS` is native-only).
fn screens_style() -> Element {
    #[cfg(feature = "native-api")]
    {
        rsx! { style { "{screens::CSS}" } }
    }
    #[cfg(not(feature = "native-api"))]
    {
        rsx! { style { "{WEB_QUEUE_CSS}" } }
    }
}

/// The stylesheet of the shared print-queue list, which the web build draws but `screens::CSS`
/// (native-only) cannot reach.
#[cfg(not(feature = "native-api"))]
const WEB_QUEUE_CSS: &str = include_str!("styles/queue.css");

/// "Use with data" in the variables panel (nothing in the web build).
fn native_use_with_data() -> Element {
    #[cfg(feature = "native-api")]
    {
        rsx! { screens::entry::UseWithData {} }
    }
    #[cfg(not(feature = "native-api"))]
    {
        rsx! {}
    }
}

/// The drag-and-drop listeners of the window, as spread attributes: the native build listens for a
/// data file dropped on the window (or a flow file, while the Automations workspace is shown), the
/// web build has no listener at all (its DOM is as before).
#[allow(unused_variables)]
fn drop_attributes(tab: Signal<Tab>) -> Vec<Attribute> {
    #[cfg(feature = "native-api")]
    {
        // The `ondragover`/`ondrop` attributes, not bare `AttributeValue::listener` calls: the
        // renderer dispatches its own platform event type, and only these constructors convert it
        // to `DragData`. A bare listener is called with the platform wrapper and panics in
        // `ListenerCallback` before the closure runs (the SIGABRT of 2026-11-27).
        vec![
            dioxus::html::ondragover(move |event: Event<DragData>| {
                // On the Automations workspace a drop is a flow file for the import wizard.
                // Always take it there, so the webview never opens the file itself.
                if *tab.peek() == Tab::Automations {
                    event.prevent_default();
                    return;
                }
                // Allow the drop when a batch can start from it, and tell step 1 a file is
                // being dragged over the window (once, not on every event).
                if capabilities().batch.is_ready() {
                    event.prevent_default();
                    if !*screens::state::DRAGGING.peek() {
                        *screens::state::DRAGGING.write() = true;
                    }
                }
            }),
            dioxus::html::ondrop(move |event: Event<DragData>| on_drop(&event, tab)),
        ]
    }
    #[cfg(not(feature = "native-api"))]
    {
        Vec::new()
    }
}

/// The listener that ends the "dragging" look of step 1 when the drag leaves the window (nothing
/// in the web build).
fn drag_leave_attributes() -> Vec<Attribute> {
    #[cfg(feature = "native-api")]
    {
        // Taken from the `ondragleave` attribute for the same reason as the drop listeners above.
        vec![dioxus::html::ondragleave(|_: Event<DragData>| {
            if *screens::state::DRAGGING.peek() {
                *screens::state::DRAGGING.write() = false;
            }
        })]
    }
    #[cfg(not(feature = "native-api"))]
    {
        Vec::new()
    }
}

/// Take a request to open a workspace (from a menu, the toolbar, the variables panel or a drop) and
/// go there.
#[cfg(feature = "native-api")]
fn apply_open_request(mut tab: Signal<Tab>) {
    use reyin_editor_core::screens::Surface;
    if let Some(surface) = screens::state::OPEN() {
        *screens::state::OPEN.write() = None;
        welcome::close_welcome();
        tab.set(match surface {
            Surface::Batch => Tab::Batch,
            Surface::Automations => Tab::Automations,
        });
    }
}

/// A drop on the window: a data file opens the Batch workspace with that file. While the
/// Automations workspace is shown the drop is a flow file instead: exactly one `.json` file of at
/// most 32 KiB opens the import wizard, anything else is refused with a sentence. Either
/// way the drop is only a hint for the native file dialog; nothing is read from its path.
#[cfg(feature = "native-api")]
fn on_drop(event: &Event<DragData>, tab: Signal<Tab>) {
    use dioxus::html::HasFileData as _;
    *screens::state::DRAGGING.write() = false;
    if *tab.peek() == Tab::Automations {
        // Taken even when automation is not ready, so the webview never opens the file. Then it
        // stays silent: the workspace already shows why it is unavailable, and the place that
        // shows a refusal (the body of the workspace) is not drawn.
        event.prevent_default();
        if !capabilities().automation.is_ready() {
            return;
        }
        if !reyin_editor_core::screens::automation::tabs_built()
            .contains(&reyin_editor_core::screens::automation::AutomationTab::Flows)
        {
            *screens::state::FLOW_DROP.write() = Some(screens::state::FlowDrop::Refused(
                screens::state::DropRefusal::NoImport,
            ));
            return;
        }
        // The size the window reports (the file's metadata, not its content) only refuses early;
        // the host checks the file the person chooses in the dialog again before reading it.
        let files: Vec<(std::path::PathBuf, u64)> =
            event.files().iter().map(|f| (f.path(), f.size())).collect();
        *screens::state::FLOW_DROP.write() = Some(screens::state::route_flow_drop(&files));
        return;
    }
    if !capabilities().batch.is_ready() {
        return;
    }
    event.prevent_default();
    let paths: Vec<std::path::PathBuf> = event.files().iter().map(|f| f.path()).collect();
    if let Some(file) = screens::state::dropped_data_file(&paths) {
        *screens::state::DROPPED.write() = Some(file);
        screens::state::open(reyin_editor_core::screens::Surface::Batch);
    }
}

/// The batch and automation screens of the native build (nothing in the web build).
#[allow(unused_variables)]
fn native_screens(tab: Signal<Tab>, print_opened: Signal<bool>) -> Element {
    #[cfg(feature = "native-api")]
    {
        screens::native_screens(tab, print_opened)
    }
    #[cfg(not(feature = "native-api"))]
    {
        rsx! {}
    }
}

/// A built-in label for checking a printer without designing anything.
pub(crate) fn test_label_document(width_um: i32, length_um: i32) -> LabelDocument {
    let mut d = LabelDocument::from_json_slice(
        serde_json::json!({
            "schemaVersion": 1, "id": "01J8PK2R0V0A1B2C3D4E5FGH7K", "name": "printer test",
            "media": {"size": {"width": width_um, "length": length_um}, "kind": "die-cut", "dpi": "use-printer"},
            "meta": {"created": "2026-01-01T00:00:00Z", "modified": "2026-01-01T00:00:00Z"}
        })
        .to_string()
        .as_bytes(),
    )
    .expect("test label parses");
    let w = width_um - 2_000;
    d.elements = vec![
        serde_json::from_value(serde_json::json!({
            "type": "text", "id": "t1", "text": "Reyin printer test",
            "frame": {"x": 1000, "y": 1000, "w": w, "h": 6000}
        }))
        .expect("text parses"),
        serde_json::from_value(serde_json::json!({
            "type": "text", "id": "t2", "text": "If you can read this, it works.",
            "frame": {"x": 1000, "y": 8000, "w": w, "h": 5000}
        }))
        .expect("text parses"),
    ];
    d
}

/// Test helper: the editor with the label resized to `width_mm` x `length_mm`
/// (keeps the elements; the undo history starts over). An open label is resized
/// in place (`resize_label`) and keeps its history.
#[cfg(test)]
pub(crate) fn resized(editor: &Editor, width_mm: f64, length_mm: f64) -> Option<Editor> {
    // Label properties and printer presets share the resize helper.
    crate::inspector::label::label_size_edit(editor, width_mm, Some(length_mm))
}

/// Apply a size typed in the Label menu through the one resize path, or say why
/// it was refused. An empty or zero length is continuous stock.
fn apply_label_size(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
    mut note: Signal<String>,
    width: f64,
    length: Option<f64>,
) {
    // One undoable step: a size change keeps the undo history.
    let resized = crate::inspector::label::resize_label_report(&mut editor.write(), width, length);
    if let Some(pulled) = resized {
        if let Some(message) = pulled.message() {
            ui::toast::push(ui::toast::ToastKind::Info, message);
        }
        selected.set(None);
        note.set(String::new());
        if REMEMBER_LABEL() {
            remember_label(&editor.read());
        }
    } else {
        note.set(size_refusal(length.is_none()));
    }
}

/// What a refused label size says: the rule for the stock in use.
fn size_refusal(continuous: bool) -> String {
    let rule = if continuous {
        "the width must be 5 to 300 mm."
    } else {
        "the label must be 5 to 300 mm wide and 5 to 1000 mm long."
    };
    format!("{}: {rule}", crate::inspector::NOT_APPLIED)
}

// ---- Remembered label size (the Label menu's "Remember these settings") ----

const REMEMBER_LABEL_SETTING: &str = "label-remember";
const REMEMBER_WIDTH_SETTING: &str = "label-remember-width";
const REMEMBER_LENGTH_SETTING: &str = "label-remember-length";
const REMEMBER_DPI_SETTING: &str = "label-remember-dpi";

/// Whether the Label menu remembers the current size for new labels.
pub(crate) static REMEMBER_LABEL: GlobalSignal<bool> =
    Signal::global(|| crate::storage::read_setting(REMEMBER_LABEL_SETTING).as_deref() == Some("1"));

/// Turn "remember the label size" on or off: the one place that writes the
/// choice. The Label menu's "Remember these settings" and the Settings checkbox
/// both call it. Turning it on remembers the size of the label in the editor.
pub(crate) fn set_remember_label(on: bool, editor: &Editor) {
    crate::storage::write_setting(REMEMBER_LABEL_SETTING, if on { "1" } else { "0" });
    if on {
        remember_label(editor);
    }
    *REMEMBER_LABEL.write() = on;
}

/// Forget the remembered label size (Reset all settings): the choice goes off
/// and the stored width, length and resolution are cleared, so nothing of the
/// old size is left behind.
pub(crate) fn forget_remembered_label() {
    crate::storage::write_setting(REMEMBER_LABEL_SETTING, "0");
    for key in [
        REMEMBER_WIDTH_SETTING,
        REMEMBER_LENGTH_SETTING,
        REMEMBER_DPI_SETTING,
    ] {
        crate::storage::write_setting(key, "");
    }
    *REMEMBER_LABEL.write() = false;
}

/// The remembered size in words, for example "40.5 × 30.25 mm, 300 dpi", or
/// None when no size is remembered. The words match Label properties.
pub(crate) fn remembered_label_text() -> Option<String> {
    let (width, length, dpi) = remembered_label()?;
    let size = match length {
        Some(length) => format!("{width} × {length} mm"),
        None => format!("{width} mm wide, continuous roll"),
    };
    Some(match dpi {
        Some(dpi) => format!("{size}, {dpi} dpi"),
        None => format!("{size}, resolution follows the printer"),
    })
}

/// Re-read the stored choice, as a restart does. Tests use it to prove that the
/// choice survives the next start.
#[cfg(test)]
pub(crate) fn reload_remember_label_from_settings() {
    *REMEMBER_LABEL.write() =
        crate::storage::read_setting(REMEMBER_LABEL_SETTING).as_deref() == Some("1");
}

/// Store the editor's size (and its fixed resolution) as the remembered default.
fn remember_label(editor: &Editor) {
    let media = &editor.document().media;
    crate::storage::write_setting(
        REMEMBER_WIDTH_SETTING,
        &(f64::from(media.size.width.0) / 1000.0).to_string(),
    );
    if let Some(length) = media.size.length {
        crate::storage::write_setting(
            REMEMBER_LENGTH_SETTING,
            &(f64::from(length.0) / 1000.0).to_string(),
        );
    } else {
        crate::storage::write_setting(REMEMBER_LENGTH_SETTING, "");
    }
    if let reyin_model::media::DpiChoice::Fixed(dpi) = media.dpi {
        crate::storage::write_setting(REMEMBER_DPI_SETTING, &dpi.x.to_string());
    } else {
        crate::storage::write_setting(REMEMBER_DPI_SETTING, "");
    }
}

/// The remembered size (width mm, optional length mm, fixed dpi) when the label
/// is set to remember, else None. A missing or empty length means continuous
/// stock. Values outside the editor's own limits are ignored (the default is
/// used) rather than producing an unusable label.
pub(crate) fn remembered_label() -> Option<(f64, Option<f64>, Option<u16>)> {
    if !REMEMBER_LABEL() {
        return None;
    }
    let width = crate::storage::read_setting(REMEMBER_WIDTH_SETTING)?
        .trim()
        .parse::<f64>()
        .ok()?;
    if !width.is_finite() || !(5.0..=300.0).contains(&width) {
        return None;
    }
    let length_text = crate::storage::read_setting(REMEMBER_LENGTH_SETTING).unwrap_or_default();
    let length = if length_text.trim().is_empty() {
        None
    } else {
        let length = length_text.trim().parse::<f64>().ok()?;
        if !length.is_finite() || !(5.0..=1000.0).contains(&length) {
            return None;
        }
        Some(length)
    };
    let dpi = crate::storage::read_setting(REMEMBER_DPI_SETTING)
        .and_then(|text| text.trim().parse::<u16>().ok())
        .filter(|dpi| (72..=1200).contains(dpi));
    Some((width, length, dpi))
}

/// The editor the app opens with: the bundled demo a capture page asked for, else the sample
/// label resized to the remembered size when the user asked to remember it, else the plain
/// sample.
fn initial_editor() -> Editor {
    // A demo is the starting label itself: it is not opened through the library or the recent
    // files, so it adds nothing to them.
    #[cfg(not(feature = "desktop"))]
    if let Some(demo) = capture::demo::start_editor() {
        return demo;
    }
    // A `template=` address opens that built-in template the same way: a start-up choice that
    // adds nothing to the library or the recent files.
    #[cfg(not(feature = "desktop"))]
    if let Some(template) = template_url::start_editor() {
        return template;
    }
    let base = Editor::new(sample_document());
    match remembered_label() {
        Some((width, length, dpi)) => {
            let Some(mut next) = crate::inspector::label::label_size_edit(&base, width, length)
            else {
                return base;
            };
            if let Some(dpi) = dpi {
                next.set_dpi_choice(reyin_model::media::DpiChoice::Fixed(
                    reyin_model::units::Dpi::square(dpi),
                ));
            }
            next
        }
        None => base,
    }
}

/// The zoom choice that means "Actual size" (1 mm on the label is 1 mm on a
/// 96 dpi screen at 100% interface scale; approximate).
pub(crate) const ZOOM_ACTUAL: u32 = 9999;
/// The largest zoom "Fit" may choose (800%), so a tiny label does not blow up.
pub(crate) const ZOOM_FIT_CAP: f64 = 8.0;

/// Screen pixels per label pixel. "Fit" (0) scales the label to the workspace
/// (`avail`, measured from the real workspace), up or down, to at most
/// [`ZOOM_FIT_CAP`]; [`ZOOM_ACTUAL`] is true size for the interface scale; any
/// other value is a percentage used as is.
pub(crate) fn zoom_factor(
    choice: u32,
    width_mm: f64,
    length_mm: f64,
    avail: (f64, f64),
    ui_scale_percent: u32,
) -> f64 {
    if choice == ZOOM_ACTUAL {
        // 96 css px per inch, shown larger by the interface scale.
        let scale = f64::from(ui_scale_percent.max(1)) / 100.0;
        return 96.0 / f64::from(canvas::PREVIEW_DPI) / scale;
    }
    if choice > 0 {
        return f64::from(choice) / 100.0;
    }
    let px = |mm: f64| mm / 25.4 * f64::from(canvas::PREVIEW_DPI);
    let (w, h) = (px(width_mm).max(1.0), px(length_mm).max(1.0));
    let (aw, ah) = (avail.0.max(100.0), avail.1.max(100.0));
    (aw / w).min(ah / h).clamp(0.1, ZOOM_FIT_CAP)
}

/// The Fit button's text: the zoom it chose, or the percentage in use.
fn zoom_label(choice: u32, zoom: f64) -> String {
    let percent = (zoom * 100.0).round();
    match choice {
        0 => format!("Fit \u{b7} {percent}%"),
        _ => format!("{percent}%"),
    }
}

/// The selected printer's resolution, shared by the Design and Print screens.
#[derive(Clone, Copy)]
pub(crate) struct PrinterDpi(pub(crate) Signal<Option<u16>>);

/// The printer choice made by the setup screen or the Print screen. The app owns
/// it so setup works before any label and Print consumes the same selection.
#[derive(Clone, Copy)]
pub(crate) struct PrinterChoice(pub(crate) Signal<String>);

/// Discovery toggles shared by the Print and setup pickers, so an address or a
/// Bluetooth choice made in one place is visible in the other.
#[derive(Clone, Copy)]
pub(crate) struct PrinterDiscovery {
    // Read by the desktop picker only; the browser build has no Bluetooth scan.
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub(crate) bluetooth: Signal<bool>,
    // Read by the browser picker only; the desktop build has no server field.
    #[cfg_attr(feature = "desktop", allow(dead_code))]
    pub(crate) server: Signal<String>,
}

/// Whether the standalone printer setup screen is open.
pub(crate) static SETUP_OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// Put keyboard focus on the Design canvas. Used after a preset apply closes
/// the browser dialog and switches screens, so focus never falls to the body.
pub(crate) fn focus_design_tab() {
    let _ = document::eval(
        "setTimeout(() => { const c = document.querySelector('.canvas-root') || document.querySelector('.app'); if (c) c.focus(); }, 60);",
    );
}

/// Leave the focused field so a half-typed edit is applied (its blur handler)
/// before a command that saves, replaces or leaves the label.
pub(crate) async fn flush_active_field() {
    canvas::flush_text_edit();
    let _ = document::eval("document.activeElement?.blur?.(); return 1").await;
}

/// Close the setup dialog and put keyboard focus back on the app, because
/// unmounting an open modal otherwise drops focus to the document body.
pub(crate) fn close_setup() {
    let _ = document::eval(
        "const d = document.getElementById('printer-setup'); if (d && d.open) d.close(); const t = document.querySelector('.app'); if (t) t.focus();",
    );
    *SETUP_OPEN.write() = false;
    *print_tab::SETUP_ENTRY.write() = None;
}

/// Something Escape or Back can close. A layer is only ever closed, never answered: a question
/// that is dismissed counts as "no", so nothing is confirmed, printed, saved or discarded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layer {
    Setup,
    SaveTemplate,
    ImagePicker,
    Browse,
    Help,
    Settings,
    MobileMenu,
    LabelMenu,
    PaperPicker,
    /// Panels, More tools or Fit in the Design toolbar.
    ToolbarMenu,
    MenuBar,
    ContextMenu,
    Queue,
    Tools,
    OpenQuestion,
    NewQuestion,
    Welcome,
}

impl Layer {
    /// What Back closes, topmost first: modal dialogs, then the phone's menu drawer, the small
    /// pop-ups, the sheets, the questions in the file strip and last the Welcome screen. Which
    /// of two open ones was opened later is not recorded; this order is the one the screens
    /// can reach (a dialog is never opened from under a sheet).
    #[cfg_attr(not(kind_mobile), allow(dead_code))]
    pub(crate) const BACK: [Self; 17] = [
        Self::Setup,
        Self::SaveTemplate,
        Self::ImagePicker,
        Self::Browse,
        Self::Help,
        Self::Settings,
        Self::MobileMenu,
        Self::LabelMenu,
        Self::PaperPicker,
        Self::ToolbarMenu,
        Self::MenuBar,
        Self::ContextMenu,
        Self::Queue,
        Self::Tools,
        Self::OpenQuestion,
        Self::NewQuestion,
        Self::Welcome,
    ];

    /// What the page's Escape handler closes itself. The others take the key through their own
    /// handlers, which a second close here would double.
    const ESCAPE: [Self; 4] = [Self::Setup, Self::Browse, Self::Help, Self::MenuBar];

    fn is_open(self) -> bool {
        match self {
            Self::Setup => *SETUP_OPEN.peek(),
            Self::SaveTemplate => *library::mine::SAVE_TEMPLATE_OPEN.peek(),
            Self::ImagePicker => label_images::PICKER.peek().is_some(),
            Self::Browse => *library_panel::BROWSE_OPEN.peek(),
            Self::Help => menu_bar::HELP.peek().is_some(),
            Self::Settings => *settings::SETTINGS_OPEN.peek(),
            Self::MobileMenu => mobile_menu::is_open(),
            Self::LabelMenu => *label_menu::OPEN.peek(),
            Self::PaperPicker => paper_picker::is_open(),
            Self::ToolbarMenu => toolbar_menu::any_open(),
            Self::MenuBar => menu_bar::OPEN_MENU.peek().is_some(),
            Self::ContextMenu => actions::MENU.peek().is_some(),
            Self::Queue => *print::queue_drawer::QUEUE_OPEN.peek(),
            Self::Tools => shell::overlay_shown(*shell::OVERLAY_PANEL.peek()),
            Self::OpenQuestion => file_bar::OPEN_PENDING.peek().is_some(),
            Self::NewQuestion => *file_bar::NEW_PENDING.peek(),
            Self::Welcome => *welcome::WELCOME_OPEN.peek(),
        }
    }

    fn close(self, tab: Signal<Tab>) {
        match self {
            Self::Setup => close_setup(),
            Self::SaveTemplate => *library::mine::SAVE_TEMPLATE_OPEN.write() = false,
            Self::ImagePicker => *label_images::PICKER.write() = None,
            Self::Browse => *library_panel::BROWSE_OPEN.write() = false,
            Self::Help => *menu_bar::HELP.write() = None,
            Self::Settings => settings::back(),
            Self::MobileMenu => mobile_menu::close(),
            Self::LabelMenu => label_menu::close(),
            Self::PaperPicker => paper_picker::close(),
            Self::ToolbarMenu => toolbar_menu::close_all(),
            Self::MenuBar => *menu_bar::OPEN_MENU.write() = None,
            Self::ContextMenu => *actions::MENU.write() = None,
            Self::Queue => print::queue_drawer::close_drawer(),
            Self::Tools => shell::close_overlay(),
            // "Cancel": the offered file is dropped and the label stays as it is.
            Self::OpenQuestion => file_bar::dismiss_open_offer(),
            Self::NewQuestion => *file_bar::NEW_PENDING.write() = false,
            Self::Welcome => welcome::go_design(tab),
        }
    }
}

/// The first of `order` that `open` says is open.
fn topmost(order: &[Layer], open: impl Fn(Layer) -> bool) -> Option<Layer> {
    order.iter().copied().find(|layer| open(*layer))
}

/// Closes the topmost of `order` that is open; `false` when none was.
fn close_topmost(order: &[Layer], tab: Signal<Tab>) -> bool {
    let Some(layer) = topmost(order, Layer::is_open) else {
        return false;
    };
    layer.close(tab);
    true
}

/// What one press of Back does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(kind_mobile), allow(dead_code))]
enum BackStep {
    /// Closes this layer.
    Close(Layer),
    /// Goes from a side screen back to Design.
    Design,
    /// Nothing is open: the app moves to the background.
    Leave,
}

/// Back's order: the topmost open layer; else a side screen goes back to Design; else leave.
#[cfg_attr(not(kind_mobile), allow(dead_code))]
fn back_step(open: impl Fn(Layer) -> bool, tab: Tab) -> BackStep {
    match topmost(&Layer::BACK, open) {
        Some(layer) => BackStep::Close(layer),
        None if tab != Tab::Design => BackStep::Design,
        None => BackStep::Leave,
    }
}

/// One press of Back, as the phone's system button sends it. It never leaves the app while
/// something could be closed first, and it never answers a question.
#[cfg(kind_mobile)]
fn back_pressed(mut tab: Signal<Tab>) {
    let shown = *tab.peek();
    match back_step(Layer::is_open, shown) {
        BackStep::Close(layer) => layer.close(tab),
        BackStep::Design => tab.set(Tab::Design),
        BackStep::Leave => mobile_native::leave(),
    }
}

/// The label with its effective resolution written into it (its own, else the
/// printer's, else 203 dpi), ready to draw or print.
pub(crate) fn resolve_at(
    editor: &Editor,
    printer_dpi: Option<u16>,
) -> Result<reyin_render::ResolvedLabel, String> {
    Ok(resolve_copies_at(editor, printer_dpi, 1)?.remove(0))
}

/// The label for a view (the canvas, the properties, the Date and Counter example): as
/// [`resolve_at`], except that a label whose required values are missing still draws its
/// design, with [`missing_values_sentence`] to show beside it. Printing keeps
/// [`resolve_at`].
pub(crate) fn resolve_for_view(
    editor: &Editor,
    printer_dpi: Option<u16>,
) -> Result<(reyin_render::ResolvedLabel, String), String> {
    let missing = missing_values_sentence(editor);
    if missing.is_empty() {
        return resolve_at(editor, printer_dpi).map(|label| (label, missing));
    }
    // The design copy has a stand-in for every missing value, so an error here is a fault
    // of its own (a text longer than its limit): say it, or it would stay hidden until
    // the missing values are typed.
    let label = editor.resolve_design().map_err(|e| e.to_string())?;
    Ok((at_dpi(label.document, printer_dpi), missing))
}

/// What a label with missing values says, in plain words; empty when none is missing.
/// "Type a value for Product and Price in Variables to see the whole label."
pub(crate) fn missing_values_sentence(editor: &Editor) -> String {
    use reyin_model::label::VariableKind;
    let missing = editor.missing_values();
    let decls = || {
        editor
            .document()
            .variables
            .iter()
            .filter(|v| missing.contains(&v.key))
    };
    let typed: Vec<String> = decls()
        .filter(|v| !matches!(v.kind, VariableKind::Qr))
        .map(variable_name)
        .collect();
    let mut sentences = Vec::new();
    if !typed.is_empty() {
        sentences.push(format!(
            "Type a value for {} in Variables to see the whole label.",
            and_list(&typed)
        ));
    }
    if decls().any(|v| matches!(v.kind, VariableKind::Qr)) {
        sentences.push("QR code is filled by its template or batch.".to_string());
    }
    sentences.join(" ")
}

pub(crate) use reyin_editor_core::variable_name;

/// "A", "A and B", "A, B and C".
pub(crate) fn and_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A resolved document with its effective resolution written in.
fn at_dpi(
    mut resolved: reyin_model::label::LabelDocument,
    printer_dpi: Option<u16>,
) -> reyin_model::label::LabelDocument {
    resolved.media.dpi = reyin_model::media::DpiChoice::Fixed(reyin_editor_core::effective_dpi(
        resolved.media.dpi,
        printer_dpi,
    ));
    resolved
}

/// The labels of `copies` printed copies, each with its resolution written in. A Counter
/// advances once per copy (0001, 0002, ...), as it does for every other print path.
pub(crate) fn resolve_copies_at(
    editor: &Editor,
    printer_dpi: Option<u16>,
    copies: u32,
) -> Result<Vec<reyin_render::ResolvedLabel>, String> {
    let (mut labels, _) = editor
        .resolve_copies(&reyin_editor_core::DataRecord::new(), copies)
        .map_err(|e| e.to_string())?;
    Ok(labels
        .drain(..)
        .map(|label| at_dpi(label.document, printer_dpi))
        .collect())
}

/// The top-level editor application: a Design screen and a Print screen.
#[component]
pub fn App() -> Element {
    // Start from the sample label, resized to the remembered size when the
    // Label menu's "Remember these settings" is on.
    let editor = use_signal(initial_editor);
    // Capture mode: listeners and the font watch first; ready once the first render is committed.
    #[cfg(not(feature = "desktop"))]
    use_hook(capture::install);
    #[cfg(not(feature = "desktop"))]
    use_effect(capture::shell_committed);
    // The label the app starts with is the saved baseline: the unsaved dot
    // appears as soon as the user edits it.
    use_hook(move || crate::file_bar::mark_saved(&editor.peek()));
    // Tell the shortcut handler when a text box has the focus.
    use_hook(actions::track_text_focus);
    // The selected printer's resolution, for labels that follow their printer.
    let mut printer_dpi = use_signal(|| None::<u16>);
    // The printer used last is restored once, when the app mounts, not when the
    // Print screen mounts and not on every render: the setup screen
    // (Printers > Printer setup…) can open before Print and must show the saved
    // printer ready, not ask for its profile again.
    let restored = use_hook(print::prefs::startup_restore);
    // The app-owned printer choice: setup can set it before the Print screen exists.
    let printer_choice = use_signal(|| restored.0.clone());
    // Discovery inputs stay app-owned too, so both pickers agree on them.
    let printer_bluetooth = use_signal(|| false);
    let printer_server = use_signal(|| restored.1.clone());
    use_context_provider(|| PrinterDpi(printer_dpi));
    use_context_provider(|| PrinterChoice(printer_choice));
    use_context_provider(|| PrinterDiscovery {
        bluetooth: printer_bluetooth,
        server: printer_server,
    });
    use_effect(move || *printer_dpi.write() = print_tab::printer_dpi_of(&printer_choice.read()));
    // The user's saved label and printer presets, loaded once.
    let library = use_signal(storage::load_library);
    let selected = use_signal(|| None::<usize>);
    let draft = use_signal(String::new);
    // Presets is the start screen of the editor (S-00), not Design. While the
    // Welcome screen shows at startup the canvas is the screen under it, so
    // closing it lands there.
    let mut tab = use_signal(|| {
        if *welcome::WELCOME_OPEN.peek() || opens_capture_demo() {
            Tab::Design
        } else {
            Tab::Presets
        }
    });
    // The phone's own time zone, for the time in a print result.
    #[cfg(kind_mobile)]
    use_hook(|| spawn(print::status::watch_local_offset()));
    // The system bars take the page's colour (Android paints them; iOS has no such request).
    #[cfg(target_os = "android")]
    use_hook(|| spawn(ui::tokens::follow_page_colour()));
    // The phone's Back button: each press waits in a small queue and is answered here, on the
    // editor's own thread, with one `back_pressed`.
    #[cfg(kind_mobile)]
    use_hook(|| {
        spawn(async move {
            let Some(mut presses) = mobile_native::take_back_events() else {
                return;
            };
            while presses.recv().await.is_some() {
                back_pressed(tab);
            }
        })
    });
    // Leaving for another screen (header tabs, Print) also closes the Welcome screen.
    let mut last_tab = use_signal(|| *tab.peek());
    use_effect(move || {
        let now = tab();
        if now != *last_tab.peek() {
            last_tab.set(now);
            welcome::close_welcome();
            // Leaving Design (Print, Templates, Home) must not drop an in-place
            // text edit that has not seen its blur yet.
            if now != Tab::Design {
                panel_dock::end_drag();
                spawn(flush_active_field());
            }
        }
    });
    welcome::use_underlay();
    // The batch and automation workspaces: the host's first check, and requests to open one.
    #[cfg(feature = "native-api")]
    {
        screens::state::use_driver();
        use_effect(move || apply_open_request(tab));
    }
    // The Print screen is created on first visit (it searches for printers) and
    // then kept, so the chosen printer and the last result survive tab switches.
    let mut print_opened = use_signal(|| false);
    let print_active = use_memo(move || tab() == Tab::Print);
    // The window opens at a fixed size; make it fit this screen.
    #[cfg(feature = "desktop")]
    view_scale::use_window_sizing();
    // Detect the connected printer on open so Presets can suggest matching
    // sizes (desktop only; no Bluetooth permission prompt).
    #[cfg(feature = "desktop")]
    use_hook(printer_detect::detect_on_open);
    let scale = view_scale::UI_SCALE();
    #[cfg(feature = "desktop")]
    let toolbar_zoom = use_memo(layout::toolbar_zoom)();
    #[cfg(not(feature = "desktop"))]
    let toolbar_zoom = 1.0;
    use_effect(move || *menu_bar::DESIGN_OPEN.write() = tab() == Tab::Design);
    title::use_window_title(editor);
    note_expiry::use_expire_saved_note();
    #[cfg(feature = "desktop")]
    close_guard::use_close_guard(editor);
    // System menu (desktop): events arrive outside the page, so they are handed over
    // through a signal and run here, inside the app.
    #[cfg(feature = "desktop")]
    {
        let mut incoming = use_signal(Vec::<menu_bar::Cmd>::new);
        let mut quit_asked = use_signal(|| false);
        dioxus::desktop::use_muda_event_handler(move |event| {
            if event.id().as_ref() == close_guard::QUIT_ID {
                quit_asked.set(true);
            } else if let Some(cmd) = native_menu::cmd_for(event.id().as_ref()) {
                incoming.write().push(cmd);
            }
        });
        use_effect(move || {
            if quit_asked() {
                quit_asked.set(false);
                close_guard::request_quit(editor);
            }
        });
        use_effect(move || {
            if incoming.read().is_empty() {
                return;
            }
            let queued = std::mem::take(&mut *incoming.write());
            for cmd in queued {
                menu_bar::run_cmd(cmd, editor, selected, tab, print_opened);
            }
            native_menu::resync_checks(menu_bar::Checks::current());
        });
        use_effect(move || {
            let a = actions::available(&editor.read(), &actions::CLIPBOARD.read(), selected());
            let selected_indices = crate::canvas::selection::SELECTION.peek().indices();
            let can_modify = if selected_indices.is_empty() {
                a.can_modify
            } else {
                actions::canvas::can_modify_selection(&editor.read(), &selected_indices)
            };
            let checks = menu_bar::Checks::current();
            native_menu::refresh(
                menu_bar::Ctx {
                    design: tab() == Tab::Design,
                    has_selection: a.has_target,
                    can_paste: a.can_paste,
                    can_modify,
                    at_top: a.at_top,
                    at_bottom: a.at_bottom,
                    locked: a.locked,
                    recent: menu_bar::recent_any(),
                },
                checks,
            );
        });
    }

    // One place decides the layout from the effective width (window / scale).
    layout::use_layout_driver();
    let layout_mode = layout::use_layout();
    // Remembered theme (D-14): set data-theme on the document at start and
    // whenever the Settings choice changes; System also follows the OS query.
    use_effect(move || ui::tokens::apply(ui::tokens::THEME(), ui::tokens::DARK_STYLE()));
    // Remembered language: name it on the page at start and when it changes.
    use_effect(move || i18n::apply(i18n::LANGUAGE()));
    // The drawer/sheet belongs to Design; leaving the screen closes it.
    use_effect(move || {
        if tab() != Tab::Design {
            shell::close_overlay();
        }
    });
    let mut go_print = move || {
        welcome::close_welcome();
        print_opened.set(true);
        tab.set(Tab::Print);
    };
    // The QR Check the print block asks for a test print; the QR settings stay
    // unchanged and the Print screen opens with the current label and printer.
    use_effect(move || {
        if inspector::qr::PRINT_TEST_REQUESTED() {
            inspector::qr::clear_print_test_request();
            print_opened.set(true);
            tab.set(Tab::Print);
            // The Print screen puts the keyboard on Print, or on its heading.
            print_tab::focus_print_screen();
        }
    });
    rsx! {
        style { "{CSS}" }
        {screens_style()}
        div {
            class: if cfg!(feature = "desktop") { "app" } else { "app web" },
            // The phone app sets the language on its root element (no script): screen readers
            // and the system's spelling check read it. The browser sets it on the document.
            lang: if cfg!(kind_mobile) { Some(i18n::LANGUAGE().key()) } else { None },
            "data-layout": layout_mode().as_str(),
            style: "--toolbar-zoom:{toolbar_zoom}; {panel_resize::style()}; --ui-scale:{f64::from(scale) / 100.0}; zoom:{f64::from(scale) / 100.0}",
            tabindex: "0",
            autofocus: true,
            onfocusin: move |_| canvas::flush_text_edit(),
            onkeydown: move |e| {
                // The drawer owns Escape while it is open; the page must not
                // also treat it as "close a menu / clear the selection".
                if e.key() == Key::Escape && mobile_menu::is_open() {
                    return;
                }
                // The setup dialog, the template browser, Help and the menu bar close here, in
                // the order Back uses (`Layer`).
                if e.key() == Key::Escape && close_topmost(&Layer::ESCAPE, tab) {
                    return;
                }
                // The Welcome screen closes on Escape once nothing above it is open
                // (Settings takes the key itself).
                if e.key() == Key::Escape
                    && welcome::escape_closes(*settings::SETTINGS_OPEN.peek())
                {
                    welcome::go_design(tab);
                    return;
                }
                let m = e.modifiers();
                let command = m.meta() || m.ctrl();
                // Cmd/Ctrl+P opens the Print screen (mockup P-18). In the browser
                // this replaces the page print dialog while the editor has the
                // keyboard: printing the editor page itself is never what is meant.
                if actions::shortcuts::opens_print(&e.key().to_string(), command, m.shift(), m.alt()) {
                    e.prevent_default();
                    go_print();
                    return;
                }
                // Web: Cmd/Ctrl+S and O (the desktop build has them in its system menu).
                if let Some(cmd) = actions::shortcuts::app_command(&e.key().to_string(), command) {
                    e.prevent_default();
                    // Open must ask for the browser picker during the initiating key event.
                    menu_bar::run_cmd(cmd, editor, selected, tab, print_opened);
                    return;
                }
                // Editing shortcuts work from anywhere in the Design tab (the
                // Inspector, the menus, the Layers list), never from a text box.
                if *menu_bar::DESIGN_OPEN.peek()
                    && !*welcome::WELCOME_OPEN.peek()
                    && actions::handle_key(&e, editor, selected)
                {
                    return;
                }
                if let Some(k) = view_scale::scale_key(&e.key().to_string(), command) {
                    e.prevent_default();
                    view_scale::apply_scale_key(k);
                }
            },
            ..[drop_attributes(tab), drag_leave_attributes()].concat(),
            // There is no top row: Home, Settings and Print
            // live in the canvas toolbar. The wide web
            // build keeps only its command menu bar, since it has no system menu.
            if !cfg!(feature = "desktop") && layout::full_header_now() {
                header { class: "topbar menu-strip",
                    menu_bar::MenuBar { editor, selected, tab, print_opened }
                }
            }
            // The Save and Open machinery and the file notices (no visible row).
            crate::file_bar::FileBar { editor, selected, tab }
            main { class: "page",
                welcome::WelcomeScreen { editor, selected, tab, print_opened }
                // One h1 per screen; the Presets surface owns its own visible h1,
                // so the shell only adds the hidden heading for the two modes.
                if !tab().owns_heading() {
                    h1 { class: "sr-only", if tab() == Tab::Design { "Design" } else { "Print" } }
                }
                {native_screens(tab, print_opened)}
                // Mounted only while active: one visible h1 per screen and no
                // hidden copy of the setup surface in the accessibility tree.
                if tab() == Tab::Presets {
                    div { class: "screen",
                        app_toolbar::ScreenToolbar { scope: "templates", tab, print_opened }
                        shell::PresetsScreen { editor, selected, library,
                            on_use: move |_| tab.set(Tab::Design),
                        }
                    }
                }
                div { class: "screen", "data-testid": "screen-design", hidden: tab() != Tab::Design,
                    DesignTab {
                        editor,
                        selected,
                        draft,
                        tab,
                        print_opened,
                        on_browse_presets: move |_| {
                            *library_panel::BROWSE_OPEN.write() = true;
                            tab.set(Tab::Presets);
                        },
                        on_templates: move |_| { *library_panel::BROWSE_OPEN.write() = true; },
                    }
                }
                if print_opened() {
                    div { class: "screen", "data-testid": "screen-print", hidden: tab() != Tab::Print,
                        app_toolbar::ScreenToolbar { scope: "print", tab, print_opened }
                        print_tab::PrintTab {
                            editor,
                            active: print_active,
                            library,
                            on_edit_design: move |_| tab.set(Tab::Design),
                            on_done: move |_| tab.set(Tab::Design),
                            on_batch: batch_link(tab),
                        }
                    }
                }
            }
        }
        {capture_marker()}
        // Toasts are a live region outside the zoomed shell; they never take focus.
        ui::toast::ToastHost {}
        // Dialogs live outside the zoomed shell so the native dialog's backdrop,
        // geometry and focus containment are not scaled by the editor zoom.
        ui::dialog::DialogHost {
            menu_bar::HelpDialog {}
            label_images::ImagePicker { editor, selected }
            settings::SettingsDialog { editor }
            // The library browser takes over the Presets body.
            // Always mounted so opening works from any trigger; the BrowseDialog
            // keys its own dialog by an open revision, so each visit is fresh.
            library::browser::BrowseDialog {
                editor,
                selected,
                library,
                on_use: move |_| tab.set(Tab::Design),
            }
            // Save the label as a template in the user's own library.
            library::mine::SaveAsTemplateDialog { editor, library }
        }
        // The narrow/drawer sheet is a native dialog outside the zoomed shell,
        // so its geometry, backdrop and focus containment are unscaled.
        if shell::overlay_shown(shell::OVERLAY_PANEL()) {
            shell::OverlaySheet { editor, selected, draft, on_templates: move |_| { *library_panel::BROWSE_OPEN.write() = true; } }
        }
        // The print queue drawer: a native dialog outside the zoomed shell.
        print::queue_drawer::QueueDrawer {}
        // The setup screen is a native dialog outside the zoomed shell, so its
        // geometry and backdrop are not scaled by the editor's CSS zoom.
        if SETUP_OPEN() {
            print_tab::PrinterSetupView { on_close: move |_| close_setup() }
        }
        // The narrow-web drawer is a sibling of the zoomed shell, so the native
        // modal and its ::backdrop are not scaled by the editor's CSS zoom.
        if !cfg!(feature = "desktop") {
            mobile_menu::MobileMenu { editor, selected, tab, print_opened }
        }
    }
}

/// The stored choice for opening the Design panels by default.
pub(crate) const PANELS_SETTING: &str = "design-panels-open";

/// The choice as stored, without reading the reactive signal (also used to
/// initialise the other panel signals without an order dependency).
pub(crate) fn panels_default_from_storage() -> bool {
    crate::storage::read_setting(PANELS_SETTING).as_deref() == Some("1")
}

/// The stored choice, reactive for the Settings dialog.
static PANELS_DEFAULT_OPEN: GlobalSignal<bool> = Signal::global(panels_default_from_storage);

/// Whether the right dock is shown now.
pub(crate) static PANELS_OPEN: GlobalSignal<bool> = Signal::global(right_stack_at_startup);

fn right_stack_at_startup() -> bool {
    panels_default_from_storage() || panel_dock::pinned_right_at_startup()
}

/// The stored default for Design panels.
pub(crate) fn panels_default_open() -> bool {
    PANELS_DEFAULT_OPEN()
}

/// Show the docked Design panels.
pub(crate) fn open_panels() {
    *PANELS_OPEN.write() = true;
    *shell::LAYERS_OPEN.write() = true;
    *shell::ELEMENT_OPEN.write() = true;
}

/// Collapse the right stack.
pub(crate) fn close_panels() {
    *PANELS_OPEN.write() = false;
    *shell::LAYERS_OPEN.write() = false;
    *shell::ELEMENT_OPEN.write() = false;
}

/// Remember whether Design opens with the panels, and apply
/// it now so the person sees the result of the choice.
pub(crate) fn set_panels_default(open: bool) {
    crate::storage::write_setting(PANELS_SETTING, if open { "1" } else { "0" });
    *PANELS_DEFAULT_OPEN.write() = open;
    if open {
        open_panels();
    } else {
        close_panels();
    }
}

/// Whether the right dock is shown (reactive).
pub(crate) fn panels_open() -> bool {
    PANELS_OPEN()
}

/// Re-read the stored default, as a restart does. Tests use it to prove that a
/// Settings choice survives the next start.
#[cfg(test)]
pub(crate) fn reload_panels_from_settings() {
    let open = panels_default_from_storage();
    *PANELS_DEFAULT_OPEN.write() = open;
    *PANELS_OPEN.write() = right_stack_at_startup();
    *shell::LAYERS_OPEN.write() = open || shell::panel_pinned_in_storage("layers-card");
    *shell::ELEMENT_OPEN.write() = open || shell::panel_pinned_in_storage("element-properties");
}

/// Show Element Properties and take the person to the content of what they
/// double-clicked: its section opens (when folded) and is scrolled into view
/// with its first control focused. A wide window docks it; a narrower one opens
/// the panels sheet when the chosen slot is in a drawer.
pub(crate) fn reveal_element_properties(fold: Option<&'static str>) {
    *shell::ELEMENT_OPEN.write() = true;
    panel_dock::reveal_location(panel_dock::Panel::Element.location());
    if let Some(id) = fold {
        fold::set_open(id, true);
    }
    let target = fold
        .map(|id| format!("{id}-body"))
        .unwrap_or_else(|| "element-properties-body".to_string());
    let script = format!(
        "setTimeout(() => {{ const s = document.getElementById('{target}'); if (!s) return; s.scrollIntoView({{block:'start'}}); const f = s.querySelector('input, textarea, select, button'); if (f) f.focus(); }}, 0);"
    );
    let _ = document::eval(&script);
}

/// The status line's words for the selection: the kind and name the Layers list
/// shows ("QR code qr selected"), or a count for several (UI-29).
pub(crate) fn selection_status(
    ed: &Editor,
    indices: &[usize],
    primary: Option<usize>,
) -> Option<String> {
    let name = |i: usize| {
        ed.document().elements.get(i).map(|el| {
            let kind = layers_panel::kind_name(el);
            let id = &el.common().id;
            // A first Counter is called "counter": say it once.
            if id.eq_ignore_ascii_case(kind) {
                kind.to_string()
            } else {
                format!("{kind} {id}")
            }
        })
    };
    if indices.len() > 1 {
        return Some(format!("{} elements selected", indices.len()));
    }
    let i = indices.first().copied().or(primary)?;
    Some(format!("{} selected", name(i)?))
}

/// Design screen (S-01B): the tool rail, canvas and dockable panels.
#[component]
fn DesignTab(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
    draft: Signal<String>,
    tab: Signal<Tab>,
    print_opened: Signal<bool>,
    on_browse_presets: EventHandler<()>,
    on_templates: EventHandler<()>,
) -> Element {
    let print_dpi = use_context::<PrinterDpi>().0;
    let view = canvas::use_preview(editor);
    use_effect(move || {
        if tab() != Tab::Design || welcome::WELCOME_OPEN() {
            label_menu::close();
            paper_picker::close();
        }
    });
    // When the resolution changes (typed in the Label menu, or another printer
    // chosen), refit QR codes and oversized text to it.
    let mut last_dpi = use_signal(|| {
        reyin_editor_core::effective_dpi(editor.read().document().media.dpi, print_dpi()).x
    });
    let mut dpi_note = use_signal(String::new);
    use_effect(move || {
        let now =
            reyin_editor_core::effective_dpi(editor.read().document().media.dpi, print_dpi()).x;
        if now != *last_dpi.peek() {
            last_dpi.set(now);
            let n = editor.write().refit_for_dpi(*print_dpi.peek());
            dpi_note.set(if n > 0 {
                format!("Resolution is now {now} dpi: adjusted {n} element(s) to fit.")
            } else {
                String::new()
            });
        }
    });
    let zoom_choice: Signal<u32> = menu_bar::ZOOM_CHOICE.resolve(); // 0 = fit, else percent
    // Size of the canvas stage in screen pixels (measured; a sensible start before that).
    let mut avail = use_signal(|| (640.0f64, 480.0f64));
    let (w_mm, l_mm) = {
        let ed = editor.read();
        let size = &ed.document().media.size;
        (
            size.width.0 as f64 / 1000.0,
            size.length.map(|l| l.0 as f64 / 1000.0).unwrap_or(0.0),
        )
    };
    let dpi_now = reyin_editor_core::effective_dpi(editor.read().document().media.dpi, print_dpi());
    // Continuous stock has no length of its own: say so instead of "0 mm".
    let size_status = label_menu::label_summary(
        w_mm,
        editor
            .read()
            .document()
            .media
            .size
            .length
            .map(|l| f64::from(l.0) / 1000.0),
        dpi_now.x,
    );
    let zoom = zoom_factor(zoom_choice(), w_mm, l_mm, avail(), view_scale::UI_SCALE());
    // The shell mounts only the regions the current width uses, so the drawer
    // content is never a second live copy of a docked panel or the rail.
    let layout_mode = layout::use_layout();
    // The side panels and Inspector start collapsed unless the person chose
    // otherwise in Settings, so Design opens on the canvas.
    use panel_dock::Location;
    let has_right_dock = layout_mode().inspector_docked() && shell::dock_occupied(Location::Right);
    let right_column = has_right_dock && panels_open();
    let has_bottom =
        shell::dock_occupied(Location::BottomLeft) || shell::dock_occupied(Location::BottomRight);
    let workspace_class = if right_column {
        "design-workspace"
    } else {
        "design-workspace panels-closed"
    };
    use_effect(move || {
        // A drawer closes when its panel becomes docked (resize or scale change).
        let docked = match shell::OVERLAY_PANEL() {
            Some("rail") => layout_mode().rail_docked(),
            Some(_) => !shell::drawer_has_panels(layout_mode()),
            None => false,
        };
        if docked {
            shell::close_overlay();
        }
    });
    // What the toolbar shows (Settings > Layout) and what has no room on it.
    let bar_config = toolbar_layout::CONFIG();
    let bar_room = toolbar_layout::room(
        layout::effective_width_now(),
        layout_mode().rail_docked(),
        (layout_mode().rail_docked() && shell::left_zone_open())
            .then(|| panel_resize::shown_width(panel_resize::Side::Left)),
        right_column.then(|| panel_resize::shown_width(panel_resize::Side::Right)),
        u8::from(!cfg!(feature = "desktop") && !layout::full_header_now())
            + u8::from(!layout_mode().rail_docked()),
    );
    let fit = bar_config.split_for(
        bar_room,
        !layout_mode().rail_docked(),
        capabilities().batch.is_ready(),
    );
    let bar_class = fit.bar_class();
    let toolbar_layout::Fit { shown, more, .. } = fit;
    let view_shown: Vec<&'static str> = shown.iter().filter_map(|item| item.view_tool()).collect();
    let show_actual = shown.contains(&toolbar_layout::Item::ZoomActual);
    let zoom_actual = rsx! {
        button {
            id: "zoom-actual",
            class: if zoom_choice() == ZOOM_ACTUAL { "tool active" } else { "tool" },
            r#type: "button",
            "aria-pressed": "{zoom_choice() == ZOOM_ACTUAL}",
            "aria-label": "Actual size",
            title: "Actual size: 1 mm on the label is 1 mm on screen (approximate)",
            onclick: move |_| *menu_bar::ZOOM_CHOICE.write() = ZOOM_ACTUAL,
            "1:1"
        }
    };
    let zoom_controls = rsx! {
        div { class: "zoom-group", role: "group", "aria-label": "Zoom",
            button {
                id: "zoom-out",
                class: "tool",
                r#type: "button",
                "aria-label": "Zoom out",
                title: "Zoom out",
                onclick: move |_| canvas::step_zoom(-1, zoom * 100.0),
                "\u{2212}"
            }
            button {
                id: "zoom-fit",
                class: if zoom_choice() == 0 { "tool zoom-fit active" } else { "tool zoom-fit" },
                r#type: "button",
                "aria-pressed": "{zoom_choice() == 0}",
                "aria-label": "Fit to window",
                title: "Fit the label to the window",
                onclick: move |_| canvas::step_zoom(0, zoom * 100.0),
                "{zoom_label(zoom_choice(), zoom)}"
            }
            button {
                id: "zoom-in",
                class: "tool",
                r#type: "button",
                "aria-label": "Zoom in",
                title: "Zoom in",
                onclick: move |_| canvas::step_zoom(1, zoom * 100.0),
                "+"
            }
            if show_actual { {zoom_actual.clone()} }
        }
    };
    let toolbar = rsx! {
        div {
            class: "{bar_class}",
            "data-toolbar": if bar_config.compact { Some("compact") } else { None },
            if !cfg!(feature = "desktop") && !layout::full_header_now() {
                mobile_menu::MobileMenuTrigger {}
            }
            if !layout_mode().rail_docked() {
                button {
                    class: "rail-trigger",
                    r#type: "button",
                    "aria-label": "Tools",
                    "aria-haspopup": "dialog",
                    onclick: move |_| shell::open_overlay("rail"),
                    "Tools"
                }
            }
            if !view_shown.is_empty() {
                crate::ui::toolbar::Toolbar { label: "Canvas view",
                    {palette::view_tools(view_shown.clone())}
                }
            }
            label_menu::LabelButton { editor, selected }
            paper_picker::PaperButton { editor }
            if shown.contains(&toolbar_layout::Item::Zoom) {
                if layout_mode().rail_docked() {
                    {zoom_controls.clone()}
                } else {
                    toolbar_menu::FitMenu { label: zoom_label(zoom_choice(), zoom), {zoom_controls} }
                }
            } else if show_actual {
                {zoom_actual}
            }
            if shown.contains(&toolbar_layout::Item::Panels) {
                shell::PanelsMenu {}
            }
            app_toolbar::ToolbarActions { items: shown.clone(), editor, selected, tab, print_opened }
            if !more.is_empty() {
                app_toolbar::MoreMenu { items: more.clone(), editor, selected, tab, print_opened }
            }
            app_toolbar::ToolbarEnd { scope: "design", tab, print_opened }
        }
    };
    rsx! {
        div { class: "{workspace_class}",
            if cfg!(feature = "desktop") { {toolbar.clone()} }
            if layout_mode().rail_docked() {
                shell::RailZone {
                    editor, selected, on_templates,
                    dock: shell::dock_occupied(Location::Left).then(|| rsx! {
                        shell::DockSlot { location: Location::Left, editor, selected, draft, view }
                    })
                }
            }
            // The Canvas never collapses and never caps; it takes all the width
            // the rail and the dock leave.
            div { class: "design-canvas-region",
                section { class: "canvas-wrap", "aria-label": "Canvas",
                    if !cfg!(feature = "desktop") { {toolbar} }
                    div { class: "canvas-stage",
                        div {
                            class: "workspace keyzone",
                            // Not a second Tab stop: the Canvas root inside this
                            // region is the single keyboard entry point (tabindex 0,
                            // role=application). Unhandled keys bubble to the App,
                            // which runs the editing shortcuts for the whole tab.
                            onresize: move |e| {
                                if let Ok(size) = e.data().get_content_box_size() {
                                    // A hidden screen reports 0 x 0: ignore it.
                                    // Room for the two 24 px rulers and a little air.
                                    let next = (size.width - 32.0, size.height - 32.0);
                                    if size.width > 50.0 && size.height > 50.0 && next != avail() {
                                        avail.set(next);
                                    }
                                }
                            },
                            Canvas { editor, selected, zoom, view }
                        }
                        if editor.read().document().elements.is_empty() {
                            inspector::empty::EmptyCanvas {
                                editor,
                                selected,
                                on_browse: on_browse_presets,
                            }
                        }
                        if has_right_dock { shell::RightDockToggle {} }
                    }
                    footer { class: "canvas-status",
                        span { class: "mono", "{size_status}" }
                        if let Some(text) = selection_status(&editor.read(), &canvas::selection::SELECTION.read().indices(), selected()) {
                            span { class: "canvas-status-selection", "{text}" }
                        }
                        if !dpi_note().is_empty() {
                            span { class: "hint inline", "{dpi_note}" }
                        }
                    }
                }
            }
            // The right dock shares the remaining width when it is open.
            if right_column {
                // In the grid, not in the canvas box (which clips): see `.panel-resizer.right`.
                panel_resize::Separator { side: panel_resize::Side::Right }
                shell::DockSlot { location: Location::Right, editor, selected, draft, view }
            }
            if has_bottom {
                div { class: "design-bottom-region",
                    if layout_mode().rail_docked() && shell::dock_occupied(Location::BottomLeft) && shell::dock_occupied(Location::BottomRight) {
                        panel_dock::BottomColumns {}
                    }
                    div { class: if panel_dock::ONE_BOTTOM_COLUMN() { "design-bottom-docks one-column" } else { "design-bottom-docks" },
                    shell::DockSlot { location: Location::BottomLeft, editor, selected, draft, view }
                    shell::DockSlot { location: Location::BottomRight, editor, selected, draft, view }
                    }
                }
            }
            shell::DockSlot { location: Location::Floating, editor, selected, draft, view }
            if shell::OVERLAY_PANEL().is_none() { panel_dock::DropTargets {} }
            context_menu::ContextMenu { editor, selected }
        }
    }
}

/// Whole-label properties in the Design toolbar.
#[component]
pub(crate) fn LabelSettings(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
) -> Element {
    use inspector::label::{size_key, size_name, size_presets};
    let printer_dpi = try_consume_context::<PrinterDpi>().and_then(|p| (p.0)());
    let (name, saved, left_out, w_mm, length_mm, dpi_choice) = {
        let ed = editor.read();
        let doc = ed.document();
        (
            doc.name.clone(),
            !file_bar::is_unsaved(&ed),
            // "Saved" never stands alone while a typed value is not in the file.
            match file_bar::saved_but_not_kept(&ed) {
                said if said.is_empty() => String::new(),
                said => format!(".{said}"),
            },
            f64::from(doc.media.size.width.0) / 1_000.0,
            doc.media.size.length.map(|l| f64::from(l.0) / 1_000.0),
            doc.media.dpi,
        )
    };
    let continuous = length_mm.is_none();
    // The tip names "Calibrate for this roll" when the chosen printer offers it.
    // Desktop only: the browser build has no calibration action.
    #[cfg(feature = "desktop")]
    let calibrate_button = try_consume_context::<PrinterChoice>().is_some_and(|choice| {
        let kind = editor.read().document().media.kind;
        print::calibrate::tracking_for(&choice.0.read(), kind).is_some()
    });
    #[cfg(not(feature = "desktop"))]
    let calibrate_button = false;
    let current_key = size_key(w_mm, length_mm);
    // The fixed length the label had before it was made continuous (this session).
    // It belongs to one document: another label must not inherit it.
    let mut last_fixed = use_signal(|| None::<(reyin_model::ids::DocumentId, f64)>);
    let document_id = editor.read().document().id;

    let dpi_now = reyin_editor_core::effective_dpi(dpi_choice, printer_dpi);
    let follows_printer = matches!(dpi_choice, reyin_model::media::DpiChoice::UsePrinter);
    let remember = REMEMBER_LABEL();
    let mut note = use_signal(String::new);
    // A refused size leaves the typed number in its box. Every refusal rebuilds the
    // size row, so the boxes show the label's real size again.
    let mut refusals = use_signal(|| 0u32);
    use_effect(move || {
        if !note().is_empty() {
            let next = refusals.peek().wrapping_add(1);
            refusals.set(next);
        }
    });
    // Only a refusal rebuilds the row: a valid change rewrites the values in place, so
    // the box the person tabbed into keeps the focus.
    let size_row_key = format!("refused-{}", refusals());
    let dpi_hint = if follows_printer {
        if printer_dpi.is_some() {
            "from the printer"
        } else {
            "default (no printer chosen)"
        }
    } else {
        ""
    };
    rsx! {
        div { class: "label-settings",
            ui::field::TextField {
                id: "insp-label-name",
                label: "Name",
                value: "{name}",
                on_input: move |_| {},
                on_change: move |value: String| {
                    editor.write().rename(&value);
                },
            }
            p {
                id: "label-saved-state",
                class: if saved { "name-state saved" } else { "name-state unsaved" },
                if !saved { span { class: "unsaved-dot", "aria-hidden": "true", "●" } }
                if saved { "Saved{left_out}" } else { "Unsaved changes" }
            }
            fieldset { class: "label-settings-section",
                legend { "Size" }
                inspector::fields::RadioField {
                    id: "label-stock-kind",
                    label: "Stock",
                    value: if continuous { "continuous" } else { "fixed" },
                    options: vec![
                        // Plain words for what the printer tracks: a gap-sensing printer that
                        // is not calibrated for the roll stops after one label.
                        (
                            "fixed".to_string(),
                            "Separate labels — gap or black mark between them".to_string(),
                        ),
                        ("continuous".to_string(), "Continuous roll — no gap".to_string()),
                    ],
                    on_select: move |value: String| {
                        let to_continuous = value == "continuous";
                        if to_continuous == continuous {
                            return;
                        }
                        let length = if to_continuous {
                            last_fixed.set(length_mm.map(|length| (document_id, length)));
                            None
                        } else {
                            // Back to the length it had; a label that was always
                            // continuous gets a common length, not a square.
                            let remembered = last_fixed()
                                .filter(|(id, _)| *id == document_id)
                                .map(|(_, length)| length);
                            Some(inspector::label::separate_length(remembered))
                        };
                        apply_label_size(editor, selected, note, w_mm, length);
                    },
                }
                if !continuous {
                    // A native disclosure: keyboard and screen-reader friendly, never hover-only.
                    details { id: "label-stock-help", class: "field-hint",
                        summary { "Printer stops after the first label?" }
                        p { {inspector::label::calibrate_advice(calibrate_button)} }
                    }
                }
                div { key: "{size_row_key}", class: "label-size-row",
                    ui::field::TextField {
                        id: "label-width",
                        label: "Width",
                        unit: "mm",
                        input_type: "number",
                        value: "{w_mm}",
                        on_input: move |_| {},
                        on_change: move |value: String| match value.trim().parse::<f64>() {
                            Ok(w) if w.is_finite() => {
                                apply_label_size(editor, selected, note, w, length_mm);
                            }
                            _ => note.set(size_refusal(continuous)),
                        },
                    }
                    span { class: "label-size-times", "aria-hidden": "true", "×" }
                    if let Some(length) = length_mm {
                        ui::field::TextField {
                            id: "label-length",
                            label: "Length",
                            unit: "mm",
                            input_type: "number",
                            value: "{length}",
                            on_input: move |_| {},
                            on_change: move |value: String| match value.trim().parse::<f64>() {
                                Ok(l) if l.is_finite() => {
                                    apply_label_size(editor, selected, note, w_mm, Some(l));
                                }
                                _ => note.set(size_refusal(continuous)),
                            },
                        }
                    } else {
                        div { class: "field", role: "group", "aria-labelledby": "label-length-auto-label",
                            span { id: "label-length-auto-label", class: "field-label", "Length" }
                            span { id: "label-length-auto", class: "label-size-auto", "Automatic" }
                        }
                    }
                }
                div { class: "label-size-presets", role: "group", "aria-label": "Common sizes",
                    for (key, text, width, length) in size_presets(continuous) {
                        button {
                            key: "{key}",
                            r#type: "button",
                            class: if key == current_key { "chip on" } else { "chip" },
                            "aria-pressed": "{key == current_key}",
                            "aria-label": "{size_name(width, length)}",
                            onclick: move |_| apply_label_size(editor, selected, note, width, length),
                            "{text}"
                        }
                    }
                    // The chips are shortcuts: this says the size is none of them.
                    if current_key == inspector::label::CUSTOM_SIZE {
                        span { id: "label-size-custom", class: "chip on custom", "{inspector::label::CUSTOM_SIZE_TEXT}" }
                    }
                }
                p { class: "field-hint",
                    if continuous { "The label ends just after the last item (10 to 300 mm long). " }
                    "A size change can be undone."
                }
            }
            if !note().is_empty() {
                p { class: "field-hint error", role: "alert", "{note}" }
            }
            fieldset { class: "label-settings-section",
                legend { "Printing" }
                ui::field::TextField {
                    id: "label-dpi",
                    label: "Resolution",
                    unit: "dpi",
                    input_type: "number",
                    value: "{dpi_now.x}",
                    hint: dpi_hint,
                    on_input: move |_| {},
                    on_change: move |value: String| {
                        if let Ok(n) = value.trim().parse::<u16>()
                            && (72..=1200).contains(&n)
                        {
                            editor.write().set_dpi_choice(reyin_model::media::DpiChoice::Fixed(
                                reyin_model::units::Dpi::square(n),
                            ));
                            note.set(String::new());
                            if REMEMBER_LABEL() {
                                remember_label(&editor.read());
                            }
                        } else {
                            note.set(format!(
                                "{}: the resolution must be 72-1200 dpi.",
                                crate::inspector::NOT_APPLIED
                            ));
                        }
                    },
                }
                if !follows_printer {
                    button {
                        r#type: "button",
                        class: "text-button",
                        onclick: move |_| {
                            editor.write().set_dpi_choice(reyin_model::media::DpiChoice::UsePrinter);
                            note.set(String::new());
                            if REMEMBER_LABEL() {
                                remember_label(&editor.read());
                            }
                        },
                        "Follow printer"
                    }
                }
                p { class: "field-hint", "{DPI_HINT}" }
            }
            ui::field::CheckField {
                id: "label-remember",
                label: "Remember these settings",
                checked: remember,
                hint: "Reyin starts new labels at this size; a template keeps its own size.",
                on_toggle: move |on: bool| set_remember_label(on, &editor.read()),
            }
        }
    }
}

/// Settings for the selected element (the element list lives in the Layers panel).
/// The Inspector mount point: the Properties pane body lives in crate::inspector.
#[component]
pub(crate) fn ElementInspector(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    draft: Signal<String>,
    view: Memo<canvas::PreviewView>,
) -> Element {
    // Kept for the shell contract; the Inspector's content fields own their text.
    let _ = draft;
    rsx! {
        inspector::PropertiesPane { editor, selected, view }
    }
}

// The QR payload helper is also used by the crate tests; the implementation
// now lives with the QR inspector module.
// Used by the crate tests; the Inspector owns the implementation.
#[allow(unused_imports)]
pub(crate) use inspector::qr::{qr_content, qr_fit_message, qr_payload};

#[cfg(test)]
mod app_tests {
    use super::*;

    #[test]
    fn the_status_line_names_the_element_like_the_layers_list() {
        let mut ed = Editor::new(test_label_document(40_000, 40_000));
        palette::add(&mut ed, palette::Kind::Qr).expect("add");
        let last = ed.document().elements.len() - 1;
        let id = ed.document().elements[last].common().id.clone();
        let text = selection_status(&ed, &[], Some(last)).expect("text");
        assert_eq!(text, format!("QR code {id} selected"));
        assert!(!text.contains("Element "));
        assert_eq!(
            selection_status(&ed, &[0, last], Some(0)).as_deref(),
            Some("2 elements selected")
        );
        assert_eq!(selection_status(&ed, &[], None), None);
    }

    /// The first Counter is named "counter", so the line read "Counter counter selected".
    #[test]
    fn the_status_line_does_not_say_the_kind_twice() {
        let mut ed = Editor::new(test_label_document(40_000, 40_000));
        palette::add(&mut ed, palette::Kind::Counter).expect("add");
        let last = ed.document().elements.len() - 1;
        assert_eq!(ed.document().elements[last].common().id, "counter");
        assert_eq!(
            selection_status(&ed, &[], Some(last)).as_deref(),
            Some("Counter selected")
        );
    }

    use reyin_editor_core::DataRecord;

    #[test]
    fn the_label_menu_body_mounts_with_labelled_fields() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            rsx! { LabelSettings { editor, selected } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_shell_mounts_the_header_mode_row_and_three_regions() {
        fn app() -> Element {
            rsx! { App {} }
        }
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec();
        assert!(!edits.edits.is_empty(), "the shell renders its regions");
    }

    /// Every attribute value the first render of the Design workspace sets, for
    /// one attribute name.
    fn design_attrs(name: &'static str) -> Vec<String> {
        use dioxus::core::{AttributeValue, Mutation};
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let draft = use_signal(String::new);
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            let dpi = use_signal(|| None::<u16>);
            use_context_provider(move || PrinterDpi(dpi));
            rsx! {
                DesignTab {
                    editor,
                    selected,
                    draft,
                    tab,
                    print_opened,
                    on_browse_presets: |_| {},
                    on_templates: |_| {},
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_to_vec()
            .edits
            .into_iter()
            .filter_map(|edit| match edit {
                Mutation::SetAttribute {
                    name: n,
                    value: AttributeValue::Text(text),
                    ..
                } if n == name => Some(text),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_design_rail_and_toolbar_carry_home_settings_and_print() {
        let labels = design_attrs("aria-label");
        for name in ["Home", "Settings"] {
            assert_eq!(labels.iter().filter(|l| *l == name).count(), 1, "{name}");
        }
    }

    /// The whole Design screen as HTML. `panels` opens or closes the side
    /// panels first, inside the same runtime the screen renders in (a global
    /// signal belongs to its runtime in a test).
    #[component]
    fn DesignProbe(panels: Option<bool>) -> Element {
        use_hook(move || {
            if let Some(open) = panels {
                crate::layout::set_viewport_for_test(1440.0);
                if open {
                    crate::open_panels();
                } else {
                    crate::close_panels();
                }
            }
        });
        let editor = use_signal(|| Editor::new(test_label_document(50_000, 30_000)));
        let selected = use_signal(|| None::<usize>);
        let draft = use_signal(String::new);
        let tab = use_signal(|| Tab::Design);
        let print_opened = use_signal(|| false);
        let dpi = use_signal(|| None::<u16>);
        use_context_provider(move || PrinterDpi(dpi));
        rsx! {
            DesignTab {
                editor,
                selected,
                draft,
                tab,
                print_opened,
                on_browse_presets: |_| {},
                on_templates: |_| {},
            }
        }
    }

    fn design_html() -> String {
        design_screen(None)
    }

    fn design_screen(panels: Option<bool>) -> String {
        let mut dom = VirtualDom::new_with_props(DesignProbe, DesignProbeProps { panels });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn a_remembered_fractional_size_and_a_continuous_one_are_read_back() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                *REMEMBER_LABEL.write() = true;
                crate::storage::write_setting(REMEMBER_WIDTH_SETTING, "40.5");
                crate::storage::write_setting(REMEMBER_LENGTH_SETTING, "30.25");
                crate::storage::write_setting(REMEMBER_DPI_SETTING, "300");
                assert_eq!(
                    remembered_label(),
                    Some((40.5, Some(30.25), Some(300))),
                    "fractional millimetres stay"
                );
                // A blank length is continuous stock, not a zero-length label.
                crate::storage::write_setting(REMEMBER_LENGTH_SETTING, "");
                assert_eq!(remembered_label(), Some((40.5, None, Some(300))));
                // Values outside the editor's limits fall back to the default.
                crate::storage::write_setting(REMEMBER_WIDTH_SETTING, "301");
                assert_eq!(remembered_label(), None);
                crate::storage::write_setting(REMEMBER_WIDTH_SETTING, "NaN");
                assert_eq!(remembered_label(), None);
                crate::storage::write_setting(REMEMBER_WIDTH_SETTING, "40.5");
                crate::storage::write_setting(REMEMBER_LENGTH_SETTING, "1001");
                assert_eq!(remembered_label(), None);
                crate::storage::write_setting(REMEMBER_WIDTH_SETTING, "");
                crate::storage::write_setting(REMEMBER_LENGTH_SETTING, "");
                crate::storage::write_setting(REMEMBER_DPI_SETTING, "");
                *REMEMBER_LABEL.write() = false;
            });
            rsx! { span { "remembered" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_label_menu_size_fields_write_through_the_one_resize_path() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(test_label_document(50_000, 30_000)));
            let selected = use_signal(|| Some(0usize));
            let note = use_signal(String::new);
            use_hook(move || {
                *REMEMBER_LABEL.write() = false;
                apply_label_size(editor, selected, note, 62.0, None);
                let doc = editor.read().document().clone();
                assert_eq!(doc.media.size.width.0, 62_000);
                assert_eq!(doc.media.size.length, None);
                assert_eq!(doc.media.kind, reyin_model::media::MediaKind::Continuous);
                assert!(
                    selected().is_none(),
                    "resizing clears an element selection that no longer matches"
                );
                assert!(note().is_empty());
                // A refused value keeps the label and says why.
                apply_label_size(editor, selected, note, 400.0, None);
                assert!(note().contains("5-300 mm"), "{}", note());
                assert_eq!(editor.read().document().media.size.width.0, 62_000);
            });
            rsx! { span { "size" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn a_fresh_install_starts_with_the_panels_collapsed() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::storage::write_setting(crate::PANELS_SETTING, "");
        crate::storage::write_setting("rail-open", "");
        fn app() -> Element {
            use_hook(|| {
                assert!(
                    !crate::panels_default_from_storage(),
                    "no setting means off"
                );
                assert!(!crate::panels_open(), "Design starts canvas-first");
                assert!(!crate::shell::RAIL_OPEN(), "the left panel stack is closed");
                // Leave the stored default as the app starts it.
                crate::storage::write_setting(crate::PANELS_SETTING, "0");
            });
            rsx! { span { "fresh" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn either_right_pin_opens_only_its_card_with_the_workspace_default_off() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                storage::write_setting(PANELS_SETTING, "0");
                for (element, layers) in [(true, false), (false, true), (false, false)] {
                    storage::write_setting("element-properties", if element { "1" } else { "0" });
                    storage::write_setting("layers-card", if layers { "1" } else { "0" });
                    reload_panels_from_settings();
                    assert_eq!(panels_open(), element || layers);
                    assert_eq!(shell::ELEMENT_OPEN(), element);
                    assert_eq!(shell::LAYERS_OPEN(), layers);
                }
            });
            rsx! { span { "panels" } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
    }

    #[test]
    fn opening_and_closing_the_right_stack_does_not_show_the_left_details() {
        fn app() -> Element {
            use_hook(|| {
                *crate::shell::RAIL_OPEN.write() = false;
                crate::open_panels();
                assert!(crate::panels_open());
                assert!(!crate::shell::RAIL_OPEN());
                crate::close_panels();
                assert!(!crate::panels_open());
                assert!(!crate::shell::RAIL_OPEN());
            });
            rsx! { span { "panels" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn inserting_an_element_keeps_the_right_dock_collapsed() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            use_hook(move || {
                crate::close_panels();
                *crate::canvas::selection::SELECTION.write() =
                    crate::canvas::selection::Selection::default();
                crate::palette::insert(editor, selected, crate::palette::Kind::Text);
                assert!(selected().is_some(), "the new element is selected");
                assert!(!crate::panels_open(), "the right dock stays collapsed");
            });
            rsx! { span { "insert" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_label_size_and_dpi_are_in_the_toolbar_and_not_the_rail() {
        let html = design_html();
        for needed in [
            "label-menu",
            "label-button",
            "50 × 30 mm · 203 dpi",
            "label-width",
            "label-dpi",
        ] {
            assert!(html.contains(needed), "missing {needed}");
        }
        // One entry point: the rail no longer has a Label flyout.
        assert!(
            !html.contains("rail-panel-label"),
            "the rail keeps no Label tool"
        );
    }

    #[test]
    fn a_double_click_reveal_opens_element_properties_at_the_content_section() {
        fn app() -> Element {
            use_hook(|| {
                crate::layout::set_viewport_for_test(1440.0);
                crate::close_panels();
                crate::fold::set_open("insp-barcode", false);
                crate::reveal_element_properties(Some("insp-barcode"));
                assert!(crate::panels_open(), "the collapsed stack is shown");
                assert!(shell::ELEMENT_OPEN(), "Element Properties is open");
                assert!(
                    crate::fold::is_open("insp-barcode"),
                    "the content section is unfolded"
                );
                // Leave the shared state as the next test expects it.
                crate::fold::set_open("insp-barcode", true);
                crate::close_panels();
            });
            rsx! { span { "reveal" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_right_dock_starts_collapsed_until_asked() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let closed = design_screen(Some(false));
        assert!(
            !closed.contains("class=\"right-stack dock-slot-right\""),
            "no dock column"
        );
        assert!(
            closed.contains("panels-closed"),
            "the canvas takes the dock width"
        );
        assert!(closed.contains("panels-trigger"), "the way back stays");
        assert!(closed.contains("Expand right dock"));
        assert!(closed.contains("aria-expanded=\"false\""));
        let (_, menu) = closed
            .split_once("id=\"design-panels-choices\"")
            .expect("Panels menu");
        for label in ["Element Properties", "Layers"] {
            assert!(
                menu.contains(&format!(">{label}</button>")),
                "missing {label}"
            );
        }
        assert!(!menu.contains(">Inspector</button>"));
        // One row of controls: no section dividers and no section wrappers.
        assert!(closed.contains("class=\"toolbar-end\""));
        assert!(!closed.contains("design-toolbar-section"));
        assert!(!closed.contains("toolbar-divider"));
        let (_, bar) = closed
            .split_once("canvas-toolbar design-toolbar")
            .expect("toolbar");
        let bar = &bar[..bar.find("canvas-stage").unwrap_or(bar.len())];
        assert!(!bar.contains("role=\"separator\""), "{bar}");
        assert!(!closed.contains(">Print output<"));
        let opened = design_screen(Some(true));
        assert!(
            opened.contains("class=\"right-stack dock-slot-right\""),
            "the right dock shows"
        );
        assert!(!opened.contains("panels-closed"));
        assert!(opened.contains("Hide right panels"));
        assert!(opened.contains("Collapse right dock"));
        assert!(opened.contains("aria-controls=\"right-design-dock\""));
        assert!(opened.contains("element-properties-body"));
        assert!(opened.contains("Select an element to edit its properties."));
    }

    #[test]
    fn the_top_row_controls_are_gone_and_every_printing_screen_has_the_toolbar() {
        let src = include_str!("lib.rs");
        let app_src = &src[..src.find("mod app_tests").expect("tests")];
        for gone in [
            concat!("mode", "-row"),
            concat!("class: \"", "brand", "\""),
            concat!("\"Templates and ", "modes\""),
        ] {
            assert!(
                !app_src.contains(gone),
                "{gone} must not be in the app shell"
            );
        }
        // Design keeps Home in the rail; the other screens retain their own toolbar.
        assert!(!app_src.contains("app_toolbar::HomeButton {"));
        assert_eq!(app_src.matches("app_toolbar::ScreenToolbar").count(), 2);
        assert_eq!(app_src.matches("app_toolbar::ToolbarEnd").count(), 1);
    }

    #[test]
    fn each_insert_control_exists_once_in_the_design_workspace() {
        // The tool rail is the one insert surface (UI-09); the Insert menu lives
        // in the header. No toolbar copy, no Elements card.
        let labels = design_attrs("aria-label");
        // Rectangle, Ellipse and Line are one "Shapes" rail control that opens
        // a flyout; the flyout buttons exist only while it is open.
        let shapes = labels.iter().filter(|label| *label == "Shapes").count();
        assert_eq!(shapes, 1, "the Shapes rail control must appear once");
        for (kind, name, slug) in palette::KINDS {
            if matches!(
                kind,
                palette::Kind::Rect | palette::Kind::Ellipse | palette::Kind::Line
            ) {
                continue;
            }
            let count = labels.iter().filter(|label| label == &name).count();
            assert_eq!(count, 1, "{name} must appear once, found {count}");
            let ids = design_attrs("id");
            let insert_ids = ids.iter().filter(|id| id.ends_with(slug)).count();
            assert_eq!(insert_ids, 1, "{slug} has one insert control id: {ids:?}");
        }
        assert!(
            !labels.iter().any(|label| label == "Add element"),
            "the old add-element toolbar group is gone"
        );
    }

    #[test]
    fn the_sample_label_draws_without_the_user_touching_anything() {
        // Regression: a required variable with no default left the canvas empty.
        let ed = Editor::new(sample_document());
        let resolved = ed.resolve(&DataRecord::new()).expect("sample resolves");
        assert!(preview_png(&resolved).is_ok());
    }

    #[test]
    fn the_test_label_draws_at_common_roll_sizes() {
        for (w, l) in [
            (40_000, 30_000),
            (62_000, 29_000),
            (100_000, 150_000),
            (12_000, 16_000),
        ] {
            let ed = Editor::new(test_label_document(w, l.max(16_000)));
            let resolved = ed.resolve(&DataRecord::new()).expect("resolves");
            assert!(preview_png(&resolved).is_ok(), "{w}x{l}");
        }
    }

    #[test]
    fn resizing_keeps_elements_and_rejects_nonsense() {
        let ed = Editor::new(sample_document());
        let bigger = resized(&ed, 62.0, 29.0).expect("valid size");
        assert_eq!(bigger.document().elements.len(), 1);
        assert_eq!(bigger.document().media.size.width.0, 62_000);
        for (w, l) in [
            (0.0, 10.0),
            (10.0, 0.0),
            (-5.0, 10.0),
            (1000.0, 10.0),
            (f64::NAN, 10.0),
        ] {
            assert!(resized(&ed, w, l).is_none(), "{w}x{l}");
        }
    }

    #[test]
    fn pasting_long_content_grows_the_qr_and_says_so() {
        let mut ed = Editor::new(test_label_document(100_000, 150_000));
        let i = palette::add(&mut ed, palette::Kind::Qr).expect("added");
        let long = "x".repeat(1200);
        let r = ed.update_qr(i, qr_payload(&long), None, None);
        assert!(
            qr_fit_message(&r).contains("mm square"),
            "{}",
            qr_fit_message(&r)
        );
        let mut small = Editor::new(test_label_document(30_000, 30_000));
        let i = palette::add(&mut small, palette::Kind::Qr).expect("added");
        let r = small.update_qr(i, qr_payload(&long), None, None);
        assert!(qr_fit_message(&r).starts_with("Not applied"));
        assert!(
            small.resolve(&DataRecord::new()).is_ok(),
            "label unchanged and drawable"
        );
    }

    #[test]
    fn a_dense_or_low_ecc_qr_reports_the_renderers_warnings() {
        use reyin_render::LayoutWarning;
        let warnings_of = |ed: &Editor| {
            render_preview(&ed.resolve(&DataRecord::new()).expect("resolves"))
                .expect("renders")
                .warnings
        };
        let mut ed = Editor::new(test_label_document(100_000, 150_000));
        let i = palette::add(&mut ed, palette::Kind::Qr).expect("added");
        let payload = qr_payload(&"z".repeat(1700));
        ed.update_qr(i, payload, Some(reyin_model::label::Ecc::L), None)
            .expect("fits");
        let id = ed.document().elements[i].common().id.clone();
        let texts = qr_panel::qr_warning_texts(&warnings_of(&ed), &id, reyin_model::label::Ecc::L);
        assert!(
            texts.iter().any(|t| t.contains("weakest")),
            "ECC L is flagged: {texts:?}"
        );
        // A plain short code at M carries no warning.
        let mut blank = test_label_document(100_000, 150_000);
        blank.elements.clear();
        let mut plain = Editor::new(blank);
        palette::add(&mut plain, palette::Kind::Qr).expect("added");
        let w = warnings_of(&plain);
        assert!(
            !w.iter().any(|w| matches!(
                w,
                LayoutWarning::QrLowErrorCorrection { .. } | LayoutWarning::QrDense { .. }
            )),
            "{w:?}"
        );
    }

    #[test]
    fn the_label_is_drawn_at_the_printer_resolution_unless_it_fixes_its_own() {
        let ed = Editor::new(test_label_document(50_000, 30_000));
        let size_at = |ed: &Editor, printer: Option<u16>| {
            let p = render_preview(&resolve_at(ed, printer).expect("resolves")).expect("draws");
            (p.page_width, p.dpi.x)
        };
        let (w203, d203) = size_at(&ed, None);
        let (w300, d300) = size_at(&ed, Some(300));
        assert_eq!((d203, d300), (203, 300));
        assert!(w300 > w203, "more dots for the same millimetres");
        let mut fixed = Editor::new(test_label_document(50_000, 30_000));
        fixed.set_dpi_choice(reyin_model::media::DpiChoice::Fixed(
            reyin_model::units::Dpi::square(600),
        ));
        assert_eq!(size_at(&fixed, Some(300)).1, 600);
        #[cfg(feature = "desktop")]
        assert_eq!(print_tab::printer_dpi_of("sim"), None);
    }

    #[test]
    fn qr_payload_picks_url_or_text() {
        assert_eq!(
            qr_payload(" https://a.example/x ").expect("url")["format"],
            "url"
        );
        assert_eq!(
            qr_payload("HTTPS://A.EXAMPLE").expect("url")["format"],
            "url"
        );
        assert_eq!(qr_payload("hello world").expect("text")["format"], "text");
        assert_eq!(qr_payload(""), None);
        assert_eq!(qr_payload("   "), None);
        assert_eq!(qr_payload("https://"), None);
        let round = |t: &str| qr_content(&qr_payload(t).expect("payload"));
        assert_eq!(
            round("https://a.example").as_deref(),
            Some("https://a.example")
        );
        assert_eq!(round("hello").as_deref(), Some("hello"));
        assert_eq!(
            qr_content(&serde_json::json!({"format": "wifi", "ssid": "x"})),
            None
        );
    }

    #[test]
    fn a_qr_element_draws_dark_modules_and_follows_its_content() {
        use reyin_editor_core::{Command, ElementPatch};
        let png_of = |ed: &Editor| {
            preview_png(&ed.resolve(&DataRecord::new()).expect("resolves")).expect("renders")
        };
        let mut ed = Editor::new(test_label_document(40_000, 40_000));
        let before = png_of(&ed);
        ed.apply(Command::AddElement {
            element: palette::new_element(palette::Kind::Qr, 40_000, 40_000, "qr"),
            index: 0,
        })
        .expect("add qr");
        let with_qr = png_of(&ed);
        assert_ne!(before, with_qr, "the QR code must change the picture");
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::QrPayload {
                payload: qr_payload("a different message entirely").expect("payload"),
            },
        })
        .expect("patch qr");
        assert_ne!(with_qr, png_of(&ed), "new content must change the code");
    }

    #[test]
    fn resizing_keeps_variable_values() {
        use reyin_editor_core::Command;
        let mut ed = Editor::new(sample_document());
        ed.apply(Command::SetVariable {
            name: "name".into(),
            value: Some(serde_json::json!("Ana")),
        })
        .expect("set");
        let bigger = resized(&ed, 50.0, 30.0).expect("valid");
        assert_eq!(
            bigger.variables().get("name"),
            Some(&serde_json::json!("Ana"))
        );
    }

    #[test]
    fn fit_shrinks_big_labels_and_never_enlarges() {
        // 150 x 150 mm is about 1199 px at 203 dpi: it must shrink to fit.
        let z = zoom_factor(0, 150.0, 150.0, (640.0, 480.0), 100);
        assert!((0.1..0.5).contains(&z), "{z}");
        assert!(150.0 / 25.4 * 203.0 * z <= 480.5);
        // A small label grows to the workspace, up to the cap.
        let grown = zoom_factor(0, 25.0, 25.0, (900.0, 700.0), 100);
        assert!(grown > 3.0 && grown <= ZOOM_FIT_CAP, "{grown}");
        assert_eq!(
            zoom_factor(0, 5.0, 5.0, (4000.0, 3000.0), 100),
            ZOOM_FIT_CAP
        );
        // A narrower workspace shrinks further.
        assert!(
            zoom_factor(0, 150.0, 40.0, (400.0, 480.0), 100)
                < zoom_factor(0, 150.0, 40.0, (640.0, 480.0), 100)
        );
        // Explicit percentages are honoured; nonsense input stays in range.
        assert_eq!(zoom_factor(50, 150.0, 150.0, (640.0, 480.0), 100), 0.5);
        assert!((0.1..=ZOOM_FIT_CAP).contains(&zoom_factor(0, 0.0, 0.0, (640.0, 480.0), 100)));
        // Actual size is true millimetres and follows the interface scale.
        let actual = zoom_factor(ZOOM_ACTUAL, 40.0, 30.0, (640.0, 480.0), 100);
        assert!((actual * f64::from(canvas::PREVIEW_DPI) / 96.0 - 1.0).abs() < 1e-9);
        assert!(zoom_factor(ZOOM_ACTUAL, 40.0, 30.0, (640.0, 480.0), 150) < actual);
        assert_eq!(zoom_label(0, 5.4), "Fit \u{b7} 540%");
        assert_eq!(zoom_label(75, 0.75), "75%");
    }

    #[test]
    fn the_alignment_and_qr_test_presets_draw() {
        for p in reyin_editor_core::library::builtin_presets()
            .iter()
            .filter(|p| p.id.starts_with("alignment:") || p.id.starts_with("qr-test:1000-m"))
        {
            let ed = Editor::new(p.document.clone());
            let resolved = ed
                .resolve(&p.sample)
                .unwrap_or_else(|e| panic!("{}: {e}", p.id));
            preview_png(&resolved).unwrap_or_else(|e| panic!("{}: {e}", p.id));
        }
    }
}

/// Back and Escape: what is closed, in which order, and what is never answered.
#[cfg(test)]
mod back_tests {
    use super::*;

    /// What a test does inside a running page, with its own `Tab` signal. Two of them never need
    /// to compare as different: each test mounts once.
    #[derive(Clone, Copy)]
    struct Run(Tab, fn(Signal<Tab>));

    impl PartialEq for Run {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    #[component]
    fn Page(run: Run) -> Element {
        let tab = use_signal(|| run.0);
        use_hook(|| {
            // The page swallows a panic of its own render, so the test keeps it and raises it.
            let run_it = std::panic::AssertUnwindSafe(|| (run.1)(tab));
            if let Err(failure) = std::panic::catch_unwind(run_it) {
                FAILURE.with(|slot| *slot.borrow_mut() = Some(failure));
            }
        });
        rsx! {}
    }

    thread_local! {
        static FAILURE: std::cell::RefCell<Option<Box<dyn std::any::Any + Send>>> =
            const { std::cell::RefCell::new(None) };
    }

    fn in_page(tab: Tab, run: fn(Signal<Tab>)) {
        let mut dom = VirtualDom::new_with_props(Page, PageProps { run: Run(tab, run) });
        dom.rebuild_in_place();
        if let Some(failure) = FAILURE.with(|slot| slot.borrow_mut().take()) {
            std::panic::resume_unwind(failure);
        }
    }

    /// The tests below assert inside a mounted page; this proves a failed assertion there fails
    /// the test, so none of them passes without having checked anything.
    #[test]
    #[should_panic(expected = "seen from inside the page")]
    fn a_failed_assertion_inside_the_page_fails_the_test() {
        in_page(Tab::Design, |_| panic!("seen from inside the page"));
    }

    fn only(open: &'static [Layer]) -> impl Fn(Layer) -> bool {
        move |layer| open.contains(&layer)
    }

    #[test]
    fn back_closes_the_topmost_layer_at_every_level() {
        // With this layer and everything below it open, this is the one Back closes.
        for (level, layer) in Layer::BACK.iter().enumerate() {
            let below = &Layer::BACK[level..];
            let open = |l: Layer| below.contains(&l);
            assert_eq!(
                back_step(open, Tab::Print),
                BackStep::Close(*layer),
                "{layer:?}"
            );
        }
    }

    #[test]
    fn dialogs_close_before_the_drawer_pop_ups_sheets_questions_and_welcome() {
        let at = |layer: Layer| {
            Layer::BACK
                .iter()
                .position(|l| *l == layer)
                .expect("listed")
        };
        let groups: [&[Layer]; 6] = [
            &[
                Layer::Setup,
                Layer::SaveTemplate,
                Layer::ImagePicker,
                Layer::Browse,
                Layer::Help,
                Layer::Settings,
            ],
            &[Layer::MobileMenu],
            &[
                Layer::LabelMenu,
                Layer::PaperPicker,
                Layer::ToolbarMenu,
                Layer::MenuBar,
                Layer::ContextMenu,
            ],
            &[Layer::Queue, Layer::Tools],
            &[Layer::OpenQuestion, Layer::NewQuestion],
            &[Layer::Welcome],
        ];
        for pair in groups.windows(2) {
            let last_of_first = pair[0].iter().map(|l| at(*l)).max();
            let first_of_next = pair[1].iter().map(|l| at(*l)).min();
            assert!(last_of_first < first_of_next, "{pair:?}");
        }
    }

    #[test]
    fn every_layer_is_in_the_order_once() {
        let mut seen = Layer::BACK.to_vec();
        seen.sort_by_key(|layer| format!("{layer:?}"));
        seen.dedup();
        assert_eq!(seen.len(), Layer::BACK.len());
        // Escape keeps the relative order Back uses.
        let at = |layer: &Layer| Layer::BACK.iter().position(|l| l == layer);
        assert!(
            Layer::ESCAPE
                .windows(2)
                .all(|pair| at(&pair[0]) < at(&pair[1]))
        );
    }

    #[test]
    fn with_nothing_open_a_side_screen_goes_to_design_and_design_leaves() {
        let nothing = only(&[]);
        assert_eq!(back_step(&nothing, Tab::Print), BackStep::Design);
        assert_eq!(back_step(&nothing, Tab::Presets), BackStep::Design);
        assert_eq!(back_step(&nothing, Tab::Design), BackStep::Leave);
        // An open layer comes first, on any screen.
        let menu = only(&[Layer::Queue]);
        assert_eq!(back_step(&menu, Tab::Design), BackStep::Close(Layer::Queue));
    }

    /// Opens `layer` the way its screen does, by the signal that screen reads. The match has no
    /// catch-all: a new layer cannot be added without saying how to open it here.
    fn open(layer: Layer) {
        match layer {
            Layer::Setup => *SETUP_OPEN.write() = true,
            Layer::SaveTemplate => *library::mine::SAVE_TEMPLATE_OPEN.write() = true,
            Layer::ImagePicker => {
                *label_images::PICKER.write() = Some(label_images::Picker::Image);
            }
            Layer::Browse => *library_panel::BROWSE_OPEN.write() = true,
            Layer::Help => *menu_bar::HELP.write() = Some("Help"),
            Layer::Settings => *settings::SETTINGS_OPEN.write() = true,
            Layer::MobileMenu => *mobile_menu::OPEN.write() = true,
            Layer::LabelMenu => *label_menu::OPEN.write() = true,
            Layer::PaperPicker => paper_picker::open_picker(),
            Layer::ToolbarMenu => toolbar_menu::ToolbarMenu::Fit.toggle(),
            Layer::MenuBar => *menu_bar::OPEN_MENU.write() = Some("File"),
            Layer::ContextMenu => {
                *actions::MENU.write() = Some(actions::MenuState {
                    x: 0.0,
                    y: 0.0,
                    target: None,
                });
            }
            Layer::Queue => *print::queue_drawer::QUEUE_OPEN.write() = true,
            Layer::Tools => *shell::OVERLAY_PANEL.write() = Some("rail"),
            Layer::OpenQuestion => {
                let document = test_label_document(40_000, 30_000);
                *file_bar::OPEN_PENDING.write() = Some((
                    "other.reyin.json".into(),
                    None,
                    document,
                    Default::default(),
                ));
            }
            Layer::NewQuestion => *file_bar::NEW_PENDING.write() = true,
            Layer::Welcome => *welcome::WELCOME_OPEN.write() = true,
        }
    }

    #[test]
    fn every_layer_is_opened_and_closed_by_the_signal_its_screen_uses() {
        // One layer at a time: it reads as open only once opened, and as closed once Back has
        // closed it. A layer that read or cleared some other signal would be skipped by Back,
        // and the layer under it would close first.
        in_page(Tab::Design, |tab| {
            *welcome::WELCOME_OPEN.write() = false;
            for layer in Layer::BACK {
                assert!(
                    Layer::BACK.iter().all(|l| !l.is_open()),
                    "{layer:?} starts closed"
                );
                open(layer);
                for other in Layer::BACK {
                    assert_eq!(
                        other.is_open(),
                        other == layer,
                        "{layer:?} opened, {other:?}"
                    );
                }
                assert_eq!(topmost(&Layer::BACK, Layer::is_open), Some(layer));
                layer.close(tab);
                assert!(!layer.is_open(), "{layer:?} is closed by its own close");
            }
        });
    }

    #[test]
    fn back_closes_whichever_toolbar_menu_is_open() {
        use toolbar_menu::ToolbarMenu::{Fit, MoreTools, Panels};
        in_page(Tab::Design, |tab| {
            *welcome::WELCOME_OPEN.write() = false;
            for menu in [Panels, MoreTools, Fit] {
                menu.toggle();
                assert!(Layer::ToolbarMenu.is_open(), "{menu:?} is a layer");
                assert!(close_topmost(&Layer::BACK, tab));
                assert!(!menu.is_open() && !Layer::ToolbarMenu.is_open(), "{menu:?}");
            }
        });
    }

    #[test]
    fn back_cancels_the_open_offer_the_way_its_cancel_button_does() {
        in_page(Tab::Design, |tab| {
            let before = *file_bar::OPEN_REQUEST.peek();
            open(Layer::OpenQuestion);
            assert!(close_topmost(&Layer::BACK, tab));
            // The Cancel button invalidates a read of the file that is still under way.
            assert_ne!(*file_bar::OPEN_REQUEST.peek(), before);
        });
    }

    #[test]
    fn two_quick_backs_close_at_most_two_things() {
        in_page(Tab::Design, |tab| {
            *settings::SETTINGS_OPEN.write() = true;
            *print::queue_drawer::QUEUE_OPEN.write() = true;
            *file_bar::NEW_PENDING.write() = true;
            assert!(close_topmost(&Layer::BACK, tab));
            assert!(close_topmost(&Layer::BACK, tab));
            assert!(!*settings::SETTINGS_OPEN.peek(), "the dialog went first");
            assert!(!*print::queue_drawer::QUEUE_OPEN.peek(), "then the sheet");
            assert!(
                *file_bar::NEW_PENDING.peek(),
                "the third is left for a third Back"
            );
        });
    }

    #[test]
    fn back_answers_no_to_a_question_and_changes_nothing() {
        in_page(Tab::Design, |tab| {
            let before = *file_bar::LABEL_EPOCH.peek();
            let document = test_label_document(40_000, 30_000);
            *file_bar::OPEN_PENDING.write() = Some((
                "other.reyin.json".into(),
                None,
                document,
                Default::default(),
            ));
            assert!(close_topmost(&Layer::BACK, tab));
            assert!(
                file_bar::OPEN_PENDING.peek().is_none(),
                "the offer is dropped"
            );
            *file_bar::NEW_PENDING.write() = true;
            assert!(close_topmost(&Layer::BACK, tab));
            assert!(!*file_bar::NEW_PENDING.peek());
            assert_eq!(
                *file_bar::LABEL_EPOCH.peek(),
                before,
                "no label was replaced"
            );
        });
    }

    #[test]
    fn back_closes_the_welcome_screen_onto_the_canvas() {
        in_page(Tab::Print, |tab| {
            *welcome::WELCOME_OPEN.write() = true;
            assert!(close_topmost(&Layer::BACK, tab));
            assert!(!*welcome::WELCOME_OPEN.peek());
            assert_eq!(*tab.peek(), Tab::Design);
        });
    }

    #[test]
    fn a_panels_sheet_that_is_not_drawn_does_not_take_a_back() {
        in_page(Tab::Design, |tab| {
            // The docked panels asked for where the layout has no drawer panels draw nothing.
            *welcome::WELCOME_OPEN.write() = false;
            *shell::OVERLAY_PANEL.write() = Some("panels");
            assert!(!Layer::Tools.is_open());
            assert!(!close_topmost(&Layer::BACK, tab));
            *shell::OVERLAY_PANEL.write() = Some("rail");
            assert!(Layer::Tools.is_open());
        });
    }

    #[cfg(kind_mobile)]
    #[test]
    fn back_leaves_only_when_the_screen_is_the_design_canvas_with_nothing_open() {
        // A real press: the open dialog first, then the app is left (no host here, so nothing
        // moves, but the step is the one that would).
        in_page(Tab::Design, |tab| {
            *welcome::WELCOME_OPEN.write() = false;
            *settings::SETTINGS_OPEN.write() = true;
            back_pressed(tab);
            assert!(!*settings::SETTINGS_OPEN.peek());
            assert_eq!(back_step(Layer::is_open, *tab.peek()), BackStep::Leave);
        });
    }
}

#[cfg(test)]
mod build_kind_tests {
    /// Restates the rule of `build.rs`, so it checks that the two copies agree and that
    /// `surface()` follows the kind; it does not test the rule against the specification.
    #[test]
    fn build_kind_agrees_with_build_rs_and_surface() {
        assert_eq!(
            cfg!(kind_browser),
            cfg!(all(target_arch = "wasm32", not(feature = "desktop")))
        );
        assert_eq!(
            cfg!(kind_mobile),
            cfg!(all(
                feature = "mobile",
                not(feature = "desktop"),
                not(target_arch = "wasm32")
            ))
        );
        if cfg!(kind_mobile) {
            assert_eq!(super::surface(), reyin_target::Surface::Mobile);
        } else {
            assert_ne!(super::surface(), reyin_target::Surface::Mobile);
        }
    }
}
