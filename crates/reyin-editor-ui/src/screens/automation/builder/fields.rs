//! The small controls of the flow builder. Each has a visible label, an id made of fixed words and
//! numbers (never text from outside), and registers its element so a "Go to step a" link can move
//! the keyboard to it. Text shown or put in a control passes through [`display_text`]; a control
//! writes back what the person typed, so a document that was not touched keeps its text byte for
//! byte.

use dioxus::prelude::*;
use reyin_editor_core::screens::display_text;
use std::collections::BTreeMap;
use std::rc::Rc;

/// The most characters a text control shows (the document limit is 32 KiB).
const SHOWN_CHARS: usize = 40_000;

/// The text as it is put in a control: no control, direction or invisible characters. It is not cut
/// short, so what is shown is what a save would write.
pub(super) fn shown(text: &str) -> String {
    display_text(text, SHOWN_CHARS).as_str().to_owned()
}

/// The elements of the controls, by id.
#[derive(Clone, Copy)]
pub(super) struct Handles(Signal<BTreeMap<String, Rc<MountedData>>>);

impl Handles {
    /// A new, empty registry; call it from a component.
    pub(super) fn provide() -> Self {
        use_context_provider(|| Self(Signal::new(BTreeMap::new())))
    }

    pub(super) fn register(mut self, id: &str, data: Rc<MountedData>) {
        self.0.write().insert(id.to_owned(), data);
    }

    /// Move the keyboard to the control `id`, if it is on screen.
    pub(super) fn focus(self, id: &str) {
        let target = self.0.peek().get(id).cloned();
        if let Some(target) = target {
            spawn(async move {
                let _ = target.set_focus(true).await;
            });
        }
    }
}

fn handles() -> Option<Handles> {
    try_use_context::<Handles>()
}

/// A single-line text control.
#[component]
pub(super) fn Text(
    id: String,
    label: String,
    value: String,
    on_input: EventHandler<String>,
    #[props(default)] hint: String,
    #[props(default)] placeholder: String,
    #[props(default = false)] problem: bool,
    #[props(default = false)] disabled: bool,
    #[props(default)] on_key: Option<EventHandler<KeyboardEvent>>,
) -> Element {
    let registry = handles();
    let described = (!hint.is_empty()).then(|| format!("{id}-hint"));
    let mount_id = id.clone();
    rsx! {
        div { class: "fb-field",
            label { class: "field-label", r#for: "{id}", "{label}" }
            input {
                id: "{id}",
                r#type: "text",
                value: "{shown(&value)}",
                placeholder: "{placeholder}",
                disabled,
                "aria-invalid": "{problem}",
                "aria-describedby": described,
                onmounted: move |e| {
                    if let Some(registry) = registry {
                        registry.register(&mount_id, e.data());
                    }
                },
                oninput: move |e| on_input.call(e.value()),
                onkeydown: move |e| {
                    if let Some(on_key) = on_key {
                        on_key.call(e);
                    }
                },
            }
            if !hint.is_empty() {
                p { id: "{id}-hint", class: "field-hint", "{hint}" }
            }
        }
    }
}

/// A multi-line text control.
#[component]
pub(super) fn Area(
    id: String,
    label: String,
    value: String,
    on_input: EventHandler<String>,
    #[props(default)] hint: String,
    #[props(default = false)] problem: bool,
    #[props(default = false)] disabled: bool,
) -> Element {
    let registry = handles();
    let described = (!hint.is_empty()).then(|| format!("{id}-hint"));
    let mount_id = id.clone();
    rsx! {
        div { class: "fb-field",
            label { class: "field-label", r#for: "{id}", "{label}" }
            textarea {
                id: "{id}",
                rows: "3",
                disabled,
                "aria-invalid": "{problem}",
                "aria-describedby": described,
                onmounted: move |e| {
                    if let Some(registry) = registry {
                        registry.register(&mount_id, e.data());
                    }
                },
                oninput: move |e| on_input.call(e.value()),
                "{shown(&value)}"
            }
            if !hint.is_empty() {
                p { id: "{id}-hint", class: "field-hint", "{hint}" }
            }
        }
    }
}

/// A list control. `options` are (value, label) pairs whose values are fixed words or aliases that
/// passed the grammar of an alias; `current` is the value now. A `current` that is not in the list
/// is shown as its own entry (cleaned), with "not found here" when `missing` says the computer does
/// not know it, and picking nothing keeps it.
#[component]
pub(super) fn Pick(
    id: String,
    label: String,
    current: String,
    options: Vec<(String, String)>,
    on_pick: EventHandler<String>,
    #[props(default = false)] missing: bool,
    #[props(default = false)] problem: bool,
    #[props(default = false)] disabled: bool,
    #[props(default)] hint: String,
) -> Element {
    let registry = handles();
    let mount_id = id.clone();
    let known = options.iter().any(|(v, _)| *v == current);
    let unknown_label = if missing {
        format!("{} (not found here)", shown(&current))
    } else {
        shown(&current)
    };
    let described = (!hint.is_empty()).then(|| format!("{id}-hint"));
    rsx! {
        div { class: "fb-field",
            label { class: "field-label", r#for: "{id}", "{label}" }
            select {
                id: "{id}",
                disabled,
                "aria-invalid": "{problem || missing}",
                "aria-describedby": described,
                onmounted: move |e| {
                    if let Some(registry) = registry {
                        registry.register(&mount_id, e.data());
                    }
                },
                onchange: move |e| {
                    let value = e.value();
                    if !value.is_empty() {
                        on_pick.call(value);
                    }
                },
                if current.is_empty() {
                    option { value: "", selected: true, "Choose\u{2026}" }
                } else if !known {
                    option { value: "", selected: true, "{unknown_label}" }
                }
                for (value , text) in options {
                    option { value: "{value}", selected: value == current, "{shown(&text)}" }
                }
            }
            if !hint.is_empty() {
                p { id: "{id}-hint", class: "field-hint", "{hint}" }
            }
        }
    }
}

/// A button that does what it says on Enter and Space too, once (the click of the same press is
/// not a second action: the handler is told which one arrived).
#[component]
pub(super) fn Action(
    id: String,
    label: String,
    on_press: EventHandler<()>,
    #[props(default)] class: String,
    #[props(default = false)] disabled: bool,
    #[props(default)] aria_label: String,
) -> Element {
    let registry = handles();
    let mount_id = id.clone();
    let name = (!aria_label.is_empty()).then_some(aria_label);
    rsx! {
        button {
            id: "{id}",
            class: "{class}",
            r#type: "button",
            disabled,
            "aria-label": name,
            onmounted: move |e| {
                if let Some(registry) = registry {
                    registry.register(&mount_id, e.data());
                }
            },
            onclick: move |_| on_press.call(()),
            onkeydown: move |e| {
                if e.key() == Key::Enter || e.key() == Key::Character(" ".to_owned()) {
                    // The button's own activation would press it again.
                    e.prevent_default();
                    on_press.call(());
                }
            },
            "{label}"
        }
    }
}

/// A wrapper that the keyboard can be moved to (a group of controls with one id).
#[component]
pub(super) fn Anchor(id: String, #[props(default)] class: String, children: Element) -> Element {
    let registry = handles();
    let mount_id = id.clone();
    rsx! {
        div {
            id: "{id}",
            class: "{class}",
            tabindex: "-1",
            onmounted: move |e| {
                if let Some(registry) = registry {
                    registry.register(&mount_id, e.data());
                }
            },
            {children}
        }
    }
}
