//! What the pack library screens ask of the host: [`PackLibraryApi`].
//!
//! Make a pack (New), edit one of the person's own, copy a built-in one to edit (Duplicate, which is
//! [`super::PackApi::duplicate_pack`]), bring a pack file in after reviewing it, write a pack out to a
//! file, save "this pack and its column matching" from the Match step, and delete a pack.
//!
//! **The page names nothing.** A pack is a [`PackRef`] the host issued; a file is a handle the host
//! made from the answer of the native open dialog; a label design is a [`super::draft::TemplateChoiceRef`]. No
//! id, path, byte string or JSON text crosses this trait. The two calls that change what the person
//! owns **without** a window of the operating system of their own are saves of a pack that is
//! validated, bounded and written only by the pack store under an id the host made; every print
//! still asks (see [`super::api::UNCONFIRMED_PACK_CALLS`]).

use super::api::PackRef;
use super::draft::{DraftProblem, PackDraft, TemplateChoice};
use super::import::{
    DeleteOutcome, ExportOutcome, ImportChoice, ImportOutcome, PackFileHandle, PackFileOpened,
    PackReviewHandle, PickedPack, RestoreOutcome,
};
use crate::screens::api::{ApiError, TableHandle};
use crate::screens::batch::data_step::FileHint;
use crate::screens::text::{DisplayText, display_text};
use async_trait::async_trait;

/// The code of a refused save of a pack that changed since it was opened.
pub const CODE_PACK_CHANGED: &str = "pack_changed";
/// The code of a refused change of a built-in pack.
pub const CODE_BUILTIN_READ_ONLY: &str = "builtin_read_only";
/// The code of a call for a review the host no longer holds.
pub const CODE_REVIEW_GONE: &str = "review_gone";

/// Where a draft is saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveTarget {
    /// A new pack: the host makes the id, and never replaces a pack that exists.
    New,
    /// The pack the edit was opened for, and only that one.
    Edit(PackRef),
}

/// A pack that was saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedPack {
    /// The pack.
    pub pack: PackRef,
    /// Its name.
    pub name: DisplayText,
}

/// How a save of a draft ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Saved.
    Saved(SavedPack),
    /// Not saved; these are to be put right.
    Problems(Vec<DraftProblem>),
}

/// What "Save the pack and its matching" does about the file's columns (P-31 state 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchingBasis {
    /// The header row is confirmed: columns are saved by their header, and the pack remembers the
    /// columns of this file (so it is recognised next time).
    ByHeader,
    /// The header row is not confirmed: columns are saved by position and nothing is remembered
    /// about the header.
    ByPosition,
}

impl MatchingBasis {
    /// The line the panel shows.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::ByHeader => {
                "Columns are saved by their header, and the pack remembers the columns of this file."
            }
            Self::ByPosition => {
                "The header row is not confirmed, so columns are saved by position and the pack remembers nothing about this file's header."
            }
        }
    }
}

/// The panel's note on what is not saved.
pub const NOT_SAVED_SENTENCE: &str = "No cell of the file is saved. Printers are remembered only when you print with Remember printers ticked.";

/// What the person names the saved copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveMatching {
    /// The name of the saved copy.
    pub name: String,
}

/// One column of the held file, by its place and its header (never a cell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnOption {
    /// The place, from 0.
    pub position: u32,
    /// The header text (cleaned), or "Column N" when the file has no header row or the person has
    /// not confirmed it yet.
    pub name: DisplayText,
    /// The header row is not confirmed: its first row may be data, so no text of it is sent and
    /// `name` is "Column N".
    pub first_row_may_be_data: bool,
}

/// The line shown when the header row of the sample file is not confirmed (the first row may be
/// data, so none of its text is shown).
pub const FIRST_ROW_SENTENCE: &str =
    "First row (may be data): hidden until you confirm the header row on the data step.";

impl ColumnOption {
    /// A column from raw text.
    #[must_use]
    pub fn new(position: u32, name: &str) -> Self {
        Self {
            position,
            name: display_text(name, 80),
            first_row_may_be_data: false,
        }
    }

    /// A column whose header is not confirmed: the place only.
    #[must_use]
    pub fn unconfirmed(position: u32) -> Self {
        Self {
            position,
            name: display_text(&format!("Column {}", u64::from(position) + 1), 80),
            first_row_may_be_data: true,
        }
    }
}

/// What the library screens ask of the host.
#[async_trait(?Send)]
pub trait PackLibraryApi {
    /// The native open dialog for a pack file. `hint` (a dropped file) only sets where the dialog
    /// starts. `Ok(None)`: the person cancelled.
    async fn pick_pack_file(&self, hint: Option<FileHint>) -> Result<Option<PickedPack>, ApiError>;

    /// Read the chosen file (size first, never past 512 KiB), hold its bytes, parse them strictly and
    /// build the review. **Stores nothing, binds nothing, ranks nothing.**
    async fn open_pack_file(&self, file: PackFileHandle) -> Result<PackFileOpened, ApiError>;

    /// Ask the person in a window of the operating system, bound to the SHA-256 of the canonical
    /// bytes the review showed. Only on a confirmation, and only if the held bytes still have that
    /// digest, the pack is saved (keeping both when the id exists). The path is not read again.
    async fn approve_pack_import(
        &self,
        review: PackReviewHandle,
        choice: ImportChoice,
    ) -> Result<ImportOutcome, ApiError>;

    /// Let go of a held review (Back, leaving). Safe twice.
    fn release_pack_review(&self, review: PackReviewHandle);

    /// Write a pack to a file the person names in the native save window (a built-in pack too).
    async fn export_pack(&self, pack: PackRef) -> Result<ExportOutcome, ApiError>;

    /// Open one of the person's own packs for editing. A built-in pack is refused with
    /// [`CODE_BUILTIN_READ_ONLY`].
    async fn open_pack_for_edit(&self, pack: PackRef) -> Result<PackDraft, ApiError>;

    /// The checks of a draft, with the host's knowledge of label designs. Writes nothing.
    async fn check_pack_draft(&self, draft: PackDraft) -> Result<Vec<DraftProblem>, ApiError>;

    /// Save a draft as a new pack, or over the pack it was opened from (refused with
    /// [`CODE_PACK_CHANGED`] when that pack changed since).
    async fn save_pack(
        &self,
        draft: PackDraft,
        target: SaveTarget,
    ) -> Result<SaveOutcome, ApiError>;

    /// How the matching would be saved for the held file.
    async fn matching_basis(&self, table: TableHandle) -> Result<MatchingBasis, ApiError>;

    /// Save a copy of `pack` under the person's name with the matching of the held file. No cell
    /// is read or saved.
    async fn save_pack_matching(
        &self,
        pack: PackRef,
        table: TableHandle,
        save: SaveMatching,
    ) -> Result<SavedPack, ApiError>;

    /// Ask the person in a window, then delete the pack and its saved printer choices. A built-in
    /// pack is refused with [`CODE_BUILTIN_READ_ONLY`].
    async fn delete_pack(&self, pack: PackRef) -> Result<DeleteOutcome, ApiError>;

    /// Put back the version a pack had before its last save over it (one level; the host keeps
    /// it next to the pack). Asks in a window of the operating system, bound to the SHA-256 of the
    /// stored pack. A built-in pack is refused with [`CODE_BUILTIN_READ_ONLY`].
    async fn restore_pack(&self, pack: PackRef) -> Result<RestoreOutcome, ApiError>;

    /// The label designs a member may use, as the host lists them. A Secret variable is listed as
    /// "asked at print time" and offered nowhere else.
    async fn template_choices(&self) -> Result<Vec<TemplateChoice>, ApiError>;

    /// The headers of the held file (never a cell), for the column pickers.
    async fn table_columns(&self, table: TableHandle) -> Result<Vec<ColumnOption>, ApiError>;
}

/// The screens P-31 shows around the library, with the mockup's numbers where it has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryState {
    /// 10: save the pack and the matching, on the Match step.
    SaveMatching,
    /// 11: the saved matching is recognised.
    Recognised,
    /// 12: create a pack.
    Create,
    /// Edit one of the person's own packs.
    Edit,
    /// A built-in pack: read-only, Duplicate is the way.
    BuiltinReadOnly,
    /// Export finished.
    Exported,
    /// Ask before a delete.
    Delete,
}

impl LibraryState {
    /// Every state this package adds besides the import review (see [`super::import::ImportState`]).
    pub const ALL: [Self; 7] = [
        Self::SaveMatching,
        Self::Recognised,
        Self::Create,
        Self::Edit,
        Self::BuiltinReadOnly,
        Self::Exported,
        Self::Delete,
    ];

    /// The mockup's number, or ours.
    #[must_use]
    pub const fn number(self) -> &'static str {
        match self {
            Self::SaveMatching => "10",
            Self::Recognised => "11",
            Self::Create => "12",
            Self::Edit => "L7",
            Self::BuiltinReadOnly => "L8",
            Self::Exported => "L9",
            Self::Delete => "L10",
        }
    }

    /// The heading.
    #[must_use]
    pub const fn heading(self) -> &'static str {
        match self {
            Self::SaveMatching => "Save the pack",
            Self::Recognised => "A pack that knows this file",
            Self::Create => "Create a pack",
            Self::Edit => "Edit the pack",
            Self::BuiltinReadOnly => "A built-in pack",
            Self::Exported => "Pack exported",
            Self::Delete => "Delete this pack?",
        }
    }

    /// The line under the heading.
    #[must_use]
    pub const fn line(self) -> &'static str {
        match self {
            Self::SaveMatching => {
                "Keep this pack and how its columns match this file, as a pack of your own."
            }
            Self::Recognised => {
                "The columns look like the file this pack was saved with. Check the match before you go on."
            }
            Self::Create => "Say which labels go together, how many of each, and when.",
            Self::Edit => "Change your pack. Nothing is printed by saving it.",
            Self::BuiltinReadOnly => {
                "A built-in pack cannot be changed. Duplicate it to change your own copy."
            }
            Self::Exported => "The pack file is saved where you chose.",
            Self::Delete => {
                "The pack and its saved printer choices are removed. This cannot be undone."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_states_p31_10_to_12_each_have_a_view_model() {
        let numbers: Vec<&str> = LibraryState::ALL.iter().map(|s| s.number()).collect();
        for n in ["10", "11", "12"] {
            assert!(numbers.contains(&n), "state {n}");
        }
        let mut sorted = numbers.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), numbers.len());
        for state in LibraryState::ALL {
            assert!(!state.heading().is_empty() && !state.line().is_empty());
        }
        // The mockup's words.
        assert_eq!(LibraryState::SaveMatching.heading(), "Save the pack");
        assert_eq!(LibraryState::Create.heading(), "Create a pack");
        assert!(NOT_SAVED_SENTENCE.contains("No cell"));
        assert!(MatchingBasis::ByPosition.sentence().contains("position"));
        assert!(MatchingBasis::ByHeader.sentence().contains("header"));
    }
}
