//! One attempt at running a job from a start label to completion — or to a
//! pause, reconnect, cancel or failure. An attempt re-reads the source from
//! the spool (or memory) and re-encodes it, so resumed pages are
//! byte-identical to the originals as long as the stored options and
//! `render_time` are reused (deterministic resume, per the spec).

use std::time::{Duration, Instant};

use reyin_model::Error;
use reyin_model::driver::{Confirmation, InteractiveEncoder, ReplyFraming};
use reyin_model::event::{JobState, PauseReason};
use reyin_model::ids::JobId;
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::status::PrinterStatus;
use reyin_model::transport::{Transport, TransportError};

use crate::actor::{self, Actor};
use crate::journal::JobRow;
use crate::pipeline::{self, ProducerPlan, SourceEvent, geometry};
use crate::recovery::{self, Recover};
use crate::track::Tracker;

/// How many pages may be written beyond the last confirmed one (spec: 2).
const MAX_PAGES_AHEAD: u32 = 2;
/// Throttle for journal progress writes (spec: at most every 250 ms).
const PROGRESS_FLUSH: Duration = Duration::from_millis(250);
/// Delay between confirmation polls while a job runs.
const CONFIRM_POLL: Duration = Duration::from_millis(250);

/// The result of one attempt.
pub(crate) enum Outcome {
    /// Every label written and confirmed; spool may be deleted.
    Completed,
    /// The user (or a shutdown) canceled the job.
    Canceled,
    /// Unrecoverable error; the job fails with this error.
    Failed(Error),
    /// Stopped until the printer is ready / a user decides.
    Paused(PauseReason),
    /// The link is lost; the actor waits for the same device and re-attempts.
    Reconnecting,
}

enum End {
    Error(Error),
    Recover(Recover),
    /// An outcome reached deep in a helper (cancel/shutdown mid-confirm).
    Outcome(Outcome),
}

/// Outcome after a failed write: a cancel accepted in flight wins over a
/// reconnect, so the flag is not silently discarded.
fn recovered_outcome(canceled: Option<JobId>, job: JobId) -> Outcome {
    if canceled == Some(job) {
        Outcome::Canceled
    } else {
        Outcome::Reconnecting
    }
}

pub(crate) async fn run(actor: &mut Actor, row: &JobRow, start_label: u32) -> Outcome {
    let job = row.id;
    let outcome = match drive(actor, row, start_label).await {
        Ok(outcome) => outcome,
        Err(End::Outcome(o)) => o,
        Err(End::Error(e)) => {
            if actor.manager_gone() {
                Outcome::Paused(PauseReason::HostRestarted)
            } else {
                Outcome::Failed(e)
            }
        }
        Err(End::Recover(Recover::Abort(e))) => {
            if actor.manager_gone() {
                Outcome::Paused(PauseReason::HostRestarted)
            } else {
                Outcome::Failed(e)
            }
        }
        Err(End::Recover(Recover::Fault(reasons))) => {
            Outcome::Paused(PauseReason::Printer { reasons })
        }
        Err(End::Recover(Recover::Stop)) => {
            // The last write may be aborted mid-stream; never reuse that link.
            actor.close_transport().await;
            Outcome::Paused(PauseReason::HostRestarted)
        }
        Err(End::Recover(Recover::Reopen | Recover::Retry { .. })) => {
            actor.close_transport().await;
            if actor.manager_gone() {
                Outcome::Paused(PauseReason::HostRestarted)
            } else {
                recovered_outcome(actor.canceled_current(), job)
            }
        }
    };
    actor.clear_canceled(job);
    outcome
}

/// Validate raster geometry before status/setup I/O, spool reads or encoders.
pub(crate) fn resolve_print_geometry(
    driver: &dyn reyin_model::driver::Driver,
    profile: &reyin_model::device::DeviceProfile,
    row: &JobRow,
) -> Result<
    (
        reyin_model::options::ResolvedOptions,
        Option<reyin_model::units::Dots>,
    ),
    Error,
> {
    let raw = matches!(&row.format, reyin_model::document::DocumentFormat::Raw(_));
    resolve_geometry(driver, profile, &row.options, raw)
}

/// Resolve `options` against the driver's capabilities and, unless the job is a
/// raw stream, the printable width in dots. The one place both the print path
/// and the label preflight take this decision.
pub(crate) fn resolve_geometry(
    driver: &dyn reyin_model::driver::Driver,
    profile: &reyin_model::device::DeviceProfile,
    job_options: &reyin_model::options::PrintOptions,
    raw: bool,
) -> Result<
    (
        reyin_model::options::ResolvedOptions,
        Option<reyin_model::units::Dots>,
    ),
    Error,
> {
    let capabilities = driver.capabilities(profile);
    let options = job_options.resolve(&capabilities).map_err(|violations| {
        Error::new(
            reyin_model::ErrorCode::EUnsupportedOption,
            violations
                .iter()
                .map(|v| format!("{}: {} (allowed: {})", v.field, v.value, v.allowed))
                .collect::<Vec<_>>()
                .join("; "),
        )
    })?;
    let width = if raw {
        None
    } else {
        let maximum = geometry::printable_width(
            options.media_size.width,
            options.resolution.x,
            capabilities.max_width.0,
        )?;
        let width = driver.printable_width(profile, &options)?;
        if width.0 == 0 || width.0 > maximum {
            return Err(Error::new(
                reyin_model::ErrorCode::EUnsupportedOption,
                format!(
                    "driver printable width {} is outside 1..={maximum}",
                    width.0
                ),
            ));
        }
        Some(width)
    };
    Ok((options, width))
}

async fn drive(actor: &mut Actor, row: &JobRow, start_label: u32) -> Result<Outcome, End> {
    let profile = actor.profile().map_err(End::Error)?;
    let driver = actor.driver().map_err(End::Error)?;
    let (options, printable_width) =
        resolve_print_geometry(&*driver, &profile, row).map_err(End::Error)?;
    let copies = options.copies.max(1);

    // Source bytes: secrets live in memory; everything else comes from the
    // spool (read again on every attempt for deterministic resume).
    let data = if row.contains_secrets {
        actor.secrets_document(&row.id).ok_or_else(|| {
            End::Error(Error::new(
                reyin_model::ErrorCode::EJobNotFound,
                "secret document is no longer in memory",
            ))
        })?
    } else {
        actor
            .shared
            .spool
            .read_document(row.id)
            .await
            .map_err(End::Error)?
    };

    // Mark processing and work on that fresh snapshot: everything written
    // back during the attempt (progress, totals) must not resurrect stale
    // fields from the pending row.
    let row = &{
        let mut fresh = row.clone();
        fresh.state = JobState::Processing;
        fresh.pause_reason = None;
        actor
            .shared
            .journal
            .update_job(&fresh)
            .await
            .map_err(End::Error)?;
        fresh
    };

    // Probe encoder interactivity with a throwaway instance (cheap: encoders
    // allocate empty buffers until bands arrive).
    let mut probe = driver
        .new_job(
            &profile,
            &JobSetup {
                job: row.id,
                options: options.clone(),
                copies: 1,
                pages: None,
                title: String::new(),
            },
        )
        .map_err(End::Error)?;
    let interactive = probe.interactive().is_some();
    drop(probe);

    // Copies: the driver repeats pages itself only for streaming
    // `BatchCounter` drivers (ZPL `^PQ`). Interactive drivers confirm one
    // page at a time and `PageReplies`/`None` drivers confirm per emitted
    // page, so copies are expanded in software for them (one emission is
    // exactly one label — see the crate spec, "Copies").
    let native = pipeline::native_copies(&*driver, &profile) && !interactive && start_label == 0;
    let (emissions_per_page, setup_copies, labels_per_emission) = if native {
        (1u32, copies, copies)
    } else {
        (copies, 1u32, 1u32)
    };
    let mut encoder = driver
        .new_job(
            &profile,
            &JobSetup {
                job: row.id,
                options: options.clone(),
                copies: setup_copies,
                pages: None,
                title: row.title.clone(),
            },
        )
        .map_err(End::Error)?;

    let link = actor.ensure_transport().await.map_err(classify_open)?;

    let mut out: Vec<u8> = Vec::new();
    encoder.begin_job(&mut out).map_err(End::Error)?;

    let plan = ProducerPlan {
        format: row.format.clone(),
        data,
        options: options.clone(),
        printable_width,
        start_label,
        emissions_per_page,
        #[cfg(feature = "render")]
        render_time: row.render_time,
        #[cfg(feature = "render")]
        language: driver.language(),
        pre_fitted: matches!(row.format, reyin_model::document::DocumentFormat::Pdf),
        #[cfg(feature = "pdf")]
        pdf_backend: actor.pdf_backend(),
    };
    let runtime = actor.runtime();
    let mut events = pipeline::spawn_producer(&runtime, plan);
    #[cfg(test)]
    if let Some(fault) = actor.producer_fault() {
        events = pipeline::with_producer_fault(&runtime, events, fault);
    }

    // Counters are absolute across attempts: a resume re-encodes from
    // `start_label`, so seed with the labels already accounted for.
    let mut tracker = Tracker::new(driver.confirmation());
    tracker.sent = start_label;
    tracker.confirmed = row.labels_confirmed.min(start_label);
    let mut written: usize = 0;
    let mut page_ends: Vec<usize> = Vec::new();
    let mut open_page: Option<(PageSetup, geometry::PageSpec)> = None;
    let mut begun = false;
    let mut last_flush = Instant::now();

    // The confirmation window only bounds pages-in-doubt when mid-job
    // confirmation is possible at all; write-only links with `Confirmation::None`
    // get their whole job written and drain at the end (spec flow control).
    let windowed = match driver.confirmation() {
        Confirmation::BatchCounter | Confirmation::PageReplies => true,
        Confirmation::None => false,
    };

    loop {
        match checkpoint(actor, row.id).await? {
            Check::Proceed => {}
            Check::Canceled => {
                return finish_cancel(actor, &*driver, std::sync::Arc::clone(&link)).await;
            }
            Check::Shutdown => {
                flush_progress(actor, row, &tracker, &mut last_flush, true).await;
                return Ok(Outcome::Paused(PauseReason::HostRestarted));
            }
        }

        let event = match events.recv().await {
            Some(event) => event,
            // A stream that closes without `End` did not finish the document (a
            // producer that died without `Failed`, SE-3 M3): fail the job. Bytes of
            // an open page are still in `out` and are never written.
            None => return Err(End::Error(unfinished_document())),
        };
        match event {
            SourceEvent::Failed(e) => return Err(End::Error(e)),
            // A finished document has opened and closed every page.
            SourceEvent::End if !begun || open_page.is_some() => {
                return Err(End::Error(unfinished_document()));
            }
            SourceEvent::End => break,
            SourceEvent::Begin { pages } => {
                begun = true;
                let total = pages.and_then(|p| geometry::labels_total(Some(p), copies));
                let mut fresh = row.clone();
                fresh.labels_total = total;
                actor
                    .shared
                    .journal
                    .update_job(&fresh)
                    .await
                    .map_err(End::Error)?;
            }
            SourceEvent::Raw { data } => {
                encoder.raw(&data, &mut out).map_err(End::Error)?;
                encoder.end_job(&mut out).map_err(End::Error)?;
                if let Err(end) =
                    write_bytes(actor, std::sync::Arc::clone(&link), &out[written..]).await
                {
                    if matches!(end, End::Recover(Recover::Stop)) {
                        // The raw stream may already have reached the printer. It
                        // always restarts as a whole on resume, so count the unit
                        // as possibly sent to force the doubtful decision.
                        tracker.page_written();
                        flush_progress(actor, row, &tracker, &mut last_flush, true).await;
                    }
                    return Err(end);
                }
                tracker.page_written();
                flush_progress(actor, row, &tracker, &mut last_flush, false).await;
                confirm_all(
                    actor,
                    row.id,
                    std::sync::Arc::clone(&link),
                    &*driver,
                    &mut tracker,
                    row,
                    &mut last_flush,
                )
                .await?;
                flush_progress(actor, row, &tracker, &mut last_flush, true).await;
                return Ok(Outcome::Completed);
            }
            #[cfg(feature = "render")]
            SourceEvent::ElementRaw { data } => {
                if open_page.is_none() {
                    return Err(End::Error(crate::error::invalid(
                        "raw element outside a page",
                    )));
                }
                // The submit-time preflight already ran the allow-list and named the
                // element (numbered in document order from 1); this is the encoder's
                // own check of the same bytes, the last line of defence.
                encoder.raw(&data, &mut out).map_err(End::Error)?;
            }
            SourceEvent::Page { setup } => {
                let spec = geometry::PageSpec {
                    width: setup.width.0,
                    length: setup.length.0,
                    dpi: setup.dpi,
                };
                spec.validate().map_err(End::Error)?;
                encoder.begin_page(&setup, &mut out).map_err(End::Error)?;
                open_page = Some((setup, spec));
            }
            SourceEvent::Band {
                y,
                rows,
                width,
                data,
            } => {
                let Some((_setup, spec)) = &open_page else {
                    return Err(End::Error(crate::error::internal("band outside a page")));
                };
                // Geometry validation before any write.
                spec.check_band(y, rows, width).map_err(End::Error)?;
                let stride = RasterBand::min_stride(width);
                let band = RasterBand {
                    y,
                    rows,
                    width,
                    stride,
                    data: &data,
                };
                encoder.band(&band, &mut out).map_err(End::Error)?;
            }
            SourceEvent::PageEnd => {
                let Some((setup, _spec)) = open_page.take() else {
                    return Err(End::Error(crate::error::internal(
                        "page end without a page",
                    )));
                };
                encoder.end_page(&setup, &mut out).map_err(End::Error)?;
                if interactive {
                    // The walk writes and confirms; nothing hits `out`.
                    continue;
                }
                page_ends.push(out.len());
                write_window(
                    actor,
                    std::sync::Arc::clone(&link),
                    &*driver,
                    &mut out,
                    &mut page_ends,
                    &mut written,
                    &mut tracker,
                    labels_per_emission,
                    windowed,
                    row,
                    &mut last_flush,
                )
                .await?;
            }
        }
    }

    // Producer done: finish the encoding.
    encoder.end_job(&mut out).map_err(End::Error)?;
    if let Some(interactive) = encoder.interactive() {
        run_interactive(
            actor,
            &*driver,
            std::sync::Arc::clone(&link),
            interactive,
            &mut tracker,
            row,
            &mut last_flush,
        )
        .await?;
    } else {
        if written < out.len() {
            write_bytes(actor, std::sync::Arc::clone(&link), &out[written..]).await?;
        }
        confirm_all(
            actor,
            row.id,
            std::sync::Arc::clone(&link),
            &*driver,
            &mut tracker,
            row,
            &mut last_flush,
        )
        .await?;
    }
    flush_progress(actor, row, &tracker, &mut last_flush, true).await;
    Ok(Outcome::Completed)
}

fn unfinished_document() -> Error {
    crate::error::internal("the document stream ended before the document did")
}

enum Check {
    Proceed,
    Canceled,
    Shutdown,
}

async fn checkpoint(actor: &mut Actor, job: JobId) -> Result<Check, End> {
    // Drain first so a command deferred during the write (including Shutdown and a
    // cancel for a parked job) is observed here.
    let cp = actor::drain(actor).await;
    // Cancel wins over shutdown: a cancel already acked to the client must not be
    // undone by a concurrent shutdown (the job would otherwise end Paused).
    if cp.cancel_current || actor.canceled_current() == Some(job) {
        return Ok(Check::Canceled);
    }
    if cp.shutdown || actor.shutting_down() || actor.manager_gone() {
        return Ok(Check::Shutdown);
    }
    Ok(Check::Proceed)
}

/// Write pages whose index is within the confirmation window; after each
/// write, run the confirmation walk for the strategy.
#[allow(clippy::too_many_arguments)]
async fn write_window(
    actor: &mut Actor,
    link: std::sync::Arc<dyn Transport>,
    driver: &dyn reyin_model::driver::Driver,
    out: &mut Vec<u8>,
    page_ends: &mut Vec<usize>,
    written: &mut usize,
    tracker: &mut Tracker,
    labels_per_emission: u32,
    windowed: bool,
    row: &JobRow,
    last_flush: &mut Instant,
) -> Result<(), End> {
    let lpe = labels_per_emission.max(1);
    let mut pages_written = written_page_index(page_ends, *written);
    // Keep memory flat: drop bytes once written and make the remaining
    // page-end offsets relative to the drained buffer.
    if *written > 0 {
        out.drain(..*written);
        for end in page_ends.iter_mut() {
            *end -= *written;
        }
        page_ends.drain(..pages_written);
        *written = 0;
        pages_written = 0;
    }
    while pages_written < page_ends.len() {
        let outstanding_pages = tracker.sent.saturating_sub(tracker.confirmed).div_ceil(lpe);
        if !windowed || outstanding_pages < MAX_PAGES_AHEAD {
            let end = page_ends[pages_written];
            if let Err(end) =
                write_bytes(actor, std::sync::Arc::clone(&link), &out[*written..end]).await
            {
                if matches!(end, End::Recover(Recover::Stop)) {
                    // The write may already have reached the printer before the
                    // stop aborted it. Count the page as possibly sent and persist
                    // it, so a resume's doubtful range includes it instead of
                    // silently reprinting an already-delivered label.
                    for _ in 0..lpe {
                        tracker.page_written();
                    }
                    flush_progress(actor, row, tracker, last_flush, true).await;
                }
                return Err(end);
            }
            *written = end;
            for _ in 0..lpe {
                tracker.page_written();
            }
            flush_progress(actor, row, tracker, last_flush, false).await;
            pages_written += 1;
        } else {
            // Window full: wait for the printer to catch up.
            confirm_until(
                actor,
                row.id,
                std::sync::Arc::clone(&link),
                driver,
                tracker,
                tracker.sent,
                row,
                last_flush,
                false,
            )
            .await?;
            if tracker.sent.saturating_sub(tracker.confirmed).div_ceil(lpe) >= MAX_PAGES_AHEAD {
                tokio::time::sleep(CONFIRM_POLL).await;
            }
        }
    }
    Ok(())
}

fn written_page_index(page_ends: &[usize], written: usize) -> usize {
    page_ends.iter().take_while(|&&end| end <= written).count()
}

/// Final confirmation for everything written.
async fn confirm_all(
    actor: &mut Actor,
    job: JobId,
    link: std::sync::Arc<dyn Transport>,
    driver: &dyn reyin_model::driver::Driver,
    tracker: &mut Tracker,
    row: &JobRow,
    last_flush: &mut Instant,
) -> Result<(), End> {
    match driver.confirmation() {
        Confirmation::BatchCounter | Confirmation::PageReplies => {
            confirm_until(
                actor,
                job,
                link,
                driver,
                tracker,
                tracker.sent,
                row,
                last_flush,
                false,
            )
            .await
        }
        Confirmation::None => {
            if link.info().bidirectional {
                // A printer that never answers status queries (many clones) is
                // confirmed by the drain deadline instead of timing out as "lost".
                confirm_until(
                    actor,
                    job,
                    link,
                    driver,
                    tracker,
                    tracker.sent,
                    row,
                    last_flush,
                    true,
                )
                .await
            } else {
                // Write-only link: everything is confirmed after the drain
                // deadline (spec).
                drain_confirm(actor, job, link, driver, tracker, row, last_flush).await
            }
        }
    }
}

/// Confirm by waiting out the drain deadline (write-only links, and bidirectional
/// printers that never answer status queries).
async fn drain_confirm(
    actor: &mut Actor,
    job: JobId,
    link: std::sync::Arc<dyn Transport>,
    driver: &dyn reyin_model::driver::Driver,
    tracker: &mut Tracker,
    row: &JobRow,
    last_flush: &mut Instant,
) -> Result<(), End> {
    let deadline = tokio::time::Instant::now() + tracker.drain_timeout();
    loop {
        match checkpoint(actor, job).await? {
            Check::Proceed => {}
            Check::Canceled => {
                flush_progress(actor, row, tracker, last_flush, true).await;
                return Err(End::Outcome(
                    finish_cancel(actor, driver, std::sync::Arc::clone(&link)).await?,
                ));
            }
            Check::Shutdown => {
                flush_progress(actor, row, tracker, last_flush, true).await;
                return Err(End::Outcome(Outcome::Paused(PauseReason::HostRestarted)));
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        tokio::time::sleep_until(deadline.min(now + CONFIRM_POLL)).await;
    }
    tracker.drain();
    Ok(())
}

/// Consecutive silent polls, with no reply ever received, before the engine starts
/// confirming by the drain deadline instead (still polling: a late reply or a fault
/// during the drain window is seen and wins).
const SILENT_POLLS_BEFORE_DRAIN: u32 = 6;

/// Consecutive unparseable replies before the job fails (a wrong driver or a noisy
/// device); one stray reply never does.
const GARBAGE_POLLS_BEFORE_FAIL: u32 = 6;

/// Poll until `tracker.confirmed >= target`, the printer reports a blocking
/// fault, or the confirmation deadline passes (then the link is treated as
/// lost).
///
/// The deadline restarts while the printer shows progress (a confirmed label, or for
/// drivers without counters a `Processing` state), up to a hard ceiling, so a long job
/// is never cut off while it works but a stuck printer cannot hold it forever. With
/// `silent_fallback`, a printer that has never answered a status query is confirmed
/// by the drain deadline instead of timing out as a lost link; polling continues
/// during that window.
#[allow(clippy::too_many_arguments)]
async fn confirm_until(
    actor: &mut Actor,
    job: JobId,
    link: std::sync::Arc<dyn Transport>,
    driver: &dyn reyin_model::driver::Driver,
    tracker: &mut Tracker,
    target: u32,
    row: &JobRow,
    last_flush: &mut Instant,
    silent_fallback: bool,
) -> Result<(), End> {
    if tracker.confirmed >= target {
        return Ok(());
    }
    let started = Instant::now();
    let hard_deadline = started + recovery::CONFIRM_CEILING;
    let mut deadline = started + recovery::CONFIRM_TIMEOUT;
    let mut drain_deadline: Option<tokio::time::Instant> = None;
    let (mut silent_polls, mut garbage_polls, mut replied) = (0u32, 0u32, false);
    loop {
        match checkpoint(actor, job).await? {
            Check::Proceed => {}
            Check::Canceled => {
                flush_progress(actor, row, tracker, last_flush, true).await;
                let outcome = finish_cancel(actor, driver, std::sync::Arc::clone(&link)).await?;
                return Err(End::Outcome(outcome));
            }
            Check::Shutdown => {
                flush_progress(actor, row, tracker, last_flush, true).await;
                return Err(End::Outcome(Outcome::Paused(PauseReason::HostRestarted)));
            }
        }
        match poll_status_detail(std::sync::Arc::clone(&link), driver).await? {
            Poll::Status(status) => {
                replied = true;
                (silent_polls, garbage_polls, drain_deadline) = (0, 0, None);
                // Fold the counter in first: a fault reply still tells us how
                // many labels printed before the fault (doubtful-range math).
                let advanced = tracker.on_status(&status);
                actor.last_status = Some(status.clone());
                actor.bus.publish(reyin_model::event::Event::PrinterStatus {
                    id: actor.row.id.clone(),
                    status: status.clone(),
                });
                let mut reasons = recovery::blocking_reasons(&status);
                if reasons.is_empty()
                    && tracker.confirmed < target
                    && status.state == reyin_model::status::PrinterState::Stopped
                {
                    // Stopped for a reason the engine does not classify (a pause, an
                    // unknown error bit) with labels still unconfirmed: ask the user now
                    // instead of timing out silently.
                    reasons = status.reasons.iter().cloned().collect();
                    if reasons.is_empty() {
                        reasons.push(reyin_model::status::StateReason::Other("stopped".into()));
                    }
                }
                if !reasons.is_empty() {
                    flush_progress(actor, row, tracker, last_flush, true).await;
                    return Err(End::Recover(Recover::Fault(reasons)));
                }
                let working = status.state == reyin_model::status::PrinterState::Processing
                    && matches!(driver.confirmation(), Confirmation::None);
                if advanced || working {
                    deadline = (Instant::now() + recovery::CONFIRM_TIMEOUT).min(hard_deadline);
                }
            }
            Poll::Silent => {
                garbage_polls = 0;
                silent_polls = silent_polls.saturating_add(1);
                if silent_fallback
                    && !replied
                    && silent_polls >= SILENT_POLLS_BEFORE_DRAIN
                    && drain_deadline.is_none()
                {
                    tracing::debug!(
                        polls = silent_polls,
                        "printer never answered a status query; confirming by drain"
                    );
                    drain_deadline = Some(tokio::time::Instant::now() + tracker.drain_timeout());
                }
            }
            Poll::Garbage(error) => {
                silent_polls = 0;
                garbage_polls = garbage_polls.saturating_add(1);
                tracing::warn!(error = %error, polls = garbage_polls, "unparseable status reply");
                if garbage_polls >= GARBAGE_POLLS_BEFORE_FAIL {
                    flush_progress(actor, row, tracker, last_flush, true).await;
                    return Err(End::Error(error));
                }
            }
        }
        if tracker.confirmed >= target {
            return Ok(());
        }
        match drain_deadline {
            Some(drain_end) if tokio::time::Instant::now() >= drain_end => {
                tracker.drain();
                return Ok(());
            }
            Some(_) => {}
            None if Instant::now() >= deadline => {
                flush_progress(actor, row, tracker, last_flush, true).await;
                return Err(End::Recover(Recover::Reopen));
            }
            None => {}
        }
        tokio::time::sleep(CONFIRM_POLL).await;
    }
}

/// The interactive walk (Niimbot and friends): all bands were pushed during
/// the event loop; now drive `next_step` to completion.
async fn run_interactive(
    actor: &mut Actor,
    driver: &dyn reyin_model::driver::Driver,
    link: std::sync::Arc<dyn Transport>,
    interactive: &mut dyn InteractiveEncoder,
    tracker: &mut Tracker,
    row: &JobRow,
    last_flush: &mut Instant,
) -> Result<(), End> {
    let mut reply: Option<Vec<u8>> = None;
    loop {
        match checkpoint(actor, row.id).await? {
            Check::Proceed => {}
            Check::Canceled => {
                return finish_cancel(actor, driver, std::sync::Arc::clone(&link))
                    .await
                    .map(|_| ())
                    .map_err(|e| match e {
                        End::Outcome(o) => End::Outcome(o),
                        other => other,
                    })
                    .and(Err(End::Outcome(Outcome::Canceled)));
            }
            Check::Shutdown => {
                flush_progress(actor, row, tracker, last_flush, true).await;
                return Err(End::Outcome(Outcome::Paused(PauseReason::HostRestarted)));
            }
        }
        let step = interactive
            .next_step(reply.as_deref())
            .map_err(End::Error)?;
        let Some(step) = step else {
            break;
        };
        let mut attempts = 0u32;
        loop {
            match link.write_all(&step.send).await {
                Ok(()) => break,
                Err(e) => {
                    if recovery::needs_soft_reset(&e) {
                        actor.transport_generation = actor.transport_generation.wrapping_add(1);
                        let _ = link.soft_reset().await;
                        return Err(End::Recover(Recover::Reopen));
                    }
                    match recovery::classify_transport(e, attempts) {
                        Recover::Retry { backoff } => {
                            tokio::time::sleep(backoff).await;
                            attempts += 1;
                        }
                        other => return Err(End::Recover(other)),
                    }
                }
            }
        }
        reply = None;
        if let Some(framing) = &step.expect {
            match read_reply(&*link, framing, step.timeout_ms).await {
                Ok(bytes) => reply = bytes,
                Err(e) => {
                    return Err(End::Recover(match e {
                        TransportError::Timeout => Recover::Reopen,
                        other => match recovery::classify_transport(other, 3) {
                            Recover::Retry { .. } => Recover::Reopen,
                            verdict => verdict,
                        },
                    }));
                }
            }
        }
        if step.page_completed {
            // The driver's own counter confirmed one page: its bytes are
            // fully written, so sent and confirmed advance together (no
            // doubtful labels for interactive drivers).
            tracker.page_written();
            tracker.drain();
            flush_progress(actor, row, tracker, last_flush, false).await;
        }
    }
    if tracker.confirmed < tracker.sent {
        tracker.drain();
        flush_progress(actor, row, tracker, last_flush, true).await;
    }
    Ok(())
}

async fn finish_cancel(
    actor: &mut Actor,
    driver: &dyn reyin_model::driver::Driver,
    link: std::sync::Arc<dyn Transport>,
) -> Result<Outcome, End> {
    let mut out = Vec::new();
    if driver.cancel_commands(&mut out).is_some() && !out.is_empty() {
        let _ = actor.write_with_retry(link, &out).await;
    }
    Ok(Outcome::Canceled)
}

/// Write bytes with the retry/backoff/soft-reset escalation.
async fn write_bytes(
    actor: &mut Actor,
    link: std::sync::Arc<dyn Transport>,
    bytes: &[u8],
) -> Result<(), End> {
    #[cfg(all(test, feature = "formats"))]
    crate::crash_tests::checkpoint("wire-before");
    actor
        .write_with_retry(link, bytes)
        .await
        .map_err(End::Recover)?;
    #[cfg(all(test, feature = "formats"))]
    crate::crash_tests::checkpoint("wire-after");
    Ok(())
}

fn classify_open(e: Error) -> End {
    // Opening failed: retryable errors become a reconnect; typed errors
    // (permission, unsupported) fail the job.
    if e.retryable {
        End::Recover(Recover::Reopen)
    } else {
        End::Error(e)
    }
}

/// Outcome of one status poll.
enum Poll {
    /// A parsed status.
    Status(PrinterStatus),
    /// No reply, or an incomplete one.
    Silent,
    /// A reply the driver could not parse.
    Garbage(Error),
}

/// How long `flush_input` waits for stale bytes per read. Zero: surplus bytes that came
/// in the same transfer as the previous reply (the CR LF tail of a status byte) sit in
/// the transport's own buffer and are returned at once. Bytes that arrive later, on
/// their own, are not caught here (unverified on real USB hardware).
const FLUSH_WAIT: Duration = Duration::ZERO;

/// Poll one status from the printer, strategy-aware.
async fn poll_status_detail(
    link: std::sync::Arc<dyn Transport>,
    driver: &dyn reyin_model::driver::Driver,
) -> Result<Poll, End> {
    let status = if let Some(query) = driver.status_query() {
        let unsolicited = if matches!(driver.confirmation(), Confirmation::PageReplies) {
            read_reply(&*link, &query.reply, query.timeout_ms).await
        } else {
            Ok(None)
        };
        match unsolicited {
            Ok(Some(reply)) => Some(reply),
            Ok(None) => {
                if !matches!(driver.confirmation(), Confirmation::PageReplies) {
                    // Bytes left over from an earlier reply (a clone that appends CR LF,
                    // or a late answer) would be read as this query's answer and
                    // desynchronise every later poll. Page-reply drivers get unsolicited
                    // frames, which must not be discarded.
                    flush_input(std::sync::Arc::clone(&link)).await;
                }
                match actor::write_and_read(&*link, query.request, &query.reply, query.timeout_ms)
                    .await
                {
                    Ok(reply) => reply,
                    Err(e) => return Err(End::Recover(recovery::classify_transport(e, 3))),
                }
            }
            Err(e) => return Err(End::Recover(recovery::classify_transport(e, 3))),
        }
    } else if let Ok(Some(port)) = link.port_status().await {
        // Out-of-band fallback (USB GET_PORT_STATUS).
        let mut status = PrinterStatus::idle();
        if port.paper_empty {
            status.state = reyin_model::status::PrinterState::Stopped;
            status
                .reasons
                .insert(reyin_model::status::StateReason::MediaEmpty);
        }
        return Ok(Poll::Status(status));
    } else {
        match read_reply(&*link, &ReplyFraming::Fixed(64), 500).await {
            Ok(reply) => reply,
            Err(e) => return Err(End::Recover(recovery::classify_transport(e, 3))),
        }
    };
    match status {
        Some(bytes) => match driver.parse_status(&bytes) {
            Ok(reyin_model::driver::StatusParse::Complete(status)) => Ok(Poll::Status(status)),
            Ok(reyin_model::driver::StatusParse::NeedMore) => Ok(Poll::Silent),
            Err(error) => Ok(Poll::Garbage(error)),
        },
        None => Ok(Poll::Silent),
    }
}

/// Poll one status as an `Option` (tests): a garbage reply counts as no status.
#[cfg(test)]
async fn poll_status(
    link: std::sync::Arc<dyn Transport>,
    driver: &dyn reyin_model::driver::Driver,
) -> Result<Option<PrinterStatus>, End> {
    Ok(match poll_status_detail(link, driver).await? {
        Poll::Status(status) => Some(status),
        Poll::Silent | Poll::Garbage(_) => None,
    })
}

/// Discard any input the printer already sent (bounded: at most 16 reads of `FLUSH_WAIT`).
async fn flush_input(link: std::sync::Arc<dyn Transport>) {
    let mut scratch = [0u8; 512];
    for _ in 0..16 {
        match link.read(&mut scratch, FLUSH_WAIT).await {
            Ok(n) if n > 0 => {}
            _ => break,
        }
    }
}

/// Read one framed reply; `Ok(None)` on timeout with no data.
pub(crate) async fn read_reply(
    link: &dyn Transport,
    framing: &ReplyFraming,
    timeout_ms: u32,
) -> Result<Option<Vec<u8>>, TransportError> {
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    let mut buf: Vec<u8> = Vec::new();
    let mut scratch = [0u8; 8192];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(TransportError::Pipe("partial reply timed out".into()))
            };
        }
        // A fixed reply can be followed immediately by another completion
        // notification. Never consume bytes belonging to that next frame.
        let read_len = match framing {
            reyin_model::driver::ReplyFraming::Fixed(len) => {
                len.saturating_sub(buf.len()).min(scratch.len())
            }
            _ => scratch.len(),
        };
        let n = link.read(&mut scratch[..read_len], remaining).await?;
        if n == 0 {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(TransportError::Pipe("partial reply timed out".into()))
            };
        }
        buf.extend_from_slice(&scratch[..n]);
        match framing.complete_len(&buf) {
            Ok(Some(_)) => return Ok(Some(buf)),
            Ok(None) => continue,
            Err(e) => return Err(TransportError::Pipe(e.message)),
        }
    }
}

/// Persist `labels_sent` / `labels_confirmed` (always — the journal must
/// be truthful at every state change) and publish a progress event
/// (throttled to every 250 ms, per the spec).
async fn flush_progress(
    actor: &mut Actor,
    row: &JobRow,
    tracker: &Tracker,
    last_flush: &mut Instant,
    force: bool,
) {
    let sent = tracker.sent;
    let confirmed = tracker.confirmed.min(tracker.sent);
    let changed = sent != row.labels_sent || confirmed != row.labels_confirmed;
    #[cfg(all(test, feature = "formats"))]
    crate::crash_tests::checkpoint("progress-before");
    let _ = actor
        .shared
        .journal
        .set_progress(row.id, sent, confirmed)
        .await;
    #[cfg(all(test, feature = "formats"))]
    crate::crash_tests::checkpoint("progress-after");
    let due = force || last_flush.elapsed() >= PROGRESS_FLUSH;
    if changed && due {
        *last_flush = Instant::now();
        actor.bus.publish(reyin_model::event::Event::JobProgress {
            job: row.id,
            sent,
            confirmed,
            total: row.labels_total,
        });
    }
}

#[cfg(test)]
mod reply_tests {
    use super::*;
    use reyin_model::{
        testing::LoopbackTransport,
        transport::{DeviceAddress, TransportInfo, TransportKind},
    };

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn fixed_read_preserves_coalesced_completion_frames() {
        let link = LoopbackTransport::new(TransportInfo {
            address: DeviceAddress {
                kind: TransportKind::Sim,
                address: "frames".into(),
            },
            mtu: None,
            bidirectional: true,
        });
        link.push_reply([vec![1; 32], vec![2; 32], vec![3; 32]].concat());
        for value in 1..=3 {
            assert_eq!(
                read_reply(&link, &ReplyFraming::Fixed(32), 100)
                    .await
                    .unwrap(),
                Some(vec![value; 32])
            );
        }
    }
    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn page_completions_do_not_accumulate_stale_status_queries() {
        let link = std::sync::Arc::new(LoopbackTransport::new(TransportInfo {
            address: DeviceAddress {
                kind: TransportKind::Sim,
                address: "completion-queue".into(),
            },
            mtu: None,
            bidirectional: true,
        }));
        let completion = reyin_sim::brother::status_reply(true, false, false);
        link.push_reply([completion.clone(), completion.clone(), completion].concat());
        for _ in 0..3 {
            let object: std::sync::Arc<dyn Transport> = link.clone();
            let Ok(Some(status)) =
                poll_status(object, &reyin_driver_brother_ql::BrotherQlDriver).await
            else {
                panic!("completion must parse");
            };
            assert!(status.page_completed);
        }
        assert!(
            link.written().is_empty(),
            "unsolicited completions must be drained before requesting more replies"
        );
    }
    #[tokio::test]
    async fn partial_completion_timeout_never_falls_back_to_a_query() {
        let link = std::sync::Arc::new(LoopbackTransport::new(TransportInfo {
            address: DeviceAddress {
                kind: TransportKind::Sim,
                address: "partial".into(),
            },
            mtu: None,
            bidirectional: true,
        }));
        link.push_reply(reyin_sim::brother::status_reply(true, false, false)[..16].to_vec());
        let object: std::sync::Arc<dyn Transport> = link.clone();
        assert!(matches!(
            poll_status(object, &reyin_driver_brother_ql::BrotherQlDriver).await,
            Err(End::Recover(Recover::Reopen))
        ));
        assert!(
            link.written().is_empty(),
            "partial frame must not mix with query reply"
        );
    }

    #[test]
    fn a_cancel_accepted_during_a_failed_write_stays_canceled() {
        let job = JobId::new();
        assert!(matches!(
            recovered_outcome(Some(job), job),
            Outcome::Canceled
        ));
        assert!(matches!(
            recovered_outcome(None, job),
            Outcome::Reconnecting
        ));
        assert!(matches!(
            recovered_outcome(Some(JobId::new()), job),
            Outcome::Reconnecting
        ));
    }
}
