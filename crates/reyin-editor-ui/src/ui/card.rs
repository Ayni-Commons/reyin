//! Panel/card primitive: a titled surface with a
//! header, an optional actions slot and an optional fold chevron. A folded
//! panel keeps its body mounted (so field state survives) and shows a rail on
//! desktop / a header-only strip on narrow windows (styles/shell.css).

use super::icons::{ChevronDown, ChevronLeft, ChevronRight, ChevronUp};
use dioxus::prelude::*;

/// Which edge a panel folds towards. The chevron points that way when open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PanelSide {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

impl PanelSide {
    /// The accessible name of the fold button.
    pub(crate) fn toggle_label(self, title: &str, open: bool) -> String {
        match (open, self) {
            (true, _) => format!("Hide {title}"),
            (false, _) => format!("Show {title}"),
        }
    }

    fn chevron(self, collapsed: bool) -> Element {
        match (self, collapsed) {
            (Self::Left, false) | (Self::Right, true) => rsx! { ChevronLeft {} },
            (Self::Right, false) | (Self::Left, true) => rsx! { ChevronRight {} },
            (Self::Top, false) | (Self::Bottom, true) => rsx! { ChevronUp {} },
            (Self::Bottom, false) | (Self::Top, true) => rsx! { ChevronDown {} },
        }
    }
}

/// A titled panel. The section is named by its heading and the fold control
/// exposes aria-expanded/aria-controls.
#[component]
pub(crate) fn Card(
    id: &'static str,
    title: String,
    #[props(default = false)] collapsed: bool,
    #[props(default)] side: PanelSide,
    #[props(default)] on_toggle: Option<EventHandler<()>>,
    #[props(default)] actions: Option<Element>,
    #[props(default)] options: Option<Element>,
    #[props(default)] class: &'static str,
    // A fixed test name (`data-testid`); never user data.
    #[props(default)] testid: Option<&'static str>,
    #[props(default)] children: Element,
) -> Element {
    let panel_class = if collapsed {
        format!("panel {class} collapsed")
    } else {
        format!("panel {class}")
    };
    let toggle_label = PanelSide::toggle_label(side, &title, !collapsed);
    rsx! {
        section {
            class: "{panel_class}",
            "data-testid": testid,
            "aria-labelledby": "{id}-title",
            header { class: "panel-head",
                h2 { id: "{id}-title", class: "panel-title", "{title}" }
                if let Some(actions) = actions {
                    span { class: "panel-actions", {actions} }
                }
                if let Some(on_toggle) = on_toggle {
                    button {
                        class: "panel-toggle",
                        r#type: "button",
                        "aria-expanded": "{!collapsed}",
                        "aria-controls": "{id}-body",
                        "aria-label": "{toggle_label}",
                        title: "{toggle_label}",
                        onclick: move |_| on_toggle.call(()),
                        {side.chevron(collapsed)}
                    }
                }
            }
            if let Some(options) = options {
                {options}
            }
            div { id: "{id}-body", class: "panel-body", {children} }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fold_label_says_what_the_button_does() {
        assert_eq!(
            PanelSide::Left.toggle_label("Presets", true),
            "Hide Presets"
        );
        assert_eq!(
            PanelSide::Left.toggle_label("Presets", false),
            "Show Presets"
        );
        assert_eq!(
            PanelSide::Right.toggle_label("Layers", false),
            "Show Layers"
        );
    }

    #[test]
    fn chevrons_point_toward_the_edge_to_fold_and_away_to_unfold() {
        #[derive(Clone, PartialEq, Props)]
        struct Case {
            side: PanelSide,
            collapsed: bool,
        }
        fn chevron(case: Case) -> Element {
            case.side.chevron(case.collapsed)
        }
        for (side, collapse, expand) in [
            (PanelSide::Left, "M12 5l-5 5 5 5", "M8 5l5 5-5 5"),
            (PanelSide::Right, "M8 5l5 5-5 5", "M12 5l-5 5 5 5"),
            (PanelSide::Top, "M5 12l5-5 5 5", "M5 8l5 5 5-5"),
            (PanelSide::Bottom, "M5 8l5 5 5-5", "M5 12l5-5 5 5"),
        ] {
            for (collapsed, path) in [(false, collapse), (true, expand)] {
                let mut dom = VirtualDom::new_with_props(chevron, Case { side, collapsed });
                dom.rebuild_in_place();
                assert!(dioxus_ssr::render(&dom).contains(path));
            }
        }
    }

    #[test]
    fn the_panel_mounts_open_folded_and_with_actions() {
        fn app() -> Element {
            let mut collapsed = use_signal(|| true);
            rsx! {
                Card {
                    id: "library",
                    title: "Presets",
                    collapsed: collapsed(),
                    on_toggle: move |_| collapsed.toggle(),
                    actions: rsx! { span { "4" } },
                    p { "Body stays mounted" }
                }
                Card { id: "inspector", title: "Inspector", side: PanelSide::Right,
                    p { "No fold control when there is no handler" }
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec();
        assert!(!edits.edits.is_empty(), "both panels render");
    }
}
