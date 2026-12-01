//! A counting global allocator for the allocation-budget tests (F1-140, F1-171).
//!
//! Test binaries install [`CountingAlloc`] as their `#[global_allocator]` and
//! read [`peak_bytes`] (the high-water mark of live bytes since the last
//! [`reset`]) and [`max_request`] (the largest single allocation or growth
//! requested since the last reset). Nothing here is shipped: the crate is
//! `publish = false` and only a dev-dependency, which is why the one
//! `unsafe impl` lives here and not in a library crate with
//! `forbid(unsafe_code)`.
//!
//! ```
//! use reyin_alloc_probe::{CountingAlloc, peak_bytes, reset};
//! // (a test binary writes `#[global_allocator] static A: CountingAlloc = CountingAlloc;`)
//! reset();
//! assert_eq!(peak_bytes(), 0);
//! # let _ = CountingAlloc;
//! ```

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static MAX_REQUEST: AtomicUsize = AtomicUsize::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// The counting allocator: delegates to [`System`] and records sizes.
pub struct CountingAlloc;

fn grow(by: usize) {
    let now = LIVE.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

fn note_request(size: usize) {
    MAX_REQUEST.fetch_max(size, Ordering::Relaxed);
    COUNT.fetch_add(1, Ordering::Relaxed);
}

// SAFETY: every method forwards to `System` with the caller's layout and
// pointer unchanged; the counters are plain atomics and never touch the memory.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds the contract of `GlobalAlloc::alloc`.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            note_request(layout.size());
            grow(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds the contract of `GlobalAlloc::alloc_zeroed`.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            note_request(layout.size());
            grow(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` and `layout` come from a matching allocation by the caller.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller upholds the contract of `GlobalAlloc::realloc`.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            note_request(new_size);
            if new_size >= layout.size() {
                grow(new_size - layout.size());
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        p
    }
}

/// Forget the peak and the largest request; live bytes are kept.
pub fn reset() {
    PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
    MAX_REQUEST.store(0, Ordering::Relaxed);
    COUNT.store(0, Ordering::Relaxed);
}

/// Live bytes now.
pub fn live_bytes() -> usize {
    LIVE.load(Ordering::Relaxed)
}

/// The high-water mark of live bytes since the last [`reset`].
pub fn peak_bytes() -> usize {
    PEAK.load(Ordering::Relaxed)
}

/// The largest single allocation or reallocation requested since the last [`reset`].
pub fn max_request() -> usize {
    MAX_REQUEST.load(Ordering::Relaxed)
}

/// Allocation calls since the last [`reset`].
pub fn count() -> usize {
    COUNT.load(Ordering::Relaxed)
}
