//! Print: the start of a batch the person confirmed, on the plan step 4 showed.
//!
//! The sequence, in the order it runs:
//!
//! 1. **The plan the host holds, not the page.** The request (printer, copies, range, title) and the
//!    counts are those the host kept when it made the plan; nothing the interface says now changes
//!    what is started. A handle that is not the held plan, or a plan made for another mapping, is
//!    refused.
//! 2. **A second press asks nothing.** A plan that already started a batch answers with that batch
//!    (`created` false), so a double click prints nothing twice. A start that is still running refuses
//!    a second one.
//! 3. **The native window.** [`ConfirmKind::StartBatch`], with the title and the printer's name and the
//!    labels the preview counted. No answer: nothing is minted and nothing starts.
//! 4. **The start**, all of it in [`origin::start_batch`] (the one file that holds the person-start):
//!    the plan is made again under the person's origin, [`compare`] checks it against the preview
//!    (the data and mapping hashes and the template's digest, not only the counts), and only then does the batch start with a key
//!    derived from the plan.
//! 5. **A printer without the hostile-value gate is refused up front.** Its preview was blocked and did
//!    no row work, and the batch layer refuses every chunk of such a driver even for a person's batch
//!    (BAT-75), so a start would fail every row. Print therefore does not start: it answers
//!    `printer_not_ready` before any window is shown or anything is minted, and the screen says that
//!    batch printing is not available for this printer yet and that single labels still work. The
//!    first-check path that used to stand here is gone with it; it returns when the batch layer takes
//!    such drivers.
//!
//! The key is `editor-<session>-<plan>-<source hash>-<mapping hash>`: the session is a number made
//! when the host was built, so a plan of another run of the editor never names an older batch.

use super::confirm::{ConfirmKind, ConfirmPort, ConfirmSummary, Operation};
use super::engine::Running;
use super::exposure::{Fingerprint, SpecParts, map_for_plan, template_variables};
use super::origin::{self, StartError, Started, Verdict};
use super::preview::{MakeInput, PreviewHost, map_core_error};
use super::run::RunHost;
use reyin::batch::BatchPlan;
use reyin::data::{Budget, CancelToken};
use reyin_editor_core::screens::batch::preview_step::{BlockingView, NoticeView};
use reyin_editor_core::screens::batch::run_step::{BatchRef, CheckedView, StartOutcome};
use reyin_editor_core::screens::{ApiError, ApiErrorKind, PlanHandle, display_text};
use reyin_model::label::LabelDocument;
use std::sync::Arc;
use std::time::Duration;

/// How long the second plan may take (the first took as long).
const START_PLAN_TIME: Duration = Duration::from_secs(900);

/// What a plan found, to compare with what another plan found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Facts {
    selected: u64,
    ready: u64,
    invalid: u64,
    labels: u64,
    fingerprint: Fingerprint,
}

/// Why the plan under the person's origin does not start the batch.
enum Hold {
    /// Not what the preview showed.
    Changed,
    /// A blocking finding of the plan under the person's origin: shown, never started.
    Checked { view: CheckedView },
}

/// Test seam: the blocking part of a start waits here until the test opens it, so a test
/// can act on the host while the start is inside the engine.
#[cfg(test)]
#[derive(Default)]
pub(super) struct StartHold {
    state: std::sync::Mutex<(bool, bool)>,
    changed: std::sync::Condvar,
}

#[cfg(test)]
impl StartHold {
    /// Called by the blocking task: say it is in, wait for the test.
    fn enter(&self) {
        let mut state = self.state.lock().expect("hold");
        state.0 = true;
        self.changed.notify_all();
        while !state.1 {
            state = self.changed.wait(state).expect("hold");
        }
    }

    /// Whether the blocking task has been reached.
    pub(super) fn entered(&self) -> bool {
        self.state.lock().expect("hold").0
    }

    /// Let the blocking task go on.
    pub(super) fn open(&self) {
        self.state.lock().expect("hold").1 = true;
        self.changed.notify_all();
    }
}

/// Keeps the engine up while a start runs (leaving the workspace meanwhile must not shut down the
/// manager the start is using), and lets the pin go however the start ends.
struct Pinned<'a>(&'a super::engine::Engine);

impl<'a> Pinned<'a> {
    fn new(engine: &'a super::engine::Engine) -> Self {
        engine.pin();
        Self(engine)
    }
}

impl Drop for Pinned<'_> {
    fn drop(&mut self) {
        self.0.unpin();
    }
}

/// Frees the "a start is running" flag however the start ends.
struct Starting<'a>(&'a std::cell::Cell<bool>);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// Whether the plan under the person's origin is the one that was shown (the preview's facts).
fn compare(shown: &Facts, fresh: &Facts) -> bool {
    shown == fresh
}

/// What a plan under the person's origin found.
fn facts_of(set: &super::exposure::PlanRows, plan: &BatchPlan) -> Facts {
    let counts = set.counts();
    Facts {
        selected: counts.selected,
        ready: counts.ready,
        invalid: counts.invalid,
        labels: plan.preview().physical_labels,
        fingerprint: set.fingerprint().clone(),
    }
}

/// The view of a plan's findings, for the person to confirm.
fn checked_view(set: &super::exposure::PlanRows, plan: &BatchPlan, printer: &str) -> CheckedView {
    let counts = set.counts();
    let preview = plan.preview();
    CheckedView {
        selected: counts.selected,
        ready: counts.ready,
        attention: counts.attention,
        invalid: counts.invalid,
        labels: preview.physical_labels,
        blocking: preview
            .blocking
            .iter()
            .map(|b| BlockingView::from_slug(b.slug, Some(printer)))
            .collect(),
        notices: preview
            .notices
            .iter()
            .map(|n| NoticeView::from_slug(n.slug))
            .collect(),
    }
}

/// The key of this plan's batch.
/// What the start window is about, as one text: the template's digest and the counts the preview
/// showed (the same facts [`compare`] checks against the plan made under the person's origin).
fn start_digest(facts: &Facts, template_digest: &str) -> String {
    format!(
        "{template_digest}|{}|{}|{}|{}",
        facts.selected, facts.ready, facts.invalid, facts.labels
    )
}

fn key_of(session: u64, plan: u64, fingerprint: &Fingerprint) -> String {
    let short = |text: &str| {
        text.chars()
            .filter(char::is_ascii_alphanumeric)
            .take(16)
            .collect::<String>()
    };
    format!(
        "editor-{session}-{plan}-{}-{}",
        short(fingerprint.source_sha256.as_deref().unwrap_or("nofile")),
        short(&fingerprint.mapping_sha256)
    )
}

/// A start that failed, as the screens get it.
fn map_start_error(error: StartError) -> ApiError {
    use reyin::ErrorCode as C;
    match error {
        StartError::WrongOperation(_) | StartError::NotPersonPlan => {
            ApiError::new(ApiErrorKind::Refused).with_code("not_started")
        }
        // A batch start never carries a key.
        StartError::KeyInvalid | StartError::KeyRefused(_) => {
            ApiError::new(ApiErrorKind::Refused).with_code("blocked")
        }
        StartError::Plan(e) => map_core_error(&e),
        StartError::Start(e) => match e.code {
            C::ETransportBusy => ApiError::new(ApiErrorKind::Busy).with_code("batch_busy"),
            // The key of this plan names another plan: this plan already started a batch.
            C::EBatchIdempotencyConflict => {
                ApiError::new(ApiErrorKind::Refused).with_code("already_started")
            }
            C::EUnsupportedOption | C::EInvalidDocument => {
                ApiError::new(ApiErrorKind::Refused).with_code("blocked")
            }
            _ => ApiError::new(ApiErrorKind::Refused).with_code("plan_failed"),
        },
    }
}

impl PreviewHost {
    /// Print the plan: see [`reyin_editor_core::screens::BatchApi::start_batch`].
    ///
    /// # Errors
    /// `NotFound` for a handle that is not the plan held (or a plan of an older mapping); `Busy`
    /// with the code `starting` while another start runs; the engine's refusals as fixed sentences
    /// by code (`batch_busy`, `already_started`, `blocked`, `plan_failed`, `plan_refused`).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn start(
        &self,
        plan: PlanHandle,
        make_input: &MakeInput<'_>,
        document: &dyn Fn() -> Option<LabelDocument>,
        still_valid: &dyn Fn() -> bool,
        epoch: u64,
        port: &dyn ConfirmPort,
        runs: &RunHost,
    ) -> Result<StartOutcome, ApiError> {
        // 1 and 2: the held plan, and what it started already.
        let (request, labels, printer_name, shown, started, template_digest) = {
            let held = self.held.borrow();
            let held = held
                .as_ref()
                .filter(|h| h.id == plan.id() && h.epoch == epoch)
                .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
            let counts = held.set.counts();
            let shown = held.set.checked().then(|| Facts {
                selected: counts.selected,
                ready: counts.ready,
                invalid: counts.invalid,
                labels: held.labels.unwrap_or(0),
                fingerprint: held.set.fingerprint().clone(),
            });
            (
                held.request.clone(),
                held.labels,
                held.printer_name.clone(),
                shown,
                held.started,
                held.template_digest.clone(),
            )
        };
        if let Some(no) = started {
            return Ok(StartOutcome::Started {
                batch: BatchRef::Local(no),
                created: false,
            });
        }
        // A printer that cannot print batches yet: refused before any window or any mint.
        let Some(expected) = shown else {
            return Err(ApiError::new(ApiErrorKind::Refused).with_code("printer_not_ready"));
        };
        if self.starting.replace(true) {
            return Err(ApiError::new(ApiErrorKind::Busy).with_code("starting"));
        }
        let _starting = Starting(&self.starting);
        let _pinned = Pinned::new(&self.engine);
        let fingerprint = expected.fingerprint.clone();
        // The template as the library has it now must be the one the preview was made from.
        let mut doc = document().ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let range = match (request.first_row, request.last_row) {
            (None, None) => None,
            (first, last) => Some((first.unwrap_or(1).max(1), last)),
        };
        let token = CancelToken::new();
        let mut budget = Budget::default();
        budget.cancel = Some(token);
        budget.wall_time = START_PLAN_TIME;
        let mut input = make_input(range, budget.clone())?;
        input.cap = self.cap.get();
        doc.variables =
            template_variables(&input).map_err(|_| ApiError::new(ApiErrorKind::Refused))?;
        if super::preview::digest_of(&doc) != template_digest {
            return Ok(StartOutcome::Changed);
        }
        // 3: the native window.
        // The window is about this plan: the key names it (session, plan, data and mapping hashes),
        // and the digest holds what the preview counted and the template it was made from, which
        // the start compares again.
        let key = key_of(self.session, plan.id(), &fingerprint);
        let operation = Operation::new(
            ConfirmKind::StartBatch,
            key.clone(),
            plan.id(),
            start_digest(&expected, &template_digest),
        );
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(display_text(
            &format!("{} on {}", request.title.as_str(), printer_name),
            160,
        ));
        summary.labels = labels;
        summary.printers = Some(1);
        let Some(answer) = port.ask(summary) else {
            // A window the gate did not open is not a window the person cancelled.
            if port.refused_by_gate() {
                return Err(ApiError::dialog_busy());
            }
            return Ok(StartOutcome::Declined);
        };
        // 4: plan again under the person's origin, compare, start.
        let copies = request.copies.clamp(1, 1000);
        let printer_id = self
            .printers
            .borrow()
            .by_number
            .get(&request.printer.index())
            .map(|(id, _)| id.clone())
            .ok_or_else(|| {
                ApiError::new(ApiErrorKind::NotFound).with_code(super::preview::CODE_NO_PRINTER)
            })?;
        let running: Arc<Running> = self.engine.get().await?;
        let title = request.title.as_str().to_owned();
        let header_confirmed = request.header_confirmed;
        let printer_for_view = printer_name.clone();
        #[cfg(test)]
        let hold = self.start_hold.borrow().clone();
        let task = tokio::task::spawn_blocking(move || -> Result<Started<Hold>, ApiError> {
            #[cfg(test)]
            if let Some(hold) = hold {
                hold.enter();
            }
            let mapped = map_for_plan(&input)
                .map_err(|_| ApiError::new(ApiErrorKind::Refused).with_code("plan_failed"))?;
            if mapped.needs_header_confirmation() && !header_confirmed {
                return Err(ApiError::new(ApiErrorKind::Refused)
                    .with_code(super::preview::CODE_HEADER_UNCONFIRMED));
            }
            let (spec, mut set) = mapped.into_spec(SpecParts {
                template: doc,
                printer: printer_id,
                copies,
                range,
                title,
                header_confirmed,
            });
            origin::start_batch(
                answer,
                &operation,
                running.service(),
                spec,
                budget,
                &key,
                move |plan: &BatchPlan| {
                    set.absorb_plan(plan);
                    let fresh = facts_of(&set, plan);
                    let preview = plan.preview();
                    // A finding that stops the batch is shown, never started.
                    if !preview.blocking.is_empty() || !preview.startable {
                        return Verdict::Hold(Hold::Checked {
                            view: checked_view(&set, plan, &printer_for_view),
                        });
                    }
                    if compare(&expected, &fresh) {
                        Verdict::Start
                    } else {
                        Verdict::Hold(Hold::Changed)
                    }
                },
            )
            .map_err(map_start_error)
        });
        let result = task
            .await
            .map_err(|_| ApiError::new(ApiErrorKind::Unavailable))??;
        match result {
            Started::Batch(started) => {
                // The batch exists whatever the screen did meanwhile: it is registered and its plan
                // is marked, so it is reachable from the recent list even if the answer comes
                // after the person left the step.
                let no = runs.register(&started.id, &request.title, Some(&printer_name), true);
                if let Some(held) = self.held.borrow_mut().as_mut()
                    && held.id == plan.id()
                {
                    held.started = Some(no);
                }
                Ok(StartOutcome::Started {
                    batch: BatchRef::Local(no),
                    created: started.created,
                })
            }
            Started::Held(Hold::Changed) => {
                if !still_valid() {
                    return Err(ApiError::new(ApiErrorKind::NotFound));
                }
                Ok(StartOutcome::Changed)
            }
            Started::Held(Hold::Checked { view }) => {
                if !still_valid() {
                    return Err(ApiError::new(ApiErrorKind::NotFound));
                }
                Ok(StartOutcome::Checked(Box::new(view)))
            }
        }
    }
}
