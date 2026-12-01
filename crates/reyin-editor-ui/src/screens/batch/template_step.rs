//! Step 2 of the batch job on screen: choose a template (mockup P-20).
//!
//! [`TemplateStepView`] draws a [`TemplateLoad`] and reports what the person did as a
//! [`TemplateEvent`]. The matches are an ARIA listbox: Arrow keys move the cursor, Enter or Space
//! selects, a click selects. Nothing is selected for the person unless the margin rule of the
//! view-model allows it. Every template and mapping name is a `DisplayText`; option ids are
//! indices. The "create variables from this file" buttons of the mockup are not here: that feature
//! is deferred.

use super::FocusHeading;
use super::data_step::DroppedBanner;
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::data_step::DataSummary;
use reyin_editor_core::screens::batch::template_step::{FitBand, TemplateMatchView, TemplateStep};
use reyin_editor_core::screens::{ApiError, DisplayText};

/// What step 2 is doing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TemplateLoad {
    /// The templates are being ranked.
    Ranking,
    /// They were ranked.
    Ready(TemplateStep),
    /// Ranking failed; the error says why in a fixed sentence.
    Failed(ApiError),
}

/// What the person did on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TemplateEvent {
    /// Select the match at this position.
    Select(usize),
    /// Select nothing ("Choose a template myself").
    Clear,
    /// Ask to use (or not use) the saved mapping of the selected match.
    UseSaved(bool),
    /// Back to step 1.
    Back,
    /// A file was dropped while this step is on screen: open the dialog for it.
    ChooseDropped,
    /// On to step 3.
    Next,
}

/// The id of the listbox (an interpolated constant: the keyboard test finds it by its id).
const LIST_ID: &str = "tpl-list";

fn band_text(band: FitBand) -> &'static str {
    match band {
        FitBand::Strong => "Strong fit",
        FitBand::Likely => "Likely fit",
        FitBand::Weak => "Weak fit",
    }
}

/// One card of the list.
#[component]
fn MatchCard(
    index: usize,
    view: TemplateMatchView,
    selected: bool,
    active: bool,
    on_event: EventHandler<TemplateEvent>,
) -> Element {
    let class = match (selected, active) {
        (true, true) => "batch-match selected active",
        (true, false) => "batch-match selected",
        (false, true) => "batch-match active",
        (false, false) => "batch-match",
    };
    rsx! {
        div {
            id: "tpl-opt-{index}",
            class: "{class}",
            role: "option",
            "aria-selected": "{selected}",
            onclick: move |_| on_event.call(TemplateEvent::Select(index)),
            div { class: "batch-match-head",
                span { class: "batch-name", "{view.title}" }
                span { class: "batch-muted", "{view.origin.label()} \u{b7} {view.size}" }
                span { class: "batch-badge", "{view.fit_percent()}% fit" }
                span { class: "batch-muted", "{band_text(view.band)}" }
            }
            p { class: "batch-muted",
                "{view.found} of {view.variables_total} variables have a column"
                if view.unused_columns > 0 {
                    ", {view.unused_columns} columns not used"
                }
                ". {view.reason()}"
            }
            if !view.missing.is_empty() {
                p { class: "batch-muted",
                    "No column yet: "
                    for (i, name) in view.missing.iter().enumerate() {
                        span { key: "{i}", class: "batch-chip", "{name}" }
                    }
                    if view.missing_count as usize > view.missing.len() {
                        " and {view.missing_count as usize - view.missing.len()} more"
                    }
                }
            }
            if let Some(preset) = &view.preset {
                p { class: "batch-muted", "Saved mapping: {preset.name}" }
            }
            span { class: "batch-pick", if selected { "Selected" } else { "Use this template" } }
        }
    }
}

/// The list of matches as one listbox.
#[component]
fn MatchList(step: TemplateStep, on_event: EventHandler<TemplateEvent>) -> Element {
    let count = step.ranking().matches.len();
    let mut active = use_signal(|| step.selected().unwrap_or(0));
    let current = active().min(count.saturating_sub(1));
    let selected = step.selected();
    rsx! {
        div {
            id: "{LIST_ID}",
            class: "batch-matches",
            role: "listbox",
            tabindex: "0",
            "aria-label": "Templates, best fit first",
            "aria-activedescendant": "tpl-opt-{current}",
            onkeydown: move |e| {
                match e.key() {
                    Key::ArrowDown => {
                        e.prevent_default();
                        active.set((current + 1).min(count.saturating_sub(1)));
                    }
                    Key::ArrowUp => {
                        e.prevent_default();
                        active.set(current.saturating_sub(1));
                    }
                    Key::Home => {
                        e.prevent_default();
                        active.set(0);
                    }
                    Key::End => {
                        e.prevent_default();
                        active.set(count.saturating_sub(1));
                    }
                    Key::Enter => {
                        e.prevent_default();
                        on_event.call(TemplateEvent::Select(current));
                    }
                    Key::Character(c) if c == " " => {
                        e.prevent_default();
                        on_event.call(TemplateEvent::Select(current));
                    }
                    _ => {}
                }
            },
            for (i, view) in step.ranking().matches.iter().cloned().enumerate() {
                MatchCard {
                    key: "{i}",
                    index: i,
                    view,
                    selected: selected == Some(i),
                    active: current == i,
                    on_event,
                }
            }
        }
    }
}

/// The banner of a saved mapping that recognised the file.
#[component]
fn SavedMappingBanner(step: TemplateStep, on_event: EventHandler<TemplateEvent>) -> Element {
    let Some(preset) = step.selected_preset().cloned() else {
        return rsx! {};
    };
    let (sentence, recognised) = match preset.recognised_sentence() {
        Some(s) => (s, true),
        None => (
            preset
                .difference_sentence()
                .unwrap_or_else(|| DisplayText::fixed_sentence("A saved mapping applies.")),
            false,
        ),
    };
    let using = step.uses_saved_mapping();
    rsx! {
        div { class: if recognised { "batch-banner" } else { "batch-banner warning" }, role: "status",
            p { class: "batch-banner-text", "{sentence}" }
            if recognised {
                p { class: "batch-muted", "Nothing is applied until you confirm it in the next step." }
                div { class: "batch-actions",
                    button {
                        class: "btn primary",
                        id: "tpl-use-saved",
                        r#type: "button",
                        "aria-pressed": "{using}",
                        onclick: move |_| on_event.call(TemplateEvent::UseSaved(!using)),
                        "Use the saved mapping"
                    }
                    button { class: "btn", id: "tpl-choose-myself", r#type: "button", onclick: move |_| on_event.call(TemplateEvent::Clear), "Choose a template myself" }
                }
            } else {
                p { class: "batch-muted", "Nothing is applied until you confirm it in a later step, which shows the differences first." }
            }
        }
    }
}

/// Step 2.
#[component]
pub(crate) fn TemplateStepView(
    file: DataSummary,
    load: TemplateLoad,
    on_event: EventHandler<TemplateEvent>,
    /// A file dropped while this step is on screen.
    #[props(default)]
    dropped: Option<DisplayText>,
) -> Element {
    let (body, can_continue, blocker) = match &load {
        TemplateLoad::Ranking => (
            rsx! { p { class: "batch-banner", role: "status", "Looking at your templates\u{2026}" } },
            false,
            Some("Looking at your templates\u{2026}"),
        ),
        TemplateLoad::Failed(error) => (
            rsx! {
                div { class: "batch-banner danger", role: "alert",
                    p { class: "batch-banner-text", "{error.message}" }
                    p { class: "batch-muted", "Go back and choose the file again to try once more." }
                }
            },
            false,
            Some("No template to continue with"),
        ),
        TemplateLoad::Ready(step) => {
            let notice = step.notice();
            let skipped = step.ranking().skipped_mappings;
            let has_list = !step.ranking().matches.is_empty();
            (
                rsx! {
                    if step.selected_preset().is_some() {
                        SavedMappingBanner { step: step.clone(), on_event }
                    }
                    if let Some((heading, text)) = notice {
                        div { class: "batch-banner", role: "status",
                            h3 { class: "batch-panel-title", "{heading}" }
                            p { class: "batch-banner-text", "{text}" }
                        }
                    }
                    if has_list {
                        MatchList { step: step.clone(), on_event }
                    }
                    if skipped > 0 {
                        p { class: "batch-muted",
                            "{skipped} saved mapping(s) could not be read and were left out."
                        }
                    }
                },
                step.can_continue(),
                step.continue_blocker(),
            )
        }
    };
    rsx! {
        section { class: "batch-step", "aria-label": "Choose a template",
            if let Some(name) = dropped {
                DroppedBanner { name, on_choose: move |()| on_event.call(TemplateEvent::ChooseDropped) }
            }
            div { class: "batch-heading",
                FocusHeading { title: "Choose a template" }
                span { class: "batch-step-note", "Step 2 of 5." }
            }
            div { class: "batch-file",
                span { class: "batch-badge", "{file.format.label()}" }
                span { class: "batch-name", "{file.file_name}" }
                span { class: "batch-muted", "{file.facts_line()}" }
                button { class: "btn", id: "tpl-change-file", r#type: "button", onclick: move |_| on_event.call(TemplateEvent::Back), "Change file" }
            }
            p { class: "batch-muted",
                "Columns: "
                for (i, name) in file.columns.iter().take(12).enumerate() {
                    span { key: "{i}", class: "batch-chip", "{name}" }
                }
                if file.columns.len() > 12 {
                    " and {file.columns.len() - 12} more"
                }
            }
            {body}
            p { class: "batch-muted", "This repeats one template for every row of the file." }
            div { class: "batch-foot",
                button { class: "btn", id: "tpl-back", r#type: "button", onclick: move |_| on_event.call(TemplateEvent::Back), "Back" }
                if let Some(blocker) = blocker {
                    span { class: "batch-muted", "{blocker}" }
                }
                button {
                    class: "btn primary",
                    id: "tpl-next",
                    r#type: "button",
                    disabled: !can_continue,
                    onclick: move |_| on_event.call(TemplateEvent::Next),
                    "Continue to columns"
                }
            }
        }
    }
}
