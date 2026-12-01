//! The stored form of a batch: what the journal's records file holds, and the mappings
//! between the batch layer's states and the journal's text states (feature `core`).
//!
//! The records file is the one place record values live (the journal tables hold none). It
//! is JSON lines, one object per ready row:
//! `{"row": <row_no>, "copies": <labels of the row>, "values": {<variable>: <value>}}`.
//! Only the values of variables the template declares are written (CORE-11): a payload, a
//! header or an unmapped field that reached the records is dropped here, never stored.

use std::collections::BTreeMap;

use reyin_core::batch_log::{BatchRowRecord, RowState as CoreRow};
use reyin_data::Record;
use reyin_model::ErrorCode;
use reyin_model::label::LabelDocument;
use serde::{Deserialize, Serialize};

use crate::limits::MAX_COPIES;
use crate::{BatchError, BatchPauseReason, BatchState, RowState, SkipReason};

/// One line of the records file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredRow {
    pub(crate) row: u32,
    pub(crate) copies: u32,
    pub(crate) values: Record,
}

/// The records of a batch, by row number, as the runner host needs them.
#[derive(Clone)]
pub(crate) struct StoredRecords {
    rows: BTreeMap<u32, (u32, Record)>,
}

impl std::fmt::Debug for StoredRecords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Counts only: the values may be secrets or personal data.
        f.debug_struct("StoredRecords")
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl Drop for StoredRecords {
    /// Records are personal data, and for a secret batch they are the secrets: overwrite them
    /// (best effort, see `wipe`).
    fn drop(&mut self) {
        self.wipe();
    }
}

impl StoredRecords {
    pub(crate) fn from_rows(rows: impl IntoIterator<Item = (u32, u32, Record)>) -> Self {
        Self {
            rows: rows.into_iter().map(|(n, c, r)| (n, (c, r))).collect(),
        }
    }

    fn wipe(&mut self) {
        for (_, record) in self.rows.values_mut() {
            crate::wipe::wipe_record(record);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    /// Copies and record of one row.
    pub(crate) fn get(&self, row_no: u32) -> Option<&(u32, Record)> {
        self.rows.get(&row_no)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, u32, &Record)> {
        self.rows.iter().map(|(n, (c, r))| (*n, *c, r))
    }

    /// Parse the records file. The file was hashed by core when it was written and verified
    /// when it was read; this checks its shape.
    ///
    /// # Errors
    /// `Store` (`E_JOURNAL`) for a line that is not a row, a repeated or descending row
    /// number, or copies outside `1..=1000`. The message never quotes a line.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, BatchError> {
        let bad = |why: &str| BatchError::Store(format!("records file: {why}"));
        let mut rows = BTreeMap::new();
        let mut prev = 0u32;
        for line in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let r: StoredRow =
                serde_json::from_slice(line).map_err(|_| bad("a line is not a row"))?;
            if r.row == 0 || r.row <= prev {
                return Err(bad("rows are not ascending"));
            }
            if !(1..=MAX_COPIES).contains(&r.copies) {
                return Err(bad("copies out of range"));
            }
            prev = r.row;
            rows.insert(r.row, (r.copies, r.values));
        }
        Ok(Self { rows })
    }
}

/// Serialize ready rows to the records file, keeping only the values of the variables
/// `doc` declares (CORE-11).
pub(crate) fn encode_records<'a>(
    doc: &LabelDocument,
    rows: impl Iterator<Item = (u32, u32, &'a Record)>,
) -> Result<Vec<u8>, BatchError> {
    let declared: Vec<&str> = doc.variables.iter().map(|v| v.key.as_str()).collect();
    let mut out = Vec::new();
    for (row, copies, values) in rows {
        let kept: Record = values
            .iter()
            .filter(|(k, _)| declared.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        serde_json::to_writer(
            &mut out,
            &StoredRow {
                row,
                copies,
                values: kept,
            },
        )
        .map_err(|_| BatchError::Store("records file: cannot serialize".into()))?;
        out.push(b'\n');
    }
    Ok(out)
}

// ---- state mappings -----------------------------------------------------------------

pub(crate) fn to_core_state(s: BatchState) -> reyin_core::batch_log::BatchState {
    use reyin_core::batch_log::BatchState as C;
    match s {
        BatchState::Pending => C::Pending,
        BatchState::Running => C::Running,
        BatchState::Paused => C::Paused,
        BatchState::Canceling => C::Canceling,
        BatchState::Canceled => C::Canceled,
        BatchState::Completed => C::Completed,
        BatchState::CompletedWithFailures => C::CompletedWithFailures,
        // A state added later fails closed as `Failed`, the state that prints nothing.
        _ => C::Failed,
    }
}

pub(crate) fn from_core_state(s: reyin_core::batch_log::BatchState) -> BatchState {
    use reyin_core::batch_log::BatchState as C;
    match s {
        C::Pending => BatchState::Pending,
        C::Running => BatchState::Running,
        C::Paused => BatchState::Paused,
        C::Canceling => BatchState::Canceling,
        C::Canceled => BatchState::Canceled,
        C::Completed => BatchState::Completed,
        C::CompletedWithFailures => BatchState::CompletedWithFailures,
        _ => BatchState::Failed,
    }
}

/// The text of a pause reason (at most 128 bytes, which core enforces). A reason too long
/// to store is written as `restart`: a printer reason is rewritten to `restart` on recovery
/// anyway, and `restart` always needs a person.
pub(crate) fn reason_text(reason: &BatchPauseReason) -> String {
    match serde_json::to_string(reason) {
        Ok(t) if t.len() <= 128 => t,
        _ => r#"{"kind":"restart"}"#.to_owned(),
    }
}

/// The reason from its text. Text that does not parse reads as `Restart`: a person decides.
pub(crate) fn parse_reason(text: Option<&str>) -> Option<BatchPauseReason> {
    text.map(|t| serde_json::from_str(t).unwrap_or(BatchPauseReason::Restart))
}

pub(crate) fn to_core_row(state: RowState) -> (CoreRow, Option<ErrorCode>, Option<&'static str>) {
    match state {
        RowState::Pending => (CoreRow::Pending, None, None),
        RowState::Queued => (CoreRow::Queued, None, None),
        RowState::Printing => (CoreRow::Printing, None, None),
        RowState::Printed => (CoreRow::Printed, None, None),
        RowState::Failed(code) => (CoreRow::Failed, Some(code), None),
        RowState::Skipped(SkipReason::Canceled) => (CoreRow::Skipped, None, Some("canceled")),
        RowState::Skipped(SkipReason::Invalid(code)) => {
            (CoreRow::Skipped, Some(code), Some("invalid"))
        }
        // A state added later is the one that never prints again and is never resent.
        _ => (CoreRow::Interrupted, None, None),
    }
}

pub(crate) fn from_core_row(row: &BatchRowRecord) -> RowState {
    match row.state {
        CoreRow::Pending => RowState::Pending,
        CoreRow::Queued => RowState::Queued,
        CoreRow::Printing => RowState::Printing,
        CoreRow::Printed => RowState::Printed,
        CoreRow::Failed => RowState::Failed(row.error_code.unwrap_or(ErrorCode::EInternal)),
        CoreRow::Skipped if row.skip_reason.as_deref() == Some("canceled") => {
            RowState::Skipped(SkipReason::Canceled)
        }
        CoreRow::Skipped => RowState::Skipped(SkipReason::Invalid(
            row.error_code.unwrap_or(ErrorCode::EInvalidDocument),
        )),
        // Interrupted, and anything unknown: the outcome is doubtful, never resent.
        _ => RowState::Interrupted,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_and_are_checked() {
        let mut rec = Record::new();
        rec.insert("a".into(), "x".into());
        let doc: LabelDocument = serde_json::from_str(include_str!(
            "../../reyin-templates/templates/samples/hello.json"
        ))
        .unwrap();
        // `a` is not declared by the template: it is dropped.
        let bytes = encode_records(&doc, [(3u32, 2u32, &rec)].into_iter()).unwrap();
        let back = StoredRecords::parse(&bytes).unwrap();
        assert_eq!(back.len(), 1);
        let (copies, values) = back.get(3).unwrap();
        assert_eq!(*copies, 2);
        assert!(values.get("a").is_none());
        assert!(
            StoredRecords::parse(
                b"{\"row\":2,\"copies\":1,\"values\":{}}\n{\"row\":2,\"copies\":1,\"values\":{}}\n"
            )
            .is_err()
        );
        assert!(StoredRecords::parse(b"{\"row\":1,\"copies\":0,\"values\":{}}\n").is_err());
        assert!(StoredRecords::parse(b"{\"row\":1,\"copies\":1,\"values\":{},\"x\":1}\n").is_err());
        let err = StoredRecords::parse(b"secret-looking text\n").unwrap_err();
        assert!(!err.to_string().contains("secret-looking"));
    }

    #[test]
    fn wipe_clears_every_value() {
        let mut rec = Record::new();
        rec.insert("pin".into(), "4711-canary".into());
        let mut stored = StoredRecords::from_rows([(1u32, 1u32, rec)]);
        stored.wipe();
        let (_, values) = stored.get(1).unwrap();
        assert_eq!(values["pin"], serde_json::Value::String(String::new()));
    }

    #[test]
    fn reasons_round_trip_and_fail_to_restart() {
        for r in [
            BatchPauseReason::User,
            BatchPauseReason::Error,
            BatchPauseReason::Restart,
            BatchPauseReason::Shutdown,
        ] {
            assert_eq!(parse_reason(Some(&reason_text(&r))), Some(r));
        }
        assert_eq!(
            parse_reason(Some("garbage")),
            Some(BatchPauseReason::Restart)
        );
        assert_eq!(parse_reason(None), None);
    }

    #[test]
    fn states_round_trip() {
        for s in BatchState::ALL {
            assert_eq!(from_core_state(to_core_state(s)), s);
        }
    }
}
