//! The target abstraction behind the four build surfaces.
//!
//! `reyin-editor-ui` stays target-agnostic; this crate selects the entry point and
//! the platform shims. The per-target `main` binaries sit above the editor UI.
//!
//! The concrete shims (`Fs`, `Clipboard`, `HttpClient`) and the `run` entry
//! point are built on this contract, which fixes the trait and the surface.
//!
//! On the mobile surface the editor reaches the system (folders, the file picker, a
//! confirmation window, the system browser) only through [`NativeHost`], implemented by the
//! native host crate (`reyin-mobile-host`) for the app and by a fake in tests:
//!
//! ```
//! use reyin_target::{ConfirmRequest, Surface, MAX_CONFIRM_TEXT_BYTES};
//!
//! assert_ne!(Surface::Mobile, Surface::Web);
//! assert!(ConfirmRequest::new("Print", "Print 2 labels?", "Print", "Cancel").is_some());
//! let too_long = "x".repeat(MAX_CONFIRM_TEXT_BYTES + 1);
//! assert!(ConfirmRequest::new("Print", &too_long, "Print", "Cancel").is_none());
//! ```
#![forbid(unsafe_code)]

mod native;

pub use native::{
    AppPaths, ConfirmRequest, ContentType, ExternalUrl, MAX_CONFIRM_TEXT_BYTES,
    MAX_CONFIRM_WORD_BYTES, MAX_EXTERNAL_URL_BYTES, MAX_SAVE_NAME_BYTES, NativeError, NativeFuture,
    NativeHost, Pending, RequestId, SaveAnswer, SaveName,
};

/// The abstraction the editor and per-target binaries program against.
pub trait Target {
    /// The build surface this target serves.
    fn surface(&self) -> Surface;
}

/// The build surface (selected at build time by a feature flag).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    /// The headless Rust backend (the default build).
    Server,
    /// A native desktop app (macOS/Windows/Linux).
    Desktop,
    /// The WASM static site (the reyin webpage).
    Web,
    /// The iOS and Android app in the system web view (feature `mobile`).
    Mobile,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surfaces_are_distinct() {
        let all = [
            Surface::Server,
            Surface::Desktop,
            Surface::Web,
            Surface::Mobile,
        ];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
