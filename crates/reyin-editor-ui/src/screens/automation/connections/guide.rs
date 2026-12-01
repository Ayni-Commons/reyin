//! The setup guide: where a connection is defined, where its secret goes, and that the
//! service is restarted after a change. Fixed sentences of this program only: the guide is built
//! from [`SetupGuide::standard`], which takes nothing from the service.

use dioxus::prelude::*;
use reyin_editor_core::screens::automation::connections_model::SetupGuide;

/// The guide, as a section with an ordered list.
#[component]
pub(crate) fn SetupGuideView() -> Element {
    let guide = SetupGuide::standard();
    rsx! {
        section { class: "conn-guide", "aria-labelledby": "conn-guide-title",
            h3 { id: "conn-guide-title", class: "conn-guide-title", "{guide.heading}" }
            ol { class: "conn-guide-steps",
                for (index , step) in guide.steps.iter().enumerate() {
                    li { key: "{index}", "{step}" }
                }
            }
            p { class: "screen-note", "{guide.closing}" }
        }
    }
}
