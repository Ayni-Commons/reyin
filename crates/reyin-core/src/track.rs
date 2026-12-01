//! Per-job progress tracking: how many labels were written and how many the
//! printer has confirmed, per the driver's [`Confirmation`] strategy.
//!
//! `sent` increments when the last byte of a label is written; `confirmed`
//! advances per the strategy's rule (the table in the crate spec). Both are
//! monotone and bounded by `labels_total`.

use std::time::Duration;

use reyin_model::driver::Confirmation;
use reyin_model::status::{PrinterState, PrinterStatus};

/// Tracks `labels_sent` / `labels_confirmed` for one job attempt.
#[derive(Debug)]
pub(crate) struct Tracker {
    strategy: Confirmation,
    /// Labels whose last byte was written.
    pub(crate) sent: u32,
    /// Labels the printer has confirmed printed.
    pub(crate) confirmed: u32,
}

impl Tracker {
    pub(crate) fn new(strategy: Confirmation) -> Self {
        Self {
            strategy,
            sent: 0,
            confirmed: 0,
        }
    }

    /// Call when the last byte of a label was written.
    pub(crate) fn page_written(&mut self) {
        // `sent` is bounded by labels_total, which the submit path checks
        // with 64-bit arithmetic, so this cannot wrap.
        self.sent = self.sent.saturating_add(1);
    }

    /// Fold a status reply into `confirmed`; returns whether it advanced.
    pub(crate) fn on_status(&mut self, status: &PrinterStatus) -> bool {
        match self.strategy {
            Confirmation::BatchCounter => {
                let Some(remaining) = status.batch_remaining else {
                    return false;
                };
                let confirmed = self.sent.saturating_sub(remaining);
                if confirmed > self.confirmed {
                    self.confirmed = confirmed;
                    true
                } else {
                    false
                }
            }
            Confirmation::PageReplies => {
                if status.page_completed && self.confirmed < self.sent {
                    self.confirmed = self.confirmed.saturating_add(1);
                    true
                } else {
                    false
                }
            }
            Confirmation::None => {
                if status.state == PrinterState::Idle && self.confirmed < self.sent {
                    // No per-page signal: an idle printer means everything it
                    // was sent has been printed.
                    self.confirmed = self.sent;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Confirm everything written (drain deadline on write-only links).
    pub(crate) fn drain(&mut self) {
        self.confirmed = self.sent;
    }

    /// Drain deadline: 2 s + 1 s per label written (spec).
    pub(crate) fn drain_timeout(&self) -> Duration {
        Duration::from_secs(2).saturating_add(Duration::from_secs(u64::from(self.sent)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::status::StateReason;

    fn status(remaining: Option<u32>, page_completed: bool, idle: bool) -> PrinterStatus {
        let mut s = PrinterStatus::idle();
        s.batch_remaining = remaining;
        s.page_completed = page_completed;
        if !idle {
            s.state = PrinterState::Processing;
        }
        s
    }

    #[test]
    fn batch_counter_confirms_sent_minus_remaining() {
        let mut t = Tracker::new(Confirmation::BatchCounter);
        t.page_written();
        t.page_written();
        t.page_written();
        assert!(!t.on_status(&status(Some(3), false, true)));
        assert_eq!(t.confirmed, 0);
        assert!(t.on_status(&status(Some(1), false, true)));
        assert_eq!(t.confirmed, 2, "sent 3 - remaining 1");
        // Confirmed is monotone: a stale reply cannot move it backwards.
        assert!(!t.on_status(&status(Some(3), false, true)));
        assert_eq!(t.confirmed, 2);
    }

    #[test]
    fn page_replies_confirms_one_label_per_flag() {
        let mut t = Tracker::new(Confirmation::PageReplies);
        t.page_written();
        t.page_written();
        assert!(!t.on_status(&status(None, false, false)));
        assert!(t.on_status(&status(None, true, false)));
        assert_eq!(t.confirmed, 1);
        assert!(t.on_status(&status(None, true, false)));
        assert_eq!(t.confirmed, 2);
        // Extra flags beyond what was sent are ignored.
        assert!(!t.on_status(&status(None, true, false)));
    }

    #[test]
    fn none_confirms_on_idle() {
        let mut t = Tracker::new(Confirmation::None);
        t.page_written();
        assert!(!t.on_status(&status(None, false, false)));
        assert!(t.on_status(&status(None, false, true)));
        assert_eq!(t.confirmed, 1);
    }

    #[test]
    fn none_does_not_confirm_on_stopped() {
        let mut t = Tracker::new(Confirmation::None);
        t.page_written();
        let mut s = PrinterStatus::idle();
        s.state = PrinterState::Stopped;
        s.reasons.insert(StateReason::MediaEmpty);
        assert!(!t.on_status(&s));
    }

    #[test]
    fn drain_confirms_everything() {
        let mut t = Tracker::new(Confirmation::None);
        t.page_written();
        t.page_written();
        t.drain();
        assert_eq!(t.confirmed, 2);
        assert_eq!(t.drain_timeout(), Duration::from_secs(4));
    }
}
