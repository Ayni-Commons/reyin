//! Asynchronous work behind an id (CA-17).
//!
//! `batch.plan` is always asynchronous and `batch.read` answers inline only when the
//! work finishes within a short wait; otherwise both return an id in state `running` and
//! the work goes on after the handler deadline, observed through a status call. The
//! methods themselves live in the batch module; this is the shared mechanism they plug into: a
//! bounded table of running and finished jobs with a change counter and an expiry.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::watch;

use super::error::ApiError;
use super::schema::ID_ALPHABET;

/// Most jobs held at once (running and finished, not yet expired).
pub const MAX_JOBS: usize = 64;
/// How long a finished job is kept.
pub const JOB_TTL: Duration = Duration::from_secs(15 * 60);
/// A job still running after this long is dropped from the table (its work is not
/// cancelled), so hung work cannot fill the table for good.
pub const RUNNING_MAX_AGE: Duration = Duration::from_secs(30 * 60);
/// Largest job result.
pub const MAX_JOB_RESULT_BYTES: usize = 60 * 1024;

/// The state of a job.
#[derive(Debug, Clone, PartialEq)]
pub enum JobState {
    /// Still running.
    Running,
    /// Finished; the result is in [`JobView::result`].
    Ready,
    /// Failed; the error is in [`JobView::error`].
    Failed,
}

/// A snapshot of a job.
#[derive(Debug, Clone)]
pub struct JobView {
    /// The id, `prefix` plus 26 characters of lowercase base32.
    pub id: String,
    /// State.
    pub state: JobState,
    /// Change counter: 1 when created, +1 per state change.
    pub seq: u64,
    /// The result when ready.
    pub result: Option<Value>,
    /// The error when failed.
    pub error: Option<ApiError>,
}

struct Entry {
    view: JobView,
    created: Instant,
}

/// The job table.
pub struct Jobs {
    table: Mutex<HashMap<String, Entry>>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self::new()
    }
}

/// A fresh id: 48 bits of time and 80 random bits as 26 characters of the id alphabet
/// (sortable, ULID-like).
#[must_use]
pub fn new_id(prefix: &str) -> Option<String> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).ok()?;
    let mut value: u128 = (millis & 0xffff_ffff_ffff) << 80;
    let mut low: u128 = 0;
    for b in random {
        low = (low << 8) | u128::from(b);
    }
    value |= low;
    let mut out = String::with_capacity(prefix.len() + 26);
    out.push_str(prefix);
    for i in (0..26).rev() {
        let idx = usize::try_from((value >> (i * 5)) & 0x1f).ok()?;
        out.push(char::from(*ID_ALPHABET.get(idx)?));
    }
    Some(out)
}

impl Jobs {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            table: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn expire(table: &mut HashMap<String, Entry>) {
        table.retain(|_, e| e.view.state == JobState::Running || e.created.elapsed() < JOB_TTL);
    }

    /// Start `work` under a new id with `prefix` (for example `tbl_` or `pln_`) and wait
    /// up to `inline_wait` for it. Returns the job as it stands then: `Ready` or
    /// `Failed` when it finished in time, `Running` otherwise (the work continues).
    ///
    /// # Errors
    /// `-32012` when the table is full.
    pub async fn start<F>(
        self: &Arc<Self>,
        prefix: &str,
        inline_wait: Duration,
        work: F,
    ) -> Result<JobView, ApiError>
    where
        F: Future<Output = Result<Value, ApiError>> + Send + 'static,
    {
        let id = new_id(prefix).ok_or_else(ApiError::unavailable)?;
        {
            let mut table = self.lock();
            Self::expire(&mut table);
            if table.len() >= MAX_JOBS {
                return Err(ApiError::limit("too many jobs are held").with_retry_after_ms(1000));
            }
            table.insert(
                id.clone(),
                Entry {
                    view: JobView {
                        id: id.clone(),
                        state: JobState::Running,
                        seq: 1,
                        result: None,
                        error: None,
                    },
                    created: Instant::now(),
                },
            );
        }
        let (done_tx, mut done_rx) = watch::channel(false);
        let jobs = Arc::clone(self);
        let job_id = id.clone();
        tokio::spawn(async move {
            let inner = tokio::spawn(work);
            let outcome = match inner.await {
                Ok(r) => r,
                Err(_) => Err(ApiError::internal()),
            };
            jobs.finish(&job_id, outcome);
            let _ = done_tx.send(true);
        });
        let _ = tokio::time::timeout(inline_wait, done_rx.wait_for(|d| *d)).await;
        self.get(&id).ok_or_else(ApiError::internal)
    }

    fn finish(&self, id: &str, outcome: Result<Value, ApiError>) {
        let mut table = self.lock();
        if let Some(entry) = table.get_mut(id) {
            entry.view.seq += 1;
            match outcome {
                Ok(v)
                    if serde_json::to_vec(&v).map_or(usize::MAX, |b| b.len())
                        <= MAX_JOB_RESULT_BYTES =>
                {
                    entry.view.state = JobState::Ready;
                    entry.view.result = Some(v);
                }
                Ok(_) => {
                    entry.view.state = JobState::Failed;
                    entry.view.error = Some(ApiError::limit("the job result is too large"));
                }
                Err(e) => {
                    entry.view.state = JobState::Failed;
                    entry.view.error = Some(e);
                }
            }
        }
    }

    /// A snapshot, or `None` for an unknown or expired id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<JobView> {
        let mut table = self.lock();
        Self::expire(&mut table);
        table.get(id).map(|e| e.view.clone())
    }

    /// Forget a job. A running job's work is not cancelled.
    pub fn discard(&self, id: &str) -> bool {
        self.lock().remove(id).is_some()
    }
}
