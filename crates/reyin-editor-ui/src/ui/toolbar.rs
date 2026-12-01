//! Toolbar and tool buttons: grouped tools, a
//! selected state, icon-only buttons with a name and tooltip, and roving focus
//! (Left/Right/Home/End move between the enabled tools of a group).

use dioxus::prelude::*;

/// One tool in a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ToolItem {
    /// A stable id (also the DOM id suffix).
    pub(crate) id: &'static str,
    /// The accessible name and visible label.
    pub(crate) label: &'static str,
    /// Whether this is a toggle (gets aria-pressed) or a plain command.
    pub(crate) toggle: bool,
    /// The selected state of a toggle.
    pub(crate) pressed: bool,
    /// A disabled tool is skipped by the roving focus and explains itself.
    pub(crate) disabled: bool,
    /// Why a tool is disabled (also its tooltip); empty when enabled.
    pub(crate) reason: &'static str,
    /// The icon to draw before the label, when the tool has one.
    pub(crate) icon: Option<crate::ui::icons::ToolIcon>,
}

impl ToolItem {
    /// A plain command tool.
    pub(crate) fn command(
        id: &'static str,
        label: &'static str,
        disabled: bool,
        reason: &'static str,
    ) -> Self {
        Self {
            id,
            label,
            toggle: false,
            pressed: false,
            disabled,
            reason,
            icon: None,
        }
    }

    /// A toggle tool.
    pub(crate) fn toggle(id: &'static str, label: &'static str, pressed: bool) -> Self {
        Self {
            id,
            label,
            toggle: true,
            pressed,
            disabled: false,
            reason: "",
            icon: None,
        }
    }

    /// Set the icon drawn before the label.
    pub(crate) fn icon(mut self, icon: crate::ui::icons::ToolIcon) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// The index a keyboard event moves the roving focus to, skipping disabled
/// tools and wrapping at the ends. Home and End jump to the first/last enabled.
pub(crate) fn next_enabled(tools: &[ToolItem], from: usize, key: &str) -> Option<usize> {
    let enabled: Vec<usize> = tools
        .iter()
        .enumerate()
        .filter(|(_, tool)| !tool.disabled)
        .map(|(i, _)| i)
        .collect();
    let first = *enabled.first()?;
    let last = *enabled.last()?;
    let current = if tools.get(from).is_some_and(|tool| !tool.disabled) {
        from
    } else {
        // A disabled tool cannot hold focus; continue from the enabled tool
        // just before it (or the first enabled one).
        enabled
            .iter()
            .copied()
            .rfind(|i| *i < from)
            .unwrap_or(first)
    };
    let pos = enabled.iter().position(|i| *i == current).unwrap_or(0);
    Some(match key {
        "ArrowRight" | "ArrowDown" => enabled[(pos + 1) % enabled.len()],
        "ArrowLeft" | "ArrowUp" => enabled[(pos + enabled.len() - 1) % enabled.len()],
        "Home" => first,
        "End" => last,
        _ => return None,
    })
}

/// The DOM id of a tool button. Every mounted toolbar passes its own group id,
/// so the same palette mounted twice never produces duplicate ids.
pub(crate) fn tool_dom_id(group_id: &str, tool_id: &str) -> String {
    format!("{group_id}-tool-{tool_id}")
}

fn focus_tool(group_id: &str, tool_id: &str) {
    let id = tool_dom_id(group_id, tool_id);
    let _ = document::eval(&format!("document.getElementById('{id}')?.focus()"));
}

/// The aria-pressed value of a tool: only toggles carry it, never an empty
/// attribute on a plain command.
pub(crate) fn pressed_attr(tool: &ToolItem) -> Option<&'static str> {
    if !tool.toggle {
        return None;
    }
    Some(if tool.pressed { "true" } else { "false" })
}

/// An accessible toolbar row; put ToolGroups inside it.
#[component]
pub(crate) fn Toolbar(#[props(default)] label: String, children: Element) -> Element {
    rsx! {
        div { class: "toolbar", role: "toolbar", "aria-label": "{label}", {children} }
    }
}

/// One group of tools, separated from the next by a rule.
#[component]
pub(crate) fn ToolGroup(
    id: &'static str,
    #[props(default)] label: String,
    tools: Vec<ToolItem>,
    on_tool: EventHandler<&'static str>,
) -> Element {
    let mut focused = use_signal(|| tools.iter().position(|tool| !tool.disabled).unwrap_or(0));
    let items = tools.clone();
    let make_key = {
        let items = items.clone();
        move |index: usize| {
            let items = items.clone();
            move |e: KeyboardEvent| {
                let Some(next) = next_enabled(&items, index, &e.key().to_string()) else {
                    return;
                };
                e.prevent_default();
                focused.set(next);
                focus_tool(id, items[next].id);
            }
        }
    };
    let rows = tools
        .iter()
        .enumerate()
        .map(|(i, tool)| (i, *tool, tool_dom_id(id, tool.id), pressed_attr(tool)))
        .collect::<Vec<_>>();
    rsx! {
        div { class: "tool-group", role: "group", "aria-label": "{label}",
            for (index, tool, dom_id, pressed) in rows {
                button {
                    key: "{tool.id}",
                    id: "{dom_id}",
                    class: if tool.pressed { "tool active" } else { "tool" },
                    r#type: "button",
                    disabled: tool.disabled,
                    title: if tool.disabled { tool.reason } else { tool.label },
                    "aria-label": "{tool.label}",
                    "aria-pressed": pressed,
                    tabindex: if focused() == index { "0" } else { "-1" },
                    onfocus: move |_| focused.set(index),
                    onkeydown: make_key(index),
                    onclick: move |_| on_tool.call(tool.id),
                    if let Some(icon) = tool.icon {
                        {crate::ui::icons::tool_icon(icon)}
                    }
                    span { class: "tool-label", "{tool.label}" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Vec<ToolItem> {
        vec![
            ToolItem::toggle("select", "Select", true),
            ToolItem::command("text", "Add text", false, ""),
            ToolItem::command("image", "Add image", true, "Needs file loading"),
            ToolItem::command("qr", "Add QR code", false, ""),
        ]
    }

    #[test]
    fn roving_focus_skips_disabled_and_wraps() {
        let t = tools();
        assert_eq!(next_enabled(&t, 0, "ArrowRight"), Some(1));
        assert_eq!(
            next_enabled(&t, 1, "ArrowRight"),
            Some(3),
            "image is skipped"
        );
        assert_eq!(next_enabled(&t, 3, "ArrowRight"), Some(0), "wraps");
        assert_eq!(next_enabled(&t, 0, "ArrowLeft"), Some(3), "wraps backwards");
        assert_eq!(next_enabled(&t, 1, "Home"), Some(0));
        assert_eq!(next_enabled(&t, 1, "End"), Some(3), "the last enabled tool");
        assert_eq!(next_enabled(&t, 1, "Enter"), None);
        // Starting on a disabled tool lands on the first enabled one.
        assert_eq!(next_enabled(&t, 2, "ArrowRight"), Some(3));
        let none = vec![ToolItem::command("x", "X", true, "off")];
        assert_eq!(next_enabled(&none, 0, "ArrowRight"), None);
    }

    #[test]
    fn two_mounted_toolbars_have_distinct_dom_ids() {
        let canvas = tools()
            .iter()
            .map(|tool| tool_dom_id("canvas-add", tool.id))
            .collect::<Vec<_>>();
        let rail = tools()
            .iter()
            .map(|tool| tool_dom_id("rail-add", tool.id))
            .collect::<Vec<_>>();
        let mut all: Vec<String> = canvas.into_iter().chain(rail).collect();
        let count = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), count, "every mounted tool has one id");
    }

    #[test]
    fn only_toggles_report_aria_pressed() {
        let toggle = ToolItem::toggle("select", "Select", true);
        let command = ToolItem::command("text", "Text", false, "");
        assert_eq!(pressed_attr(&toggle), Some("true"));
        assert_eq!(
            pressed_attr(&ToolItem::toggle("x", "X", false)),
            Some("false")
        );
        assert_eq!(pressed_attr(&command), None);
    }

    #[test]
    fn the_toolbar_and_its_groups_mount() {
        fn app() -> Element {
            let mut picked = use_signal(String::new);
            rsx! {
                Toolbar { label: "Canvas tools",
                    ToolGroup { id: "add", label: "Add element", tools: tools(),
                        on_tool: move |id: &'static str| picked.set(id.to_string())
                    }
                }
                p { "{picked}" }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
