//! Fuzz Automerge item documents and incremental changes.
//!
//! Library items are Automerge documents that arrive from other devices after
//! decryption; malformed or hostile change bytes must be rejected without
//! panicking or unbounded work. This target loads arbitrary snapshots and
//! applies arbitrary incremental change bytes. \`cargo +nightly fuzz run
//! sync_item\`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_sync::ids::ItemId;
use reyin_sync::items::ItemDoc;

fuzz_target!(|data: &[u8]| {
    let id = ItemId::random();
    if let Ok(mut item) = ItemDoc::load_any(id, data) {
        let _ = item.json();
        let _ = item.kind();
        let _ = item.heads();
        let _ = item.history();
    }

    // Incremental changes from another device are applied to a fresh document.
    let mut fresh = ItemDoc::empty(id);
    let _ = fresh.apply(data);
});
