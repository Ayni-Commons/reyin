//! The limits of a batch.

/// Data rows in one batch (`Table::MAX_ROWS` of `reyin-data`).
pub const MAX_ROWS: u32 = 100_000;
/// Physical labels in one batch (`rows x copies`), not rows.
pub const MAX_LABELS: u64 = 1_000_000;
/// Physical labels in one core job: core's limit.
pub const MAX_LABELS_PER_CHUNK: u32 = 1_000;
/// Lowest and highest `copies`.
pub const MAX_COPIES: u32 = 1_000;
/// Default and highest `chunk_size`, in rows.
pub const DEFAULT_CHUNK_SIZE: u32 = 500;
/// Serialized records in one chunk, half of core's 8 MiB input limit.
pub const MAX_CHUNK_RECORD_BYTES: usize = 4 * 1024 * 1024;
/// Serialized records held for one batch; matches `Table::MAX_INPUT_BYTES`.
pub const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;
/// Chunks in flight: lowest, highest and default `window`.
pub const MAX_WINDOW: u8 = 4;
/// Highest number of rows shown in a preview sample.
pub const MAX_PREVIEW_ROWS: u16 = 1_000;
/// Chunks in flight in one run, over all printers (a pack run, LP-404).
pub const MAX_RUN_IN_FLIGHT: usize = 8;
