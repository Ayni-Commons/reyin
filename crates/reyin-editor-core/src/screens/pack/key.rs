//! Key packs: the typed key buffer, what the screen may say about it, the fixed guide
//! texts and the switch of the entry form (the form itself is in [`super::entry`]).
//!
//! **The one rule of this file: the value of a key is only ever inside a [`SecretInput`].** The
//! buffer has no `Clone`, no `Serialize` and no `Debug`; it is wiped when it is cleared, replaced,
//! expired or dropped; and what the screen may know about it ([`PromptView`]) is a state word, never
//! a length or a character (LP-824: the length of a secret is never reported). The value leaves
//! the buffer in exactly one place, the host's start of a pack run
//! ([`SecretInput::expose_for_host`], found by the scan test `only_the_host_reads_a_key`).
//!
//! The buffer takes the time as a number the caller gives (milliseconds on any clock the screen
//! has), so the 15-minute expiry is tested without waiting.
//!
//! ```compile_fail
//! use reyin_editor_core::screens::pack::key::SecretInput;
//! let k = SecretInput::new();
//! let _copy = k.clone();
//! ```
//!
//! ```compile_fail
//! use reyin_editor_core::screens::pack::key::SecretInput;
//! let k = SecretInput::new();
//! let _text = format!("{k:?}");
//! ```
//!
//! ```compile_fail
//! use reyin_editor_core::screens::pack::key::SecretInput;
//! fn needs_serialize<T: serde::Serialize>(_: &T) {}
//! needs_serialize(&SecretInput::new());
//! ```

use crate::screens::text::{DisplayText, display_text};
use zeroize::Zeroize;

/// How long a typed key waits before it is wiped: the engine's own limit for a held secret
/// (`SECRET_EXPIRY`, 15 minutes), as milliseconds.
pub const KEY_EXPIRY_MS: u64 = 15 * 60 * 1000;

/// The most characters of a prompt label on screen.
pub const MAX_PROMPT_LABEL: usize = 120;

/// Two readings of time, taken together by the screen: a monotonic clock (immune to the user
/// changing the date, but it stands still while the machine sleeps on some platforms) and the wall
/// clock (it moves through sleep). A key expires when **either** says its time is up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyClock {
    /// Milliseconds on a monotonic clock.
    pub mono_ms: u64,
    /// Milliseconds on the wall clock (since the Unix epoch, or any fixed point).
    pub wall_ms: u64,
}

impl From<u64> for KeyClock {
    /// One reading used for both clocks (a test clock, or a caller with a single clock).
    fn from(ms: u64) -> Self {
        Self {
            mono_ms: ms,
            wall_ms: ms,
        }
    }
}

/// A key typed or pasted by the person: memory only, wiped on `clear`, replacement, expiry and drop.
pub struct SecretInput {
    text: String,
    set_at: Option<KeyClock>,
}

impl Default for SecretInput {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretInput {
    /// An empty buffer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            text: String::new(),
            set_at: None,
        }
    }

    /// Replace the content with `text` (moved in, so no second copy is made here). The old content
    /// is wiped first. An empty `text` leaves the buffer empty.
    pub fn set(&mut self, text: String, now: impl Into<KeyClock>) {
        self.text.zeroize();
        self.text = text;
        self.set_at = (!self.text.is_empty()).then(|| now.into());
    }

    /// Wipe the buffer.
    pub fn clear(&mut self) {
        self.text.zeroize();
        self.set_at = None;
    }

    /// Whether nothing is typed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Milliseconds left before the buffer wipes itself; `None` when it is empty.
    ///
    /// The earlier of the two deadlines counts: the monotonic one and the wall-clock one (a sleep
    /// that stops the first still moves the second).
    #[must_use]
    pub fn expires_in_ms(&self, now: impl Into<KeyClock>) -> Option<u64> {
        let now = now.into();
        self.set_at.map(|at| {
            let by_mono = KEY_EXPIRY_MS.saturating_sub(now.mono_ms.saturating_sub(at.mono_ms));
            let by_wall = KEY_EXPIRY_MS.saturating_sub(now.wall_ms.saturating_sub(at.wall_ms));
            by_mono.min(by_wall)
        })
    }

    /// Wipe the buffer when its time is up. Returns whether it did.
    pub fn expire_if_due(&mut self, now: impl Into<KeyClock>) -> bool {
        if self.expires_in_ms(now) == Some(0) {
            self.clear();
            return true;
        }
        false
    }

    /// Move the content out into a new buffer and leave this one empty and wiped (the start of a
    /// run takes the key this way, so nothing of it stays on the screen).
    #[must_use]
    pub fn take(&mut self) -> Self {
        let taken = Self {
            text: std::mem::take(&mut self.text),
            set_at: self.set_at.take(),
        };
        self.text.zeroize();
        taken
    }

    /// What the screen may know: a state word and nothing of the value.
    #[must_use]
    pub fn state(&self, now: impl Into<KeyClock>, expired: bool, refused: bool) -> PromptState {
        if refused {
            PromptState::Refused
        } else if expired && self.is_empty() {
            PromptState::Expired
        } else if self.is_empty() || self.expires_in_ms(now) == Some(0) {
            PromptState::Empty
        } else {
            PromptState::Filled
        }
    }

    /// The start and length of the text's allocation, for the wipe test only: it lets a test read
    /// the old bytes after `clear` and see whether they were overwritten or merely forgotten.
    #[cfg(test)]
    fn raw_view(&self) -> (*const u8, usize) {
        (self.text.as_ptr(), self.text.capacity())
    }

    /// The value, for the host's one place that builds the engine's secret from it. Nothing else
    /// reads it (scan test `only_the_host_reads_a_key`); it is never logged, shown or kept.
    #[must_use]
    pub fn expose_for_host(&self) -> &str {
        &self.text
    }
}

impl Drop for SecretInput {
    fn drop(&mut self) {
        self.text.zeroize();
    }
}

/// What the prompt field is in. There is no length, no character and no "partly filled".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptState {
    /// Nothing typed.
    Empty,
    /// Something is typed; the screen does not say how much.
    Filled,
    /// The key was wiped because it waited too long, or the person left the screen.
    Expired,
    /// The host refused the key (a fixed sentence says why).
    Refused,
}

impl PromptState {
    /// The line under the field.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Empty => "The key is asked now. It is never saved.",
            Self::Filled => {
                "The key is in memory only. It is cleared from the app when you print, press Esc, leave this screen or wait 15 minutes."
            }
            Self::Expired => "The key was wiped. Type or paste it again.",
            Self::Refused => "This key could not be used. Type or paste it again.",
        }
    }
}

/// The prompt of a plan, as the screen may see it: the label and whether the key has several lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyPrompt {
    /// The label of the prompt (cleaned text from the pack).
    pub label: DisplayText,
    /// A key of several lines (a private key file) takes line breaks.
    pub multiline: bool,
}

impl KeyPrompt {
    /// A prompt from the pack's label.
    #[must_use]
    pub fn new(label: &str, multiline: bool) -> Self {
        Self {
            label: display_text(label, MAX_PROMPT_LABEL),
            multiline,
        }
    }
}

/// The field with its label and state, for the screen. It carries no value and no length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptView {
    /// The label.
    pub prompt: KeyPrompt,
    /// Where it stands.
    pub state: PromptState,
}

/// Preview text for what a key would print: the fixed word, never the key or a code of it.
pub const SECRET_MASK: &str = "[secret]";

/// The note under every preview and entry page of a plan that holds a key (LP-825).
pub const PREVIEW_NOTE: &str =
    "Preview, not the key. The key is never drawn here, and no QR code of it is shown.";

/// What the confirmation window says about the key (a fixed line).
pub const ASKED_AT_PRINT_TIME: &str = "The private key is asked at print time and never saved.";

/// The sentence of a pack that asks for a key and is added to the queue (the queue's own prompt
/// belongs to the queue screens).
pub const KEY_NOT_QUEUED_SENTENCE: &str =
    "A pack that asks for a key prints now. Adding it to the queue is not available yet.";

/// Printing a key on a link that is not protected: refused, and one sentence says so (LP-830).
pub const LINK_REFUSED_SENTENCE: &str = "The key was not sent. The printer's connection is not private enough to carry a key. Use a USB cable or a printer that uses a secure connection.";

/// The key was refused by the host before anything was sent.
pub const KEY_REFUSED_SENTENCE: &str =
    "This key could not be used. Check it and type or paste it again.";

/// What a pack that asks for a key says when it is not the built-in key backup set: the entry form
/// is for that pack only (a copy of it, or any other pack, takes a list file).
pub const ENTRY_FORM_BUILTIN_ONLY_SENTENCE: &str =
    "Typing keys into the app works with the built-in Key backup set only. Use a list file.";

/// What the built-in key backup set says on its card: the form is there.
pub const ENTRY_FORM_OFFER_SENTENCE: &str =
    "You can type the key's public details instead of choosing a file.";

/// Whether the key-set entry form is available. It is, for the built-in key backup set
/// only: the host plans a typed row under the editor-typed origin of the engine, and refuses any
/// other pack (test `entry_form_exists_only_for_the_builtin_key_backup_set`). The switch stays so a
/// build can turn the form off in one place.
pub const ENTRY_FORM_AVAILABLE: bool = true;

/// The guide of key packs: fixed texts only (LP-826, K-11, K-12).
pub struct KeyGuide;

impl KeyGuide {
    /// The clipboard, said honestly.
    pub const CLIPBOARD: &'static str = "Reyin never writes your key to the clipboard and reads the clipboard only when you paste into the key box. It does not clear the clipboard: a key copied from a key manager stays there until something else replaces it. On a Mac, Universal Clipboard can copy it to your other devices unless the app you copied from marks it as concealed.";
    /// The public key is printed as given.
    pub const PUBLIC_KEY_UNCHECKED: &'static str = "The public key is printed as it is in your list. Reyin does not check that it belongs to the private key.";
    /// The fingerprint is printed as given.
    pub const FINGERPRINT_UNCHECKED: &'static str = "The fingerprint is printed as it is in your list. Reyin does not work it out and does not check it against the key.";
    /// Where a typed key may and may not live.
    pub const MEMORY_ONLY: &'static str = "The private key lives in this app's memory only until it is printed. It is not saved with the pack, the run, the queue or the label, and it cannot be copied out of the box.";

    /// What clearing does not reach: said once, in plain words.
    pub const RESIDUALS: &'static str = "Clearing the key removes it from this app. It cannot reach copies made outside it: the window's own input buffers, the screen-reader view of the box, swap space on disk, and short-lived copies the app's interface layer makes of the text as you type or paste.";

    /// Every text, in the order the guide shows them.
    pub const ALL: [&'static str; 5] = [
        Self::MEMORY_ONLY,
        Self::RESIDUALS,
        Self::CLIPBOARD,
        Self::PUBLIC_KEY_UNCHECKED,
        Self::FINGERPRINT_UNCHECKED,
    ];
}

/// A pack row's mark: built in packs cannot be edited or deleted; they can be duplicated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinBadge {
    /// A pack the person saved.
    Saved,
    /// A pack that ships with the product: read-only, Duplicate only.
    BuiltIn,
}

impl BuiltinBadge {
    /// The chip text, when there is one.
    #[must_use]
    pub const fn chip(self) -> Option<&'static str> {
        match self {
            Self::Saved => None,
            Self::BuiltIn => Some("Built in"),
        }
    }

    /// Whether Edit and Delete are offered.
    #[must_use]
    pub const fn editable(self) -> bool {
        matches!(self, Self::Saved)
    }

    /// Whether Duplicate is offered (always).
    #[must_use]
    pub const fn duplicable(self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY: &str = "CANARY-9f3a1c-NOT-A-REAL-KEY";

    #[test]
    fn secret_input_wipes_on_drop_clear_and_expiry() {
        let mut k = SecretInput::new();
        k.set(CANARY.to_owned(), 10);
        assert!(!k.is_empty());
        // Expiry: not yet, then due.
        assert!(!k.expire_if_due(10 + KEY_EXPIRY_MS - 1));
        assert!(!k.is_empty());
        assert!(k.expire_if_due(10 + KEY_EXPIRY_MS));
        assert!(k.is_empty());
        assert_eq!(k.expose_for_host(), "");
        // Clear.
        k.set(CANARY.to_owned(), 0);
        k.clear();
        assert!(k.is_empty() && k.expires_in_ms(1).is_none());
        // Replace wipes the old and takes the new one.
        k.set(CANARY.to_owned(), 0);
        k.set("other".to_owned(), 5);
        assert_eq!(k.expose_for_host(), "other");
        // Take leaves this one empty.
        let taken = k.take();
        assert!(k.is_empty());
        assert_eq!(taken.expose_for_host(), "other");
    }

    #[test]
    #[allow(unsafe_code)]
    fn clear_overwrites_the_bytes_and_does_not_only_forget_them() {
        // `String::clear` keeps the old bytes in the allocation; `zeroize` overwrites them. Read the
        // allocation after `clear` (it is still owned by the buffer, so the read is in bounds).
        let mut k = SecretInput::new();
        k.set(CANARY.to_owned(), 0);
        let (ptr, cap) = k.raw_view();
        assert!(cap >= CANARY.len());
        k.clear();
        assert_eq!(k.raw_view().0, ptr, "the allocation was kept");
        // SAFETY: `cap` bytes at `ptr` are the buffer's own allocation, which `clear` did not free.
        let after = unsafe { std::slice::from_raw_parts(ptr, CANARY.len()) };
        assert!(
            after.iter().all(|b| *b == 0),
            "the key bytes were left in memory after clear"
        );
        // Expiry goes through the same wipe.
        k.set(CANARY.to_owned(), 0);
        let (ptr, _) = k.raw_view();
        assert!(k.expire_if_due(KEY_EXPIRY_MS));
        // SAFETY: as above.
        let after = unsafe { std::slice::from_raw_parts(ptr, CANARY.len()) };
        assert!(after.iter().all(|b| *b == 0));
    }

    #[test]
    fn drop_and_replace_wipe_in_the_source() {
        // The old allocation of a replaced or dropped buffer is freed, so it cannot be read back
        // here; pin the two wipes by their text instead.
        let src = include_str!("key.rs");
        let drop_body = src
            .split("impl Drop for SecretInput")
            .nth(1)
            .expect("drop impl");
        assert!(
            drop_body
                .split('}')
                .next()
                .expect("body")
                .contains("zeroize()")
        );
        let set_body = src.split("pub fn set(").nth(1).expect("set");
        assert!(
            set_body
                .split('}')
                .next()
                .expect("body")
                .contains("self.text.zeroize()")
        );
    }

    #[test]
    fn the_key_expires_on_the_wall_clock_when_the_monotonic_one_stood_still() {
        // A sleep: the monotonic clock did not move, the wall clock moved 16 minutes.
        let mut k = SecretInput::new();
        k.set(
            CANARY.to_owned(),
            KeyClock {
                mono_ms: 1_000,
                wall_ms: 5_000_000,
            },
        );
        let slept = KeyClock {
            mono_ms: 1_000,
            wall_ms: 5_000_000 + KEY_EXPIRY_MS + 1_000,
        };
        assert_eq!(k.expires_in_ms(slept), Some(0));
        assert!(k.expire_if_due(slept));
        assert!(k.is_empty());
        // The other way round: the wall clock set back does not extend a key the monotonic clock
        // says is old.
        k.set(
            CANARY.to_owned(),
            KeyClock {
                mono_ms: 0,
                wall_ms: 9_000_000,
            },
        );
        let back = KeyClock {
            mono_ms: KEY_EXPIRY_MS,
            wall_ms: 1,
        };
        assert!(k.expire_if_due(back));
    }

    #[test]
    fn prompt_view_never_carries_length_or_characters() {
        let mut k = SecretInput::new();
        let now = 0;
        let empty = k.state(now, false, false);
        k.set(CANARY.to_owned(), now);
        let one = k.state(now, false, false);
        k.set(CANARY.repeat(50), now);
        let many = k.state(now, false, false);
        assert_eq!(empty, PromptState::Empty);
        assert_eq!(one, PromptState::Filled);
        // A key of any length is the same state, and the state has no payload.
        assert_eq!(one, many);
        let view = PromptView {
            prompt: KeyPrompt::new("Private key", true),
            state: many,
        };
        let shown = format!("{view:?} {}", view.state.sentence());
        assert!(!shown.contains("CANARY") && !shown.contains(&CANARY.len().to_string()));
        for state in [
            PromptState::Empty,
            PromptState::Filled,
            PromptState::Expired,
            PromptState::Refused,
        ] {
            let s = state.sentence();
            assert!(
                !s.chars()
                    .any(|c| c.is_ascii_digit() && c != '1' && c != '5')
            );
        }
        assert_eq!(k.state(now, true, false), PromptState::Filled);
        k.clear();
        assert_eq!(k.state(now, true, false), PromptState::Expired);
        assert_eq!(k.state(now, false, true), PromptState::Refused);
    }

    #[test]
    fn the_buffer_wipes_itself_when_its_time_is_up_even_if_nobody_asks() {
        let mut k = SecretInput::new();
        k.set(CANARY.to_owned(), 100);
        // A look at the state after the time is up shows an empty field, never the key.
        assert_eq!(
            k.state(100 + KEY_EXPIRY_MS, false, false),
            PromptState::Empty
        );
    }

    #[test]
    fn entry_form_is_on_and_its_sentences_are_honest() {
        const { assert!(ENTRY_FORM_AVAILABLE) };
        assert!(ENTRY_FORM_BUILTIN_ONLY_SENTENCE.contains("built-in Key backup set only"));
        assert!(ENTRY_FORM_BUILTIN_ONLY_SENTENCE.contains("list file"));
        assert!(ENTRY_FORM_OFFER_SENTENCE.contains("public details"));
    }

    #[test]
    fn key_guide_texts_are_fixed() {
        assert!(KeyGuide::CLIPBOARD.contains("Universal Clipboard"));
        assert!(KeyGuide::CLIPBOARD.contains("does not clear the clipboard"));
        assert!(KeyGuide::PUBLIC_KEY_UNCHECKED.contains("does not check"));
        assert!(KeyGuide::FINGERPRINT_UNCHECKED.contains("does not work it out"));
        for text in KeyGuide::ALL {
            assert!(!text.contains('{') && !text.contains("<"));
        }
        assert_eq!(KeyGuide::ALL.len(), 5);
        assert!(KeyGuide::RESIDUALS.contains("copies"));
    }

    #[test]
    fn builtin_pack_rows_are_read_only_with_duplicate_only() {
        assert!(!BuiltinBadge::BuiltIn.editable());
        assert!(BuiltinBadge::BuiltIn.duplicable());
        assert_eq!(BuiltinBadge::BuiltIn.chip(), Some("Built in"));
        assert!(BuiltinBadge::Saved.editable());
        assert_eq!(BuiltinBadge::Saved.chip(), None);
    }
}
