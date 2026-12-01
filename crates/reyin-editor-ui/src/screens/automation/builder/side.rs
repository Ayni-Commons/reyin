//! The side of the flow builder: the checks in plain words, what the flow can reach and use, its own
//! limits, the version, and the banners (read-only, refused value, newer version).

use super::fields::{Action, Text, shown};
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::builder::{Basis, Edit, ReadOnlyReason, Refusal};
use reyin_editor_core::screens::automation::builder_checks::DiffRow;
use reyin_editor_core::screens::automation::builder_model::{BuilderNotice, Conflict};
use reyin_editor_core::screens::automation::issues::{FieldRef, IssueSeverity, IssueView};
use reyin_editor_core::screens::{ApiErrorKind, DisplayText};

/// The Checks panel: every issue as a sentence, its cause and fix, a link to the field and, for a
/// name the computer does not know, a way to pick another. The code and the service's message are
/// only in the "Details" disclosure.
#[component]
pub(super) fn IssuesPanel(
    issues: Vec<IssueView>,
    checking: bool,
    check_failed: Option<ApiErrorKind>,
    on_go: EventHandler<FieldRef>,
    on_pick: EventHandler<FieldRef>,
) -> Element {
    let errors = issues
        .iter()
        .filter(|i| i.severity == IssueSeverity::Error)
        .count();
    rsx! {
        section { class: "fb-panel", "aria-labelledby": "fb-issues-title",
            h3 { id: "fb-issues-title", class: "fb-panel-title", "Checks" }
            if let Some(kind) = check_failed {
                p { class: "fb-note", role: "status", "{kind.sentence()}" }
            }
            if issues.is_empty() {
                if checking {
                    p { class: "fb-note", role: "status", "Checking\u{2026}" }
                } else {
                    p { class: "fb-note", role: "status", "No problems found." }
                }
            } else {
                p { class: "fb-note", role: "status",
                    if errors == 0 {
                        "No errors. Warnings do not stop you from turning the flow on."
                    } else if errors == 1 {
                        "1 error to fix."
                    } else {
                        "{errors} errors to fix."
                    }
                }
                ul { class: "fb-issues",
                    for (at , issue) in issues.iter().enumerate() {
                        IssueLine { key: "{at}", at, issue: issue.clone(), on_go, on_pick }
                    }
                }
            }
        }
    }
}

/// One issue.
#[component]
fn IssueLine(
    at: usize,
    issue: IssueView,
    on_go: EventHandler<FieldRef>,
    on_pick: EventHandler<FieldRef>,
) -> Element {
    let (go_field, pick_field) = (issue.field.clone(), issue.field.clone());
    let place = issue.field.label();
    let (chip, class) = match issue.severity {
        IssueSeverity::Error => ("Error", "chip chip-attention"),
        IssueSeverity::Warning => ("Warning", "chip chip-waiting"),
    };
    let pick = issue.pick_label();
    rsx! {
        li { class: "fb-issue",
            span { class: "{class}", "{chip}" }
            p { class: "fb-issue-text", "{place}: {issue.sentence}" }
            p { class: "fb-issue-cause", "{issue.cause}" }
            p { class: "fb-issue-fix", "{issue.fix}" }
            div { class: "fb-actions",
                Action {
                    id: format!("fb-issue-{at}-go"),
                    class: "text-button",
                    label: issue.field.link_label(),
                    on_press: move |()| on_go.call(go_field.clone()),
                }
                if let Some(pick) = pick {
                    Action {
                        id: format!("fb-issue-{at}-pick"),
                        class: "text-button",
                        label: pick.to_owned(),
                        on_press: move |()| on_pick.call(pick_field.clone()),
                    }
                }
            }
            details { class: "fb-details",
                summary { "Details" }
                p { class: "screen-note",
                    "Code: "
                    span { class: "screen-text", "{issue.code}" }
                }
                if !issue.detail.is_empty() {
                    p { class: "screen-note",
                        "Message from the service: "
                        span { class: "screen-text", "{issue.detail}" }
                    }
                }
            }
        }
    }
}

/// One line of the lists of what the flow uses.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct UseLine {
    /// The name shown (cleaned).
    pub(super) name: String,
    /// The computer does not know it.
    pub(super) missing: bool,
}

/// What the flow can reach and what it may use.
#[component]
pub(super) fn UsePanel(
    connections: Vec<UseLine>,
    designs: Vec<UseLine>,
    printers: Vec<UseLine>,
    service_connections: Vec<DisplayText>,
) -> Element {
    let none = connections.is_empty() && designs.is_empty() && printers.is_empty();
    rsx! {
        section { class: "fb-panel", "aria-labelledby": "fb-reach-title",
            h3 { id: "fb-reach-title", class: "fb-panel-title", "Where this flow can reach" }
            if connections.is_empty() {
                p { class: "fb-note", "None yet" }
            } else {
                p { class: "fb-note",
                    "A flow can call only the connections it lists. Their addresses are set in the connection settings, and Reyin cannot show them here."
                }
            }
            p { class: "fb-note", "Nothing else. No wildcards. No addresses on your own network." }
            if !service_connections.is_empty() {
                p { class: "fb-note",
                    "The service lists these connections for this flow: "
                    for (at , name) in service_connections.iter().enumerate() {
                        span { key: "{at}", class: "screen-text", "{name} " }
                    }
                }
            }
        }
        section { class: "fb-panel", "aria-labelledby": "fb-use-title",
            h3 { id: "fb-use-title", class: "fb-panel-title", "What this flow may use" }
            if none {
                p { class: "fb-note", "Nothing yet." }
            }
            UseList { title: "Label designs", lines: designs }
            UseList { title: "Printers", lines: printers }
            UseList { title: "Connections", lines: connections }
        }
    }
}

#[component]
fn UseList(title: String, lines: Vec<UseLine>) -> Element {
    if lines.is_empty() {
        return rsx! {};
    }
    rsx! {
        h4 { class: "fb-list-title", "{title}" }
        ul { class: "fb-use",
            for (at , line) in lines.iter().enumerate() {
                li { key: "{at}",
                    span { class: "screen-text", "{line.name}" }
                    if line.missing {
                        span { class: "chip chip-attention", "missing" }
                    }
                }
            }
        }
    }
}

/// The flow's own limits.
#[component]
pub(super) fn LimitsPanel(
    per_run: String,
    per_day: String,
    problem: bool,
    locked: bool,
    on_edit: EventHandler<Edit>,
) -> Element {
    rsx! {
        section { class: "fb-panel", "aria-labelledby": "fb-limits-title",
            h3 { id: "fb-limits-title", class: "fb-panel-title", "Limits and asking you first" }
            Text {
                id: "fb-limits",
                label: "This flow's limit of labels per run",
                value: per_run,
                hint: "1 to 100. Empty uses the computer's limit.",
                problem,
                disabled: locked,
                on_input: move |v| on_edit.call(Edit::LimitPerRun(v)),
            }
            Text {
                id: "fb-limits-day",
                label: "This flow's limit of labels per day",
                value: per_day,
                hint: "1 to 300. Empty uses the computer's limit.",
                problem,
                disabled: locked,
                on_input: move |v| on_edit.call(Edit::LimitPerDay(v)),
            }
            p { class: "fb-note",
                "This computer has limits of its own, which also apply; Reyin cannot show their numbers here. A flow can only lower them. Batches this flow creates wait for your OK unless you add the flow to the auto-start list in settings."
            }
        }
    }
}

/// The version.
#[component]
pub(super) fn VersionPanel(basis: Basis, saved_before: bool) -> Element {
    rsx! {
        section { class: "fb-panel", "aria-labelledby": "fb-version-title",
            h3 { id: "fb-version-title", class: "fb-panel-title", "Version" }
            match (basis.stored, basis.held) {
                (Some(stored), held) => rsx! {
                    p { class: "fb-note",
                        "Revision {stored} is saved. Saving sends revision {stored + 1} for your approval; revision {stored} stays as it is until then."
                    }
                    if let Some(held) = held {
                        p { class: "fb-note", "Revision {held} is waiting for your approval." }
                    }
                },
                (None, Some(held)) => rsx! {
                    p { class: "fb-note",
                        "Revision {held} is waiting for your approval. Nothing runs from it until you approve it."
                    }
                },
                (None, None) => rsx! {
                    p { class: "fb-note",
                        if saved_before {
                            "Saved."
                        } else {
                            "Not saved yet. Saving sends the flow for your approval; nothing runs until you approve it."
                        }
                    }
                },
            }
        }
    }
}

/// The banner of a read-only screen.
#[component]
pub(super) fn ReadOnlyBanner(reason: ReadOnlyReason) -> Element {
    rsx! {
        div { class: "fb-banner fb-banner-warn", role: "status",
            p { "{reason.sentence()}" }
        }
    }
}

/// The note after a refused edit: the sentence, and for a refused credential a way to the step.
#[component]
pub(super) fn RefusalNote(refusal: Refusal, on_go: EventHandler<FieldRef>) -> Element {
    let step = match &refusal {
        Refusal::SecretValue { step, .. } => Some(*step),
        _ => None,
    };
    let letter = step.map(reyin_editor_core::screens::automation::issues::step_letter);
    rsx! {
        div { class: "fb-banner fb-banner-warn", role: "alert",
            p { "{refusal.sentence()}" }
            if let (Refusal::SecretValue { name, .. }, Some(letter)) = (&refusal, letter) {
                p { class: "screen-note",
                    "Step {letter}: a password or key was typed into "
                    span { class: "screen-text", "{name}" }
                    ". It was not kept. Use the connection instead."
                }
            }
            if let Some(step) = step {
                button {
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_go.call(FieldRef::Step(step, reyin_editor_core::screens::automation::issues::StepField::Connection)),
                    "Open the connection"
                }
            }
        }
    }
}

/// The line after a save or a turn-on.
#[component]
pub(super) fn NoticeLine(notice: BuilderNotice) -> Element {
    let held = matches!(notice, BuilderNotice::SavedHeld { .. });
    rsx! {
        p {
            class: if held { "hub-notice fb-saved" } else { "hub-notice" },
            role: "status",
            "{notice.sentence()}"
        }
    }
}

/// The banner of a newer version, with the difference.
#[component]
pub(super) fn ConflictBanner(
    conflict: Conflict,
    on_load: EventHandler<()>,
    on_keep: EventHandler<()>,
) -> Element {
    let number = conflict.newer.revision;
    rsx! {
        div { class: "fb-banner fb-banner-warn", role: "alert",
            p { class: "fb-banner-title", "Someone saved revision {number} while you were editing." }
            p { class: "screen-note",
                "The newer version is called "
                span { class: "screen-text", "{conflict.newer.title}" }
                "."
            }
            p {
                "Your changes are not saved. Yours is based on the revision you opened; the difference is below."
            }
            if !conflict.folded {
                if conflict.diff.is_empty() {
                    p { class: "screen-note", "The two versions read the same, apart from the revision." }
                } else {
                    DiffTable { rows: conflict.diff.clone() }
                }
            }
            div { class: "fb-actions",
                Action {
                    id: "fb-load-newer",
                    class: "primary",
                    label: format!("Load revision {number}"),
                    on_press: move |()| on_load.call(()),
                }
                if !conflict.folded {
                    Action {
                        id: "fb-keep-editing",
                        class: "text-button",
                        label: "Keep editing",
                        on_press: move |()| on_keep.call(()),
                    }
                }
            }
        }
    }
}

/// Yours against theirs.
#[component]
fn DiffTable(rows: Vec<DiffRow>) -> Element {
    rsx! {
        div { class: "flow-table-wrap",
            table { class: "flow-table fb-diff",
                caption { class: "sr-only", "What changed" }
                thead {
                    tr {
                        th { scope: "col", "What" }
                        th { scope: "col", "Yours" }
                        th { scope: "col", "Newer" }
                    }
                }
                tbody {
                    for (at , row) in rows.iter().enumerate() {
                        tr { key: "{at}",
                            th { scope: "row", class: "screen-text", "{row.label}" }
                            td { class: "screen-text", "{row.mine}" }
                            td { class: "screen-text", "{row.theirs}" }
                        }
                    }
                }
            }
        }
    }
}

/// The text a control shows for a name (cleaned, whole).
pub(super) fn name_of(text: &str) -> String {
    shown(text)
}
