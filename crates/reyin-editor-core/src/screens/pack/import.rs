//! Bringing a pack file in: the review, the file problems and the answers.
//!
//! A pack file is **hostile input**. The host reads it only after the person chose it in the native
//! open dialog, holds the bytes, parses them strictly and builds [`PackReview`] from the parsed
//! pack. Nothing is stored, bound, ranked or trusted until the person approves it in a window of
//! the operating system, and that approval is bound to the SHA-256 of the canonical bytes shown
//! here. Every text of the review is a [`DisplayText`]; a file that does not parse is a
//! [`PackFileProblem`] with one fixed sentence per code and never echoes the file.

use super::api::PackRef;
use super::list::{MAX_NAME_CHARS, PackShape};
use crate::screens::text::{DisplayText, display_text};

/// Most members a review lists.
pub const MAX_REVIEW_MEMBERS: usize = 16;
/// Most constant keys a review lists.
pub const MAX_REVIEW_KEYS: usize = 16;
/// Most secret fields filled from a column that a review lists.
pub const MAX_REVIEW_SECRETS: usize = 16;

macro_rules! opaque {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct $name(u64);
        impl $name {
            /// Make a handle. Host adapters and fakes only (scan test).
            #[must_use]
            pub const fn issue(id: u64) -> Self {
                Self(id)
            }
            /// The number, for the host's own table.
            #[must_use]
            pub const fn id(self) -> u64 {
                self.0
            }
        }
    };
}

opaque!(
    /// A pack file the person chose in the native dialog. Made only by the host and the fakes.
    PackFileHandle
);
opaque!(
    /// A pack file the host has read and holds for review. Made only by the host and the fakes.
    PackReviewHandle
);

/// The pack file the person chose in the native dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedPack {
    /// Pass it to `open_pack_file`.
    pub handle: PackFileHandle,
    /// The file's name, for the screen.
    pub name: DisplayText,
    /// The size, if the host could read it.
    pub size_bytes: Option<u64>,
}

/// How often a member of a reviewed pack prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewRepeat {
    /// Once for the job.
    Once,
    /// Once for each row.
    PerRow,
    /// Once for each line of an order.
    PerLine,
}

impl ReviewRepeat {
    /// The words.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Once => "Once for the job",
            Self::PerRow => "Once for each row",
            Self::PerLine => "Once for each line",
        }
    }
}

/// One label of a pack file under review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewMember {
    /// Its title (cleaned).
    pub title: DisplayText,
    /// How often it prints.
    pub repeat: ReviewRepeat,
    /// The label design the file names (an id, as text; never opened or fetched).
    pub template: DisplayText,
    /// Whether the design is in the person's library.
    pub template_found: bool,
    /// The printer role.
    pub role: DisplayText,
}

impl ReviewMember {
    /// A member from raw texts.
    #[must_use]
    pub fn new(
        title: &str,
        repeat: ReviewRepeat,
        template: &str,
        template_found: bool,
        role: &str,
    ) -> Self {
        Self {
            title: display_text(title, MAX_NAME_CHARS),
            repeat,
            template: display_text(template, MAX_NAME_CHARS),
            template_found,
            role: display_text(role, 40),
        }
    }

    /// The line about the design.
    #[must_use]
    pub const fn template_sentence(&self) -> &'static str {
        if self.template_found {
            "Found in your label designs"
        } else {
            "Not found: you choose one when you use it"
        }
    }
}

/// A field of a label design that holds a key (a Secret variable) and that a pack file fills from a
/// column of the data. The review names every one: the person approves the file knowing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewSecret {
    /// The label (member) of the pack, by its title.
    pub label: DisplayText,
    /// The field of the label design.
    pub variable: DisplayText,
    /// The column it is filled from, by header or by place.
    pub column: DisplayText,
}

impl ReviewSecret {
    /// From raw texts.
    #[must_use]
    pub fn new(label: &str, variable: &str, column: &str) -> Self {
        Self {
            label: display_text(label, MAX_NAME_CHARS),
            variable: display_text(variable, 64),
            column: display_text(column, 80),
        }
    }
}

/// What the person sees of a pack file before they decide. Built by the host from the parsed pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackReview {
    /// The held file, for the approval.
    pub review: PackReviewHandle,
    /// The file's name (cleaned).
    pub file_name: DisplayText,
    /// The size of the file in bytes.
    pub size_bytes: u64,
    /// The pack's name.
    pub name: DisplayText,
    /// The description, when there is one.
    pub description: Option<DisplayText>,
    /// The data shape.
    pub shape: PackShape,
    /// The group key columns.
    pub group_columns: Vec<DisplayText>,
    /// The labels.
    pub members: Vec<ReviewMember>,
    /// The printer roles.
    pub roles: Vec<DisplayText>,
    /// How many fixed values the pack holds.
    pub constants: u32,
    /// The names of the variables that have a fixed value (never the values).
    pub constant_keys: Vec<DisplayText>,
    /// How many keys the pack asks for at print time.
    pub key_prompts: u32,
    /// Every secret field of a label design that the pack fills from a column, with the column.
    /// (The product does not refuse such a pack: it prints the key from the data and never saves
    /// it. The person is told here instead.)
    pub key_fields: Vec<ReviewSecret>,
    /// Every label design the pack names that is one of the key labels (an id starting `key:`).
    pub key_templates: Vec<DisplayText>,
    /// Whether it carries the header signature of a file.
    pub has_signature: bool,
    /// The SHA-256 of the canonical bytes that would be stored: 64 lower-case hex digits.
    pub sha256: String,
    /// A pack with the same id is already saved: the import would keep both.
    pub id_exists: bool,
}

impl PackReview {
    /// The digest in groups of eight, as the review shows it.
    #[must_use]
    pub fn digest_groups(&self) -> String {
        digest_groups(&self.sha256)
    }

    /// The sentence about the id.
    #[must_use]
    pub const fn keep_both_sentence(&self) -> Option<&'static str> {
        if self.id_exists {
            Some("A pack like this is already saved. Both are kept; nothing is replaced.")
        } else {
            None
        }
    }
}

/// The note under every review: what the import does not do.
pub const NOTHING_PRINTED_SENTENCE: &str =
    "Nothing is printed, and no printer or label design is bound.";

/// `hex` in groups of eight, separated by a space.
#[must_use]
pub fn digest_groups(hex: &str) -> String {
    let chars: Vec<char> = hex.chars().filter(char::is_ascii_hexdigit).collect();
    chars
        .chunks(8)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Why a pack file cannot be reviewed. One fixed sentence per case; nothing of the file is echoed
/// except the JSON pointer of a key-shaped string, as cleaned text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackFileProblem {
    /// Larger than 512 KiB.
    TooLarge,
    /// Not a pack file.
    NotAPack,
    /// Written by a newer version.
    NewerVersion,
    /// An id that is reserved for built-in packs.
    ReservedId,
    /// A string that looks like key material, at this place (a JSON pointer).
    KeyMaterial(DisplayText),
    /// More labels than a pack may have.
    TooManyMembers,
    /// The same name twice in one object.
    DuplicateKeys,
    /// Nested deeper than a pack file may be.
    TooDeep,
    /// The file could not be read.
    Unreadable,
    /// The file changed after it was chosen.
    Changed,
    /// Not a plain file (a folder or a link).
    NotAFile,
    /// Any other reason, or one this version does not know.
    Other,
}

impl PackFileProblem {
    /// The fixed sentence.
    #[must_use]
    pub const fn sentence(&self) -> &'static str {
        match self {
            Self::TooLarge => "This file is larger than a pack file may be (512 KiB).",
            Self::NotAPack => "This file is not a label pack.",
            Self::NewerVersion => {
                "This pack was made by a newer version of the editor. Update the editor to open it."
            }
            Self::ReservedId => "This file uses a name that only built-in packs may use.",
            Self::KeyMaterial(_) => {
                "A text in this file looks like a key. A pack never holds a key, so it is not opened."
            }
            Self::TooManyMembers => "This pack has more labels than a pack may have (16).",
            Self::DuplicateKeys => "This file names the same setting twice, so it is not opened.",
            Self::TooDeep => "This file is nested more deeply than a pack file may be.",
            Self::Unreadable => "This file could not be read.",
            Self::Changed => "The file changed after you chose it. Choose it again.",
            Self::NotAFile => "This is not a plain file. Choose a pack file.",
            Self::Other => "This file cannot be opened as a pack.",
        }
    }

    /// The place of a key-shaped text, when the problem has one.
    #[must_use]
    pub fn pointer(&self) -> Option<&DisplayText> {
        match self {
            Self::KeyMaterial(p) => Some(p),
            _ => None,
        }
    }

    /// The problem of a code of the pack parser (`E-PACK-...`); a code this version does not know
    /// is [`PackFileProblem::Other`]. `pointer` is cleaned here.
    #[must_use]
    pub fn from_code(code: &str, pointer: &str) -> Self {
        match code {
            "E-PACK-TOO-LARGE" => Self::TooLarge,
            "E-PACK-FORMAT" | "E-PACK-SYNTAX" | "E-PACK-VERSION" => Self::NotAPack,
            "E-PACK-VERSION-NEWER" => Self::NewerVersion,
            "E-PACK-ID-RESERVED" | "E-PACK-BUILTIN-READONLY" => Self::ReservedId,
            "E-PACK-KEY-MATERIAL" => Self::KeyMaterial(display_text(pointer, 80)),
            "E-PACK-MEMBERS" => Self::TooManyMembers,
            "E-PACK-KEY" => Self::DuplicateKeys,
            "E-PACK-NESTING" => Self::TooDeep,
            "E-PACK-IO" => Self::Unreadable,
            _ => Self::Other,
        }
    }
}

/// What opening a pack file gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackFileOpened {
    /// The file is held and can be reviewed. Nothing is stored.
    Ready(Box<PackReview>),
    /// The file cannot be used.
    Problem(PackFileProblem),
}

/// What the person decides about a reviewed file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportChoice {
    /// Save it (next to a pack with the same id: both are kept, nothing is replaced).
    KeepBoth,
    /// Do not save it.
    Cancel,
}

/// What a finished import names: the pack as it was saved. With "keep both" the saved copy has
/// another id than the file, so its code differs from the one the review showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportDone {
    /// Its name.
    pub name: DisplayText,
    /// The id the pack was saved under.
    pub id: DisplayText,
    /// The SHA-256 of the saved bytes: 64 lower-case hex digits.
    pub sha256: String,
    /// The id differs from the one in the file (the other pack was kept).
    pub kept_both: bool,
}

impl ImportDone {
    /// The code in groups of eight.
    #[must_use]
    pub fn digest_groups(&self) -> String {
        digest_groups(&self.sha256)
    }

    /// The sentence about the other id, when both were kept.
    #[must_use]
    pub const fn kept_both_sentence(&self) -> Option<&'static str> {
        if self.kept_both {
            Some("The saved copy has another id, so its code differs from the one you reviewed.")
        } else {
            None
        }
    }
}

/// How an import ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportOutcome {
    /// Saved.
    Imported {
        /// The new pack.
        pack: PackRef,
        /// What was saved: name, id and code.
        done: Box<ImportDone>,
    },
    /// The person did not confirm in the window, or cancelled. Nothing was stored.
    Declined,
    /// The held file does not match what the window showed. Nothing was stored.
    Changed,
    /// The file could not be saved.
    Problem(PackFileProblem),
}

/// The screens of the import, each with a view-model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportState {
    /// Nothing chosen: the Import button and the limit sentence.
    Idle,
    /// The file is being read.
    Reading,
    /// The review.
    Review(Box<PackReview>),
    /// The file cannot be used.
    Problem(PackFileProblem),
    /// Saved.
    Done(Box<ImportDone>),
    /// Not saved: the person declined.
    Declined,
}

impl ImportState {
    /// The mockup-style label of the state.
    #[must_use]
    pub const fn number(&self) -> &'static str {
        match self {
            Self::Idle => "L1",
            Self::Reading => "L2",
            Self::Review(_) => "L3",
            Self::Problem(_) => "L4",
            Self::Done(_) => "L5",
            Self::Declined => "L6",
        }
    }

    /// The heading.
    #[must_use]
    pub const fn heading(&self) -> &'static str {
        match self {
            Self::Idle => "Import a pack",
            Self::Reading => "Reading the file",
            Self::Review(_) => "Review this pack",
            Self::Problem(_) => "This file cannot be used",
            Self::Done(_) => "Pack imported",
            Self::Declined => "Not imported",
        }
    }

    /// The line under the heading.
    #[must_use]
    pub const fn line(&self) -> &'static str {
        match self {
            Self::Idle => {
                "Choose a pack file. You see what is in it before anything is saved. A pack file is at most 512 KiB."
            }
            Self::Reading => "The file is read and checked. Nothing is saved yet.",
            Self::Review(_) => {
                "Check the pack and the code below. Your computer asks you to confirm before it is saved."
            }
            Self::Problem(p) => p.sentence(),
            Self::Done(_) => "The pack is in your list. Nothing was printed.",
            Self::Declined => "Nothing was saved.",
        }
    }
}

/// How a restore of the previous version of a pack ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// The pack is back to the version it had before its last save.
    Restored,
    /// The person did not confirm. Nothing changed.
    Declined,
    /// There is no previous version (the pack was not saved over, or it was restored already).
    NothingToRestore,
    /// The pack or its previous version changed since the window was shown. Nothing changed.
    Changed,
}

/// How an export ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportOutcome {
    /// Written to the file the person chose in the save window.
    Saved(DisplayText),
    /// The person cancelled the window. Nothing was written.
    Cancelled,
}

/// How a delete ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The pack and its saved printer choices are gone.
    Deleted,
    /// The person did not confirm. Nothing changed.
    Declined,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_is_shown_in_groups_of_eight() {
        let hex = "0123456789abcdef".repeat(4);
        let shown = digest_groups(&hex);
        assert_eq!(shown.split(' ').count(), 8);
        assert!(shown.split(' ').all(|g| g.len() == 8));
        assert_eq!(shown.replace(' ', ""), hex);
    }

    #[test]
    fn pack_file_problems_have_fixed_sentences_unknown_is_generic() {
        let all = [
            PackFileProblem::TooLarge,
            PackFileProblem::NotAPack,
            PackFileProblem::NewerVersion,
            PackFileProblem::ReservedId,
            PackFileProblem::KeyMaterial(display_text("/name", 80)),
            PackFileProblem::TooManyMembers,
            PackFileProblem::DuplicateKeys,
            PackFileProblem::TooDeep,
            PackFileProblem::Unreadable,
            PackFileProblem::Changed,
            PackFileProblem::NotAFile,
            PackFileProblem::Other,
        ];
        let mut sentences: Vec<&str> = all.iter().map(PackFileProblem::sentence).collect();
        sentences.sort_unstable();
        sentences.dedup();
        assert_eq!(sentences.len(), all.len());
        assert_eq!(
            PackFileProblem::from_code("E-PACK-NOT-A-CODE", "/x"),
            PackFileProblem::Other
        );
        // The pointer is cleaned text; the sentence never carries it.
        let p = PackFileProblem::from_code("E-PACK-KEY-MATERIAL", "/a\u{202E}<b>\n/c");
        assert!(!p.sentence().contains("<b>"));
        assert!(!p.pointer().expect("pointer").as_str().contains('\u{202E}'));
    }

    #[test]
    fn import_review_states_each_have_a_view_model() {
        let review = PackReview {
            review: PackReviewHandle::issue(1),
            file_name: display_text("a.reyin-pack.json", 80),
            size_bytes: 10,
            name: display_text("Orders", 80),
            description: None,
            shape: PackShape::Rows,
            group_columns: Vec::new(),
            members: vec![ReviewMember::new(
                "A",
                ReviewRepeat::PerRow,
                "t",
                false,
                "default",
            )],
            roles: Vec::new(),
            constants: 0,
            constant_keys: Vec::new(),
            key_prompts: 0,
            key_fields: Vec::new(),
            key_templates: Vec::new(),
            has_signature: false,
            sha256: "a".repeat(64),
            id_exists: true,
        };
        let states = [
            ImportState::Idle,
            ImportState::Reading,
            ImportState::Review(Box::new(review.clone())),
            ImportState::Problem(PackFileProblem::TooLarge),
            ImportState::Done(Box::new(ImportDone {
                name: display_text("Orders", 80),
                id: display_text("my-orders", 80),
                sha256: "0123456789abcdef".repeat(4),
                kept_both: true,
            })),
            ImportState::Declined,
        ];
        let mut numbers: Vec<&str> = states.iter().map(ImportState::number).collect();
        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(numbers.len(), states.len());
        assert!(
            states
                .iter()
                .all(|s| !s.heading().is_empty() && !s.line().is_empty())
        );
        assert!(review.keep_both_sentence().is_some());
        assert_eq!(
            review.members[0].template_sentence(),
            "Not found: you choose one when you use it"
        );
    }
}
