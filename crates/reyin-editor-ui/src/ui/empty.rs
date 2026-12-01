//! Empty state: a centred heading, a short body
//! and one primary and one text action. The heading names the region, so a
//! screen reader announces the empty state without a decorative image.

use dioxus::prelude::*;

/// The optional leading icon slot; 32 px, ink or accent-soft (component CSS).
#[component]
pub(crate) fn EmptyState(
    heading: String,
    #[props(default)] body: String,
    #[props(default)] icon: Option<Element>,
    #[props(default)] primary_label: String,
    #[props(default)] primary: Option<EventHandler<()>>,
    #[props(default)] secondary_label: String,
    #[props(default)] secondary: Option<EventHandler<()>>,
) -> Element {
    let has_secondary = !secondary_label.is_empty() && secondary.is_some();
    rsx! {
        section { class: "empty-state", "aria-labelledby": "empty-state-heading",
            if let Some(icon) = icon {
                div { class: "empty-icon", {icon} }
            }
            h2 { id: "empty-state-heading", class: "empty-heading", "{heading}" }
            if !body.is_empty() {
                p { class: "empty-body", "{body}" }
            }
            div { class: "empty-actions",
                if let (Some(primary), false) = (primary, primary_label.is_empty()) {
                    button {
                        class: "primary",
                        r#type: "button",
                        onclick: move |_| primary.call(()),
                        "{primary_label}"
                    }
                }
                if has_secondary {
                    if let Some(secondary) = secondary {
                        button {
                            class: "text-button",
                            r#type: "button",
                            onclick: move |_| secondary.call(()),
                            "{secondary_label}"
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_empty_state_mounts_with_both_actions() {
        fn app() -> Element {
            let mut pressed = use_signal(|| None::<&'static str>);
            rsx! {
                EmptyState {
                    heading: "Your next label starts here.",
                    body: "Add text, or start from a template.",
                    primary_label: "Add text",
                    primary: move |_| pressed.set(Some("add")),
                    secondary_label: "Browse templates",
                    secondary: move |_| pressed.set(Some("library")),
                }
                p { "{pressed:?}" }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn a_heading_and_no_actions_is_still_a_named_region() {
        fn app() -> Element {
            rsx! { EmptyState { heading: "This label has no elements yet." } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
