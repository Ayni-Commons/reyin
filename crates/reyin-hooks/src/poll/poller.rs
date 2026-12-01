//! The poller: one source, one connection, one trigger (HK-P1 to HK-P8).
//!
//! `poll_once` loads the cursor, walks the pages (each page through the guarded client and the
//! fetch rate limit), writes every item to the [`DeliveryStore`] and commits the cursor only
//! after all of that worked. `run` is the loop around it: a floor timer that hints never move,
//! hints coalesced to one fetch per interval, and a backoff after a failure (1 s doubling to
//! 60 s, longer when the platform asks). Nothing in `run` is terminal except the shutdown
//! future; a rejected credential pauses the trigger until [`PollControl::resume`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use reyin_flow::{Clock, Timestamp};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use super::cursor::{Cursor, CursorStore};
use super::error::{PollError, PollErrorKind};
use super::schedule::{Coalescer, HintHandle, Jitter, PollConfig, RandomJitter, with_jitter};
use super::source::{PageToken, PollItem, PollRequest, PollSource};
use crate::client::GuardedClient;
use crate::fetch_limit::FetchGate;
use crate::inbound::{
    AcceptContext, Accepted, DeliveryKind, DeliveryStore, InboundDelivery, StoreError,
};

/// The first wait after a failure.
pub const BACKOFF_START: Duration = Duration::from_secs(1);
/// The longest backoff.
pub const BACKOFF_CAP: Duration = Duration::from_secs(60);
/// No wait of the loop is shorter than this, so no state can make it spin.
const MIN_WAIT: Duration = Duration::from_millis(250);
/// A stored cursor that the source refuses is replaced by one this far back; the dedupe table
/// absorbs what is listed again.
const REPAIR_LOOKBACK: Duration = Duration::from_secs(7 * 24 * 3600);

/// What one run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PollOutcome {
    /// Items written as new rows.
    pub items_new: u32,
    /// Items the dedupe table already had.
    pub items_duplicate: u32,
    /// Items skipped because they could not be keyed.
    pub items_rejected: u32,
    /// Pages fetched.
    pub pages: u32,
    /// The cursor committed by this run, when it moved.
    pub cursor: Option<Cursor>,
    /// The run stopped at its caps with pages left.
    pub truncated: bool,
}

/// The state shown in health.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PollState {
    /// Waiting for the next poll.
    Idle,
    /// The last run failed; the next try waits for the backoff.
    Backoff,
    /// The credential was rejected: paused until replaced.
    Paused,
}

/// Health of a poller (no text of any error, no cursor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PollHealth {
    /// The state.
    pub state: PollState,
    /// Failures since the last success.
    pub consecutive_failures: u32,
    /// The class of the last error.
    pub last_error: Option<PollErrorKind>,
    /// The time of the last successful run.
    pub last_success: Option<Timestamp>,
    /// Runs that ended at their caps.
    pub truncated_runs: u64,
    /// Runs that were held back by the fetch rate limit.
    pub throttled_runs: u64,
}

impl Default for PollHealth {
    fn default() -> Self {
        Self {
            state: PollState::Idle,
            consecutive_failures: 0,
            last_error: None,
            last_success: None,
            truncated_runs: 0,
            throttled_runs: 0,
        }
    }
}

#[derive(Default)]
struct Shared {
    health: Mutex<PollHealth>,
    resume: Notify,
    /// A run was asked for by the host (`hooks.poll_now`); cleared when the run starts.
    now_requested: AtomicBool,
    now_wake: Notify,
}

/// The handle to a poller that runs elsewhere: hints, resume and health.
#[derive(Clone)]
pub struct PollControl {
    hint: HintHandle,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for PollControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PollControl")
    }
}

impl PollControl {
    /// The hint handle (register it with a [`super::HintRouter`]).
    #[must_use]
    pub fn hint(&self) -> &HintHandle {
        &self.hint
    }

    /// The health.
    #[must_use]
    pub fn health(&self) -> PollHealth {
        *self
            .shared
            .health
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Resumes a paused poller (after the credential was replaced).
    pub fn resume(&self) {
        self.shared.resume.notify_one();
    }

    /// Whether a run was asked for and has not started yet.
    #[must_use]
    pub fn now_pending(&self) -> bool {
        self.shared.now_requested.load(Ordering::SeqCst)
    }

    /// Asks the loop for one run as soon as its backoff and the fetch limit allow (the host's
    /// `hooks.poll_now`). Returns `true` when this asked for a new run and `false` when a
    /// run was already asked for and has not started: the two calls are one run (coalesced).
    /// A paused poller does not run until [`PollControl::resume`].
    pub fn request_now(&self) -> bool {
        let fresh = !self.shared.now_requested.swap(true, Ordering::SeqCst);
        self.shared.now_wake.notify_one();
        fresh
    }
}

/// The poller.
pub struct Poller {
    config: PollConfig,
    source: Arc<dyn PollSource>,
    store: Arc<dyn DeliveryStore>,
    cursors: Arc<dyn CursorStore>,
    client: Arc<GuardedClient>,
    clock: Arc<dyn Clock>,
    gate: FetchGate,
    jitter: Arc<dyn Jitter>,
    control: PollControl,
    fetch_seq: Mutex<u64>,
}

impl std::fmt::Debug for Poller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Poller")
    }
}

impl Poller {
    /// A poller. `gate` is the fetch rate limit of the connections (share one gate between the
    /// pollers and the trigger-then-fetch of a host).
    #[must_use]
    pub fn new(
        config: PollConfig,
        source: Arc<dyn PollSource>,
        store: Arc<dyn DeliveryStore>,
        cursors: Arc<dyn CursorStore>,
        client: Arc<GuardedClient>,
        clock: Arc<dyn Clock>,
        gate: FetchGate,
    ) -> Self {
        Self {
            config,
            source,
            store,
            cursors,
            client,
            clock,
            gate,
            jitter: Arc::new(RandomJitter),
            control: PollControl {
                hint: HintHandle::new(),
                shared: Arc::new(Shared::default()),
            },
            fetch_seq: Mutex::new(0),
        }
    }

    /// Replaces the jitter source (tests).
    #[must_use]
    pub fn with_jitter(mut self, j: Arc<dyn Jitter>) -> Self {
        self.jitter = j;
        self
    }

    /// The control handle.
    #[must_use]
    pub fn control(&self) -> PollControl {
        self.control.clone()
    }

    fn set_health(&self, f: impl FnOnce(&mut PollHealth)) {
        f(&mut self
            .control
            .shared
            .health
            .lock()
            .unwrap_or_else(PoisonError::into_inner));
    }

    fn next_object_id(&self) -> String {
        let mut s = self
            .fetch_seq
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *s == 0 {
            // A rebuilt poller must not reuse ids the shared gate still remembers.
            *s = u64::try_from(self.clock.now().as_millis().max(0)).unwrap_or(0) << 8;
        }
        *s = s.wrapping_add(1);
        // Every page fetch is its own object: the per-minute budget and the in-flight check
        // apply, the five-minute wait for one object id does not (the list is not an object).
        format!("poll:{}:{}", self.config.trigger, *s)
    }

    fn system_now(&self) -> SystemTime {
        let ms = self.clock.now().as_millis().max(0);
        SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
    }

    /// One run. Also what `flow.run` of a poll trigger and the command line call.
    ///
    /// # Errors
    ///
    /// [`PollError`]. The cursor never moves on an error; items already written stay (the
    /// dedupe table absorbs them next time).
    pub async fn poll_once(&self) -> Result<PollOutcome, PollError> {
        let cfg = &self.config;
        let now = self.clock.now();
        let stored = self.cursors.load(&cfg.connection, &cfg.trigger).await?;
        // A start cursor is committed by the first complete run even when nothing newer was
        // listed, so the window does not slide forward with the clock between runs.
        let mut fresh = false;
        let since = match stored {
            Some(c) if self.source.accepts_cursor(&c) => c,
            Some(_) => {
                fresh = true;
                self.source.start_cursor(now, REPAIR_LOOKBACK)
            }
            None => {
                fresh = true;
                self.source.start_cursor(now, cfg.initial_lookback)
            }
        };
        let mut out = PollOutcome::default();
        let mut high = since.clone();
        let mut page = PageToken::First;
        let mut seen: u32 = 0;
        loop {
            if out.pages >= cfg.max_pages || seen >= cfg.max_items {
                out.truncated = true;
                break;
            }
            let lease = self
                .gate
                .lease(
                    &cfg.connection,
                    &self.next_object_id(),
                    self.clock.monotonic(),
                )
                .map_err(PollError::Throttled)?;
            let request = PollRequest {
                since: since.clone(),
                overlap: cfg.overlap,
                page: page.clone(),
                page_size: cfg.page_size,
            };
            let fetched = self
                .source
                .fetch(&self.client, request, self.clock.now())
                .await;
            drop(lease);
            let result = fetched?;
            out.pages += 1;
            out.items_rejected += result.rejected;
            let room = usize::try_from(cfg.max_items - seen).unwrap_or(usize::MAX);
            let total = result.items.len();
            let take = total.min(room);
            for item in result.items.into_iter().take(take) {
                self.accept(item, &mut out).await?;
                seen += 1;
            }
            if total > take {
                out.truncated = true;
            }
            // Pages may come newest first: keep the highest mark of the run, never the last.
            if result.high_water > high {
                high = result.high_water;
            }
            match result.next {
                Some(next) if !out.truncated => page = next,
                Some(_) => {
                    out.truncated = true;
                    break;
                }
                None => break,
            }
        }
        // A run that stopped with pages left commits only when the pages come oldest first;
        // otherwise the cursor stays so nothing is skipped (the next run lists again).
        let advance = !out.truncated || self.source.ascending();
        let target = if advance { high } else { since.clone() };
        if fresh || (advance && target != since) {
            self.cursors
                .commit(&cfg.connection, &cfg.trigger, target.clone())
                .await?;
            if target != since {
                out.cursor = Some(target);
            }
        }
        Ok(out)
    }

    async fn accept(&self, item: PollItem, out: &mut PollOutcome) -> Result<(), PollError> {
        let cfg = &self.config;
        let delivery = self.delivery(&item)?;
        let ctx = AcceptContext {
            now: self.system_now(),
            dedupe_ttl: cfg.dedupe_ttl,
            max_pending: cfg.max_pending,
            max_pending_per_connection: cfg.max_pending,
        };
        match self.store.accept(delivery, ctx).await? {
            Accepted::New { .. } => out.items_new += 1,
            Accepted::Duplicate { .. } => out.items_duplicate += 1,
        }
        Ok(())
    }

    /// The delivery row of an item: the key is `<connection>:poll:<id>:<version>` (the call is
    /// authenticated by the platform API, so the key is not chosen by an attacker); the topic and
    /// the connection are the flow's (HK-P7).
    fn delivery(&self, item: &PollItem) -> Result<InboundDelivery, PollError> {
        let cfg = &self.config;
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|_| PollError::Store(StoreError::Unavailable))?;
        let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let digest: [u8; 32] = Sha256::digest(&item.payload).into();
        let mut d = InboundDelivery::pending(
            format!("dlv_{hex}"),
            cfg.connection.clone(),
            cfg.topic.clone(),
            format!("{}:poll:{}:{}", cfg.connection, item.id, item.version),
            self.system_now(),
            Some(Bytes::clone(&item.payload)),
            digest,
        );
        d.kind = DeliveryKind::Signed;
        Ok(d)
    }

    /// Runs until `shutdown` completes (HK-P1, HK-P6, HK-P8). The first poll is at once.
    pub async fn run(self, shutdown: impl std::future::Future<Output = ()>) {
        let mut shutdown = std::pin::pin!(shutdown);
        let hints = self.config.coalesce.is_some();
        let mut coalescer = Coalescer::new(
            self.config
                .coalesce
                .map_or(15, |d| u32::try_from(d.as_secs()).unwrap_or(15)),
        );
        let mut next_floor = self.clock.monotonic();
        let mut retry_at: Option<Duration> = None;
        let mut backoff = BACKOFF_START;
        loop {
            let now = self.clock.monotonic();
            if self.control.health().state == PollState::Paused {
                tokio::select! {
                    biased;
                    () = &mut shutdown => return,
                    () = self.control.shared.resume.notified() => {}
                }
                self.set_health(|h| h.state = PollState::Idle);
                next_floor = self.clock.monotonic();
                retry_at = None;
                backoff = BACKOFF_START;
                continue;
            }
            let gate_wait = retry_at.map_or(Duration::ZERO, |r| r.saturating_sub(now));
            let forced = self.control.shared.now_requested.load(Ordering::SeqCst);
            let floor_due = now >= next_floor || forced;
            let hint_dirty = hints && self.control.hint.is_dirty();
            let hint_wait = if hint_dirty {
                coalescer.wait(now)
            } else {
                Duration::MAX
            };
            let hint_due = hint_dirty && hint_wait.is_zero();

            if gate_wait.is_zero() && (floor_due || hint_due) {
                if hints {
                    self.control.hint.take();
                }
                coalescer.fetched(now);
                // The request is answered by the run that starts now, whatever it finds.
                self.control
                    .shared
                    .now_requested
                    .store(false, Ordering::SeqCst);
                match self.poll_once().await {
                    Ok(o) => {
                        backoff = BACKOFF_START;
                        retry_at = None;
                        let at = self.clock.now();
                        self.set_health(|h| {
                            h.state = PollState::Idle;
                            h.consecutive_failures = 0;
                            h.last_error = None;
                            h.last_success = Some(at);
                            h.truncated_runs += u64::from(o.truncated);
                        });
                        if floor_due {
                            // Only a floor run moves the floor: a hint run never does.
                            next_floor = self.clock.monotonic()
                                + with_jitter(self.config.period, &*self.jitter);
                        }
                    }
                    Err(e) => {
                        let kind = e.kind();
                        let asked = e.retry_after().unwrap_or(Duration::ZERO);
                        let throttled = matches!(e, PollError::Throttled(_));
                        let paused = matches!(e, PollError::CredentialRejected);
                        self.set_health(|h| {
                            h.state = if paused {
                                PollState::Paused
                            } else {
                                PollState::Backoff
                            };
                            h.consecutive_failures = h.consecutive_failures.saturating_add(1);
                            h.last_error = Some(kind);
                            h.throttled_runs += u64::from(throttled);
                        });
                        let wait = backoff.max(asked).max(BACKOFF_START);
                        retry_at = Some(self.clock.monotonic() + wait);
                        backoff = (backoff * 2).min(BACKOFF_CAP);
                        if hint_due {
                            // The hint is not lost: it is tried again after the backoff.
                            self.control.hint.mark();
                        }
                    }
                }
                continue;
            }

            let floor_wait = if floor_due {
                gate_wait
            } else {
                next_floor - now
            };
            let mut wait = floor_wait;
            if hint_dirty {
                wait = wait.min(hint_wait.max(gate_wait));
            }
            let wait = wait.max(MIN_WAIT);
            if hints {
                tokio::select! {
                    biased;
                    () = &mut shutdown => return,
                    () = self.control.hint.wait_for_hint() => {}
                    () = self.control.shared.now_wake.notified() => {}
                    () = self.clock.sleep(wait) => {}
                }
            } else {
                tokio::select! {
                    biased;
                    () = &mut shutdown => return,
                    () = self.control.shared.now_wake.notified() => {}
                    () = self.clock.sleep(wait) => {}
                }
            }
        }
    }
}
