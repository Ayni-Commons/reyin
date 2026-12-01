//! Reservations outlive managers without retaining a runtime or callback state.
#![forbid(unsafe_code)]
use reyin_model::{Error, ErrorCode};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Shared by every manager and thread-local error allocation in production.
pub(crate) fn global_bytes() -> Arc<Counter> {
    static GLOBAL: std::sync::OnceLock<Arc<Counter>> = std::sync::OnceLock::new();
    GLOBAL
        .get_or_init(|| Counter::new(512 * 1024 * 1024))
        .clone()
}
pub(crate) struct Counter {
    used: AtomicUsize,
    limit: usize,
}
impl Counter {
    pub(crate) fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            used: AtomicUsize::new(0),
            limit,
        })
    }
    fn acquire(&self, amount: usize) -> Result<(), Error> {
        let mut used = self.used.load(Ordering::Acquire);
        loop {
            let next = used
                .checked_add(amount)
                .filter(|next| *next <= self.limit)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::EDocumentTooLarge,
                        "FFI copied-byte budget exceeded",
                    )
                })?;
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Ok(()),
                Err(actual) => used = actual,
            }
        }
    }
    fn release(&self, amount: usize) {
        self.used.fetch_sub(amount, Ordering::AcqRel);
    }
}
#[derive(Clone)]
pub(crate) struct Budget {
    global: Arc<Counter>,
    local: Arc<Counter>,
}
impl Budget {
    pub(crate) fn new(global: Arc<Counter>, local_limit: usize) -> Self {
        Self {
            global,
            local: Counter::new(local_limit),
        }
    }
    /// Reserve before copying. Failure rolls back any partial global reservation.
    pub(crate) fn reserve(&self, amount: usize) -> Result<Reservation, Error> {
        self.global.acquire(amount)?;
        if let Err(error) = self.local.acquire(amount) {
            self.global.release(amount);
            return Err(error);
        }
        Ok(Reservation {
            global: self.global.clone(),
            local: self.local.clone(),
            amount,
        })
    }
}
/// No manager/runtime references: owned strings can keep only their byte charge.
pub(crate) struct Reservation {
    global: Arc<Counter>,
    local: Arc<Counter>,
    amount: usize,
}
impl Reservation {
    /// Release unused preallocation after a bounded operation has completed.
    pub(crate) fn shrink(&mut self, amount: usize) -> Result<(), Error> {
        let released = self
            .amount
            .checked_sub(amount)
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "FFI reservation cannot grow"))?;
        self.global.release(released);
        self.local.release(released);
        self.amount = amount;
        Ok(())
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.global.release(self.amount);
        self.local.release(self.amount);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn global_and_local_limits_rollback_and_release_independently() {
        let global = Counter::new(10);
        let a = Budget::new(global.clone(), 6);
        let b = Budget::new(global.clone(), 8);
        let first = a.reserve(6).unwrap();
        assert!(a.reserve(1).is_err());
        assert_eq!(global.used.load(Ordering::SeqCst), 6);
        assert!(b.reserve(5).is_err());
        let second = b.reserve(4).unwrap();
        assert_eq!(global.used.load(Ordering::SeqCst), 10);
        drop(first);
        assert_eq!(global.used.load(Ordering::SeqCst), 4);
        drop(second);
        assert_eq!(global.used.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn owned_reservation_survives_its_budget_and_shrinks_without_underflow() {
        let global = Counter::new(10);
        let budget = Budget::new(global.clone(), 10);
        let mut retained = budget.reserve(10).unwrap();
        drop(budget);
        assert!(retained.shrink(11).is_err());
        assert_eq!(global.used.load(Ordering::SeqCst), 10);
        retained.shrink(3).unwrap();
        assert_eq!(global.used.load(Ordering::SeqCst), 3);
        drop(retained);
        assert_eq!(global.used.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn checked_add_rejects_wraparound() {
        let global = Counter::new(usize::MAX);
        let budget = Budget::new(global.clone(), usize::MAX);
        let first = budget.reserve(1).unwrap();
        assert!(budget.reserve(usize::MAX).is_err());
        assert_eq!(global.used.load(Ordering::SeqCst), 1);
        drop(first);
        assert_eq!(global.used.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn parallel_reservations_cannot_oversubscribe() {
        let global = Counter::new(4);
        let budget = Budget::new(global.clone(), 4);
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut accepted = 0;
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let budget = budget.clone();
                    let barrier = barrier.clone();
                    scope.spawn(move || {
                        let reservation = budget.reserve(1);
                        barrier.wait();
                        let accepted = reservation.is_ok();
                        drop(reservation);
                        accepted
                    })
                })
                .collect();
            for handle in handles {
                accepted += usize::from(handle.join().unwrap());
            }
        });
        assert_eq!(accepted, 4);
        assert_eq!(global.used.load(Ordering::SeqCst), 0);
    }
}
