//! Step 4 of the pack flow: check the labels (mockup P-31 states 6, 7, E3, E4, E6 and 13).
//!
//! The plan is counted in labels and in prints ("14 labels, 17 prints"). The groups (jobs, for
//! example orders) are listed with a state chip; one group's entries are a text table by member;
//! skipped and invalid entries are listed with a fixed sentence per code. The table is the preview;
//! the selected entry is also drawn by the editor as a layout drawing from the engine's sampled text
//! (`PackApi::entry_drawing`, [`ENTRY_LAYOUT_NOTE`]).
//!
//! Every text that came from the file, the pack or the library is a [`DisplayText`]. A code the
//! build has no sentence for gets [`GENERIC_SKIPPED`] or [`GENERIC_INVALID`]; the code itself
//! only goes to the "Details" disclosure.

use super::api::{GroupRef, PackPlanHandle};
use crate::screens::batch::preview_step::RowText;
use crate::screens::text::{DisplayText, display_text};

/// The most characters of any name or value on this step.
pub const MAX_CHARS: usize = 80;

/// The most rows of the skipped and invalid lists shown at once.
pub const MAX_LISTED: usize = 100;

/// Said under the table until an entry is selected.
pub const PICK_ENTRY_SENTENCE: &str = "Select a label of the job to see it drawn.";
/// What a drawn entry is, said plainly on the screen: only the text of the engine's sample is
/// drawn, a code or a picture is an outline, and anything that is printed only on a condition, or
/// that lies beyond the sample, may be left out.
pub const ENTRY_LAYOUT_NOTE: &str = "This is a layout drawing from the sampled text of the label. QR codes, barcodes, 2D codes, tables, dates, counters and images are drawn as outlines, not as the real thing. Items that print only on a condition may be left out, and the sample may be incomplete.";

/// Said once under the totals when the pack has counters.
pub const COUNTERS_SENTENCE: &str =
    "Counter numbers are an example: they are given out when the labels print.";

/// A plan that holds or asks for a secret value is refused here (the packs with a key come in a
/// later package). One sentence, from one function: [`pack_needs_secret`].
pub const SECRET_REFUSED_SENTENCE: &str =
    "This pack uses a secret value. Packs with secret values are not available here yet.";

/// The sentence of a skipped entry whose code this build does not know.
pub const GENERIC_SKIPPED: &str = "This label is not printed.";

/// The sentence of an invalid entry whose code this build does not know.
pub const GENERIC_INVALID: &str = "This label has a problem and is not printed.";

/// The limits of one pack run, each with its sentence (E4). The numbers are the core's; no screen
/// raises them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackLimit {
    /// More rows than one run reads.
    Rows,
    /// More labels than one run makes.
    Labels,
    /// More prints than one run sends.
    Prints,
    /// More jobs (groups) than one run holds.
    Groups,
}

impl PackLimit {
    /// Every limit, for tests.
    pub const ALL: [Self; 4] = [Self::Rows, Self::Labels, Self::Prints, Self::Groups];

    /// The code the host puts in an error for this limit.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Rows => "pack_too_large_rows",
            Self::Labels => "pack_too_large_labels",
            Self::Prints => "pack_too_large_prints",
            Self::Groups => "pack_too_large_groups",
        }
    }

    /// The limit a host error code names.
    #[must_use]
    pub fn of_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.code() == code)
    }

    /// The sentence, with the limit in it.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Rows => {
                "This file has more than 10,000 rows. Split it, or choose a smaller range of rows."
            }
            Self::Labels => {
                "This pack would make more than 50,000 labels in one go. Split the file."
            }
            Self::Prints => {
                "This pack would print more than 100,000 labels in one go, counting every copy. Split the file."
            }
            Self::Groups => "This file has more jobs than one run can hold. Split the file.",
        }
    }
}

/// Why an entry is not printed, and not a fault (LP-203).
#[must_use]
pub fn skipped_sentence(code: &str) -> &'static str {
    match code {
        "condition-false" => "Not needed for this job, so it is left out.",
        "copies-zero" => "The number of copies is 0, so it is left out.",
        "group-blocked" => "Left out because another label of the same job has a problem.",
        _ => GENERIC_SKIPPED,
    }
}

/// The codes [`skipped_sentence`] knows, for tests.
pub const KNOWN_SKIPPED: [&str; 3] = ["condition-false", "copies-zero", "group-blocked"];

/// What is wrong with an invalid entry, in plain words.
#[must_use]
pub fn invalid_sentence(code: &str) -> &'static str {
    match code {
        "pack-group-conflict" => {
            "Rows of the same job disagree on a value that must be the same. Fix the file."
        }
        "pack-include-error" => "The rule for whether this label is needed could not be applied.",
        "pack-copies-invalid" => "The number of copies is not a whole number of 0 or more.",
        "pack-entry-too-large" => "This label needs more data than one label can hold.",
        "pack-private-key-in-public-field"
        | "pack-secret-invalid"
        | "pack-secret-too-long"
        | "pack-secret-roundtrip"
        | "pack-secret-raw-refused" => {
            "A secret value is involved. Packs with secret values are not available here yet."
        }
        _ => GENERIC_INVALID,
    }
}

/// The codes [`invalid_sentence`] knows, for tests.
pub const KNOWN_INVALID: [&str; 8] = [
    "pack-group-conflict",
    "pack-include-error",
    "pack-copies-invalid",
    "pack-entry-too-large",
    "pack-private-key-in-public-field",
    "pack-secret-invalid",
    "pack-secret-too-long",
    "pack-secret-roundtrip",
];

/// How one job (group) stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupState {
    /// Every label of it prints.
    Ready,
    /// Some labels are left out or have a problem.
    NeedsAttention,
    /// Nothing of it prints.
    Blocked,
}

impl GroupState {
    /// The chip.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::NeedsAttention => "Needs attention",
            Self::Blocked => "Blocked",
        }
    }
}

/// One job (group) of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupRow {
    /// The group, an opaque number.
    pub group: GroupRef,
    /// Its position in the plan, from 1.
    pub number: u32,
    /// What names it in the file (an order number): data text.
    pub key: DisplayText,
    /// Entries in it.
    pub entries: u32,
    /// How it stands.
    pub state: GroupState,
}

impl GroupRow {
    /// A row from raw texts.
    #[must_use]
    pub fn new(group: GroupRef, number: u32, key: &str, entries: u32, state: GroupState) -> Self {
        Self {
            group,
            number,
            key: display_text(key, MAX_CHARS),
            entries,
            state,
        }
    }
}

/// How one entry stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryStateView {
    /// It prints.
    Ready,
    /// It does not print, and that is expected: the code is the engine's.
    Skipped(DisplayText),
    /// It does not print because of a problem: the code is the engine's.
    Invalid(DisplayText),
}

impl EntryStateView {
    /// A skipped entry from its code.
    #[must_use]
    pub fn skipped(code: &str) -> Self {
        Self::Skipped(display_text(code, 64))
    }

    /// An invalid entry from its code.
    #[must_use]
    pub fn invalid(code: &str) -> Self {
        Self::Invalid(display_text(code, 64))
    }

    /// The sentence for a skipped or invalid entry.
    #[must_use]
    pub fn sentence(&self) -> Option<&'static str> {
        match self {
            Self::Ready => None,
            Self::Skipped(code) => Some(skipped_sentence(code.as_str())),
            Self::Invalid(code) => Some(invalid_sentence(code.as_str())),
        }
    }
}

/// One label (entry) of a group: the member it is for, its copies and the resolved text of its
/// variables. A secret is withheld: it has no text ([`RowText::masked`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryRow {
    /// The entry's number in the plan.
    pub number: u32,
    /// The member's title.
    pub member: DisplayText,
    /// How many prints.
    pub copies: u32,
    /// How it stands.
    pub state: EntryStateView,
    /// The resolved texts (empty for an entry that does not print).
    pub texts: Vec<RowText>,
    /// The first source rows of the file, as row numbers.
    pub source_rows: Vec<u64>,
}

/// One printer's share of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterTotal {
    /// The printer role's name and the printer, as one cleaned text.
    pub printer: DisplayText,
    /// Labels it gets.
    pub labels: u64,
    /// Prints it gets, counting every copy.
    pub prints: u64,
}

/// One member's share of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberTotal {
    /// The member's title.
    pub member: DisplayText,
    /// Labels it makes.
    pub labels: u64,
    /// Its entries that do not print because of a problem.
    pub invalid: u64,
    /// Its entries that are left out.
    pub skipped: u64,
}

/// A finding that stops the plan from starting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackBlockingView {
    /// The printer's driver has not passed the hostile-value test set.
    DriverNotReady(Option<DisplayText>),
    /// A label holds a raw printer command and the data is untrusted.
    RawElement,
    /// A finding this build has no sentence for.
    Other(DisplayText),
}

impl PackBlockingView {
    /// From the engine's slug.
    #[must_use]
    pub fn from_slug(slug: &str, printer: Option<&str>) -> Self {
        match slug {
            "driver_not_automation_safe" => {
                Self::DriverNotReady(printer.map(|p| display_text(p, MAX_CHARS)))
            }
            "raw_element_in_untrusted_batch" => Self::RawElement,
            other => Self::Other(display_text(other, 64)),
        }
    }

    /// The sentence.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        match self {
            Self::DriverNotReady(_) => DisplayText::fixed_sentence(
                "Batch printing is not available for this printer yet. Single labels still work.",
            ),
            Self::RawElement => DisplayText::fixed_sentence(
                "A label holds a raw printer command, which is not allowed for data from a file.",
            ),
            Self::Other(_) => DisplayText::fixed_sentence("Reyin found a problem with this pack."),
        }
    }
}

/// A finding that does not stop the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackNoticeView {
    /// A label design changed since the pack was made.
    TemplateChanged,
    /// Two labels of one printer use different media.
    MediaDiffers,
    /// A notice this build has no sentence for.
    Other(DisplayText),
}

impl PackNoticeView {
    /// From the engine's slug.
    #[must_use]
    pub fn from_slug(slug: &str) -> Self {
        match slug {
            "template-changed" => Self::TemplateChanged,
            "media-differs-same-printer" => Self::MediaDiffers,
            other => Self::Other(display_text(other, 64)),
        }
    }

    /// The sentence.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        match self {
            Self::TemplateChanged => DisplayText::fixed_sentence(
                "A label design changed since this pack was made. Check the labels below.",
            ),
            Self::MediaDiffers => DisplayText::fixed_sentence(
                "One printer gets labels of different sizes. It stops and waits when the size changes.",
            ),
            Self::Other(_) => DisplayText::fixed_sentence("Reyin has a note about this pack."),
        }
    }
}

/// What the plan found. Counts and sentences; the rows stay in the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackSummary {
    /// The plan the host holds.
    pub plan: PackPlanHandle,
    /// The pack's name.
    pub pack_name: DisplayText,
    /// Entries in all.
    pub entries: u64,
    /// Labels that print (ready entries).
    pub labels: u64,
    /// Prints, counting every copy.
    pub prints: u64,
    /// Entries with a problem.
    pub invalid: u64,
    /// Entries left out.
    pub skipped: u64,
    /// Jobs (groups).
    pub groups: u64,
    /// Rows left out because their group key is empty.
    pub key_empty_rows: u64,
    /// Per member.
    pub members: Vec<MemberTotal>,
    /// Per printer.
    pub printers: Vec<PrinterTotal>,
    /// What stops it.
    pub blocking: Vec<PackBlockingView>,
    /// What does not.
    pub notices: Vec<PackNoticeView>,
    /// The pack has counters.
    pub has_counters: bool,
    /// A secret value is bound or asked for.
    pub secret_present: bool,
    /// The one key the pack asks for at print time (a pack with a key from a data column, or with
    /// more than one prompt, has none here and is refused).
    pub key_prompt: Option<super::key::KeyPrompt>,
}

impl PackSummary {
    /// Whether anything prints at all.
    #[must_use]
    pub const fn has_labels(&self) -> bool {
        self.labels > 0
    }

    /// "14 labels, 17 prints".
    #[must_use]
    pub fn counts_line(&self) -> String {
        use crate::screens::batch::data_step::group_thousands as g;
        let labels = if self.labels == 1 { "label" } else { "labels" };
        let prints = if self.prints == 1 { "print" } else { "prints" };
        format!("{} {labels}, {} {prints}", g(self.labels), g(self.prints))
    }

    /// "5 labels to Shipping printer, 6 to Label printer".
    #[must_use]
    pub fn printer_line(&self) -> String {
        self.printers
            .iter()
            .map(|p| format!("{} to {}", p.labels, p.printer))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The one function that refuses a plan that holds a secret value the print-time prompt cannot
/// carry: a secret read from a data column, or a pack with more than one prompt. A pack with
/// exactly one prompt is not refused here: it asks for the key at the send step
/// ([`asks_for_key`]).
#[must_use]
pub fn pack_needs_secret(summary: &PackSummary) -> Option<&'static str> {
    (summary.secret_present && summary.key_prompt.is_none()).then_some(SECRET_REFUSED_SENTENCE)
}

/// The prompt of a plan that asks for one key at print time.
#[must_use]
pub fn asks_for_key(summary: &PackSummary) -> Option<&super::key::KeyPrompt> {
    summary.key_prompt.as_ref()
}

/// What the check step is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckLoad {
    /// The plan is being made (cancel is offered).
    Planning,
    /// The plan could not be made for a reason that has a sentence.
    Limit(PackLimit),
    /// The plan could not be made.
    Failed(Option<&'static str>),
    /// The plan is there.
    Ready(Box<PackSummary>),
}

/// The state of the check step by the number of mockup P-31.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckKind {
    /// 6: the labels, ready.
    Ready,
    /// E3: a problem in a job, with the valid labels still to print.
    Problems,
    /// E6: nothing in the file makes a label.
    Empty,
    /// E5: more than 1,000 prints, asks first.
    Large,
}

/// Which kind of check this summary is.
#[must_use]
pub fn check_kind(summary: &PackSummary) -> CheckKind {
    if !summary.has_labels() && summary.invalid == 0 {
        CheckKind::Empty
    } else if summary.invalid > 0 {
        CheckKind::Problems
    } else if crate::screens::batch::run_step::needs_large_confirmation(summary.prints) {
        CheckKind::Large
    } else {
        CheckKind::Ready
    }
}
