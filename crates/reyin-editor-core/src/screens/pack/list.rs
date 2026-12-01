//! Step 1 of the pack flow: pick a pack (mockup P-31 states 1 and 2, E1), and the ranking of the
//! packs against a file that was dropped first.
//!
//! The list is paged within [`PACK_PAGE`]. A pack file that cannot be read is a row with a fixed
//! reason, never an error of the list. The ranking never chooses for the person unless one pack
//! fits strongly and no other is close ([`preselect`]): a close fit is shown and nothing is
//! pre-selected.

use super::api::PackRef;
use crate::screens::api::PLAN_ROW_PAGE_CAP;
use crate::screens::text::{DisplayText, display_text};

/// The most packs one page holds.
pub const PACK_PAGE: u32 = PLAN_ROW_PAGE_CAP;

/// The most characters of a pack name, member title or role name on screen.
pub const MAX_NAME_CHARS: usize = 80;

/// The most characters of a pack description.
pub const MAX_DESCRIPTION_CHARS: usize = 300;

/// The most member titles a pack row shows (a pack has at most 16 members).
pub const MAX_MEMBERS_SHOWN: usize = 16;

/// How the rows of the data relate (the pack's data shape, LP1 section 4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackShape {
    /// Exactly one row.
    One,
    /// Independent rows.
    Rows,
    /// Rows that share a group key (an order number).
    Grouped,
}

impl PackShape {
    /// What the pack needs from a file, in plain words.
    #[must_use]
    pub const fn needs(self) -> &'static str {
        match self {
            Self::One => "a file with one row",
            Self::Rows => "a file with one row for each label set",
            Self::Grouped => "a file where rows with the same key belong to one job",
        }
    }

    /// The short description on a pack card.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::One => "One row",
            Self::Rows => "One job per row",
            Self::Grouped => "Rows grouped into jobs",
        }
    }
}

/// Whether a pack file could be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackRowState {
    /// The pack can be used.
    Ready,
    /// The file could not be read; the row says so and offers nothing else.
    Unreadable,
}

impl PackRowState {
    /// The fixed reason shown on an unreadable pack.
    #[must_use]
    pub const fn sentence(self) -> Option<&'static str> {
        match self {
            Self::Ready => None,
            Self::Unreadable => Some("This pack file cannot be read, so it cannot be used."),
        }
    }
}

/// One saved pack in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackRow {
    /// The pack, an opaque number the host made.
    pub pack: PackRef,
    /// The name (cleaned text).
    pub name: DisplayText,
    /// The description, when there is one.
    pub description: Option<DisplayText>,
    /// The members' titles, in plan order.
    pub members: Vec<DisplayText>,
    /// The data shape.
    pub shape: PackShape,
    /// When it was last used, as the host wrote it.
    pub last_used: Option<DisplayText>,
    /// Whether it can be used.
    pub state: PackRowState,
    /// Built in (read-only, Duplicate only) or saved by the person.
    pub badge: super::key::BuiltinBadge,
    /// The pack asks for a key at print time (a mark on the row, never the key).
    pub asks_for_key: bool,
    /// The pack takes the typed entry form: the built-in key backup set only. Set by
    /// the host from the pack itself, never from a name or an id the page gave.
    pub entry_form: bool,
}

impl PackRow {
    /// A row from raw texts: every text is cleaned and bounded.
    #[must_use]
    pub fn new(
        pack: PackRef,
        name: &str,
        description: Option<&str>,
        members: &[&str],
        shape: PackShape,
        last_used: Option<&str>,
    ) -> Self {
        Self {
            pack,
            name: display_text(name, MAX_NAME_CHARS),
            description: description.map(|d| display_text(d, MAX_DESCRIPTION_CHARS)),
            members: members
                .iter()
                .take(MAX_MEMBERS_SHOWN)
                .map(|m| display_text(m, MAX_NAME_CHARS))
                .collect(),
            shape,
            last_used: last_used.map(|l| display_text(l, 40)),
            state: PackRowState::Ready,
            badge: super::key::BuiltinBadge::Saved,
            asks_for_key: false,
            entry_form: false,
        }
    }

    /// The same row, for a pack that ships with the product.
    #[must_use]
    pub fn builtin(mut self) -> Self {
        self.badge = super::key::BuiltinBadge::BuiltIn;
        self
    }

    /// The same row, for the pack that takes the typed entry form.
    #[must_use]
    pub fn with_entry_form(mut self) -> Self {
        self.entry_form = true;
        self
    }

    /// The same row, for a pack that asks for a key when it prints.
    #[must_use]
    pub fn asking_for_key(mut self) -> Self {
        self.asks_for_key = true;
        self
    }

    /// The same row, for a pack file that could not be read.
    #[must_use]
    pub fn unreadable(mut self) -> Self {
        self.state = PackRowState::Unreadable;
        self
    }

    /// "Shipping label, return address, product label": the members in one line.
    #[must_use]
    pub fn member_summary(&self) -> String {
        self.members
            .iter()
            .map(DisplayText::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// How well a pack fits a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitBand {
    /// Every required member can be filled and the columns match.
    Strong,
    /// Some of it matches; the person decides.
    Close,
}

impl FitBand {
    /// The chip.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Strong => "Fits well",
            Self::Close => "Fits partly",
        }
    }
}

/// One pack ranked against the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FitRow {
    /// The pack.
    pub pack: PackRef,
    /// Its name.
    pub name: DisplayText,
    /// How well it fits.
    pub band: FitBand,
    /// This pack and the next one fit about equally well.
    pub ambiguous: bool,
    /// The required members this file cannot fill (their titles).
    pub missing_members: Vec<DisplayText>,
    /// The pack remembers the columns of a file like this one (its saved matching, P-31 state 11).
    /// It only changes the chip: a close fit still pre-selects nothing.
    pub recognised: bool,
}

/// The chip of a pack whose saved matching fits the file (state 11).
pub const RECOGNISED_SENTENCE: &str = "Its columns look like the file it was saved with.";

impl FitRow {
    /// The same row, marked as recognised from a saved matching.
    #[must_use]
    pub fn recognised(mut self) -> Self {
        self.recognised = true;
        self
    }

    /// A row from raw texts.
    #[must_use]
    pub fn new(pack: PackRef, name: &str, band: FitBand, missing: &[&str]) -> Self {
        Self {
            pack,
            name: display_text(name, MAX_NAME_CHARS),
            band,
            ambiguous: false,
            recognised: false,
            missing_members: missing
                .iter()
                .take(MAX_MEMBERS_SHOWN)
                .map(|m| display_text(m, MAX_NAME_CHARS))
                .collect(),
        }
    }
}

/// The pack to select without being asked: only a single strong fit with no missing member and no
/// equally good neighbour. A close fit pre-selects nothing (UI plan, section 2a).
#[must_use]
pub fn preselect(fits: &[FitRow]) -> Option<PackRef> {
    let mut strong = fits
        .iter()
        .filter(|f| f.band == FitBand::Strong && !f.ambiguous && f.missing_members.is_empty());
    let first = strong.next()?;
    strong.next().is_none().then_some(first.pack)
}

/// The sentence of the "no pack fits this file" state (E1).
pub const NO_FIT_SENTENCE: &str =
    "None of your packs fits this file. Choose a pack yourself, or pick another file.";

/// The sentence of the empty list (no packs saved yet). Creating a pack is a later package.
pub const NO_PACKS_SENTENCE: &str = "You have no label packs yet.";

/// The sentence of a fit with a member the file cannot fill.
#[must_use]
pub fn missing_member_sentence(fit: &FitRow) -> Option<String> {
    let first = fit.missing_members.first()?;
    Some(if fit.missing_members.len() == 1 {
        format!("This file has nothing for the member \u{201c}{first}\u{201d}.")
    } else {
        format!(
            "This file has nothing for \u{201c}{first}\u{201d} and {} more members.",
            fit.missing_members.len() - 1
        )
    })
}
