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

/// The steps behind "How to start it" when the background service cannot be reached.
pub(crate) const START_SERVICE_STEPS: &str = "The app and the background service cannot both start on the same data folder, so the service has to start first. Quit Reyin, start the service (the command is reyind; docs/guides/daemon.md in the Reyin source explains it), wait a moment, then open Reyin again. Reyin then reaches the service, and Automations opens.";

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
            // A plain disclosure, not a second action: the panel keeps its one button.
            if availability == Availability::DaemonNotRunning {
                details { id: "start-service-help", class: "screen-help",
                    summary { "How to start it" }
                    p { "{START_SERVICE_STEPS}" }
                }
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

    #[derive(Props, Clone, PartialEq)]
    struct Panel {
        availability: Availability,
    }

    fn panel(case: Panel) -> Element {
        rsx! { AvailabilityPanel { heading: "Automations", availability: case.availability, on_action: |_| {} } }
    }

    #[test]
    fn a_service_that_cannot_be_reached_names_the_next_step_and_offers_help() {
        let mut dom = VirtualDom::new_with_props(
            panel,
            Panel {
                availability: Availability::DaemonNotRunning,
            },
        );
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("quit Reyin, start the service, then open Reyin again"),
            "{html}"
        );
        assert!(html.contains("How to start it"), "{html}");
        assert!(html.contains("the service has to start first"), "{html}");
        // The panel still has its one button.
        assert_eq!(html.matches("<button").count(), 1, "{html}");
        assert!(html.contains("Check again"), "{html}");
    }

    #[test]
    fn the_other_states_have_no_start_help() {
        for state in [Availability::FeatureOff, Availability::NotOnThisPlatform] {
            let mut dom = VirtualDom::new_with_props(
                panel,
                Panel {
                    availability: state,
                },
            );
            dom.rebuild_in_place();
            assert!(
                !dioxus_ssr::render(&dom).contains("How to start it"),
                "{state:?}"
            );
        }
    }
}
