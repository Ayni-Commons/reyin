//! The `read` entry point.

use crate::detect::is_binary_container;
use crate::error::{DataError, codes};
use crate::options::ReadOptions;
use crate::source::{self, Source};
use crate::table::{Format, SourceInfo, Table};

fn unsupported(format: Format) -> DataError {
    DataError::Unsupported {
        what: format.as_str().to_owned(),
    }
}

/// Read a table from `source` (C1 section 2.2).
///
/// The format comes from [`ReadOptions::format`]; `read` never guesses (C1-003,
/// `E-FORMAT-REQUIRED`) and a zip or legacy container given as a text format is
/// `E-FORMAT-MISMATCH` (F1-005). Limits are enforced while reading, the
/// [`Budget`](crate::Budget) is checked every 64 KiB of input and every 4,096 cells or blank lines, and a
/// failure returns no partial table. Row-level problems are on the rows.
///
/// ```
/// # #[cfg(feature = "csv")]
/// # {
/// use reyin_data::{Format, ReadOptions, Source, read};
/// let opts = ReadOptions::for_format(Format::Csv);
/// let table = read(Source::Bytes(b"sku;qty\nA-1;4\n"), &opts)?;
/// assert_eq!(table.headers, ["sku", "qty"]);
/// assert_eq!(table.rows[0].cells[1].text, "4");
/// # }
/// # Ok::<(), reyin_data::DataError>(())
/// ```
///
/// # Errors
/// A [`DataError`]; `E-FORMAT-REQUIRED` without a format, `E-UNSUPPORTED` for
/// formats whose reader is not compiled in or not yet implemented.
pub fn read(source: Source<'_>, opts: &ReadOptions) -> Result<Table, DataError> {
    let format = opts.format.ok_or_else(|| {
        DataError::format(
            codes::FORMAT_REQUIRED,
            "read needs an explicit format",
            None,
            None,
        )
    })?;
    match format {
        Format::Csv | Format::Tsv if !cfg!(feature = "csv") => return Err(unsupported(format)),
        Format::Json | Format::Ndjson if !cfg!(feature = "json") => {
            return Err(unsupported(format));
        }
        Format::Xlsx if !cfg!(feature = "xlsx") => return Err(unsupported(format)),
        Format::Ods => return Err(unsupported(format)),
        _ => {}
    }
    let limits = opts.limits.clamped();
    let clock = opts.budget.start();
    let input = source::load(source, format, &limits, &clock)?;
    #[cfg(feature = "xlsx")]
    if format == Format::Xlsx {
        let mut info = SourceInfo::new(format);
        info.byte_len = input.bytes.len() as u64;
        info.sha256 = input.sha256.clone();
        info.name = opts.name.clone();
        return crate::xlsx::read(&input.bytes, opts, limits, info, &clock);
    }
    if is_binary_container(&input.bytes) {
        return Err(DataError::format(
            codes::FORMAT_MISMATCH,
            "the bytes are an archive or legacy container, not text",
            None,
            None,
        ));
    }
    let mut info = SourceInfo::new(format);
    info.byte_len = input.bytes.len() as u64;
    info.sha256 = input.sha256.clone();
    info.name = opts.name.clone();
    info.sheet = opts.sheet.clone();
    read_text(format, &input.bytes, opts, limits, info, &clock)
}

#[cfg(any(feature = "csv", feature = "json"))]
fn read_text(
    format: Format,
    bytes: &[u8],
    opts: &ReadOptions,
    limits: crate::Limits,
    mut info: SourceInfo,
    clock: &crate::BudgetClock,
) -> Result<Table, DataError> {
    match format {
        #[cfg(feature = "csv")]
        Format::Csv | Format::Tsv => {
            let decoded = crate::encoding::decode_text(bytes, opts.encoding.as_ref())?;
            info.encoding = Some(decoded.label.clone());
            crate::delimited::read(
                &decoded.text,
                format,
                opts,
                limits,
                info,
                decoded.warnings,
                clock,
            )
        }
        #[cfg(feature = "json")]
        Format::Json | Format::Ndjson => {
            let text = crate::encoding::decode_utf8_only(bytes, opts.encoding.as_ref())?;
            info.encoding = Some(crate::table::EncodingLabel("utf-8".into()));
            if format == Format::Json {
                crate::json::read_json(text, limits, info, clock)
            } else {
                crate::json::read_ndjson(text, limits, info, clock)
            }
        }
        _ => Err(unsupported(format)),
    }
}

#[cfg(not(any(feature = "csv", feature = "json")))]
fn read_text(
    format: Format,
    _bytes: &[u8],
    _opts: &ReadOptions,
    _limits: crate::Limits,
    _info: SourceInfo,
    _clock: &crate::BudgetClock,
) -> Result<Table, DataError> {
    Err(unsupported(format))
}
