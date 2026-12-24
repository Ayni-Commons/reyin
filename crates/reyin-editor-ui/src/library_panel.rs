//! The Templates setup surface body (S-00/S-03): a compact library
//! with a search, "Start from blank" sizes and "Most used templates" ordered by the
//! detected printer. The full search/topic/printer browser is the modal in
//! library/browser.rs. The label's file controls (name, Save, Open) live in the
//! top bar, not here.

use crate::library::display::{FitBadge, fit_badge};
use crate::library::mine;
use crate::library::presets::{self, all};
use crate::library::recent::recent_presets;
use crate::library::size::{PREVIEW_SIZE, PreviewSize, set_size};
use crate::library::thumb::DeskThumb;
use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_editor_core::library::{Preset, PresetSource};
use reyin_editor_core::screens::display_text;
use reyin_editor_core::store::UserLibrary;
use reyin_editor_core::topics::Topic;

/// Whether the Templates window is open (the menu, the shell and the
/// keyboard all set it).
pub(crate) static BROWSE_OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// A template the browser should show selected when it next opens (a tile click).
pub(crate) static BROWSE_PREFER: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Open the browser and let the dialog focus its search field.
#[cfg(test)]
pub(crate) fn open_browse() {
    *BROWSE_OPEN.write() = true;
}

/// Open the browser with one template selected, to preview it.
pub(crate) fn open_browse_with(id: &str) {
    *BROWSE_PREFER.write() = Some(id.to_string());
    *BROWSE_OPEN.write() = true;
}

/// The topic chips shown on the Presets surface.
const PRESET_TOPICS: [Topic; 3] = [Topic::Shipping, Topic::Retail, Topic::Inventory];

/// A short list alongside the canvas, using the same replacement and undo as Templates.
#[component]
pub(crate) fn QuickTemplates(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    on_templates: EventHandler<()>,
) -> Element {
    let catalog = use_hook(presets::builtin);
    let mut category = use_signal(String::new);
    let mut confirm = use_signal(|| None::<String>);
    let note = use_signal(String::new);
    let recent = recent_presets(&catalog);
    let mut choices: Vec<&Preset> = recent
        .iter()
        .chain(catalog.iter())
        .filter(|preset| preset.source == PresetSource::Template)
        .collect();
    let mut seen = std::collections::HashSet::new();
    choices.retain(|preset| seen.insert(preset.id.as_str()));
    let topics = reyin_editor_core::topics::topic_counts(&choices);
    let selected_value = category();
    let selected_topic = topics
        .iter()
        .map(|(topic, _)| *topic)
        .find(|topic| topic.label() == selected_value);
    let choices = presets::with_topic(&choices, selected_topic);
    // Test sheets (QR density, alignment) are not everyday templates: they get their own heading.
    let (calibration, choices): (Vec<&Preset>, Vec<&Preset>) = choices
        .into_iter()
        .partition(|preset| crate::library::display::is_calibration(preset));
    // Key labels are a specialist set: they get their own heading too.
    let (keys, choices): (Vec<&Preset>, Vec<&Preset>) = choices
        .into_iter()
        .partition(|preset| preset.id.starts_with("key:"));
    let pending = confirm().and_then(|id| catalog.iter().find(|p| p.id == id).cloned());
    let on_use = EventHandler::new(move |_| {
        crate::shell::close_overlay();
        confirm.set(None);
    });
    rsx! {
        label {
            "Category"
            select { "aria-label": "Template category", value: "{category()}",
                onchange: move |event| category.set(event.value()),
                option { value: "", "All categories" }
                for (topic, _) in topics {
                    option { value: topic.label(), {topic.label()} }
                }
            }
        }
        if !choices.is_empty() {
            h3 { "Quick templates" }
            for preset in choices.into_iter().take(4) {
                QuickTemplateButton {
                    key: "{preset.id}", preset: preset.clone(),
                    on_use: {
                        let preset = preset.clone();
                        move |_| apply_or_confirm(editor, selected, &preset, Some(on_use), note, confirm)
                    },
                }
            }
        }
        if !keys.is_empty() {
            h3 { "Keys" }
            for preset in keys {
                QuickTemplateButton {
                    key: "{preset.id}", preset: preset.clone(),
                    on_use: {
                        let preset = preset.clone();
                        move |_| apply_or_confirm(editor, selected, &preset, Some(on_use), note, confirm)
                    },
                }
            }
        }
        if !calibration.is_empty() {
            h3 { "Calibration" }
            for preset in calibration {
                QuickTemplateButton {
                    key: "{preset.id}", preset: preset.clone(),
                    on_use: {
                        let preset = preset.clone();
                        move |_| apply_or_confirm(editor, selected, &preset, Some(on_use), note, confirm)
                    },
                }
            }
        }
        h3 { "Start blank" }
        for preset in catalog.iter().filter(|preset| preset.source == PresetSource::Blank).take(4) {
            QuickTemplateButton {
                key: "{preset.id}", preset: preset.clone(),
                on_use: {
                    let preset = preset.clone();
                    move |_| apply_or_confirm(editor, selected, &preset, Some(on_use), note, confirm)
                },
            }
        }
        if let Some(preset) = pending {
            ReplaceTemplate { editor, selected, preset, confirm, note, on_use: Some(on_use) }
        }
        if !note().is_empty() { p { class: "status bad", role: "status", "{note()}" } }
        button { r#type: "button", class: "small", onclick: move |_| {
            crate::shell::close_overlay();
            on_templates.call(());
        }, "Open full gallery" }
    }
}

#[component]
fn QuickTemplateButton(preset: Preset, on_use: EventHandler<()>) -> Element {
    let size = preset.size_text();
    rsx! {
        button { r#type: "button", class: "small",
            onclick: move |_| on_use.call(()),
            "{preset.name}"
            span { class: "hint", " · {size}" }
        }
    }
}

/// Apply a preset through the undoable path and show the undo toast.
fn apply_recent(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    preset: &Preset,
    on_use: Option<EventHandler<()>>,
    mut note: Signal<String>,
) -> Result<(), String> {
    match presets::apply_with_undo(editor, selected, preset, on_use) {
        Ok(_) => Ok(()),
        Err(e) => {
            let text = format!(
                "That template could not be applied. The current label is unchanged. ({e})"
            );
            note.set(text.clone());
            Err(text)
        }
    }
}

/// Put keyboard focus on a control after it renders.
pub(crate) fn focus_after_render(id: &str) {
    control_script(format!(
        "setTimeout(() => document.getElementById('{id}')?.focus(), 0)"
    ));
}

/// Focus script for a control that appears after a double-click on the canvas: the
/// canvas takes the focus back a moment after it, so the script keeps focusing the
/// control until it has held the focus for three checks, and gives up after 40 tries
/// (the same bounded wait as the focus after the welcome).
const FOCUS_WHEN_PRESENT: &str = "let tries = 0, held = 0; const focusIt = () => { const e = document.getElementById('{id}'); if (e) { if (document.activeElement === e) { held++; } else { held = 0; e.focus(); } } if (held < 3 && ++tries < 40) { setTimeout(focusIt, 25); } }; setTimeout(focusIt, 50);";

/// Put keyboard focus on a control that is about to appear, waiting for it (bounded).
pub(crate) fn focus_when_present(id: &str) {
    control_script(FOCUS_WHEN_PRESENT.replace("{id}", id));
}

pub(crate) fn watch_dock_handle(panel: crate::panel_dock::Panel) -> document::Eval {
    let id = panel.id();
    control_script(format!(
        "const id = '{id}';\n{}",
        include_str!("panel_dock.js")
    ))
}

/// Drag the separator `handle_id` to resize the panel `panel_id` (see `panel_resize.js`).
pub(crate) fn watch_panel_resize(
    handle_id: &str,
    panel_id: &str,
    css_var: &str,
    sign: i32,
) -> document::Eval {
    control_script(format!(
        "const handleId = '{handle_id}', panelId = '{panel_id}', cssVar = '{css_var}', sign = {sign};\n{}",
        include_str!("panel_resize.js")
    ))
}

fn control_script(script: String) -> document::Eval {
    document::eval(&script)
}

/// Focus the "Replace the current label" bar and bring it into view: it sits below the cards,
/// so with many cards a press on "Use" would otherwise seem to do nothing. Waits (bounded) for
/// the bar to be drawn.
fn focus_confirm() {
    control_script(
        "let tries = 0; const show = () => { const e = document.getElementById('recent-confirm-save'); if (e) { e.focus(); e.scrollIntoView({ block: 'center' }); } else if (++tries < 40) { setTimeout(show, 25); } }; setTimeout(show, 0);"
            .to_string(),
    );
}

/// Save the current label first, then apply the preset (never losing unsaved work).
fn save_then_apply_recent(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    preset: Preset,
    on_use: Option<EventHandler<()>>,
    note: Signal<String>,
) {
    spawn(async move {
        if crate::file_bar::save_before_template(editor, note, focus_confirm).await {
            let _ = apply_recent(editor, selected, &preset, on_use, note);
        }
    });
}

/// Apply a preset now, or ask to replace an unsaved label first.
fn apply_or_confirm(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    preset: &Preset,
    on_use: Option<EventHandler<()>>,
    note: Signal<String>,
    mut confirm: Signal<Option<String>>,
) {
    crate::canvas::flush_text_edit();
    if crate::file_bar::is_unsaved(&editor.read()) {
        confirm.set(Some(preset.id.clone()));
        focus_confirm();
    } else {
        let _ = apply_recent(editor, selected, preset, on_use, note);
    }
}

#[component]
fn ReplaceTemplate(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    preset: Preset,
    mut confirm: Signal<Option<String>>,
    note: Signal<String>,
    #[props(default)] on_use: Option<EventHandler<()>>,
) -> Element {
    // What Save first would leave out, said before the button.
    let left_out = crate::file_bar::not_kept_sentence(&editor.read());
    rsx! {
                div { class: "confirm", role: "group", "aria-live": "polite",
                    span { "Replace the current label with {preset.name}? Unsaved changes will be lost.{left_out}" }
                    div { class: "row",
                        button {
                            id: "recent-confirm-save",
                            class: "primary",
                            r#type: "button",
                            onclick: {
                                let preset = preset.clone();
                                move |_| save_then_apply_recent(editor, selected, preset.clone(), on_use, note)
                            },
                            "Save first"
                        }
                        button {
                            class: "danger",
                            r#type: "button",
                            onclick: {
                                let preset = preset.clone();
                                move |_| { let _ = apply_recent(editor, selected, &preset, on_use, note); confirm.set(None); }
                            },
                            "Replace"
                        }
                        button {
                            class: "text-button",
                            r#type: "button",
                            onclick: move |_| confirm.set(None),
                            "Cancel"
                        }
                    }
                }
    }
}

/// The fit badge a card shows: only for templates, and only when a printer is
/// known. A blank roll has no fit statement of its own.
fn card_badge(
    preset: &Preset,
    printer: Option<&reyin_editor_core::library::PrinterLimits>,
) -> Option<FitBadge> {
    if preset.source == PresetSource::Blank {
        return None;
    }
    fit_badge(printer, preset)
}

/// One card of the Templates page: the label on the desk, name, size, fit
/// badge, and the Preview and primary (Use / Start blank) buttons.
#[component]
fn TemplateCard(
    preset: Preset,
    badge: Option<FitBadge>,
    primary: &'static str,
    on_primary: EventHandler<()>,
) -> Element {
    let id = preset.id.clone();
    let size = preset.size_text();
    let spoken = format!("{primary} {}", preset.name);
    let fit = badge.map(|b| format!(", {}", b.text())).unwrap_or_default();
    let preview_name = format!("Preview {}, {size}{fit}", preset.name);
    rsx! {
        div { class: "template-card",
            button {
                class: "card-preview",
                r#type: "button",
                "aria-label": "{preview_name}",
                onclick: {
                    let id = id.clone();
                    move |_| open_browse_with(&id)
                },
                DeskThumb { preset: preset.clone() }
            }
            div { class: "card-text",
                span { class: "card-name", "{preset.name}" }
                span { class: "card-size", "{size}" }
                if let Some(badge) = badge {
                    span { class: "{badge.class()}", "{badge.text()}" }
                }
            }
            div { class: "preset-actions",
                button {
                    class: "btn",
                    r#type: "button",
                    "aria-label": "Preview {preset.name}",
                    onclick: move |_| open_browse_with(&id),
                    "Preview"
                }
                button {
                    class: "btn primary-action",
                    r#type: "button",
                    "aria-label": "{spoken}",
                    onclick: move |_| on_primary.call(()),
                    "{primary}"
                }
            }
        }
    }
}

/// The Preview size control: Small, Medium or Large, remembered.
#[component]
fn PreviewSizeControl() -> Element {
    let current = PREVIEW_SIZE();
    rsx! {
        div {
            class: "preview-size",
            role: "group",
            "aria-labelledby": "preview-size-label",
            span { id: "preview-size-label", class: "preview-size-label", "Preview size" }
            for size in PreviewSize::ALL {
                button {
                    key: "{size.label()}",
                    class: if size == current { "chip active" } else { "chip" },
                    r#type: "button",
                    "aria-pressed": "{size == current}",
                    onclick: move |_| set_size(size),
                    "{size.label()}"
                }
            }
        }
    }
}

/// A preset matches the search box when the box is empty or its name, size or
/// description contains every word.
fn matches_query(preset: &Preset, query: &str) -> bool {
    query.trim().is_empty() || preset.matches(query)
}

/// The Presets surface body.
#[component]
pub fn LibraryPanel(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    extra: ReadSignal<Vec<Preset>>,
    library: Signal<(UserLibrary, Option<String>)>,
    #[props(default)] on_use: Option<EventHandler<()>>,
) -> Element {
    let builtin = use_hook(presets::builtin);
    let all_list: Vec<Preset> = all(&extra.read(), &builtin);
    let load_problem = library.read().1.clone();
    let note = use_signal(String::new);
    let confirm = use_signal(|| None::<String>);
    let mut damage_ack = use_signal(|| false);
    let mut query = use_signal(String::new);
    let mut topic = use_signal(|| None::<Topic>);
    // Your own templates: which one is being renamed, the name typed, and the
    // one waiting for the "only copy" confirmation before it is removed.
    let mut renaming = use_signal(|| None::<String>);
    let mut rename_text = use_signal(String::new);
    let mut rename_error = use_signal(String::new);
    let mut delete_confirm = use_signal(|| None::<String>);
    let mut manage_note = use_signal(String::new);
    let unsaved = crate::file_bar::is_unsaved(&editor.read());
    let detected = crate::printer_detect::DETECTED_PRINTER();
    let catalog = use_hook(reyin_editor_core::library::printers);
    let known_printer =
        crate::library::display::effective_printer(None, detected.as_ref(), &catalog);

    // Start from blank: the empty rolls to begin with (up to four).
    let blanks: Vec<Preset> = all_list
        .iter()
        .filter(|p| p.source == PresetSource::Blank && matches_query(p, &query()))
        .take(4)
        .cloned()
        .collect();

    // Setups: the ones used most (recents first), ordered by the detected
    // printer's width when it is known, then filtered by the search and topic.
    let recents = recent_presets(&all_list);
    // The built-in templates are "most used"; the person's own templates have
    // their own section above, so they are not repeated here.
    let mut setups: Vec<Preset> = recents
        .iter()
        .filter(|p| p.source == PresetSource::Template)
        .cloned()
        .collect();
    // The rest of the library follows the recents, uncapped so a search or topic
    // finds every match. With a detected printer the rest is ordered by how well
    // the label width suits the print head (labels wider than it go last); recents
    // keep their place at the front.
    let mut rest: Vec<Preset> = all_list
        .iter()
        .filter(|p| p.source == PresetSource::Template && !setups.iter().any(|s| s.id == p.id))
        .cloned()
        .collect();
    crate::library::display::order_rest(&mut rest, detected.as_ref().map(|d| d.width_um));
    // Calibration fixtures never lead the most-used templates.
    crate::library::display::calibration_last(&mut rest);
    setups.extend(rest);
    crate::library::display::calibration_last(&mut setups);
    setups.retain(|p| matches_query(p, &query()));
    let setup_refs: Vec<&Preset> = setups.iter().collect();
    let setups: Vec<Preset> = presets::with_topic(&setup_refs, topic())
        .into_iter()
        .take(4)
        .cloned()
        .collect();

    // The person's own templates, in library order, narrowed by the search (the
    // topic chips describe the built-in library, not these).
    let mine_list: Vec<Preset> = all_list
        .iter()
        .filter(|p| p.source == PresetSource::User && matches_query(p, &query()))
        .cloned()
        .collect();

    let active_confirm: Option<Preset> =
        confirm().and_then(|id| all_list.iter().find(|p| p.id == id).cloned());

    rsx! {
        div { class: "library presets-surface {PREVIEW_SIZE().class()}",
            if let (Some(problem), false) = (load_problem, damage_ack()) {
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
            div { class: "preset-toolbar",
                input {
                    class: "preset-search",
                    "data-testid": "library-search",
                    r#type: "search",
                    "aria-label": "Search templates or label size",
                    placeholder: "Search templates or label size",
                    value: "{query}",
                    oninput: move |e| query.set(e.value()),
                }
                PreviewSizeControl {}
            }
            // The label you are editing can become a template, and
            // your own templates are listed first, with the actions they need.
            section { class: "preset-section", "aria-labelledby": "your-templates-title",
                div { class: "preset-section-head",
                    h2 { id: "your-templates-title", class: "library-title", "Your templates" }
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| mine::open_save_template(),
                        "Save this label as a template"
                    }
                }
                // Shown whether or not a card is left, so removing the last
                // template still says so.
                if !manage_note().is_empty() {
                    p { class: "status", role: "status", "{manage_note()}" }
                }
                if mine_list.is_empty() {
                    if query().trim().is_empty() {
                        p { class: "hint", "No templates of your own yet. Design the label you want to use again, then choose Save this label as a template." }
                    } else {
                        p { class: "hint", "No template of yours matches your search." }
                    }
                } else {
                    div { class: "template-grid",
                        for preset in &mine_list {
                            div { key: "{preset.id}", class: "template-card own-template",
                                button {
                                    class: "card-preview",
                                    r#type: "button",
                                    "aria-label": "Preview {preset.name}",
                                    onclick: {
                                        let id = preset.id.clone();
                                        move |_| open_browse_with(&id)
                                    },
                                    DeskThumb { preset: preset.clone() }
                                }
                                div { class: "card-text",
                                    span { class: "card-name", "{display_text(&preset.name, 80)}" }
                                    span { class: "card-size", "{preset.size_text()}" }
                                }
                                div { class: "preset-actions",
                                    button {
                                        class: "btn primary-action",
                                        r#type: "button",
                                        "aria-label": "New label from {preset.name}",
                                        onclick: {
                                            let preset = preset.clone();
                                            move |_| apply_or_confirm(editor, selected, &preset, on_use, note, confirm)
                                        },
                                        "New label"
                                    }
                                    button {
                                        class: "btn",
                                        r#type: "button",
                                        "aria-label": "Rename {preset.name}",
                                        onclick: {
                                            let id = preset.id.clone();
                                            let name = preset.name.clone();
                                            move |_| {
                                                renaming.set(Some(id.clone()));
                                                rename_text.set(name.clone());
                                                rename_error.set(String::new());
                                            }
                                        },
                                        "Rename"
                                    }
                                    button {
                                        class: "btn danger-outline",
                                        r#type: "button",
                                        "aria-label": "Remove {preset.name}",
                                        onclick: {
                                            let preset = preset.clone();
                                            move |_| {
                                                let only_copy = mine::removal_needs_confirm(
                                                    &preset,
                                                    &editor.read(),
                                                    mine::STARTED_FROM().as_deref(),
                                                    crate::file_bar::is_unsaved(&editor.read()),
                                                );
                                                if only_copy {
                                                    delete_confirm.set(Some(preset.id.clone()));
                                                    focus_after_render("own-delete-cancel");
                                                } else {
                                                    mine::remove_template(library, preset.clone(), manage_note);
                                                }
                                            }
                                        },
                                        "Remove"
                                    }
                                }
                                if renaming() == Some(preset.id.clone()) {
                                    div { class: "rename-row",
                                        input {
                                            "aria-label": "New template name",
                                            value: "{rename_text}",
                                            oninput: move |e| rename_text.set(e.value()),
                                        }
                                        button {
                                            class: "btn",
                                            r#type: "button",
                                            disabled: mine::name_problem(&rename_text()).is_some(),
                                            onclick: {
                                                let id = preset.id.clone();
                                                move |_| match mine::rename_template(library, &id, &rename_text()) {
                                                    Ok(name) => {
                                                        renaming.set(None);
                                                        rename_error.set(String::new());
                                                        manage_note.set(format!("Renamed to {name}."));
                                                    }
                                                    Err(e) => rename_error.set(e),
                                                }
                                            },
                                            "Save name"
                                        }
                                        button {
                                            class: "text-button",
                                            r#type: "button",
                                            onclick: move |_| {
                                                renaming.set(None);
                                                rename_error.set(String::new());
                                            },
                                            "Cancel"
                                        }
                                    }
                                    // The same rule as the save dialog: the name
                                    // that will be stored is shown, and a name
                                    // with nothing visible is refused.
                                    if let Some(problem) = mine::name_problem(&rename_text()) {
                                        p { class: "field-hint", role: "status", "{problem}" }
                                    } else if let Some(note) = mine::name_note(&rename_text()) {
                                        p { class: "field-hint", "{note}" }
                                    }
                                    if !rename_error().is_empty() {
                                        p { class: "status bad", role: "status", "{rename_error()}" }
                                    }
                                }
                                if delete_confirm() == Some(preset.id.clone()) {
                                    div { class: "confirm", role: "group", "aria-live": "polite",
                                        span { "This template is the only saved copy of the label you are editing. Save the label first (File > Save), or remove the template and lose that copy." }
                                        div { class: "row",
                                            // Cancel comes first and takes focus: the
                                            // safe way out is the default.
                                            button {
                                                id: "own-delete-cancel",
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
                                                        if mine::remove_template(library, preset.clone(), manage_note) {
                                                            delete_confirm.set(None);
                                                        }
                                                    }
                                                },
                                                "Remove anyway"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            section { class: "preset-section", "aria-labelledby": "start-blank-title",
                div { class: "preset-section-head",
                    h2 { id: "start-blank-title", class: "library-title", "Start from blank" }
                }
                if blanks.is_empty() {
                    p { class: "hint", "No blank size matches your search." }
                } else {
                    div { class: "template-grid",
                        for preset in &blanks {
                            TemplateCard {
                                key: "{preset.id}",
                                preset: preset.clone(),
                                badge: None,
                                primary: "Start blank",
                                on_primary: {
                                    let preset = preset.clone();
                                    move |_| apply_or_confirm(editor, selected, &preset, on_use, note, confirm)
                                },
                            }
                        }
                    }
                }
            }
            section { class: "preset-section", "aria-labelledby": "most-used-title",
                div { class: "preset-section-head",
                    h2 { id: "most-used-title", class: "library-title", "Most used templates" }
                    div { class: "preset-topics", role: "group", "aria-label": "Filter templates by topic",
                        button {
                            class: if topic().is_none() { "chip active" } else { "chip" },
                            r#type: "button",
                            "aria-pressed": "{topic().is_none()}",
                            onclick: move |_| topic.set(None),
                            "All"
                        }
                        for t in PRESET_TOPICS {
                            button {
                                class: if topic() == Some(t) { "chip active" } else { "chip" },
                                r#type: "button",
                                "aria-pressed": "{topic() == Some(t)}",
                                onclick: move |_| topic.set(Some(t)),
                                "{t.label()}"
                            }
                        }
                    }
                }
                if let Some(d) = &detected {
                    p { class: "hint preset-printer-line", "Ordered for your {crate::library::display::printer_display_name(&d.name)}" }
                }
                if setups.is_empty() {
                    p { class: "hint", "No template matches your search or topic." }
                } else {
                    div { class: "template-grid",
                        for preset in &setups {
                            TemplateCard {
                                key: "{preset.id}",
                                preset: preset.clone(),
                                badge: card_badge(preset, known_printer.as_ref()),
                                primary: "Use",
                                on_primary: {
                                    let preset = preset.clone();
                                    move |_| apply_or_confirm(editor, selected, &preset, on_use, note, confirm)
                                },
                            }
                        }
                    }
                }
            }
            if let Some(preset) = active_confirm {
                ReplaceTemplate { editor, selected, preset, confirm, note, on_use }
            }
            if unsaved {
                p { class: "hint", "This label has unsaved edits. Save it before you replace it with a template." }
            }
            if !note().is_empty() {
                p { class: "status bad", role: "status", "{note()}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(open: bool) {
        fn opened() -> Element {
            open_browse();
            body()
        }
        fn closed() -> Element {
            *BROWSE_OPEN.write() = false;
            body()
        }
        fn body() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let library = use_signal(|| (UserLibrary::new(), None));
            let extra = use_memo(move || library.read().0.presets.clone());
            rsx! { LibraryPanel { editor, selected, extra, library } }
        }
        fn reset() -> Element {
            *BROWSE_OPEN.write() = false;
            rsx! { span { "closed" } }
        }
        let mut dom = VirtualDom::new(if open { opened } else { closed });
        assert!(!dom.rebuild_to_vec().edits.is_empty());
        let mut reset_dom = VirtualDom::new(reset);
        reset_dom.rebuild_to_vec();
    }

    /// RL4a-03: test sheets sit under their own heading, never among the quick templates.
    #[test]
    fn quick_templates_keep_test_sheets_and_keys_under_their_own_headings() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            rsx! { QuickTemplates { editor, selected, on_templates: |_| {} } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        let quick = html.find("Quick templates").expect("heading");
        let calibration = html.find("Calibration").expect("calibration heading");
        let blank = html.find("Start blank").expect("blank heading");
        let keys = html.find(">Keys</h3>").expect("keys heading");
        assert!(
            quick < keys && keys < calibration && calibration < blank,
            "{html}"
        );
        let everyday = &html[quick..keys];
        assert!(!everyday.contains("Public key") && !everyday.contains("Private key"));
        assert!(html[keys..calibration].contains("Public key"), "{html}");
        assert!(!everyday.contains("Alignment test") && !everyday.contains("QR test"));
        let sheets = &html[calibration..blank];
        assert!(
            sheets.contains("Alignment test") && sheets.contains("QR test"),
            "{sheets}"
        );
    }

    #[test]
    fn the_presets_surface_mounts() {
        fn clear() -> Element {
            crate::recent::RECENT.write().clear();
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(clear);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
        mount(false);
        mount(true);
    }

    #[test]
    fn applying_a_recent_preset_calls_the_use_hook_once_and_is_undoable() {
        fn app() -> Element {
            let mut editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let note = use_signal(String::new);
            let calls = std::rc::Rc::new(std::cell::Cell::new(0));
            let counter = calls.clone();
            let on_use = EventHandler::new(move |_: ()| counter.set(counter.get() + 1));
            let preset = reyin_editor_core::library::builtin_presets()
                .into_iter()
                .next()
                .expect("a built-in preset");
            apply_recent(editor, selected, &preset, Some(on_use), note).expect("applies");
            assert_eq!(calls.get(), 1, "the shell is told exactly once");
            assert_ne!(editor.read().document().id, preset.document.id, "fresh id");
            assert_eq!(editor.read().document().name, preset.document.name);
            assert!(editor.write().undo().is_some(), "one undo step");
            assert_ne!(editor.read().document().name, preset.document.name);
            rsx! { span { "applied" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_replace_question_names_a_value_the_file_does_not_keep() {
        fn app() -> Element {
            let editor = use_signal(crate::file_bar::test_editor_with_logo);
            let selected = use_signal(|| None::<usize>);
            let preset = reyin_editor_core::library::builtin_presets()
                .into_iter()
                .next()
                .expect("a built-in preset");
            let confirm = use_signal(|| Some(preset.id.clone()));
            let note = use_signal(String::new);
            rsx! { ReplaceTemplate { editor, selected, preset, confirm, note } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        let said = "Unsaved changes will be lost. Logo will not be saved in the file.";
        let at = html.find(said).unwrap_or_else(|| panic!("{html}"));
        assert!(at < html.find("Save first").expect("button"), "{html}");
    }

    /// The template browser asks the same, inside its own replace question and before its
    /// Save first button. (Its question opens only after a click, so the source is read.)
    #[test]
    fn the_browser_replace_question_names_a_value_the_file_does_not_keep() {
        let source = include_str!("library/browser.rs");
        let question = source
            .find("strong { \"Replace the current label?\" }")
            .expect("question");
        let rest = &source[question..];
        let hint = rest
            .find("p { class: \"hint\", \"{left_out.trim()}\" }")
            .expect("hint");
        assert!(hint < rest.find("\"Save first\"").expect("button"));
        assert!(
            source.contains("let left_out = crate::file_bar::not_kept_sentence(&editor.read());")
        );
    }

    #[test]
    fn a_recent_preset_resolves_to_a_tile() {
        fn app() -> Element {
            let preset = reyin_editor_core::library::builtin_presets()
                .into_iter()
                .next()
                .expect("a built-in preset");
            crate::recent::RECENT.write().clear();
            crate::recent::RECENT.write().push(preset.id.clone());
            assert_eq!(crate::library::recent::recent_presets(&[preset]).len(), 1);
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
        mount(false);
    }

    /// A template saved from a label appears in Your templates with its own
    /// preview and the actions it needs.
    #[test]
    fn a_saved_template_is_listed_in_your_templates_with_its_actions() {
        fn app() -> Element {
            let mut lib = UserLibrary::new();
            let saved = crate::library::mine::save_template(
                &mut lib,
                "Shop tag",
                &crate::test_label_document(40_000, 30_000),
                &Default::default(),
            )
            .expect("saved");
            assert_eq!(saved.name, "Shop tag");
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let library = use_signal(move || (lib, None));
            let extra = use_memo(move || library.read().0.presets.clone());
            rsx! { LibraryPanel { editor, selected, extra, library } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Your templates"), "{html}");
        assert!(html.contains("Shop tag"), "the saved template is listed");
        assert!(html.contains("Save this label as a template"));
        for action in ["New label", "Rename", "Remove"] {
            assert!(html.contains(action), "{action} is offered");
        }
        // Exactly one own-template card: the card name and its preview, and not
        // repeated as a "Most used" (built-in) card.
        assert_eq!(
            html.matches("template-card own-template").count(),
            1,
            "one own-template card"
        );
        assert_eq!(html.matches("Preview Shop tag").count(), 1, "one preview");
        assert_eq!(
            html.matches("New label from Shop tag").count(),
            1,
            "the own template is not repeated in Most used"
        );
    }

    fn printer(max_width_mm: i32) -> reyin_editor_core::library::PrinterLimits {
        use reyin_model::units::Um;
        reyin_editor_core::library::PrinterLimits {
            id: "test".into(),
            name: "Test Printer".into(),
            max_width: Um(max_width_mm * 1000),
            min_length: Um(0),
            max_length: Um(1_000_000),
            ..reyin_editor_core::library::printers()[0].clone()
        }
    }

    #[test]
    fn the_fit_badge_says_fits_or_resize_and_a_blank_card_has_none() {
        let all = reyin_editor_core::library::builtin_presets();
        let template = all
            .iter()
            .find(|p| p.source == PresetSource::Template && p.width().0 <= 50_000)
            .expect("a narrow template");
        let wide = all
            .iter()
            .find(|p| p.source == PresetSource::Template && p.width().0 > 60_000)
            .expect("a wide template");
        let head = printer(50);
        assert_eq!(
            card_badge(template, Some(&head)).map(|b| b.text()),
            Some("Fits your printer")
        );
        assert_eq!(
            card_badge(wide, Some(&head)).map(|b| b.text()),
            Some("Resize needed")
        );
        assert_eq!(card_badge(template, None), None, "no printer, no badge");
        let blank = all
            .iter()
            .find(|p| p.source == PresetSource::Blank)
            .expect("a blank");
        assert_eq!(card_badge(blank, Some(&head)), None);
        assert_eq!(card_badge(blank, None), None);
    }

    #[test]
    fn preview_opens_the_browser_on_that_template_and_use_applies_it() {
        fn app() -> Element {
            *BROWSE_OPEN.write() = false;
            *BROWSE_PREFER.write() = None;
            let target = reyin_editor_core::library::builtin_presets()
                .into_iter()
                .find(|p| p.source == PresetSource::Template)
                .expect("a template");
            open_browse_with(&target.id);
            assert!(BROWSE_OPEN());
            assert_eq!(BROWSE_PREFER(), Some(target.id.clone()));
            *BROWSE_OPEN.write() = false;
            *BROWSE_PREFER.write() = None;

            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let note = use_signal(String::new);
            apply_recent(editor, selected, &target, None, note).expect("Use applies");
            assert_eq!(editor.read().document().name, target.document.name);
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}

#[cfg(test)]
mod focus_tests {
    use super::*;

    /// The focus script waits for the control, bounded, and does not trust one focus call.
    #[test]
    fn focus_when_present_waits_a_bounded_time_for_a_steady_focus() {
        assert!(FOCUS_WHEN_PRESENT.contains("++tries < 40"));
        assert!(FOCUS_WHEN_PRESENT.contains("held < 3"));
        assert!(FOCUS_WHEN_PRESENT.contains("e.focus()"));
        assert!(!FOCUS_WHEN_PRESENT.contains("setInterval"));
    }
}
