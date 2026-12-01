//! A single owned completion crosses threads without discarding userdata provenance.
#![deny(unsafe_code)]
use crate::{budget::Budget, callback, status, types::ReyinCallback, wire};
use reyin_model::{Error, ErrorCode};
use std::ffi::c_void;
pub(crate) struct Foreign {
    function: unsafe extern "C" fn(*mut c_void, i32, *const std::ffi::c_char),
    user: *mut c_void,
}
// SAFETY: foreign callers explicitly permit worker-thread invocation and retain
// valid, appropriately synchronized userdata until completion/quiescence. Keep the
// original pointer (and its provenance), rather than converting through an integer.
#[allow(unsafe_code)]
unsafe impl Send for Foreign {}
impl Foreign {
    #[allow(unsafe_code)]
    fn invoke(&self, status: i32, json: &std::ffi::CStr) {
        callback::invoke(|| {
            // SAFETY: callback/userdata lifetime and thread access are the caller's
            // ABI contract. JSON remains borrowed immutable storage through return.
            unsafe { (self.function)(self.user, status, json.as_ptr()) };
        });
    }
}
pub(crate) struct Invocation {
    foreign: Foreign,
    output: wire::Output,
}
impl Invocation {
    pub(crate) fn new(
        function: ReyinCallback,
        user: *mut c_void,
        budget: &Budget,
    ) -> Result<Self, Error> {
        let function =
            function.ok_or_else(|| Error::new(ErrorCode::EInvalidDocument, "null FFI callback"))?;
        Ok(Self {
            foreign: Foreign { function, user },
            output: wire::Output::new(budget)?,
        })
    }
    /// One invocation owns its JSON until the foreign function returns.
    pub(crate) fn run(
        &mut self,
        operation: impl FnOnce(&mut wire::Output) -> Result<(), Error>,
    ) -> i32 {
        let completed = status::contain(|| {
            self.output.reset();
            let result = status::contain(|| operation(&mut self.output)).unwrap_or_else(|()| {
                Err(Error::new(ErrorCode::EInternal, "FFI operation panicked"))
            });
            match result {
                Ok(()) => {
                    status::clear();
                    Ok(0)
                }
                Err(error) => {
                    let number = status::set(&error);
                    self.output.error(&error, number)?;
                    Ok::<_, Error>(number)
                }
            }
        });
        let number = match completed {
            Ok(Ok(number)) => number,
            _ => {
                self.foreign.invoke(23, c"{\"code\":\"E_INTERNAL\",\"message\":\"FFI completion unavailable\",\"retryable\":false}");
                return 23;
            }
        };
        match self.output.c_str() {
            Ok(json) => {
                self.foreign.invoke(number, json);
                number
            }
            Err(_) => {
                self.foreign.invoke(23, c"{\"code\":\"E_INTERNAL\",\"message\":\"FFI completion unavailable\",\"retryable\":false}");
                23
            }
        }
    }
}
/// One accepted operation consumes exactly one completion.
pub(crate) struct Completion(Invocation);
impl Completion {
    pub(crate) fn new(
        function: ReyinCallback,
        user: *mut c_void,
        budget: &Budget,
    ) -> Result<Self, Error> {
        Ok(Self(Invocation::new(function, user, budget)?))
    }
    pub(crate) fn run(mut self, operation: impl FnOnce(&mut wire::Output) -> Result<(), Error>) {
        self.0.run(operation);
    }
}
#[cfg(feature = "runtime")]
pub(crate) fn enqueue(
    manager: &crate::runtime::Manager,
    lane: crate::executor::Lane,
    function: ReyinCallback,
    user: *mut c_void,
    operation: impl FnOnce(&mut wire::Output) -> Result<(), Error> + Send + 'static,
) -> Result<(), Error> {
    let completion = Completion::new(function, user, &manager.bytes)?;
    manager.dispatch(lane, Box::new(move || completion.run(operation)))
}
#[cfg(test)]
#[allow(unsafe_code, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::budget::Counter;
    use std::{
        ffi::{CStr, c_char},
        sync::Mutex,
    };
    unsafe extern "C" fn record(user: *mut c_void, number: i32, json: *const c_char) {
        // SAFETY: test supplies this Mutex until the spawned completion joins.
        let output = unsafe { &*user.cast::<Mutex<Vec<(i32, String)>>>() };
        assert!(callback::active());
        // A reentrant call can change TLS, but cannot invalidate callback JSON.
        status::clear();
        // SAFETY: completion retains the immutable borrowed JSON through return.
        let text = unsafe { CStr::from_ptr(json) }.to_str().unwrap().to_owned();
        output.lock().unwrap().push((number, text));
    }
    #[test]
    fn cross_thread_callback_retains_userdata_and_json_through_reentry() {
        let budget = Budget::new(Counter::new(4 * wire::MAX_JSON), 4 * wire::MAX_JSON);
        let records = Mutex::new(Vec::<(i32, String)>::new());
        let user = (&raw const records).cast_mut().cast();
        let completion = Completion::new(Some(record), user, &budget).unwrap();
        std::thread::spawn(move || completion.run(|out| out.write(&"owned callback JSON")))
            .join()
            .unwrap();
        assert_eq!(
            *records.lock().unwrap(),
            vec![(0, "\"owned callback JSON\"".to_owned())]
        );
        assert!(!callback::active());
    }
    #[test]
    fn panic_and_serialization_failure_each_complete_once() {
        let budget = Budget::new(Counter::new(4 * wire::MAX_JSON), 4 * wire::MAX_JSON);
        let records = Mutex::new(Vec::<(i32, String)>::new());
        let user = (&raw const records).cast_mut().cast();
        Completion::new(Some(record), user, &budget)
            .unwrap()
            .run(|_| panic!("injected completion panic"));
        Completion::new(Some(record), user, &budget)
            .unwrap()
            .run(|out| out.write(&"x".repeat(wire::MAX_JSON + 1)));
        let records = records.lock().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].0, 23);
        assert_eq!(records[1].0, 15);
        for (_, text) in records.iter() {
            assert!(serde_json::from_str::<serde_json::Value>(text).is_ok());
        }
    }
    #[test]
    fn null_callback_and_failed_admission_invoke_nothing() {
        let budget = Budget::new(Counter::new(1), 1);
        assert!(Completion::new(None, std::ptr::null_mut(), &budget).is_err());
        assert!(Completion::new(Some(record), std::ptr::null_mut(), &budget).is_err());
    }
}
