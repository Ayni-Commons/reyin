//! Export attributes are confined to this ABI module.
use crate::{status, strings::Strings};
use std::{ffi::c_char, sync::OnceLock};
static STRINGS: OnceLock<Strings> = OnceLock::new();
pub(crate) fn strings() -> &'static Strings {
    STRINGS.get_or_init(Strings::default)
}
/// ABI major1, minor0. Returns zero if a Rust panic is contained.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_abi_version() -> u32 {
    status::contain(|| 1 << 16).unwrap_or(0)
}
/// Borrowed error JSON for this thread, valid until its next error access/mutation.
/// Never free or mutate it. The pointer can be read only while that lifetime holds.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_last_error_json() -> *const c_char {
    status::contain(status::pointer).unwrap_or(
        c"{\"code\":\"E_INTERNAL\",\"message\":\"FFI error unavailable\",\"retryable\":false}"
            .as_ptr(),
    )
}
/// Release an owned output string exactly once. Unknown/null pointers return14.
/// The pointer is checked by allocation membership and is never dereferenced.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_string_free(pointer: *mut c_char) -> i32 {
    status::boundary(|| strings().free(pointer))
}
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::budget::{Budget, Counter};
    #[test]
    fn exported_string_release_validates_membership_and_version() {
        let _serial = crate::ABI_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(reyin_abi_version(), 0x10000);
        assert_eq!(reyin_string_free(std::ptr::null_mut()), 14);
        assert!(!reyin_last_error_json().is_null());
        let budget = Budget::new(Counter::new(1024), 1024);
        let pointer = strings().insert("{}", &budget).unwrap();
        assert_eq!(reyin_string_free(pointer), 0);
        assert_eq!(reyin_string_free(pointer), 14);
    }
}
