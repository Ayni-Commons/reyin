//! The print guards that sit in front of the printer: the per-source token bucket, the
//! global pause and the per-connection quarantine.
//!
//! All state here is in memory and short-lived. A host that must keep the pause or a
//! quarantine across a restart records them itself and passes them back through
//! `EngineConfig::start_paused` and `EngineConfig::quarantined_connections`; the audit rows
//! say who changed what. Releasing and resuming are refused for `Actor::System`, which is
//! the actor of every flow-driven run, so a flow step or a delivery can never reopen what
//! a person closed (FL-65).

use std::time::Duration;

use super::state::{Shared, lock};
use crate::error::FlowError;
use crate::ports::{Actor, AuditEvent, AuditKind, StoreError};

/// Three empty finds within this window quarantine the source.
const EMPTY_WINDOW: Duration = Duration::from_secs(3600);
const EMPTY_LIMIT: usize = 3;

/// A token bucket measured in thousandths of a label on the monotonic clock.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bucket {
    milli: u64,
    at: Duration,
}

/// The answer of a bucket.
pub(crate) enum Take {
    Taken,
    /// Not enough: this long until it would be.
    Wait(Duration),
    /// More than the bucket can ever hold.
    OverBurst,
}

impl Bucket {
    pub(crate) fn full(burst: u32, now: Duration) -> Self {
        Self {
            milli: u64::from(burst) * 1000,
            at: now,
        }
    }

    fn refill(&mut self, burst: u32, per_hour: u32, now: Duration) {
        let ms = u64::try_from(now.saturating_sub(self.at).as_millis()).unwrap_or(u64::MAX);
        // `per_hour` labels per 3 600 000 ms is `per_hour / 3600` thousandths per ms.
        let add = ms.saturating_mul(u64::from(per_hour)) / 3600;
        self.milli = self.milli.saturating_add(add).min(u64::from(burst) * 1000);
        // Keep the remainder: advance only by the time that bought whole thousandths.
        self.at = if add == 0 { self.at } else { now };
    }

    pub(crate) fn take(&mut self, n: u32, burst: u32, per_hour: u32, now: Duration) -> Take {
        if n > burst {
            return Take::OverBurst;
        }
        self.refill(burst, per_hour, now);
        let need = u64::from(n) * 1000;
        if self.milli >= need {
            self.milli -= need;
            return Take::Taken;
        }
        let missing = need - self.milli;
        let ms = (missing * 3600).div_ceil(u64::from(per_hour).max(1));
        Take::Wait(Duration::from_millis(ms.max(1)))
    }

    pub(crate) fn give_back(&mut self, n: u32, burst: u32) {
        self.milli = self
            .milli
            .saturating_add(u64::from(n) * 1000)
            .min(u64::from(burst) * 1000);
    }
}

/// Why a print step may not go on right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Block {
    Paused,
    Quarantined,
}

impl Shared {
    /// Whether the pause or the source's quarantine stops prints.
    pub(crate) fn block_for(&self, source: Option<&str>, is_connection: bool) -> Option<Block> {
        let st = lock(&self.state);
        if st.paused {
            return Some(Block::Paused);
        }
        (is_connection && source.is_some_and(|s| st.quarantined.contains(s)))
            .then_some(Block::Quarantined)
    }

    pub(crate) fn bucket_take(&self, source: &str, n: u32) -> Take {
        let now = self.clock.monotonic();
        let (burst, per_hour) = (
            self.cfg.source_bucket_burst,
            self.cfg.source_bucket_refill_per_hour,
        );
        let mut st = lock(&self.state);
        st.buckets
            .entry(source.to_owned())
            .or_insert_with(|| Bucket::full(burst, now))
            .take(n, burst, per_hour, now)
    }

    pub(crate) fn bucket_refund(&self, source: &str, n: u32) {
        let burst = self.cfg.source_bucket_burst;
        if let Some(b) = lock(&self.state).buckets.get_mut(source) {
            b.give_back(n, burst);
        }
    }

    /// Notes that the bucket was found empty. True when this is the third time within
    /// an hour.
    pub(crate) fn note_empty(&self, source: &str) -> bool {
        let now = self.clock.monotonic();
        let mut st = lock(&self.state);
        let q = st.empties.entry(source.to_owned()).or_default();
        while q
            .front()
            .is_some_and(|t| now.saturating_sub(*t) > EMPTY_WINDOW)
        {
            q.pop_front();
        }
        q.push_back(now);
        q.len() >= EMPTY_LIMIT
    }

    pub(crate) fn row(&self, kind: AuditKind, actor: Actor) -> AuditEvent {
        AuditEvent::new(self.now(), kind, actor)
    }

    /// Writes an audit row, trying again while the store is transiently unavailable. A
    /// row that cannot be written is an error for the caller, never silently dropped.
    pub(crate) async fn audit_durable(&self, e: AuditEvent) -> Result<(), StoreError> {
        let mut tries: u32 = 0;
        loop {
            match self.runs.append_audit(e.clone()).await {
                Ok(()) => return Ok(()),
                Err(err) if err.is_transient() && tries + 1 < 8 => {
                    let wait =
                        Duration::from_millis(250_u64 << tries.min(8)).min(Duration::from_secs(60));
                    tries += 1;
                    self.clock.sleep(wait).await;
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Quarantines a connection. Idempotent; audit row only on a change. The switch is
    /// closed first and stays closed whatever happens to the audit row.
    ///
    /// # Errors
    ///
    /// The store error of the audit row (the connection is quarantined regardless).
    pub(crate) async fn quarantine_now(
        &self,
        connection: &str,
        actor: Actor,
        why: &'static str,
    ) -> Result<(), StoreError> {
        // The host records the quarantine before the switch closes (not at its next look).
        if actor == Actor::System
            && let Some(hook) = &self.on_quarantine
            && !lock(&self.state).quarantined.contains(connection)
        {
            hook(connection);
        }
        let changed = {
            let mut st = lock(&self.state);
            st.empties.remove(connection);
            st.quarantined.insert(connection.to_owned())
        };
        if changed {
            let mut e = self.row(AuditKind::ConnectionQuarantined, actor);
            e.connection = Some(connection.to_owned());
            e.detail = Some(why);
            self.audit_durable(e).await?;
        }
        Ok(())
    }
}

/// A local actor: a person at this machine or the control API. Never the engine itself.
pub(crate) fn require_local(actor: &Actor) -> Result<(), FlowError> {
    match actor {
        Actor::System => Err(FlowError::Forbidden),
        _ => Ok(()),
    }
}
