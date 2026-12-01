//! Service configuration and the small option types.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::BatchError;
use crate::limits::{MAX_PREVIEW_ROWS, MAX_WINDOW};

/// How control characters in values are treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum ControlCharPolicy {
    /// Reject: the only value a product build has.
    #[default]
    Reject,
    /// Let controls through to the driver; exists only to test the drivers.
    #[cfg(feature = "test-util")]
    Allow,
}

/// Service-wide settings. The defaults are the registry values.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchConfig {
    /// Chunks in flight, `1..=4` (default 2).
    pub window: u8,
    /// Rows in a preview sample, `1..=1000` (default 20).
    pub preview_rows: u16,
    /// Resume paused batches at start-up (default false).
    pub auto_resume: bool,
    /// How long terminal batches are kept (default 7 days; not zero).
    pub retention: Duration,
    /// Active batches at once (default 8; at least 1).
    pub max_active_batches: u8,
    /// Retries a row may have had before it is not retried again (default 5; at least 1). The
    /// first print is not counted, so a row is sent at most `max_attempts + 1` times.
    pub max_attempts: u8,
    /// Chunk failures in a row before the batch pauses (default 3; at least 1).
    pub max_consecutive_chunk_failures: u8,
    /// The control character policy; settable only under `test-util`.
    #[cfg(feature = "test-util")]
    control_chars: ControlCharPolicy,
}

impl Default for BatchConfig {
    fn default() -> Self {
        Self {
            window: 2,
            preview_rows: 20,
            auto_resume: false,
            retention: Duration::from_secs(7 * 24 * 60 * 60),
            max_active_batches: 8,
            max_attempts: 5,
            max_consecutive_chunk_failures: 3,
            #[cfg(feature = "test-util")]
            control_chars: ControlCharPolicy::Reject,
        }
    }
}

impl BatchConfig {
    /// The control character policy in force.
    pub fn control_chars(&self) -> ControlCharPolicy {
        #[cfg(feature = "test-util")]
        {
            self.control_chars
        }
        #[cfg(not(feature = "test-util"))]
        {
            ControlCharPolicy::Reject
        }
    }

    /// Set the control character policy (test builds only).
    #[cfg(feature = "test-util")]
    pub fn with_control_chars(mut self, policy: ControlCharPolicy) -> Self {
        self.control_chars = policy;
        self
    }

    /// Check every field against its range.
    ///
    /// # Errors
    /// [`BatchError::InvalidSpec`] naming the field.
    pub fn validate(&self) -> Result<(), BatchError> {
        let bad = |field| Err(BatchError::InvalidSpec { field });
        if !(1..=MAX_WINDOW).contains(&self.window) {
            return bad("window");
        }
        if !(1..=MAX_PREVIEW_ROWS).contains(&self.preview_rows) {
            return bad("preview_rows");
        }
        if self.retention.is_zero() {
            return bad("retention");
        }
        if self.max_active_batches == 0 {
            return bad("max_active_batches");
        }
        if self.max_attempts == 0 {
            return bad("max_attempts");
        }
        if self.max_consecutive_chunk_failures == 0 {
            return bad("max_consecutive_chunk_failures");
        }
        Ok(())
    }
}

/// Which rows a retry takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub enum RetryScope {
    /// Only failed rows.
    #[default]
    Failed,
    /// Failed rows and rows left interrupted. **A label can print twice**: an interrupted row
    /// may have printed, and so may rows before a failing label of the same chunk job, which
    /// can be marked interrupted or failed although their labels came out.
    FailedAndInterrupted,
}

/// Options of a retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RetryOptions {
    /// The rows to retry.
    pub scope: RetryScope,
    /// Pin a new render time instead of the batch's (default false).
    pub repin_now: bool,
}

impl RetryOptions {
    /// Options for a retry of `scope`, with the batch's pinned render time.
    pub fn with_scope(scope: RetryScope) -> Self {
        Self {
            scope,
            repin_now: false,
        }
    }
}

/// Whether a started batch begins at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub enum StartMode {
    /// Submit the first chunk now.
    #[default]
    Immediate,
    /// Create the batch `Pending` until released.
    Pending,
}

/// Options of `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StartOptions {
    /// Acknowledge that invalid rows are skipped.
    pub accept_invalid: bool,
    /// Immediate or pending start.
    pub start_mode: StartMode,
    /// The person confirmed, for this start only, that a secret may travel over a link that
    /// needs the confirmation (LP-830, Q11 B): a plaintext network link whose printer has the
    /// host flag, or the loopback simulator. It never lifts a refusal: a plaintext network
    /// link without the host flag and unbonded Bluetooth are refused whatever this says.
    /// Never remembered: each start asks again.
    #[serde(skip)]
    pub secret_transport_ack: bool,
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_ranges_are_enforced() {
        BatchConfig::default().validate().unwrap();
        let mut c = BatchConfig::default();
        c.window = 0;
        assert!(matches!(
            c.validate(),
            Err(BatchError::InvalidSpec { field: "window" })
        ));
        c.window = 5;
        assert!(c.validate().is_err());
        for (f, field) in [
            (
                (|c: &mut BatchConfig| c.preview_rows = 0) as fn(&mut BatchConfig),
                "preview_rows",
            ),
            (|c| c.preview_rows = 1001, "preview_rows"),
            (|c| c.retention = Duration::ZERO, "retention"),
            (|c| c.max_active_batches = 0, "max_active_batches"),
            (|c| c.max_attempts = 0, "max_attempts"),
            (
                |c| c.max_consecutive_chunk_failures = 0,
                "max_consecutive_chunk_failures",
            ),
        ] {
            let mut c = BatchConfig::default();
            f(&mut c);
            match c.validate() {
                Err(BatchError::InvalidSpec { field: got }) => assert_eq!(got, field),
                other => panic!("{field}: {other:?}"),
            }
        }
        assert_eq!(
            BatchConfig::default().control_chars(),
            ControlCharPolicy::Reject
        );
    }

    fn json_round_trip<T>(v: T)
    where
        T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let back: T = serde_json::from_str(&serde_json::to_string(&v).unwrap()).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn option_types_round_trip_through_serde() {
        json_round_trip(RetryOptions {
            scope: RetryScope::FailedAndInterrupted,
            repin_now: true,
        });
        json_round_trip(StartOptions {
            accept_invalid: true,
            start_mode: StartMode::Pending,
            secret_transport_ack: false,
        });
        for scope in [RetryScope::Failed, RetryScope::FailedAndInterrupted] {
            json_round_trip(scope);
        }
        for m in [StartMode::Immediate, StartMode::Pending] {
            json_round_trip(m);
        }
    }

    #[cfg(feature = "test-util")]
    #[test]
    fn test_util_can_allow_control_characters() {
        let c = BatchConfig::default().with_control_chars(ControlCharPolicy::Allow);
        assert_eq!(c.control_chars(), ControlCharPolicy::Allow);
    }
}
