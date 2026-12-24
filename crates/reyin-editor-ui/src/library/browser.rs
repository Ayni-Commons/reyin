//! The full library browser (S-04): a modal with search, topic chips, a printer
//! filter, a result list, a detail pane with a real label preview and Use.
//! Applying a preset is one undoable replace_document; a confirmation appears
//! only when the label has unsaved edits. The Dialog primitive supplies the
//! native focus trap and returns focus to the Browse trigger on close.

use super::display::{self, fit_badge};
use super::mine;
use super::presets::{self, all, fit_text, fits, matching, topics_text};
use super::thumb::PresetThumb;
use crate::ui::dialog::Dialog;
use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_editor_core::library::{self, Preset, PrinterLimits};
use reyin_editor_core::store::UserLibrary;
use reyin_editor_core::topics::Topic;

/// What a Use activation does. While a replacement confirmation is open, only
/// its Save first / Replace / Cancel buttons may act: a second Use (footer or
/// Enter) is ignored, so it can never bypass the question about unsaved work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UseStep {
    Apply,
    Ask,
    Ignore,
}

/// The decision for the footer and Enter: confirm-open wins over everything.
pub(crate) fn use_step(confirm_open: bool, unsaved: bool) -> UseStep {
    if confirm_open {
        UseStep::Ignore
    } else if unsaved {
        UseStep::Ask
    } else {
        UseStep::Apply
    }
}

/// A stable, DOM-safe id for one result option.
pub(crate) fn option_dom_id(preset_id: &str) -> String {
    let safe: String = preset_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("browse-option-{safe}")
}

/// The next result index for an arrow/Home/End key (wrapping), or None.
pub(crate) fn next_result_index(current: usize, len: usize, key: &str) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let current = current.min(len - 1);
    match key {
        "ArrowDown" | "ArrowRight" => Some((current + 1) % len),
        "ArrowUp" | "ArrowLeft" => Some((current + len - 1) % len),
        "Home" => Some(0),
        "End" => Some(len - 1),
        _ => None,
    }
}

/// The activation decision for the current editor state. This reads the
/// unsaved flag into a plain value before the caller matches on it: keeping a
/// read guard in a match scrutinee would deadlock/panic when an Apply arm then
/// writes the editor (the two-visit failure).
pub(crate) fn activation_step(editor: Signal<Editor>, confirm_open: bool) -> UseStep {
    let unsaved = crate::file_bar::is_unsaved(&editor.read());
    use_step(confirm_open, unsaved)
}

/// Which empty state the list should show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EmptyKind {
    None,
    Library,
    NoPrinterFit,
    NoMatch,
}

/// Whether opening the browser for one template must drop the printer filter: only
/// when that filter would hide it (the template does not fit the chosen printer).
/// `presets` is the whole library, built-in and the user's own.
pub(crate) fn prefer_clears_printer_filter(
    template_id: &str,
    printer_filter_id: &str,
    printers: &[PrinterLimits],
    presets: &[Preset],
) -> bool {
    if printer_filter_id.is_empty() {
        return false;
    }
    let Some(printer) = printers.iter().find(|p| p.id == printer_filter_id) else {
        return false;
    };
    presets
        .iter()
        .find(|p| p.id == template_id)
        .is_some_and(|preset| !fits(Some(printer), preset))
}

/// The empty-state decision: library-empty wins, then the printer-fit case,
/// then the plain no-match case.
pub(crate) fn empty_kind(shown_empty: bool, all_empty: bool, printer_selected: bool) -> EmptyKind {
    if !shown_empty {
        EmptyKind::None
    } else if all_empty {
        EmptyKind::Library
    } else if printer_selected {
        EmptyKind::NoPrinterFit
    } else {
        EmptyKind::NoMatch
    }
}

/// Whether the damaged-library banner is visible.
pub(crate) fn damage_visible(problem: Option<&String>, acknowledged: bool) -> bool {
    problem.is_some() && !acknowledged
}

fn focus_confirm() {
    let _ = document::eval(
        "setTimeout(() => document.getElementById('preset-confirm-save')?.focus(), 0)",
    );
}

/// Apply the chosen preset now (one undoable edit, toast with Undo) and close
/// the browser; the shell then hands the screen to Design.
fn apply_now(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    preset: Preset,
    on_use: Option<EventHandler<()>>,
    mut note: Signal<String>,
) {
    match presets::apply_with_undo(editor, selected, &preset, on_use) {
        Ok(_name) => *crate::library_panel::BROWSE_OPEN.write() = false,
        Err(e) => note.set(format!(
            "That template could not be applied. The current label is unchanged. ({e})"
        )),
    }
}

/// Save the current label first, then apply the preset (the S-17 Save first
/// path). Desktop saves a file. On the web the download has to be handed over
/// first: the confirmation stays open until the link really was clicked, so an
/// interrupted save never loses the unsaved work.
fn save_then_apply(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    preset: Preset,
    on_use: Option<EventHandler<()>>,
    note: Signal<String>,
) {
    spawn(async move {
        if crate::file_bar::save_before_template(editor, note, focus_confirm).await {
            apply_now(editor, selected, preset, on_use, note);
        }
    });
}

/// The browser dialog. Mounted once by the app's DialogHost; it renders nothing
/// while BROWSE_OPEN is false.
#[component]
pub fn BrowseDialog(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    library: Signal<(UserLibrary, Option<String>)>,
    #[props(default)] on_use: Option<EventHandler<()>>,
) -> Element {
    // Every hook runs in the same order whether the dialog is open or closed;
    // only the returned tree is empty while it is closed.
    let open = crate::library_panel::BROWSE_OPEN();
    let builtin = use_hook(presets::builtin);
    let printers = use_hook(library::printers);
    let mut query = use_signal(String::new);
    let mut printer_id = use_signal(String::new);
    let mut topic = use_signal(|| None::<Topic>);
    let mut selection = use_signal(|| None::<String>);
    let mut confirm = use_signal(|| None::<String>);
    let note = use_signal(String::new);
    let mut delete_confirm = use_signal(|| None::<String>);
    let mut damage_ack = use_signal(|| false);

    // Every open starts with no pending question, so a stale confirmation from
    // the previous visit can never disable or bypass this one. The focus effect
    // then moves to the search field; the Dialog title took focus first (F-03).
    let printers_fx = printers.clone();
    let builtin_fx = builtin.clone();
    use_effect(move || {
        if !crate::library_panel::BROWSE_OPEN() {
            confirm.set(None);
            return;
        }
        confirm.set(None);
        // A tile click asks for one template: clear the filters that could hide
        // it and select it so its preview is the first thing shown.
        if let Some(id) = crate::library_panel::BROWSE_PREFER.write().take() {
            query.set(String::new());
            topic.set(None);
            // Keep the user's printer filter unless it would hide this template.
            if prefer_clears_printer_filter(
                &id,
                &printer_id.peek(),
                &printers_fx,
                &all(&library.peek().0.presets, &builtin_fx),
            ) {
                printer_id.set(String::new());
            }
            selection.set(Some(id.clone()));
            let dom_id = option_dom_id(&id);
            let _ = document::eval(&format!(
                "setTimeout(() => document.getElementById('{dom_id}')?.scrollIntoView({{block:'nearest'}}), 60)"
            ));
        } else {
            // An earlier visit's word is not this visit's: typing again would add to it.
            query.set(String::new());
            selection.set(None);
        }
        let _ = document::eval(
            "setTimeout(() => document.getElementById('library-browse-search')?.focus(), 0)",
        );
    });

    if !open {
        return rsx! {};
    }
    let lib = library.read();
    let load_problem = lib.1.clone();
    let user = lib.0.presets.clone();
    drop(lib);

    let all_list: Vec<Preset> = all(&user, &builtin);
    let printer: Option<PrinterLimits> = {
        let id = printer_id();
        printers.iter().find(|p| p.id == id).cloned()
    };
    let matched_refs = matching(&all_list, printer.as_ref(), &query());
    let (counts, calibration_counts) = display::chip_counts(&matched_refs);
    let mut shown: Vec<Preset> = matched_refs
        .iter()
        .copied()
        .filter(|p| topic().is_none_or(|t| display::in_chip(p, t)))
        .cloned()
        .collect();
    // When a printer was auto-detected and no explicit filter is active, bring
    // the sizes closest to its width to the top (an explicit printer filter
    // still wins when the user picks one).
    if let Some(detected) = crate::printer_detect::DETECTED_PRINTER()
        && printer.is_none()
        && topic().is_none()
        && query().trim().is_empty()
    {
        shown.sort_by_key(|preset| (preset.width().0 - detected.width_um).unsigned_abs());
    }
    // Calibration fixtures always come after the templates.
    display::calibration_last(&mut shown);
    let detected_printer = crate::printer_detect::DETECTED_PRINTER();
    let badge_printer =
        display::effective_printer(printer.as_ref(), detected_printer.as_ref(), &printers);
    let printer_choices = display::printer_options(&printers);
    let hidden_by_filter = all_list.len() - matched_refs.len();
    // A template asked for by a tile click is the active one on the very first draw,
    // before the open effect has stored it in `selection`.
    let chosen = crate::library_panel::BROWSE_PREFER
        .peek()
        .clone()
        .or(selection());
    let active: Option<Preset> = chosen
        .as_ref()
        .and_then(|id| shown.iter().find(|p| &p.id == id).cloned())
        .or_else(|| shown.first().cloned());
    let active_id = active.as_ref().map(|p| p.id.clone());
    let fit_count = all_list
        .iter()
        .filter(|p| fits(printer.as_ref(), p))
        .count();
    // Whether Remove would throw away the only saved copy of the label being
    // edited: then it asks first, like the Templates surface does.
    let only_copy = {
        let ed = editor.read();
        let unsaved = crate::file_bar::is_unsaved(&ed);
        active.as_ref().is_some_and(|preset| {
            mine::removal_needs_confirm(preset, &ed, mine::STARTED_FROM().as_deref(), unsaved)
        })
    };
    let chosen_topic = topic();
    let empty = empty_kind(shown.is_empty(), all_list.is_empty(), printer.is_some());
    let damaged = damage_visible(load_problem.as_ref(), damage_ack());
    let active_option = active_id.as_deref().map(option_dom_id).unwrap_or_default();

    let close = move |_| *crate::library_panel::BROWSE_OPEN.write() = false;
    let editor_save = editor;
    let selected_save = selected;
    let note_save = note;
    let editor_detail = editor;
    let selected_detail = selected;
    let note_detail = note;
    let on_use_detail = on_use;

    // Search and topic keys: arrows move the highlight, Enter uses it; typing
    // never applies a preset by accident from the save-name field.
    let shown_ids: Vec<String> = shown.iter().map(|p| p.id.clone()).collect();
    let shown_ids_for_home = shown_ids.clone();
    let shown_for_keys: Vec<Preset> = shown.clone();
    let mut selection_keys = selection;
    let mut confirm_keys = confirm;
    let editor_keys = editor;
    let selected_keys = selected;
    let on_use_keys = on_use;
    let key_note = note;
    let mut move_selection = move |delta: i32| {
        if shown_ids.is_empty() {
            return;
        }
        let current = selection_keys()
            .and_then(|id| shown_ids.iter().position(|shown_id| *shown_id == id))
            .unwrap_or(0) as i32;
        let next = (current + delta).rem_euclid(shown_ids.len() as i32) as usize;
        selection_keys.set(Some(shown_ids[next].clone()));
        confirm_keys.set(None);
    };
    let left_out = crate::file_bar::not_kept_sentence(&editor.read());

    rsx! {
        Dialog {
            id: "library-browse",
            title: "Templates",
            on_close: close,
            class: "library-browser",
            // One Use action lives in the detail pane, right under the preview.
            // A second copy in the footer would be a second way to apply the
            // same preset and a bypass risk for the confirmation; the footer
            // keeps Close only.
            footer: rsx! {
                button { class: "text-button", r#type: "button", onclick: move |_| *crate::library_panel::BROWSE_OPEN.write() = false, "Close" }
            },
            div { class: "browse-body", "data-testid": "template-gallery",
                div { class: "browse-main",
                    if damaged {
                        if let Some(problem) = load_problem.clone() {
                        div { class: "status bad", role: "status",
                            span { "{problem}" }
                            button {
                                class: "small",
                                r#type: "button",
                                onclick: move |_| damage_ack.set(true),
                                "Continue with built-ins"
                            }
                        }
                        }
                    }
                    div { class: "browse-find",
                        input {
                            id: "library-browse-search",
                            "data-testid": "template-search",
                            r#type: "search",
                            role: "combobox",
                            "aria-label": "Search templates",
                            "aria-autocomplete": "list",
                            "aria-expanded": "true",
                            "aria-controls": "library-browse-results",
                            "aria-activedescendant": if active_option.is_empty() { None } else { Some(active_option.clone()) },
                            placeholder: SEARCH_PLACEHOLDER,
                            value: "{query}",
                            oninput: move |e| { query.set(e.value()); selection.set(None); confirm.set(None); },
                            onkeydown: move |e| match e.key() {
                                Key::ArrowDown => { e.prevent_default(); move_selection(1); }
                                Key::ArrowUp => { e.prevent_default(); move_selection(-1); }
                                Key::Home => {
                                    e.prevent_default();
                                    if let Some(i) = next_result_index(0, shown_ids_for_home.len(), "Home") {
                                        selection_keys.set(Some(shown_ids_for_home[i].clone()));
                                        confirm_keys.set(None);
                                    }
                                }
                                Key::End => {
                                    e.prevent_default();
                                    if let Some(i) = next_result_index(0, shown_ids_for_home.len(), "End") {
                                        selection_keys.set(Some(shown_ids_for_home[i].clone()));
                                        confirm_keys.set(None);
                                    }
                                }
                                Key::Enter => {
                                    e.prevent_default();
                                    if let Some(preset) = selection_keys()
                                        .and_then(|id| shown_for_keys.iter().find(|p| p.id == id).cloned())
                                        .or_else(|| shown_for_keys.first().cloned())
                                    {
                                        match activation_step(editor_keys, confirm_keys().is_some()) {
                                            UseStep::Apply => apply_now(editor_keys, selected_keys, preset, on_use_keys, key_note),
                                            UseStep::Ask => {
                                                confirm_keys.set(Some(preset.id.clone()));
                                                focus_confirm();
                                            }
                                            UseStep::Ignore => {}
                                        }
                                    }
                                }
                                _ => {}
                            },
                        }
                        select {
                            class: "printer-filter",
                            "aria-label": "Show what this printer can print",
                            onchange: move |e| { printer_id.set(e.value()); selection.set(None); },
                            option { value: "", selected: printer_id().is_empty(), "Any printer" }
                            for (id, shown_name) in printer_choices.iter().cloned() {
                                option {
                                    key: "{id}",
                                    value: "{id}",
                                    selected: printer_id() == id,
                                    "{shown_name}"
                                }
                            }
                        }
                        // Saving the label as a template is one path
                        // (the dialog), reachable whatever the search or topic.
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: move |_| mine::open_save_template(),
                            "Save as template…"
                        }
                    }
                    div { class: "chips", role: "group", "aria-label": "Show templates by topic",
                        button {
                            class: if chosen_topic.is_none() { "chip active" } else { "chip" },
                            "aria-pressed": "{chosen_topic.is_none()}",
                            onclick: move |_| { topic.set(None); selection.set(None); },
                            "All "
                            small { "{matched_refs.len()}" }
                        }
                        for (t, n) in counts.iter().copied() {
                            button {
                                key: "{t.label()}",
                                class: if chosen_topic == Some(t) { "chip active" } else { "chip" },
                                "aria-pressed": "{chosen_topic == Some(t)}",
                                onclick: move |_| { topic.set(Some(t)); selection.set(None); },
                                "{t.label()} "
                                small { "{n}" }
                            }
                        }
                    }
                    if !calibration_counts.is_empty() {
                        div { class: "chips calibration", role: "group", "aria-label": "Calibration",
                            span { class: "chips-label", "Calibration" }
                            for (t, n) in calibration_counts.iter().copied() {
                                button {
                                    key: "{t.label()}",
                                    class: if chosen_topic == Some(t) { "chip active" } else { "chip" },
                                    r#type: "button",
                                    "aria-pressed": "{chosen_topic == Some(t)}",
                                    onclick: move |_| { topic.set(Some(t)); selection.set(None); },
                                    "{t.label()} "
                                    small { "{n}" }
                                }
                            }
                        }
                    }
                    if crate::file_bar::is_unsaved(&editor.read()) {
                        p { class: "hint", "Using a template will ask before it replaces your unsaved edits." }
                    }
                    if let Some(printer) = printer.clone() {
                        p { class: "hint", "{fit_count} of {all_list.len()} templates fit {display::printer_display_name(&printer.name)}." }
                    }
                    p {
                        id: "library-browse-announce",
                        class: "sr-only",
                        role: "status",
                        "aria-live": "polite",
                        if let Some(preset) = active.clone() {
                            "{preset.name}, {preset.size_text()}, {presets::source_label(preset.source)}. {shown.len()} results."
                        } else {
                            "No preset selected."
                        }
                    }
                    if empty != EmptyKind::None {
                        div { class: "browse-empty",
                            if empty == EmptyKind::Library {
                                strong { "The library is empty." }
                                p { class: "hint", "Built-in templates are still available after a reload." }
                            } else if empty == EmptyKind::NoPrinterFit {
                                if let Some(printer) = printer.clone() {
                                    strong { "0 fit {display::printer_display_name(&printer.name)}." }
                                    p { class: "hint", "Turn the printer filter off to see the other templates." }
                                    button {
                                        class: "small",
                                        r#type: "button",
                                        onclick: move |_| { printer_id.set(String::new()); selection.set(None); },
                                        "Show any printer"
                                    }
                                }
                            } else {
                                strong { "No templates match." }
                                p { class: "hint", "Clear the filters to see the whole library." }
                                button {
                                    class: "small",
                                    r#type: "button",
                                    onclick: move |_| { query.set(String::new()); topic.set(None); printer_id.set(String::new()); selection.set(None); },
                                    "Clear filters"
                                }
                            }
                        }
                    } else {
                        ul {
                            id: "library-browse-results",
                            class: "browse-results",
                            role: "listbox",
                            "aria-label": "Templates",
                            for preset in shown.iter().cloned() {
                                li {
                                    key: "{preset.id}",
                                    id: "{option_dom_id(&preset.id)}",
                                    class: if active_id.as_deref() == Some(preset.id.as_str()) { "browse-result active" } else { "browse-result" },
                                    role: "option",
                                    tabindex: "-1",
                                    "aria-selected": "{active_id.as_deref() == Some(preset.id.as_str())}",
                                    onclick: {
                                        let id = preset.id.clone();
                                        move |_| {
                                            selection.set(Some(id.clone()));
                                            confirm.set(None);
                                            delete_confirm.set(None);
                                        }
                                    },
                                    span { class: "name", "{preset.name}" }
                                    span { class: "meta", "{preset.size_text()} · {presets::source_label(preset.source)}" }
                                    if let Some(badge) = fit_badge(badge_printer.as_ref(), &preset) {
                                        span { class: "{badge.class()}", "{badge.text()}" }
                                    }
                                }
                            }
                        }
                        if hidden_by_filter > 0 {
                            p { class: "hint", "{hidden_by_filter} hidden by the search or printer filter." }
                        }
                    }
                }
                section { class: "browse-detail", "aria-label": "Template detail",
                    if let Some(preset) = active.clone() {
                        h3 { "{preset.name}" }
                        p { class: "hint", "{preset.size_text()} · {presets::source_label(preset.source)}" }
                        PresetThumb { preset: preset.clone(), class: "detail-thumb" }
                        if let Some(badge) = fit_badge(badge_printer.as_ref(), &preset) {
                            span { class: "{badge.class()}", "{badge.text()}" }
                        }
                        p { "{preset.description}" }
                        dl { class: "detail-facts",
                            div { dt { "Topics" } dd { "{topics_text(&preset)}" } }
                            div { dt { "Printer fit" } dd { "{fit_text(badge_printer.as_ref(), &preset)}" } }
                        }
                        if confirm() == Some(preset.id.clone()) {
                            div { class: "confirm", role: "group", "aria-live": "polite",
                                strong { "Replace the current label?" }
                                p { class: "hint", "Unsaved changes will be lost." }
                                // What Save first would leave out, said before the button.
                                if !left_out.is_empty() {
                                    p { class: "hint", "{left_out.trim()}" }
                                }
                                div { class: "row",
                                    button {
                                        key: "confirm-save-{preset.id}",
                                        id: "preset-confirm-save",
                                        class: "primary",
                                        r#type: "button",
                                        onclick: {
                                            let preset = preset.clone();
                                            move |_| save_then_apply(editor_save, selected_save, preset.clone(), on_use_detail, note_save)
                                        },
                                        "Save first"
                                    }
                                    button {
                                        key: "confirm-replace-{preset.id}",
                                        class: "danger",
                                        r#type: "button",
                                        onclick: {
                                            let preset = preset.clone();
                                            move |_| apply_now(editor_detail, selected_detail, preset.clone(), on_use_detail, note_detail)
                                        },
                                        "Replace"
                                    }
                                    button {
                                        class: "text-button",
                                        r#type: "button",
                                        onclick: move |_| {
                                            confirm.set(None);
                                            let _ = document::eval(
                                                "setTimeout(() => document.getElementById('library-browse-search')?.focus(), 0)",
                                            );
                                        },
                                        "Cancel"
                                    }
                                }
                            }
                        } else {
                            button {
                                key: "detail-use-{preset.id}",
                                class: "primary",
                                r#type: "button",
                                onclick: {
                                    let preset = preset.clone();
                                    move |_| {
                                        match activation_step(editor_detail, false) {
                                            UseStep::Apply => apply_now(editor_detail, selected_detail, preset.clone(), on_use_detail, note_detail),
                                            UseStep::Ask => {
                                                confirm.set(Some(preset.id.clone()));
                                                focus_confirm();
                                            }
                                            UseStep::Ignore => {}
                                        }
                                    }
                                },
                                "Use this template"
                            }
                        }
                        if preset.source == reyin_editor_core::library::PresetSource::User {
                            if delete_confirm() == Some(preset.id.clone()) {
                                div { class: "confirm", role: "group", "aria-live": "polite",
                                    strong { "Remove your only copy?" }
                                    p { class: "hint", "This template is the only saved copy of the label you are editing. Save the label first (File > Save), or remove the template and lose that copy." }
                                    div { class: "row",
                                        // Cancel first and focused: the safe way out
                                        // is the default.
                                        button {
                                            id: "browse-delete-cancel",
                                            class: "text-button",
                                            r#type: "button",
                                            onclick: move |_| delete_confirm.set(None),
                                            "Cancel"
                                        }
                                        button {
                                            class: "danger",
                                            r#type: "button",
                                            onclick: {
                                                let preset = preset.clone();
                                                move |_| {
                                                    if mine::remove_template(library, preset.clone(), note) {
                                                        delete_confirm.set(None);
                                                    }
                                                }
                                            },
                                            "Remove anyway"
                                        }
                                    }
                                }
                            } else {
                                button {
                                    class: "danger-outline",
                                    r#type: "button",
                                    onclick: {
                                        let preset = preset.clone();
                                        move |_| {
                                            if only_copy {
                                                delete_confirm.set(Some(preset.id.clone()));
                                                crate::library_panel::focus_after_render(
                                                    "browse-delete-cancel",
                                                );
                                            } else {
                                                mine::remove_template(library, preset.clone(), note);
                                            }
                                        }
                                    },
                                    "Remove from my presets"
                                }
                            }
                        }
                    } else {
                        p { class: "hint", "Choose a template to see its preview and size." }
                    }
                    if !note().is_empty() {
                        p { class: "status", role: "status", "{note()}" }
                    }
                }
            }
        }
    }
}

/// Short enough to show whole in the search box at 1440 px, beside the printer filter.
const SEARCH_PLACEHOLDER: &str = "Search name, topic or size";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_search_placeholder_is_short_enough_to_show_whole() {
        assert!(
            SEARCH_PLACEHOLDER.chars().count() <= 28,
            "{SEARCH_PLACEHOLDER}"
        );
        assert!(SEARCH_PLACEHOLDER.contains("name") && SEARCH_PLACEHOLDER.contains("size"));
    }

    fn printer(id: &str, width_mm: i32) -> PrinterLimits {
        PrinterLimits {
            id: id.into(),
            name: id.into(),
            max_width: reyin_model::units::Um(width_mm * 1000),
            min_length: reyin_model::units::Um(0),
            max_length: reyin_model::units::Um(i32::MAX),
            dpi: 203,
        }
    }

    #[test]
    fn a_tile_click_keeps_the_printer_filter_unless_it_hides_the_template() {
        let all = presets::builtin();
        let printers = vec![printer("narrow", 48), printer("wide", 110)];
        // No filter: nothing to clear.
        assert!(!prefer_clears_printer_filter(
            "blank:100x150",
            "",
            &printers,
            &all
        ));
        // A filter the template fits (100 x 150 fits a 110 mm head): kept.
        assert!(!prefer_clears_printer_filter(
            "blank:100x150",
            "wide",
            &printers,
            &all
        ));
        // A filter that would hide it (too wide for the 48 mm head): dropped.
        assert!(prefer_clears_printer_filter(
            "blank:100x150",
            "narrow",
            &printers,
            &all
        ));
        // Unknown printer or template: keep what the user set.
        assert!(!prefer_clears_printer_filter(
            "blank:100x150",
            "gone",
            &printers,
            &all
        ));
        assert!(!prefer_clears_printer_filter(
            "no-such-template",
            "narrow",
            &printers,
            &all
        ));
    }

    fn mount(open: bool) {
        fn opened() -> Element {
            *crate::library_panel::BROWSE_OPEN.write() = true;
            body()
        }
        fn closed() -> Element {
            *crate::library_panel::BROWSE_OPEN.write() = false;
            body()
        }
        fn body() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let library = use_signal(|| (UserLibrary::new(), None));
            rsx! { BrowseDialog { editor, selected, library } }
        }
        fn reset() -> Element {
            *crate::library_panel::BROWSE_OPEN.write() = false;
            rsx! { span { "closed" } }
        }
        let mut dom = VirtualDom::new(if open { opened } else { closed });
        assert!(!dom.rebuild_to_vec().edits.is_empty());
        let mut reset_dom = VirtualDom::new(reset);
        reset_dom.rebuild_to_vec();
    }

    /// The search box keeps nothing from the visit before: typing "price" again gave "priceprice".
    #[test]
    fn the_search_box_starts_empty_on_every_visit() {
        use crate::inspector_tests::{form_event, install_test_converter};
        install_test_converter();
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let library = use_signal(|| (UserLibrary::new(), None));
            use_hook(|| *crate::library_panel::BROWSE_OPEN.write() = true);
            rsx! { BrowseDialog { editor, selected, library } }
        }
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec();
        // The box is the first control with a bound value: its id is part of the template, so the
        // `value` it is given is what names it in the mutations.
        let search = edits
            .edits
            .iter()
            .find_map(|edit| match edit {
                dioxus::dioxus_core::Mutation::SetAttribute {
                    name: "value", id, ..
                } => Some(*id),
                _ => None,
            })
            .expect("the search box is bound to its text");
        let settle = |dom: &mut VirtualDom| {
            for _ in 0..3 {
                dom.process_events();
                dom.render_immediate_to_vec();
            }
        };
        // The opening effects run first, as they do in the page before anyone can type.
        settle(&mut dom);
        dom.runtime()
            .handle_event("input", form_event("zzqqword"), search);
        settle(&mut dom);
        assert!(dioxus_ssr::render(&dom).contains("zzqqword"), "typed");
        for open in [false, true] {
            dom.in_runtime(|| *crate::library_panel::BROWSE_OPEN.write() = open);
            settle(&mut dom);
        }
        let again = dioxus_ssr::render(&dom);
        assert!(again.contains("library-browse-search"), "open again");
        assert!(
            !again.contains("zzqqword"),
            "the second visit starts with an empty box"
        );
    }

    #[test]
    fn the_browser_mounts_open_and_renders_nothing_closed() {
        mount(true);
        mount(false);
    }

    #[test]
    fn the_search_and_the_one_detail_use_action_exist() {
        let source = include_str!("browser.rs");
        for needle in [
            "Use this template",
            "library-browse-search",
            "browse-results",
        ] {
            assert!(source.contains(needle), "{needle}");
        }
        // There is exactly one apply action: the detail button. A second footer
        // copy would be a second path around the confirmation.
        let duplicate_binding = ["active_for", "footer"].concat();
        assert!(
            !source.contains(&duplicate_binding),
            "no duplicate footer Use binding"
        );
        assert!(
            source.contains("class: \"primary\""),
            "the detail Use is primary"
        );
    }

    #[test]
    fn two_visits_in_a_row_apply_the_second_preset() {
        fn app() -> Element {
            let ed = Editor::new(crate::test_label_document(40_000, 30_000));
            crate::file_bar::mark_saved(&ed);
            let editor = use_signal(|| ed);
            let selected = use_signal(|| None::<usize>);
            let presets = reyin_editor_core::library::builtin_presets();
            let first = presets.first().expect("preset").clone();
            let second = presets.get(1).expect("preset").clone();
            // Visit 1: a clean apply through the decision path (the old code
            // held a read guard and panicked here on the second visit).
            let step = activation_step(editor, false);
            assert_eq!(step, UseStep::Apply);
            presets::apply_with_undo(editor, selected, &first, None).expect("first applies");
            assert_eq!(editor.read().document().name, first.document.name);
            // Mark clean (as Save/Undo would) and visit 2: apply a different
            // preset through the same path; it must change the document again.
            crate::file_bar::mark_saved(&editor.read());
            let step = activation_step(editor, false);
            assert_eq!(step, UseStep::Apply);
            presets::apply_with_undo(editor, selected, &second, None).expect("second applies");
            assert_eq!(editor.read().document().name, second.document.name);
            assert_ne!(first.document.name, second.document.name);
            rsx! { span { "two visits" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_save_first_path_is_offered_on_the_confirm() {
        let source = include_str!("browser.rs");
        assert!(
            source.contains("Save first") && source.contains("Unsaved changes will be lost"),
            "confirm copy"
        );
    }

    #[test]
    fn an_open_confirmation_ignores_use_and_enter_regression() {
        // C1: while the confirmation is open, a second Use activation (footer
        // or search Enter) must do nothing; only the confirm buttons apply.
        assert_eq!(use_step(true, true), UseStep::Ignore);
        assert_eq!(use_step(true, false), UseStep::Ignore);
        assert_eq!(use_step(false, true), UseStep::Ask);
        assert_eq!(use_step(false, false), UseStep::Apply);
        // There is no second apply path: the detail Use is replaced by the
        // confirmation while it is open, and Enter is Ignore above.
        let source = include_str!("browser.rs");
        let duplicate_binding = ["active_for", "footer"].concat();
        assert!(
            !source.contains(&duplicate_binding),
            "no duplicate apply path"
        );
        assert!(
            source.contains("preset-confirm-save"),
            "Save first has a focus target"
        );
    }

    #[test]
    fn result_option_ids_are_unique_and_dom_safe() {
        let a = option_dom_id("blank:25000x25000");
        let b = option_dom_id("builtin:shipping");
        assert_ne!(a, b);
        for id in [&a, &b] {
            assert!(id.starts_with("browse-option-"));
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "{id} is a simple id"
            );
        }
    }

    #[test]
    fn result_keys_cover_arrows_home_and_end() {
        assert_eq!(next_result_index(0, 4, "ArrowDown"), Some(1));
        assert_eq!(next_result_index(3, 4, "ArrowDown"), Some(0), "wraps");
        assert_eq!(next_result_index(0, 4, "ArrowUp"), Some(3), "wraps");
        assert_eq!(next_result_index(2, 4, "Home"), Some(0));
        assert_eq!(next_result_index(0, 4, "End"), Some(3));
        assert_eq!(next_result_index(0, 0, "Home"), None);
        assert_eq!(next_result_index(0, 4, "a"), None);
    }

    #[test]
    fn the_empty_and_damaged_states_are_decided_explicitly() {
        assert_eq!(empty_kind(false, true, false), EmptyKind::None);
        assert_eq!(empty_kind(true, true, false), EmptyKind::Library);
        assert_eq!(empty_kind(true, false, true), EmptyKind::NoPrinterFit);
        assert_eq!(empty_kind(true, false, false), EmptyKind::NoMatch);
        let problem = Some("library.json could not be read".to_string());
        assert!(damage_visible(problem.as_ref(), false));
        assert!(
            !damage_visible(problem.as_ref(), true),
            "acknowledged hides it"
        );
        assert!(!damage_visible(None, false));
    }
}
