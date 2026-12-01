//! The batches of the background service, as [`DaemonBatches`] (decision D4): a batch a flow
//! made is the service's, so the editor looks at it, lets it start and stops it through the control
//! API and does nothing else with it.
//!
//! * **Reads:** `batch.list` (unfinished batches), `batch.status` and `batch.rows`. A reply is
//!   parsed once, here: counts and states become numbers and enums, a pause reason becomes one of
//!   the screen's slugs, and the service's own ids stay in a table of this file (a screen names a
//!   batch by a number it can never turn back into an id). The service keeps no title, so every
//!   flow batch is called [`DAEMON_TITLE`]. No row value is in any reply.
//! * **`batch.release`** starts a batch that waits. The service does not ask for a confirmation, so
//!   the editor asks the person in a native window first ([`ConfirmKind::ReleaseBatch`]) and this
//!   call takes the proof; it goes through [`Session::mutate_asked`], which pairs the method with the
//!   kind before anything is sent.
//! * **`batch.cancel`** is unconfirmed (BA-23): a script can stop a flow's batch.
//! * Pause, continue, retry and "continue after an interrupted run" are not offered for a flow's
//!   batch: the service owns it, and its own rules start it unattended.
//!
//! [`ConfirmKind::ReleaseBatch`]: crate::host::confirm::ConfirmKind::ReleaseBatch
//! [`Session::mutate_asked`]: super::session::Session::mutate_asked

use super::ControlAutomationApi;
use super::hub::{array, next_cursor, num};
use super::session::Failure;
use crate::host::origin::HostConfirmed;
use crate::host::run::{DAEMON_TITLE, DaemonBatches};
use async_trait::async_trait;
use reyin_editor_core::screens::batch::run_step::{
    BatchRef, PauseKind, RunCounts, RunFilter, RunPhase, RunRow, RunStatus,
};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, CONTROL_LIST_CAP, Cursor, Page, PageRequest, RecentBatch, display_text,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// The most batch ids kept for the session (a screen holds a number, never an id).
const MAX_IDS: usize = 512;

/// The shape of a service batch id: `bat_` and 26 letters and digits. Anything else is never sent.
fn is_batch_id(id: &str) -> bool {
    id.strip_prefix("bat_")
        .is_some_and(|rest| rest.len() == 26 && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// The service's batches, over the one control session of the host.
pub struct ControlBatches {
    api: Rc<ControlAutomationApi>,
    ids: RefCell<Vec<String>>,
}

impl ControlBatches {
    /// The batches of `api`'s service.
    #[must_use]
    pub fn new(api: Rc<ControlAutomationApi>) -> Self {
        Self {
            api,
            ids: RefCell::new(Vec::new()),
        }
    }

    /// The number of an id, made when first seen. An id of another shape, or past the limit, is not
    /// kept.
    fn number_of(&self, id: &str) -> Option<u64> {
        if !is_batch_id(id) {
            return None;
        }
        let mut ids = self.ids.borrow_mut();
        if let Some(at) = ids.iter().position(|known| known == id) {
            return Some(at as u64 + 1);
        }
        if ids.len() >= MAX_IDS {
            return None;
        }
        ids.push(id.to_owned());
        Some(ids.len() as u64)
    }

    fn id_of(&self, number: u64) -> Result<String, ApiError> {
        usize::try_from(number)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|at| self.ids.borrow().get(at).cloned())
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }
}

fn counts(value: &Value) -> RunCounts {
    let c = value.get("counts").unwrap_or(&Value::Null);
    let n = |key: &str| num(c, key).unwrap_or(0);
    RunCounts {
        pending: n("pending"),
        queued: n("queued"),
        printing: n("printing"),
        printed: n("printed"),
        failed: n("failed"),
        skipped: n("skipped"),
        interrupted: n("interrupted"),
    }
}

/// The screen's slug of a service pause kind (`restart`, `shutdown`, `user`, `error`, `printer`).
fn pause_slug(kind: &str) -> &'static str {
    match kind {
        "user" => "user",
        "error" => "error",
        "printer" => "printer",
        "restart" => "restart",
        "shutdown" => "shutdown",
        _ => "other",
    }
}

fn status_of(batch: BatchRef, value: &Value) -> RunStatus {
    let phase = RunPhase::from_name(value.get("state").and_then(Value::as_str).unwrap_or(""));
    let pause = (phase == RunPhase::Paused).then(|| {
        PauseKind::from_slug(pause_slug(
            value
                .get("pause_reason")
                .and_then(Value::as_str)
                .unwrap_or("other"),
        ))
    });
    let secret_present = value
        .get("contains_secrets")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut status = RunStatus::new(batch, DAEMON_TITLE, phase, counts(value));
    status.pause = pause;
    status.rows = num(value, "rows").unwrap_or(status.rows);
    status.labels = num(value, "labels").unwrap_or(status.labels);
    status.seq = num(value, "seq").unwrap_or(1);
    status.resumable = value
        .get("resumable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    status.secret_present = secret_present;
    status.error_code = value
        .get("error")
        .and_then(Value::as_str)
        .map(|c| display_text(c, 40));
    status
}

fn row_of(value: &Value) -> Option<RunRow> {
    let row_no = num(value, "row_no")?;
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    Some(RunRow::from_journal(
        row_no,
        num(value, "source_line"),
        text("state").unwrap_or(""),
        text("error_code"),
        None,
    ))
}

#[async_trait(?Send)]
impl DaemonBatches for ControlBatches {
    async fn list(&self, page: PageRequest) -> Result<(Vec<RecentBatch>, bool), ApiError> {
        let reply = self
            .api
            .session
            .read(
                "batch.list",
                json!({"limit": page.limit().min(CONTROL_LIST_CAP)}),
            )
            .await
            .map_err(Failure::into_call_error)?;
        let mut cut = next_cursor(&reply).is_some();
        let mut found = Vec::new();
        for b in array(&reply, "batches") {
            let Some(id) = b.get("batch_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(number) = self.number_of(id) else {
                // The table of ids is full (512): the batch cannot be named, so the list says
                // that it is cut.
                cut |= is_batch_id(id);
                continue;
            };
            let Some(state) = b.get("state").and_then(Value::as_str) else {
                continue;
            };
            let c = counts(b);
            found.push(RecentBatch {
                batch: BatchRef::Daemon(number),
                title: display_text(DAEMON_TITLE, 80),
                phase: RunPhase::from_name(state),
                failed: c.failed + c.interrupted,
            });
        }
        Ok((found, cut))
    }

    async fn status(&self, number: u64) -> Result<RunStatus, ApiError> {
        let id = self.id_of(number)?;
        let reply = self
            .api
            .session
            .read("batch.status", json!({"batch_id": id}))
            .await
            .map_err(Failure::into_call_error)?;
        Ok(status_of(BatchRef::Daemon(number), &reply))
    }

    async fn result_rows(
        &self,
        number: u64,
        filter: RunFilter,
        from_row: u64,
        page: PageRequest,
    ) -> Result<Page<RunRow>, ApiError> {
        let id = self.id_of(number)?;
        let mut params = json!({"batch_id": id, "limit": page.limit().min(CONTROL_LIST_CAP)});
        if let Some(object) = params.as_object_mut() {
            if from_row > 0 {
                object.insert("cursor".to_owned(), json!(format!("r{from_row}")));
            }
            if filter == RunFilter::Failures {
                object.insert("states".to_owned(), json!(["failed", "interrupted"]));
            }
        }
        let reply = self
            .api
            .session
            .read("batch.rows", params)
            .await
            .map_err(Failure::into_call_error)?;
        let rows: Vec<RunRow> = array(&reply, "rows")
            .iter()
            .take(CONTROL_LIST_CAP as usize)
            .filter_map(row_of)
            .collect();
        // The service's cursor is `r<row number>`; the page carries the number.
        let next = next_cursor(&reply)
            .and_then(|c| c.as_str().strip_prefix('r').map(str::to_owned))
            .map(Cursor::new);
        Ok(Page::new(rows, page, next, None))
    }

    async fn release(&self, number: u64, proof: HostConfirmed) -> Result<(), ApiError> {
        let id = self.id_of(number)?;
        self.api
            .session
            .mutate_asked(
                "batch.release",
                json!({"batch_id": id}),
                &proof,
                &crate::host::run::batch_target(
                    reyin_editor_core::screens::batch::run_step::BatchRef::Daemon(number),
                ),
            )
            .await
            .map(|_| ())
            .map_err(Failure::into_call_error)
    }

    async fn cancel(&self, number: u64) -> Result<(), ApiError> {
        let id = self.id_of(number)?;
        self.api
            .session
            .mutate("batch.cancel", json!({"batch_id": id}))
            .await
            .map(|_| ())
            .map_err(Failure::into_call_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_well_formed_id_is_kept_and_sent() {
        assert!(is_batch_id("bat_01ARZ3NDEKTSV4RRFFQ69G5FAV"));
        for bad in [
            "",
            "bat_",
            "bat_short",
            "pln_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "bat_01ARZ3NDEKTSV4RRFFQ69G5FA\u{202E}",
            "bat_01ARZ3NDEKTSV4RRFFQ69G5FAV1",
            "bat_01ARZ3NDEKTSV4RRFFQ69G5FA\"",
        ] {
            assert!(!is_batch_id(bad), "{bad:?}");
        }
    }
}
