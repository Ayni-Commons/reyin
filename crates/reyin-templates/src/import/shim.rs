//! The forwarding layer of the deprecated import: options and results are converted, every
//! parser decision is `reyin-data`'s (see the module documentation).

use reyin_data::{
    DataError, EncodingLabel, Format, HeaderMode, LimitKind, RaggedMode, ReadOptions, Severity,
    Source, codes,
};

use super::{CsvEncoding, CsvOptions, Table};
use crate::error::ImportError;

pub(super) fn csv(reader: impl std::io::Read, opts: CsvOptions) -> Result<Table, ImportError> {
    let mut read = ReadOptions::for_format(Format::Csv);
    read.delimiter = opts.delimiter;
    read.header = if opts.has_headers {
        HeaderMode::Present
    } else {
        HeaderMode::Absent
    };
    read.ragged = RaggedMode::Error;
    read.encoding = opts.encoding.map(|e| {
        EncodingLabel(
            match e {
                CsvEncoding::Utf8 => "utf-8",
                CsvEncoding::Utf16Le => "utf-16le",
                CsvEncoding::Utf16Be => "utf-16be",
                CsvEncoding::Latin1 => "iso-8859-1",
            }
            .to_owned(),
        )
    });
    let table = reyin_data::read(Source::reader(reader), &read)?;
    legacy_table(table)
}

pub(super) fn xlsx(
    reader: impl std::io::Read + std::io::Seek,
    sheet: Option<&str>,
) -> Result<Table, ImportError> {
    if cfg!(not(feature = "xlsx")) {
        // No workbook code is linked in this build ; fail before reading a byte.
        return Err(ImportError::UnsupportedFormat(
            "XLSX import is disabled in this build; export the sheet as CSV".to_owned(),
        ));
    }
    let mut read = ReadOptions::for_format(Format::Xlsx);
    read.sheet = sheet.map(str::to_owned);
    let table = reyin_data::read(Source::reader(reader), &read).map_err(|e| match e {
        DataError::Format { code, .. } if code == codes::SHEET_NOT_FOUND => {
            ImportError::SheetNotFound(sheet.unwrap_or_default().to_owned())
        }
        DataError::Format { code, .. }
            if code.starts_with("E-XLSX") || code == codes::WORKBOOK_INVALID =>
        {
            ImportError::Workbook(e.to_string())
        }
        other => ImportError::from(other),
    })?;
    legacy_table(table)
}

/// Convert to the legacy string-only table. A row carrying an error is a failure of the whole
/// import, as the old reader failed on a ragged row.
fn legacy_table(table: reyin_data::Table) -> Result<Table, ImportError> {
    let mut rows = Vec::with_capacity(table.rows.len());
    for row in table.rows {
        if let Some(issue) = row.issues.iter().find(|i| i.severity == Severity::Error) {
            return Err(ImportError::Csv {
                row: row.origin.row_no(),
                message: issue.code.clone(),
            });
        }
        rows.push(row.cells.into_iter().map(|c| c.text).collect());
    }
    Ok(Table {
        headers: table.headers,
        rows,
    })
}

impl From<DataError> for ImportError {
    fn from(e: DataError) -> Self {
        match e {
            DataError::Io(message) => ImportError::Io(message),
            DataError::Unsupported { .. } => ImportError::UnsupportedFormat(e.to_string()),
            DataError::TooLarge { what, limit, .. } => ImportError::TooLarge {
                what: limit_name(what),
                limit: usize::try_from(limit).unwrap_or(usize::MAX),
            },
            DataError::Format {
                row_no: Some(row), ..
            } => ImportError::Csv {
                row,
                message: e.to_string(),
            },
            other => ImportError::Data(other.to_string()),
        }
    }
}

fn limit_name(kind: LimitKind) -> &'static str {
    match kind {
        LimitKind::Input => "input",
        LimitKind::Rows => "rows",
        LimitKind::Columns => "columns",
        LimitKind::Cell => "cell",
        _ => kind.code(),
    }
}
