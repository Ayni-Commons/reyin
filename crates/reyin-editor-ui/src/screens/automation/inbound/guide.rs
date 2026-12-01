//! The fixed text of the screen: how a shop reaches this computer, and what to do in the
//! shop. Both are built from constants of this program ([`Guidance`], [`SetupSteps`]) and take
//! nothing from the service, so nothing the service says can get into them (tests
//! `guidance_is_fixed_text_and_names_the_tunnel_provider_risk` and `guidance_takes_no_service_text`).

use dioxus::prelude::*;
use reyin_editor_core::screens::automation::inbound_model::{Guidance, ListenerChip, SetupSteps};

/// How a shop reaches this computer.
#[component]
pub(crate) fn GuidanceView(chip: ListenerChip) -> Element {
    let guide = Guidance::for_listener(chip);
    rsx! {
        section { class: "inb-guide", "aria-labelledby": "inb-guide-title",
            h3 { id: "inb-guide-title", class: "conn-guide-title", "{guide.heading}" }
            p { "{guide.intro}" }
            ul { class: "inb-ways",
                for (index , way) in guide.ways.iter().enumerate() {
                    li { key: "{index}",
                        p { class: "inb-way-title", "{way.title}" }
                        p { class: "screen-note", "{way.text}" }
                    }
                }
            }
        }
    }
}

/// What to do in the shop, once.
#[component]
pub(crate) fn SetupStepsView() -> Element {
    let steps = SetupSteps::standard();
    rsx! {
        section { class: "inb-guide", "aria-labelledby": "inb-steps-title",
            h4 { id: "inb-steps-title", class: "inb-card-title", "{steps.heading}" }
            ol { class: "conn-guide-steps",
                for (index , step) in steps.steps.iter().enumerate() {
                    li { key: "{index}", "{step}" }
                }
            }
        }
    }
}
