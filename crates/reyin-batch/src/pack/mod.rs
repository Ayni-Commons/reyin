//! Pack planning: from a label pack, its member templates and a table to a [`PackPlan`]
//! (LP1 section 5), the chunk builder (LP-402, LP-403) and the secret handling of key packs
//! (LP1 section 21).
//!
//! A pack plan is pure: it writes no journal row, allocates no counter and sends nothing to
//! a printer. Starting a run, restart and the queue are a later package.
//!
//! Secrets: a Secret value reaches a plan only as a [`SecretText`](reyin_data::pack::SecretText)
//! (zeroizing, redacting, no `Clone`, no `Serialize`), in `PackSpec::secrets` or through
//! [`PackPlan::supply_secret`]. It is never part of the digest (a placeholder stands for
//! it), of an error, a preview or a `Debug` output. This module logs nothing and has no
//! logging dependency.
//!
//! # Cancel safety
//!
//! [`PackPlan::supply_secret`] reads the plan, resolves the member's entries on copies and
//! changes the plan only after the last `await`: an error or a dropped future leaves the
//! plan, its records and its stored secrets as they were, and the copies are overwritten.
//! If the chunk limit were exceeded while rebuilding the chunks (not reachable in practice:
//! supplying a value only turns entries valid or invalid), the call fails after the
//! entries were updated.
//!
//! # Decisions taken on ambiguous points
//!
//! * A pack with a prompt or a Secret column is refused for an unattended origin, or for an
//!   editor-typed origin whose caller flagged the values untrusted; a user-started local
//!   file is allowed (a person is present).
//! * Title, key and options are checked against a supplied secret ignoring its trailing
//!   white space; a title is limited to 1,024 bytes, a key to 256 and a secret to 16 KiB.
//! * The backup round trip decodes QR elements only; a barcode or Data Matrix that carries
//!   a secret is not read back.
//! * A secret whose code does not fit the printer check is `pack-secret-too-long`.
//! * "Consecutive" entries of a chunk means consecutive among the ready entries.
//! * A single-line Secret variable now refuses a line feed in the template engine too.
//!
//! # Running a plan
//!
//! Starting a plan, the run, restart, retry and the print queue are in `pack_run` and `queue`
//! (feature `core`). They cover this secret code too: the transport confirmation, expiry of a
//! waiting secret, zeroing at the end of a chunk and the scan of the whole data directory for a
//! secret and everything derived from it. The log-capture test is a structural guarantee: the
//! crate has no logging dependency and no logging call, and a test fails if one appears.
//!
//! # Not done
//!
//! * Pinning built-in template digests, matching packs to the key label library, the masked
//!   prompt field, the clipboard rules and the field attributes: the editor package.
//! * Requesting that an IPP printer does not retain the job: no IPP transport exists in this
//!   crate yet.
//! * The `fuzz_pack_expand` target was only recompiled for the new variant, not run.

mod chunks;
mod plan;
mod resolve;
mod secret;
mod types;

#[cfg(feature = "core")]
pub(crate) use chunks::{ChunkInput, build_chunks};
#[cfg(feature = "core")]
pub(crate) use plan::{RunEntryKind, RunMember, RunView};

pub use chunks::{EntryProgress, MAX_CHUNKS, PackChunk, chunk_progress};
pub use plan::{PackPlan, plan_pack};
pub use secret::SecretMac;
pub use types::{
    AwaitingMember, EntryInfo, EntryIssue, EntrySample, EntryState, GroupPreview, InvalidEntry,
    MemberPreview, MemberSpec, PackBlocking, PackLimits, PackNotice, PackPreview, PackSkipReason,
    PackSpec, Page, PlanState, PromptValue, SECRET_PLACEHOLDER_TEXT, SkippedEntry,
};
