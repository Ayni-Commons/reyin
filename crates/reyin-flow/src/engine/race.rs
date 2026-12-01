//! Racing an attempt against its timeouts and cancellation, with no select macro and
//! nothing but the injected clock for time.

use std::future::poll_fn;
use std::task::Poll;
use std::time::Duration;

use crate::ports::{ActionError, ActionOutput, BoxFuture, CancelSource, CancelToken, Clock};

/// How long an executor has to honour cancellation before the engine abandons it.
pub const CANCEL_GRACE: Duration = Duration::from_secs(5);

type ActionResult = Result<ActionOutput, ActionError>;

/// How an attempt ended.
pub(crate) enum AttemptEnd {
    /// The executor answered.
    Finished(ActionResult),
    /// The step timeout fired; the executor future was dropped.
    StepTimeout,
    /// The run deadline fired; the executor future was dropped.
    RunDeadline,
    /// The run was cancelled. `late` is the answer if the executor still finished inside
    /// the grace period; `None` means it was abandoned.
    Cancelled { late: Option<ActionResult> },
}

/// Polls `fut` against the step timeout, the run deadline and the run's cancel token.
/// The executor is polled first, so an answer that is ready always wins over a timer
/// that fired in the same instant. On any other ending `attempt_cancel` is signalled so
/// the executor's own token fires, then the future is dropped (after a 5 s grace period
/// for a cancellation).
pub(crate) async fn race_attempt(
    clock: &dyn Clock,
    mut fut: BoxFuture<'_, ActionResult>,
    step_timeout: Duration,
    run_remaining: Duration,
    run_cancel: &CancelToken,
    attempt_cancel: &CancelSource,
) -> AttemptEnd {
    let mut step_t = clock.sleep(step_timeout);
    let mut run_t = clock.sleep(run_remaining);
    let mut cancel_f = Box::pin(run_cancel.cancelled());
    let mut grace: Option<BoxFuture<'_, ()>> = None;
    poll_fn(move |cx| {
        if let Poll::Ready(r) = fut.as_mut().poll(cx) {
            return Poll::Ready(if grace.is_some() {
                AttemptEnd::Cancelled { late: Some(r) }
            } else {
                AttemptEnd::Finished(r)
            });
        }
        if let Some(g) = grace.as_mut() {
            return if g.as_mut().poll(cx).is_ready() {
                Poll::Ready(AttemptEnd::Cancelled { late: None })
            } else {
                Poll::Pending
            };
        }
        if cancel_f.as_mut().poll(cx).is_ready() {
            attempt_cancel.cancel();
            let mut g = clock.sleep(CANCEL_GRACE);
            let ready = g.as_mut().poll(cx).is_ready();
            if ready {
                return Poll::Ready(AttemptEnd::Cancelled { late: None });
            }
            grace = Some(g);
            // Give the executor one more look now that its token has fired.
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        if run_t.as_mut().poll(cx).is_ready() {
            attempt_cancel.cancel();
            return Poll::Ready(AttemptEnd::RunDeadline);
        }
        if step_t.as_mut().poll(cx).is_ready() {
            attempt_cancel.cancel();
            return Poll::Ready(AttemptEnd::StepTimeout);
        }
        Poll::Pending
    })
    .await
}

/// How a wait between attempts ended.
pub(crate) enum WaitEnd {
    Elapsed,
    Cancelled,
    RunDeadline,
}

/// Sleeps `d` on the injected clock, ending early on cancellation or the run deadline.
pub(crate) async fn race_wait(
    clock: &dyn Clock,
    d: Duration,
    run_remaining: Duration,
    run_cancel: &CancelToken,
) -> WaitEnd {
    let mut wait = clock.sleep(d);
    let mut run_t = clock.sleep(run_remaining);
    let mut cancel_f = Box::pin(run_cancel.cancelled());
    poll_fn(move |cx| {
        if cancel_f.as_mut().poll(cx).is_ready() {
            return Poll::Ready(WaitEnd::Cancelled);
        }
        if run_t.as_mut().poll(cx).is_ready() {
            return Poll::Ready(WaitEnd::RunDeadline);
        }
        if wait.as_mut().poll(cx).is_ready() {
            return Poll::Ready(WaitEnd::Elapsed);
        }
        Poll::Pending
    })
    .await
}
