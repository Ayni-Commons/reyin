//! Thread-local host-dispatch guard for the default-deny reentry policy.
#![forbid(unsafe_code)]
use std::cell::Cell;
thread_local! {
    static ACTIVE: Cell<u32> = const { Cell::new(0) };
}
pub(crate) fn active() -> bool {
    ACTIVE.with(|active| active.get() > 0)
}
struct Guard;
impl Guard {
    fn enter() -> Self {
        ACTIVE.with(|active| active.set(active.get().saturating_add(1)));
        Self
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.with(|active| active.set(active.get().saturating_sub(1)));
    }
}
/// Mark the current thread as inside a host dispatch call.
pub(crate) fn enter() -> impl Drop {
    Guard::enter()
}
