//! Owned C output allocation membership; stale-address reuse remains a C contract.
#![forbid(unsafe_code)]
use crate::budget::{Budget, Counter, Reservation};
use reyin_model::{Error, ErrorCode};
use std::{
    collections::HashMap,
    ffi::{CString, c_char},
    sync::Mutex,
};

const MAX_JSON: usize = 1024 * 1024;
const MAX_STRINGS: usize = 4096;
struct Owned {
    text: CString,
    _bytes: Reservation,
    _slot: Reservation,
}
/// Slot and response bytes admitted before a side-effecting operation.
pub(crate) struct Response<'a> {
    owner: &'a Strings,
    output: crate::wire::Output,
    slot: Reservation,
    copy_scratch: Reservation,
}
impl Response<'_> {
    pub(crate) fn write<T: serde::Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.output.write(value)
    }
    pub(crate) fn publish(self) -> Result<*mut c_char, Error> {
        // Vec-to-CString shrinking may temporarily allocate a second buffer.
        // This scratch was admitted before the operation, not during publication.
        let _scratch = self.copy_scratch;
        let (text, bytes) = self.output.into_owned()?;
        self.owner.publish(Owned {
            text,
            _bytes: bytes,
            _slot: self.slot,
        })
    }
}
pub(crate) struct Strings {
    entries: Mutex<HashMap<usize, Owned>>,
    slots: Budget,
}
impl Default for Strings {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            slots: Budget::new(Counter::new(MAX_STRINGS), MAX_STRINGS),
        }
    }
}
impl Strings {
    /// Reserve bytes and an allocation slot before copying the output.
    pub(crate) fn insert(&self, text: &str, budget: &Budget) -> Result<*mut c_char, Error> {
        if text.len() > MAX_JSON {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "FFI output JSON exceeds limit",
            ));
        }
        let slot = self.slots.reserve(1).map_err(|_| {
            Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI output-string admission is full",
            )
        })?;
        let bytes = budget.reserve(text.len() + 1)?;
        let text = CString::new(text)
            .map_err(|_| Error::new(ErrorCode::EInvalidDocument, "FFI output contains NUL"))?;
        self.publish(Owned {
            text,
            _bytes: bytes,
            _slot: slot,
        })
    }
    pub(crate) fn prepare(&self, budget: &Budget) -> Result<Response<'_>, Error> {
        let slot = self.slots.reserve(1).map_err(|_| {
            Error::retryable(
                ErrorCode::ETransportBusy,
                "FFI output-string admission is full",
            )
        })?;
        let copy_scratch = budget.reserve(MAX_JSON + 1)?;
        let output = crate::wire::Output::new(budget)?;
        Ok(Response {
            owner: self,
            output,
            slot,
            copy_scratch,
        })
    }
    fn publish(&self, owned: Owned) -> Result<*mut c_char, Error> {
        let pointer = owned.text.as_ptr().cast_mut();
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match entries.entry(pointer.addr()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(owned);
            }
            std::collections::hash_map::Entry::Occupied(_) => {
                return Err(Error::new(
                    ErrorCode::EInternal,
                    "FFI output allocation collision",
                ));
            }
        }
        Ok(pointer)
    }
    /// Never dereference caller pointers or reconstruct ownership from them.
    pub(crate) fn free(&self, pointer: *mut c_char) -> Result<(), Error> {
        let removed = {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries.remove(&pointer.addr())
        }
        .ok_or_else(|| Error::new(ErrorCode::EInvalidDocument, "invalid FFI output string"))?;
        drop(removed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn response_admission_rolls_back_and_owned_output_retains_charge() {
        let strings = Strings::default();
        let unit = MAX_JSON + 1;
        let budget = Budget::new(Counter::new(4 * unit), 4 * unit);
        let response = strings.prepare(&budget).unwrap();
        assert!(budget.reserve(2 * unit + 1).is_err());
        drop(response);
        assert!(budget.reserve(4 * unit).is_ok());
        let mut response = strings.prepare(&budget).unwrap();
        response.write(&"kept through cleanup").unwrap();
        let pointer = response.publish().unwrap();
        assert!(budget.reserve(3 * unit + 1).is_err());
        strings.free(pointer).unwrap();
        assert!(budget.reserve(4 * unit).is_ok());
        // A failed buffer admission must also release its string slot.
        let tiny = Budget::new(Counter::new(1), 1);
        assert!(strings.prepare(&tiny).is_err());
        assert!(strings.slots.reserve(MAX_STRINGS).is_ok());
    }
    #[test]
    fn ownership_survives_budget_drop_and_releases_exact_charge() {
        let strings = Strings::default();
        let global = Counter::new(16);
        let budget = Budget::new(global.clone(), 16);
        let pointer = strings.insert("hello", &budget).unwrap();
        drop(budget);
        let competing = Budget::new(global, 16);
        assert!(competing.reserve(11).is_err());
        {
            let entries = strings.entries.lock().unwrap();
            assert_eq!(
                entries.get(&pointer.addr()).unwrap().text.to_str().unwrap(),
                "hello"
            );
        }
        strings.free(pointer).unwrap();
        assert!(competing.reserve(16).is_ok());
        assert!(strings.free(pointer).is_err());
    }
    #[test]
    fn null_and_unknown_pointers_are_not_dereferenced() {
        let strings = Strings::default();
        assert!(strings.free(std::ptr::null_mut()).is_err());
        assert!(
            strings
                .free(std::ptr::without_provenance_mut(usize::MAX))
                .is_err()
        );
    }
    #[test]
    fn invalid_and_large_outputs_do_not_leak_reservations() {
        let strings = Strings::default();
        let global = Counter::new(MAX_JSON + 1);
        let budget = Budget::new(global, MAX_JSON + 1);
        assert!(strings.insert("a\0b", &budget).is_err());
        assert!(strings.insert(&"x".repeat(MAX_JSON + 1), &budget).is_err());
        let pointer = strings.insert(&"x".repeat(MAX_JSON), &budget).unwrap();
        strings.free(pointer).unwrap();
        assert!(budget.reserve(MAX_JSON + 1).is_ok());
    }
    #[test]
    fn allocation_slots_are_bounded_and_released() {
        let strings = Strings::default();
        let budget = Budget::new(Counter::new(MAX_STRINGS + 1), MAX_STRINGS + 1);
        let pointers: Vec<_> = (0..MAX_STRINGS)
            .map(|_| strings.insert("", &budget).unwrap())
            .collect();
        assert_eq!(
            strings.insert("", &budget).unwrap_err().code,
            ErrorCode::ETransportBusy
        );
        strings.free(pointers[0]).unwrap();
        let replacement = strings.insert("", &budget).unwrap();
        // The address may be reused. Never use the freed pointer after this point.
        for pointer in pointers.into_iter().skip(1) {
            strings.free(pointer).unwrap();
        }
        strings.free(replacement).unwrap();
        assert!(budget.reserve(MAX_STRINGS + 1).is_ok());
    }
}
