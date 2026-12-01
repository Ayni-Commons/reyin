//! The store of flow definitions and the audit log row type.

use std::collections::VecDeque;
use std::sync::Mutex;

use super::{Actor, BoxFuture, RunId, StoreError, Timestamp};
use crate::ids::FlowId;
use crate::limits;
use crate::model::FlowDef;

/// What an audit row records. Only ids, names, revisions and codes are ever recorded,
/// never a payload or a parameter value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AuditKind {
    /// A revision was stored.
    FlowPut,
    /// A flow was enabled.
    FlowEnabled,
    /// A flow was disabled.
    FlowDisabled,
    /// A flow was deleted.
    FlowDeleted,
    /// A run was created.
    RunCreated,
    /// A run was confirmed after a print cap.
    RunConfirmed,
    /// A run was cancelled.
    RunCancelled,
    /// A run needs a person's decision.
    NeedsDecision,
    /// A print cap, the per-event ceiling or the source bucket stopped a run (`detail`
    /// says which).
    CapHit,
    /// A run waits for a local confirmation (`detail` says why).
    RunAwaitingConfirmation,
    /// The engine was paused.
    EnginePaused,
    /// The engine was resumed.
    EngineResumed,
    /// A connection was quarantined (by hand or automatically).
    ConnectionQuarantined,
    /// A connection was released from quarantine.
    ConnectionReleased,
    /// `prune` removed run history (counts only, never content).
    HistoryPurged,
    /// A run was put back to work after a restart (`detail` says how).
    RunRecovered,
    /// An interrupted run was ended because nobody decided in time.
    DecisionExpired,
    /// A person decided what to do with an `Interrupted` run (`detail` is `retry` or
    /// `skip`).
    DecisionRecorded,
    /// A `notify` step to `local` raised a notice (`detail` is the level: `info`, `warn` or
    /// `error`; the text is never recorded).
    LocalNotice,
}

/// One audit row.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuditEvent {
    /// When.
    pub at: Timestamp,
    /// What.
    pub kind: AuditKind,
    /// Who.
    pub actor: Actor,
    /// The flow, if any.
    pub flow: Option<FlowId>,
    /// The run, if any.
    pub run: Option<RunId>,
    /// The revision, if any.
    pub revision: Option<u32>,
    /// A fixed code that says why (for example `over_event_ceiling`); never a value.
    pub detail: Option<&'static str>,
    /// The connection alias, if the row is about one.
    pub connection: Option<String>,
}

impl AuditEvent {
    /// A row without flow, run or revision.
    #[must_use]
    pub fn new(at: Timestamp, kind: AuditKind, actor: Actor) -> Self {
        Self {
            at,
            kind,
            actor,
            flow: None,
            run: None,
            revision: None,
            detail: None,
            connection: None,
        }
    }
}

/// A filter for audit rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuditFilter {
    /// Only this flow.
    pub flow: Option<FlowId>,
    /// Only this run.
    pub run: Option<RunId>,
    /// At most this many rows (0 means [`limits::MAX_LIST_ROWS`]).
    pub limit: usize,
}

impl AuditFilter {
    /// A filter that matches every row.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Only this flow.
    #[must_use]
    pub fn flow(mut self, flow: FlowId) -> Self {
        self.flow = Some(flow);
        self
    }

    /// Only this run.
    #[must_use]
    pub fn run(mut self, run: RunId) -> Self {
        self.run = Some(run);
        self
    }

    /// At most this many rows.
    #[must_use]
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }
}

/// A bounded in-memory audit log, shared by the in-memory stores so that a flow change
/// and its audit row land in one place. Holds at most [`limits::MEMORY_MAX_AUDIT`]
/// rows; the oldest are dropped.
#[derive(Debug, Default)]
pub struct AuditLog {
    rows: Mutex<VecDeque<AuditEvent>>,
}

impl AuditLog {
    /// An empty log.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a row.
    pub fn append(&self, e: AuditEvent) {
        let mut rows = self
            .rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if rows.len() >= limits::MEMORY_MAX_AUDIT {
            rows.pop_front();
        }
        rows.push_back(e);
    }

    /// Rows that match, newest first.
    #[must_use]
    pub fn list(&self, f: &AuditFilter) -> Vec<AuditEvent> {
        let limit = if f.limit == 0 {
            limits::MAX_LIST_ROWS
        } else {
            f.limit.min(limits::MAX_LIST_ROWS)
        };
        let rows = self
            .rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rows.iter()
            .rev()
            .filter(|e| f.flow.as_ref().is_none_or(|x| e.flow.as_ref() == Some(x)))
            .filter(|e| f.run.as_ref().is_none_or(|x| e.run.as_ref() == Some(x)))
            .take(limit)
            .cloned()
            .collect()
    }

    /// Removes rows older than `before`; returns how many.
    pub fn prune(&self, before: Timestamp) -> usize {
        self.prune_keeping(before, 0, usize::MAX)
    }

    /// Removes rows older than `before`, but never a flow's newest `keep` rows, and at
    /// most `max` rows; returns how many.
    pub fn prune_keeping(&self, before: Timestamp, keep: usize, max: usize) -> usize {
        let mut rows = self
            .rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut seen: std::collections::HashMap<Option<FlowId>, usize> =
            std::collections::HashMap::new();
        // Newest first, so the first `keep` rows of a flow are the ones to protect.
        let mut protect = vec![false; rows.len()];
        for (i, e) in rows.iter().enumerate().rev() {
            let c = seen.entry(e.flow.clone()).or_default();
            if e.flow.is_some() && *c < keep {
                protect[i] = true;
            }
            *c += 1;
        }
        let mut removed = 0;
        let mut i = 0;
        rows.retain(|e| {
            let drop_it = e.at < before && !protect[i] && removed < max;
            i += 1;
            if drop_it {
                removed += 1;
            }
            !drop_it
        });
        removed
    }
}

/// A stored flow revision.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct StoredFlow {
    /// The definition.
    pub def: FlowDef,
    /// Whether the flow may start runs. A stored flow starts disabled.
    pub enabled: bool,
    /// SHA-256 of the canonical definition.
    pub definition_hash: [u8; 32],
}

impl StoredFlow {
    /// A stored flow, for a store that reads one back. The store must have checked that
    /// `definition_hash` is the hash of `def`.
    #[must_use]
    pub fn new(def: FlowDef, enabled: bool, definition_hash: [u8; 32]) -> Self {
        Self {
            def,
            enabled,
            definition_hash,
        }
    }
}

/// The store of flow definitions. Keeps the current and the previous revision of each
/// flow only. Every call that changes something appends an audit row in the same
/// transaction.
pub trait FlowStore: Send + Sync {
    /// Stores a revision (checking it again with [`crate::validate`]; a definition that
    /// has errors is [`StoreError::Invalid`]). The revision must be greater than the
    /// stored one ([`StoreError::Conflict`] otherwise). The flow is left **disabled**.
    fn put_revision<'a>(
        &'a self,
        def: FlowDef,
        actor: &'a Actor,
    ) -> BoxFuture<'a, Result<StoredFlow, StoreError>>;

    /// A revision (the current one when `revision` is `None`); only the current and the
    /// previous revision exist.
    fn get<'a>(
        &'a self,
        id: &'a FlowId,
        revision: Option<u32>,
    ) -> BoxFuture<'a, Result<Option<StoredFlow>, StoreError>>;

    /// The current revision of every flow, at most [`limits::MEMORY_MAX_FLOWS`].
    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<StoredFlow>, StoreError>>;

    /// Enables or disables a flow ([`StoreError::NotFound`] when unknown).
    fn set_enabled<'a>(
        &'a self,
        id: &'a FlowId,
        enabled: bool,
        actor: &'a Actor,
    ) -> BoxFuture<'a, Result<(), StoreError>>;

    /// Deletes a flow and its revisions ([`StoreError::NotFound`] when unknown).
    fn delete<'a>(
        &'a self,
        id: &'a FlowId,
        actor: &'a Actor,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
}
