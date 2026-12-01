//! Steps 2 and 3 of the pack flow: the file against the pack, and each member against the file
//! (mockup P-31 states 3, 4, 5, E1, E2). The file step is the batch flow's own
//! (`batch::data_step`); this file holds the shape check and the match cards.

use crate::screens::api::PrinterChoice;
use crate::screens::pack::list::{MAX_NAME_CHARS, PackShape};
use crate::screens::text::{DisplayText, display_text};

/// The result of comparing the file's rows with the pack's shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShapeCheck {
    /// The file has the shape the pack needs.
    Fits,
    /// It does not: Continue is off and the sentence says why.
    Mismatch {
        /// What the pack needs.
        needs: PackShape,
        /// How many rows the file has.
        rows: u64,
    },
}

impl ShapeCheck {
    /// Whether the person may continue.
    #[must_use]
    pub const fn can_continue(&self) -> bool {
        matches!(self, Self::Fits)
    }

    /// The sentence of a mismatch.
    #[must_use]
    pub fn sentence(&self) -> Option<String> {
        match self {
            Self::Fits => None,
            Self::Mismatch { needs, rows } => Some(format!(
                "This pack needs {}. This file has {} {}.",
                needs.needs(),
                rows,
                if *rows == 1 { "row" } else { "rows" }
            )),
        }
    }
}

/// One problem of a member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberProblem {
    /// The file has no column for a variable the label needs.
    MissingColumn(DisplayText),
    /// A value needs to know its locale (decimal comma or point).
    LocaleRequired(DisplayText),
    /// Two columns could fill one variable.
    TwoColumns(DisplayText),
    /// The label design the pack names is not in the library.
    TemplateNotFound,
}

impl MemberProblem {
    /// A missing column from a variable name.
    #[must_use]
    pub fn missing(variable: &str) -> Self {
        Self::MissingColumn(display_text(variable, MAX_NAME_CHARS))
    }

    /// The sentence. A variable name is data text; it only ever travels as a text node.
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::MissingColumn(v) => format!("The file has no column for \u{201c}{v}\u{201d}."),
            Self::LocaleRequired(v) => {
                format!("Say how numbers are written for \u{201c}{v}\u{201d}.")
            }
            Self::TwoColumns(v) => format!("Two columns could fill \u{201c}{v}\u{201d}."),
            Self::TemplateNotFound => {
                "The label design for this member is not in your library.".to_owned()
            }
        }
    }
}

/// One member of the pack, shown only when something is wrong with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberCard {
    /// The member's title.
    pub title: DisplayText,
    /// What is wrong.
    pub problems: Vec<MemberProblem>,
}

impl MemberCard {
    /// A card from a raw title.
    #[must_use]
    pub fn new(title: &str, problems: Vec<MemberProblem>) -> Self {
        Self {
            title: display_text(title, MAX_NAME_CHARS),
            problems,
        }
    }
}

/// Whether the match step may continue: the shape fits, every role has a printer and no card has
/// a problem that blocks.
#[must_use]
pub fn can_continue(shape: &ShapeCheck, cards: &[MemberCard], roles: &[RoleView]) -> bool {
    shape.can_continue()
        && cards.iter().all(|c| c.problems.is_empty())
        && roles.iter().all(|r| r.printer.is_some())
}

/// A printer role of the pack and the printer it is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleView {
    /// The role's name ("Shipping printer").
    pub role: DisplayText,
    /// The printer now, if any.
    pub printer: Option<PrinterChoice>,
    /// The printer's name, if bound.
    pub printer_name: Option<DisplayText>,
    /// The binding came from the local binding store.
    pub remembered: bool,
}

impl RoleView {
    /// A role from raw texts.
    #[must_use]
    pub fn new(role: &str, printer: Option<(PrinterChoice, &str)>, remembered: bool) -> Self {
        Self {
            role: display_text(role, MAX_NAME_CHARS),
            printer: printer.map(|p| p.0),
            printer_name: printer.map(|p| display_text(p.1, MAX_NAME_CHARS)),
            remembered,
        }
    }
}
