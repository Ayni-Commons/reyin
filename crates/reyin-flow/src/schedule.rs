//! The schedule trigger: `every_secs`, catch-up once (spec sections 6.3 and 3.3).
//!
//! A schedule fires on a fixed grid: the instants that are multiples of `every_secs` since
//! the Unix epoch, in UTC. The grid needs no stored state, so a restart finds the same
//! instants again. Each tick is offered with the dedupe key `schedule:<instant in ms>`; a
//! tick that already ran is a `Duplicate` in the engine's claim table, so a restart never
//! runs a tick twice.
//!
//! **Catch-up once.** The host tells the source when it last knew the schedule was alive
//! (`since`: the instant of the last tick it saw, or any later time it was running). When the
//! clock is more than one grid step past that, the missed instants collapse into one tick for
//! the latest of them, however many were missed (the tick says how many it stands for). A
//! source with no `since` starts fresh: nothing is caught up and the first tick is the next
//! grid instant. The host must persist the last tick it saw and pass it back as `since` after
//! a restart; without it nothing is caught up (nothing repeats either). A clock that steps
//! back never repeats an instant.
//!
//! **A tick that could not be handed over is not lost, and not repeated.** If the engine
//! answers `Busy` or `Paused`, nothing was claimed, so the same tick is offered again after
//! a backoff (1 s doubling, 60 s cap) until the next grid instant replaces it. The tick is
//! marked done only when every delivery answer is final.
//!
//! The source is pure: it has no thread and no timer of its own. The host runs
//! [`ScheduleSource::run`] (or calls [`ScheduleSource::tick`] itself); every wait uses the
//! injected clock.

use std::future::poll_fn;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use serde_json::json;

use crate::error::FlowError;
use crate::ids::FlowId;
use crate::limits;
use crate::model::TriggerSpec;
use crate::ports::{
    BoxFuture, CancelToken, Clock, DeliveryOutcome, EventSource, Subscription, Timestamp,
    TriggerEvent, TriggerKind, TriggerSink, TriggerSource,
};

/// One tick of a schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    /// The grid instant this tick is for.
    pub instant: Timestamp,
    /// How many earlier grid instants it stands for (0 on time, more after downtime).
    pub missed: u64,
}

/// What one call of [`ScheduleSource::tick`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TickResult {
    /// No grid instant is due.
    NotDue,
    /// The tick was handed over and every answer was final.
    Delivered(Tick),
    /// The engine could not take it now (`Busy`, `Paused`, or a refusal to try again);
    /// nothing was claimed. Offer the same tick again later.
    Retry(Tick),
}

#[derive(Default)]
struct State {
    /// The latest grid instant handled (delivered, or given up for a newer one).
    last: i64,
    sink: Option<Arc<dyn TriggerSink>>,
}

/// The clock-driven source of one scheduled flow.
pub struct ScheduleSource {
    clock: Arc<dyn Clock>,
    flow: FlowId,
    every_ms: i64,
    state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for ScheduleSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScheduleSource")
            .field("flow", &self.flow)
            .field("every_ms", &self.every_ms)
            .finish_non_exhaustive()
    }
}

fn floor(now_ms: i64, every_ms: i64) -> i64 {
    now_ms.div_euclid(every_ms).saturating_mul(every_ms)
}

impl ScheduleSource {
    /// A source for `flow` firing every `every_secs` (60 to 604,800). `since` is when the
    /// host last knew the schedule was alive; see the module documentation.
    ///
    /// # Errors
    ///
    /// [`FlowError::Unsupported`] when `every_secs` is outside its range.
    pub fn new(
        clock: Arc<dyn Clock>,
        flow: FlowId,
        every_secs: u32,
        since: Option<Timestamp>,
    ) -> Result<Self, FlowError> {
        if !limits::SCHEDULE_EVERY_SECS.contains(&i64::from(every_secs)) {
            return Err(FlowError::Unsupported {
                what: "schedule interval out of range",
            });
        }
        let every_ms = i64::from(every_secs) * 1000;
        let start = since.map_or_else(
            || floor(clock.now().as_millis(), every_ms),
            |t| floor(t.as_millis(), every_ms),
        );
        Ok(Self {
            clock,
            flow,
            every_ms,
            state: Arc::new(Mutex::new(State {
                last: start,
                sink: None,
            })),
        })
    }

    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The tick that is due now, if any. Does not mark it handled.
    #[must_use]
    pub fn due(&self) -> Option<Tick> {
        let latest = floor(self.clock.now().as_millis(), self.every_ms);
        let last = self.st().last;
        (latest > last).then(|| Tick {
            instant: Timestamp::from_millis(latest),
            missed: u64::try_from((latest - last) / self.every_ms - 1).unwrap_or(0),
        })
    }

    /// How long until the next grid instant.
    #[must_use]
    pub fn next_delay(&self) -> Duration {
        let now = self.clock.now().as_millis();
        let next = floor(now, self.every_ms).saturating_add(self.every_ms);
        Duration::from_millis(u64::try_from(next - now).unwrap_or(1).max(1))
    }

    fn event(&self, t: Tick) -> TriggerEvent {
        let mut e = TriggerEvent::new(
            EventSource::Schedule,
            TriggerKind::Schedule,
            json!({ "scheduled_for_ms": t.instant.as_millis(), "missed": t.missed }),
            self.clock.now(),
        )
        .with_topic(self.flow.as_str())
        .with_dedupe_key(&format!("schedule:{}", t.instant.as_millis()));
        // The host made this event; no outside party chose any value in it.
        e.untrusted_values = false;
        e
    }

    /// Offers the due tick to `sink`, if there is one. The tick is marked handled only when
    /// the engine's answers are final; `Busy`, `Paused` and a `Busy` error leave it due.
    pub async fn tick(&self, sink: &dyn TriggerSink) -> TickResult {
        let Some(t) = self.due() else {
            return TickResult::NotDue;
        };
        match sink.deliver(self.event(t)).await {
            Ok(ds)
                if ds.iter().all(|d| {
                    !matches!(d.outcome, DeliveryOutcome::Busy | DeliveryOutcome::Paused)
                }) =>
            {
                let mut s = self.st();
                s.last = s.last.max(t.instant.as_millis());
                TickResult::Delivered(t)
            }
            // A store hiccup, a full queue, a pause: nothing was claimed, try again.
            Ok(_) | Err(FlowError::Busy { .. } | FlowError::Store(_)) => TickResult::Retry(t),
            // A closing engine or any other error: this tick is not marked either.
            Err(_) => TickResult::Retry(t),
        }
    }

    /// Drives the schedule until `stop` is cancelled: offers due ticks to `sink`, sleeping on
    /// the injected clock between them.
    pub async fn run(&self, sink: &dyn TriggerSink, stop: &CancelToken) {
        let mut backoff = Duration::from_secs(1);
        loop {
            if stop.is_cancelled() {
                return;
            }
            let wait = match self.tick(sink).await {
                TickResult::Retry(_) => {
                    let w = backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                    // Never sleep past the next grid instant: it replaces this tick.
                    w.min(self.next_delay())
                }
                TickResult::Delivered(_) | TickResult::NotDue => {
                    backoff = Duration::from_secs(1);
                    self.next_delay()
                }
            };
            if self.sleep_or_stop(wait, stop).await {
                return;
            }
        }
    }

    /// Runs the schedule against the sink given to `subscribe`; waits for one first.
    pub async fn run_subscribed(&self, stop: &CancelToken) {
        loop {
            let sink = self.st().sink.clone();
            if let Some(sink) = sink {
                self.run(sink.as_ref(), stop).await;
                return;
            }
            if self.sleep_or_stop(Duration::from_secs(1), stop).await {
                return;
            }
        }
    }

    /// Sleeps; `true` when `stop` fired first.
    async fn sleep_or_stop(&self, d: Duration, stop: &CancelToken) -> bool {
        let mut sleep = self.clock.sleep(d);
        let mut cancelled = Box::pin(stop.cancelled());
        poll_fn(move |cx| {
            if cancelled.as_mut().poll(cx).is_ready() {
                return Poll::Ready(true);
            }
            if sleep.as_mut().poll(cx).is_ready() {
                return Poll::Ready(false);
            }
            Poll::Pending
        })
        .await
    }
}

struct Registered(Arc<Mutex<State>>);

impl Drop for Registered {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).sink = None;
    }
}

impl TriggerSource for ScheduleSource {
    fn kind(&self) -> TriggerKind {
        TriggerKind::Schedule
    }

    /// Registers `sink`; the host then runs [`ScheduleSource::run_subscribed`]. The
    /// declaration must be a schedule with this source's interval, otherwise the call is
    /// refused (a source never delivers for a trigger it was not made for).
    fn subscribe<'a>(
        &'a self,
        spec: &'a TriggerSpec,
        sink: Arc<dyn TriggerSink>,
    ) -> BoxFuture<'a, Result<Subscription, FlowError>> {
        Box::pin(async move {
            let ok = matches!(spec, TriggerSpec::Schedule { every_secs }
                if i64::from(*every_secs) * 1000 == self.every_ms);
            if !ok {
                return Err(FlowError::Unsupported {
                    what: "not this schedule",
                });
            }
            self.st().sink = Some(sink);
            Ok(Subscription::new(Registered(Arc::clone(&self.state))))
        })
    }
}
