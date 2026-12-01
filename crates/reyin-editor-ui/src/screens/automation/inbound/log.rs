//! The delivery log of one connection: the accepted messages, newest first, with the
//! time, the delivery id, the event, the result and what happened. A page is 25 rows; "Load more"
//! reads the next; the screen keeps at most 1,000 rows and says when older ones are not loaded.
//! No message content is in the log (the call returns none).

use dioxus::prelude::*;
use reyin_editor_core::screens::automation::hub::format_utc;
use reyin_editor_core::screens::automation::inbound_model::{
    InboundAction, LOG_CAPPED, LOG_NOTE, LogModel, LogState, size_words,
};

/// The log.
#[component]
pub(crate) fn LogPane(log: LogModel, on_event: EventHandler<InboundAction>) -> Element {
    let state = log.state();
    let reason = state.reason();
    let more = log.next().is_some();
    let capped = log.capped();
    rsx! {
        section { class: "inb-log", "aria-label": "Delivery log",
            h4 { class: "inb-card-title", "Delivery log" }
            p { class: "screen-note", "{LOG_NOTE}" }
            match state {
                LogState::Loading => rsx! {
                    p { class: "screen-note", role: "status",
                        if let Some(reason) = &reason {
                            "{reason}"
                        }
                    }
                },
                LogState::Empty => rsx! {
                    p { class: "hub-empty",
                        if let Some(reason) = &reason {
                            "{reason}"
                        }
                    }
                },
                LogState::Error(_) => rsx! {
                    div { class: "hub-error", role: "alert",
                        p {
                            if let Some(reason) = &reason {
                                "{reason}"
                            }
                        }
                        button {
                            class: "primary",
                            r#type: "button",
                            onclick: move |_| on_event.call(InboundAction::ReloadLog),
                            "Try again"
                        }
                    }
                },
                LogState::Rows => rsx! {},
            }
            if !log.rows().is_empty() {
                div { class: "flow-table-wrap",
                    table { class: "flow-table",
                        thead {
                            tr {
                                th { scope: "col", "Time" }
                                th { scope: "col", "Delivery" }
                                th { scope: "col", "Event" }
                                th { scope: "col", "Result" }
                                th { scope: "col", "What happened" }
                            }
                        }
                        tbody {
                            for (index , row) in log.rows().iter().enumerate() {
                                tr { key: "{index}",
                                    td { "{format_utc(row.received_at)}" }
                                    td {
                                        code { class: "screen-text", "{row.id}" }
                                    }
                                    td { class: "screen-text", "{row.topic}" }
                                    td {
                                        span { class: "chip chip-{row.state.tone()}", "{row.state.label()}" }
                                    }
                                    td {
                                        p { class: "inb-what", "{row.state.sentence()}" }
                                        p { class: "screen-note",
                                            "{size_words(row.body_bytes)} \u{b7} fingerprint "
                                            span { class: "screen-text", "{row.hash_short}" }
                                        }
                                        if let Some(word) = row.state.detail() {
                                            details { class: "inb-details",
                                                summary { "Details" }
                                                p { class: "screen-text", "{word}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if more {
                button {
                    id: "inb-log-more",
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_event.call(InboundAction::MoreLog),
                    "Load more"
                }
            }
            if capped {
                p { class: "screen-note", role: "status", "{LOG_CAPPED}" }
            }
        }
    }
}
