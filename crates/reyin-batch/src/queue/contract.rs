//! [`PrintQueueContract`] and [`NativeQueueOps`] for [`QueueService`] (decision D2: on
//! native builds this service is the one owner of the print queue).

use reyin_model::queue::{
    self as q, ConfirmationToken, CopiesChange as QCopiesChange, NativeQueueOps,
    PrintQueueContract, QueueCapabilities, QueueError, QueueEvents, QueueLimit, QueueRevision,
    QueueTotals, ReleaseOutcome as QOutcome,
};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

use super::*;

/// A pack or batch run to queue through [`NativeQueueOps::add_run`]: the plan and its start
/// options (as [`QueueService::add`] takes them).
#[non_exhaustive]
pub struct RunRequest {
    /// The plan.
    pub plan: PackPlan,
    /// The start options.
    pub opts: StartOptions,
}

impl RunRequest {
    /// A run request.
    pub fn new(plan: PackPlan, opts: StartOptions) -> Self {
        Self { plan, opts }
    }
}

impl fmt::Debug for RunRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunRequest").finish_non_exhaustive()
    }
}

/// Map a batch error onto the contract's errors: ids, limits and short reasons only (Q12).
pub(crate) fn queue_error(e: BatchError, item: Option<&QueueItemId>) -> QueueError {
    match e {
        BatchError::TooLarge { what, .. } => QueueError::TooLarge {
            limit: match what {
                "queue-items" | "queue-picture-items" => QueueLimit::Items,
                "queue-spool" | "queue-picture-spool" => QueueLimit::Spool,
                "queue-picture-copies" => QueueLimit::Copies,
                "queue-picture-bytes" => QueueLimit::PictureBytes,
                _ => QueueLimit::Prints,
            },
        },
        BatchError::InvalidSpec { field: "item" } if item.is_some() => QueueError::UnknownItem {
            item: item.cloned().unwrap_or_else(|| QueueItemId(String::new())),
        },
        BatchError::InvalidSpec {
            field: "picture-store",
        } => QueueError::Unsupported {
            feature: "pictures".into(),
        },
        BatchError::InvalidSpec { field } => QueueError::InvalidState {
            reason: field.to_owned(),
        },
        // A refusal of core is the item's state or an unsupported option, never a backend
        // failure: the code names it, no value.
        BatchError::Core(e) => {
            use reyin_model::ErrorCode as C;
            match e.code {
                C::EUnsupportedOption | C::EUnsupportedFormat => QueueError::Unsupported {
                    feature: e.code.as_str().to_owned(),
                },
                C::EInvalidDocument
                | C::EDocumentTooLarge
                | C::EPermissionRequired
                | C::EBatchState
                | C::ESecret
                | C::EInsecureChannel
                | C::EPrinterNotFound
                | C::EPrinterOffline => QueueError::InvalidState {
                    reason: e.code.as_str().to_owned(),
                },
                _ => QueueError::Backend {
                    message: e.code.as_str().to_owned(),
                },
            }
        }
        other => QueueError::Backend {
            message: format!("{:?}", other.code()),
        },
    }
}

fn backend(what: &str) -> QueueError {
    QueueError::Backend {
        message: what.to_owned(),
    }
}

fn state(s: ItemState) -> q::QueueItemState {
    match s {
        ItemState::Pending => q::QueueItemState::Pending,
        ItemState::AwaitingSecret => q::QueueItemState::AwaitingSecret,
        ItemState::Running => q::QueueItemState::Running,
        ItemState::Paused => q::QueueItemState::Paused,
        ItemState::Completed => q::QueueItemState::Completed,
        ItemState::Failed => q::QueueItemState::Failed,
        ItemState::Canceled => q::QueueItemState::Canceled,
        ItemState::NotResumable => q::QueueItemState::NotResumable,
    }
}

fn kind(k: QueueKind) -> q::QueueItemKind {
    match k {
        QueueKind::Label => q::QueueItemKind::Label,
        QueueKind::Batch => q::QueueItemKind::Batch,
        QueueKind::Pack => q::QueueItemKind::Pack,
        QueueKind::Picture => q::QueueItemKind::Picture,
    }
}

fn pause(p: &GroupPause) -> q::GroupPause {
    match p {
        GroupPause::User => q::GroupPause::User,
        GroupPause::Error => q::GroupPause::Error,
        GroupPause::MediaChange { item, size } => q::GroupPause::RollChange {
            item: item.into(),
            size: *size,
        },
        GroupPause::NeedsSecret { item } => q::GroupPause::NeedsSecret { item: item.into() },
    }
}

/// The contract's view of one item.
pub(crate) fn item_view(it: &QueueItem) -> q::QueueItem {
    let shares = it
        .shares
        .iter()
        .map(|s| q::QueueShare::new(s.printer.clone(), s.prints, state(s.state)).with_sent(s.sent))
        .collect();
    let mut v = q::QueueItem::new((&it.id).into(), kind(it.kind), &it.title, state(it.state))
        .with_copies(it.copies)
        .with_shares(shares)
        .with_secret(it.secret);
    if let Some(f) = &it.failure {
        v = v.with_failure(f.clone());
    }
    v
}

fn copies_change(gap: bool, note: Option<q::CounterNote>) -> QCopiesChange {
    let c = QCopiesChange::new().with_counter_gap(gap);
    match note {
        Some(n) => c.with_counter_note(n),
        None => c,
    }
}

impl QueueService {
    /// Whether a person's release is the one they were shown (Q1).
    fn current(st: &State, token: ConfirmationToken) -> bool {
        token.revision == QueueRevision(st.revision)
    }

    fn find(st: &State, item: &QueueItemId) -> Result<usize, QueueError> {
        st.items
            .iter()
            .position(|i| i.id.as_str() == item.as_str())
            .ok_or_else(|| QueueError::UnknownItem { item: item.clone() })
    }

    async fn ids_where(&self, keep: impl Fn(ItemState) -> bool) -> Result<Vec<ItemId>, QueueError> {
        Ok(self
            .list()
            .await
            .map_err(|e| queue_error(e, None))?
            .into_iter()
            .filter(|i| keep(i.state))
            .map(|i| i.id)
            .collect())
    }

    async fn remove_all(&self, ids: Vec<ItemId>) -> Result<(), QueueError> {
        for id in ids {
            match self.remove(&id).await {
                Ok(()) => {}
                // Gone meanwhile, or started meanwhile: a copy in flight finishes (Q6).
                Err(BatchError::InvalidSpec { .. }) => {}
                Err(e) => return Err(queue_error(e, Some(&(&id).into()))),
            }
        }
        Ok(())
    }
}

impl QueueService {
    /// What this owner supports (contract `capabilities`).
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub fn capabilities(&self) -> QueueCapabilities {
        let mut c = QueueCapabilities::all();
        // Decision: `confirm_native` is false. The queue opens no window; every release
        // needs a person's confirmation the host collects (a `ConfirmationToken`, or the
        // `release_confirmed` comparison), and the unconfirmed release exists only in
        // test builds.
        c.confirm_native = false;
        c
    }

    /// Queue a rendered picture (contract `add_picture`); `contains_secrets` keeps it in memory.
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub async fn add_picture(&self, job: PictureJob) -> Result<QueueItemId, QueueError> {
        // A picture with `contains_secrets` (the contract's default) is memory-only; any
        // other is stored and survives a restart.
        let secret = job.contains_secrets;
        self.add_picture_item(job, secret)
            .await
            .map(Into::into)
            .map_err(|e| queue_error(e, None))
    }

    /// Totals and the current revision (contract `totals`), as a `Send` future.
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub async fn totals(&self) -> Result<QueueTotals, QueueError> {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st)
            .await
            .map_err(|e| queue_error(e, None))?;
        let snap = Self::snapshot(&st);
        let mut t = QueueTotals::default();
        t.revision = QueueRevision(st.revision);
        t.items = snap.len();
        for it in &snap {
            let prints: u64 = it.shares.iter().map(|s| s.prints).sum();
            t.sent_prints += it.sent;
            if !it.state.ended() {
                t.pending_prints += prints.saturating_sub(it.sent);
            }
            if it.state == ItemState::Failed {
                t.failed += 1;
            }
        }
        Ok(t)
    }

    /// Remove every completed item (contract `clear_done`).
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub async fn clear_done(&self) -> Result<(), QueueError> {
        let ids = self.ids_where(|s| s == ItemState::Completed).await?;
        self.remove_all(ids).await
    }

    /// Pause one printer group and withdraw its unused releases (contract `pause_group`, Q6).
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub async fn pause_group(&self, printer: &PrinterId) -> Result<(), QueueError> {
        let mut st = self.inner.state.lock().await;
        // Every release not yet used on this printer is withdrawn (Q6).
        for it in &mut st.items {
            if !it.released || matches!(it.body, Body::Picture(_)) {
                it.armed.remove(printer);
            }
        }
        let g = st.groups.entry(printer.clone()).or_default();
        if g.pause.is_none() {
            g.pause = Some(GroupPause::User);
        }
        self.touch(&mut st);
        drop(st);
        self.emit(QueueEvent::GroupStateChanged {
            printer: printer.clone(),
        });
        Ok(())
    }

    /// Release the items of `scope` if `confirmation` names the current revision (contract
    /// `print_all`, Q1); a stale token releases nothing and returns `Changed`.
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub async fn print_all_confirmed(
        &self,
        scope: q::PrintScope,
        confirmation: ConfirmationToken,
    ) -> Result<QOutcome, QueueError> {
        // `PrintScope` is `#[non_exhaustive]` in another crate, so a wildcard is required:
        // an unknown scope is refused, never widened to all printers.
        let scope = match scope {
            q::PrintScope::All => PrintScope::All,
            q::PrintScope::Printer(p) => PrintScope::Printer(p),
            _ => {
                return Err(QueueError::Unsupported {
                    feature: "scope".into(),
                });
            }
        };
        {
            let mut st = self.inner.state.lock().await;
            self.refresh(&mut st)
                .await
                .map_err(|e| queue_error(e, None))?;
            if !Self::current(&st, confirmation) {
                return Ok(QOutcome::Changed);
            }
            let in_scope = |p: &PrinterId| match &scope {
                PrintScope::All => true,
                PrintScope::Printer(x) => x == p,
            };
            // Failed pictures in scope are retried, keeping the copies sent (Q16); their
            // printer's error pause is acknowledged by this release.
            let mut retried: BTreeSet<PrinterId> = BTreeSet::new();
            for it in &mut st.items {
                if it.state == ItemState::Failed
                    && let Body::Picture(p) = &it.body
                    && in_scope(&p.printer)
                {
                    retried.insert(p.printer.clone());
                    Self::retry_picture(it);
                }
            }
            for p in &retried {
                if let Some(g) = st.groups.get_mut(p)
                    && g.pause == Some(GroupPause::Error)
                {
                    g.pause = None;
                }
            }
            Self::arm(&mut st, &scope);
            self.touch(&mut st);
        }
        self.pump().await.map_err(|e| queue_error(e, None))?;
        Ok(QOutcome::Released)
    }

    /// Continue a paused printer group if `confirmation` is current (contract `continue_group`).
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub async fn continue_group(
        &self,
        printer: &PrinterId,
        confirmation: ConfirmationToken,
    ) -> Result<QOutcome, QueueError> {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st)
            .await
            .map_err(|e| queue_error(e, None))?;
        if !Self::current(&st, confirmation) {
            return Ok(QOutcome::Changed);
        }
        self.resume_locked(st, printer)
            .await
            .map_err(|e| queue_error(e, None))?;
        Ok(QOutcome::Released)
    }

    /// Note the label size a person loaded on a printer (contract `note_loaded`).
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub async fn note_loaded(
        &self,
        printer: &PrinterId,
        size: MediaSize,
    ) -> Result<(), QueueError> {
        let mut st = self.inner.state.lock().await;
        st.groups.entry(printer.clone()).or_default().last_media = Some(Some(size));
        Ok(())
    }

    /// Set the copies of a label or picture item (contract `set_copies`, Q7).
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub async fn set_item_copies(
        &self,
        item: &QueueItemId,
        copies: u32,
    ) -> Result<QCopiesChange, QueueError> {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st)
            .await
            .map_err(|e| queue_error(e, None))?;
        let i = Self::find(&st, item)?;
        let limits = st.limits;
        match &st.items[i].body {
            Body::Picture(_) => {}
            Body::Label { .. } => {
                drop(st);
                let change = QueueService::set_copies(self, &item.into(), copies)
                    .await
                    .map_err(|e| match e {
                        BatchError::InvalidSpec { field: "copies" } => QueueError::InvalidState {
                            reason: "copies".into(),
                        },
                        e => queue_error(e, Some(item)),
                    })?;
                return Ok(copies_change(
                    change.counter_gap,
                    change
                        .counter_gap
                        .then_some(q::CounterNote::AssignedWhenAdded),
                ));
            }
            _ => {
                return Err(QueueError::InvalidState {
                    reason: "a run has no copies".into(),
                });
            }
        }
        let others: u64 = st
            .items
            .iter()
            .enumerate()
            .filter(|(j, o)| *j != i && !o.state.ended())
            .map(|(_, o)| o.prints)
            .sum();
        let store = self.inner.picture_store.get().cloned();
        let it = &mut st.items[i];
        // A failed picture can change its copies before a retry (Q7, Q16).
        if matches!(
            it.state,
            ItemState::Running | ItemState::Paused | ItemState::Completed | ItemState::Canceled
        ) {
            return Err(QueueError::InvalidState {
                reason: "item started or ended".into(),
            });
        }
        let Body::Picture(p) = &mut it.body else {
            return Err(backend("kind"));
        };
        if u64::from(copies) < p.sent() {
            return Err(QueueError::CopiesBelowSent {
                asked: copies,
                sent: p.sent(),
            });
        }
        if !PICTURE_COPIES.contains(&copies) {
            return Err(QueueError::TooLarge {
                limit: QueueLimit::Copies,
            });
        }
        if others.saturating_add(u64::from(copies)) > limits.prints {
            return Err(QueueError::TooLarge {
                limit: QueueLimit::Prints,
            });
        }
        if p.copies == copies {
            return Ok(copies_change(false, None));
        }
        let (old_copies, old_prints) = (p.copies, it.prints);
        p.copies = copies;
        it.prints = u64::from(copies);
        if let Some(stem) = p.stored.clone()
            && !Self::write_record(
                store.as_deref(),
                &stem,
                &it.title,
                it.seq,
                it.failure.as_deref(),
                p,
                None,
            )
            .await
        {
            // Nothing changed: the record still says the old copies.
            p.copies = old_copies;
            it.prints = old_prints;
            return Err(backend("store"));
        }
        it.armed.clear();
        if p.sent() == u64::from(copies) {
            p.done = true;
            p.png = Bytes::new();
            it.state = ItemState::Completed;
            it.failure = None;
            it.waiting_since = None;
        }
        self.touch(&mut st);
        drop(st);
        self.emit_changed().await;
        Ok(copies_change(false, None))
    }

    /// Queue a label with the contract's error (`NativeQueueOps::add_label`).
    ///
    /// The `Send` form of the `NativeQueueOps` operation; the trait implementation delegates
    /// here.
    pub async fn add_label_contract(
        &self,
        request: LabelRequest,
    ) -> Result<QueueItemId, QueueError> {
        QueueService::add_label(self, request)
            .await
            .map(Into::into)
            .map_err(|e| queue_error(e, None))
    }

    /// Resume an item a restart left paused, with the contract's error.
    ///
    /// The `Send` form of the `PrintQueueContract::resume_item` operation; the trait
    /// implementation delegates here.
    pub async fn resume_item_contract(&self, item: &QueueItemId) -> Result<(), QueueError> {
        QueueService::resume_item(self, &item.into())
            .await
            .map_err(|e| queue_error(e, Some(item)))
    }

    /// The contract's events (ids and counts only) as a broadcast receiver, so a `Send`
    /// caller can forward them; a lagging receiver should read the queue again (Q17).
    ///
    /// The `Send` form of the `PrintQueueContract` operation (whose futures are not
    /// `Send`); the trait implementation delegates here.
    pub fn contract_events(&self) -> broadcast::Receiver<q::QueueEvent> {
        self.inner.contract_events.subscribe()
    }
}

#[async_trait::async_trait(?Send)]
impl PrintQueueContract for QueueService {
    fn capabilities(&self) -> QueueCapabilities {
        QueueService::capabilities(self)
    }

    async fn add_picture(&self, job: PictureJob) -> Result<QueueItemId, QueueError> {
        QueueService::add_picture(self, job).await
    }

    async fn list(&self) -> Result<Vec<q::QueueItem>, QueueError> {
        let items = QueueService::list(self)
            .await
            .map_err(|e| queue_error(e, None))?;
        Ok(items.iter().map(item_view).collect())
    }

    async fn groups(&self) -> Result<Vec<q::QueueGroup>, QueueError> {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st)
            .await
            .map_err(|e| queue_error(e, None))?;
        let snap = Self::snapshot(&st);
        let groups = self.groups_of(&st, &snap).await;
        let mut out = Vec::with_capacity(groups.len());
        for g in groups {
            let gs = match &g.state {
                GroupState::Paused(p) => q::GroupState::Paused { pause: pause(p) },
                GroupState::Running => {
                    // Running only while something is released (armed or printing) here.
                    let busy = st.items.iter().any(|it| {
                        Self::printers_of(it).contains(&g.printer)
                            && ((it.armed.contains(&g.printer) && !it.released)
                                || it.state == ItemState::Running)
                    });
                    if busy {
                        q::GroupState::Running
                    } else {
                        q::GroupState::Idle
                    }
                }
            };
            let items = g.items.iter().map(|(id, _)| id.into()).collect();
            out.push(q::QueueGroup::new(g.printer.clone(), gs, items));
        }
        Ok(out)
    }

    async fn totals(&self) -> Result<QueueTotals, QueueError> {
        QueueService::totals(self).await
    }

    async fn move_item(
        &self,
        item: &QueueItemId,
        before: Option<&QueueItemId>,
    ) -> Result<(), QueueError> {
        {
            let st = self.inner.state.lock().await;
            let i = Self::find(&st, item)?;
            if let Some(b) = before {
                let j = Self::find(&st, b)?;
                let mine = Self::printers_of(&st.items[i]);
                let theirs = Self::printers_of(&st.items[j]);
                if !mine.iter().any(|p| theirs.contains(p)) {
                    return Err(QueueError::InvalidState {
                        reason: "before is in another printer group".into(),
                    });
                }
            }
        }
        let before: Option<ItemId> = before.map(Into::into);
        QueueService::move_item(self, &item.into(), before.as_ref())
            .await
            .map_err(|e| match e {
                BatchError::InvalidSpec {
                    field: "item-started",
                } => QueueError::InvalidState {
                    reason: "item started".into(),
                },
                e => queue_error(e, Some(item)),
            })
    }

    async fn set_copies(
        &self,
        item: &QueueItemId,
        copies: u32,
    ) -> Result<QCopiesChange, QueueError> {
        QueueService::set_item_copies(self, item, copies).await
    }

    async fn remove(&self, item: &QueueItemId) -> Result<(), QueueError> {
        QueueService::remove(self, &item.into())
            .await
            .map_err(|e| match e {
                BatchError::InvalidSpec {
                    field: "item-started",
                } => QueueError::InvalidState {
                    reason: "item in flight".into(),
                },
                e => queue_error(e, Some(item)),
            })
    }

    async fn clear(&self) -> Result<(), QueueError> {
        QueueService::clear(self)
            .await
            .map_err(|error| queue_error(error, None))
    }

    async fn clear_done(&self) -> Result<(), QueueError> {
        QueueService::clear_done(self).await
    }

    async fn pause_all(&self) -> Result<(), QueueError> {
        QueueService::pause_all(self).await;
        Ok(())
    }

    async fn pause_group(&self, printer: &PrinterId) -> Result<(), QueueError> {
        QueueService::pause_group(self, printer).await
    }

    async fn resume_item(&self, item: &QueueItemId) -> Result<(), QueueError> {
        QueueService::resume_item_contract(self, item).await
    }

    async fn print_all(
        &self,
        scope: q::PrintScope,
        confirmation: ConfirmationToken,
    ) -> Result<QOutcome, QueueError> {
        QueueService::print_all_confirmed(self, scope, confirmation).await
    }

    async fn continue_group(
        &self,
        printer: &PrinterId,
        confirmation: ConfirmationToken,
    ) -> Result<QOutcome, QueueError> {
        QueueService::continue_group(self, printer, confirmation).await
    }

    async fn note_loaded(&self, printer: &PrinterId, size: MediaSize) -> Result<(), QueueError> {
        QueueService::note_loaded(self, printer, size).await
    }

    fn events(&self) -> QueueEvents {
        let rx = self.inner.contract_events.subscribe();
        // A lagging subscriber reads the queue again (Q17).
        Box::pin(BroadcastStream::new(rx).map(|r| r.unwrap_or(q::QueueEvent::Resync)))
    }
}

#[async_trait::async_trait(?Send)]
impl NativeQueueOps for QueueService {
    type LabelRequest = LabelRequest;
    type RunRequest = RunRequest;
    type Secret = SecretText;

    async fn add_label(&self, request: LabelRequest) -> Result<QueueItemId, QueueError> {
        QueueService::add_label_contract(self, request).await
    }

    async fn add_run(&self, request: RunRequest) -> Result<QueueItemId, QueueError> {
        self.add(request.plan, request.opts)
            .await
            .map(Into::into)
            .map_err(|e| queue_error(e, None))
    }

    async fn supply_secret(
        &self,
        item: &QueueItemId,
        member: &str,
        key: &str,
        value: SecretText,
    ) -> Result<(), QueueError> {
        QueueService::supply_secret(self, &item.into(), member, key, value)
            .await
            .map_err(|e| queue_error(e, Some(item)))
    }

    async fn confirm_secret_transport(&self, item: &QueueItemId) -> Result<(), QueueError> {
        QueueService::confirm_secret_transport(self, &item.into())
            .await
            .map_err(|e| queue_error(e, Some(item)))
    }
}
