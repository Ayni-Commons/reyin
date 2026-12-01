//! Job states, pause reasons and events shared by core, IPP and bindings.

use serde::{Deserialize, Serialize};

use crate::error::ErrorCode;
use crate::ids::{JobId, PrinterId};
use crate::status::{PrinterStatus, StateReason};

/// Job state.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum JobState {
    /// Waiting for its turn.
    Pending,
    /// Being sent or printed.
    Processing,
    /// Stopped until something is resolved (see [`PauseReason`]).
    Paused,
    /// The link was lost; waiting for the same printer to return.
    Reconnecting,
    /// Held by a user.
    Held,
    /// Every label confirmed.
    Completed,
    /// Canceled.
    Canceled,
    /// Failed.
    Failed,
}

impl JobState {
    /// Whether the job can still change state.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Canceled | Self::Failed)
    }
}

/// Why a job is paused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum PauseReason {
    /// The printer reports a problem (`media-empty`, `cover-open`, …).
    Printer {
        /// The printer's reasons.
        reasons: Vec<StateReason>,
    },
    /// The reconnect window elapsed.
    Offline,
    /// The host process restarted during the job.
    HostRestarted,
    /// Labels `doubtful_from..=doubtful_to` may or may not have printed; a user decides.
    NeedsUser {
        /// First doubtful label (inclusive).
        doubtful_from: u32,
        /// Last doubtful label (inclusive).
        doubtful_to: u32,
    },
    /// The job contained secrets that were not kept, so it cannot resume by itself.
    SecretsNotRetained,
    /// The job expired.
    Expired,
    /// Held by a user.
    UserHold,
}

/// Events published on the engine's event bus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Event {
    /// A printer appeared.
    PrinterAdded {
        /// Printer.
        id: PrinterId,
    },
    /// A printer went away.
    PrinterRemoved {
        /// Printer.
        id: PrinterId,
    },
    /// New printer status.
    PrinterStatus {
        /// Printer.
        id: PrinterId,
        /// Status.
        status: PrinterStatus,
    },
    /// A job was queued.
    JobQueued {
        /// Job.
        job: JobId,
        /// Printer.
        printer: PrinterId,
    },
    /// Progress: labels sent and confirmed.
    JobProgress {
        /// Job.
        job: JobId,
        /// Labels written to the printer.
        sent: u32,
        /// Labels confirmed printed.
        confirmed: u32,
        /// Total labels, if known.
        total: Option<u32>,
    },
    /// The job paused.
    JobPaused {
        /// Job.
        job: JobId,
        /// Why.
        reason: PauseReason,
    },
    /// The job resumed.
    JobResumed {
        /// Job.
        job: JobId,
    },
    /// The link was lost; waiting for the same printer.
    JobReconnecting {
        /// Job.
        job: JobId,
    },
    /// The job completed.
    JobCompleted {
        /// Job.
        job: JobId,
    },
    /// The job failed.
    JobFailed {
        /// Job.
        job: JobId,
        /// Why.
        error: ErrorCode,
    },
    /// The job was canceled.
    JobCanceled {
        /// Job.
        job: JobId,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_reason_wire_names() {
        let r = PauseReason::NeedsUser {
            doubtful_from: 3,
            doubtful_to: 4,
        };
        let json = serde_json::to_string(&r).unwrap_or_default();
        assert_eq!(
            json,
            r#"{"kind":"needs-user","doubtfulFrom":3,"doubtfulTo":4}"#
        );
        assert_eq!(serde_json::from_str::<PauseReason>(&json).ok(), Some(r));
        let p = serde_json::to_string(&PauseReason::Printer {
            reasons: vec![StateReason::MediaEmpty],
        })
        .unwrap_or_default();
        assert_eq!(p, r#"{"kind":"printer","reasons":["media-empty"]}"#);
        for (r, k) in [
            (PauseReason::HostRestarted, "host-restarted"),
            (PauseReason::SecretsNotRetained, "secrets-not-retained"),
            (PauseReason::UserHold, "user-hold"),
            (PauseReason::Offline, "offline"),
            (PauseReason::Expired, "expired"),
        ] {
            assert_eq!(
                serde_json::to_string(&r).unwrap_or_default(),
                format!(r#"{{"kind":"{k}"}}"#)
            );
        }
    }

    #[test]
    fn job_state_wire_names_and_terminal() {
        assert_eq!(
            serde_json::to_string(&JobState::Reconnecting).unwrap_or_default(),
            "\"reconnecting\""
        );
        assert!(
            JobState::Completed.is_terminal()
                && JobState::Failed.is_terminal()
                && JobState::Canceled.is_terminal()
        );
        assert!(!JobState::Paused.is_terminal() && !JobState::Held.is_terminal());
    }
}
