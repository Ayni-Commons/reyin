//! The target abstraction behind the three build surfaces.
//!
//! `reyin-editor-ui` stays target-agnostic; this crate selects the entry point and
//! the platform shims. The per-target `main` binaries sit above the editor UI.
//!
//! The concrete shims (`Fs`, `Clipboard`, `HttpClient`) and the `run` entry
//! point are built on this contract, which fixes the trait and the surface.
#![forbid(unsafe_code)]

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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surfaces_are_distinct() {
        assert_ne!(Surface::Server, Surface::Desktop);
        assert_ne!(Surface::Desktop, Surface::Web);
        assert_ne!(Surface::Server, Surface::Web);
    }
}
