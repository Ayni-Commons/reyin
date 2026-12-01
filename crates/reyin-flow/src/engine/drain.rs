//! `drain`: an orderly stop with a deadline (section 3, FL-40).
//!
//! Intake stops at once. The runs the engine holds may finish until the deadline; then
//! every run still queued or running is cancelled through its cancel token, exactly as
//! [`FlowEngine::cancel`] does with [`Actor::System`], so the worker writes the attempt,
//! the `run_cancelled` audit row and the `Cancelled` state to the store before the run
//! leaves memory. A non-idempotent step cut off with its outcome unknown is stored
//! `Interrupted` with a `needs_decision` audit row, so nothing that may have printed runs again on
//! its own after a restart. Runs that wait for a person (a cap confirmation, the global
//! pause or a quarantine) are left as they are: the store keeps them and `recover`
//! handles them at the next start.

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use super::FlowEngine;
pub use super::race::CANCEL_GRACE;
use super::state::{RunSlot, lock};
use crate::ports::{Actor, RunId, RunState, StepState};

/// Extra engine-clock time after the cancel grace for a worker to end a cancelled run
/// that was still queued.
const SETTLE_MARGIN: Duration = Duration::from_secs(1);

/// The longest [`FlowEngine::drain`] waits after its deadline: [`CANCEL_GRACE`] for an
/// executor to honour cancellation plus 1 s for a worker to record a cancelled run.
pub const DRAIN_MAX_EXTRA: Duration = CANCEL_GRACE.saturating_add(SETTLE_MARGIN);

/// What [`FlowEngine::drain`] did. Every list is sorted by run id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DrainReport {
    /// Runs that ended on their own before the deadline.
    pub finished: Vec<RunId>,
    /// Runs the deadline cancelled; each is stored `Cancelled`.
    pub cancelled: Vec<RunId>,
    /// Runs the deadline cancelled while a non-idempotent call was in flight with its
    /// outcome unknown: the run is stored ended `Cancelled`, that step stays `Interrupted`
    /// and a `needs_decision` audit row is written, so nothing runs it again on its own.
    pub needs_decision: Vec<RunId>,
    /// Runs that wait for a person; left untouched. This includes a run the deadline
    /// cancelled that parked for a person (a cap, the pause or a quarantine) before a
    /// worker ended it: it keeps waiting and the next start's `recover` handles it.
    pub waiting: Vec<RunId>,
    /// Runs that had not ended when `drain` returned (no worker ended them within the
    /// cancel grace, or the store refused). The store still holds them unfinished and the
    /// next start's `recover` takes them up.
    pub unsettled: Vec<RunId>,
    /// Whether the deadline was reached with runs still going.
    pub deadline_reached: bool,
}

impl FlowEngine {
    /// Stops accepting work, lets the runs the engine holds finish until `deadline` (on
    /// the engine's clock), then cancels every run still queued or running and waits at
    /// most [`DRAIN_MAX_EXTRA`] (the cancel grace plus 1 s) for the workers to record them. Workers must be
    /// running ([`FlowEngine::run_worker`]) for queued runs to finish or end; `drain`
    /// itself runs nothing. After it returns, `submit` and `run_manual` answer
    /// [`crate::FlowError::Draining`], as after [`FlowEngine::close`].
    pub async fn drain(&self, deadline: Duration) -> DrainReport {
        self.close();
        let mut report = DrainReport::default();
        let mut seen: Vec<RunId> = Vec::new();

        let timed_out = !self.settle_all(deadline, &mut seen).await;
        if timed_out {
            report.deadline_reached = true;
            let targets = self.going();
            for slot in &targets {
                lock(&slot.cancel_actor).get_or_insert(Actor::System);
                slot.cancel.cancel();
            }
            let cancelled: Vec<RunId> = targets.iter().map(|s| s.id.clone()).collect();
            self.sh.wake.notify_waiters();
            for _ in &cancelled {
                self.sh.notify();
            }
            self.settle_all(DRAIN_MAX_EXTRA, &mut seen).await;
            let live: Vec<RunId> = self.going().into_iter().map(|s| s.id.clone()).collect();
            for id in cancelled {
                if live.contains(&id) {
                    report.unsettled.push(id);
                    continue;
                }
                match self.sh.runs.get_run(&id).await {
                    Ok(Some(info))
                        if info.state == RunState::Interrupted
                            || info.steps.iter().any(|s| s.state == StepState::Interrupted) =>
                    {
                        report.needs_decision.push(id);
                    }
                    Ok(Some(info)) if info.state == RunState::AwaitingConfirmation => {
                        report.waiting.push(id);
                    }
                    Ok(Some(info)) if info.state == RunState::Cancelled => {
                        report.cancelled.push(id);
                    }
                    // Ended some other way inside the grace (it finished), or unreadable.
                    Ok(Some(info)) if info.state.is_terminal() => report.finished.push(id),
                    _ => report.unsettled.push(id),
                }
            }
        }

        let st = lock(&self.sh.state);
        let accounted: Vec<RunId> = report
            .cancelled
            .iter()
            .chain(&report.needs_decision)
            .chain(&report.waiting)
            .chain(&report.unsettled)
            .chain(&report.finished)
            .cloned()
            .collect();
        for id in seen {
            if accounted.contains(&id) {
                continue;
            }
            if st.parked.contains(&id) {
                report.waiting.push(id);
            } else if st.live.contains_key(&id) {
                report.unsettled.push(id);
            } else {
                report.finished.push(id);
            }
        }
        for id in &st.parked {
            if !report.waiting.contains(id) {
                report.waiting.push(id.clone());
            }
        }
        drop(st);
        for v in [
            &mut report.finished,
            &mut report.cancelled,
            &mut report.needs_decision,
            &mut report.waiting,
            &mut report.unsettled,
        ] {
            v.sort();
            v.dedup();
        }
        report
    }

    /// The runs the engine holds that are queued or running (not waiting for a person).
    fn going(&self) -> Vec<Arc<RunSlot>> {
        let st = lock(&self.sh.state);
        let mut v: Vec<_> = st
            .live
            .values()
            .filter(|s| !st.parked.contains(&s.id))
            .cloned()
            .collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    /// Waits until no run is queued or running, or `limit` passes on the engine's clock;
    /// `true` when none is left. Every run seen is added to `seen`.
    async fn settle_all(&self, limit: Duration, seen: &mut Vec<RunId>) -> bool {
        // One timer for the whole call: it is created once and polled again on every pass
        // of the loop, so `limit` bounds the total wait, not each pass.
        let mut timer = self.sh.clock.sleep(limit);
        loop {
            let going = self.going();
            for s in &going {
                if !seen.contains(&s.id) {
                    seen.push(s.id.clone());
                }
            }
            // A run that parked has `settled` set; it is not waited for.
            let Some(slot) = going.into_iter().find(|s| !*s.settled.borrow()) else {
                return true;
            };
            let mut rx = slot.settled.subscribe();
            let mut changed = Box::pin(async move {
                let _ = rx.wait_for(|v| *v).await;
            });
            let fired = std::future::poll_fn(|cx| {
                if changed.as_mut().poll(cx).is_ready() {
                    Poll::Ready(false)
                } else if timer.as_mut().poll(cx).is_ready() {
                    Poll::Ready(true)
                } else {
                    Poll::Pending
                }
            })
            .await;
            if fired {
                return self.going().iter().all(|s| *s.settled.borrow());
            }
        }
    }
}
