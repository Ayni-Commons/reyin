//! The key-set entry form on screen (LP-805, LP-840, LP-844).
//!
//! Four public fields (name, type, fingerprint, public key) of the built-in key backup set. The
//! private key is **not** here: it is the masked print-time prompt of the send step.
//!
//! * **Each change is checked live.** The text goes to [`PackApi::entry_check_field`] (the engine's
//!   one table of key shapes) and then into the workspace's [`EntryDraft`], moved in. A text with the
//!   shape of a private key is **not kept**: the draft wipes it and keeps only a flag, the field
//!   element is replaced (its own value and undo stack held the text, as for the key box), and a
//!   fixed sentence says what happened. The sentence never repeats the text, a length or a
//!   character of it.
//! * **The fields have no `value` binding.** The page never gives the text back to the element, and
//!   the signals hold the draft (wiped on replace, clear and drop) and generation counters, never
//!   a text of their own. The fields have no `name`, no `form` around them, `autocomplete`,
//!   `autocorrect`, `autocapitalize` and `spellcheck` off.
//! * **Every wipe replaces the field element** (`key` is a generation counter), as the key box does
//!   ([`super::prompt`]): a flagged text, "Clear the fields", leaving the form, a new plan.
//! * The values leave the draft in one place: the plan call, as an [`EntryForm`] moved to the host
//!   (`workspace.rs`), which builds the table from them. Nothing here builds a table or an origin.
//!
//! Only the native build has this file (`screens` is not compiled for the web).

use super::PackEvent;
use crate::host;
use dioxus::prelude::*;
use reyin_editor_core::screens::pack::entry::{
    ENTRY_FORM_LEAD, ENTRY_FORM_NOT_CHECKED, ENTRY_INCOMPLETE_SENTENCE, EntryDraft, EntryField,
    EntryFieldFlag, EntryForm,
};

/// The id of a field (tests and the keyboard find it by it).
pub(crate) fn field_id(field: EntryField) -> String {
    format!("pk-entry-{}", field.header())
}

/// The draft of the workspace and the generation of each field element. Signals only: the draft
/// holds the texts (wiped on replace, clear and drop), the counters hold numbers.
#[derive(Clone, Copy)]
pub(crate) struct EntryBuffer {
    pub(crate) draft: Signal<EntryDraft>,
    generation: Signal<[u32; 4]>,
}

impl EntryBuffer {
    /// The two signals (made by the hook that owns them).
    pub(crate) const fn new(draft: Signal<EntryDraft>, generation: Signal<[u32; 4]>) -> Self {
        Self { draft, generation }
    }

    /// Wipe every field and replace every field element.
    pub(crate) fn wipe(mut self) {
        self.draft.write().clear();
        let mut gens = *self.generation.peek();
        for g in &mut gens {
            *g = g.wrapping_add(1);
        }
        self.generation.set(gens);
    }

    /// A form for the host, moved out of the draft's copy; `None` until it is complete.
    pub(crate) fn form(self) -> Option<EntryForm> {
        self.draft.peek().form()
    }

    fn generation(self, field: EntryField) -> u32 {
        self.generation.read()[field.index()]
    }

    fn replace_element(mut self, field: EntryField) {
        let mut gens = *self.generation.peek();
        let g = &mut gens[field.index()];
        *g = g.wrapping_add(1);
        self.generation.set(gens);
    }

    /// A change of a field: checked, then kept or refused.
    fn typed(mut self, field: EntryField, text: String) {
        // The live check: a state word. Without a host nothing can be planned, and the host checks
        // again before it plans, so an unchecked text is kept as clean.
        let flag = host::installed_packs().map_or(EntryFieldFlag::Clear, |h| {
            h.pack.entry_check_field(field, &text)
        });
        let kept = self.draft.write().set(field, text, flag);
        if !kept {
            self.replace_element(field);
        }
    }
}

/// The buffer of this workspace, or a private one when none was provided (a golden render).
pub(crate) fn use_entry_buffer() -> EntryBuffer {
    let local = use_signal(EntryDraft::new);
    let generation = use_signal(|| [0_u32; 4]);
    try_use_context::<EntryBuffer>().unwrap_or(EntryBuffer::new(local, generation))
}

/// One field: its label, the element, and the fixed sentence when it was flagged.
#[component]
fn EntryFieldView(field: EntryField, on_event: EventHandler<PackEvent>) -> Element {
    let buffer = use_entry_buffer();
    let generation = buffer.generation(field);
    let flag = buffer.draft.read().flag(field);
    let id = field_id(field);
    let typed = move |e: FormEvent| buffer.typed(field, e.value());
    // Enter in a one-line field checks the labels when the form is complete (a keyboard path to
    // the button). The public key box takes line breaks, so Enter there is the person's own.
    let enter = move |e: KeyboardEvent| {
        if e.key() == Key::Enter && buffer.draft.peek().is_complete() {
            e.prevent_default();
            e.stop_propagation();
            on_event.call(PackEvent::PlanEntered);
        }
    };
    let max = field.max_chars().to_string();
    let hint_id = format!("{id}-flag");
    rsx! {
        div { class: "pk-entry-field",
            label { r#for: "{id}", "{field.label()}" }
            if field.multiline() {
                textarea {
                    key: "{generation}",
                    id: "{id}",
                    class: "pk-entry-input",
                    rows: "4",
                    maxlength: "{max}",
                    placeholder: "{field.example()}",
                    autocomplete: "off",
                    spellcheck: "false",
                    "autocorrect": "off",
                    "autocapitalize": "off",
                    "data-entry": "true",
                    "aria-invalid": "{flag != EntryFieldFlag::Clear}",
                    "aria-describedby": "{hint_id}",
                    oninput: typed,
                }
            } else {
                input {
                    key: "{generation}",
                    id: "{id}",
                    class: "pk-entry-input",
                    r#type: "text",
                    maxlength: "{max}",
                    placeholder: "{field.example()}",
                    autocomplete: "off",
                    spellcheck: "false",
                    "autocorrect": "off",
                    "autocapitalize": "off",
                    "data-entry": "true",
                    "aria-invalid": "{flag != EntryFieldFlag::Clear}",
                    "aria-describedby": "{hint_id}",
                    oninput: typed,
                    onkeydown: enter,
                }
            }
            p { id: "{hint_id}", class: "pk-bad", role: "alert",
                if let Some(sentence) = flag.sentence() { "{sentence}" }
            }
        }
    }
}

/// The form: four fields, a button to check the labels and one to clear the fields.
#[component]
pub(crate) fn EntryFormView(on_event: EventHandler<PackEvent>) -> Element {
    let buffer = use_entry_buffer();
    // Leaving the form wipes it (the draft is the workspace's, the text is not kept past the form).
    use_drop(move || buffer.wipe());
    let complete = buffer.draft.read().is_complete();
    rsx! {
        section { class: "pk-entry", "aria-label": "Type the key's details",
            h3 { "Type the key's details" }
            p { class: "pk-sub", "{ENTRY_FORM_LEAD}" }
            for field in EntryField::ALL {
                EntryFieldView { key: "{field.header()}", field, on_event }
            }
            p { class: "pk-sub", "{ENTRY_FORM_NOT_CHECKED}" }
            if !complete {
                p { class: "pk-sub", "{ENTRY_INCOMPLETE_SENTENCE}" }
            }
            div { class: "pk-nav",
                button {
                    class: "secondary",
                    r#type: "button",
                    onclick: move |_| buffer.wipe(),
                    "Clear the fields"
                }
                button {
                    class: "primary",
                    r#type: "button",
                    disabled: !complete,
                    onclick: move |_| on_event.call(PackEvent::PlanEntered),
                    "Check the labels"
                }
            }
        }
    }
}
