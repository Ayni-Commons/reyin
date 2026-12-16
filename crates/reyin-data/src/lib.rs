//! Tabular data for Reyin batch printing: the table model, limits, errors and
//! the CSV, TSV, JSON and NDJSON readers.
//!
//! This is layer 1 (data) of batch automation.
//!
//! * [`read`] turns bytes into a [`Table`]: strict, bounded and panic free on
//!   hostile input. The format is always explicit ([`ReadOptions::format`]);
//!   [`detect`] only suggests one. Encodings are detected and decoded by
//!   `encoding_rs`, the delimiter is sniffed, headers default to present
//!   (RR-08), and row-level problems stay on the row.
//! * [`Table`], [`Row`], [`Cell`] and [`RowOrigin`] describe a parsed source.
//!   The persisted row identity is [`RowOrigin::row_no`] (1-based, counted
//!   before any filtering, blank rows included); the `line` field is for
//!   display only (RR-01).
//! * [`Limits`] holds the registry defaults and hard ceilings; [`Budget`]
//!   bounds wall time and carries a [`CancelToken`].
//! * [`DataError`] carries stable code strings and converts into
//!   [`reyin_model::Error`].
//!
//! * [`Table::profile`] infers a type per column (950 milli threshold,
//!   deterministic sampling) and reports per-locale fit; [`parse_cell`] and
//!   [`type_column`] turn text into canonical [`Typed`] values for a declared
//!   [`LocaleTag`], with per-cell [`CellIssue`]s carrying `row_no`. An absent
//!   locale means "none declared": locale-dependent text fails the column once
//!   with `E-LOCALE-REQUIRED` (RR-08). The explicit `auto` locale guesses
//!   numbers with `W-NUM-AMBIGUOUS` and never guesses an ambiguous date.
//!   **The locale table is provisional until V-F1-1 cites CLDR** (see
//!   `locale.rs`).
//!
//! * [`propose`] matches columns to a template's variables by exact,
//!   alias, normalised, compact and synonym name stages (en and pt-BR) and by
//!   type conformance; [`apply_overrides`] applies manual edits that always
//!   win. Nothing is applied by itself and no locale is ever guessed. The
//!   fuzzy stage and the es, de and fr synonyms are deferred (RR-30).
//!
//! * [`MappingPreset`] is the saved-mapping document: [`MappingPreset::parse`]
//!   is strict and bounded (semi-trusted input: no duplicate keys, unknown
//!   fields rejected, 256 KiB, nesting 8, every string checked), `to_bytes`
//!   writes the canonical form, and [`MappingPreset::migrate`] reads the
//!   version 0 bare array. [`PresetStore`] has an in-memory
//!   ([`MemoryPresetStore`]) and a file implementation (`FsPresetStore`,
//!   feature `fs`, on by default: atomic saves, owner-only permissions, no
//!   symbolic links, ids that cannot be paths); [`import_preset`] never
//!   overwrites an id unasked. [`rank_templates`] scores templates against a
//!   file with the numbers of F2 section 6.
//!
//! * [`validate`] checks every row against a mapping and the variable
//!   declarations and returns a [`DataReport`] (per-record issues with the
//!   `row_no` of the file, never cell text); [`map`] is the same engine plus
//!   the records for `reyin-templates` ([`MappedRecords`]: valid rows in
//!   order, skipped rows with their issues, `contains_secrets`, the source and
//!   header decision, a mapping digest). Values from a data file are untrusted
//!   by default ([`ValidateOptions::untrusted`]): text values obey a length
//!   bound and one character policy (controls, bidirectional controls and the
//!   binding's [`Charset`]; [`is_hidden_char`] is the strict shared form of
//!   the first two classes), image cells must name a known asset, and the
//!   output is marked [`MappedRecords::untrusted_values`]. Nothing is
//!   neutralised here; the drivers escape, this crate only rejects and flags.
//!
//! The XLSX reader (feature `xlsx`; off by default everywhere until
//! F1-049 is met) is our own strict reader on `zip` and `quick-xml`: one XML
//! module, one allowlist, cached values only, hard limits checked before
//! allocation. The ODS reader comes later: `read` returns
//! `E-UNSUPPORTED` for ODS today and for XLSX when the feature is off.
//!
//! ```
//! # #[cfg(feature = "csv")]
//! # {
//! use reyin_data::{Format, ReadOptions, Source, read};
//!
//! let opts = ReadOptions::for_format(Format::Csv);
//! let table = read(Source::Bytes(b"name;qty\nWidget;4\n"), &opts)?;
//! assert_eq!(table.headers, ["name", "qty"]);
//! assert_eq!(table.rows[0].origin.row_no(), 1);
//! # }
//! # Ok::<(), reyin_data::DataError>(())
//! ```
//!
//! Building a table by hand (tests and other readers):
//!
//! ```
//! use reyin_data::{Format, Limits, SourceInfo, TableBuilder};
//!
//! let limits = Limits::builder().max_rows(10).build();
//! let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), limits);
//! b.headers(["name", "qty"])?;
//! b.push_text_row(3, ["Widget", "4"])?; // physical line 3
//! let table = b.finish();
//! assert_eq!(table.rows[0].origin.row_no(), 1);
//! assert_eq!(table.column("qty"), Some(1));
//! # Ok::<(), reyin_data::DataError>(())
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod budget;
mod charclass;
mod charpolicy;
#[cfg(any(feature = "csv", feature = "json", feature = "xlsx"))]
mod chars;
mod convert;
#[cfg(feature = "csv")]
mod delimited;
mod detect;
#[cfg(any(feature = "csv", feature = "json"))]
mod encoding;
mod error;
mod fit;
#[cfg(feature = "fs")]
mod fs_store;
#[cfg(any(feature = "csv", feature = "xlsx"))]
mod header;
#[cfg(feature = "json")]
mod json;
mod limits;
mod locale;
mod mapping;
mod normalize;
mod number;
mod options;
#[cfg(feature = "pack")]
pub mod pack;
mod preset;
mod preset_json;
mod profile;
mod propose;
mod rank;
mod read;
mod report;
mod score;
mod source;
mod store;
mod synonyms;
mod table;
mod temporal;
mod typing;
mod validate;
#[cfg(feature = "xlsx")]
mod xlsx;

pub use budget::{Budget, BudgetClock, CancelToken};
pub use charpolicy::is_hidden_char;
pub use detect::{DETECT_BYTES, Detection, detect};
pub use error::{DataError, MappingError, PresetError, codes};
#[cfg(feature = "fs")]
pub use fs_store::FsPresetStore;
pub use limits::{Limits, LimitsBuilder};
pub use locale::{DEFAULT_LOCALES, LocaleTag};
pub use mapping::{
    CellKind, Charset, ColumnBinding, ColumnMapping, ColumnRef, ColumnResolver, MAX_EDITS,
    MapWarning, MappingEdit, MappingPreset, Overridden, ResolveStage, Resolved, Signature,
    TemplateRef, apply_overrides, variables_digest,
};
pub use normalize::{
    MAX_INPUT_CHARS, MAX_SPACED_CHARS, Normalized, compact_form, fingerprint, spaced_form,
};
pub use options::{RaggedMode, ReadOptions};
pub use preset::{
    CURRENT_VERSION, Delimiter, FILE_SUFFIX, FORMAT_NAME, HiddenRows, MAX_ALIASES, MAX_BINDINGS,
    MAX_COLUMN_INDEX, MAX_IGNORE, MAX_PRESET_BYTES, MAX_STRINGS, MigrateCtx, SourceOptions,
};
pub use profile::{
    ColumnFlags, ColumnProfile, InferOptions, InferredType, LocaleFit, SAMPLE_MASK, TYPE_THRESHOLD,
    TableProfile,
};
pub use propose::{
    AMBIGUITY_MARGIN, ColumnMatch, MAX_PRESETS, MAX_VARIABLES, PRESELECT_MARGIN, Proposal,
    ProposalTarget, ProposeOptions, RunnerUp, UnmappedColumn, UnresolvedBinding, Warning, propose,
};
pub use rank::{MAX_CANDIDATES, TemplateCandidate, TemplateMatch, rank_templates};
pub use read::read;
pub use report::{
    ColumnFinding, DataReport, Issue, REPORT_VERSION, RecordReport, RecordStatus, UnboundColumn,
};
pub use score::{Band, MatchBand, NameScore, Reason, final_score, name_score};
pub use source::{ReadSeek, Source};
pub use store::{
    ImportOptions, MAX_STORE_ENTRIES, MemoryPresetStore, PresetId, PresetStore, PresetSummary,
    import_preset,
};
pub use synonyms::{synonym_group, synonym_table_version};
pub use table::{
    Cell, Column, Diagnostic, EncodingLabel, Format, HeaderDecision, HeaderMode, HeaderReason,
    LimitKind, Row, RowOrigin, Severity, SourceInfo, SourceKind, Table, TableBuilder, clip_text,
};
pub use typing::{
    CellIssue, LocaleRequired, Parsed, TypeTarget, Typed, TypedColumn, TypingError, TypingOptions,
    json_text_cell, parse_cell, type_column,
};
pub use validate::{
    AssetIndex, DEFAULT_UNTRUSTED_MAX_LEN, DUPLICATE_CHECK_MAX_ROWS, FitHint,
    MAX_ISSUES_PER_RECORD_CEILING, MAX_ISSUES_TOTAL_CEILING, MappedRecords, OUTLIER_MIN_CHARS,
    Record, UNTRUSTED_MAX_LEN_CEILING, ValidateOptions, map, validate,
};
