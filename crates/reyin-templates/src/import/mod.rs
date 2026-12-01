//! Deprecated tabular import: a thin shim that forwards to [`reyin_data`] (no second parser),
//! plus the legacy column mapping to merge [`crate::Record`]s.
//!
//! [`csv`] and [`xlsx`] read through `reyin_data::read` and convert the result to the legacy
//! string-only [`Table`]; every parser behaviour (limits, encodings, delimiter sniffing, per-row
//! errors, the strict XLSX reader) is the one of `reyin-data`. The module and its feature
//! `import-compat` are provisional and go away two minor releases after `reyin-data` ships
//! (the batch-data design); new code uses `reyin-data` directly.
//!
//! XLSX reading needs the non-default feature `xlsx` (which turns on `reyin-data/xlsx`); without
//! it [`xlsx`] fails with [`ImportError::UnsupportedFormat`]: a crafted
//! file could crash the old spreadsheet parser, so XLSX stays off until the strict reader is reviewed.
//!
//! The limit constants of [`Table`] (`MAX_ROWS`, `MAX_COLUMNS`, `MAX_CELL_BYTES`,
//! `MAX_INPUT_BYTES`) are informational only: the shim does not enforce them. The limits that
//! apply are those of `reyin-data` (`reyin_data::Limits`), which are configurable and clamped to
//! hard ceilings.

mod shim;

use serde::{Deserialize, Serialize};
use std::str::FromStr as _;

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive as _;

use crate::Record;
use crate::error::ImportError;

/// A parsed table: headers plus row-major string cells.
///
/// Every row has exactly `headers.len()` cells (shorter CSV rows are an error; XLSX
/// rows are padded with empty cells). Empty input yields an empty table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    /// Column headers (empty when the source has none).
    pub headers: Vec<String>,
    /// One entry per data row.
    pub rows: Vec<Vec<String>>,
}

impl Table {
    /// The index of a header by exact name.
    pub fn column(&self, name: &str) -> Option<usize> {
        self.headers.iter().position(|h| h == name)
    }

    /// Maximum number of data rows (informational: the shim does not enforce it; see the module docs).
    pub const MAX_ROWS: usize = 100_000;
    /// Maximum number of columns accepted by one import.
    pub const MAX_COLUMNS: usize = 512;
    /// Maximum size of one cell in bytes.
    pub const MAX_CELL_BYTES: usize = 65_536;
    /// Maximum input size accepted by `csv`/`xlsx` (bytes read from the reader).
    pub const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
}

/// Options for [`csv`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsvOptions {
    /// Column delimiter; `None` sniffs from the first lines (`;`, `\t` and `|` are
    /// recognized besides `,`).
    pub delimiter: Option<u8>,
    /// Whether the first row holds headers (default `true`). When `false`, all rows
    /// become data rows and [`Table::headers`] is empty (map columns by index).
    pub has_headers: bool,
    /// Input encoding; `None` detects from a BOM (UTF-8, UTF-16LE/BE) and falls back
    /// to UTF-8, then Windows-1252 (a Latin-1 superset). An explicit
    /// `CsvEncoding::Latin1` request keeps ISO-8859-1 semantics.
    pub encoding: Option<CsvEncoding>,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            delimiter: None,
            has_headers: true,
            encoding: None,
        }
    }
}

/// Text encoding of a CSV input.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CsvEncoding {
    /// UTF-8 (a leading BOM is stripped).
    Utf8,
    /// UTF-16 little-endian (BOM required).
    Utf16Le,
    /// UTF-16 big-endian (BOM required).
    Utf16Be,
    /// ISO-8859-1, mapped 1:1 to Unicode.
    Latin1,
}

/// Which column a binding reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColumnRef {
    /// By header name (requires the table to have headers).
    ByHeader(String),
    /// By 0-based column index.
    Index(usize),
}

/// How a cell is coerced into a JSON value.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CellKind {
    /// As a string (default).
    #[default]
    Text,
    /// Parsed as a number.
    Number,
    /// Parsed as a boolean (`true/false/1/0/yes/no/on/off`, case-insensitive).
    Boolean,
}

/// One column → record-key binding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnBinding {
    /// The record key (usually a template variable key).
    pub key: String,
    /// Which column to read.
    pub column: ColumnRef,
    /// How to coerce the cell.
    #[serde(default)]
    pub kind: CellKind,
}

/// How table columns map to record keys.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ColumnMapping {
    /// One binding per record key.
    pub columns: Vec<ColumnBinding>,
}

/// Parse CSV into a [`Table`] by forwarding to `reyin_data::read`.
///
/// Delimiter and encoding are detected unless given in `opts`. Malformed rows (ragged
/// quoting, uneven column counts) are errors with the row number. Limits are those of
/// `reyin-data`.
#[deprecated(since = "0.1.0", note = "moved to reyin-data: use `reyin_data::read`")]
pub fn csv(reader: impl std::io::Read, opts: CsvOptions) -> Result<Table, ImportError> {
    shim::csv(reader, opts)
}

/// Parse an XLSX worksheet into a [`Table`] by forwarding to the strict reader of `reyin-data`.
///
/// `sheet` names the worksheet; `None` reads the first visible one. Needs the non-default
/// feature `xlsx`; without it this always returns [`ImportError::UnsupportedFormat`]
/// (`E_UNSUPPORTED_FORMAT`) and no workbook code is linked: export the sheet as CSV.
#[deprecated(since = "0.1.0", note = "moved to reyin-data: use `reyin_data::read`")]
pub fn xlsx(
    reader: impl std::io::Read + std::io::Seek,
    sheet: Option<&str>,
) -> Result<Table, ImportError> {
    shim::xlsx(reader, sheet)
}

/// Map a table to one record per row, coercing cells per the mapping.
///
/// Empty cells become JSON `null` (a missing variable value: declaration defaults
/// apply during resolve). An unparseable number/boolean is an error naming the row
/// and key. Keys bound twice are an error.
pub fn map(table: &Table, mapping: &ColumnMapping) -> Result<Vec<Record>, ImportError> {
    let mut seen = std::collections::HashSet::new();
    let mut resolved: Vec<(usize, &str, CellKind)> = Vec::with_capacity(mapping.columns.len());
    for binding in &mapping.columns {
        if !seen.insert(binding.key.clone()) {
            return Err(ImportError::Mapping(format!(
                "key `{}` is bound twice",
                binding.key
            )));
        }
        let index = match &binding.column {
            ColumnRef::ByHeader(name) => table
                .column(name)
                .ok_or_else(|| ImportError::Mapping(format!("no column named `{name}`")))?,
            ColumnRef::Index(i) => {
                let width = if table.headers.is_empty() {
                    table.rows.first().map_or(0, |r| r.len())
                } else {
                    table.headers.len()
                };
                if *i >= width {
                    return Err(ImportError::Mapping(format!(
                        "column index {i} is out of range"
                    )));
                }
                *i
            }
        };
        resolved.push((index, binding.key.as_str(), binding.kind));
    }
    let mut out = Vec::with_capacity(table.rows.len());
    for (row_no, row) in table.rows.iter().enumerate() {
        let mut record = Record::new();
        for (index, key, kind) in &resolved {
            let cell = row.get(*index).map(String::as_str).unwrap_or("");
            let value = if cell.is_empty() {
                serde_json::Value::Null
            } else {
                match kind {
                    CellKind::Text => serde_json::Value::String(cell.to_string()),
                    CellKind::Number => {
                        let num = number_from_text(cell).ok_or_else(|| ImportError::Csv {
                            row: row_no as u64 + 1,
                            message: format!("`{key}` is not a number"),
                        })?;
                        serde_json::Value::Number(num)
                    }
                    CellKind::Boolean => match cell.trim().to_ascii_lowercase().as_str() {
                        "true" | "1" | "yes" | "on" => serde_json::Value::Bool(true),
                        "false" | "0" | "no" | "off" => serde_json::Value::Bool(false),
                        _ => {
                            return Err(ImportError::Csv {
                                row: row_no as u64 + 1,
                                message: format!("`{key}` is not a boolean"),
                            });
                        }
                    },
                }
            };
            record.insert((*key).to_string(), value);
        }
        out.push(record);
    }
    Ok(out)
}

/// Parse a mapped number cell, accepting locale separators but keeping exact
/// integer values (the JSON number is i64/u64 whenever the text is an integer, so
/// values beyond 2^53 are not rounded through f64).
fn number_from_text(text: &str) -> Option<serde_json::Number> {
    let normalized = normalize_number_text(text)?;
    if let Ok(i) = normalized.parse::<i64>() {
        return Some(serde_json::Number::from(i));
    }
    if let Ok(u) = normalized.parse::<u64>() {
        return Some(serde_json::Number::from(u));
    }
    let decimal =
        match Decimal::from_str(&normalized).or_else(|_| Decimal::from_scientific(&normalized)) {
            Ok(decimal) => decimal,
            Err(_) => {
                // Magnitudes outside Decimal's range (1e29, 1e-29) keep working
                // through f64, as templates' number conversion already does.
                let value = normalized.parse::<f64>().ok()?;
                return if value.is_finite() {
                    serde_json::Number::from_f64(value)
                } else {
                    None
                };
            }
        };
    if decimal.fract().is_zero() {
        if let Some(i) = decimal.to_i64() {
            return Some(serde_json::Number::from(i));
        }
        if let Some(u) = decimal.to_u64() {
            return Some(serde_json::Number::from(u));
        }
        // An integral value outside i64/u64 cannot be stored exactly; do not
        // silently round it through f64.
        return None;
    }
    let value = decimal.to_f64()?;
    if value.is_finite() {
        serde_json::Number::from_f64(value)
    } else {
        None
    }
}

/// A grouping form's leading group: 1-3 digits, never zero-led (a zero-led
/// integer with three trailing digits is a decimal, not a thousands group).
fn valid_leading_group(group: &str) -> bool {
    !group.is_empty()
        && group.len() <= 3
        && group.bytes().all(|b| b.is_ascii_digit())
        && !group.starts_with('0')
}

/// Whether the groups form a well-formed grouping: a valid leading group and
/// three-digit non-leading groups.
fn valid_grouping(groups: &[&str]) -> bool {
    groups
        .first()
        .is_some_and(|leading| valid_leading_group(leading))
        && groups[1..]
            .iter()
            .all(|group| group.len() == 3 && group.bytes().all(|b| b.is_ascii_digit()))
}

/// Normalize a numeric cell with locale separators:
///
/// - both separators present: the last one is the decimal mark, the other groups
///   (1.234,56 and 1,234.56 both become 1234.56);
/// - one comma with three digits after a 1-3 digit integer is grouping
///   (1,234 becomes 1234), any other single comma is a decimal mark (1,5 -> 1.5);
/// - repeated separators are grouping (1,234,567 or 1.234.567);
/// - plain integers, decimals and scientific notation pass through.
fn normalize_number_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let dots = trimmed.matches('.').count();
    let commas = trimmed.matches(',').count();
    let normalized = if dots > 0 && commas > 0 {
        // The last separator is the decimal mark; the other one groups, and its
        // groups must be three digits (malformed grouping is rejected).
        let last_dot = trimmed.rfind('.').unwrap_or(0);
        let last_comma = trimmed.rfind(',').unwrap_or(0);
        let (decimal, grouping) = if last_dot > last_comma {
            ('.', ',')
        } else {
            (',', '.')
        };
        let (integer, fraction) = trimmed.split_at(trimmed.rfind(decimal).unwrap_or(0));
        let fraction = &fraction[1..];
        if fraction.is_empty()
            || !fraction.bytes().all(|b| b.is_ascii_digit())
            || integer.contains(decimal)
        {
            return None;
        }
        let (sign, digits) = if let Some(rest) = integer.strip_prefix('+') {
            ("+", rest)
        } else if let Some(rest) = integer.strip_prefix('-') {
            ("-", rest)
        } else {
            ("", integer)
        };
        let groups: Vec<&str> = digits.split(grouping).collect();
        if !valid_grouping(&groups) {
            return None;
        }
        format!("{sign}{}.{fraction}", groups.join(""))
    } else if commas > 0 {
        let parts: Vec<&str> = trimmed.split(',').collect();
        if parts.len() > 2 {
            if !valid_grouping(&parts) {
                return None;
            }
            trimmed.replace(',', "")
        } else {
            let integer = parts[0].trim_start_matches(['+', '-']);
            let fraction = parts[1];
            let grouped = fraction.len() == 3
                && fraction.bytes().all(|b| b.is_ascii_digit())
                && valid_leading_group(integer);
            if grouped {
                trimmed.replace(',', "")
            } else {
                trimmed.replace(',', ".")
            }
        }
    } else if dots > 1 {
        let parts: Vec<&str> = trimmed.split('.').collect();
        if !valid_grouping(&parts) {
            return None;
        }
        trimmed.replace('.', "")
    } else {
        trimmed.to_string()
    };
    Some(normalized)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn map_coerces_and_keeps_order() {
        let table = Table {
            headers: vec!["sku".into(), "price".into(), "stock".into()],
            rows: vec![vec!["A-1".into(), "12.5".into(), "yes".into()]],
        };
        let mapping = ColumnMapping {
            columns: vec![
                ColumnBinding {
                    key: "sku".into(),
                    column: ColumnRef::ByHeader("sku".into()),
                    kind: CellKind::Text,
                },
                ColumnBinding {
                    key: "price".into(),
                    column: ColumnRef::Index(1),
                    kind: CellKind::Number,
                },
                ColumnBinding {
                    key: "in_stock".into(),
                    column: ColumnRef::ByHeader("stock".into()),
                    kind: CellKind::Boolean,
                },
            ],
        };
        let records = map(&table, &mapping).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["sku"], "A-1");
        assert_eq!(records[0]["price"], 12.5);
        assert_eq!(records[0]["in_stock"], true);
    }

    #[test]
    fn map_empty_cell_is_null() {
        let table = Table {
            headers: vec!["a".into()],
            rows: vec![vec![String::new()]],
        };
        let mapping = ColumnMapping {
            columns: vec![ColumnBinding {
                key: "a".into(),
                column: ColumnRef::Index(0),
                kind: CellKind::Text,
            }],
        };
        let records = map(&table, &mapping).unwrap();
        assert_eq!(records[0]["a"], serde_json::Value::Null);
    }

    #[test]
    fn map_accepts_locale_decimal_separators() {
        let cases = [
            ("1,5", 1.5),
            ("1.234,56", 1234.56),
            ("1,234.56", 1234.56),
            ("1,234", 1234.0),
            ("1,234,567", 1234567.0),
            ("1.234.567", 1234567.0),
            ("12,34", 12.34),
            ("1.234.567,89", 1234567.89),
            ("1,234,567.89", 1234567.89),
            ("0,123", 0.123),
            ("-0,125", -0.125),
            ("1.234", 1.234),
            ("1,5e3", 1500.0),
            ("1e29", 1e29),
            ("1e-29", 1e-29),
        ];
        for (cell, expected) in cases {
            let table = Table {
                headers: vec!["n".into()],
                rows: vec![vec![cell.into()]],
            };
            let mapping = ColumnMapping {
                columns: vec![ColumnBinding {
                    key: "n".into(),
                    column: ColumnRef::Index(0),
                    kind: CellKind::Number,
                }],
            };
            let records = map(&table, &mapping).unwrap();
            assert_eq!(
                records[0]["n"].as_f64(),
                Some(expected),
                "normalizing {cell:?}"
            );
        }
        for bad in [
            "12,34,56",
            "1.2.3",
            "1,2,3",
            "1,2,3.4",
            "1.2,3",
            "12,34.56",
            "1234,567.89",
            ",123,456",
            ".123.456",
            "18446744073709551617",
        ] {
            let table = Table {
                headers: vec!["n".into()],
                rows: vec![vec![bad.into()]],
            };
            let mapping = ColumnMapping {
                columns: vec![ColumnBinding {
                    key: "n".into(),
                    column: ColumnRef::Index(0),
                    kind: CellKind::Number,
                }],
            };
            assert!(map(&table, &mapping).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn map_numbers_keeps_large_integers_exact() {
        let cases: [(&str, Option<i64>, Option<u64>); 3] = [
            (
                "9007199254740993",
                Some(9007199254740993),
                Some(9007199254740993),
            ),
            ("-9223372036854775808", Some(i64::MIN), None),
            ("18446744073709551615", None, Some(u64::MAX)),
        ];
        for (cell, int, uint) in cases {
            let table = Table {
                headers: vec!["n".into()],
                rows: vec![vec![cell.into()]],
            };
            let mapping = ColumnMapping {
                columns: vec![ColumnBinding {
                    key: "n".into(),
                    column: ColumnRef::Index(0),
                    kind: CellKind::Number,
                }],
            };
            let records = map(&table, &mapping).unwrap();
            assert_eq!(records[0]["n"].as_i64(), int, "i64 {cell}");
            assert_eq!(records[0]["n"].as_u64(), uint, "u64 {cell}");
        }
        // Scientific notation still works and stays exact when integral.
        let table = Table {
            headers: vec!["n".into()],
            rows: vec![vec!["1e3".into()]],
        };
        let mapping = ColumnMapping {
            columns: vec![ColumnBinding {
                key: "n".into(),
                column: ColumnRef::Index(0),
                kind: CellKind::Number,
            }],
        };
        assert_eq!(map(&table, &mapping).unwrap()[0]["n"], 1000);
    }

    #[test]
    fn map_high_precision_decimals_are_documented_as_f64() {
        // Beyond ~17 significant digits the JSON number is an f64: the value is
        // a finite number, not an exact decimal string.
        let table = Table {
            headers: vec!["n".into()],
            rows: vec![vec!["12345678901234567890.5".into()]],
        };
        let mapping = ColumnMapping {
            columns: vec![ColumnBinding {
                key: "n".into(),
                column: ColumnRef::Index(0),
                kind: CellKind::Number,
            }],
        };
        let records = map(&table, &mapping).unwrap();
        let value = records[0]["n"].as_f64().expect("finite number");
        assert!(value.is_finite() && value > 1.2e19, "{value}");
    }

    #[test]
    fn map_rejects_bad_values_with_row() {
        let table = Table {
            headers: vec!["price".into()],
            rows: vec![vec!["abc".into()]],
        };
        let mapping = ColumnMapping {
            columns: vec![ColumnBinding {
                key: "price".into(),
                column: ColumnRef::Index(0),
                kind: CellKind::Number,
            }],
        };
        let err = map(&table, &mapping).unwrap_err();
        assert!(matches!(err, ImportError::Csv { row: 1, .. }), "{err}");
    }

    #[test]
    fn map_rejects_duplicate_keys_and_bad_columns() {
        let table = Table {
            headers: vec!["a".into()],
            rows: vec![],
        };
        let dup = ColumnMapping {
            columns: vec![
                ColumnBinding {
                    key: "x".into(),
                    column: ColumnRef::Index(0),
                    kind: CellKind::Text,
                },
                ColumnBinding {
                    key: "x".into(),
                    column: ColumnRef::Index(0),
                    kind: CellKind::Text,
                },
            ],
        };
        assert!(map(&table, &dup).is_err());
        let missing = ColumnMapping {
            columns: vec![ColumnBinding {
                key: "x".into(),
                column: ColumnRef::ByHeader("nope".into()),
                kind: CellKind::Text,
            }],
        };
        assert!(map(&table, &missing).is_err());
        let oob = ColumnMapping {
            columns: vec![ColumnBinding {
                key: "x".into(),
                column: ColumnRef::Index(9),
                kind: CellKind::Text,
            }],
        };
        assert!(map(&table, &oob).is_err());
    }
}
