//! The import review on screen: what is in the pack file, before anything is saved.
//!
//! The file is hostile until the person approves it in a window of the operating system. Everything
//! shown here was built by the host from the parsed pack and is a cleaned text node; the code of the
//! canonical bytes is shown in full, in groups of eight, and the window repeats it.

use super::PackEvent;
use super::library::LibEvent;
use dioxus::prelude::*;
use reyin_editor_core::screens::pack::import::{ImportState, NOTHING_PRINTED_SENTENCE, PackReview};

/// The id of the review's root.
pub(crate) const IMPORT_ID: &str = "pk-import";

/// The import screens.
#[component]
pub(crate) fn ImportView(
    state: ImportState,
    narrow: bool,
    on_event: EventHandler<PackEvent>,
) -> Element {
    let layout = if narrow {
        "pk-import narrow"
    } else {
        "pk-import"
    };
    rsx! {
        div { id: "{IMPORT_ID}", class: "{layout}",
            h2 { id: "pk-import-title", tabindex: "-1", "{state.heading()}" }
            p { class: "pk-lead", "{state.line()}" }
            match &state {
                ImportState::Idle => rsx! {
                    div { class: "pk-nav",
                        button { class: "secondary", r#type: "button",
                            onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::ImportClose)), "Back" }
                        button { class: "primary", r#type: "button",
                            onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::ImportChoose)), "Choose a pack file\u{2026}" }
                    }
                },
                ImportState::Reading => rsx! {
                    p { role: "status", "Reading the file\u{2026}" }
                },
                ImportState::Review(review) => rsx! {
                    ReviewBody { review: (**review).clone() }
                    div { class: "pk-nav",
                        button { class: "secondary", r#type: "button",
                            onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::ImportCancel)), "Do not save it" }
                        button { class: "primary", r#type: "button",
                            onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::ImportConfirm)), "Save this pack\u{2026}" }
                    }
                },
                ImportState::Problem(problem) => rsx! {
                    p { class: "pk-bad", role: "alert", "{problem.sentence()}" }
                    if let Some(place) = problem.pointer() {
                        p { class: "pk-sub", "Where: {place}" }
                    }
                    div { class: "pk-nav",
                        button { class: "secondary", r#type: "button",
                            onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::ImportClose)), "Back" }
                        button { class: "primary", r#type: "button",
                            onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::ImportChoose)), "Choose another file\u{2026}" }
                    }
                },
                ImportState::Done(done) => rsx! {
                    p { class: "pk-ok", role: "status", "\u{201c}{done.name}\u{201d} is saved." }
                    dl { class: "pk-facts",
                        div { dt { "Saved as" } dd { "{done.id}" } }
                        div { dt { "Code (SHA-256)" } dd { class: "pk-digest", "{done.digest_groups()}" } }
                    }
                    if let Some(sentence) = done.kept_both_sentence() {
                        p { class: "pk-notice", "{sentence}" }
                    }
                    div { class: "pk-nav",
                        button { class: "primary", r#type: "button",
                            onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::ImportClose)), "Back to the packs" }
                    }
                },
                ImportState::Declined => rsx! {
                    div { class: "pk-nav",
                        button { class: "secondary", r#type: "button",
                            onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::ImportClose)), "Back" }
                        button { class: "primary", r#type: "button",
                            onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::ImportChoose)), "Choose a pack file\u{2026}" }
                    }
                },
            }
        }
    }
}

#[component]
fn ReviewBody(review: PackReview) -> Element {
    rsx! {
        dl { class: "pk-facts",
            div { dt { "File" } dd { "{review.file_name}" } }
            div { dt { "Size" } dd { "{review.size_bytes} bytes" } }
            div { dt { "Name" } dd { "{review.name}" } }
            div { dt { "Data" } dd { "{review.shape.label()}" } }
        }
        if let Some(d) = &review.description {
            p { "{d}" }
        }
        if !review.group_columns.is_empty() {
            p { class: "pk-sub", "Group columns:"
                for (i, c) in review.group_columns.iter().enumerate() {
                    span { key: "{i}", class: "pk-chip", " {c}" }
                }
            }
        }
        section { "aria-label": "Labels in the pack",
            h3 { "Labels in the pack" }
            ul { class: "pk-review-members",
                for (i, m) in review.members.iter().enumerate() {
                    li { key: "{i}",
                        strong { "{m.title}" }
                        " \u{2014} {m.repeat.label()}; printer role {m.role}"
                        br {}
                        span { class: "pk-sub", "Label design {m.template}: {m.template_sentence()}" }
                    }
                }
            }
        }
        if review.constants > 0 {
            p { class: "pk-sub", "Fixed values: {review.constants} (fields:"
                for (i, k) in review.constant_keys.iter().enumerate() {
                    span { key: "{i}", class: "pk-chip", " {k}" }
                }
                ")"
            }
        }
        if review.key_prompts > 0 {
            p { class: "pk-notice", "This pack asks for {review.key_prompts} key(s) when you print. A key is never saved." }
        }
        if !review.key_fields.is_empty() {
            section { class: "pk-notice", "aria-label": "Key fields filled from columns",
                p { "This pack fills key fields from columns of your data. A key is printed from the data and never saved:" }
                ul {
                    for (i, s) in review.key_fields.iter().enumerate() {
                        li { key: "{i}", "{s.label}: field {s.variable} from column {s.column}" }
                    }
                }
            }
        }
        if !review.key_templates.is_empty() {
            p { class: "pk-notice", "This pack uses key label designs:"
                for (i, t) in review.key_templates.iter().enumerate() {
                    span { key: "{i}", class: "pk-chip", " {t}" }
                }
            }
        }
        if review.has_signature {
            p { class: "pk-sub", "It remembers the columns of the file it was made for." }
        }
        if let Some(sentence) = review.keep_both_sentence() {
            p { class: "pk-notice", "{sentence}" }
        }
        p { class: "pk-sub", "{NOTHING_PRINTED_SENTENCE}" }
        p { class: "pk-digest-label", "Code of this pack (SHA-256):" }
        p { class: "pk-digest", "aria-label": "SHA-256 of the pack", "{review.digest_groups()}" }
    }
}
