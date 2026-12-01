//! One rule for the desktop transports: a printer search and a print job
//! never use them at the same time.
//!
//! A search that was stopped, or whose result is no longer wanted, still runs
//! to its end on the system, so what the screen shows is not enough to know
//! the transports are quiet. Both sides are counted here instead, from the
//! moment they are asked for until their system call returns:
//!
//! - a send waits until no search is running, then counts itself;
//! - a search is not started while a send is counted.
//!
//! Both checks happen on the UI thread with no await between "look" and
//! "count", so one cannot slip in between the other's check and its start.
//! The browser build has no search, so everything here is a no-op there.

use std::sync::atomic::{AtomicU32, Ordering};

static SEARCHES: AtomicU32 = AtomicU32::new(0);
static SENDS: AtomicU32 = AtomicU32::new(0);

/// Counts one printer search until it is dropped. Create it on the UI thread
/// before the blocking call starts and move it into that call.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) struct SearchInFlight(());

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
impl SearchInFlight {
    /// Count a search that is about to start.
    pub(crate) fn start() -> Self {
        SEARCHES.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for SearchInFlight {
    fn drop(&mut self) {
        SEARCHES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Counts one job being sent until it is dropped.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) struct SendInFlight(());

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
impl SendInFlight {
    /// Count a job that is about to be sent.
    pub(crate) fn start() -> Self {
        SENDS.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for SendInFlight {
    fn drop(&mut self) {
        SENDS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether a printer search is running on the system right now.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn search_in_flight() -> bool {
    SEARCHES.load(Ordering::SeqCst) > 0
}

/// Whether a job is being sent right now. A search must not start while it is.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn send_in_flight() -> bool {
    SENDS.load(Ordering::SeqCst) > 0
}

/// What a refused search says.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) const SEARCH_REFUSED: &str = "A label is being sent. Search again when it is done.";

/// What a send says when the searches never ended.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) const SEARCH_DID_NOT_END: &str =
    "A search for printers did not end, so nothing was sent. Try again in a moment.";

/// Wait until no printer search is running. Gives up after 30 seconds and says
/// whether the transports are quiet.
#[cfg(feature = "desktop")]
pub(crate) async fn wait_for_searches() -> bool {
    for _ in 0..300 {
        if !search_in_flight() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    !search_in_flight()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_and_a_send_are_counted_until_they_are_dropped() {
        // Other tests may search or send at the same time, so compare counts.
        let searches = SEARCHES.load(Ordering::SeqCst);
        let sends = SENDS.load(Ordering::SeqCst);
        let search = SearchInFlight::start();
        assert!(search_in_flight());
        assert_eq!(SEARCHES.load(Ordering::SeqCst), searches + 1);
        let send = SendInFlight::start();
        assert!(send_in_flight());
        assert_eq!(SENDS.load(Ordering::SeqCst), sends + 1);
        // A guard moved into the blocking call is released when the call ends.
        let moved = std::thread::spawn(move || drop(search));
        moved.join().expect("thread");
        assert_eq!(SEARCHES.load(Ordering::SeqCst), searches);
        drop(send);
        assert_eq!(SENDS.load(Ordering::SeqCst), sends);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn a_send_waits_for_a_search_to_end() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        let search = SearchInFlight::start();
        let ender = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(250));
            drop(search);
        });
        let started = std::time::Instant::now();
        // Another test's search can keep this waiting longer, never shorter.
        assert!(runtime.block_on(wait_for_searches()));
        assert!(started.elapsed() >= std::time::Duration::from_millis(200));
        ender.join().expect("thread");
    }
}
