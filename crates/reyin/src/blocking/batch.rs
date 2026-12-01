//! The blocking handle of the batch service (features `blocking` and `batch`).
//!
//! [`BlockingBatchService`] runs the same [`BatchService`] as the async API, on the owned
//! worker of [`Manager`](super::Manager): the same lanes and admission, no `block_on` on a
//! caller thread, and the worker is joined when the manager shuts down. Each method mirrors
//! the async one. Reads use the ordinary lane, starts and changes the mutation lane, and
//! `pause`, `cancel` and `shutdown` the urgent lane (as `job_hold` and `job_cancel` do), so a
//! person can always stop a batch. Dropping the handle shuts the service down (running batches
//! are left paused).
//!
//! The data directory is locked when the manager is built, so a second manager on a directory
//! that a daemon or another manager holds fails at construction with a typed error that names
//! the other manager or daemon; the service never waits on it.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

use reyin_batch::{
    BatchError, BatchId, BatchPlan, BatchSpec, CoreRunnerHost, PlanOrigin, ResumeFrom,
    RetryOptions, RetryReport, StartMode,
};
use reyin_core::batch_log::{BatchRecord, BatchRowRecord, RowFilter};
use reyin_data::Budget;

use super::{Lane, Manager, Worker, sync};
use crate::batch::{
    BatchEvent, BatchService, BatchSnapshot, BatchStatus, RecoverySummary, Settings, StartedBatch,
};
use crate::{Error, ErrorCode};

impl Manager {
    /// Start the batch service on this manager's worker: recover the journal's unfinished
    /// batches (paused, never resumed) and start the background loop. One service at a time
    /// runs on a manager; a second call fails until the first is shut down or dropped.
    ///
    /// # Errors
    /// An invalid configuration, a journal that cannot be read, or a service that is already
    /// running.
    pub fn batch_service(&self, settings: Settings) -> Result<BlockingBatchService, Error> {
        if self.worker.batch_taken.swap(true, Ordering::AcqRel) {
            return Err(Error::new(
                ErrorCode::EBatchState,
                "a batch service already runs on this manager",
            ));
        }
        let started = self.worker.call(Lane::Mutation, move |engine| async move {
            BatchService::start(engine, settings)
                .await
                .map_err(Error::from)
        });
        match started {
            Ok(service) => Ok(BlockingBatchService {
                worker: Arc::clone(&self.worker),
                service,
                taken: Arc::clone(&self.worker.batch_taken),
                down: AtomicBool::new(false),
            }),
            Err(e) => {
                self.worker.batch_taken.store(false, Ordering::Release);
                Err(e)
            }
        }
    }
}

/// The blocking batch service. Create it with [`Manager::batch_service`].
///
/// ```no_run
/// use reyin::batch::{BatchSpec, Settings, StartMode};
///
/// # fn demo(manager: reyin::blocking::Manager, spec: BatchSpec) -> Result<(), reyin::Error> {
/// let svc = manager.batch_service(Settings::default())?;
/// let plan = svc.plan(spec)?;
/// if plan.preview().startable {
///     let started = svc.start_plan(plan, "labels-2026-11", StartMode::Immediate)?;
///     println!("{}", svc.status(&started.id)?.state);
/// }
/// svc.shutdown()?;
/// # Ok(())
/// # }
/// ```
pub struct BlockingBatchService {
    worker: Arc<Worker>,
    service: Arc<BatchService>,
    taken: Arc<AtomicBool>,
    down: AtomicBool,
}

/// A blocking stream of [`BatchEvent`]s. It is bounded and lossy: when it falls behind,
/// newer events are dropped and [`lost`](Self::lost) counts them; ask `status` after a gap.
pub struct BatchEventReceiver {
    receiver: sync::Receiver<BatchEvent>,
    lost: Arc<AtomicU64>,
}

impl BatchEventReceiver {
    /// Wait for the next event, or closure when the service shut down.
    pub fn recv(&self) -> Result<BatchEvent, sync::RecvError> {
        self.receiver.recv()
    }
    /// Wait for the next event for at most `timeout`.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<BatchEvent, sync::RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }
    /// The next event if one is waiting.
    pub fn try_recv(&self) -> Result<BatchEvent, sync::TryRecvError> {
        self.receiver.try_recv()
    }
    /// Events dropped because this stream was not read in time.
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }
}

impl BlockingBatchService {
    fn run<T, F, Fut>(&self, lane: Lane, f: F) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce(Arc<BatchService>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, BatchError>> + Send + 'static,
    {
        let service = Arc::clone(&self.service);
        self.worker.call(lane, move |_| async move {
            f(service).await.map_err(Error::from)
        })
    }

    /// What the start-up recovery found.
    #[must_use]
    pub fn recovery(&self) -> &RecoverySummary {
        self.service.recovery()
    }

    /// Subscribe to batch changes; see [`BatchEventReceiver`].
    ///
    /// # Errors
    /// Too many subscribers, or a service that is shut down.
    pub fn events(&self) -> Result<BatchEventReceiver, Error> {
        let (receiver, lost) = self.service.events_std()?;
        Ok(BatchEventReceiver { receiver, lost })
    }

    /// Plan an unattended batch; see [`BatchService::plan`].
    ///
    /// # Errors
    /// The batch layer's planning errors.
    pub fn plan(&self, spec: BatchSpec) -> Result<BatchPlan, Error> {
        self.run(Lane::Ordinary, move |s| async move { s.plan(spec).await })
    }

    /// Plan with an explicit origin and budget; see [`BatchService::plan_with_origin`].
    ///
    /// # Errors
    /// The batch layer's planning errors.
    pub fn plan_with_origin(
        &self,
        spec: BatchSpec,
        origin: PlanOrigin,
        budget: Budget,
    ) -> Result<BatchPlan, Error> {
        self.run(Lane::Ordinary, move |s| async move {
            s.plan_with_origin(spec, origin, &budget).await
        })
    }

    /// Start an unattended batch; see [`BatchService::start_plan`]. The plan is consumed: a
    /// refused start is planned again.
    ///
    /// # Errors
    /// The errors of [`BatchService::start_plan`].
    pub fn start_plan(
        &self,
        plan: BatchPlan,
        key: &str,
        mode: StartMode,
    ) -> Result<StartedBatch, Error> {
        let key = key.to_owned();
        self.run(Lane::Mutation, move |s| async move {
            s.start_plan(plan, &key, mode).await
        })
    }

    /// Start a batch with a hook on its runner host; see [`BatchService::start_plan_with`]
    /// for what a person-start covers (one batch start).
    ///
    /// # Errors
    /// The errors of [`BatchService::start_plan`].
    pub fn start_plan_with<F>(
        &self,
        plan: BatchPlan,
        key: &str,
        mode: StartMode,
        host: F,
    ) -> Result<StartedBatch, Error>
    where
        F: FnOnce(CoreRunnerHost) -> CoreRunnerHost + Send + 'static,
    {
        let key = key.to_owned();
        self.run(Lane::Mutation, move |s| async move {
            s.start_plan_with(plan, &key, mode, host).await
        })
    }

    /// One batch as the journal holds it.
    ///
    /// # Errors
    /// `E_BATCH_NOT_FOUND` and journal errors.
    pub fn status(&self, id: &BatchId) -> Result<BatchStatus, Error> {
        let id = id.clone();
        self.run(Lane::Ordinary, move |s| async move { s.status(&id).await })
    }

    /// Unfinished batches, oldest first.
    ///
    /// # Errors
    /// Journal errors.
    pub fn list(&self) -> Result<Vec<BatchRecord>, Error> {
        self.run(Lane::Ordinary, move |s| async move { s.list().await })
    }

    /// One page of a batch's rows (limit 1 to 100).
    ///
    /// # Errors
    /// A limit outside the range, and journal errors.
    pub fn rows(&self, id: &BatchId, filter: RowFilter) -> Result<Vec<BatchRowRecord>, Error> {
        let id = id.clone();
        self.run(
            Lane::Ordinary,
            move |s| async move { s.rows(&id, filter).await },
        )
    }

    /// Pause a batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn pause(&self, id: &BatchId) -> Result<BatchSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Urgent, move |s| async move { s.pause(&id).await })
    }

    /// Resume a paused batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn resume(&self, id: &BatchId) -> Result<BatchSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Mutation, move |s| async move { s.resume(&id).await })
    }

    /// Release a pending batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn release(&self, id: &BatchId) -> Result<BatchSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Mutation, move |s| async move { s.release(&id).await })
    }

    /// Cancel a batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn cancel(&self, id: &BatchId) -> Result<BatchSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Urgent, move |s| async move { s.cancel(&id).await })
    }

    /// Put failed rows into new chunks.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn retry(
        &self,
        id: &BatchId,
        options: RetryOptions,
    ) -> Result<(RetryReport, BatchSnapshot), Error> {
        let id = id.clone();
        self.run(Lane::Mutation, move |s| async move {
            s.retry(&id, options).await
        })
    }

    /// A person's explicit choice for a batch that waits on a doubtful label. **A label can
    /// print twice** (see [`ResumeFrom`]).
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn resolve_interrupted(
        &self,
        id: &BatchId,
        from: ResumeFrom,
    ) -> Result<BatchSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Mutation, move |s| async move {
            s.resolve_interrupted(&id, from).await
        })
    }

    /// Delete a finished batch with its rows.
    ///
    /// # Errors
    /// `E_BATCH_STATE` for a batch that is not finished, or journal errors.
    pub fn delete(&self, id: &BatchId) -> Result<(), Error> {
        let id = id.clone();
        self.run(Lane::Mutation, move |s| async move { s.delete(&id).await })
    }

    /// Stop the loop and leave running batches paused. Idempotent; also done when the handle
    /// is dropped. The manager stays usable and may start another service.
    ///
    /// # Errors
    /// The worker is closed or this is called from the worker's own thread.
    pub fn shutdown(&self) -> Result<(), Error> {
        if self.down.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let result = self.run(Lane::Urgent, move |s| async move {
            s.shutdown().await;
            Ok(())
        });
        match &result {
            // Only a service that really stopped frees the manager for another one.
            Ok(()) => self.taken.store(false, Ordering::Release),
            // Not stopped (lane full, worker closed): a later call may try again.
            Err(_) => self.down.store(false, Ordering::Release),
        }
        result
    }
}

impl Drop for BlockingBatchService {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
