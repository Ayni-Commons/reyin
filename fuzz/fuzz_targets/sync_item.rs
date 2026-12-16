//! Fuzz Automerge item documents and incremental changes.
//!
//! Library items are Automerge documents that arrive from other devices after
//! decryption; malformed or hostile change bytes must be rejected without
//! panicking or unbounded work. This target loads arbitrary snapshots and
//! applies arbitrary incremental change bytes. \`cargo +nightly fuzz run
//! sync_item\`.
//!
//! Third-party decoders can panic on hostile bytes; the product refuses those with
//! `guard_decoder` in `reyin-sync`. libFuzzer's own panic hook would abort at the first such
//! panic, before the guard runs, and end the run. So a panic raised outside this workspace
//! is printed and left to the guard; any panic from our own code still reaches the original
//! hook and aborts. A panic that escapes the guard unwinds out of the target, which libFuzzer
//! also turns into an abort.
//!
//! Both entry points run the product's own pre-decoder check first, so inputs the loader
//! refuses are skipped by the same rule the product applies, and never reach the decoder.
#![no_main]

use std::path::Path;
use std::sync::Once;

use libfuzzer_sys::fuzz_target;
use reyin_sync::ids::ItemId;
use reyin_sync::items::ItemDoc;

/// Is the panic raised in code from outside this workspace (a registry or git dependency)?
/// Workspace sources have relative paths or sit under the workspace root.
fn is_external(file: &str) -> bool {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent();
    let path = Path::new(file);
    path.is_absolute() && root.is_none_or(|root| !path.starts_with(root))
}

/// Let panics from outside this workspace pass to the product's guard (see the module note).
fn leave_external_panics_to_the_guard() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let libfuzzer_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if info.location().is_some_and(|at| is_external(at.file())) {
                // Visible, so a panic that escapes the guard can be traced.
                eprintln!("external panic left to the guard: {info}");
            } else {
                libfuzzer_hook(info);
            }
        }));
    });
}

fuzz_target!(|data: &[u8]| {
    leave_external_panics_to_the_guard();
    let id = ItemId::random();
    if let Ok(mut item) = ItemDoc::load_any(id, data) {
        let _ = item.json();
        let _ = item.kind();
        let _ = item.heads();
        let _ = item.history();
    }

    // Incremental changes from another device are applied to a fresh document.
    let mut fresh = ItemDoc::empty(id);
    let _ = fresh.fuzz_apply(data);
});
