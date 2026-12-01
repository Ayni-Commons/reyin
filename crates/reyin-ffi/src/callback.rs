//! No thread-local borrow or lock spans foreign invocation.
#![forbid(unsafe_code)]
use std::cell::Cell;
thread_local! { static ACTIVE: Cell<bool> = const { Cell::new(false) }; }
pub(crate) fn active() -> bool {
    ACTIVE.try_with(Cell::get).unwrap_or(true)
}
pub(crate) fn invoke<T>(operation: impl FnOnce() -> T) -> T {
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = ACTIVE.try_with(|active| active.set(self.0));
        }
    }
    let _guard = Guard(
        ACTIVE
            .try_with(|active| active.replace(true))
            .unwrap_or(true),
    );
    operation()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_and_panicking_invocations_restore_the_guard() {
        assert!(!active());
        invoke(|| {
            assert!(active());
            invoke(|| assert!(active()));
            assert!(active());
        });
        assert!(!active());
        assert!(
            crate::status::contain(|| invoke(|| panic!("injected callback guard panic"))).is_err()
        );
        assert!(!active());
    }
    #[test]
    fn callback_guard_is_thread_local() {
        invoke(|| {
            assert!(active());
            assert!(!std::thread::spawn(active).join().expect("guard worker"));
        });
        assert!(!active());
    }
}
