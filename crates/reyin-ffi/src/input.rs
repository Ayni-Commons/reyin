//! Copy C-owned inputs before asynchronous admission; validate before parsing.
use crate::budget::{Budget, Reservation};
use reyin_model::{Error, ErrorCode};
pub(crate) struct Input {
    data: Vec<u8>,
    _bytes: Reservation,
}
fn invalid() -> Error {
    Error::new(ErrorCode::EInvalidDocument, "invalid FFI input")
}
fn large() -> Error {
    Error::new(ErrorCode::EDocumentTooLarge, "FFI input exceeds limit")
}
impl Input {
    pub(crate) fn into_parts(self) -> (Vec<u8>, Reservation) {
        (self.data, self._bytes)
    }
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.data
    }
    pub(crate) fn text(&self) -> Result<&str, Error> {
        let text = std::str::from_utf8(&self.data).map_err(|_| invalid())?;
        if text.contains('\0') {
            return Err(invalid());
        }
        Ok(text)
    }
}
/// Copy only after bounds and byte admission. Null is valid only for zero bytes.
///
/// # Safety
/// If bounds/admission validation succeeds and length is nonzero, pointer must
/// identify readable memory for length bytes, without mutation through this call.
pub(crate) unsafe fn copy_bytes(
    pointer: *const u8,
    length: usize,
    cap: usize,
    budget: &Budget,
) -> Result<Input, Error> {
    if length > cap || length > isize::MAX as usize {
        return Err(large());
    }
    if length != 0 && (pointer.is_null() || pointer.addr().checked_add(length).is_none()) {
        return Err(invalid());
    }
    let bytes = budget.reserve(length)?;
    let mut data = Vec::new();
    data.try_reserve_exact(length).map_err(|_| large())?;
    if length != 0 {
        // SAFETY: nonnull/nonwrapping length checked; caller guarantees readable
        // immutable storage for the accepted range. Output has separate ownership.
        let input = unsafe { std::slice::from_raw_parts(pointer, length) };
        data.extend_from_slice(input);
    }
    Ok(Input {
        data,
        _bytes: bytes,
    })
}
/// Length-delimited UTF8, with no embedded NUL. Null text is never shorthand.
///
/// # Safety
/// The accepted nonzero input range must be readable and immutable until return.
pub(crate) unsafe fn copy_text(
    pointer: *const u8,
    length: usize,
    cap: usize,
    budget: &Budget,
) -> Result<Input, Error> {
    if pointer.is_null() {
        return Err(invalid());
    }
    // SAFETY: forwarded caller range and lifetime requirements; copied immediately.
    let input = unsafe { copy_bytes(pointer, length, cap, budget) }?;
    input.text()?;
    Ok(input)
}
/// NUL wrapper; cap counts text bytes, excluding its terminator.
///
/// # Safety
/// Storage must remain readable/immutable through its first NUL or cap+1 bytes,
/// whichever is shorter. Unreadable arbitrary nonnull pointers cannot be checked.
pub(crate) unsafe fn copy_c_text(
    pointer: *const u8,
    cap: usize,
    budget: &Budget,
) -> Result<Input, Error> {
    if pointer.is_null() {
        return Err(invalid());
    }
    if cap >= isize::MAX as usize || pointer.addr().checked_add(cap + 1).is_none() {
        return Err(large());
    }
    for offset in 0..=cap {
        // SAFETY: offset is representable and bounded; caller guarantees readable
        // storage through first NUL or this entire scan range, with no mutation.
        let byte = unsafe { *pointer.add(offset) };
        if byte == 0 {
            // SAFETY: scan established length; caller storage remains immutable.
            return unsafe { copy_text(pointer, offset, cap, budget) };
        }
    }
    Err(large())
}
/// Preallocation depth guard only; a real JSON deserializer still validates syntax.
/// Delimiters inside escaped strings do not count. This function allocates nothing.
pub(crate) fn check_json_depth(bytes: &[u8], cap: usize, max_depth: usize) -> Result<(), Error> {
    if bytes.len() > cap {
        return Err(large());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    if text.contains('\0') {
        return Err(invalid());
    }
    let (mut depth, mut string, mut escaped) = (0_usize, false, false);
    for byte in bytes {
        if string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                string = false;
            }
        } else {
            match byte {
                b'"' => string = true,
                b'{' | b'[' => {
                    depth = depth.checked_add(1).ok_or_else(large)?;
                    if depth > max_depth {
                        return Err(large());
                    }
                }
                b'}' | b']' => depth = depth.checked_sub(1).ok_or_else(invalid)?,
                _ => {}
            }
        }
    }
    if string || depth != 0 {
        return Err(invalid());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::budget::Counter;
    fn budget(cap: usize) -> Budget {
        Budget::new(Counter::new(cap), cap)
    }
    #[test]
    fn copy_is_owned_and_zero_bytes_do_not_form_a_null_slice() {
        let budget = budget(16);
        let mut source = [1, 2, 3];
        // SAFETY: array supplies exactly3 immutable readable bytes for the copy.
        let input = unsafe { copy_bytes(source.as_ptr(), source.len(), 3, &budget) }.unwrap();
        source[0] = 9;
        assert_eq!(source[0], 9);
        assert_eq!(input.bytes(), &[1, 2, 3]);
        // SAFETY: zero bytes require no readable pointer; no slice is formed.
        assert!(
            unsafe { copy_bytes(std::ptr::null(), 0, 0, &budget) }
                .unwrap()
                .bytes()
                .is_empty()
        );
    }
    #[test]
    fn null_overflow_bounds_and_admission_reject_before_copy() {
        let budget = budget(1);
        // SAFETY: these ranges are rejected by bounds/null/nonwrapping checks.
        assert!(unsafe { copy_bytes(std::ptr::null(), 1, 1, &budget) }.is_err());
        // SAFETY: length exceeds cap, so no memory is read.
        assert!(unsafe { copy_bytes(std::ptr::without_provenance(1), 2, 1, &budget) }.is_err());
        // SAFETY: address range wraps, so no memory is read.
        assert!(
            unsafe { copy_bytes(std::ptr::without_provenance(usize::MAX), 2, 2, &budget) }.is_err()
        );
        let source = [1, 2];
        // SAFETY: valid source; byte admission rejects its size before allocation.
        assert!(unsafe { copy_bytes(source.as_ptr(), 2, 2, &budget) }.is_err());
        assert!(budget.reserve(1).is_ok());
    }
    #[test]
    fn text_validates_utf8_nul_and_exact_c_string_cap() {
        let budget = budget(64);
        // SAFETY: literals contain readable storage through their NUL terminator.
        assert_eq!(
            unsafe { copy_c_text(c"é".as_ptr().cast(), 2, &budget) }
                .unwrap()
                .text()
                .unwrap(),
            "é"
        );
        // SAFETY: literal readable through first2bytes, no NUL within cap1.
        assert!(unsafe { copy_c_text(c"é".as_ptr().cast(), 1, &budget) }.is_err());
        for data in [&b"a\0b"[..], &b"\xff"[..]] {
            // SAFETY: slice supplies the complete immutable range.
            assert!(unsafe { copy_text(data.as_ptr(), data.len(), 3, &budget) }.is_err());
        }
        // SAFETY: null is rejected before access, even for an empty text argument.
        assert!(unsafe { copy_text(std::ptr::null(), 0, 0, &budget) }.is_err());
    }
    #[test]
    fn depth_guard_handles_escapes_and_leaves_full_syntax_to_serde() {
        let quoted = serde_json::to_vec(&serde_json::json!({"s":"\\\"[[[\\\""})).unwrap();
        assert!(check_json_depth(&quoted, 128, 1).is_ok());
        assert!(check_json_depth(b"[[0]]", 128, 1).is_err());
        assert!(check_json_depth(b"[[0]]", 128, 2).is_ok());
        for malformed in [
            &b"["[..],
            &b"]"[..],
            &b"\"unterminated"[..],
            &b"\xff"[..],
            &b"null\0"[..],
        ] {
            assert!(check_json_depth(malformed, 128, 32).is_err());
        }
        // Balanced delimiters are not a claim of valid JSON grammar.
        assert!(check_json_depth(b"{]", 128, 32).is_ok());
        assert!(serde_json::from_slice::<serde_json::Value>(b"{]").is_err());
    }
}
