//! Every numeric limit of the flow file format, as constants.
//!
//! The values are the contract of the file format; a test (`format_limits_match_spec`)
//! pins each one, so changing a limit is a deliberate act.

use std::ops::RangeInclusive;

/// Largest accepted flow file (and `flow.put` body), in bytes.
pub const MAX_FILE_BYTES: usize = 32 * 1024;
/// Deepest accepted JSON nesting (objects and arrays together).
pub const MAX_DEPTH: usize = 32;
/// Largest absolute integer in a file (2^53 - 1, the I-JSON safe range).
pub const MAX_SAFE_INT: i64 = (1 << 53) - 1;
/// Most issues a report carries; later ones are dropped.
pub const MAX_ISSUES: usize = 100;

/// Characters in `name`.
pub const NAME_CHARS: RangeInclusive<usize> = 1..=120;
/// Longest `description`, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 1000;
/// Accepted `revision` values.
pub const REVISION: RangeInclusive<i64> = 1..=1_000_000;
/// Steps in a flow.
pub const STEPS: RangeInclusive<usize> = 1..=50;
/// Variable declarations (`vars` and manual `inputs` each).
pub const MAX_VARS: usize = 64;
/// Longest string default of a variable, in characters.
pub const MAX_DEFAULT_CHARS: usize = 1024;
/// Declared connections.
pub const MAX_CONNECTIONS: usize = 16;
/// Declared printers.
pub const MAX_PRINTERS: usize = 8;
/// Declared templates.
pub const MAX_TEMPLATES: usize = 16;
/// Longest flow id, in characters.
pub const MAX_FLOW_ID: usize = 64;
/// Longest step id or alias, in characters.
pub const MAX_STEP_ID: usize = 40;
/// Longest connection kind, in characters.
pub const MAX_KIND: usize = 32;
/// Longest variable name, in characters.
pub const MAX_VAR_NAME: usize = 40;
/// `meta` keys.
pub const MAX_META_KEYS: usize = 16;
/// Longest `meta` value, in characters.
pub const MAX_META_VALUE_CHARS: usize = 256;

/// Characters in a webhook topic or poll resource.
pub const TOPIC_CHARS: RangeInclusive<usize> = 1..=120;
/// `reconcile_secs`.
pub const RECONCILE_SECS: RangeInclusive<i64> = 300..=86_400;
/// `poll.every_secs`.
pub const POLL_EVERY_SECS: RangeInclusive<i64> = 60..=86_400;
/// `schedule.every_secs`.
pub const SCHEDULE_EVERY_SECS: RangeInclusive<i64> = 60..=604_800;

/// `retry.max_attempts`.
pub const RETRY_ATTEMPTS: RangeInclusive<i64> = 1..=5;
/// `retry.initial_ms`.
pub const RETRY_INITIAL_MS: RangeInclusive<i64> = 100..=60_000;
/// `retry.factor_percent`.
pub const RETRY_FACTOR_PERCENT: RangeInclusive<i64> = 100..=1000;
/// `retry.max_ms`.
pub const RETRY_MAX_MS: RangeInclusive<i64> = 100..=600_000;
/// `timeout_ms`.
pub const TIMEOUT_MS: RangeInclusive<i64> = 1000..=120_000;
/// Longest step `name`, in characters.
pub const MAX_STEP_NAME_CHARS: usize = 120;

/// Deepest condition tree.
pub const MAX_CONDITION_DEPTH: usize = 8;
/// Most nodes in one condition tree.
pub const MAX_CONDITION_NODES: usize = 64;
/// Entries of an `all` or `any` list.
pub const MAX_CONDITION_LIST: usize = 16;
/// Scalars in an `in` operand.
pub const MAX_IN_LIST: usize = 64;
/// Longest string operand, in characters.
pub const MAX_OPERAND_CHARS: usize = 1024;

/// Most segments in a path, root included.
pub const MAX_PATH_SEGMENTS: usize = 12;
/// Longest path segment, in characters.
pub const MAX_SEGMENT_CHARS: usize = 64;
/// Longest literal after `??` in a placeholder, in characters.
pub const MAX_PLACEHOLDER_DEFAULT_CHARS: usize = 256;

/// `limits.max_prints_per_run`.
pub const MAX_PRINTS_PER_RUN: RangeInclusive<i64> = 1..=100;
/// `limits.max_prints_per_day`.
pub const MAX_PRINTS_PER_DAY: RangeInclusive<i64> = 1..=300;
/// `limits.run_timeout_secs`.
pub const RUN_TIMEOUT_SECS: RangeInclusive<i64> = 10..=3600;
/// `limits.max_runs_in_flight`.
pub const MAX_RUNS_IN_FLIGHT: RangeInclusive<i64> = 1..=4;
/// Paths in `history.keep` and in `history.redact`, each.
pub const MAX_HISTORY_PATHS: usize = 32;

/// Keys in the `data` object of `print_label`.
pub const MAX_DATA_KEYS: usize = 64;
/// `print_label.copies`.
pub const COPIES: RangeInclusive<i64> = 1..=100;
/// `run_batch.chunk`.
pub const CHUNK: RangeInclusive<i64> = 1..=1000;
/// Entries of `http_request.expect_status`.
pub const MAX_EXPECT_STATUS: usize = 8;
/// Longest `notify.message`, in bytes of UTF-8 (the name is historical; a longer text is
/// refused in the file, and a longer resolved text is cut by the executor).
pub const MAX_NOTIFY_CHARS: usize = 1024;
/// Largest single string inside `params`, in bytes.
pub const MAX_PARAM_STRING_BYTES: usize = 64 * 1024;
/// Largest `params` object after parsing, in canonical bytes.
pub const MAX_PARAMS_BYTES: usize = 128 * 1024;

// Host traits and in-memory stores of the host traits. These are additions of this crate; the
// design did not give numbers for them, so each is the smaller of the plausible values.

/// Shortest secret a [`crate::SecretValue`] may hold, in bytes. A shorter value could be
/// found by the run scrubber in unrelated text, or guessed (spec section 7.2).
pub const MIN_SECRET_BYTES: usize = 6;
/// Longest secret a [`crate::SecretValue`] may hold, in bytes.
pub const MAX_SECRET_BYTES: usize = 4096;
/// Longest secret reference name, in characters.
pub const MAX_SECRET_REF: usize = 64;
/// Largest event payload, counted by [`crate::ports::payload_fits`] (the inbound cap).
pub const MAX_EVENT_PAYLOAD_BYTES: usize = 1024 * 1024;
/// Longest dedupe key, business key or topic of an event, in bytes.
pub const MAX_EVENT_KEY_BYTES: usize = 256;
/// Most rows in one print request.
pub const MAX_PRINT_ROWS: usize = 10_000;
/// Most bytes (estimated) in the values of one print request.
pub const MAX_PRINT_REQUEST_BYTES: usize = 4 * 1024 * 1024;
/// Longest batch key: 1 to 128 characters of `[A-Za-z0-9._:-]` (section 6.4).
pub const MAX_BATCH_KEY: usize = 128;
/// Longest idempotency key (section 6.4).
pub const MAX_IDEM_KEY: usize = 40;
/// Largest step output or run variable set kept in a resume context, in bytes.
pub const MAX_CONTEXT_PART_BYTES: usize = 256 * 1024;
/// Largest copy of the trigger payload kept in a resume context, in bytes.
pub const MAX_CONTEXT_PAYLOAD_BYTES: usize = 1024 * 1024;
/// Largest history excerpt (payload or step output), in bytes (section 7.2).
pub const MAX_EXCERPT_BYTES: usize = 2048;
/// Longest actor label, in characters.
pub const MAX_ACTOR_LABEL: usize = 32;
/// Longest sleep a clock accepts; longer requests are shortened (7 days).
pub const MAX_SLEEP_SECS: u64 = 604_800;
/// Most rows a store call returns.
pub const MAX_LIST_ROWS: usize = 200;
/// Most unfinished runs `RunStore::unfinished` returns.
pub const MAX_UNFINISHED: usize = 10_000;
/// Most flows, runs and audit rows the in-memory stores hold before they refuse.
pub const MEMORY_MAX_FLOWS: usize = 256;
/// See [`MEMORY_MAX_FLOWS`].
pub const MEMORY_MAX_RUNS: usize = 10_000;
/// See [`MEMORY_MAX_FLOWS`].
pub const MEMORY_MAX_AUDIT: usize = 10_000;
/// See [`MEMORY_MAX_FLOWS`].
pub const MEMORY_MAX_LEDGER: usize = 100_000;
/// Most rows one `prune` call removes (spec section 7.3).
pub const MAX_PRUNE_ROWS: usize = 10_000;
/// Newest audit rows of a flow that `prune` never removes.
pub const KEEP_AUDIT_PER_FLOW: usize = 100;
