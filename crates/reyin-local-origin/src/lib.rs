//! Proof that a person started a print job from a local file of their own.
//!
//! A batch whose values come from a file the person loaded and started by hand may print
//! through a driver that has not passed the hostile-value corpus (using the escape-only
//! profile). Every other source of values (a webhook, a poll, a flow, the control API, a
//! stored batch being resumed) must never get that exception. This crate makes the
//! difference a property of the build, not of a flag a caller sets:
//!
//! * [`LocalUserProof`] has no public field, no `Clone`, no `Copy`, no `Default` and no
//!   serde implementation, so it cannot be copied, parsed from JSON or sent over a
//!   socket. It is consumed by value.
//! * It can be created only by [`LocalUserProof::editor_start`] and
//!   [`LocalUserProof::cli_start`], one for each entry point where a person starts a batch
//!   (the desktop editor and the command line after an interactive confirmation).
//! * The crate has no dependencies, and the workspace allows only `reyin-core` (which
//!   wraps the proof in its `LocalUserStart` token), `reyin-cli` and `reyin-editor-ui` to
//!   depend on it directly. That is enforced by a `cargo deny` wrapper rule in
//!   `deny.toml` and by the test `build::local_origin_only_allowed_dependents`, and both
//!   hold whatever the cargo features are, because a dependency edge is not a feature.
//!   `reyind`, `reyin-flow`, `reyin-hooks`, `reyin-batch` and the facade `reyin` never
//!   name this crate, so no code they contain can call the constructors.
//!
//! The constructors are `pub` because the two entry points are other crates; the
//! unforgeability rests on who can *name* the crate, which is why the dependent list is
//! checked, not on the constructors being hidden.
//!
//! ```
//! use reyin_local_origin::LocalUserProof;
//! let proof = LocalUserProof::cli_start();
//! assert_eq!(proof.entry_point().as_str(), "cli");
//! ```
//!
//! It cannot be written as a struct literal:
//!
//! ```compile_fail
//! let _ = reyin_local_origin::LocalUserProof { entry: todo!() };
//! ```
//!
//! It cannot be copied or cloned (one proof, one start):
//!
//! ```compile_fail
//! let proof = reyin_local_origin::LocalUserProof::cli_start();
//! let copy = proof.clone();
//! ```
//!
//! ```compile_fail
//! fn needs_copy<T: Copy>(_: T) {}
//! needs_copy(reyin_local_origin::LocalUserProof::cli_start());
//! ```
//!
//! It cannot be parsed from data:
//!
//! ```compile_fail
//! fn needs_deserialize<T: serde::de::DeserializeOwned>() {}
//! needs_deserialize::<reyin_local_origin::LocalUserProof>();
//! ```
//!
//! ```compile_fail
//! fn needs_default<T: Default>() {}
//! needs_default::<reyin_local_origin::LocalUserProof>();
//! ```
//!
//! It is consumed by value, so a proof cannot be reused:
//!
//! ```compile_fail
//! let proof = reyin_local_origin::LocalUserProof::editor_start();
//! let _a = proof.into_entry_point();
//! let _b = proof.into_entry_point();
//! ```
#![forbid(unsafe_code)]

/// Where a person started the batch.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EntryPoint {
    /// The desktop editor, after the person pressed the start button of a batch.
    Editor,
    /// The command line, after an interactive confirmation on a terminal.
    Cli,
}

impl EntryPoint {
    /// A stable lowercase name for audit lines.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Editor => "editor",
            Self::Cli => "cli",
        }
    }
}

/// The proof. See the crate documentation for why it cannot be forged.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "a proof that is not used starts nothing"]
pub struct LocalUserProof {
    entry: EntryPoint,
}

impl LocalUserProof {
    /// Call only from the desktop editor's start handler for a batch the person started.
    pub fn editor_start() -> Self {
        Self {
            entry: EntryPoint::Editor,
        }
    }

    /// Call only from the command line, after an interactive confirmation on a terminal
    /// (never with a `--yes` flag and never without a terminal).
    pub fn cli_start() -> Self {
        Self {
            entry: EntryPoint::Cli,
        }
    }

    /// The entry point the proof came from.
    pub fn entry_point(&self) -> EntryPoint {
        self.entry
    }

    /// Consume the proof and return its entry point.
    pub fn into_entry_point(self) -> EntryPoint {
        self.entry
    }
}
