//! Step 5 of the pack flow: send (mockup P-31 states 8, E5), and the small run view after
//! "Print now".
//!
//! "Add to queue" and "Print now" both ask the person in a window of the operating system, so
//! nothing here starts anything: the screen only chooses what to ask for. A plan with invalid
//! entries needs an explicit "Print the valid ones" ([`SendOptions::accept_invalid`]); more than
//! `CONFIRM_LARGE_PRINTS` prints need the box "I checked the printers and paper" for both choices.
//!
//! The run view is smaller than the batch's: counts, state, pause, continue, stop and retry the
//! failed labels. A pack's entries are not a file's rows (an entry is a member of a job, not a row
//! with a line), so the batch run view cannot carry them without a change of its row type.

use super::check::{PackSummary, pack_needs_secret};
use crate::screens::batch::run_step::needs_large_confirmation;
use crate::screens::text::DisplayText;

/// What the person chose to send.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendOptions {
    /// The person agreed to print the valid labels and leave the invalid ones.
    pub accept_invalid: bool,
    /// Also remember the printers of this send for this pack. The host writes what the person
    /// confirmed in the window, and only after the send went through.
    pub remember_printers: bool,
}

/// Where the labels go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendKind {
    /// Print at once.
    PrintNow,
    /// Wait in the queue.
    AddToQueue,
}

impl SendKind {
    /// The button.
    #[must_use]
    pub const fn button(self) -> &'static str {
        match self {
            Self::PrintNow => "Print now",
            Self::AddToQueue => "Add to queue",
        }
    }
}

/// What a send ended with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    /// The person did not confirm in the operating system's window: nothing was started or added.
    Declined,
    /// A run started, or the same plan had started one (`created` false).
    Started {
        /// The run.
        run: super::api::PackRunRef,
        /// False when the run existed.
        created: bool,
    },
    /// The plan is in the queue, or was (`created` false).
    Queued {
        /// False when it was already there.
        created: bool,
    },
    /// The file or the settings are not what the check step showed.
    Changed,
}

/// The sentence of a send that changed under the person.
pub const CHANGED_SENTENCE: &str = "The file or the settings changed. Check the labels again.";

/// Said when the plan is refused and its findings are on the screen, below the notice.
pub const BLOCKED_SEE_FINDINGS_SENTENCE: &str =
    "Reyin cannot send this plan. See the findings below.";

/// Said when the plan is refused and no finding is on the screen to point at.
pub const BLOCKED_SENTENCE: &str = "Reyin cannot send this plan. Nothing was sent.";

/// The refusal sentence, pointing at the findings only when at least one is rendered.
#[must_use]
pub fn blocked_sentence(findings_shown: bool) -> &'static str {
    if findings_shown {
        BLOCKED_SEE_FINDINGS_SENTENCE
    } else {
        BLOCKED_SENTENCE
    }
}

/// Why a send is not offered, as one fixed sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendBlock {
    /// A secret is involved.
    Secret,
    /// A finding stops the plan. Its sentence does not point at the findings.
    Blocking,
    /// Nothing prints.
    Nothing,
    /// A problem needs "Print the valid ones".
    InvalidNotAccepted,
    /// More than 1,000 prints and the box is not ticked.
    LargeNotChecked,
    /// The pack asks for a key and none is typed.
    KeyMissing,
    /// The pack asks for a key and the person chose the queue.
    KeyNotQueued,
}

impl SendBlock {
    /// The sentence.
    #[must_use]
    pub fn sentence(self) -> &'static str {
        match self {
            Self::Secret => super::check::SECRET_REFUSED_SENTENCE,
            // Neutral: a caller that draws the findings uses [`blocked_sentence`] instead.
            Self::Blocking => BLOCKED_SENTENCE,
            Self::Nothing => "Nothing in this file makes a label.",
            Self::InvalidNotAccepted => {
                "Some labels have a problem. Choose \u{201c}Print the valid ones\u{201d} to send the rest."
            }
            Self::KeyMissing => "Type or paste the key first.",
            Self::KeyNotQueued => super::key::KEY_NOT_QUEUED_SENTENCE,
            Self::LargeNotChecked => {
                "Tick \u{201c}I checked the printers and paper\u{201d} to send this many labels."
            }
        }
    }
}

/// What the person has ticked on the send step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendChoices {
    /// "Print the valid ones".
    pub valid_only: bool,
    /// "I checked the printers and paper".
    pub checked_paper: bool,
    /// "Remember these printers for this pack".
    pub remember: bool,
}

/// Whether the plan may be sent now, for both Print now and Add to queue (same rule).
///
/// # Errors
/// The first [`SendBlock`] that applies.
pub fn can_send(summary: &PackSummary, choices: SendChoices) -> Result<SendOptions, SendBlock> {
    if pack_needs_secret(summary).is_some() {
        return Err(SendBlock::Secret);
    }
    if !summary.blocking.is_empty() {
        return Err(SendBlock::Blocking);
    }
    if !summary.has_labels() {
        return Err(SendBlock::Nothing);
    }
    if summary.invalid > 0 && !choices.valid_only {
        return Err(SendBlock::InvalidNotAccepted);
    }
    if needs_large_confirmation(summary.prints) && !choices.checked_paper {
        return Err(SendBlock::LargeNotChecked);
    }
    Ok(SendOptions {
        accept_invalid: summary.invalid > 0 && choices.valid_only,
        remember_printers: choices.remember,
    })
}

/// The block that a pack's key adds to [`can_send`]: a pack that asks for a key needs it typed to
/// print now, and cannot be queued (the queue has its own prompt).
///
/// # Errors
/// [`SendBlock::KeyMissing`] or [`SendBlock::KeyNotQueued`].
pub fn key_gate(summary: &PackSummary, key_filled: bool, kind: SendKind) -> Result<(), SendBlock> {
    if super::check::asks_for_key(summary).is_none() {
        return Ok(());
    }
    match kind {
        SendKind::AddToQueue => Err(SendBlock::KeyNotQueued),
        SendKind::PrintNow if !key_filled => Err(SendBlock::KeyMissing),
        SendKind::PrintNow => Ok(()),
    }
}

/// "Added to the queue", shown after a queue add.
pub const ADDED_SENTENCE: &str =
    "Added to the queue. Nothing prints until you print from the queue.";

/// Where a run stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackRunPhase {
    /// Labels are going out.
    Printing,
    /// Paused, by the person or by a printer problem.
    Paused,
    /// Stopped by the person.
    Stopped,
    /// Every label went out.
    Done,
    /// Some labels failed.
    DoneWithFailures,
    /// Something stopped it while labels were going out, a restart for example; nothing prints
    /// until the person continues, which sends those labels again.
    Interrupted,
    /// It waited for the person for so long that its labels can no longer be sent again: only
    /// stopping it is left.
    TooLate,
    /// It can go on, but not with a label that may or may not have printed.
    PausedInDoubt,
    /// A part of it waited so long that its labels not yet sent can no longer go out; no label
    /// is in doubt, and the rest of the run can still go on.
    PartExpired,
    /// It waited so long that its labels not yet sent can no longer go out, and nothing else of
    /// it can: only stopping it is left. No label is in doubt.
    Expired,
}

impl PackRunPhase {
    /// The status line.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Printing => "Printing.",
            Self::Paused => "Paused.",
            Self::Stopped => "Stopped. Labels already sent are not taken back.",
            Self::Done => "Done.",
            Self::DoneWithFailures => "Done, but some labels failed.",
            Self::Interrupted => {
                "Interrupted. A label may or may not have printed. Check the printer first. Continue sends the labels again that were going out when it stopped, so some may come out twice. Stopping discards the labels that have not printed."
            }
            Self::TooLate => {
                "Interrupted for more than 24 hours, so this run cannot go on. A label may or may not have printed. Check which labels came out, stop the run, then print the missing ones again."
            }
            Self::PartExpired => {
                "Paused for more than 24 hours, so the labels left in the part that stopped are no longer sent. Continue sends the labels still waiting for the other printers. Stopping discards every label that has not printed."
            }
            Self::Expired => {
                "Paused for more than 24 hours, so this run cannot go on. Check which labels came out, stop the run, then print the missing ones again."
            }
            Self::PausedInDoubt => {
                "Paused. A label may or may not have printed, and Continue does not send it again. Check which labels came out. Stopping discards the labels that have not printed."
            }
        }
    }

    /// Whether the run has ended.
    #[must_use]
    pub const fn ended(self) -> bool {
        matches!(self, Self::Stopped | Self::Done | Self::DoneWithFailures)
    }

    /// Whether nobody knows if a label of it printed, so the person decides how it ends.
    #[must_use]
    pub const fn in_doubt(self) -> bool {
        matches!(
            self,
            Self::Interrupted | Self::TooLate | Self::PausedInDoubt
        )
    }
}

/// What Stop does to a run that was interrupted: said next to the button.
pub const STOP_DISCARDS_SENTENCE: &str = "Stop discards the labels that have not printed. Printing the pack again would print the labels that already came out a second time.";

/// A run found in the journal after a restart (or still unfinished): it waits, paused, until the
/// person continues it or stops it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveredRun {
    /// The run.
    pub run: super::api::PackRunRef,
    /// Its state and counts.
    pub view: PackRunView,
}

/// A run's state and counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackRunView {
    /// The title the person gave or the pack's name.
    pub title: DisplayText,
    /// Where it stands.
    pub phase: PackRunPhase,
    /// Entries in the run.
    pub total: u64,
    /// Entries printed.
    pub done: u64,
    /// Entries that failed.
    pub failed: u64,
}

/// What the person can do to a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackRunAction {
    /// Pause.
    Pause,
    /// Continue.
    Resume,
    /// Stop.
    Cancel,
    /// Put the failed labels in again.
    RetryFailed,
}

impl PackRunView {
    /// The actions on offer now.
    #[must_use]
    pub fn actions(&self) -> Vec<PackRunAction> {
        match self.phase {
            PackRunPhase::Printing => vec![PackRunAction::Pause, PackRunAction::Cancel],
            PackRunPhase::Paused
            | PackRunPhase::Interrupted
            | PackRunPhase::PausedInDoubt
            | PackRunPhase::PartExpired => vec![PackRunAction::Resume, PackRunAction::Cancel],
            PackRunPhase::TooLate | PackRunPhase::Expired => vec![PackRunAction::Cancel],
            PackRunPhase::DoneWithFailures => vec![PackRunAction::RetryFailed],
            PackRunPhase::Stopped | PackRunPhase::Done => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_sentence_points_at_findings_only_when_shown() {
        assert_eq!(blocked_sentence(true), BLOCKED_SEE_FINDINGS_SENTENCE);
        assert!(blocked_sentence(true).contains("See the findings below."));
        assert_eq!(blocked_sentence(false), BLOCKED_SENTENCE);
        assert!(!blocked_sentence(false).contains("findings"));
        assert_eq!(SendBlock::Blocking.sentence(), BLOCKED_SENTENCE);
    }
}
