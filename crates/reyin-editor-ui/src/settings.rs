//! The Settings dialog (S-24, D-14): a pop-up with a list of sections on the left
//! and the chosen section on the right (one column in narrow layouts). Every
//! preference keeps its one owner (`ui::tokens`, `view_scale`, `welcome`, `i18n`,
//! `canvas::snap`, the panel default and the remembered label size in the
//! crate root, the printers in `print::prefs`); this module only calls their
//! setters. It owns whether the dialog is open and which section it shows.
//! The Printers section is in `settings_printers`.

use crate::canvas::snap;
use crate::i18n::{self, Language};
use crate::ui::dialog::Dialog;
use crate::ui::field::{CheckField, SelectField};
use crate::ui::tokens::{self, DarkStyle, ThemeChoice};
use crate::view_scale;
use dioxus::prelude::*;
use reyin_editor_core::Editor;
use std::rc::Rc;

/// Whether the Settings dialog is open.
pub(crate) static SETTINGS_OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// The section the dialog shows. It lasts for the session, so Settings opens
/// where it was left.
pub(crate) static SETTINGS_SECTION: GlobalSignal<Section> = Signal::global(|| Section::General);

/// In the one-column layout: whether the chosen section is shown (true) or the
/// list of sections (false). The two-pane layout always shows both.
static SECTION_SHOWN: GlobalSignal<bool> = Signal::global(|| false);

/// Whether "Reset all settings" is waiting for the user's answer.
static RESET_ASKING: GlobalSignal<bool> = Signal::global(|| false);

/// Whether the settings were reset since the dialog opened; the footer says so.
static RESET_DONE: GlobalSignal<bool> = Signal::global(|| false);

/// The question asked before the settings are reset.
const RESET_QUESTION: &str = "Reset all settings to their defaults? This changes every choice in General, Appearance, Editing, Layout and Language. Printers, templates and labels stay as they are.";

/// Whether "Clear recent templates and files" is waiting for the user's answer.
static CLEAR_ASKING: GlobalSignal<bool> = Signal::global(|| false);

/// Set when the clear question was answered, so "Clear recent templates and files"
/// takes the focus back when it returns (and not when the pane opens).
static CLEAR_REFOCUS: GlobalSignal<bool> = Signal::global(|| false);

/// Whether the recent lists were cleared since the dialog opened.
static CLEAR_DONE: GlobalSignal<bool> = Signal::global(|| false);

/// The question asked before the recent lists are cleared.
const CLEAR_QUESTION: &str = "Clear the recent templates and the remembered label location? Your templates, labels and printers stay as they are.";

/// What the Data section says after a confirmed clear.
const CLEAR_DONE_TEXT: &str = "Recent templates and files were cleared.";

/// What the footer says after a confirmed reset.
const RESET_DONE_TEXT: &str = "Settings were reset to their defaults.";

/// A section of the Settings dialog, in the order of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    General,
    Appearance,
    Editing,
    Layout,
    Language,
    Printers,
    Data,
    About,
}

impl Section {
    /// Every section, in the order of the list.
    pub(crate) const ALL: [Section; 8] = [
        Section::General,
        Section::Appearance,
        Section::Editing,
        Section::Layout,
        Section::Language,
        Section::Printers,
        Section::Data,
        Section::About,
    ];

    /// The name shown in the list and as the heading of the section.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Appearance => "Appearance",
            Section::Editing => "Editing",
            Section::Layout => "Layout",
            Section::Language => "Language",
            Section::Printers => "Printers",
            Section::Data => "Data",
            Section::About => "About",
        }
    }

    /// The id of the section's button in the list; focus goes there on open.
    fn nav_id(self) -> &'static str {
        match self {
            Section::General => "settings-nav-general",
            Section::Appearance => "settings-nav-appearance",
            Section::Editing => "settings-nav-editing",
            Section::Layout => "settings-nav-layout",
            Section::Language => "settings-nav-language",
            Section::Printers => "settings-nav-printers",
            Section::Data => "settings-nav-data",
            Section::About => "settings-nav-about",
        }
    }

    fn index(self) -> usize {
        Section::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    /// The section `by` places further down the list (up when negative); the
    /// list wraps around at both ends.
    fn step(self, by: isize) -> Section {
        let len = Section::ALL.len() as isize;
        let at = (self.index() as isize + by).rem_euclid(len);
        Section::ALL[at as usize]
    }
}

/// The section an arrow key moves to from `current`, if the key moves at all.
fn section_for_key(key: &Key, current: Section) -> Option<Section> {
    match key {
        Key::ArrowDown => Some(current.step(1)),
        Key::ArrowUp => Some(current.step(-1)),
        Key::Home => Some(Section::ALL[0]),
        Key::End => Some(Section::ALL[Section::ALL.len() - 1]),
        _ => None,
    }
}

/// Open Settings on the section it showed last in this session. The one-column
/// layout starts from the list of sections.
pub(crate) fn open_settings() {
    *SECTION_SHOWN.write() = false;
    *RESET_ASKING.write() = false;
    *RESET_DONE.write() = false;
    *SETTINGS_OPEN.write() = true;
}

/// Open Settings on one section.
pub(crate) fn open_settings_at(section: Section) {
    *SETTINGS_SECTION.write() = section;
    *SECTION_SHOWN.write() = true;
    *RESET_ASKING.write() = false;
    *RESET_DONE.write() = false;
    *SETTINGS_OPEN.write() = true;
}

pub(crate) fn close_settings() {
    *RESET_ASKING.write() = false;
    *RESET_DONE.write() = false;
    *CLEAR_ASKING.write() = false;
    *CLEAR_DONE.write() = false;
    *CLEAR_REFOCUS.write() = false;
    *SETTINGS_OPEN.write() = false;
}

/// Show a section (a press on its button in the list).
fn show_section(section: Section) {
    *SETTINGS_SECTION.write() = section;
    *SECTION_SHOWN.write() = true;
}

/// Go back to the list of sections (one-column layout).
fn show_section_list() {
    *SECTION_SHOWN.write() = false;
}

/// "Reset all settings" was pressed: ask first, change nothing.
fn ask_reset() {
    *RESET_DONE.write() = false;
    *RESET_ASKING.write() = true;
}

/// The user said no: nothing is reset.
fn cancel_reset() {
    *RESET_ASKING.write() = false;
}

/// The user said yes: reset, and take the question away.
fn confirm_reset() {
    reset_settings();
    *RESET_ASKING.write() = false;
    *RESET_DONE.write() = true;
}

/// Escape or the close button: an open question is answered "no" first, then the dialog closes.
fn escape() {
    if *RESET_ASKING.peek() {
        cancel_reset();
    } else if *CLEAR_ASKING.peek() {
        cancel_clear();
    } else {
        close_settings();
    }
}

/// The phone's Back button: it goes up one step. An open question is answered "no" first; where
/// the one-column layout shows a single section it returns to the list of sections (what "Back to
/// sections" does); only from the list, or where the list always shows, does it close the dialog.
pub(crate) fn back() {
    let asking = *RESET_ASKING.peek() || *CLEAR_ASKING.peek();
    if !asking && *SECTION_SHOWN.peek() && crate::layout::current().narrow_screens() {
        show_section_list();
    } else {
        escape();
    }
}

/// "Clear recent templates and files" was pressed: ask first, change nothing.
fn ask_clear() {
    *CLEAR_DONE.write() = false;
    *CLEAR_ASKING.write() = true;
}

/// The user said no: nothing is cleared.
fn cancel_clear() {
    *CLEAR_REFOCUS.write() = true;
    *CLEAR_ASKING.write() = false;
}

/// The user said yes: forget the recent presets and the last saved label's
/// location. Templates, labels and printers are not touched.
fn confirm_clear() {
    crate::recent::clear();
    crate::file_bar::forget_last_paths();
    *CLEAR_REFOCUS.write() = true;
    *CLEAR_ASKING.write() = false;
    *CLEAR_DONE.write() = true;
}

/// Restore the defaults for every setting, each through its owner: appearance,
/// interface scale, workspace preferences, the language, the canvas view, the
/// remembered label size, the workspace layout (panels, rail, toolbar, panel
/// widths and docks, folded sections) and the template view size. Printers
/// and the library are not settings and stay.
pub(crate) fn reset_settings() {
    tokens::set_theme(ThemeChoice::System);
    tokens::set_dark_style(DarkStyle::default());
    view_scale::set_scale(view_scale::DEFAULT_SCALE);
    crate::welcome::set_show_at_startup(true);
    crate::set_panels_default(false);
    i18n::set_language(Language::default());
    snap::reset_view();
    crate::forget_remembered_label();
    crate::menu_bar::reset_layout();
    crate::library::size::reset();
}

/// Where the app keeps the user's data, in plain words.
pub(crate) fn data_location() -> &'static str {
    if cfg!(feature = "desktop") {
        "Labels are saved as .reyin.json files, where you choose. Your templates, printer choices and settings are kept in your user data folder on this computer."
    } else {
        "Labels are saved as .reyin.json files. Your templates, printer choices and settings are kept in this browser, on this device."
    }
}

/// The explanation under the theme choices.
pub(crate) fn theme_hint(choice: ThemeChoice) -> &'static str {
    match choice {
        ThemeChoice::System => "System follows your operating system, now and when it changes.",
        ThemeChoice::Light => "Always use the light theme, even when the operating system is dark.",
        ThemeChoice::Dark => "Always use the dark theme. The label canvas stays white paper.",
    }
}

/// Whether the Dark style choice is shown: with the Light theme it changes nothing, so
/// it is hidden instead of confusing the user (the choice is still kept).
pub(crate) fn dark_style_visible(theme: ThemeChoice) -> bool {
    theme != ThemeChoice::Light
}

/// The explanation under the dark style choices. The choice is always kept;
/// with the Light theme it simply waits for dark mode.
pub(crate) fn dark_style_hint(theme: ThemeChoice) -> &'static str {
    match theme {
        ThemeChoice::Light => "Applies in dark mode. The Light theme is on now.",
        ThemeChoice::System => "Applies in dark mode, including when the operating system is dark.",
        ThemeChoice::Dark => "Applies now. The label canvas stays white paper.",
    }
}

/// One theme option. A native radio group gives arrow-key navigation for free.
#[component]
fn ThemeOption(choice: ThemeChoice, current: ThemeChoice) -> Element {
    let selected = choice == current;
    rsx! {
        label {
            class: if selected { "theme-option active" } else { "theme-option" },
            input {
                r#type: "radio",
                name: "theme",
                value: "{choice.key()}",
                checked: selected,
                onchange: move |_| tokens::set_theme(choice),
            }
            span { "{choice.label()}" }
        }
    }
}

/// General: what the app does when it starts. The workspace layout is in Layout.
#[component]
fn GeneralPane(editor: Signal<Editor>) -> Element {
    let remember = crate::REMEMBER_LABEL();
    let remembered = crate::remembered_label_text();
    rsx! {
        CheckField {
            id: "settings-show-welcome",
            label: "Show Welcome at startup",
            checked: crate::welcome::SHOW_AT_STARTUP(),
            on_toggle: move |on: bool| crate::welcome::set_show_at_startup(on),
        }
        CheckField {
            id: "settings-panels-default",
            label: "Open Element Properties and Layers by default",
            checked: crate::panels_default_open(),
            on_toggle: move |on: bool| crate::set_panels_default(on),
            hint: "Open individual panels from the Design toolbar’s Panels menu, or pin them to open at startup.",
        }
        CheckField {
            id: "settings-remember-label",
            label: "Start new labels at the size I last used",
            checked: remember,
            on_toggle: move |on: bool| crate::set_remember_label(on, &editor.read()),
            hint: "The same choice as “Remember these settings” in Label properties. It follows later size changes. A template keeps its own size.",
        }
        if let Some(size) = remembered {
            p { id: "settings-remembered-size", class: "field-hint", role: "status", "Remembered size: {size}" }
        }
    }
}

/// Appearance: theme, dark style and interface scale.
#[component]
fn AppearancePane() -> Element {
    let current = tokens::THEME();
    let dark_style = tokens::DARK_STYLE();
    let scale = view_scale::UI_SCALE();
    let select_options: Vec<(String, String)> = view_scale::SCALES
        .iter()
        .map(|s| (s.to_string(), format!("{s}%")))
        .collect();
    let current_scale = scale.to_string();
    rsx! {
        fieldset { class: "theme-row",
            legend { class: "field-label", "Theme" }
            ThemeOption { choice: ThemeChoice::System, current }
            ThemeOption { choice: ThemeChoice::Light, current }
            ThemeOption { choice: ThemeChoice::Dark, current }
        }
        p { class: "field-hint", "{theme_hint(current)}" }
        if dark_style_visible(current) {
            SelectField {
                id: "settings-dark-style",
                label: "Dark style",
                value: dark_style.key().to_string(),
                options: DarkStyle::ALL
                    .iter()
                    .map(|style| (style.key().to_string(), style.label().to_string()))
                    .collect::<Vec<_>>(),
                on_select: move |value: String| {
                    if let Some(style) = DarkStyle::parse(&value) {
                        tokens::set_dark_style(style);
                    }
                },
                hint: dark_style_hint(current),
            }
        }
        SelectField {
            id: "settings-scale",
            label: "Interface scale",
            value: current_scale,
            options: select_options,
            on_select: move |value: String| {
                if let Ok(scale) = value.parse::<u32>() {
                    view_scale::set_scale(scale);
                }
            },
            hint: "Makes the whole editor bigger or smaller; the label keeps its real size.",
        }
        p { class: "notice", "The label canvas stays white paper in every theme. Your choices are remembered." }
    }
}

/// The name of a grid step in the Editing list.
fn grid_step_label(step: u32) -> String {
    match step {
        0 => "Off".to_string(),
        step => format!("{step} mm"),
    }
}

/// Editing: the canvas view choices that are kept between runs. The View menu
/// and the canvas toolbar change the same state (`canvas::snap`).
#[component]
fn EditingPane() -> Element {
    let view = snap::SNAP();
    rsx! {
        CheckField {
            id: "settings-snap",
            label: "Snap to guides and grid",
            checked: view.enabled,
            on_toggle: move |on: bool| snap::set_snap_enabled(on),
        }
        SelectField {
            id: "settings-grid",
            label: "Grid",
            value: view.grid_mm.to_string(),
            options: snap::GRID_STEPS_MM
                .iter()
                .map(|step| (step.to_string(), grid_step_label(*step)))
                .collect::<Vec<_>>(),
            on_select: move |value: String| {
                // A value outside the list changes nothing.
                if let Ok(step) = value.parse::<u32>()
                    && snap::GRID_STEPS_MM.contains(&step)
                {
                    snap::set_grid_mm(step);
                }
            },
        }
        CheckField {
            id: "settings-rulers",
            label: "Show rulers",
            checked: view.rulers,
            on_toggle: move |on: bool| snap::set_rulers(on),
        }
        p { class: "field-hint", "The View menu and the canvas toolbar change the same choices. They are kept for the next time you open Reyin. “Show guides” is in the View menu and is on again each time Reyin starts." }
    }
}

/// What the Language section says under its list.
const LANGUAGE_NOTE: &str =
    "Reyin is in English for now. More languages will come in a later version.";

/// Language: the list of languages (English only today) and what to expect.
#[component]
fn LanguagePane() -> Element {
    rsx! {
        SelectField {
            id: "settings-language",
            label: "Language",
            value: i18n::LANGUAGE().key().to_string(),
            options: Language::ALL
                .iter()
                .map(|language| (language.key().to_string(), language.label().to_string()))
                .collect::<Vec<_>>(),
            on_select: move |value: String| {
                // A value outside the list changes nothing.
                if let Some(language) = Language::parse(&value) {
                    i18n::set_language(language);
                }
            },
            hint: LANGUAGE_NOTE,
        }
    }
}

/// About: what Help > About reyin opens.
#[component]
fn AboutPane() -> Element {
    rsx! {
        p { "Reyin designs labels and prints them on label printers." }
        if cfg!(all(feature = "wasm-public", not(feature = "native-api"))) {
            p { "{crate::PUBLIC_AUTOMATIONS_NOTICE}" }
        }
        dl { class: "fact-list",
            div { class: "fact",
                dt { "Version" }
                dd { id: "settings-version", {env!("CARGO_PKG_VERSION")} }
            }
        }
        p { class: "field-hint", "{data_location()}" }
    }
}

/// Data: where the data lives, clearing the recent lists and the reset.
/// The confirmation of a clear is in the pane, so the keyboard stays here;
/// the reset question is in the footer (see [`SettingsDialog`]).
#[component]
fn DataPane() -> Element {
    let asking = CLEAR_ASKING();
    rsx! {
        p { class: "field-hint", "{data_location()}" }
        div { class: "settings-action",
            if asking {
                p { id: "settings-clear-question", role: "alert", "{CLEAR_QUESTION}" }
                button {
                    id: "settings-clear-cancel",
                    r#type: "button",
                    // The safe answer takes focus when the question appears.
                    onmounted: move |e| {
                        let button = e.data();
                        spawn(async move {
                            let _ = button.set_focus(true).await;
                        });
                    },
                    onclick: move |_| cancel_clear(),
                    "Cancel"
                }
                button {
                    id: "settings-clear-confirm",
                    class: "primary",
                    r#type: "button",
                    "aria-describedby": "settings-clear-question",
                    onclick: move |_| confirm_clear(),
                    "Clear"
                }
            } else {
                button {
                    id: "settings-clear",
                    r#type: "button",
                    onmounted: move |e| {
                        if std::mem::take(&mut *CLEAR_REFOCUS.write()) {
                            let button = e.data();
                            spawn(async move {
                                let _ = button.set_focus(true).await;
                            });
                        }
                    },
                    onclick: move |_| ask_clear(),
                    "Clear recent templates and files"
                }
                p { class: "field-hint", "Forgets the presets used lately and where a label was last saved. Nothing is deleted." }
            }
            p { id: "settings-clear-status", class: "field-hint", role: "status",
                if CLEAR_DONE() {
                    "{CLEAR_DONE_TEXT}"
                }
            }
        }
        div { class: "settings-action",
            button { id: "settings-reset-data", r#type: "button", onclick: move |_| ask_reset(), "Reset all settings" }
            p { class: "field-hint", "Returns every choice to its default. Printers, templates and labels stay." }
        }
    }
}

/// The dialog itself; mount it once from the shell.
#[component]
pub(crate) fn SettingsDialog(editor: Signal<Editor>) -> Element {
    // The buttons that take focus when the view changes.
    let mut nav_buttons = use_signal(|| vec![None::<Rc<MountedData>>; Section::ALL.len()]);
    let mut back_button = use_signal(|| None::<Rc<MountedData>>);
    // Set when the reset question was answered, so "Reset all settings" takes focus
    // back when it returns (and not when the dialog opens).
    let mut reset_answered = use_signal(|| false);
    // Focus follows the view: the active section's button in the list, or
    // "Back to sections" when the one-column layout hides the list. A hidden
    // button cannot take focus, so in the two-pane layout the list keeps it.
    // The effect reads the mounted buttons, so it runs again once they exist:
    // on open (a deep link in the one-column layout included) focus is set
    // after the buttons are on the page, not before.
    use_effect(move || {
        let section = SETTINGS_SECTION();
        let shown = SECTION_SHOWN();
        let nav = nav_buttons.read()[section.index()].clone();
        let back = back_button.read().clone();
        if !*SETTINGS_OPEN.peek() {
            return;
        }
        spawn(async move {
            if let Some(nav) = nav {
                let _ = nav.set_focus(true).await;
            }
            if shown && let Some(back) = back {
                let _ = back.set_focus(true).await;
            }
        });
    });
    if !SETTINGS_OPEN() {
        return rsx! {};
    }
    let section = SETTINGS_SECTION();
    let asking = RESET_ASKING();
    rsx! {
        Dialog {
            id: "settings-dialog",
            title: "Settings",
            class: "settings-dialog",
            focus_id: section.nav_id(),
            // Escape answers an open question with "no" first; the next one closes.
            on_close: move |_| escape(),
            footer: rsx! {
                if asking {
                    p { id: "settings-reset-question", class: "settings-reset-question", role: "alert", "{RESET_QUESTION}" }
                    button {
                        id: "settings-reset-cancel",
                        r#type: "button",
                        // The safe answer takes focus when the question appears.
                        onmounted: move |e| {
                            let button = e.data();
                            spawn(async move {
                                let _ = button.set_focus(true).await;
                            });
                        },
                        onclick: move |_| {
                            reset_answered.set(true);
                            cancel_reset();
                        },
                        "Cancel"
                    }
                    button {
                        id: "settings-reset-confirm",
                        class: "primary",
                        r#type: "button",
                        "aria-describedby": "settings-reset-question",
                        onclick: move |_| {
                            reset_answered.set(true);
                            confirm_reset();
                        },
                        "Reset"
                    }
                } else {
                    button {
                        id: "settings-reset",
                        r#type: "button",
                        onmounted: move |e| {
                            if *reset_answered.peek() {
                                reset_answered.set(false);
                                let button = e.data();
                                spawn(async move {
                                    let _ = button.set_focus(true).await;
                                });
                            }
                        },
                        onclick: move |_| ask_reset(),
                        "Reset all settings"
                    }
                    p { id: "settings-reset-status", class: "settings-reset-question", role: "status",
                        if RESET_DONE() {
                            "{RESET_DONE_TEXT}"
                        }
                    }
                    button { id: "settings-done", class: "primary", r#type: "button", onclick: move |_| close_settings(), "Done" }
                }
            },
            div {
                class: "settings-layout",
                "data-view": if SECTION_SHOWN() { "section" } else { "list" },
                nav {
                    class: "settings-nav",
                    "aria-label": "Settings sections",
                    onkeydown: move |e| {
                        if let Some(next) = section_for_key(&e.key(), *SETTINGS_SECTION.peek()) {
                            e.prevent_default();
                            *SETTINGS_SECTION.write() = next;
                        }
                    },
                    for item in Section::ALL {
                        button {
                            key: "{item.nav_id()}",
                            id: "{item.nav_id()}",
                            class: "settings-nav-item",
                            r#type: "button",
                            "aria-current": if item == section { "page" },
                            onmounted: move |e| nav_buttons.write()[item.index()] = Some(e.data()),
                            onclick: move |_| show_section(item),
                            "{item.label()}"
                        }
                    }
                }
                section { class: "settings-pane", "aria-labelledby": "settings-pane-title",
                    button {
                        id: "settings-back",
                        class: "settings-back",
                        r#type: "button",
                        onmounted: move |e| back_button.set(Some(e.data())),
                        onclick: move |_| show_section_list(),
                        "Back to sections"
                    }
                    h3 { id: "settings-pane-title", class: "settings-heading", "{section.label()}" }
                    div { class: "settings-controls",
                        match section {
                            Section::General => rsx! { GeneralPane { editor } },
                            Section::Appearance => rsx! { AppearancePane {} },
                            Section::Editing => rsx! { EditingPane {} },
                            Section::Layout => rsx! { crate::settings_layout::LayoutPane {} },
                            Section::Language => rsx! { LanguagePane {} },
                            Section::Printers => rsx! { crate::settings_printers::PrintersPane {} },
                            Section::Data => rsx! { DataPane {} },
                            Section::About => rsx! { AboutPane {} },
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_returns_the_language_the_canvas_view_and_the_remembered_size() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                let editor = Editor::new(crate::test_label_document(40_500, 30_250));
                crate::storage::write_setting("language", "tlh");
                snap::set_snap_enabled(false);
                snap::set_grid_mm(5);
                snap::set_rulers(false);
                snap::set_guides_shown(false);
                crate::set_remember_label(true, &editor);
                assert!(crate::remembered_label_text().is_some());
                reset_settings();
                assert_eq!(i18n::LANGUAGE(), Language::English);
                assert_eq!(
                    crate::storage::read_setting("language").as_deref(),
                    Some("en")
                );
                let view = snap::SNAP();
                assert!(view.enabled);
                assert_eq!(view.grid_mm, 0);
                assert!(view.rulers);
                assert!(!view.guides, "the guides switch is not a setting");
                assert_eq!(
                    crate::storage::read_setting("canvas-view").as_deref(),
                    Some("snap=1;grid=0;rulers=1")
                );
                assert!(!crate::REMEMBER_LABEL());
                assert_eq!(
                    crate::storage::read_setting("label-remember").as_deref(),
                    Some("0")
                );
                assert_eq!(crate::remembered_label_text(), None);
                // The size itself is gone, not only switched off.
                for key in [
                    "label-remember-width",
                    "label-remember-length",
                    "label-remember-dpi",
                ] {
                    assert_eq!(
                        crate::storage::read_setting(key).unwrap_or_default(),
                        "",
                        "{key}"
                    );
                }
                *crate::REMEMBER_LABEL.write() = true;
                assert_eq!(crate::remembered_label(), None);
                *crate::REMEMBER_LABEL.write() = false;
                // A restart starts from the defaults too.
                snap::reload_view_from_storage();
                crate::reload_remember_label_from_settings();
                assert_eq!(snap::SNAP(), snap::SnapSettings::default());
                assert!(!crate::REMEMBER_LABEL());
                crate::storage::write_setting("canvas-view", "");
                for key in [
                    "label-remember-width",
                    "label-remember-length",
                    "label-remember-dpi",
                ] {
                    crate::storage::write_setting(key, "");
                }
            });
            rsx! { span { "reset" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_dark_style_choice_is_hidden_only_with_the_light_theme() {
        assert!(!dark_style_visible(ThemeChoice::Light));
        assert!(dark_style_visible(ThemeChoice::Dark));
        assert!(dark_style_visible(ThemeChoice::System));
    }

    #[test]
    fn every_theme_option_has_a_hint_and_a_stored_key() {
        for choice in [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark] {
            assert!(!theme_hint(choice).is_empty());
            assert!(!choice.key().is_empty());
        }
    }

    #[test]
    fn the_dark_style_hint_says_when_it_applies() {
        for theme in [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark] {
            assert!(dark_style_hint(theme).starts_with("Applies"));
        }
    }

    #[test]
    fn the_dark_style_is_stored_and_read_back() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            tokens::set_dark_style(DarkStyle::Midnight);
            assert_eq!(tokens::DARK_STYLE(), DarkStyle::Midnight);
            assert_eq!(
                crate::storage::read_setting("dark-style").as_deref(),
                Some("midnight")
            );
            reset_settings();
            assert_eq!(tokens::DARK_STYLE(), DarkStyle::Graphite);
            assert_eq!(
                crate::storage::read_setting("dark-style").as_deref(),
                Some("graphite")
            );
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn reset_returns_to_system_theme_and_the_default_scale() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            tokens::set_theme(ThemeChoice::Dark);
            tokens::set_dark_style(DarkStyle::Ink);
            view_scale::set_scale(125);
            reset_settings();
            assert_eq!(tokens::THEME(), ThemeChoice::System);
            assert_eq!(tokens::DARK_STYLE(), DarkStyle::Graphite);
            assert_eq!(view_scale::UI_SCALE(), view_scale::DEFAULT_SCALE);
            rsx! { span { "reset" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_panel_default_starts_collapsed_and_the_choice_survives_a_restart() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Signals need a Dioxus runtime: the whole scenario runs in a mount.
        fn app() -> Element {
            use_hook(|| {
                // The stored default; no key means collapsed.
                crate::storage::write_setting(crate::PANELS_SETTING, "0");
                crate::reload_panels_from_settings();
                assert!(!crate::panels_default_open());
                assert!(!crate::panels_open(), "Design starts canvas-first");
                // The Settings choice opens them and is written at once.
                crate::set_panels_default(true);
                assert!(crate::panels_default_open());
                assert!(crate::panels_open());
                assert_eq!(
                    crate::storage::read_setting(crate::PANELS_SETTING).as_deref(),
                    Some("1")
                );
                // A restart re-reads the stored choice.
                crate::reload_panels_from_settings();
                assert!(crate::panels_default_open());
                assert!(crate::panels_open());
                crate::set_panels_default(false);
                assert!(!crate::panels_default_open());
                assert!(!crate::panels_open());
            });
            rsx! { span { "panels" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn reset_settings_collapses_the_panels_and_clears_the_choice() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                crate::set_panels_default(true);
                assert!(crate::panels_open());
                reset_settings();
                assert!(!crate::panels_default_open());
                assert!(!crate::panels_open(), "Reset all settings collapses them");
                assert!(!crate::shell::ELEMENT_OPEN());
                assert!(!crate::shell::LAYERS_OPEN());
                assert!(!crate::shell::RAIL_OPEN());
                assert_eq!(
                    crate::storage::read_setting(crate::PANELS_SETTING).as_deref(),
                    Some("0")
                );
            });
            rsx! { span { "reset" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_settings_dialog_offers_the_panel_default() {
        fn app() -> Element {
            use_hook(open_settings);
            let editor = test_editor();
            rsx! { SettingsDialog { editor } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("settings-panels-default"), "{html}");
        assert!(html.contains("Open Element Properties and Layers by default"));
    }

    /// A 50 × 30 mm label for the dialog to read.
    fn test_editor() -> Signal<Editor> {
        use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)))
    }

    /// What a test does before the dialog is drawn. Two setups never need to
    /// compare as different: each test mounts once.
    #[derive(Clone, Copy)]
    struct Setup(fn());

    impl PartialEq for Setup {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    /// The dialog as the page would show it after `setup` ran.
    fn rendered(setup: fn()) -> String {
        #[component]
        fn Host(setup: Setup) -> Element {
            use_hook(setup.0);
            let editor = test_editor();
            rsx! { SettingsDialog { editor } }
        }
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut dom = VirtualDom::new_with_props(
            Host,
            HostProps {
                setup: Setup(setup),
            },
        );
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    /// The part of the page that holds the chosen section.
    fn pane(html: &str) -> &str {
        let start = html.find("class=\"settings-pane\"").expect("the pane");
        let end = html.find("dialog-foot").expect("the footer");
        &html[start..end]
    }

    #[test]
    fn the_dialog_is_a_pop_up_with_one_button_per_section() {
        let html = rendered(open_settings);
        assert!(html.contains("<dialog id=\"settings-dialog\""), "{html}");
        assert!(html.contains("class=\"dialog settings-dialog\""), "{html}");
        assert!(html.contains("aria-label=\"Settings sections\""), "{html}");
        for section in Section::ALL {
            assert!(
                html.contains(&format!("id=\"{}\"", section.nav_id())),
                "{section:?}: {html}"
            );
        }
        assert_eq!(html.matches("class=\"settings-nav-item\"").count(), 8);
        assert!(html.contains(">Done</button>"), "{html}");
        assert!(html.contains(">Reset all settings</button>"), "{html}");
    }

    #[test]
    fn settings_opens_on_general_from_the_list_of_sections() {
        let html = rendered(open_settings);
        assert!(html.contains("data-view=\"list\""), "{html}");
        assert!(
            html.contains("id=\"settings-nav-general\" class=\"settings-nav-item\" type=\"button\" aria-current=\"page\""),
            "{html}"
        );
        assert_eq!(html.matches("aria-current").count(), 1, "{html}");
        assert!(pane(&html).contains(">General</h3>"), "{html}");
    }

    #[test]
    fn general_has_the_startup_choices_and_layout_has_the_layout_reset() {
        let html = rendered(|| open_settings_at(Section::General));
        let general = pane(&html);
        assert!(general.contains(">General</h3>"), "{general}");
        assert!(general.contains("Show Welcome at startup"), "{general}");
        assert!(general.contains("settings-show-welcome"), "{general}");
        assert!(general.contains("Open Element Properties and Layers by default"));
        assert!(general.contains("settings-panels-default"), "{general}");
        assert!(
            !general.contains("id=\"settings-reset-layout\""),
            "{general}"
        );
        let html = rendered(|| open_settings_at(Section::Layout));
        let layout = pane(&html);
        assert!(layout.contains(">Layout</h3>"), "{layout}");
        assert!(layout.contains("id=\"settings-reset-layout\""), "{layout}");
        assert!(layout.contains("Reset the workspace layout"), "{layout}");
        assert!(
            !layout.contains("The workspace layout was reset."),
            "{layout}"
        );
        // A checkbox per optional toolbar item and one for compact mode; the
        // core controls have none.
        for item in crate::toolbar_layout::Item::ALL {
            assert!(
                layout.contains(&format!("settings-toolbar-{}", item.id())),
                "{item:?}: {layout}"
            );
        }
        assert!(layout.contains("settings-toolbar-compact"), "{layout}");
        for core in [
            "settings-toolbar-print\"",
            "settings-toolbar-settings",
            "settings-toolbar-paper",
        ] {
            assert!(!layout.contains(core), "{core}");
        }
        // The rail order: move buttons for every tile, and a reset.
        assert!(
            layout.contains("aria-label=\"Move Templates up\""),
            "{layout}"
        );
        assert!(layout.contains("id=\"settings-rail-reset\""), "{layout}");
        assert!(layout.contains("id=\"settings-rail-status\""), "{layout}");
    }

    #[test]
    fn appearance_has_the_theme_the_dark_style_and_the_scale() {
        let html = rendered(|| {
            tokens::set_theme(ThemeChoice::System);
            open_settings_at(Section::Appearance);
        });
        let pane = pane(&html);
        assert!(pane.contains(">Appearance</h3>"), "{pane}");
        assert_eq!(pane.matches("name=\"theme\"").count(), 3, "{pane}");
        assert!(pane.contains("settings-dark-style"), "{pane}");
        assert!(pane.contains("Dark style"), "{pane}");
        assert!(pane.contains("settings-scale"), "{pane}");
        assert!(pane.contains("Interface scale"), "{pane}");
        assert!(
            !pane.contains("Show Welcome at startup"),
            "one section at a time"
        );
    }

    #[test]
    fn about_has_the_version_and_where_the_data_lives() {
        let html = rendered(|| open_settings_at(Section::About));
        let pane = pane(&html);
        assert!(pane.contains(">About</h3>"), "{pane}");
        assert!(pane.contains(env!("CARGO_PKG_VERSION")), "{pane}");
        assert!(pane.contains(data_location()), "{pane}");
        assert!(pane.contains("Reyin designs labels"), "{pane}");
    }

    #[test]
    fn data_offers_clear_and_reset_and_has_no_dead_controls() {
        let html = rendered(|| open_settings_at(Section::Data));
        let pane = pane(&html);
        assert!(pane.contains(">Data</h3>"), "{pane}");
        assert!(
            pane.contains(">Clear recent templates and files</button>"),
            "{pane}"
        );
        assert!(pane.contains(">Reset all settings</button>"), "{pane}");
        // Back to sections, Clear and Reset: no field, no disabled control.
        assert_eq!(pane.matches("<button").count(), 3, "{pane}");
        assert!(!pane.contains("<input"), "{pane}");
        assert!(!pane.contains("<select"), "{pane}");
        assert!(!pane.contains("disabled"), "{pane}");
    }

    /// Whether the checkbox with this field id is drawn ticked.
    fn ticked(pane: &str, id: &str) -> bool {
        let at = pane
            .find(&format!("id=\"{id}-control\""))
            .unwrap_or_else(|| panic!("{id}: {pane}"));
        let end = at + pane[at..].find('>').expect("the end of the input");
        pane[at..end].contains("checked=true")
    }

    #[test]
    fn editing_has_snap_grid_and_rulers_and_shows_the_stored_choices() {
        let html = rendered(|| {
            crate::storage::write_setting("canvas-view", "snap=0;grid=5;rulers=1");
            snap::reload_view_from_storage();
            open_settings_at(Section::Editing);
        });
        let pane = pane(&html);
        assert!(pane.contains(">Editing</h3>"), "{pane}");
        assert!(pane.contains("Snap to guides and grid"), "{pane}");
        assert!(pane.contains("Show rulers"), "{pane}");
        assert!(pane.contains(">Grid</label>"), "{pane}");
        assert_eq!(pane.matches("<option").count(), 3, "{pane}");
        for name in [">Off</option>", ">1 mm</option>", ">5 mm</option>"] {
            assert!(pane.contains(name), "{name}: {pane}");
        }
        assert!(!ticked(pane, "settings-snap"), "{pane}");
        assert!(ticked(pane, "settings-rulers"), "{pane}");
        assert!(pane.contains("value=\"5\" selected=true"), "{pane}");
        assert!(pane.contains("They are kept for the next time you open Reyin."));
        assert!(
            pane.contains(
                "“Show guides” is in the View menu and is on again each time Reyin starts."
            ),
            "{pane}"
        );
        // A corrupt stored value shows the defaults: snap on, grid off, rulers on.
        let html = rendered(|| {
            crate::storage::write_setting("canvas-view", "snap=%00;grid=many;rulers");
            snap::reload_view_from_storage();
            open_settings_at(Section::Editing);
        });
        let pane = self::pane(&html);
        assert!(ticked(pane, "settings-snap"), "{pane}");
        assert!(ticked(pane, "settings-rulers"), "{pane}");
        assert!(pane.contains("value=\"0\" selected=true"), "{pane}");
        let html = rendered(|| {
            crate::storage::write_setting("canvas-view", "");
            snap::reload_view_from_storage();
        });
        assert!(html.is_empty(), "the dialog was left closed");
    }

    #[test]
    fn the_view_menu_and_settings_change_the_same_view_state() {
        #[component]
        fn Probe() -> Element {
            let editor = test_editor();
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| crate::Tab::Design);
            let print_opened = use_signal(|| false);
            use_hook(move || {
                use crate::menu_bar::{Cmd, run_cmd};
                let stored = || crate::storage::read_setting("canvas-view");
                crate::storage::write_setting("canvas-view", "");
                snap::reload_view_from_storage();
                // The menus work once the Welcome is closed.
                *crate::welcome::WELCOME_OPEN.write() = false;
                // The View menu changes what Settings shows, and it is stored.
                run_cmd(Cmd::ToggleSnap, editor, selected, tab, print_opened);
                run_cmd(Cmd::ToggleRulers, editor, selected, tab, print_opened);
                run_cmd(Cmd::ToggleGrid, editor, selected, tab, print_opened);
                let view = snap::SNAP();
                assert!(!view.enabled);
                assert!(!view.rulers);
                assert_eq!(view.grid_mm, 1);
                assert_eq!(stored().as_deref(), Some("snap=0;grid=1;rulers=0"));
                // The Settings setters change what the View menu ticks.
                snap::set_snap_enabled(true);
                snap::set_grid_mm(5);
                let checks = crate::menu_bar::Checks::current();
                assert!(checks.snap);
                assert!(checks.grid);
                assert!(!checks.rulers);
                assert_eq!(stored().as_deref(), Some("snap=1;grid=5;rulers=0"));
                // The canvas toolbar changes the same state, and it is stored.
                crate::palette::apply_view_tool("rulers");
                assert!(crate::menu_bar::Checks::current().rulers);
                assert_eq!(stored().as_deref(), Some("snap=1;grid=5;rulers=1"));
                crate::palette::apply_view_tool("snap");
                crate::palette::apply_view_tool("grid");
                assert_eq!(stored().as_deref(), Some("snap=0;grid=0;rulers=1"));
                // A restart shows what the toolbar chose.
                *snap::SNAP.write() = snap::SnapSettings::default();
                snap::reload_view_from_storage();
                assert!(!snap::SNAP().enabled);
                crate::palette::apply_view_tool("snap");
                crate::palette::apply_view_tool("grid");
                crate::palette::apply_view_tool("grid");
                assert_eq!(stored().as_deref(), Some("snap=1;grid=5;rulers=1"));
                // The View menu steps on from the grid Settings chose.
                run_cmd(Cmd::ToggleGrid, editor, selected, tab, print_opened);
                assert_eq!(snap::SNAP().grid_mm, 0);
                assert_eq!(stored().as_deref(), Some("snap=1;grid=0;rulers=1"));
                open_settings_at(Section::Editing);
            });
            rsx! { SettingsDialog { editor } }
        }
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut dom = VirtualDom::new(Probe);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        let pane = pane(&html);
        assert!(ticked(pane, "settings-snap"), "{pane}");
        assert!(ticked(pane, "settings-rulers"), "{pane}");
        assert!(pane.contains("value=\"0\" selected=true"), "{pane}");
        crate::storage::write_setting("canvas-view", "");
    }

    #[test]
    fn the_label_menu_and_the_settings_checkbox_share_the_remembered_size() {
        #[component]
        fn Probe() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_500, 30_250)));
            use_hook(move || {
                let stored = || crate::storage::read_setting("label-remember");
                // Off: nothing is remembered and no size is shown.
                crate::set_remember_label(false, &editor.read());
                assert!(!crate::REMEMBER_LABEL());
                assert_eq!(stored().as_deref(), Some("0"));
                assert_eq!(crate::remembered_label_text(), None);
                // On (either control calls this setter): the size of the label
                // in the editor is remembered and stored.
                crate::set_remember_label(true, &editor.read());
                assert!(crate::REMEMBER_LABEL());
                assert_eq!(stored().as_deref(), Some("1"));
                let (width, length, _) = crate::remembered_label().expect("a size");
                assert_eq!((width, length), (40.5, Some(30.25)));
                // A restart reads the same choice back.
                *crate::REMEMBER_LABEL.write() = false;
                crate::reload_remember_label_from_settings();
                assert!(crate::REMEMBER_LABEL());
                open_settings_at(Section::General);
            });
            let selected = use_signal(|| None::<usize>);
            rsx! {
                SettingsDialog { editor }
                crate::LabelSettings { editor, selected }
            }
        }
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut dom = VirtualDom::new(Probe);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        let pane = pane(&html);
        assert!(
            pane.contains("Start new labels at the size I last used"),
            "{pane}"
        );
        assert!(ticked(pane, "settings-remember-label"), "{pane}");
        assert!(
            pane.contains("id=\"settings-remembered-size\" class=\"field-hint\" role=\"status\">Remembered size: 40.5 × 30.25 mm"),
            "{pane}"
        );
        // The hint is tied to the checkbox for assistive technology.
        assert!(
            pane.contains("aria-describedby=\"settings-remember-label-hint\""),
            "{pane}"
        );
        assert!(
            pane.contains("in Label properties. It follows later size changes."),
            "{pane}"
        );
        // The Label menu's own checkbox shows the same state.
        assert!(ticked(&html, "label-remember"), "{html}");
        // Turned off again, both are clear and the size line is gone.
        fn off() -> Element {
            let editor = test_editor();
            use_hook(move || {
                crate::set_remember_label(false, &editor.read());
                open_settings_at(Section::General);
            });
            let selected = use_signal(|| None::<usize>);
            rsx! {
                SettingsDialog { editor }
                crate::LabelSettings { editor, selected }
            }
        }
        let mut dom = VirtualDom::new(off);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(!ticked(&html, "settings-remember-label"), "{html}");
        assert!(!ticked(&html, "label-remember"), "{html}");
        assert!(!html.contains("settings-remembered-size"), "{html}");
        for key in [
            "label-remember-width",
            "label-remember-length",
            "label-remember-dpi",
        ] {
            crate::storage::write_setting(key, "");
        }
    }

    #[test]
    fn the_remembered_size_is_said_in_words() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                *crate::REMEMBER_LABEL.write() = true;
                crate::storage::write_setting("label-remember-width", "40.5");
                crate::storage::write_setting("label-remember-length", "30.25");
                crate::storage::write_setting("label-remember-dpi", "300");
                assert_eq!(
                    crate::remembered_label_text().as_deref(),
                    Some("40.5 × 30.25 mm, 300 dpi")
                );
                crate::storage::write_setting("label-remember-length", "");
                crate::storage::write_setting("label-remember-dpi", "");
                assert_eq!(
                    crate::remembered_label_text().as_deref(),
                    Some("40.5 mm wide, continuous roll, resolution follows the printer")
                );
                // A stored size outside the editor's limits is not shown.
                crate::storage::write_setting("label-remember-width", "<b>");
                assert_eq!(crate::remembered_label_text(), None);
                crate::storage::write_setting("label-remember-width", "");
                *crate::REMEMBER_LABEL.write() = false;
            });
            rsx! { span { "size" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn language_has_the_list_with_english_and_says_more_will_come() {
        let html = rendered(|| {
            crate::storage::write_setting("language", "en");
            i18n::reload_language_from_settings();
            open_settings_at(Section::Language);
        });
        let pane = pane(&html);
        assert!(pane.contains(">Language</h3>"), "{pane}");
        assert_eq!(pane.matches("<select").count(), 1, "{pane}");
        assert!(pane.contains("settings-language"), "{pane}");
        assert!(pane.contains(">Language</label>"), "{pane}");
        assert_eq!(pane.matches("<option").count(), 1, "{pane}");
        assert!(pane.contains(">English</option>"), "{pane}");
        assert!(
            pane.contains(
                "Reyin is in English for now. More languages will come in a later version."
            ),
            "{pane}"
        );
        assert!(!pane.contains("disabled"), "{pane}");
    }

    #[test]
    fn language_shows_english_when_the_stored_value_is_unknown() {
        let html = rendered(|| {
            crate::storage::write_setting("language", "not-a-language");
            i18n::reload_language_from_settings();
            assert_eq!(i18n::LANGUAGE(), Language::English);
            open_settings_at(Section::Language);
        });
        let pane = pane(&html);
        assert!(pane.contains(">English</option>"), "{pane}");
        assert!(!pane.contains("not-a-language"), "{pane}");
        // Leave the stored value as a later test expects to find it.
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::storage::write_setting("language", "en");
    }

    #[test]
    fn a_deep_link_opens_printers_with_the_list_or_its_empty_state() {
        let html = rendered(|| {
            // No printer was ever used: the list is empty.
            crate::storage::write_setting(
                "print-printer-settings",
                "{\"version\":2,\"printers\":[]}",
            );
            open_settings_at(Section::Printers);
        });
        assert!(html.contains("data-view=\"section\""), "{html}");
        assert!(
            html.contains("id=\"settings-nav-printers\" class=\"settings-nav-item\" type=\"button\" aria-current=\"page\""),
            "{html}"
        );
        assert_eq!(html.matches("aria-current").count(), 1, "{html}");
        let pane = pane(&html);
        assert!(pane.contains(">Printers</h3>"), "{pane}");
        assert!(
            pane.contains(
                "No printers yet. Choose a printer from Print, and it will be listed here."
            ),
            "{pane}"
        );
        assert!(pane.contains("id=\"settings-printers-go-print\""), "{pane}");
        // In the one-column layout the list is hidden here, so this is the
        // button that takes focus.
        assert!(pane.contains("id=\"settings-back\""), "{pane}");
        assert!(pane.contains("Back to sections"), "{pane}");
    }

    #[test]
    fn settings_reopens_on_the_last_section_of_the_session() {
        let html = rendered(|| {
            open_settings_at(Section::About);
            close_settings();
            open_settings();
        });
        assert!(pane(&html).contains(">About</h3>"), "{html}");
        assert!(
            html.contains("data-view=\"list\""),
            "the narrow layout starts from the list"
        );
        let html = rendered(|| {
            open_settings_at(Section::About);
            show_section_list();
            show_section(Section::Data);
        });
        assert!(pane(&html).contains(">Data</h3>"), "{html}");
        assert!(html.contains("data-view=\"section\""), "{html}");
    }

    #[test]
    fn the_arrow_keys_move_through_the_sections_and_wrap() {
        assert_eq!(
            section_for_key(&Key::ArrowDown, Section::General),
            Some(Section::Appearance)
        );
        assert_eq!(
            section_for_key(&Key::ArrowUp, Section::Appearance),
            Some(Section::General)
        );
        assert_eq!(
            section_for_key(&Key::ArrowDown, Section::About),
            Some(Section::General)
        );
        assert_eq!(
            section_for_key(&Key::ArrowUp, Section::General),
            Some(Section::About)
        );
        assert_eq!(
            section_for_key(&Key::Home, Section::Data),
            Some(Section::General)
        );
        assert_eq!(
            section_for_key(&Key::End, Section::Data),
            Some(Section::About)
        );
        assert_eq!(section_for_key(&Key::Enter, Section::Data), None);
        assert_eq!(section_for_key(&Key::Tab, Section::Data), None);
        // Every section is reached, each with its own button id.
        let mut seen = vec![Section::General];
        while seen.len() < Section::ALL.len() {
            seen.push(seen[seen.len() - 1].step(1));
        }
        assert_eq!(seen, Section::ALL);
        let mut ids: Vec<_> = Section::ALL.iter().map(|s| s.nav_id()).collect();
        ids.dedup();
        assert_eq!(ids.len(), Section::ALL.len());
    }

    #[test]
    fn reset_settings_asks_first_and_resets_only_after_the_answer() {
        // Asked: the question and its two answers are shown, nothing has changed.
        let html = rendered(|| {
            tokens::set_theme(ThemeChoice::Dark);
            view_scale::set_scale(125);
            open_settings();
            ask_reset();
            assert_eq!(tokens::THEME(), ThemeChoice::Dark);
            assert_eq!(view_scale::UI_SCALE(), 125);
        });
        assert!(
            html.contains("Reset all settings to their defaults? This changes every choice in General, Appearance, Editing, Layout and Language. Printers, templates and labels stay as they are."),
            "{html}"
        );
        assert!(!html.contains(RESET_DONE_TEXT), "{html}");
        assert!(html.contains("id=\"settings-reset-confirm\""), "{html}");
        assert!(html.contains("id=\"settings-reset-cancel\""), "{html}");
        assert!(!html.contains(">Reset all settings</button>"), "{html}");
        assert!(!html.contains(">Done</button>"), "{html}");
        // Cancel: still nothing changed, and the usual buttons are back.
        let html = rendered(|| {
            tokens::set_theme(ThemeChoice::Dark);
            view_scale::set_scale(125);
            open_settings();
            ask_reset();
            cancel_reset();
            assert_eq!(tokens::THEME(), ThemeChoice::Dark);
            assert_eq!(view_scale::UI_SCALE(), 125);
        });
        assert!(!html.contains(RESET_QUESTION), "{html}");
        assert!(!html.contains(RESET_DONE_TEXT), "nothing was reset: {html}");
        assert!(html.contains(">Reset all settings</button>"), "{html}");
        // Reset: the defaults are back.
        let html = rendered(|| {
            tokens::set_theme(ThemeChoice::Dark);
            view_scale::set_scale(125);
            open_settings();
            ask_reset();
            confirm_reset();
            assert_eq!(tokens::THEME(), ThemeChoice::System);
            assert_eq!(view_scale::UI_SCALE(), view_scale::DEFAULT_SCALE);
        });
        assert!(!html.contains(RESET_QUESTION), "{html}");
        assert!(html.contains(">Done</button>"), "{html}");
        assert!(
            html.contains("role=\"status\">Settings were reset to their defaults.</p>"),
            "{html}"
        );
        // The line lasts until the dialog closes.
        let html = rendered(|| {
            open_settings();
            ask_reset();
            confirm_reset();
            close_settings();
            open_settings();
        });
        assert!(!html.contains(RESET_DONE_TEXT), "{html}");
        assert!(html.contains("id=\"settings-reset-status\""), "{html}");
    }

    /// Every setting key the sources name (`const ..SETTING..: &str = "key"`), so a new
    /// key cannot be added without this test asking where it is reset. Retired keys
    /// (cleared once at startup) are left out. Only constants named `*SETTING*` count:
    /// other string constants (an attribute name such as `data-theme`) are not keys.
    /// The legacy `inspector` key (read only, `shell::panel_pinned_in_storage`) is
    /// never written any more, so it needs no reset.
    fn named_setting_keys() -> Vec<String> {
        fn walk(dir: &std::path::Path, keys: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).expect("read the sources").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, keys);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).expect("read a source");
                    for line in text.lines() {
                        let line = line.trim_start().trim_start_matches("pub(crate) ");
                        let Some(rest) = line.strip_prefix("const ") else {
                            continue;
                        };
                        let Some((name, value)) = rest.split_once(": &str = \"") else {
                            continue;
                        };
                        if name.contains("SETTING") && !name.starts_with("RETIRED") {
                            keys.push(value.trim_end_matches("\";").to_string());
                        }
                    }
                }
            }
        }
        let mut keys = Vec::new();
        walk(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut keys,
        );
        // Keys that are not named by a constant.
        keys.extend(crate::panel_dock::Panel::ALL.map(|p| p.id().to_string()));
        keys.extend(crate::panel_resize::Side::ALL.map(|s| s.setting().to_string()));
        keys.sort();
        keys.dedup();
        keys
    }

    /// The printers are not settings: Reset all settings and Clear never touch them.
    const PRINTER_KEYS: [&str; 4] = [
        "print-last-printer",
        "print-printer-settings",
        "print-printer-settings.bak",
        "print-printer-settings.bak-seen",
    ];

    /// Cleared by Settings > Data, not by Reset all settings.
    const RECENT_KEYS: [&str; 3] = ["recent-presets", "last-label-path", "last-label-dir"];

    #[test]
    fn reset_all_returns_every_setting_to_its_default_and_keeps_printers_and_library() {
        // What a reset stores where it writes a value and not an empty text.
        fn default_text(key: &str) -> String {
            match key {
                "theme" => ThemeChoice::System.key().into(),
                "dark-style" => DarkStyle::default().key().into(),
                "ui-scale" => view_scale::DEFAULT_SCALE.to_string(),
                "language" => Language::default().key().into(),
                "welcome-startup" => "1".into(),
                "canvas-view" => "snap=1;grid=0;rulers=1".into(),
                "design-bottom-dock-columns" => "2".into(),
                "label-remember" | "design-panels-open" | "element-properties" | "layers-card" => {
                    "0".into()
                }
                _ => String::new(),
            }
        }
        fn seed_and_reset() {
            let keys = named_setting_keys();
            for key in &keys {
                crate::storage::write_setting(key, "x");
            }
            let mut library = reyin_editor_core::store::UserLibrary::new();
            library
                .save_preset(
                    "Kept",
                    "",
                    crate::test_label_document(40_000, 30_000),
                    Default::default(),
                )
                .expect("a preset");
            crate::storage::save_library(&library).expect("save the library");
            reset_settings();
            for key in &keys {
                let stored = crate::storage::read_setting(key).unwrap_or_default();
                if PRINTER_KEYS.contains(&key.as_str()) || RECENT_KEYS.contains(&key.as_str()) {
                    assert_eq!(stored, "x", "{key} is not a setting: Reset all leaves it");
                } else {
                    assert_eq!(stored, default_text(key), "{key} is back to its default");
                }
            }
            assert_eq!(
                crate::storage::load_library().0.presets.len(),
                1,
                "the library stays"
            );
            // Nothing is left that this test did not know about.
            for key in PRINTER_KEYS.iter().chain(&RECENT_KEYS) {
                assert!(
                    keys.iter().any(|k| k == key),
                    "{key} is named in the sources"
                );
            }
            // The live values are back too, not only the stored ones.
            assert_eq!(tokens::THEME(), ThemeChoice::System);
            assert!(!crate::panels_open());
            assert_eq!(
                crate::panel_resize::width(crate::panel_resize::Side::Left),
                crate::panel_resize::Side::Left.default_width()
            );
            assert_eq!(
                crate::library::size::PREVIEW_SIZE(),
                crate::library::size::PreviewSize::DEFAULT
            );
            // Clear takes the recent lists and nothing else.
            confirm_clear();
            for key in RECENT_KEYS {
                if key != "last-label-dir" || cfg!(feature = "desktop") {
                    assert_eq!(crate::storage::read_setting(key), None, "{key} is cleared");
                }
            }
            assert!(crate::recent::RECENT().is_empty());
            for key in PRINTER_KEYS {
                assert_eq!(
                    crate::storage::read_setting(key).as_deref(),
                    Some("x"),
                    "{key}"
                );
            }
            assert_eq!(
                crate::storage::load_library().0.presets.len(),
                1,
                "the library stays"
            );
            for key in &keys {
                crate::storage::write_setting(key, "");
            }
        }
        let _ = rendered(seed_and_reset);
    }

    #[test]
    fn clear_recent_asks_first_and_says_when_done() {
        let html = rendered(|| {
            crate::recent::remember("builtin:wifi");
            open_settings_at(Section::Data);
            ask_clear();
            assert!(!crate::recent::RECENT().is_empty(), "asking clears nothing");
        });
        assert!(html.contains(CLEAR_QUESTION), "{html}");
        assert!(html.contains("id=\"settings-clear-cancel\""), "{html}");
        assert!(html.contains("id=\"settings-clear-confirm\""), "{html}");
        let html = rendered(|| {
            crate::recent::remember("builtin:wifi");
            open_settings_at(Section::Data);
            ask_clear();
            cancel_clear();
            assert!(!crate::recent::RECENT().is_empty(), "no clears nothing");
        });
        assert!(!html.contains(CLEAR_QUESTION), "{html}");
        let html = rendered(|| {
            crate::recent::remember("builtin:wifi");
            open_settings_at(Section::Data);
            ask_clear();
            confirm_clear();
            assert!(crate::recent::RECENT().is_empty());
        });
        assert!(!html.contains(CLEAR_QUESTION), "{html}");
        assert!(html.contains(CLEAR_DONE_TEXT), "{html}");
        crate::storage::write_setting("recent-presets", "");
    }

    #[test]
    fn an_answered_clear_question_asks_for_the_focus_back() {
        let _ = rendered(|| {
            open_settings_at(Section::Data);
            assert!(!*CLEAR_REFOCUS.peek(), "not when the pane opens");
            ask_clear();
            assert!(!*CLEAR_REFOCUS.peek(), "not while asking");
            cancel_clear();
            assert!(*CLEAR_REFOCUS.peek(), "after Cancel");
            *CLEAR_REFOCUS.write() = false;
            ask_clear();
            confirm_clear();
            assert!(*CLEAR_REFOCUS.peek(), "after Clear");
            close_settings();
            assert!(!*CLEAR_REFOCUS.peek());
        });
    }

    #[test]
    fn escape_answers_an_open_question_before_it_closes_the_dialog() {
        let _ = rendered(|| {
            open_settings();
            ask_reset();
            escape();
            assert!(
                SETTINGS_OPEN() && !RESET_ASKING(),
                "the reset question went first"
            );
            ask_clear();
            escape();
            assert!(
                SETTINGS_OPEN() && !CLEAR_ASKING(),
                "then the clear question"
            );
            escape();
            assert!(!SETTINGS_OPEN(), "then the dialog");
        });
    }

    /// Back inside a section of Settings on a phone goes to the list of sections, as the dialog's
    /// own "Back to sections" does, and only a second press closes the dialog. Where both panes
    /// show at once (a wide window) there is no list to go back to, so one press closes it.
    #[test]
    fn back_goes_up_one_step_inside_settings_on_a_phone_only() {
        let _ = rendered(|| {
            crate::layout::set_viewport_for_test(390.0);
            open_settings_at(Section::Printers);
            back();
            assert!(SETTINGS_OPEN() && !SECTION_SHOWN(), "the list of sections");
            back();
            assert!(!SETTINGS_OPEN(), "then the dialog");

            // An open question is answered first, whatever else is showing.
            open_settings_at(Section::General);
            ask_reset();
            back();
            assert!(SETTINGS_OPEN() && SECTION_SHOWN() && !RESET_ASKING());
            back();
            assert!(SETTINGS_OPEN() && !SECTION_SHOWN());
            close_settings();

            crate::layout::set_viewport_for_test(1440.0);
            open_settings_at(Section::Printers);
            back();
            assert!(!SETTINGS_OPEN(), "both panes show: Back closes");
        });
    }

    #[test]
    fn closing_settings_drops_an_unanswered_reset_question() {
        let html = rendered(|| {
            open_settings();
            ask_reset();
            close_settings();
            open_settings();
        });
        assert!(!html.contains(RESET_QUESTION), "{html}");
    }

    #[test]
    fn the_dialog_mounts_when_open() {
        fn app() -> Element {
            use_hook(open_settings);
            let editor = test_editor();
            rsx! { SettingsDialog { editor } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
