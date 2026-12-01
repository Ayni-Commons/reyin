//! The masked print-time key field (LP-845, LP-825).
//!
//! The field is a text box masked by style (not `type=password`, so no password manager takes it),
//! with `autocomplete`, `autocorrect`, `autocapitalize` and `spellcheck` off, **no `name`**, no
//! `form` around it, no `value` attribute (the markup never holds the key), no copy, cut, drag out
//! or context menu, and no reveal. Paste works: that is the platform's own. What is typed goes into
//! one [`SecretInput`] (moved in from the event, wiped when replaced, cleared, expired or dropped);
//! nothing else in the page, the screen state, an event or a log ever holds it.
//!
//! Every wipe also **replaces the field element** (its `key` is a generation counter), because the
//! webview keeps what was typed in the element's own value and undo stack, which clearing the Rust
//! buffer does not reach. The field has no `value` binding: that would put the key in a signal.
//! Residuals no test can see: the webview's own input buffers and accessibility tree, the copy of
//! each keystroke's text inside the Dioxus event and the per-input request the desktop bridge builds
//! (neither is zeroized), swap, and the platform clipboard (`KeyGuide::MEMORY_ONLY`).
//!
//! The buffer is wiped on Escape, when the person leaves the screen (the component drops), when it
//! is handed to a start, and 15 minutes after it was typed. The editor's own undo, history and
//! autosave never see it: it is not part of any document, and no code here writes to storage or the
//! clipboard (scan tests `no_clipboard_write_of_secret` and `the_key_field_names_no_storage`).
//!
//! Only the native build has this file: `screens` is not compiled for the web (test
//! `prompt_packs_not_offered_on_web`).

use dioxus::prelude::*;
use reyin_editor_core::screens::pack::key::{
    KeyClock, KeyGuide, KeyPrompt, PromptState, SecretInput,
};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The id of the field (the keyboard test finds it by its id).
pub(crate) const KEY_FIELD_ID: &str = "pk-key-field";

/// The one buffer of the pack workspace, shared by the field and the send button's enabled state,
/// with the generation of the field element. It holds signals and no value of its own.
///
/// **Every wipe goes through [`KeyBuffer::wipe`] or [`KeyBuffer::take`]**, which also bump the
/// generation. The field is keyed by it, so the webview's element is replaced and the text the
/// person typed does not stay in a node's `value` or its undo stack (test
/// `a_wipe_replaces_the_field_element`). The field has no `value` attribute: binding one would put
/// the key into a signal.
#[derive(Clone, Copy)]
pub(crate) struct KeyBuffer {
    pub(crate) buffer: Signal<SecretInput>,
    generation: Signal<u32>,
}

impl KeyBuffer {
    /// The two signals (made by the hook that owns them).
    pub(crate) const fn new(buffer: Signal<SecretInput>, generation: Signal<u32>) -> Self {
        Self { buffer, generation }
    }

    /// Wipe the buffer and replace the field element.
    pub(crate) fn wipe(mut self) {
        self.buffer.write().clear();
        self.bump();
    }

    /// Move the key out (the start takes it) and replace the field element.
    pub(crate) fn take(mut self) -> SecretInput {
        let key = self.buffer.write().take();
        self.bump();
        key
    }

    /// The generation the field is keyed by (reading it subscribes the component).
    pub(crate) fn generation(self) -> u32 {
        *self.generation.read()
    }

    fn bump(mut self) {
        let next = self.generation.peek().wrapping_add(1);
        self.generation.set(next);
    }
}

/// Both clocks, now: the monotonic one starts with the process; the wall clock moves through sleep.
pub(crate) fn clock() -> KeyClock {
    static START: OnceLock<Instant> = OnceLock::new();
    let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    KeyClock {
        mono_ms: millis(START.get_or_init(Instant::now).elapsed()),
        wall_ms: millis(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        ),
    }
}

/// The buffer of this workspace, or a private one when none was provided (a golden render).
pub(crate) fn use_key_buffer() -> KeyBuffer {
    let local = use_signal(SecretInput::new);
    let generation = use_signal(|| 0_u32);
    try_use_context::<KeyBuffer>().unwrap_or(KeyBuffer::new(local, generation))
}

/// The field, its state line, a Clear button and the guide.
#[component]
pub(crate) fn PromptField(
    prompt: KeyPrompt,
    /// What to say when the box is empty: asked now, wiped by time, or refused.
    hint: PromptState,
    on_expired: EventHandler<()>,
) -> Element {
    let keys = use_key_buffer();
    let buffer = keys.buffer;
    let generation = keys.generation();
    // The state word only: never a length, never a character.
    let state = if buffer.read().is_empty() {
        match hint {
            PromptState::Filled => PromptState::Empty,
            other => other,
        }
    } else {
        PromptState::Filled
    };
    // Wipe the key when the person leaves (the component drops) ...
    use_drop(move || keys.wipe());
    // ... and when its 15 minutes are up, whether or not anybody looks.
    use_future(move || async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let due = buffer.peek().expires_in_ms(clock()) == Some(0);
            if due {
                keys.wipe();
                on_expired.call(());
            }
        }
    });
    let key_down = move |e: KeyboardEvent| {
        if e.key() == Key::Escape {
            // Clear, and let the screen's own Escape close the step.
            keys.wipe();
        }
    };
    let typed = move |e: FormEvent| {
        // The event's text moves straight into the buffer, which wipes whatever it held before.
        let mut buffer = buffer;
        buffer.write().set(e.value(), clock());
    };
    let refuse = |e: Event<ClipboardData>| e.prevent_default();
    let id = KEY_FIELD_ID;
    rsx! {
        section { class: "pk-key", "aria-label": "Key",
            label { r#for: "{id}", class: "pk-key-label", "{prompt.label}" }
            if prompt.multiline {
                textarea {
                    key: "{generation}",
                    id: "{id}",
                    class: "pk-secret",
                    rows: "6",
                    autocomplete: "off",
                    spellcheck: "false",
                    "autocorrect": "off",
                    "autocapitalize": "off",
                    "data-secret": "true",
                    draggable: "false",
                    "aria-describedby": "pk-key-state",
                    oninput: typed,
                    onkeydown: key_down,
                    oncopy: refuse,
                    oncut: refuse,
                    ondragstart: move |e| e.prevent_default(),
                    oncontextmenu: move |e| e.prevent_default(),
                }
            } else {
                input {
                    key: "{generation}",
                    id: "{id}",
                    class: "pk-secret",
                    r#type: "text",
                    autocomplete: "off",
                    spellcheck: "false",
                    "autocorrect": "off",
                    "autocapitalize": "off",
                    "data-secret": "true",
                    draggable: "false",
                    "aria-describedby": "pk-key-state",
                    oninput: typed,
                    onkeydown: key_down,
                    oncopy: refuse,
                    oncut: refuse,
                    ondragstart: move |e| e.prevent_default(),
                    oncontextmenu: move |e| e.prevent_default(),
                }
            }
            p {
                id: "pk-key-state",
                class: if state == PromptState::Refused { "pk-bad" } else { "pk-sub" },
                role: "status",
                "{state.sentence()}"
            }
            button {
                class: "secondary",
                r#type: "button",
                onclick: move |_| keys.wipe(),
                "Clear the key"
            }
        }
    }
}

/// The fixed guide texts, in a disclosure (nothing in it comes from a file).
#[component]
pub(crate) fn KeyGuideView() -> Element {
    rsx! {
        details { class: "pk-guide",
            summary { "About keys, the clipboard and what is checked" }
            for (i, text) in KeyGuide::ALL.iter().enumerate() {
                p { key: "{i}", class: "pk-sub", "{text}" }
            }
        }
    }
}
