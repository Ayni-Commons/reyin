//! Cancellation and wall-time budget (spec C1 section 2.2, C1-092, F1-089).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::error::DataError;

/// A shared cancellation flag. Clones observe the same flag.
///
/// ```
/// use reyin_data::CancelToken;
/// let t = CancelToken::new();
/// let c = t.clone();
/// t.cancel();
/// assert!(c.is_cancelled());
/// ```
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// A token that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// How long and until when an operation may run. Default: 10 s, no token (F1-089).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Budget {
    /// Optional cancellation token.
    pub cancel: Option<CancelToken>,
    /// Wall-time allowance.
    pub wall_time: Duration,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            cancel: None,
            wall_time: Duration::from_secs(10),
        }
    }
}

impl Budget {
    /// Start the clock; call [`BudgetClock::check`] every 4,096 cells (C1-092).
    pub fn start(&self) -> BudgetClock {
        BudgetClock {
            budget: self.clone(),
            started: Instant::now(),
        }
    }
}

/// A running [`Budget`].
#[derive(Debug)]
pub struct BudgetClock {
    budget: Budget,
    started: Instant,
}

impl BudgetClock {
    /// A budget for follow-up work inside the same operation: the same token
    /// and what is left of the wall time (never a fresh allowance).
    #[must_use]
    pub fn remaining(&self) -> Budget {
        Budget {
            cancel: self.budget.cancel.clone(),
            wall_time: self.budget.wall_time.saturating_sub(self.started.elapsed()),
        }
    }

    /// `Ok` while the work may continue.
    ///
    /// # Errors
    /// [`DataError::Cancelled`] or [`DataError::Timeout`].
    pub fn check(&self) -> Result<(), DataError> {
        if self
            .budget
            .cancel
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
        {
            return Err(DataError::Cancelled);
        }
        if self.started.elapsed() > self.budget.wall_time {
            return Err(DataError::Timeout);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_ten_seconds_without_token() {
        let b = Budget::default();
        assert_eq!(b.wall_time, Duration::from_secs(10));
        assert!(b.cancel.is_none());
        assert!(b.start().check().is_ok());
    }

    #[test]
    fn cancel_is_reported() {
        let t = CancelToken::new();
        let b = Budget {
            cancel: Some(t.clone()),
            ..Budget::default()
        };
        let clock = b.start();
        t.cancel();
        assert!(matches!(clock.check(), Err(DataError::Cancelled)));
    }

    #[test]
    fn remaining_shares_the_token_and_shrinks_the_time() {
        let t = CancelToken::new();
        let b = Budget {
            cancel: Some(t.clone()),
            wall_time: Duration::from_secs(60),
        };
        let clock = b.start();
        std::thread::sleep(Duration::from_millis(5));
        let r = clock.remaining();
        assert!(r.wall_time < Duration::from_secs(60));
        assert!(r.wall_time > Duration::from_secs(50));
        t.cancel();
        assert!(matches!(r.start().check(), Err(DataError::Cancelled)));
        let spent = Budget {
            wall_time: Duration::ZERO,
            ..Budget::default()
        };
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(spent.start().remaining().wall_time, Duration::ZERO);
    }

    #[test]
    fn zero_wall_time_times_out() {
        let b = Budget {
            wall_time: Duration::ZERO,
            ..Budget::default()
        };
        let clock = b.start();
        std::thread::sleep(Duration::from_millis(2));
        assert!(matches!(clock.check(), Err(DataError::Timeout)));
    }
}
