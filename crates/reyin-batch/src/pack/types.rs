//! The input and the output types of pack planning.

use std::collections::BTreeMap;
use std::fmt;

use reyin_data::pack::{LabelPack, RowRange, SecretText};
use reyin_data::{ColumnMapping, Table};
use reyin_model::ErrorCode;
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use reyin_model::options::PrintOptions;
use time::OffsetDateTime;

use crate::host::OriginKind;
use crate::issue::IssueKind;
use crate::plan::{AppliedLimits, CounterPreview, SampleText};

/// The template of one pack member, resolved by the caller and snapshotted at plan time.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct MemberSpec {
    /// The pack member's id.
    pub member_id: String,
    /// The member's template.
    pub template: LabelDocument,
    /// A user-edited mapping; `None` uses the member's own `columns`.
    pub mapping: Option<ColumnMapping>,
}

impl MemberSpec {
    /// A member input with the mapping of the pack's own `columns`.
    pub fn new(member_id: impl Into<String>, template: LabelDocument) -> Self {
        Self {
            member_id: member_id.into(),
            template,
            mapping: None,
        }
    }
}

/// The value of one prompt (a Secret variable asked from a person at print time).
///
/// Holds a [`SecretText`]: zeroizing, redacting, no `Clone`, no `Serialize`.
#[non_exhaustive]
pub struct PromptValue {
    /// The member the prompt belongs to.
    pub member: String,
    /// The prompt's variable key.
    pub key: String,
    /// The value.
    pub value: SecretText,
}

impl PromptValue {
    /// A prompt value.
    pub fn new(member: impl Into<String>, key: impl Into<String>, value: SecretText) -> Self {
        Self {
            member: member.into(),
            key: key.into(),
            value,
        }
    }
}

impl fmt::Debug for PromptValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PromptValue")
            .field("member", &self.member)
            .field("key", &self.key)
            .field("value", &"[secret]")
            .finish()
    }
}

/// Everything needed to plan a pack run. Debug output shows counts only.
#[non_exhaustive]
pub struct PackSpec {
    /// The pack.
    pub pack: LabelPack,
    /// One entry per pack member: its template (and an optional edited mapping).
    pub members: Vec<MemberSpec>,
    /// Printer role to printer.
    pub printers: BTreeMap<String, PrinterId>,
    /// The data: a file's table, or an entered row (`Table::from_entered`).
    pub table: Table,
    /// Rows to use; `None` means every row.
    pub range: Option<RowRange>,
    /// Print options of every chunk. `copies` must be `None`: copies come from the pack.
    pub options: PrintOptions,
    /// Pinned render time; `None` pins "now" at plan time.
    pub render_time: Option<OffsetDateTime>,
    /// A title shown in lists. Never derived from a value.
    pub title: String,
    /// The caller accepts a reprint after an interruption.
    pub reprint_safe: bool,
    /// The caller confirmed the header decision.
    pub header_confirmed: bool,
    /// Key making a start idempotent. Never derived from a value.
    pub idempotency_key: Option<String>,
    /// Values come from an external source (default true). It can only strengthen the gate:
    /// a pack is trusted only with an [`EditorTypedProof`](crate::EditorTypedProof) given to
    /// the plan, and this field must then also be false.
    pub untrusted_values: bool,
    /// Values of prompts. A prompt with no value leaves the plan in
    /// [`PlanState::AwaitingSecret`].
    pub secrets: Vec<PromptValue>,
    /// A test hook that corrupts what the round trip decodes (feature `test-util`).
    #[cfg(feature = "test-util")]
    pub(crate) roundtrip_fault: bool,
}

impl PackSpec {
    /// A spec with the defaults of the specification.
    pub fn new(
        pack: LabelPack,
        members: Vec<MemberSpec>,
        printers: BTreeMap<String, PrinterId>,
        table: Table,
    ) -> Self {
        Self {
            pack,
            members,
            printers,
            table,
            range: None,
            options: PrintOptions::default(),
            render_time: None,
            title: String::new(),
            reprint_safe: false,
            header_confirmed: false,
            idempotency_key: None,
            untrusted_values: true,
            secrets: Vec::new(),
            #[cfg(feature = "test-util")]
            roundtrip_fault: false,
        }
    }

    /// Make the secret round trip read back a corrupted code, so a test sees the
    /// mismatch path. Exists only with the `test-util` feature.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_roundtrip_fault_for_tests(mut self) -> Self {
        self.roundtrip_fault = true;
        self
    }
}

impl fmt::Debug for PackSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The table and the secrets may hold personal data or keys: sizes only.
        f.debug_struct("PackSpec")
            .field("pack", &self.pack.id)
            .field("members", &self.members.len())
            .field("table_rows", &self.table.rows.len())
            .field("secrets", &self.secrets.len())
            .finish_non_exhaustive()
    }
}

/// Why an entry is skipped (LP-203).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PackSkipReason {
    /// The member's `include` condition is false.
    ConditionFalse,
    /// The copies value is 0.
    CopiesZero,
    /// Another entry of the group is invalid and `onInvalid` is `skipGroup`.
    GroupBlocked,
}

/// A problem of one entry. The message is fixed text; no cell value, no secret.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EntryIssue {
    /// The kind.
    pub kind: IssueKind,
    /// The stable code: `pack-group-conflict`, `pack-include-error`, `pack-copies-invalid`,
    /// `pack-entry-too-large`, `pack-private-key-in-public-field`, `pack-secret-invalid`,
    /// `pack-secret-too-long`, `pack-secret-roundtrip`, `pack-secret-raw-refused`, a C1
    /// code (`E-REC-*`), or a `reyin-model` error code for a template or printer problem.
    pub code: String,
    /// The registry code the issue maps to.
    pub error: ErrorCode,
    /// A variable key, left out whenever the member has a Secret variable.
    pub key: Option<String>,
    /// `row_no` values the issue concerns (value-free).
    pub rows: Vec<u64>,
    /// A fixed text of at most 256 bytes.
    pub message: String,
}

/// The state of an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EntryState {
    /// Valid and printed.
    Ready,
    /// Not valid.
    Invalid(EntryIssue),
    /// Not printed, with a reason and no issue.
    Skipped(PackSkipReason),
}

/// One entry of a plan, without its record.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EntryInfo {
    /// 1-based in plan order, never reused.
    pub entry_no: u32,
    /// The member.
    pub member_id: String,
    /// The group number (1-based).
    pub group_no: u32,
    /// The state.
    pub state: EntryState,
    /// Prints of this entry (0 when the copies were not read).
    pub copies: u32,
    /// The first source rows (at most 16), as `row_no`.
    pub rows: Vec<u64>,
    /// How many rows the entry read.
    pub row_count: u64,
    /// The entry holds or reads a Secret value.
    pub secret: bool,
    /// Warnings and the first error (value-free).
    pub issues: Vec<EntryIssue>,
}

/// Counts of one member.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MemberPreview {
    /// The member id.
    pub member_id: String,
    /// The member's title.
    pub title: String,
    /// Entries of the member.
    pub entries: u32,
    /// Entries that print.
    pub ready: u32,
    /// Prints: the sum of copies of the ready entries.
    pub prints: u64,
    /// Invalid entries.
    pub invalid: u32,
    /// Entries skipped by `condition-false`.
    pub skipped_condition_false: u32,
    /// Entries skipped by `copies-zero`.
    pub skipped_copies_zero: u32,
    /// Entries skipped by `group-blocked`.
    pub skipped_group_blocked: u32,
    /// The first entries' resolved text, a Secret value withheld.
    pub sample: Vec<EntrySample>,
}

/// The resolved text of one entry (text only; no rendering).
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EntrySample {
    /// The entry's number.
    pub entry_no: u32,
    /// Its text elements in document order; `[secret]` stands for a withheld one.
    pub texts: Vec<SampleText>,
}

impl fmt::Debug for EntrySample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntrySample")
            .field("entry_no", &self.entry_no)
            .field("texts", &self.texts)
            .finish()
    }
}

/// The text shown for a withheld secret (LP-825).
pub const SECRET_PLACEHOLDER_TEXT: &str = "[secret]";

/// One group of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GroupPreview {
    /// The group number.
    pub group_no: u32,
    /// Entries in the group.
    pub entries: u32,
    /// The slug of the first group issue (`pack-group-conflict`), if any.
    pub issue: Option<String>,
}

/// An invalid entry listed in a preview.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct InvalidEntry {
    /// The entry.
    pub entry_no: u32,
    /// Its member.
    pub member_id: String,
    /// Why.
    pub issue: EntryIssue,
}

/// A skipped entry listed in a preview.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SkippedEntry {
    /// The entry.
    pub entry_no: u32,
    /// Its member.
    pub member_id: String,
    /// Why.
    pub reason: PackSkipReason,
}

/// A finding that stops a pack run from starting.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackBlocking {
    /// Stable slug: `driver_not_automation_safe` or `raw_element_in_untrusted_batch`.
    pub slug: &'static str,
    /// The member, for a template finding.
    pub member_id: Option<String>,
    /// The printer, for the driver finding.
    pub printer: Option<PrinterId>,
    /// The index path of the offending element.
    pub element: Option<String>,
}

/// A finding that does not stop a pack run.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackNotice {
    /// Stable slug: `template-changed`, `secret-from-data-file`, `media-differs-same-printer`,
    /// `pack-key-like-value`, `escape_only_driver`, `label_count_unproven`.
    pub slug: &'static str,
    /// The member, when the notice is about one.
    pub member_id: Option<String>,
    /// The printer, when the notice is about one.
    pub printer: Option<PrinterId>,
    /// A fixed explanation.
    pub text: &'static str,
}

/// What a person still has to type.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AwaitingMember {
    /// The member.
    pub member_id: String,
    /// The prompts that have no value: `(key, label)`.
    pub prompts: Vec<(String, String)>,
}

/// Whether a plan can start.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlanState {
    /// Every prompt has a value (or the pack has none).
    Ready,
    /// A prompt has no value; the preview and counts work with the secret masked.
    AwaitingSecret {
        /// Members and prompt labels only.
        members: Vec<AwaitingMember>,
    },
}

/// What a plan found. Totals first; the samples are resolved text only.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct PackPreview {
    /// The pack's id.
    pub pack_id: String,
    /// Rows selected after the range (grouped rows plus `key-empty` rows).
    pub selected_rows: u32,
    /// Rows skipped for an empty group key (`key-empty`), by `row_no` (first 1,000).
    pub key_empty_rows: Vec<u64>,
    /// The true count of rows skipped for an empty key.
    pub key_empty_total: u32,
    /// Entries in all.
    pub entries: u32,
    /// Entries that print.
    pub ready: u32,
    /// Invalid entries (the true total).
    pub invalid: u32,
    /// Skipped entries (the true total).
    pub skipped: u32,
    /// Prints: the sum of copies of the ready entries.
    pub prints: u64,
    /// Core jobs.
    pub chunks: u32,
    /// Counts and a sample per member, in member order.
    pub members: Vec<MemberPreview>,
    /// Entries per group, in group order.
    pub groups: Vec<GroupPreview>,
    /// Up to 1,000 invalid entries.
    pub invalid_entries: Vec<InvalidEntry>,
    /// Up to 1,000 skipped entries.
    pub skipped_entries: Vec<SkippedEntry>,
    /// Counter projections, illustrative.
    pub counters: Vec<CounterPreview>,
    /// A Secret value is bound or prompted: the run cannot survive a restart.
    pub contains_secrets: bool,
    /// The one pinned render time.
    pub render_time: OffsetDateTime,
    /// The limits applied.
    pub limits: PackLimits,
    /// Printer role to printer.
    pub printers: BTreeMap<String, PrinterId>,
    /// The values are untrusted (every chunk is submitted with the flag set).
    pub untrusted_values: bool,
    /// Where the start comes from.
    pub origin: OriginKind,
    /// Findings that stop the run.
    pub blocking: Vec<PackBlocking>,
    /// Findings that do not.
    pub notices: Vec<PackNotice>,
    /// No blocking finding.
    pub startable: bool,
}

/// The limits a pack plan applied.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackLimits {
    /// The shared limits of one core job.
    pub batch: AppliedLimits,
    /// Entries in one run.
    pub max_entries: u64,
    /// Prints in one run.
    pub max_prints: u64,
    /// Chunks in one run.
    pub max_chunks: u32,
}

/// A page of entries.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// Entries to skip.
    pub offset: usize,
    /// Entries to return, at most 1,000.
    pub limit: usize,
}

impl Page {
    /// Most entries in one page.
    pub const MAX_LIMIT: usize = 1_000;

    /// A page.
    pub fn new(offset: usize, limit: usize) -> Self {
        Self { offset, limit }
    }
}
