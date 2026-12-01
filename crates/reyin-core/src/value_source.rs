//! Where the values of a job came from: the `value_source` of a [`crate::SubmitRequest`].
//!
//! A job with `untrusted_values` set is refused on a driver that has not passed the
//! hostile-value corpus. One exception exists: a batch a person started by hand from a local
//! file of their own ([`ValueSource::local_user`]), which then prints through the
//! escape-only profile. The exception can be built only from a [`LocalUserStart`], and that
//! needs a [`LocalUserProof`], whose crate only the editor and the command line may depend
//! on (see `reyin-local-origin`). A request read from JSON, a flow, a webhook, a poll or the
//! control API therefore always has [`ValueSource::Unattended`]: there is no serde
//! implementation, no public variant to name and no default other than `Unattended`.
//!
//! ```
//! use reyin_core::ValueSource;
//! assert!(!ValueSource::default().is_local_user());
//! assert!(!ValueSource::unattended().is_local_user());
//! ```
//!
//! A value source cannot be built by naming a variant:
//!
//! ```compile_fail
//! let _ = reyin_core::ValueSource::LocalUser;
//! ```
//!
//! The proof cannot be minted through this crate (it is not re-exported):
//!
//! ```compile_fail
//! let _ = reyin_core::LocalUserProof::cli_start();
//! ```

//!
//! and cannot be read from data:
//!
//! ```compile_fail
//! fn needs_deserialize<T: serde::de::DeserializeOwned>() {}
//! needs_deserialize::<reyin_core::ValueSource>();
//! ```
//!
//! ```compile_fail
//! fn needs_serialize<T: serde::Serialize>() {}
//! needs_serialize::<reyin_core::ValueSource>();
//! ```

// The proof type is deliberately NOT re-exported: only a crate that names
// `reyin-local-origin` itself (the editor and the command line) can mint one.
pub use reyin_local_origin::EntryPoint;
use reyin_local_origin::LocalUserProof;

/// The token a person's start action hands to core. It owns the proof, is not `Clone` and
/// has no serde implementation.
#[derive(Debug)]
#[must_use = "a token that is not used starts nothing"]
pub struct LocalUserStart {
    proof: LocalUserProof,
}

impl LocalUserStart {
    /// Wrap the proof of a person-started batch. The argument type lives in
    /// `reyin-local-origin`, which only the editor and the command line may depend on.
    pub fn new(proof: LocalUserProof) -> Self {
        Self { proof }
    }

    /// Where the person started it.
    pub fn entry_point(&self) -> EntryPoint {
        self.proof.entry_point()
    }
}

/// Where the values of a job came from. The default is [`ValueSource::unattended`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ValueSource(Inner);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Inner {
    Unattended,
    LocalUser(EntryPoint),
}

impl ValueSource {
    /// A source nobody is watching: a webhook, a poll, a flow, the control API, a request
    /// read from data, or a batch being resumed. Always the value of a deserialized request.
    pub const fn unattended() -> Self {
        Self(Inner::Unattended)
    }

    /// A batch the person started by hand from a local file of their own. Consumes the
    /// token.
    pub fn local_user(start: LocalUserStart) -> Self {
        Self(Inner::LocalUser(start.proof.into_entry_point()))
    }

    /// Whether this is [`ValueSource::local_user`].
    pub fn is_local_user(&self) -> bool {
        matches!(self.0, Inner::LocalUser(_))
    }

    /// The entry point of a local-user source, for audit lines.
    pub fn entry_point(&self) -> Option<EntryPoint> {
        match self.0 {
            Inner::LocalUser(e) => Some(e),
            Inner::Unattended => None,
        }
    }
}

impl Default for ValueSource {
    fn default() -> Self {
        Self::unattended()
    }
}
