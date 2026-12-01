//! Fakes, a manual clock and in-memory stores for tests (feature `testing`).
//!
//! Nothing here touches the network, a printer, the wall clock, a file or a real secret
//! store. The in-memory stores are bounded (see [`crate::limits`]) and follow the same
//! rules as the traits in [`crate::ports`]; the SQLite stores of the facade must pass the
//! same conformance tests.
//!
//! The in-memory run store does **not** model the delivery row. The claim does not move it:
//! the host hands a delivery off (`pending` to `handed_off`) after every matching flow has
//! claimed, and a crash before that re-offers the same key (`Duplicate` for the flows that
//! claimed). A store for the host's database keeps the run, its context and the claim in one
//! transaction.
//!
//! The fakes are for tests: they hold values in memory (a fake print port keeps the
//! rows it was given so it can tell a repeated request from a different one), so do not
//! use them in a product build.

mod action;
mod clock;
mod flow_store;
mod print;
mod run_store;
mod secrets;
mod sink;

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

pub use action::{FakeAction, FakeCall, FakeOutcome};
pub use clock::{ManualClock, SeededRng};
pub use flow_store::MemoryFlowStore;
pub use print::FakePrintPort;
pub use run_store::{ClaimStage, FailMode, MemoryRunStore, StoreSnapshot};
pub use secrets::FakeSecrets;
pub use sink::RecordingSink;

/// Runs a future to the end on the current thread, parking between polls. A small
/// replacement for a runtime so tests of the stores can use plain threads.
pub fn block_on<F: Future>(f: F) -> F::Output {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    let mut f = pin!(f);
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match f.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => thread::park(),
        }
    }
}

pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
