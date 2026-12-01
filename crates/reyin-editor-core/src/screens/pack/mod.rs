//! The label pack flow: pick a pack, give it a file, match, check the labels, send.
//!
//! * [`list`]: step 1, the saved packs and the packs that fit a dropped file (P-31 states 1, 2, E1).
//! * [`match_step`]: steps 2 and 3, the shape check, the members' problems and the printer roles
//!   (states 3 to 5, E2). The file itself is read by the batch flow's file step.
//! * [`check`]: step 4, the groups, the entries, the skipped and invalid reasons, the limits
//!   (states 6, 7, E3, E4, E6, 13).
//! * [`send`]: step 5, Print now and Add to queue, the two confirmations of size and problems
//!   (states 8, E5), and the run view after Print now.
//! * [`api`]: [`api::PackApi`] and the opaque handles.
//!
//! * [`library`], [`draft`], [`import`]: making, editing, importing, exporting, saving and deleting
//!   packs (states 10 to 12 and the library states of [`library::LibraryState`]).
//!
//! **Built:** P-31 states 1 to 8, 10 to 12, E1 to E6 and 13 ([`PackState`], [`library::LibraryState`]).
//! **Left out:** 9 (the queue drawer). The selected entry is drawn by the editor as a layout
//! drawing from the sampled text ([`check::ENTRY_LAYOUT_NOTE`]); the engine's own rendered preview is deferred. The built-in key packs, Duplicate and the print-time key prompt
//! are in [`key`]; the key-set entry form of the built-in key backup set ([`entry`],
//! [`key::ENTRY_FORM_AVAILABLE`]) plans a typed row under the editor-typed origin and is on for that
//! pack only. Not built here (seams): authoring prompts or binding a Secret variable, per-run
//! overrides on the Match step, replacing a pack by import, a bundle with label designs.

pub mod api;
pub mod check;
pub mod draft;
pub mod entry;
pub mod fakes;
pub mod fakes_library;
pub mod import;
pub mod key;
pub mod library;
pub mod list;
pub mod match_step;
pub mod send;

pub use api::{GroupRef, PackApi, PackPlanHandle, PackRef, PackRequest, PackRunRef};

/// The five steps of the pack flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackStep {
    /// 1: pick a pack.
    Pack,
    /// 2: the data file.
    File,
    /// 3: match the file to the pack.
    Match,
    /// 4: check the labels.
    Check,
    /// 5: send.
    Send,
}

impl PackStep {
    /// The steps in order.
    pub const ALL: [Self; 5] = [Self::Pack, Self::File, Self::Match, Self::Check, Self::Send];

    /// The title on the stepper.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Pack => "Pack",
            Self::File => "File",
            Self::Match => "Match",
            Self::Check => "Check",
            Self::Send => "Send",
        }
    }

    /// The position, from 1.
    #[must_use]
    pub const fn number(self) -> usize {
        match self {
            Self::Pack => 1,
            Self::File => 2,
            Self::Match => 3,
            Self::Check => 4,
            Self::Send => 5,
        }
    }
}

/// What the flow holds between steps: handles only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackFlow {
    pack: Option<PackRef>,
    table: Option<crate::screens::api::TableHandle>,
    plan: Option<PackPlanHandle>,
    /// The plan was made from the entry form, not from a file: there is no table.
    entered: bool,
}

impl PackFlow {
    /// The pack chosen.
    pub fn choose_pack(&mut self, pack: PackRef) {
        if self.pack != Some(pack) {
            self.plan = None;
            self.entered = false;
        }
        self.pack = Some(pack);
    }

    /// A file was read: a new table makes an old plan stale, and a typed plan is given up.
    pub fn set_table(&mut self, table: crate::screens::api::TableHandle) {
        if self.table != Some(table) || self.entered {
            self.plan = None;
        }
        self.entered = false;
        self.table = Some(table);
    }

    /// The details were typed into the entry form: the held table (a file) no longer applies.
    pub fn set_entered(&mut self) {
        self.table = None;
        self.plan = None;
        self.entered = true;
    }

    /// Whether the plan comes from the entry form.
    #[must_use]
    pub const fn entered(&self) -> bool {
        self.entered
    }

    /// A plan was made.
    pub fn set_plan(&mut self, plan: PackPlanHandle) {
        self.plan = Some(plan);
    }

    /// Forget everything (a new start, leaving).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The pack.
    #[must_use]
    pub const fn pack(&self) -> Option<PackRef> {
        self.pack
    }

    /// The table.
    #[must_use]
    pub const fn table(&self) -> Option<crate::screens::api::TableHandle> {
        self.table
    }

    /// The plan.
    #[must_use]
    pub const fn plan(&self) -> Option<PackPlanHandle> {
        self.plan
    }

    /// Whether `step` may be entered now.
    #[must_use]
    pub fn can_enter(&self, step: PackStep) -> bool {
        match step {
            PackStep::Pack | PackStep::File => true,
            PackStep::Match => self.pack.is_some() && self.table.is_some(),
            PackStep::Check => self.pack.is_some() && (self.table.is_some() || self.entered),
            PackStep::Send => self.plan.is_some(),
        }
    }
}

/// The screens of mockup P-31 this build has. The number is the mockup's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackState {
    /// 1: pick a pack.
    PickPack,
    /// 2: a pack is chosen.
    PackChosen,
    /// 3: drop the file.
    DropFile,
    /// 4: the file is read.
    FileRead,
    /// 5: match the file to the pack.
    Match,
    /// 6: check the labels.
    Check,
    /// 7: odd text in the file, shown as text.
    OddText,
    /// 8: added to the queue.
    Added,
    /// E1: the file does not match any pack.
    NoFit,
    /// E2: a required column is missing.
    MissingColumn,
    /// E3: a problem in a job.
    Problems,
    /// E4: the pack is too large.
    TooLarge,
    /// E5: more than 1,000 prints, asks first.
    Large,
    /// E6: no jobs in the file.
    Empty,
    /// 13: the check step, 390 wide.
    Narrow,
}

impl PackState {
    /// Every state built, in the mockup's order.
    pub const ALL: [Self; 15] = [
        Self::PickPack,
        Self::PackChosen,
        Self::DropFile,
        Self::FileRead,
        Self::Match,
        Self::Check,
        Self::OddText,
        Self::Added,
        Self::NoFit,
        Self::MissingColumn,
        Self::Problems,
        Self::TooLarge,
        Self::Large,
        Self::Empty,
        Self::Narrow,
    ];

    /// The mockup's label.
    #[must_use]
    pub const fn number(self) -> &'static str {
        match self {
            Self::PickPack => "1",
            Self::PackChosen => "2",
            Self::DropFile => "3",
            Self::FileRead => "4",
            Self::Match => "5",
            Self::Check => "6",
            Self::OddText => "7",
            Self::Added => "8",
            Self::NoFit => "E1",
            Self::MissingColumn => "E2",
            Self::Problems => "E3",
            Self::TooLarge => "E4",
            Self::Large => "E5",
            Self::Empty => "E6",
            Self::Narrow => "13",
        }
    }

    /// The step the state is on.
    #[must_use]
    pub const fn step(self) -> PackStep {
        match self {
            Self::PickPack | Self::PackChosen | Self::NoFit => PackStep::Pack,
            Self::DropFile | Self::FileRead => PackStep::File,
            Self::Match | Self::MissingColumn => PackStep::Match,
            Self::Check
            | Self::OddText
            | Self::Problems
            | Self::TooLarge
            | Self::Empty
            | Self::Narrow => PackStep::Check,
            Self::Large | Self::Added => PackStep::Send,
        }
    }

    /// The state of the check step for a summary and the choices made on step 5.
    #[must_use]
    pub fn of_check(summary: &check::PackSummary) -> Self {
        match check::check_kind(summary) {
            check::CheckKind::Ready => Self::Check,
            check::CheckKind::Problems => Self::Problems,
            check::CheckKind::Empty => Self::Empty,
            check::CheckKind::Large => Self::Large,
        }
    }
}

/// The layout the flow is drawn in (the narrow one is 390 wide, as in the batch flow).
pub const NARROW_WIDTH_PX: u32 = 390;

#[cfg(test)]
mod tests;
