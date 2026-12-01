use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use super::lock;
use crate::ids::FlowId;
use crate::limits;
use crate::ports::run::check_keys;
use crate::ports::{
    AuditEvent, AuditFilter, AuditLog, BatchRef, BoxFuture, ClaimOutcome, EventVersion,
    LedgerWindow, NewRun, PruneCutoffs, PruneReport, RunContext, RunFailure, RunFilter, RunId,
    RunInfo, RunState, RunStore, StepInfo, StoreError, Timestamp,
};

type Key = (FlowId, String);

#[derive(Clone)]
struct Claim {
    run: RunId,
    at: Timestamp,
}

#[derive(Clone)]
struct Applied {
    version: Option<EventVersion>,
    run: RunId,
    at: Timestamp,
}

#[derive(Default)]
struct State {
    runs: HashMap<RunId, RunInfo>,
    claims: HashMap<Key, Claim>,
    applied: HashMap<Key, Applied>,
    contexts: HashMap<RunId, RunContext>,
    ledger: Vec<(FlowId, Timestamp, i64)>,
}

enum Undo {
    Run(RunId),
    Claim(Key, Option<Claim>),
    Applied(Key, Option<Applied>),
    Context(RunId),
}

/// A transaction over the state: every change is logged, and unless `commit` is called
/// (an error, a panic or a dropped future) the drop restores the old state.
struct Txn<'a> {
    st: &'a mut State,
    undo: Vec<Undo>,
    done: bool,
}

impl<'a> Txn<'a> {
    fn new(st: &'a mut State) -> Self {
        Self {
            st,
            undo: Vec::new(),
            done: false,
        }
    }

    fn insert_run(&mut self, info: RunInfo) {
        self.undo.push(Undo::Run(info.id.clone()));
        self.st.runs.insert(info.id.clone(), info);
    }

    fn set_applied(&mut self, k: Key, a: Applied) {
        let old = self.st.applied.insert(k.clone(), a);
        self.undo.push(Undo::Applied(k, old));
    }

    fn set_context(&mut self, id: RunId, c: RunContext) {
        self.undo.push(Undo::Context(id.clone()));
        self.st.contexts.insert(id, c);
    }

    fn set_claim(&mut self, k: Key, c: Claim) {
        let old = self.st.claims.insert(k.clone(), c);
        self.undo.push(Undo::Claim(k, old));
    }

    fn commit(mut self) {
        self.done = true;
    }
}

impl Drop for Txn<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        while let Some(u) = self.undo.pop() {
            match u {
                Undo::Run(id) => {
                    self.st.runs.remove(&id);
                }
                Undo::Context(id) => {
                    self.st.contexts.remove(&id);
                }
                Undo::Claim(k, old) => match old {
                    Some(c) => {
                        self.st.claims.insert(k, c);
                    }
                    None => {
                        self.st.claims.remove(&k);
                    }
                },
                Undo::Applied(k, old) => match old {
                    Some(a) => {
                        self.st.applied.insert(k, a);
                    }
                    None => {
                        self.st.applied.remove(&k);
                    }
                },
            }
        }
    }
}

/// A point inside `begin_run_claiming` where a test can make the call fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClaimStage {
    /// After the run row was written.
    AfterRun,
    /// After the applied-version row was written.
    AfterApplied,
    /// After the claim was written.
    AfterClaim,
    /// After everything was written, just before the commit.
    BeforeCommit,
}

/// How an injected failure happens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailMode {
    /// The call returns `StoreError::Unavailable`.
    Error,
    /// The call panics (a crash while the store lock is held).
    Panic,
}

/// The sizes of a store, for tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StoreSnapshot {
    /// Runs.
    pub runs: usize,
    /// Dedupe claims.
    pub claims: usize,
    /// Applied-version rows.
    pub applied: usize,
    /// Resume contexts.
    pub contexts: usize,
}

/// A run store in memory. One lock covers the whole state and no `await` happens inside
/// it, so each call is atomic: two concurrent claims with the same key cannot both win,
/// a dropped future either did everything or nothing, and a failure or a panic half way
/// through `begin_run_claiming` leaves no claim without a run (see the failure points).
pub struct MemoryRunStore {
    state: Mutex<State>,
    audit: Arc<AuditLog>,
    failpoint: Mutex<Option<(ClaimStage, FailMode)>>,
}

impl std::fmt::Debug for MemoryRunStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryRunStore")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

impl Default for MemoryRunStore {
    fn default() -> Self {
        Self::new()
    }
}

fn limit(n: usize) -> usize {
    if n == 0 {
        limits::MAX_LIST_ROWS
    } else {
        n.min(limits::MAX_LIST_ROWS)
    }
}

impl MemoryRunStore {
    /// An empty store with its own audit log.
    #[must_use]
    pub fn new() -> Self {
        Self::with_audit(Arc::new(AuditLog::new()))
    }

    /// An empty store that writes audit rows to a shared log.
    #[must_use]
    pub fn with_audit(audit: Arc<AuditLog>) -> Self {
        Self {
            state: Mutex::new(State::default()),
            audit,
            failpoint: Mutex::new(None),
        }
    }

    /// The audit log.
    #[must_use]
    pub fn audit(&self) -> Arc<AuditLog> {
        Arc::clone(&self.audit)
    }

    /// Makes the next `begin_run_claiming` that reaches `stage` fail (once).
    pub fn fail_at(&self, stage: ClaimStage, mode: FailMode) {
        *lock(&self.failpoint) = Some((stage, mode));
    }

    /// The sizes of the store.
    #[must_use]
    pub fn snapshot(&self) -> StoreSnapshot {
        let s = self.st();
        StoreSnapshot {
            runs: s.runs.len(),
            claims: s.claims.len(),
            applied: s.applied.len(),
            contexts: s.contexts.len(),
        }
    }

    /// Checks the rules every state must follow: each claim and each applied version
    /// names an existing run of the same flow, and each context belongs to a run that is
    /// not terminal.
    ///
    /// # Errors
    ///
    /// A fixed sentence naming the rule that failed.
    pub fn check_invariants(&self) -> Result<(), &'static str> {
        let s = self.st();
        if s.claims
            .iter()
            .any(|(k, c)| s.runs.get(&c.run).is_none_or(|r| r.flow != k.0))
        {
            return Err("a claim has no run");
        }
        if s.applied
            .iter()
            .any(|(k, a)| s.runs.get(&a.run).is_none_or(|r| r.flow != k.0))
        {
            return Err("an applied version has no run");
        }
        if s.contexts
            .keys()
            .any(|id| s.runs.get(id).is_none_or(|r| r.state.is_terminal()))
        {
            return Err("a context outlived its run");
        }
        Ok(())
    }

    fn st(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn hit(&self, stage: ClaimStage) -> Result<(), StoreError> {
        let mut fp = lock(&self.failpoint);
        if let Some((s, mode)) = *fp
            && s == stage
        {
            *fp = None;
            drop(fp);
            return match mode {
                FailMode::Error => Err(StoreError::Unavailable),
                FailMode::Panic => panic!("injected crash in the in-memory run store"),
            };
        }
        Ok(())
    }

    fn claim(
        &self,
        flow: &FlowId,
        dedupe: Option<&str>,
        business: Option<&str>,
        version: Option<EventVersion>,
        new_run: NewRun,
    ) -> Result<ClaimOutcome, StoreError> {
        if *flow != new_run.flow {
            return Err(StoreError::Invalid { what: "flow" });
        }
        check_keys(dedupe, business)?;
        if version.is_some() && business.is_none() {
            // A version means something only next to a business key.
            return Err(StoreError::Invalid {
                what: "version without business key",
            });
        }
        new_run.check()?;
        let mut guard = self.st();
        let st = &mut *guard;
        if st.runs.contains_key(&new_run.id) {
            return Err(StoreError::Conflict);
        }
        if st.runs.len() >= limits::MEMORY_MAX_RUNS {
            return Err(StoreError::Full);
        }
        let dkey = dedupe.map(|d| (flow.clone(), d.to_owned()));
        if let Some(k) = &dkey
            && let Some(c) = st.claims.get(k)
            && st.runs.contains_key(&c.run)
        {
            return Ok(ClaimOutcome::Existing(c.run.clone()));
        }
        let bkey = business.map(|b| (flow.clone(), b.to_owned()));
        if let Some(k) = &bkey
            && let Some(a) = st.applied.get(k)
        {
            match (version, a.version) {
                (Some(v), Some(s)) if v > s => {}
                _ => return Ok(ClaimOutcome::Stale),
            }
        }
        let (id, at) = (new_run.id.clone(), new_run.created_at);
        let context = new_run.context.clone();
        let mut tx = Txn::new(st);
        tx.insert_run(info_of(new_run));
        self.hit(ClaimStage::AfterRun)?;
        if let Some(c) = context {
            // The resume context goes in the claim's own transaction (HK-I10).
            tx.set_context(id.clone(), c);
        }
        if let Some(k) = bkey {
            tx.set_applied(
                k,
                Applied {
                    version,
                    run: id.clone(),
                    at,
                },
            );
            self.hit(ClaimStage::AfterApplied)?;
        }
        if let Some(k) = dkey {
            tx.set_claim(
                k,
                Claim {
                    run: id.clone(),
                    at,
                },
            );
            self.hit(ClaimStage::AfterClaim)?;
        }
        self.hit(ClaimStage::BeforeCommit)?;
        tx.commit();
        Ok(ClaimOutcome::Created(id))
    }
}

fn info_of(n: NewRun) -> RunInfo {
    RunInfo::queued(n)
}

impl RunStore for MemoryRunStore {
    fn begin_run_claiming<'a>(
        &'a self,
        flow_id: &'a FlowId,
        dedupe_key: Option<&'a str>,
        business_key: Option<&'a str>,
        version: Option<EventVersion>,
        new_run: NewRun,
    ) -> BoxFuture<'a, Result<ClaimOutcome, StoreError>> {
        // All work happens at the first poll, with no `await` inside, so the call is one
        // atomic step: a future dropped before it is polled has done nothing.
        Box::pin(async move { self.claim(flow_id, dedupe_key, business_key, version, new_run) })
    }

    fn set_run_state<'a>(
        &'a self,
        run: &'a RunId,
        state: RunState,
        at: Timestamp,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            if state.is_terminal() {
                return Err(StoreError::Invalid { what: "state" });
            }
            let mut g = self.st();
            let r = g.runs.get_mut(run).ok_or(StoreError::NotFound)?;
            if r.state.is_terminal() {
                return Err(StoreError::Conflict);
            }
            if state == RunState::Running && r.started_at.is_none() {
                r.started_at = Some(at);
            }
            r.state = state;
            r.state_at = at;
            Ok(())
        })
    }

    fn update_step<'a>(
        &'a self,
        run: &'a RunId,
        step: StepInfo,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let ok = step.attempts.len() <= 5
                && step
                    .output_excerpt
                    .as_ref()
                    .is_none_or(|v| crate::ports::payload_fits(v, limits::MAX_EXCERPT_BYTES));
            if !ok {
                return Err(StoreError::Invalid { what: "step" });
            }
            let mut g = self.st();
            let r = g.runs.get_mut(run).ok_or(StoreError::NotFound)?;
            if r.state.is_terminal() {
                return Err(StoreError::Conflict);
            }
            if let Some(s) = r.steps.iter_mut().find(|s| s.id == step.id) {
                *s = step;
            } else if r.steps.len() < *limits::STEPS.end() {
                r.steps.push(step);
            } else {
                return Err(StoreError::Invalid { what: "step" });
            }
            Ok(())
        })
    }

    fn finish_run<'a>(
        &'a self,
        run: &'a RunId,
        state: RunState,
        failure: Option<RunFailure>,
        prints: u32,
        batches: Vec<BatchRef>,
        at: Timestamp,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            if !state.is_terminal() || batches.len() > 100 {
                return Err(StoreError::Invalid { what: "state" });
            }
            let mut g = self.st();
            let st = &mut *g;
            let r = st.runs.get_mut(run).ok_or(StoreError::NotFound)?;
            if r.state.is_terminal() {
                return Err(StoreError::Conflict);
            }
            r.state = state;
            r.state_at = at;
            r.failure = failure;
            r.prints = prints;
            r.batches = batches;
            r.ended_at = Some(at);
            // The context goes in the same step; the claim and applied version stay.
            st.contexts.remove(run);
            Ok(())
        })
    }

    fn get_run<'a>(&'a self, run: &'a RunId) -> BoxFuture<'a, Result<Option<RunInfo>, StoreError>> {
        Box::pin(async move { Ok(self.st().runs.get(run).cloned()) })
    }

    fn list_runs<'a>(
        &'a self,
        filter: &'a RunFilter,
    ) -> BoxFuture<'a, Result<Vec<RunInfo>, StoreError>> {
        Box::pin(async move {
            let g = self.st();
            let mut v: Vec<&RunInfo> = g
                .runs
                .values()
                .filter(|r| filter.flow.as_ref().is_none_or(|f| &r.flow == f))
                .filter(|r| filter.state.is_none_or(|s| r.state == s))
                .collect();
            v.sort_by(|a, b| (b.created_at, &b.id).cmp(&(a.created_at, &a.id)));
            Ok(v.into_iter().take(limit(filter.limit)).cloned().collect())
        })
    }

    fn save_context<'a>(
        &'a self,
        run: &'a RunId,
        ctx: RunContext,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            ctx.check()?;
            let mut g = self.st();
            let r = g.runs.get(run).ok_or(StoreError::NotFound)?;
            if r.state.is_terminal() {
                return Err(StoreError::Conflict);
            }
            g.contexts.insert(run.clone(), ctx);
            Ok(())
        })
    }

    fn load_context<'a>(
        &'a self,
        run: &'a RunId,
    ) -> BoxFuture<'a, Result<Option<RunContext>, StoreError>> {
        Box::pin(async move { Ok(self.st().contexts.get(run).cloned()) })
    }

    fn ledger_add<'a>(
        &'a self,
        flow: &'a FlowId,
        at: Timestamp,
        delta: i64,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let mut g = self.st();
            if g.ledger.len() >= limits::MEMORY_MAX_LEDGER {
                return Err(StoreError::Full);
            }
            g.ledger.push((flow.clone(), at, delta));
            Ok(())
        })
    }

    fn ledger_sum<'a>(
        &'a self,
        flow: Option<&'a FlowId>,
        window: LedgerWindow,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let g = self.st();
            let sum: i128 = g
                .ledger
                .iter()
                .filter(|(f, at, _)| {
                    flow.is_none_or(|x| x == f) && *at >= window.since && *at < window.until
                })
                .map(|(_, _, d)| i128::from(*d))
                .sum();
            Ok(u64::try_from(sum.max(0)).unwrap_or(u64::MAX))
        })
    }

    fn append_audit<'a>(&'a self, event: AuditEvent) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            self.audit.append(event);
            Ok(())
        })
    }

    fn list_audit<'a>(
        &'a self,
        filter: &'a AuditFilter,
    ) -> BoxFuture<'a, Result<Vec<AuditEvent>, StoreError>> {
        Box::pin(async move { Ok(self.audit.list(filter)) })
    }

    fn prune<'a>(
        &'a self,
        cutoffs: PruneCutoffs,
    ) -> BoxFuture<'a, Result<PruneReport, StoreError>> {
        Box::pin(async move {
            let mut rep = PruneReport::default();
            let mut budget = if cutoffs.max_rows == 0 {
                limits::MAX_PRUNE_ROWS
            } else {
                cutoffs.max_rows.min(limits::MAX_PRUNE_ROWS)
            };
            let mut g = self.st();
            let st = &mut *g;
            // A claim or applied version named by a run that is not finished is never
            // pruned: a late redelivery must not start a second run for it.
            let open: std::collections::HashSet<RunId> = st
                .runs
                .values()
                .filter(|r| !r.state.is_terminal())
                .map(|r| r.id.clone())
                .collect();
            if let Some(t) = cutoffs.claims_before {
                let mut old: Vec<Key> = st
                    .claims
                    .iter()
                    .filter(|(_, c)| c.at < t && !open.contains(&c.run))
                    .map(|(k, _)| k.clone())
                    .collect();
                old.truncate(budget);
                for k in &old {
                    st.claims.remove(k);
                }
                rep.claims = old.len();
                budget -= old.len();
            }
            if let Some(t) = cutoffs.applied_before {
                let mut old: Vec<Key> = st
                    .applied
                    .iter()
                    .filter(|(_, a)| a.at < t && !open.contains(&a.run))
                    .map(|(k, _)| k.clone())
                    .collect();
                old.truncate(budget);
                for k in &old {
                    st.applied.remove(k);
                }
                rep.applied = old.len();
                budget -= old.len();
            }
            if cutoffs.runs_before.is_some()
                || cutoffs.dry_runs_before.is_some()
                || cutoffs.keep_runs_per_flow.is_some()
            {
                // A run still named by a claim or an applied version stays, so a
                // redelivery cannot print again after its run was pruned.
                let held: std::collections::HashSet<RunId> = st
                    .claims
                    .values()
                    .map(|c| c.run.clone())
                    .chain(st.applied.values().map(|a| a.run.clone()))
                    .collect();
                let mut cand: Vec<&RunInfo> = st
                    .runs
                    .values()
                    .filter(|r| r.state.is_terminal() && !held.contains(&r.id))
                    .collect();
                cand.sort_by(|a, b| (b.ended_at, &b.id).cmp(&(a.ended_at, &a.id)));
                let mut live_rank: HashMap<FlowId, usize> = HashMap::new();
                let mut gone: Vec<(RunId, bool)> = Vec::new();
                for r in cand {
                    let dry = r.mode == crate::ports::RunMode::Dry;
                    let rank = if dry {
                        0
                    } else {
                        let c = live_rank.entry(r.flow.clone()).or_default();
                        *c += 1;
                        *c
                    };
                    let by_age = if dry {
                        cutoffs.dry_runs_before
                    } else {
                        cutoffs.runs_before
                    }
                    .is_some_and(|t| r.ended_at.is_some_and(|e| e < t));
                    let by_count = !dry && cutoffs.keep_runs_per_flow.is_some_and(|n| rank > n);
                    if by_age || by_count {
                        gone.push((r.id.clone(), dry));
                    }
                }
                gone.truncate(budget);
                for (id, dry) in &gone {
                    st.runs.remove(id);
                    rep.dry_runs += usize::from(*dry);
                }
                rep.runs = gone.len();
                budget -= gone.len();
            }
            if let Some(t) = cutoffs.ledger_before {
                let mut idx: Vec<usize> = st
                    .ledger
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, at, _))| *at < t)
                    .map(|(i, _)| i)
                    .collect();
                idx.truncate(budget);
                let drop: std::collections::HashSet<usize> = idx.iter().copied().collect();
                let mut i = 0;
                st.ledger.retain(|_| {
                    i += 1;
                    !drop.contains(&(i - 1))
                });
                rep.ledger = idx.len();
                budget -= idx.len();
            }
            drop(g);
            if let Some(t) = cutoffs.audit_before {
                rep.audit =
                    self.audit
                        .prune_keeping(t, cutoffs.keep_audit_per_flow.unwrap_or(0), budget);
            }
            Ok(rep)
        })
    }

    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Result<Vec<RunId>, StoreError>> {
        Box::pin(async move {
            let g = self.st();
            let mut v: Vec<&RunInfo> = g.runs.values().filter(|r| !r.state.is_terminal()).collect();
            v.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
            Ok(v.into_iter()
                .take(limits::MAX_UNFINISHED)
                .map(|r| r.id.clone())
                .collect())
        })
    }
}
