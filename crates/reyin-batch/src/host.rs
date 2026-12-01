//! What planning needs from the outside, as small traits: the printer and journal
//! queries of `reyin-core`, and the proof that a person started the batch.
//!
//! This crate does not depend on `reyin-core`; the host implements [`PlanHost`] over a
//! core printer and manager. Everything here fails closed.

use std::collections::BTreeMap;
use std::future::Future;

use reyin_model::Error;
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use reyin_model::options::PrintOptions;

/// The queries a plan makes. All are read-only.
pub trait PlanHost: Send + Sync {
    /// Whether the driver of `printer` has passed the hostile-value test set.
    ///
    /// The default is `false`: a host that does not answer the question gets the
    /// strictest behaviour, and no batch of untrusted values can start on its printers.
    fn automation_safe(
        &self,
        printer: &PrinterId,
    ) -> impl Future<Output = Result<bool, Error>> + Send {
        let _ = printer;
        async { Ok(false) }
    }

    /// The journaled counters of a template: counter name to next value. Reads only.
    fn peek_counters(
        &self,
        template_id: &str,
    ) -> impl Future<Output = Result<BTreeMap<String, i64>, Error>> + Send;

    /// Check one resolved label against the printer, exactly as the print path does,
    /// without printing anything.
    fn preflight_label(
        &self,
        printer: &PrinterId,
        doc: &LabelDocument,
        label: &LabelDocument,
        options: &PrintOptions,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    /// [`Self::preflight_label`] at the plan's pinned render time, so time-derived text
    /// lays out as it will when printed. The default ignores the time.
    fn preflight_label_at(
        &self,
        printer: &PrinterId,
        doc: &LabelDocument,
        label: &LabelDocument,
        options: &PrintOptions,
        now: time::OffsetDateTime,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        let _ = now;
        self.preflight_label(printer, doc, label, options)
    }

    /// Called once per resolution window with the rows and physical labels it holds
    /// (at most 1,000 labels). A progress hook; the default ignores it.
    fn window_resolved(&self, rows: usize, labels: u32) {
        let _ = (rows, labels);
    }

    /// Load a stored template by id. The default knows none.
    fn template(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<LabelDocument>, Error>> + Send {
        let _ = id;
        async { Ok(None) }
    }
}

/// Proof that a person started this batch from a local file in an interactive action
/// (the Print button, or the command line run at a terminal with a typed confirmation).
///
/// There is no public constructor: a value cannot be built, cloned, copied, serialized
/// or deserialized by a dependent crate, so a flow, a webhook, a poll or the control API
/// cannot make one. The host entry points will receive theirs from the local-origin token
/// of `reyin-core`; until that token exists no production code can build one (the batch
/// then simply never relaxes the driver gate). Test builds (feature `test-util`) get a `for_tests` constructor.
///
/// ```compile_fail
/// let _ = reyin_batch::LocalFileProof { _private: () };
/// ```
///
/// ```compile_fail
/// fn needs_clone<T: Clone>() {}
/// needs_clone::<reyin_batch::LocalFileProof>();
/// ```
#[derive(Debug)]
pub struct LocalFileProof {
    _private: (),
}

impl LocalFileProof {
    /// The proof of a person's start, from core's token (feature `core`). Taking the token
    /// by reference is the whole gate: a `LocalUserStart` can be built only from the
    /// local-origin proof, which only the editor and the command line can mint, so no other
    /// code can call this. It is crate-private; the one public path is
    /// [`LocalUser::from_start`](crate::LocalUser::from_start).
    #[cfg(feature = "core")]
    pub(crate) fn from_token(_start: &reyin_core::LocalUserStart) -> Self {
        Self { _private: () }
    }

    /// A proof for tests. Exists only with the `test-util` feature.
    #[cfg(feature = "test-util")]
    pub fn for_tests() -> Self {
        Self { _private: () }
    }
}

/// Proof that the records were typed by a person in the editor and come from no data
/// source. It is the only way to plan a batch of trusted values. Same rules as
/// [`LocalFileProof`]: no public constructor, no `Clone`, never deserialized.
///
/// The one production path to it is the typed-origin method of `LocalUser`,
/// built from the same person-start token as the local-file proof (feature `core`). Nothing
/// else can call the crate-private `from_token`.
///
/// ```compile_fail
/// let _ = reyin_batch::EditorTypedProof { _private: () };
/// ```
///
/// ```compile_fail
/// fn needs_clone<T: Clone>() {}
/// needs_clone::<reyin_batch::EditorTypedProof>();
/// ```
///
/// ```compile_fail
/// fn needs_copy<T: Copy>() {}
/// needs_copy::<reyin_batch::EditorTypedProof>();
/// ```
///
/// ```compile_fail
/// fn needs_default<T: Default>() {}
/// needs_default::<reyin_batch::EditorTypedProof>();
/// ```
///
/// ```compile_fail
/// fn needs_serialize<T: serde::Serialize>() {}
/// needs_serialize::<reyin_batch::EditorTypedProof>();
/// ```
///
/// ```compile_fail
/// fn needs_deserialize<T: serde::de::DeserializeOwned>() {}
/// needs_deserialize::<reyin_batch::EditorTypedProof>();
/// ```
///
/// `from_token` is not public. (With feature `core` this call fails on privacy; without it the
/// function does not exist, so it fails either way.)
///
/// ```compile_fail
/// fn forge(start: &reyin_core::LocalUserStart) {
///     let _ = reyin_batch::EditorTypedProof::from_token(start);
/// }
/// ```
#[derive(Debug)]
pub struct EditorTypedProof {
    _private: (),
}

impl EditorTypedProof {
    /// The proof that the records were typed in the editor by the person whose start `_start`
    /// is. Same gate as [`LocalFileProof::from_token`]: the token cannot be built outside the
    /// editor and the command line, and this is crate-private. Its one caller is
    /// [`LocalUser::from_start`](crate::LocalUser::from_start).
    #[cfg(feature = "core")]
    pub(crate) fn from_token(_start: &reyin_core::LocalUserStart) -> Self {
        Self { _private: () }
    }

    /// A proof for tests. Exists only with the `test-util` feature.
    #[cfg(feature = "test-util")]
    pub fn for_tests() -> Self {
        Self { _private: () }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Kind {
    #[default]
    Unattended,
    LocalFile,
    EditorTyped,
}

/// Where a batch's start comes from. Built only by [`PlanOrigin::unattended`] (also the
/// default) or by consuming a proof; never serializable and never deserializable.
///
/// ```compile_fail
/// let _ = reyin_batch::PlanOrigin::LocalFile;
/// ```
///
/// ```compile_fail
/// fn needs_deserialize<T: serde::de::DeserializeOwned>() {}
/// needs_deserialize::<reyin_batch::PlanOrigin>();
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PlanOrigin(Kind);

impl PlanOrigin {
    /// Anything that is not a person at the editor: flows, webhooks, polls, the control
    /// API, scripts. The default.
    pub fn unattended() -> Self {
        Self(Kind::Unattended)
    }

    /// A person started a batch from a local file. Consumes the proof.
    pub fn local_file(proof: LocalFileProof) -> Self {
        let LocalFileProof { _private: () } = proof;
        Self(Kind::LocalFile)
    }

    /// A person typed the records in the editor. Consumes the proof.
    pub fn editor_typed(proof: EditorTypedProof) -> Self {
        let EditorTypedProof { _private: () } = proof;
        Self(Kind::EditorTyped)
    }

    /// Whether a person started the batch from a local file.
    pub fn is_local_file(self) -> bool {
        self.0 == Kind::LocalFile
    }

    /// Whether the records were typed in the editor.
    pub fn is_editor_typed(self) -> bool {
        self.0 == Kind::EditorTyped
    }

    /// The kind of this origin, as plain data with no authority. Plans and previews carry this
    /// and never the origin itself, so a value read from a plan cannot be used to plan.
    pub fn kind(self) -> OriginKind {
        match self.0 {
            Kind::Unattended => OriginKind::Unattended,
            Kind::LocalFile => OriginKind::LocalFile,
            Kind::EditorTyped => OriginKind::EditorTyped,
        }
    }
}

/// What kind of start a plan came from: plain data, with no authority. It is what a plan or a
/// preview reports (`preview().origin`). It cannot be turned into a [`PlanOrigin`], so reading it
/// from a plan, in a `check` closure or anywhere else, never lets a caller plan as a person.
///
/// ```compile_fail
/// fn forge(kind: reyin_batch::OriginKind) -> reyin_batch::PlanOrigin {
///     reyin_batch::PlanOrigin::from(kind)
/// }
/// ```
///
/// ```compile_fail
/// fn forge(kind: reyin_batch::OriginKind) -> reyin_batch::PlanOrigin {
///     kind.into()
/// }
/// ```
///
/// A preview, which any `check` closure can read, holds only the kind:
///
/// ```compile_fail
/// fn extract(p: &reyin_batch::pack::PackPreview) -> reyin_batch::PlanOrigin {
///     p.origin
/// }
/// ```
///
/// ```compile_fail
/// fn extract(p: &reyin_batch::Preview) -> reyin_batch::PlanOrigin {
///     p.origin
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OriginKind {
    /// Anything that is not a person at the editor.
    #[default]
    Unattended,
    /// A person started a batch from a local file.
    LocalFile,
    /// A person typed the records in the editor.
    EditorTyped,
}

impl OriginKind {
    /// Whether a person started the batch from a local file.
    pub fn is_local_file(self) -> bool {
        self == Self::LocalFile
    }

    /// Whether the records were typed in the editor.
    pub fn is_editor_typed(self) -> bool {
        self == Self::EditorTyped
    }

    /// Whether the start is a person's (a local file or typed in the editor).
    pub fn is_person(self) -> bool {
        self != Self::Unattended
    }
}
