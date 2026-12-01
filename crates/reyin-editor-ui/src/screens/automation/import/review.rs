//! The review step of the import wizard: what the flow can do, in the words of the
//! service's own summary, and what it adds to the revision that is stored. Nothing here is
//! computed by the screen except the difference (`ReviewSummary::difference_from`, pure and
//! tested); every text is a `DisplayText`.

use super::ImportEvent;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::import::{
    Difference, QR_NOTICE, ReviewSummary, ReviewView,
};

/// The review's leaving button: with a stored revision, "Keep the old one" removes this held draft
/// (the stored one stays); without one, "Not now" only leaves, and the draft stays held for later.
pub(crate) fn leave_choice(review: &ReviewView) -> (&'static str, ImportEvent) {
    if review.running.is_some() {
        ("Keep the old one", ImportEvent::KeepOld)
    } else {
        ("Not now", ImportEvent::Leave)
    }
}

/// The review.
#[component]
pub(crate) fn ReviewBlock(
    review: ReviewView,
    busy: bool,
    on_event: EventHandler<ImportEvent>,
) -> Element {
    let summary = review.summary.clone();
    let places = summary.destination_count();
    let (leave_word, leave_event) = leave_choice(&review);
    rsx! {
        h3 { class: "conn-detail-title screen-text", "{review.name}" }
        p { class: "screen-note", "Revision {review.revision}" }
        if let Some(running) = review.running {
            p { class: "hist-awaiting",
                "Revision {running} of this flow "
                if review.running_on {
                    "is on and keeps running until you approve this one. Approving stores this revision switched off: turn the flow on again afterwards."
                } else {
                    "is stored. This revision is stored beside it and is switched off."
                }
            }
        }
        TriggerLine { summary: summary.clone() }
        div { class: "hist-awaiting imp-places",
            p { class: "imp-problem-title",
                if places == 1 {
                    "This flow will contact 1 address."
                } else {
                    "This flow will contact {places} addresses."
                }
            }
            if places > 0 {
                p { class: "screen-note", "It can only reach these, and only through the connection named beside each." }
                ul { class: "imp-checks",
                    for (index , place) in summary.destinations.iter().enumerate() {
                        li { key: "{index}",
                            span { class: "screen-text", "{place.alias}" }
                            for (n , request) in place.requests.iter().enumerate() {
                                span {
                                    key: "{n}",
                                    class: "screen-text hist-step-id imp-name",
                                    "{request}"
                                }
                            }
                            if review.difference.new_places.contains(&place.alias) {
                                " "
                                span { class: "chip chip-attention", "New" }
                            }
                        }
                    }
                }
            }
        }
        UseBlock { summary: summary.clone() }
        if !review.difference.is_empty() && !review.difference.against_nothing {
            DifferenceBlock { difference: review.difference.clone() }
        }
        if summary.more {
            p { class: "screen-note",
                "This flow has more entries in some list than are shown here: each list shows the first 50, and the window that asks you to approve says \"50 or more\" for such a count."
            }
        }
        if summary.prints {
            p { class: "screen-note", "{QR_NOTICE}" }
        }
        div { class: "flow-actions",
            button {
                id: "imp-approve",
                class: "primary",
                r#type: "button",
                disabled: busy,
                onclick: move |_| on_event.call(ImportEvent::Approve),
                "Approve\u{2026}"
            }
            button {
                id: "imp-back",
                class: "text-button",
                r#type: "button",
                disabled: busy,
                onclick: move |_| on_event.call(ImportEvent::Back),
                "Back"
            }
            button {
                id: "imp-keep",
                class: "text-button",
                r#type: "button",
                disabled: busy,
                onclick: move |_| on_event.call(leave_event.clone()),
                "{leave_word}"
            }
        }
        p { class: "screen-note",
            "Approving opens a window of its own that shows the counts above. Only that window can approve the flow."
        }
    }
}

/// What starts the flow.
#[component]
fn TriggerLine(summary: ReviewSummary) -> Element {
    let Some(trigger) = summary.trigger else {
        return rsx! {};
    };
    rsx! {
        p { class: "screen-note imp-trigger",
            "Starts when: "
            span { class: "screen-text", "{trigger.kind}" }
            if let Some(connection) = &trigger.connection {
                ", from "
                span { class: "screen-text", "{connection}" }
            }
            if let Some(topic) = &trigger.topic {
                ", "
                span { class: "screen-text", "{topic}" }
            }
            if let Some(every) = trigger.every_secs {
                ", every {every} seconds"
            }
        }
    }
}

/// What the flow may use and send.
#[component]
fn UseBlock(summary: ReviewSummary) -> Element {
    rsx! {
        section { class: "inb-card", "aria-label": "What it may use",
            h4 { class: "inb-card-title", "What it may use" }
            dl { class: "conn-facts",
                dt { "Label designs" }
                dd {
                    if summary.templates.is_empty() {
                        "None"
                    }
                    for (index , name) in summary.templates.iter().enumerate() {
                        span { key: "{index}", class: "screen-text imp-name", "{name}" }
                    }
                }
                dt { "Printers" }
                dd {
                    if summary.printers.is_empty() {
                        "None"
                    }
                    for (index , name) in summary.printers.iter().enumerate() {
                        span { key: "{index}", class: "screen-text imp-name", "{name}" }
                    }
                }
                dt { "Fields it sends out" }
                dd {
                    if summary.outbound.is_empty() {
                        "None"
                    }
                    for (index , (place , path)) in summary.outbound.iter().enumerate() {
                        span { key: "{index}", class: "screen-text imp-name",
                            "{path} \u{2192} {place}"
                        }
                    }
                }
                dt { "Steps" }
                dd {
                    if summary.step_kinds.is_empty() {
                        "None"
                    }
                    for (index , (kind , count)) in summary.step_kinds.iter().enumerate() {
                        span { key: "{index}", class: "screen-text imp-name", "{kind} \u{d7} {count}" }
                    }
                }
                if summary.prints {
                    dt { "Limits" }
                    dd {
                        if let Some(cap) = summary.max_prints_per_run {
                            "Per run {cap}. "
                        } else {
                            "No limit of its own per run. "
                        }
                        "The computer's own limits apply too, and a flow cannot raise them."
                    }
                    dt { "Copies" }
                    dd {
                        "{summary.copies_total} in all"
                        for (index , line) in summary.print_steps.iter().enumerate() {
                            span { key: "{index}", class: "screen-text imp-name",
                                "{line.step}: {line.copies}"
                            }
                        }
                    }
                }
                if !summary.notifications.is_empty() {
                    dt { "Notifications" }
                    dd {
                        for (index , note) in summary.notifications.iter().enumerate() {
                            span { key: "{index}", class: "screen-text imp-name",
                                "{note.step} \u{2192} {note.connection}: {note.message}"
                            }
                        }
                    }
                }
                if !summary.renamed.is_empty() {
                    dt { "Connected as" }
                    dd {
                        for (index , (flow_name , yours)) in summary.renamed.iter().enumerate() {
                            span { key: "{index}", class: "screen-text imp-name",
                                "{flow_name} \u{2192} {yours}"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// What the flow adds to the stored revision.
#[component]
fn DifferenceBlock(difference: Difference) -> Element {
    rsx! {
        section { class: "hist-awaiting", "aria-label": "What is new",
            p { class: "imp-problem-title", "What is new since the stored revision" }
            ul { class: "imp-checks",
                for (index , place) in difference.new_places.iter().enumerate() {
                    li { key: "pl{index}",
                        "A new address: "
                        span { class: "screen-text", "{place}" }
                    }
                }
                for (index , (place , request)) in difference.new_requests.iter().enumerate() {
                    li { key: "rq{index}",
                        "A new request to "
                        span { class: "screen-text", "{place}" }
                        ": "
                        span { class: "screen-text hist-step-id", "{request}" }
                    }
                }
                for (index , name) in difference.new_printers.iter().enumerate() {
                    li { key: "pr{index}",
                        "A new printer: "
                        span { class: "screen-text", "{name}" }
                    }
                }
                for (index , name) in difference.new_templates.iter().enumerate() {
                    li { key: "tp{index}",
                        "A new label design: "
                        span { class: "screen-text", "{name}" }
                    }
                }
                for (index , (place , path)) in difference.new_fields.iter().enumerate() {
                    li { key: "fl{index}",
                        "A new field sent out: "
                        span { class: "screen-text", "{path} \u{2192} {place}" }
                    }
                }
                if let Some((before , now)) = difference.copies {
                    li { "Copies in all: {before} before, {now} now" }
                }
            }
        }
    }
}
