//! Label packs: a named, versioned file that groups several label templates
//! that belong to one job, and says how one data file fills all of them
//! (the requirements are numbered `LP-nnn`).
//!
//! A pack is **not** batch printing: batch repeats one template for every row;
//! a pack prints several different templates, and how many labels each prints
//! depends on the data (once per order, once per order line, or not at all).
//! This module is the data half of the feature:
//!
//! * [`LabelPack`] is the file: [`LabelPack::parse`] is strict and bounded
//!   (semi-trusted input: 512 KiB, no duplicate keys, unknown fields rejected,
//!   every string checked for forbidden characters and **key material**),
//!   [`LabelPack::to_bytes`] writes the canonical form.
//! * [`group_rows`] groups the selected rows by the group key and is the only
//!   place that counts rows, groups and lines; [`expand`] turns a table and its
//!   grouping into plan instances (include, group-conflict, copies, then the C1
//!   mapping engine) and is the only place that counts entries, prints and
//!   bytes.
//! * [`rank_packs`] scores packs against a file with the F2 numbers.
//! * [`PackStore`], [`MemoryPackStore`] and `FsPackStore` keep packs;
//!   [`import_pack`] never overwrites an id unasked; `FsBindingStore` keeps
//!   the local printer and template choices (never exported).
//! * [`BuiltinPacks`] are the two embedded read-only key packs (reserved
//!   `builtin-` ids).
//! * [`SecretText`] is the one type that carries a secret: zeroizing, redacting
//!   `Debug` and `Display`, no `Serialize`, no `Clone`.
//!
//! A pack never contains row data, credentials, key material, printer ids, file
//! paths or URLs, and nothing in it is executed. Planning, the queue and the
//! chunk builder are in `reyin-batch`.

mod builtin;
mod cond;
mod entered;
mod error;
mod expand;
#[cfg(feature = "fs")]
mod fs_store;
#[cfg(feature = "fs")]
mod fsio;
mod group;
mod keymat;
mod model;
mod parse;
mod rank;
mod secret;
mod store;
mod write;

pub use builtin::{BuiltinPacks, KEY_BACKUP_SET_ID, KEY_SET_LIST_ID};
pub use cond::{CondValue, ConditionContext, IncludeError};
pub use error::{PackError, codes};
pub use expand::{
    Expansion, InstanceState, IssueKind, MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_PLAN_BYTES, MAX_PRINTS,
    MAX_ROW_REFS, MemberExpansion, MemberInput, PackIssue, PlanInstance, RowRefs, SkipReason,
    expand,
};
#[cfg(feature = "fs")]
pub use fs_store::{BINDING_SUFFIX, FsBindingStore, FsPackStore, PackBindings};
pub use group::{Group, Grouping, MAX_GROUPS, MAX_LINES_PER_GROUP, MAX_ROWS, RowRange, group_rows};
pub use keymat::{
    KeyShape, LONG_RUN, PUBLIC_KEY_BODY_MIN, key_material_shape, longest_encoded_run,
    looks_like_private_key,
};
pub use model::*;
pub use rank::{MemberScore, PackCandidate, PackMatch, rank_packs};
pub use secret::{SecretInputError, SecretText};
pub use store::{
    ImportOptions, MemoryPackStore, PackId, PackStore, PackSummary, duplicate_pack, export_pack,
    import_pack,
};
