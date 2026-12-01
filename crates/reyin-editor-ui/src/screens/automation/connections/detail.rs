//! One connection in detail: what the service reports, the status chips, each secret as
//! present or missing (never its value), the addresses it may call, and the note about presets.
//! Read only: there is no control here that changes anything.

use dioxus::prelude::*;
use reyin_editor_core::screens::ApiErrorKind;
use reyin_editor_core::screens::automation::connections::ConnectionDetail;
use reyin_editor_core::screens::automation::connections_model::{
    ConnectionsAction, Detail, HostsLine, PRESET_NOTE, flows_count,
};
use reyin_editor_core::screens::automation::model::ConnectionView;

/// The facts of a connection that was read.
#[component]
fn Facts(
    detail: ConnectionDetail,
    row: ConnectionView,
    on_event: EventHandler<ConnectionsAction>,
) -> Element {
    let quarantined = row.quarantined.or(detail.quarantined);
    let chips = detail.chips(&row.row, row.quarantined);
    let flows = flows_count(row.row.flows);
    let queue = row.queue_line();
    rsx! {
        div { class: "conn-chips",
            for chip in chips {
                span { class: "chip chip-{chip.tone}", "{chip.label}" }
            }
        }
        dl { class: "conn-facts",
            dt { "Kind" }
            dd { class: "screen-text", "{detail.preset}" }
            dt { "Messages arrive at" }
            dd { class: "screen-text", "{detail.route}" }
            dt { "Used by" }
            dd {
                "{flows}"
                if !detail.topics.is_empty() {
                    ul { class: "conn-list-plain",
                        for (index , topic) in detail.topics.iter().enumerate() {
                            li { key: "{index}", class: "screen-text", "{topic}" }
                        }
                    }
                }
            }
            dt { "Secrets" }
            dd {
                if detail.credentials.is_empty() && detail.credentials_unreported {
                    "The service does not report which secrets this connection uses."
                } else if detail.credentials.is_empty() {
                    "This connection refers to no secret."
                } else {
                    ul { class: "conn-list-plain",
                        for (index , credential) in detail.credentials.iter().enumerate() {
                            li { key: "{index}",
                                span { class: "screen-text", "{credential.label}" }
                                if credential.secret_present {
                                    " \u{2013} present"
                                } else {
                                    " \u{2013} missing"
                                }
                            }
                        }
                    }
                }
            }
            dt { "Addresses it may call" }
            dd {
                match detail.hosts_line() {
                    HostsLine::NotReported(sentence) => rsx! { "{sentence}" },
                    HostsLine::Listed(hosts) => rsx! {
                        ul { class: "conn-list-plain",
                            for (index , host) in hosts.iter().enumerate() {
                                li { key: "{index}", class: "screen-text", "{host}" }
                            }
                        }
                    },
                }
            }
        }
        if quarantined == Some(true) {
            div { class: "conn-quarantine",
                p {
                    "This connection is quarantined. Its deliveries are recorded but not printed."
                    if let Some(queue) = queue {
                        " {queue}."
                    }
                    " It is released from the Flows tab."
                }
                button {
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_event.call(ConnectionsAction::OpenFlows),
                    "Go to Flows"
                }
            }
        }
        p { class: "screen-note", "{PRESET_NOTE}" }
    }
}

/// The pane of the open connection.
#[component]
pub(crate) fn DetailPane(
    detail: Detail,
    row: Option<ConnectionView>,
    on_event: EventHandler<ConnectionsAction>,
) -> Element {
    let name = row.as_ref().map(|r| r.row.name.clone());
    let retry = row.as_ref().map(|r| r.row.id.clone());
    rsx! {
        section { id: "conn-detail", class: "conn-detail", "aria-label": "Connection details",
            div { class: "hub-bar",
                h3 { class: "conn-detail-title screen-text",
                    if let Some(name) = name {
                        "{name}"
                    }
                }
                button {
                    id: "conn-close",
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_event.call(ConnectionsAction::Close),
                    "Close details"
                }
            }
            match detail {
                Detail::Closed => rsx! {},
                Detail::Loading(_) => rsx! {
                    p { class: "screen-note", role: "status", "Reading this connection\u{2026}" }
                },
                Detail::Failed(_, kind) => rsx! {
                    div { class: "hub-error", role: "alert",
                        p { "{kind_sentence(kind)}" }
                        if let Some(id) = retry {
                            button {
                                class: "primary",
                                r#type: "button",
                                onclick: move |_| on_event.call(ConnectionsAction::Open(id.clone())),
                                "Try again"
                            }
                        }
                    }
                },
                Detail::Shown(detail) => rsx! {
                    if let Some(row) = row {
                        Facts { detail: *detail, row, on_event }
                    }
                },
            }
        }
    }
}

/// The fixed sentence of a failure.
const fn kind_sentence(kind: ApiErrorKind) -> &'static str {
    kind.sentence()
}
