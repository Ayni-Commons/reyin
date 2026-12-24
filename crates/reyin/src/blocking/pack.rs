//! The blocking handle of the pack service (features `blocking` and `batch`).
//!
//! [`BlockingPackService`] runs the same [`PackService`] as the async API, on the owned worker
//! of [`Manager`](super::Manager): the same lanes and admission as the batch handle, no
//! `block_on` on a caller thread. Reads and planning use the ordinary lane, starts and
//! changes the mutation lane, and `pause`, `cancel`, `queue_pause_all` and `shutdown` the
//! urgent lane, so a person can always stop. Dropping the handle shuts the service down
//! (running runs are left paused). No call asks for a confirmation: the caller owns the
//! native answer. The queue contract calls (D2) return the contract's [`QueueError`]; a
//! worker that cannot take the call is reported as `QueueError::Backend`.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use reyin_batch::pack::{PackPlan, PackSpec, Page};
use reyin_batch::pack_run::PackRuns;
use reyin_batch::queue::{
    ItemId, LabelRequest, PrintScope, QueueGroup, QueueItem, QueueLimits, ReleaseOutcome,
};
use reyin_batch::{
    BatchError, BatchId, PlanOrigin, ResumeFrom, RetryOptions, RetryReport, RowState, StartOptions,
};
use reyin_data::Budget;
use reyin_data::pack::SecretText;
use reyin_model::queue::{
    self as contract, ConfirmationToken, CopiesChange, PictureJob, QueueCapabilities, QueueError,
    QueueEvent, QueueItemId, QueueRevision, QueueTotals,
};

use super::{Lane, Manager, Worker};
use crate::batch::{PackRunStatus, PackService, PackSettings, PackSnapshot, StartedPack};
use crate::{Error, ErrorCode, MediaSize, PrinterId};

/// A refused [`BlockingPackService::supply_secret`]: the error and, when the service could
/// hand it back, the plan unchanged (`None` only when the worker could not take the call).
#[non_exhaustive]
pub struct BlockingSupplyRefused {
    /// Why the value was refused.
    pub error: Error,
    /// The plan, as it was before the call.
    pub plan: Option<Box<PackPlan>>,
}

impl std::fmt::Debug for BlockingSupplyRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockingSupplyRefused")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl Manager {
    /// Start the pack service on this manager's worker: recover the journal's unfinished pack
    /// runs and the queue (paused, never resumed) and start the background loop. One pack
    /// service at a time runs on a manager; a second call fails until the first is shut down
    /// or dropped.
    ///
    /// # Errors
    /// An invalid configuration, a journal that cannot be read, or a service that is already
    /// running.
    pub fn pack_service(&self, settings: PackSettings) -> Result<BlockingPackService, Error> {
        if self.worker.pack_taken.swap(true, Ordering::AcqRel) {
            return Err(Error::new(
                ErrorCode::EBatchState,
                "a pack service already runs on this manager",
            ));
        }
        let started = self.worker.call(Lane::Mutation, move |engine| async move {
            PackService::start(engine, settings)
                .await
                .map_err(Error::from)
        });
        match started {
            Ok(service) => Ok(BlockingPackService {
                worker: Arc::clone(&self.worker),
                service,
                taken: Arc::clone(&self.worker.pack_taken),
                down: AtomicBool::new(false),
            }),
            Err(e) => {
                self.worker.pack_taken.store(false, Ordering::Release);
                Err(e)
            }
        }
    }
}

/// The blocking pack service. Create it with [`Manager::pack_service`].
///
/// ```no_run
/// use reyin::batch::{PackSettings, StartOptions};
/// use reyin::batch::pack::PackSpec;
///
/// # fn demo(manager: reyin::blocking::Manager, spec: PackSpec) -> Result<(), reyin::Error> {
/// let svc = manager.pack_service(PackSettings::default())?;
/// let plan = svc.plan_pack(spec)?;
/// let started = svc.start_pack(plan, StartOptions::default())?;
/// println!("{}", svc.status(&started.id)?.state);
/// svc.shutdown()?;
/// # Ok(())
/// # }
/// ```
pub struct BlockingPackService {
    worker: Arc<Worker>,
    service: Arc<PackService>,
    taken: Arc<AtomicBool>,
    down: AtomicBool,
}

impl BlockingPackService {
    fn run<T, F, Fut>(&self, lane: Lane, f: F) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce(Arc<PackService>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, BatchError>> + Send + 'static,
    {
        let service = Arc::clone(&self.service);
        self.worker.call(lane, move |_| async move {
            f(service).await.map_err(Error::from)
        })
    }

    /// Run a queue contract call on the worker: the contract's error comes back as it is, and
    /// a worker that cannot take the call becomes `QueueError::Backend` with its code.
    fn run_q<T, F, Fut>(&self, lane: Lane, f: F) -> Result<T, QueueError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<PackService>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, QueueError>> + Send + 'static,
    {
        let service = Arc::clone(&self.service);
        match self
            .worker
            .call(lane, move |_| async move { Ok(f(service).await) })
        {
            Ok(inner) => inner,
            Err(e) => Err(QueueError::Backend {
                message: e.code.as_str().to_owned(),
            }),
        }
    }

    /// Pack runs the start-up recovery loaded.
    #[must_use]
    pub fn recovered_runs(&self) -> usize {
        self.service.recovered_runs()
    }

    /// Queue items present after the start-up recovery.
    #[must_use]
    pub fn recovered_items(&self) -> usize {
        self.service.recovered_items()
    }

    /// Plan an unattended pack; see [`PackService::plan_pack`].
    ///
    /// # Errors
    /// The batch layer's planning errors.
    pub fn plan_pack(&self, spec: PackSpec) -> Result<PackPlan, Error> {
        self.run(
            Lane::Ordinary,
            move |s| async move { s.plan_pack(spec).await },
        )
    }

    /// Plan with an explicit origin and budget; see [`PackService::plan_pack_with_origin`].
    ///
    /// # Errors
    /// The batch layer's planning errors.
    pub fn plan_pack_with_origin(
        &self,
        spec: PackSpec,
        origin: PlanOrigin,
        budget: Budget,
    ) -> Result<PackPlan, Error> {
        self.run(Lane::Ordinary, move |s| async move {
            s.plan_pack_with_origin(spec, origin, &budget).await
        })
    }

    /// Supply the value of a prompt; the plan goes in and comes back (inside the error when
    /// the value is refused). See [`PackService::supply_secret`].
    ///
    /// # Errors
    /// A refused value, or a worker that cannot take the call (the plan is then lost).
    pub fn supply_secret(
        &self,
        plan: PackPlan,
        member: &str,
        key: &str,
        value: SecretText,
        budget: Budget,
    ) -> Result<PackPlan, BlockingSupplyRefused> {
        let (member, key) = (member.to_owned(), key.to_owned());
        let service = Arc::clone(&self.service);
        let outcome = self.worker.call(Lane::Ordinary, move |_| async move {
            Ok(service
                .supply_secret(plan, &member, &key, value, &budget)
                .await
                .map_err(|r| BlockingSupplyRefused {
                    error: Error::from(r.error),
                    plan: Some(r.plan),
                }))
        });
        match outcome {
            Ok(inner) => inner,
            // The plan moved into the call and the worker could not hand it back.
            Err(error) => Err(BlockingSupplyRefused { error, plan: None }),
        }
    }

    /// Start an unattended pack run; see [`PackService::start_pack`]. The plan is consumed.
    ///
    /// # Errors
    /// The errors of [`PackService::start_pack`].
    pub fn start_pack(&self, plan: PackPlan, opts: StartOptions) -> Result<StartedPack, Error> {
        self.run(Lane::Mutation, move |s| async move {
            s.start_pack(plan, opts).await
        })
    }

    /// Start a pack run with a hook; see [`PackService::start_pack_with`] for what a
    /// person-start covers (one run, never the service).
    ///
    /// # Errors
    /// The errors of [`PackService::start_pack`].
    pub fn start_pack_with<F>(
        &self,
        plan: PackPlan,
        opts: StartOptions,
        hook: F,
    ) -> Result<StartedPack, Error>
    where
        F: FnOnce(PackRuns) -> PackRuns + Send + 'static,
    {
        self.run(Lane::Mutation, move |s| async move {
            s.start_pack_with(plan, opts, hook).await
        })
    }

    /// One run as the service holds it.
    ///
    /// # Errors
    /// `E_BATCH_NOT_FOUND` and journal errors.
    pub fn status(&self, id: &BatchId) -> Result<PackRunStatus, Error> {
        let id = id.clone();
        self.run(Lane::Ordinary, move |s| async move { s.status(&id).await })
    }

    /// One page of a run's entries (limit 1 to `Page::MAX_LIMIT`, 1,000; the journal's
    /// `MAX_ROW_PAGE` of 100 applies to `BatchService::rows`, not here).
    ///
    /// # Errors
    /// A limit outside the range, and the errors of [`status`](Self::status).
    pub fn entries(&self, id: &BatchId, page: Page) -> Result<Vec<(u32, RowState)>, Error> {
        let id = id.clone();
        self.run(Lane::Ordinary, move |s| async move {
            s.entries(&id, page).await
        })
    }

    /// Pause a run.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn pause(&self, id: &BatchId) -> Result<PackSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Urgent, move |s| async move { s.pause(&id).await })
    }

    /// Resume a paused run.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn resume(&self, id: &BatchId) -> Result<PackSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Mutation, move |s| async move { s.resume(&id).await })
    }

    /// Release a pending run.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn release(&self, id: &BatchId) -> Result<PackSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Mutation, move |s| async move { s.release(&id).await })
    }

    /// Cancel a run.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn cancel(&self, id: &BatchId) -> Result<PackSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Urgent, move |s| async move { s.cancel(&id).await })
    }

    /// Put failed entries into new chunks.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn retry_failed(
        &self,
        id: &BatchId,
        options: RetryOptions,
    ) -> Result<(RetryReport, PackSnapshot), Error> {
        let id = id.clone();
        self.run(Lane::Mutation, move |s| async move {
            s.retry_failed(&id, options).await
        })
    }

    /// A person's explicit choice for a run that waits on a doubtful label. **A label can
    /// print twice** (see [`ResumeFrom`]).
    ///
    /// # Errors
    /// The batch layer's errors.
    pub fn resolve_interrupted(
        &self,
        id: &BatchId,
        from: ResumeFrom,
    ) -> Result<PackSnapshot, Error> {
        let id = id.clone();
        self.run(Lane::Mutation, move |s| async move {
            s.resolve_interrupted(&id, from).await
        })
    }

    /// Confirm the roll of a printer that holds a chunk.
    ///
    /// # Errors
    /// `InvalidSpec` for a printer the run does not use, and the batch layer's errors.
    pub fn resume_printer(&self, id: &BatchId, printer: &PrinterId) -> Result<PackSnapshot, Error> {
        let (id, printer) = (id.clone(), printer.clone());
        self.run(Lane::Mutation, move |s| async move {
            s.resume_printer(&id, &printer).await
        })
    }

    /// Add a plan to the queue; nothing prints until `queue_print_all_confirmed`.
    ///
    /// # Errors
    /// The errors of [`PackService::queue_add`].
    pub fn queue_add(&self, plan: PackPlan, opts: StartOptions) -> Result<ItemId, Error> {
        self.run(Lane::Mutation, move |s| async move {
            s.queue_add(plan, opts).await
        })
    }

    /// The items in queue order.
    ///
    /// # Errors
    /// Core errors.
    pub fn queue_list(&self) -> Result<Vec<QueueItem>, Error> {
        self.run(Lane::Ordinary, move |s| async move { s.queue_list().await })
    }

    /// The items grouped by printer.
    ///
    /// # Errors
    /// Core errors.
    pub fn queue_groups(&self) -> Result<Vec<QueueGroup>, Error> {
        self.run(
            Lane::Ordinary,
            move |s| async move { s.queue_groups().await },
        )
    }

    /// Move an item before another (or to the end with `None`).
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item, and a refusal for one that started.
    pub fn queue_move(&self, item: &ItemId, before: Option<&ItemId>) -> Result<(), Error> {
        let (item, before) = (item.clone(), before.cloned());
        self.run(Lane::Mutation, move |s| async move {
            s.queue_move(&item, before.as_ref()).await
        })
    }

    /// Remove an item that has not started, or that ended.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item or one that is running.
    pub fn queue_remove(&self, item: &ItemId) -> Result<(), Error> {
        let item = item.clone();
        self.run(Lane::Mutation, move |s| async move {
            s.queue_remove(&item).await
        })
    }

    /// Remove every item that has not started, except a waiting part of a run or batch that can
    /// still print it (see [`QueueService::clear`](reyin_batch::queue::QueueService::clear)).
    ///
    /// # Errors
    /// As [`queue_remove`](Self::queue_remove).
    pub fn queue_clear(&self) -> Result<(), Error> {
        self.run(
            Lane::Mutation,
            move |s| async move { s.queue_clear().await },
        )
    }

    /// Pause every printer group (the urgent lane).
    ///
    /// # Errors
    /// The worker is closed.
    pub fn queue_pause_all(&self) -> Result<(), Error> {
        self.run(Lane::Urgent, move |s| async move {
            s.queue_pause_all().await;
            Ok(())
        })
    }

    /// Print: release items in queue order.
    ///
    /// # Errors
    /// Core and journal errors.
    #[cfg(any(test, feature = "test-util"))]
    #[deprecated(note = "use queue_print_all_confirmed")]
    pub fn queue_print_all(&self, scope: PrintScope) -> Result<(), Error> {
        self.run(Lane::Mutation, move |s| async move {
            #[allow(deprecated)]
            s.queue_print_all(scope).await
        })
    }

    /// Compare and release in one step, once (see `PackService::queue_release_confirmed`).
    ///
    /// # Errors
    /// Core and journal errors.
    pub fn queue_release_confirmed<F>(
        &self,
        scope: PrintScope,
        still_current: F,
    ) -> Result<ReleaseOutcome, Error>
    where
        F: FnOnce(&[QueueItem], &[QueueGroup]) -> bool + Send + 'static,
    {
        self.run(Lane::Mutation, move |s| async move {
            s.queue_release_confirmed(scope, still_current).await
        })
    }

    /// Compare and continue a printer group, once.
    ///
    /// # Errors
    /// Core errors.
    pub fn queue_resume_group_confirmed<F>(
        &self,
        printer: &PrinterId,
        still_current: F,
    ) -> Result<ReleaseOutcome, Error>
    where
        F: FnOnce(&[QueueItem], &[QueueGroup]) -> bool + Send + 'static,
    {
        let printer = printer.clone();
        self.run(Lane::Mutation, move |s| async move {
            s.queue_resume_group_confirmed(&printer, still_current)
                .await
        })
    }

    /// Continue a printer group after its pause.
    ///
    /// # Errors
    /// Core errors.
    #[cfg(any(test, feature = "test-util"))]
    #[deprecated(note = "use queue_resume_group_confirmed")]
    pub fn queue_resume_group(&self, printer: &PrinterId) -> Result<(), Error> {
        let printer = printer.clone();
        self.run(Lane::Mutation, move |s| async move {
            #[allow(deprecated)]
            s.queue_resume_group(&printer).await
        })
    }

    /// Resume an item a restart left paused.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item, and run errors.
    pub fn queue_resume_item(&self, item: &ItemId) -> Result<(), Error> {
        let item = item.clone();
        self.run(Lane::Mutation, move |s| async move {
            s.queue_resume_item(&item).await
        })
    }

    /// Confirm, for the next release only, that a queued secret may travel over an
    /// unprotected link. The caller owns the native question.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item or one that is not a queued secret pack.
    pub fn queue_confirm_secret_transport(&self, item: &ItemId) -> Result<(), Error> {
        let item = item.clone();
        self.run(Lane::Mutation, move |s| async move {
            s.queue_confirm_secret_transport(&item).await
        })
    }

    /// Supply the value of a prompt of a queued secret pack.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item or prompt, and the plan's errors.
    pub fn queue_supply_secret(
        &self,
        item: &ItemId,
        member: &str,
        key: &str,
        value: SecretText,
    ) -> Result<(), Error> {
        let (item, member, key) = (item.clone(), member.to_owned(), key.to_owned());
        self.run(Lane::Mutation, move |s| async move {
            s.queue_supply_secret(&item, &member, &key, value).await
        })
    }

    /// Set the queue limits (before any item is added).
    ///
    /// # Errors
    /// A shut-down service.
    pub fn queue_set_limits(&self, limits: QueueLimits) -> Result<(), Error> {
        self.run(Lane::Mutation, move |s| async move {
            s.queue_set_limits(limits).await
        })
    }

    /// Stop the loop, pause the queue and leave running runs paused. Idempotent; also done
    /// when the handle is dropped. The manager stays usable and may start another service.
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
            Ok(()) => self.taken.store(false, Ordering::Release),
            Err(_) => self.down.store(false, Ordering::Release),
        }
        result
    }

    // ---- the queue contract (D2) ---------------------------------------------------------

    /// What the queue supports.
    #[must_use]
    pub fn queue_capabilities(&self) -> QueueCapabilities {
        self.service.queue_capabilities()
    }

    /// The queue's revision now, for a [`ConfirmationToken`].
    ///
    /// # Errors
    /// See [`PackService::queue_revision`].
    pub fn queue_revision(&self) -> Result<QueueRevision, QueueError> {
        self.run_q(
            Lane::Ordinary,
            move |s| async move { s.queue_revision().await },
        )
    }

    /// Totals and the revision.
    ///
    /// # Errors
    /// See [`PackService::queue_totals`].
    pub fn queue_totals(&self) -> Result<QueueTotals, QueueError> {
        self.run_q(
            Lane::Ordinary,
            move |s| async move { s.queue_totals().await },
        )
    }

    /// Queue a rendered picture; see [`PackService::queue_add_picture`].
    ///
    /// # Errors
    /// See [`PackService::queue_add_picture`].
    pub fn queue_add_picture(&self, job: PictureJob) -> Result<QueueItemId, QueueError> {
        self.run_q(Lane::Mutation, move |s| async move {
            s.queue_add_picture(job).await
        })
    }

    /// Queue a label; see [`PackService::queue_add_label`] (a person's proof travels inside
    /// the request).
    ///
    /// # Errors
    /// See [`PackService::queue_add_label`].
    pub fn queue_add_label(&self, request: LabelRequest) -> Result<QueueItemId, QueueError> {
        self.run_q(Lane::Mutation, move |s| async move {
            s.queue_add_label(request).await
        })
    }

    /// Set the copies of a label or picture item.
    ///
    /// # Errors
    /// See [`PackService::queue_set_copies`].
    pub fn queue_set_copies(
        &self,
        item: &QueueItemId,
        copies: u32,
    ) -> Result<CopiesChange, QueueError> {
        let item = item.clone();
        self.run_q(Lane::Mutation, move |s| async move {
            s.queue_set_copies(&item, copies).await
        })
    }

    /// Note the label size a person loaded on a printer.
    ///
    /// # Errors
    /// See [`PackService::queue_note_loaded`].
    pub fn queue_note_loaded(
        &self,
        printer: &PrinterId,
        size: MediaSize,
    ) -> Result<(), QueueError> {
        let printer = printer.clone();
        self.run_q(Lane::Mutation, move |s| async move {
            s.queue_note_loaded(&printer, size).await
        })
    }

    /// Pause one printer group (the urgent lane).
    ///
    /// # Errors
    /// The worker cannot take the call.
    pub fn queue_pause_group(&self, printer: &PrinterId) -> Result<(), QueueError> {
        let printer = printer.clone();
        self.run_q(Lane::Urgent, move |s| async move {
            s.queue_pause_group(&printer).await
        })
    }

    /// Resume an item a restart left paused (contract item id).
    ///
    /// # Errors
    /// See [`PackService::queue_resume_item_by_id`].
    pub fn queue_resume_item_by_id(&self, item: &QueueItemId) -> Result<(), QueueError> {
        let item = item.clone();
        self.run_q(Lane::Mutation, move |s| async move {
            s.queue_resume_item_by_id(&item).await
        })
    }

    /// Remove every completed item.
    ///
    /// # Errors
    /// See [`PackService::queue_clear_done`].
    pub fn queue_clear_done(&self) -> Result<(), QueueError> {
        self.run_q(Lane::Mutation, move |s| async move {
            s.queue_clear_done().await
        })
    }

    /// Release `scope` once if `confirmation` is current; a stale token returns `Changed`.
    ///
    /// # Errors
    /// See [`PackService::queue_print_all_confirmed`].
    pub fn queue_print_all_confirmed(
        &self,
        scope: contract::PrintScope,
        confirmation: ConfirmationToken,
    ) -> Result<contract::ReleaseOutcome, QueueError> {
        self.run_q(Lane::Mutation, move |s| async move {
            s.queue_print_all_confirmed(scope, confirmation).await
        })
    }

    /// Continue a paused printer group once if `confirmation` is current.
    ///
    /// # Errors
    /// See [`PackService::queue_continue_group`].
    pub fn queue_continue_group(
        &self,
        printer: &PrinterId,
        confirmation: ConfirmationToken,
    ) -> Result<contract::ReleaseOutcome, QueueError> {
        let printer = printer.clone();
        self.run_q(Lane::Mutation, move |s| async move {
            s.queue_continue_group(&printer, confirmation).await
        })
    }

    /// The contract's events, forwarded by a task on the owned worker into a bounded channel
    /// of [`QUEUE_EVENT_BOUND`] events. A full channel (or a lagging broadcast) drops events
    /// and then delivers `Resync`, retried every `reyin::batch::RESYNC_RETRY` until there is
    /// room (read `queue_totals` and the lists again). The channel closes when the service
    /// shuts down or the handle is dropped. A dropped receiver is noticed at the next event
    /// or retry, when the forwarding task ends.
    ///
    /// # Errors
    /// A shut-down service, or a worker that cannot take the call.
    pub fn queue_events(&self) -> Result<std::sync::mpsc::Receiver<QueueEvent>, QueueError> {
        self.run_q(Lane::Ordinary, move |s| async move {
            s.queue_events_std(QUEUE_EVENT_BOUND)
        })
    }
}

/// Events a blocking queue subscriber can fall behind by before `Resync`.
pub const QUEUE_EVENT_BOUND: usize = 256;

impl Drop for BlockingPackService {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
