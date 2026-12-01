//! The availability panel every workspace shell starts with: while checking a short note, and for
//! an unavailable surface its reason and its one action, never a half-working empty list (UI plan,
//! section 3).

use crate::ui::empty::EmptyState;
use dioxus::prelude::*;
use reyin_editor_core::screens::{ActionKind, Availability, HelpTopic};

/// The explanation behind a "show help" action. Fixed sentences of this program.
pub(crate) const fn help_text(topic: HelpTopic) -> &'static str {
    match topic {
        HelpTopic::DesktopApp => {
            "Batch printing and automation come with the Reyin desktop app. This version does not include them: the web version cannot read files from your computer or run in the background."
        }
        HelpTopic::TurnOnAutomation => {
            "Automation is part of Reyin's background service. It is off until you turn it on in the service's settings; nothing runs by itself until then."
        }
        HelpTopic::Platform => {
            "Automation works on macOS and Linux today. Batch printing from a file works on every desktop system."
        }
    }
}

/// The explanation behind a "show help" action. For "automation is switched off" it also offers
/// Check again: the switch is a setting of the background service, outside this program, so
/// once the person has changed it they come back here and ask again.
#[component]
fn HelpNote(topic: HelpTopic, on_check: EventHandler<()>) -> Element {
    rsx! {
        p { class: "screen-help", role: "note", "{help_text(topic)}" }
        if topic == HelpTopic::TurnOnAutomation {
            button {
                class: "text-button",
                r#type: "button",
                onclick: move |_| on_check.call(()),
                "Check again"
            }
        }
    }
}

/// The panel for a workspace that is not ready: the heading, the reason, and the action.
#[component]
pub(crate) fn AvailabilityPanel(
    heading: &'static str,
    availability: Availability,
    on_action: EventHandler<ActionKind>,
) -> Element {
    let mut help = use_signal(|| None::<HelpTopic>);
    // Set when the person pressed "Check again": the button goes away while the panel checks, so the
    // keyboard is handed to the status note instead of being lost.
    let mut asked = use_signal(|| false);
    if availability == Availability::Checking {
        return rsx! {
            section { class: "screen-status", "aria-labelledby": "screen-status-title",
                h1 { id: "screen-status-title", class: "screen-title", "{heading}" }
                p {
                    id: "screen-status-note",
                    class: "screen-note",
                    role: "status",
                    tabindex: "-1",
                    onmounted: move |e| {
                        if asked() {
                            let note = e.data();
                            spawn(async move {
                                let _ = note.set_focus(true).await;
                            });
                        }
                    },
                    "{availability.reason()}"
                }
            }
        };
    }
    let action = availability.action();
    rsx! {
        section { class: "screen-status",
            // The empty state draws an h2; every screen has one h1.
            h1 { class: "sr-only", "{heading}" }
            EmptyState {
                heading: heading.to_string(),
                body: availability.reason().to_string(),
                primary_label: action.map(|a| a.label.to_string()).unwrap_or_default(),
                primary: action.map(|a| {
                    EventHandler::new(move |()| match a.kind {
                        ActionKind::ShowHelp(topic) => help.set(Some(topic)),
                        ActionKind::CheckAgain => {
                            asked.set(true);
                            on_action.call(a.kind);
                        }
                    })
                }),
            }
            if let Some(topic) = help() {
                HelpNote {
                    topic,
                    on_check: move |()| {
                        asked.set(true);
                        on_action.call(ActionKind::CheckAgain);
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Props, Clone, PartialEq)]
    struct Case {
        topic: HelpTopic,
    }

    fn note(case: Case) -> Element {
        rsx! { HelpNote { topic: case.topic, on_check: |()| {} } }
    }

    #[test]
    fn only_the_switched_off_help_offers_check_again() {
        for (topic, offers) in [
            (HelpTopic::TurnOnAutomation, true),
            (HelpTopic::DesktopApp, false),
            (HelpTopic::Platform, false),
        ] {
            let mut dom = VirtualDom::new_with_props(note, Case { topic });
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            assert!(html.contains(help_text(topic).split(' ').next().unwrap_or("")));
            assert_eq!(html.contains("Check again"), offers, "{topic:?}: {html}");
        }
    }
}
