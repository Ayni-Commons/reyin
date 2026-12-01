//! One connection's page: the lines above it, what the listener is doing, the address a
//! shop posts to, the counters, the backup check, the setup steps and the delivery log. Read only:
//! the only buttons are Close details and the ones of the log (Load more, Try again).
//!
//! The address is text in a `code` element: never a link, never an attribute (a test walks the
//! rendered page for it). Everything that came from the service is a text node.

use super::{LogPane, OpenView, SetupStepsView};
use reyin_editor_core::screens::automation::inbound_model::REASON_LABELS;

/// The words of the daemon's `auth` class (the first reason label).
const AUTH_LABEL: &str = REASON_LABELS[0].1;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::inbound_model::{
    AUTH_NOTE, AddressLine, COUNTERS_NOT_REPORTED, COUNTERS_NOTE, Counters, InboundAction,
    LABEL_ACCEPTED, LABEL_DUPLICATE, LABEL_LAST_VERIFIED, LABEL_TURNED_AWAY, LABEL_WAITING,
    NoticeKind, PollingCard,
};

/// The counters of a connection.
#[component]
fn CountersBlock(counters: Option<Counters>, read_note: Option<String>) -> Element {
    rsx! {
        section { class: "inb-card", "aria-label": "Counters",
            h4 { class: "inb-card-title", "Counters" }
            if let Some(counters) = counters {
                p { class: "screen-note", "{COUNTERS_NOTE}" }
                if let Some(note) = read_note {
                    p { class: "screen-note", "{note}" }
                }
                dl { class: "inb-counters",
                    dt { "{LABEL_ACCEPTED}" }
                    dd { "{counters.accepted}" }
                    dt { "{LABEL_DUPLICATE}" }
                    dd { "{counters.duplicate}" }
                    dt { "{LABEL_WAITING}" }
                    dd { "{counters.waiting_words()}" }
                    dt { "{LABEL_TURNED_AWAY}" }
                    dd {
                        "{counters.turned_away}"
                        if !counters.reasons.is_empty() {
                            ul { class: "conn-list-plain",
                                for (index , line) in counters.reasons.iter().enumerate() {
                                    li { key: "{index}", "{line.label}: {line.value}" }
                                }
                            }
                            if counters.reasons.iter().any(|l| l.label == AUTH_LABEL) {
                                p { class: "screen-note", "{AUTH_NOTE}" }
                            }
                        }
                    }
                    dt { "{LABEL_LAST_VERIFIED}" }
                    dd {
                        if let Some(at) = counters.last_verified {
                            "{at}"
                        } else {
                            "Never"
                        }
                    }
                }
            } else {
                p { class: "screen-note", "{COUNTERS_NOT_REPORTED}" }
            }
        }
    }
}

/// The backup check by asking the shop.
#[component]
fn PollingBlock(card: PollingCard) -> Element {
    let on = card.is_on();
    rsx! {
        section { class: "inb-card", "aria-label": "Backup check",
            div { class: "hub-bar",
                h4 { class: "inb-card-title", "Backup check by asking the shop" }
                if matches!(card, PollingCard::Checks(_)) {
                    if on {
                        span { class: "chip chip-on", "On" }
                    } else {
                        span { class: "chip chip-off", "Off" }
                    }
                }
            }
            p { class: "screen-note",
                "If a shop message gets lost, Reyin asks the shop for recent orders. The same order never prints twice."
            }
            match card {
                PollingCard::NotReadable(sentence) | PollingCard::Off(sentence) => rsx! {
                    p { "{sentence}" }
                },
                PollingCard::Checks(lines) => rsx! {
                    ul { class: "inb-checks",
                        for (index , line) in lines.iter().enumerate() {
                            li { key: "{index}", class: "inb-check",
                                p { class: "inb-check-head",
                                    span { class: "screen-text conn-name", "{line.topic}" }
                                    " "
                                    span { class: "screen-note", "{line.what}" }
                                }
                                if let Some(every) = &line.every {
                                    p { "{every}" }
                                }
                                p { "{line.state}" }
                                if let Some(last) = &line.last_success {
                                    p { "{last}" }
                                }
                                if let Some(failures) = &line.failures {
                                    p { "{failures}" }
                                }
                                if let Some(error) = &line.last_error {
                                    p {
                                        "Last problem: "
                                        span { class: "screen-text", "{error}" }
                                    }
                                }
                            }
                        }
                    }
                },
            }
        }
    }
}

/// The page of the open connection.
#[component]
pub(crate) fn EndpointPane(open: OpenView, on_event: EventHandler<InboundAction>) -> Element {
    let OpenView {
        endpoint,
        log,
        read_note,
    } = open;
    let listening = endpoint.chip.listening();
    let has_url = matches!(endpoint.address, AddressLine::Url(_));
    rsx! {
        section { id: "inb-detail", class: "inb-detail", "aria-label": "Endpoint details",
            div { class: "hub-bar",
                h3 { class: "conn-detail-title screen-text", "Shop events: {endpoint.name}" }
                button {
                    id: "inb-close",
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_event.call(InboundAction::Close),
                    "Close details"
                }
            }
            div { class: "conn-chips",
                span { class: "chip chip-{endpoint.chip.tone()}", "{endpoint.chip.label()}" }
            }
            if let Some(word) = &endpoint.state_word {
                details { class: "inb-details",
                    summary { "Details" }
                    p { class: "screen-text", "The service reported the state: {word}" }
                }
            }
            for (index , notice) in endpoint.notices.iter().enumerate() {
                div {
                    key: "{index}",
                    class: "inb-notice inb-notice-{notice.tone}",
                    role: if notice.tone == "attention" { "alert" } else { "status" },
                    p { "{notice.text}" }
                    if matches!(notice.kind, NoticeKind::SecretNotFound | NoticeKind::ManyTurnedAway) {
                        button {
                            class: "text-button",
                            r#type: "button",
                            onclick: move |_| on_event.call(InboundAction::OpenConnections),
                            "Go to Connections"
                        }
                    }
                }
            }
            dl { class: "inb-facts",
                dt { "Kind" }
                dd { class: "screen-text", "{endpoint.kind}" }
                dt { "Address on this computer" }
                dd {
                    match &endpoint.address {
                        AddressLine::Url(text) => rsx! {
                            code { class: "inb-address", "{text}" }
                        },
                        AddressLine::BindOnly(text) => rsx! {
                            "The listener's own address is "
                            code { class: "inb-address", "{text}" }
                            ". Reyin cannot turn it into an address for a shop."
                        },
                        AddressLine::Unavailable(sentence) => rsx! { "{sentence}" },
                    }
                }
                if let Some(bind) = &endpoint.listens_on {
                    dt { "Listening on" }
                    dd {
                        code { class: "inb-address", "{bind}" }
                    }
                }
                if let Some(cert) = &endpoint.certificate {
                    dt { "Certificate" }
                    dd { "{cert}" }
                }
                dt { "Checked with" }
                dd { "A signature made with this connection's secret. A message that does not match is turned away." }
                dt { "Secret" }
                dd { "{endpoint.check.sentence()}" }
            }
            if !endpoint.service_warnings.is_empty() {
                div { class: "inb-notice inb-notice-attention", role: "alert",
                    p { "The service reports:" }
                    ul { class: "conn-list-plain",
                        for (index , warning) in endpoint.service_warnings.iter().enumerate() {
                            li { key: "{index}", class: "screen-text", "{warning}" }
                        }
                    }
                }
            }
            CountersBlock { counters: endpoint.counters.clone(), read_note }
            PollingBlock { card: endpoint.polling.clone() }
            if listening && has_url {
                SetupStepsView {}
            }
            if let Some(log) = log {
                LogPane { log, on_event }
            }
        }
    }
}
