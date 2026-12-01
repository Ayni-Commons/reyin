//! The key-set entry form (LP-805, LP-840, LP-844): the four public fields of the built-in
//! key backup set typed in the editor, and the live check that keeps a private key out of them.
//!
//! **The rules of this file.**
//!
//! * The form holds the public fields only. The private key is never here: it is the masked
//!   print-time prompt of [`super::key`].
//! * A public field can still be pasted into by mistake with a private key. The live check
//!   ([`PackApi::entry_check_field`](super::api::PackApi::entry_check_field), one table of shapes in
//!   the engine) therefore runs on every change; a flagged text is **never stored**: the draft wipes
//!   it, keeps only the flag, and the screen replaces the field element ([`EntryDraft::set`] says
//!   so). The sentence shown is fixed ([`PRIVATE_KEY_IN_PUBLIC_FIELD_SENTENCE`]): it names the
//!   problem and never the text, a length or a character of it.
//! * [`EntryDraft`] and [`EntryForm`] have no `Clone`, no `Serialize` and a `Debug` that prints
//!   field names and states only; they are wiped on replace, clear and drop. The values leave the
//!   form in one place, the host's table builder ([`EntryForm::columns_for_host`], scan test
//!   `the_entry_values_have_one_reader`).
//! * The form carries no table and no origin. The host builds the table **from these fields**
//!   (never from a table the caller made) and plans it under the editor-typed origin.
//!
//! Each test below fails to compile for exactly one reason: the error code names it (`E0599`, no
//! method `clone`; `E0277`, the trait `Serialize` is not implemented; rustdoc checks the code on a
//! nightly toolchain), and the control just after them is the same code without the one forbidden
//! line, which compiles, so a stable toolchain cannot pass them on a wrong path or a missing
//! `serde` either.
//!
//! ```
//! use reyin_editor_core::screens::pack::entry::{EntryDraft, EntryForm};
//! fn needs_serialize<T: serde::Serialize>(_: &T) {}
//! let _f = EntryForm::new("a", "b", "c", "d");
//! let _d = EntryDraft::new();
//! needs_serialize(&String::new());
//! ```
//!
//! ```compile_fail,E0599
//! use reyin_editor_core::screens::pack::entry::EntryForm;
//! let f = EntryForm::new("a", "b", "c", "d");
//! let _copy = f.clone();
//! ```
//!
//! ```compile_fail,E0599
//! use reyin_editor_core::screens::pack::entry::EntryDraft;
//! let d = EntryDraft::new();
//! let _copy = d.clone();
//! ```
//!
//! ```compile_fail,E0277
//! use reyin_editor_core::screens::pack::entry::EntryForm;
//! fn needs_serialize<T: serde::Serialize>(_: &T) {}
//! needs_serialize(&EntryForm::new("a", "b", "c", "d"));
//! ```

use zeroize::Zeroize;

/// The most characters of the longest public field, the public key (a long public key is about
/// 800). The short fields have smaller caps ([`EntryField::max_chars`]), so a private key body
/// cannot fit in them.
pub const MAX_FIELD_CHARS: usize = 4_000;

/// The fixed sentence for a public field that looks like a private key (LP-844). It never repeats
/// the text.
pub const PRIVATE_KEY_IN_PUBLIC_FIELD_SENTENCE: &str = "This looks like a private key. It was not kept. Public fields take public information only; the private key is asked when you print.";

/// What the form says above its fields.
pub const ENTRY_FORM_LEAD: &str = "Type the public details of the key. The private key is not asked here: it is asked when you print and is never saved.";

/// What the form says about the checks.
pub const ENTRY_FORM_NOT_CHECKED: &str = "Reyin does not check that the public key and the fingerprint belong to the private key. They are printed as you type them.";

/// A field is not filled.
pub const ENTRY_INCOMPLETE_SENTENCE: &str = "Fill every field to check the labels.";

/// The fixed sentence for a public field that is longer than the field takes. It never repeats the
/// text.
pub const ENTRY_TOO_LONG_SENTENCE: &str =
    "This is too long for this field. It was not kept. Check that it is the right detail.";

/// The form was refused by the host (a fixed sentence; the field is never named with its text).
pub const ENTRY_REFUSED_SENTENCE: &str =
    "Reyin could not use these details. Check the fields and try again.";

/// Overwrite each text (its bytes, then its length), keeping the buffers. The host wipes the table
/// it built from the form with this; the wipe tests of this file read the buffers after it (the
/// host crate forbids the unsafe read they need).
pub fn wipe_texts<'a>(texts: impl IntoIterator<Item = &'a mut String>) {
    for text in texts {
        text.zeroize();
    }
}

/// One of the four public fields of the key backup set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryField {
    /// The name of the key (`key_name`).
    KeyName,
    /// The type of the key (`key_type`).
    KeyType,
    /// The fingerprint (`fingerprint`).
    Fingerprint,
    /// The public key (`public_key`).
    PublicKey,
}

impl EntryField {
    /// Every field, in the order the form shows them.
    pub const ALL: [Self; 4] = [
        Self::KeyName,
        Self::KeyType,
        Self::Fingerprint,
        Self::PublicKey,
    ];

    /// The position in [`Self::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::KeyName => 0,
            Self::KeyType => 1,
            Self::Fingerprint => 2,
            Self::PublicKey => 3,
        }
    }

    /// The column header the pack reads this field under.
    #[must_use]
    pub const fn header(self) -> &'static str {
        match self {
            Self::KeyName => "key_name",
            Self::KeyType => "key_type",
            Self::Fingerprint => "fingerprint",
            Self::PublicKey => "public_key",
        }
    }

    /// The label of the field.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::KeyName => "Key name",
            Self::KeyType => "Key type",
            Self::Fingerprint => "Fingerprint",
            Self::PublicKey => "Public key",
        }
    }

    /// An example of what goes in the field (a placeholder, never a real key).
    #[must_use]
    pub const fn example(self) -> &'static str {
        match self {
            Self::KeyName => "backup key",
            Self::KeyType => "Ed25519",
            Self::Fingerprint => "SHA256:...",
            Self::PublicKey => "ssh-ed25519 AAAA...",
        }
    }

    /// The most characters the field takes: a name, a type and a fingerprint are short by nature.
    #[must_use]
    pub const fn max_chars(self) -> usize {
        match self {
            Self::KeyName | Self::Fingerprint => 128,
            Self::KeyType => 32,
            Self::PublicKey => MAX_FIELD_CHARS,
        }
    }

    /// The public key may have several lines.
    #[must_use]
    pub const fn multiline(self) -> bool {
        matches!(self, Self::PublicKey)
    }
}

/// What the live check found in one field: a state word, never the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EntryFieldFlag {
    /// Nothing wrong.
    #[default]
    Clear,
    /// The text has the shape of a private key (LP-844, `pack-private-key-in-public-field`).
    PrivateKeyShape,
    /// The text is longer than the field takes ([`EntryField::max_chars`]).
    TooLong,
}

impl EntryFieldFlag {
    /// The fixed sentence under the field, when the field is flagged.
    #[must_use]
    pub const fn sentence(self) -> Option<&'static str> {
        match self {
            Self::Clear => None,
            Self::PrivateKeyShape => Some(PRIVATE_KEY_IN_PUBLIC_FIELD_SENTENCE),
            Self::TooLong => Some(ENTRY_TOO_LONG_SENTENCE),
        }
    }
}

/// The four public fields, as the host takes them: moved in, wiped when dropped. No `Clone`, no
/// `Serialize`, and a `Debug` that shows no value.
pub struct EntryForm {
    fields: [String; 4],
}

impl EntryForm {
    /// A form from the four texts (moved in).
    #[must_use]
    pub fn new(
        key_name: impl Into<String>,
        key_type: impl Into<String>,
        fingerprint: impl Into<String>,
        public_key: impl Into<String>,
    ) -> Self {
        Self {
            fields: [
                key_name.into(),
                key_type.into(),
                fingerprint.into(),
                public_key.into(),
            ],
        }
    }

    /// The headers and the values, in field order: for the host's one table builder (scan test
    /// `the_entry_values_have_one_reader`). Nothing else reads them.
    #[must_use]
    pub fn columns_for_host(&self) -> [(&'static str, &str); 4] {
        let mut out = [("", ""); 4];
        for field in EntryField::ALL {
            out[field.index()] = (field.header(), self.fields[field.index()].as_str());
        }
        out
    }
}

impl std::fmt::Debug for EntryForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The fields are named; no value, no length.
        f.debug_struct("EntryForm")
            .field("fields", &EntryField::ALL.len())
            .finish_non_exhaustive()
    }
}

impl EntryForm {
    /// Overwrite every field. `Drop` calls exactly this (the wipe tests read the buffer after it,
    /// which a dropped, freed buffer cannot give).
    fn wipe(&mut self) {
        for text in &mut self.fields {
            text.zeroize();
        }
    }

    /// The start of the allocation of `field`, for the wipe tests only.
    #[cfg(test)]
    fn raw_view(&self, field: EntryField) -> *const u8 {
        self.fields[field.index()].as_ptr()
    }
}

impl Drop for EntryForm {
    fn drop(&mut self) {
        self.wipe();
    }
}

/// What the person typed so far, held by the workspace. A flagged text is never kept.
pub struct EntryDraft {
    fields: [String; 4],
    flags: [EntryFieldFlag; 4],
}

impl Default for EntryDraft {
    fn default() -> Self {
        Self::new()
    }
}

impl EntryDraft {
    /// An empty draft.
    #[must_use]
    pub fn new() -> Self {
        Self {
            fields: [String::new(), String::new(), String::new(), String::new()],
            flags: [EntryFieldFlag::Clear; 4],
        }
    }

    /// Take the new text of `field` together with what the live check said about it. The old text
    /// is wiped first. A flagged text is wiped at once and not stored; the flag stays so the
    /// screen can say why. A text longer than the field takes is not kept either, and the flag
    /// becomes [`EntryFieldFlag::TooLong`] so the screen says so. **Returns whether the text was
    /// kept**: when it was not, the screen must replace the field element (its own value and undo
    /// stack still hold the text).
    pub fn set(&mut self, field: EntryField, mut text: String, flag: EntryFieldFlag) -> bool {
        let i = field.index();
        self.fields[i].zeroize();
        let too_long = text.chars().count() > field.max_chars();
        self.flags[i] = match flag {
            EntryFieldFlag::Clear if too_long => EntryFieldFlag::TooLong,
            other => other,
        };
        if self.flags[i] != EntryFieldFlag::Clear {
            text.zeroize();
            self.fields[i].clear();
            return false;
        }
        // The old text was wiped above; the new one is copied into the same buffer and the copy that
        // came in is wiped, so neither is left behind in a freed allocation.
        self.fields[i].clear();
        self.fields[i].push_str(&text);
        text.zeroize();
        true
    }

    /// What the live check said about the field now.
    #[must_use]
    pub fn flag(&self, field: EntryField) -> EntryFieldFlag {
        self.flags[field.index()]
    }

    /// Whether the field holds something (a yes or no, never a length).
    #[must_use]
    pub fn filled(&self, field: EntryField) -> bool {
        !self.fields[field.index()].trim().is_empty()
    }

    /// Whether every field is filled and none is flagged.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        EntryField::ALL
            .iter()
            .all(|f| self.filled(*f) && self.flag(*f) == EntryFieldFlag::Clear)
    }

    /// A form for the host: a copy of the four texts, wiped when the host is done with it. `None`
    /// until the draft is complete. The draft keeps its own texts so a plan that must be made again
    /// (the check step says "check again") does not ask the person to type everything twice.
    #[must_use]
    pub fn form(&self) -> Option<EntryForm> {
        self.is_complete().then(|| {
            EntryForm::new(
                self.fields[0].clone(),
                self.fields[1].clone(),
                self.fields[2].clone(),
                self.fields[3].clone(),
            )
        })
    }

    /// The start of the allocation of `field`, for the wipe tests only: it lets a test read the old
    /// bytes after a replace or a clear and see whether they were overwritten or merely forgotten.
    #[cfg(test)]
    fn raw_view(&self, field: EntryField) -> *const u8 {
        self.fields[field.index()].as_ptr()
    }

    /// Wipe every field and every flag.
    pub fn clear(&mut self) {
        self.wipe();
        for text in &mut self.fields {
            text.clear();
        }
        self.flags = [EntryFieldFlag::Clear; 4];
    }
}

impl std::fmt::Debug for EntryDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // State words only: which fields hold something and which are flagged.
        let filled: Vec<bool> = EntryField::ALL.iter().map(|x| self.filled(*x)).collect();
        f.debug_struct("EntryDraft")
            .field("filled", &filled)
            .field("flags", &self.flags)
            .finish()
    }
}

impl EntryDraft {
    /// Overwrite every field. `Drop` calls exactly this (the wipe tests read the buffer after it,
    /// which a dropped, freed buffer cannot give).
    fn wipe(&mut self) {
        for text in &mut self.fields {
            text.zeroize();
        }
    }
}

impl Drop for EntryDraft {
    fn drop(&mut self) {
        self.wipe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY: &str = "CANARY-5d2e90-NOT-A-REAL-KEY";

    #[test]
    fn a_flagged_text_is_never_stored_and_the_sentence_is_fixed() {
        let mut draft = EntryDraft::new();
        assert!(!draft.set(
            EntryField::PublicKey,
            CANARY.to_owned(),
            EntryFieldFlag::PrivateKeyShape
        ));
        assert_eq!(
            draft.flag(EntryField::PublicKey),
            EntryFieldFlag::PrivateKeyShape
        );
        assert!(!draft.filled(EntryField::PublicKey));
        assert!(draft.form().is_none());
        let sentence = EntryFieldFlag::PrivateKeyShape.sentence().expect("flagged");
        assert_eq!(sentence, PRIVATE_KEY_IN_PUBLIC_FIELD_SENTENCE);
        assert!(!sentence.contains("CANARY"));
        assert_eq!(EntryFieldFlag::Clear.sentence(), None);
        // A later clean text takes the flag away and is kept.
        assert!(draft.set(
            EntryField::PublicKey,
            "ssh-ed25519 AAAA".to_owned(),
            EntryFieldFlag::Clear
        ));
        assert_eq!(draft.flag(EntryField::PublicKey), EntryFieldFlag::Clear);
        assert!(draft.filled(EntryField::PublicKey));
    }

    #[test]
    fn the_draft_is_complete_only_when_every_field_is_filled_and_clear() {
        let mut draft = EntryDraft::new();
        for field in EntryField::ALL {
            assert!(!draft.is_complete());
            assert!(draft.set(
                field,
                format!("{} text", field.label()),
                EntryFieldFlag::Clear
            ));
        }
        assert!(draft.is_complete());
        let form = draft.form().expect("complete");
        let columns = form.columns_for_host();
        assert_eq!(columns[0].0, "key_name");
        assert_eq!(columns[3].0, "public_key");
        assert_eq!(columns[1].1, "Key type text");
        // Blank text is not filled.
        assert!(draft.set(EntryField::KeyName, "   ".to_owned(), EntryFieldFlag::Clear));
        assert!(!draft.is_complete());
        // A flag on any field blocks it, however full the others are.
        assert!(draft.set(EntryField::KeyName, "a".to_owned(), EntryFieldFlag::Clear));
        assert!(!draft.set(
            EntryField::Fingerprint,
            "x".to_owned(),
            EntryFieldFlag::PrivateKeyShape
        ));
        assert!(!draft.is_complete());
        draft.clear();
        assert!(EntryField::ALL.iter().all(|f| !draft.filled(*f)));
    }

    #[test]
    fn too_long_text_is_not_stored_and_says_so() {
        let mut draft = EntryDraft::new();
        // Each field has its own cap: a body cannot fit in a short field.
        for field in EntryField::ALL {
            let long = "a".repeat(field.max_chars() + 1);
            assert!(!draft.set(field, long, EntryFieldFlag::Clear));
            assert!(!draft.filled(field));
            assert_eq!(draft.flag(field), EntryFieldFlag::TooLong);
            assert_eq!(draft.flag(field).sentence(), Some(ENTRY_TOO_LONG_SENTENCE));
            assert!(draft.set(field, "a".repeat(field.max_chars()), EntryFieldFlag::Clear));
            assert_eq!(draft.flag(field), EntryFieldFlag::Clear);
        }
        assert_eq!(EntryField::PublicKey.max_chars(), MAX_FIELD_CHARS);
        assert!(EntryField::KeyType.max_chars() < EntryField::KeyName.max_chars());
        assert!(!ENTRY_TOO_LONG_SENTENCE.contains("CANARY"));
    }

    #[test]
    fn debug_shows_no_value_and_no_length() {
        let mut draft = EntryDraft::new();
        assert!(draft.set(
            EntryField::PublicKey,
            CANARY.to_owned(),
            EntryFieldFlag::Clear
        ));
        let form = EntryForm::new(CANARY, CANARY, CANARY, CANARY);
        let shown = format!("{draft:?} {form:?}");
        assert!(!shown.contains("CANARY"), "{shown}");
        assert!(!shown.contains(&CANARY.len().to_string()), "{shown}");
        let one = format!("{draft:?}");
        let mut other = EntryDraft::new();
        assert!(other.set(
            EntryField::PublicKey,
            CANARY.repeat(30),
            EntryFieldFlag::Clear
        ));
        assert_eq!(one, format!("{other:?}"), "a longer text looks the same");
    }

    /// `String::clear` and a plain replace keep or free the old bytes without overwriting them;
    /// `zeroize` overwrites them. Each test below reads the allocation the draft still owns after
    /// the call, so a version that only forgets the text fails.
    fn bytes_at(ptr: *const u8, len: usize) -> Vec<u8> {
        // SAFETY: every caller passes the start of a buffer its owner still holds, with `len` no
        // larger than the capacity that buffer had when the pointer was taken (the wipes and
        // `clear` keep the allocation; a text that fits is copied into it without growing).
        #[allow(unsafe_code)]
        unsafe {
            std::slice::from_raw_parts(ptr, len).to_vec()
        }
    }

    #[test]
    fn clearing_overwrites_the_old_bytes() {
        let mut draft = EntryDraft::new();
        assert!(draft.set(
            EntryField::KeyName,
            CANARY.to_owned(),
            EntryFieldFlag::Clear
        ));
        let ptr = draft.raw_view(EntryField::KeyName);
        assert_eq!(bytes_at(ptr, CANARY.len()), CANARY.as_bytes());
        draft.clear();
        assert_eq!(
            draft.raw_view(EntryField::KeyName),
            ptr,
            "the allocation was kept"
        );
        assert!(bytes_at(ptr, CANARY.len()).iter().all(|b| *b == 0));
    }

    #[test]
    fn replacing_overwrites_the_old_bytes_on_every_branch() {
        for (text, flag) in [
            ("short".to_owned(), EntryFieldFlag::Clear),
            ("x".to_owned(), EntryFieldFlag::PrivateKeyShape),
            (
                "a".repeat(EntryField::KeyName.max_chars() + 1),
                EntryFieldFlag::Clear,
            ),
        ] {
            let mut draft = EntryDraft::new();
            assert!(draft.set(
                EntryField::KeyName,
                CANARY.to_owned(),
                EntryFieldFlag::Clear
            ));
            let ptr = draft.raw_view(EntryField::KeyName);
            draft.set(EntryField::KeyName, text.clone(), flag);
            assert_eq!(
                draft.raw_view(EntryField::KeyName),
                ptr,
                "the old buffer is reused"
            );
            // Whatever the new text is, no byte of the old text is left past what replaced it.
            let kept = if flag == EntryFieldFlag::Clear && text.len() <= 128 {
                text.len()
            } else {
                0
            };
            let after = bytes_at(ptr, CANARY.len());
            assert_eq!(&after[..kept], &text.as_bytes()[..kept]);
            assert!(after[kept..].iter().all(|b| *b == 0), "{after:?}");
        }
    }

    #[test]
    fn wipe_texts_overwrites_every_buffer_it_is_given() {
        let mut texts = [CANARY.to_owned(), CANARY.repeat(2)];
        let ptrs = [texts[0].as_ptr(), texts[1].as_ptr()];
        wipe_texts(texts.iter_mut());
        for (ptr, len) in ptrs.into_iter().zip([CANARY.len(), CANARY.len() * 2]) {
            assert!(bytes_at(ptr, len).iter().all(|b| *b == 0));
        }
        assert!(texts.iter().all(String::is_empty));
    }

    #[test]
    fn the_wipe_that_drop_runs_overwrites_both_types() {
        // A dropped buffer is freed and cannot be read back here, so the test reads the buffer after
        // `wipe`, the one function both `Drop` impls call (pinned in the source test below).
        let mut draft = EntryDraft::new();
        assert!(draft.set(
            EntryField::PublicKey,
            CANARY.to_owned(),
            EntryFieldFlag::Clear
        ));
        let ptr = draft.raw_view(EntryField::PublicKey);
        draft.wipe();
        assert!(bytes_at(ptr, CANARY.len()).iter().all(|b| *b == 0));
        let mut form = EntryForm::new("a", "b", "c", CANARY);
        let ptr = form.raw_view(EntryField::PublicKey);
        assert_eq!(bytes_at(ptr, CANARY.len()), CANARY.as_bytes());
        form.wipe();
        assert!(bytes_at(ptr, CANARY.len()).iter().all(|b| *b == 0));
    }

    #[test]
    fn drop_calls_the_wipe_and_the_wipe_zeroizes_in_the_source() {
        let src = include_str!("entry.rs");
        for impl_head in ["impl Drop for EntryDraft", "impl Drop for EntryForm"] {
            let body = src.split(impl_head).nth(1).expect("drop impl");
            let body = body.split("\n}\n").next().expect("body");
            assert!(body.contains("self.wipe()"), "{impl_head}");
            assert!(!body.contains("clear()"), "{impl_head}");
        }
        for wipe_head in [
            "impl EntryDraft {\n    /// Overwrite",
            "impl EntryForm {\n    /// Overwrite",
        ] {
            let body = src.split(wipe_head).nth(1).expect("wipe impl");
            let body = body.split("\n    }\n").next().expect("body");
            assert!(
                body.contains("fn wipe(") && body.contains("text.zeroize()"),
                "{wipe_head}"
            );
        }
    }

    #[test]
    fn the_entry_values_have_one_reader() {
        // Only the host's table builder reads the values of a form, and only the host takes a
        // form: this crate's own sources name the accessor in this file alone.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut readers = Vec::new();
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).expect("dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).expect("source");
                    let production = text.split("#[cfg(test)]").next().unwrap_or("");
                    if production.contains(".columns_for_host(") {
                        readers.push(path);
                    }
                }
            }
        }
        assert!(
            readers.is_empty(),
            "the form's values are read in this crate: {readers:?}"
        );
    }

    #[test]
    fn the_fields_have_the_pack_headers() {
        let headers: Vec<_> = EntryField::ALL.iter().map(|f| f.header()).collect();
        assert_eq!(
            headers,
            ["key_name", "key_type", "fingerprint", "public_key"]
        );
        assert!(EntryField::PublicKey.multiline() && !EntryField::KeyName.multiline());
        for (i, field) in EntryField::ALL.iter().enumerate() {
            assert_eq!(field.index(), i);
        }
    }
}
