//! The drawing of the selected row of step 4.
//!
//! The gate (`exposure.rs`) makes the label of a row, with every masked value and every symbol that
//! reads one already replaced ([`Drawable`]); this file only lays it out and draws it with the
//! editor's own renderer, and keeps the newest answer. It never sees a record, a cell or a secret.
//!
//! * **One at a time, newest wins.** The page numbers its requests; the host notes the highest, waits
//!   one turn so a quick run of selections collapses to the last, and never starts a drawing that
//!   is no longer the newest. The renderer cannot be interrupted, so "cancel" means "never start a
//!   stale one" and "drop its answer". The work runs on a blocking thread, one drawing at a time,
//!   and an answer that takes longer than [`DRAW_TIME`] is "could not be drawn". The request is
//!   checked again once it holds the gate, so a request that queued behind a slow drawing and was
//!   replaced meanwhile never renders. A drawing that timed out keeps its thread (the renderer has
//!   no hook to stop it): no new thread starts while it runs, and a request meanwhile is answered
//!   "busy" (the sentence says drawing stays unavailable until the thread ends or the editor is
//!   restarted), so a label that hangs costs at most one thread.
//! * **Caps.** A page of at most [`DRAWING_MAX_DOTS`] dots, a picture of at most
//!   [`DRAWING_PNG_CAP`] bytes, each text cut at [`DRAWING_TEXT_CAP`] characters before it reaches
//!   the renderer (the gate cuts it).
//! * **One kept.** The last drawing is kept, for the plan and mapping it was made for, so selecting
//!   the same row again asks nothing; it is dropped when the plan is released, the step is left, the
//!   application ends, or the mapping changes.
//! * **Wording.** The renderer's own error text is dropped: the answer is one of the fixed reasons.
//!   Layout warnings are dropped too: the engine's checks are the only source of truth.

use super::exposure::Drawable;
use crate::preview::{DrawFault, render_bounded};
use reyin_editor_core::screens::batch::preview_step::{
    DRAWING_MAX_DOTS, DRAWING_PNG_CAP, DrawingReason, RowDrawing,
};
use reyin_render::{FontSet, Renderer};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How long one drawing may take before the answer is "could not be drawn".
pub(super) const DRAW_TIME: Duration = Duration::from_secs(10);

/// The high bit of a plan number marks a pack plan: a batch plan and a pack plan can have the same
/// number, and each flow lets go of its own drawing only.
pub(super) const PACK_PLAN_TAG: u64 = 1 << 63;

/// The drawing kept: for which plan, mapping and row.
struct Kept {
    plan: u64,
    epoch: u64,
    row_no: u64,
    drawing: RowDrawing,
}

/// The drawing side of the host.
pub(super) struct DrawingHost {
    /// The renderer, built once (it holds its own fonts and locks).
    renderer: OnceLock<Arc<Renderer>>,
    /// The plan and the number of the newest request.
    latest: Cell<(u64, u64)>,
    kept: RefCell<Option<Kept>>,
    /// One drawing at a time.
    gate: tokio::sync::Mutex<()>,
    /// A render thread is running (set before it starts, cleared by the thread itself). It stays
    /// set after a timeout until the thread ends.
    running: Arc<AtomicBool>,
    /// How many drawings were started (tests).
    #[cfg(test)]
    pub(super) started: std::sync::atomic::AtomicU64,
    /// Time added to every drawing, to make one slow (tests).
    #[cfg(test)]
    pub(super) slow: Cell<Duration>,
    /// The time a drawing may take (tests make it short).
    #[cfg(test)]
    pub(super) limit: Cell<Duration>,
}

/// Clears the flag when the render thread ends, however it ends.
struct RunningGuard(Arc<AtomicBool>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl DrawingHost {
    pub(super) fn new() -> Self {
        Self {
            renderer: OnceLock::new(),
            latest: Cell::new((0, 0)),
            kept: RefCell::new(None),
            gate: tokio::sync::Mutex::new(()),
            running: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            started: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            slow: Cell::new(Duration::ZERO),
            #[cfg(test)]
            limit: Cell::new(DRAW_TIME),
        }
    }

    /// Note a request: the newest of a plan is the highest number; a new plan starts again.
    pub(super) fn note(&self, plan: u64, draw_no: u64) {
        let (p, n) = self.latest.get();
        if p != plan || draw_no > n {
            self.latest.set((plan, draw_no));
        }
    }

    /// Whether this request is still the newest.
    pub(super) fn is_newest(&self, plan: u64, draw_no: u64) -> bool {
        self.latest.get() == (plan, draw_no)
    }

    /// The kept drawing, when it is the one asked for.
    pub(super) fn kept_for(&self, plan: u64, epoch: u64, row_no: u64) -> Option<RowDrawing> {
        self.kept
            .borrow()
            .as_ref()
            .filter(|k| k.plan == plan && k.epoch == epoch && k.row_no == row_no)
            .map(|k| k.drawing.clone())
    }

    /// Keep this drawing (and no other).
    pub(super) fn keep(&self, plan: u64, epoch: u64, row_no: u64, drawing: &RowDrawing) {
        *self.kept.borrow_mut() = Some(Kept {
            plan,
            epoch,
            row_no,
            drawing: drawing.clone(),
        });
    }

    /// Whether a drawing is kept (tests).
    #[cfg(test)]
    pub(super) fn holds_a_drawing(&self) -> bool {
        self.kept.borrow().is_some()
    }

    /// Let go of the kept drawing and of any request not yet started, of both flows.
    pub(super) fn drop_all(&self) {
        *self.kept.borrow_mut() = None;
        self.latest.set((0, 0));
    }

    /// Let go of what belongs to the batch flow only: a pack entry in flight is not disturbed.
    pub(super) fn drop_batch(&self) {
        self.drop_side(false);
    }

    /// Let go of what belongs to the pack flow only.
    pub(super) fn drop_pack(&self) {
        self.drop_side(true);
    }

    fn drop_side(&self, pack: bool) {
        let mine = |plan: u64| (plan & PACK_PLAN_TAG != 0) == pack;
        if self.kept.borrow().as_ref().is_some_and(|k| mine(k.plan)) {
            *self.kept.borrow_mut() = None;
        }
        if mine(self.latest.get().0) {
            self.latest.set((0, 0));
        }
    }

    fn renderer(&self) -> Arc<Renderer> {
        self.renderer
            .get_or_init(|| Arc::new(Renderer::new(FontSet::bundled())))
            .clone()
    }

    /// How long one drawing may take.
    fn limit(&self) -> Duration {
        #[cfg(test)]
        {
            self.limit.get()
        }
        #[cfg(not(test))]
        {
            DRAW_TIME
        }
    }

    /// Draw a label, unless `newest` says the request was replaced (`None`, and nothing renders).
    /// `newest` is asked once the gate is held, which is when a queued request learns it is stale.
    /// The label is wiped when it is dropped, on the blocking thread, right after the picture is
    /// made.
    pub(super) async fn draw(
        &self,
        drawable: Drawable,
        newest: &dyn Fn() -> bool,
    ) -> Option<Result<RowDrawing, DrawingReason>> {
        let _one_at_a_time = self.gate.lock().await;
        if !newest() {
            return None;
        }
        // A drawing that timed out may still be running: do not start another beside it.
        if self.running.swap(true, Ordering::SeqCst) {
            return Some(Err(DrawingReason::Busy));
        }
        let guard = RunningGuard(Arc::clone(&self.running));
        let renderer = self.renderer();
        #[cfg(test)]
        self.started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(test)]
        let slow = self.slow.get();
        let task = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            #[cfg(test)]
            std::thread::sleep(slow);
            draw_blocking(&renderer, &drawable)
        });
        let answer = match tokio::time::timeout(self.limit(), task).await {
            Ok(Ok(answer)) => answer,
            // A panic in the renderer, or a drawing that took too long.
            Ok(Err(_)) | Err(_) => Err(DrawingReason::CouldNotDraw),
        };
        // Replaced while it was drawn: the answer is not given.
        newest().then_some(answer)
    }
}

/// Lay out and draw the label of a row (on a blocking thread).
fn draw_blocking(renderer: &Renderer, drawable: &Drawable) -> Result<RowDrawing, DrawingReason> {
    let page = render_bounded(renderer, &drawable.label, DRAWING_MAX_DOTS, DRAWING_PNG_CAP)
        .map_err(|fault| match fault {
            DrawFault::TooLarge => DrawingReason::TooLarge,
            DrawFault::Failed => DrawingReason::CouldNotDraw,
        })?;
    Ok(RowDrawing {
        png: page.png,
        width_px: page.page_width as u32,
        height_px: page.page_height as u32,
        dpi: page.dpi.x,
        images_not_drawn: drawable.images,
        hidden_symbols: drawable.hidden,
    })
}
