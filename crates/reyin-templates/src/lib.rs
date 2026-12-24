//! Templates, variables and data merge for Reyin.
//!
//! A template is a [`reyin_model::label::LabelDocument`] with `variables` plus `{{…}}` placeholders in text
//! fields. This crate checks templates, builds form schemas for UIs, and merges records
//! (rows of data) into [`ResolvedLabel`]s ready for `reyin-render`. Resolution is a pure
//! function of (template, records, context): the same inputs always produce identical
//! labels, so jobs can be reprinted deterministically from a journal.
//!
//! The expression language is defined in `docs/standards/reyin-file-formats.md`:
//! `{{name}}`, `{{upper name}}`, `{{#if fragile}}…{{/if}}`, with the functions
//! `upper`, `lower`, `trim`, `pad`, `date`, `concat`, `default`, `number` and
//! `truncate`. Evaluation has no I/O, no loops and hard limits (64 KiB of output per
//! field, block nesting ≤ 8, 10 000 steps per field).
//!
//! Secret variables are substituted like text but never appear in errors, logs or
//! `Debug` output; labels that contain them are flagged so `reyin-core` can keep
//! them out of journals and spools.
//!
//! Raw printer-command elements ([`reyin_model::label::Element::RawPassthrough`]) are never
//! template-expanded: a `{{` placeholder inside one is refused
//! ([`TemplateError::RawElementVariables`]), because a value merged into printer commands
//! could inject commands. When [`RenderContext::untrusted_values`] is set (data files,
//! webhooks and other external sources), any raw element is refused outright
//! ([`TemplateError::RawElementUntrusted`]). Raw data without placeholders passes through
//! verbatim in the default, trusted mode.
//!
//! ```
//! use reyin_model::label::LabelDocument;
//! use reyin_templates::{Engine, RenderContext, Record};
//!
//! // A template with one text element and one variable (usually loaded from a
//! // `.rytemplate` file or the built-in catalog).
//! let json = include_str!("../templates/samples/hello.json");
//! let tpl: LabelDocument = serde_json::from_str(json).map_err(|e| {
//!     reyin_templates::TemplateError::InvalidDocument(format!("{e}"))
//! })?;
//!
//! let engine = Engine::new();
//! assert!(engine.check(&tpl).is_empty());
//!
//! let mut ctx = RenderContext::fixed();
//! let mut records: Vec<Record> = Vec::new();
//! records.push(serde_json::json!({"name": "Reyin"}).as_object().unwrap().clone());
//!
//! let outcome = engine.resolve(&tpl, &records, &mut ctx)?;
//! assert_eq!(outcome.labels.len(), 1);
//! assert_eq!(
//!     outcome.labels[0].text_of("greeting").as_deref(),
//!     Some("Hello, Reyin!")
//! );
//! # Ok::<(), reyin_templates::TemplateError>(())
//! ```
#![forbid(unsafe_code)]

pub mod builtin;
mod context;
pub mod demo;
mod engine;
mod error;
mod expr;
mod form;
#[cfg(feature = "import-compat")]
pub mod import;
mod issue;
mod resolve;
mod value;

pub use builtin::TemplateInfo;
pub use context::{CounterBlock, CounterSource, RenderContext, local_timezone, utc_timezone};
pub use engine::Engine;
#[cfg(feature = "import-compat")]
pub use error::ImportError;
pub use error::TemplateError;
pub use form::{FormField, FormKind, FormSchema};
pub use issue::{Severity, TemplateIssue};
pub use resolve::{
    FieldKind, RecordOutcome, RecordsOutcome, ResolveOutcome, ResolvedLabel, TemplateField,
    document_fields, is_date_value,
};
pub use time_tz::Tz;

#[cfg(feature = "import-compat")]
pub use import::{
    CellKind, ColumnBinding, ColumnMapping, ColumnRef, CsvEncoding, CsvOptions, Table,
};

/// One record of merge data: variable key → JSON value.
///
/// Usually one record per label; `reyin-core` handles copies. Extra keys that are not
/// declared variables are ignored.
pub type Record = serde_json::Map<String, serde_json::Value>;

/// Re-export of the ICU locale type used by [`RenderContext`].
pub use icu_locale_core::Locale;
