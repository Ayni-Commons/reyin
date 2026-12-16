//! Real printer discovery and printing for the desktop app.
//!
//! Blocking calls: run them off the UI thread (see `print_tab`). Transports are
//! injectable so tests run against the simulator, never real hardware.

use crate::print_tab::Adjust;
use std::sync::Arc;
use std::time::Duration;

use reyin::{
    Document, DocumentFormat, Drivers, JobState, MediaSize, PrintOptions, PrinterId,
    TransportProvider, Um, blocking::Manager,
};

use crate::printer_picker::FIELD;
#[cfg(test)]
use crate::printer_picker::first_ready_choice;
pub use crate::printer_picker::{PrinterEntry, encode_choice, encode_choice_for, with_profile};

/// How long discovery listens before returning what it found.
const DISCOVER_FOR: Duration = Duration::from_secs(3);

/// How many scans a print makes to find the chosen printer again.
const SCANS_BEFORE_GIVING_UP: usize = 3;

/// A scratch journal directory for one call, so two calls never share state.
fn scratch_dir() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "reyin-editor-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

fn manager(
    transports: Vec<Arc<dyn TransportProvider>>,
    data_dir: std::path::PathBuf,
) -> Result<Manager, String> {
    let mut builder = reyin::Manager::builder().data_dir(data_dir);
    for driver in Drivers::all() {
        builder = builder.driver(driver);
    }
    for transport in transports {
        builder = builder.transport(transport);
    }
    Manager::from_builder(builder).map_err(|e| plain(&e))
}

/// Find printers on the given transports.
pub fn discover_with(
    transports: Vec<Arc<dyn TransportProvider>>,
) -> Result<Vec<PrinterEntry>, String> {
    let scan_bluetooth = transports.iter().any(|provider| {
        matches!(
            provider.kind(),
            reyin::TransportKind::Ble | reyin::TransportKind::BtClassic
        )
    });
    let mut found = Vec::new();
    with_manager(transports, |manager| {
        let pass = manager
            .discover_with_candidates(DISCOVER_FOR)
            .map_err(|e| plain(&e))?;
        found = entries(pass, scan_bluetooth);
        Ok(())
    })?;
    Ok(found)
}

/// Run `rounds` on a manager of its own over `transports`, then shut it down and remove its
/// scratch journal.
fn with_manager(
    transports: Vec<Arc<dyn TransportProvider>>,
    rounds: impl FnOnce(&Manager) -> Result<(), String>,
) -> Result<(), String> {
    let dir = scratch_dir();
    let manager = manager(transports, dir.clone())?;
    let result = rounds(&manager);
    let _ = manager.shutdown();
    drop(manager);
    let _ = std::fs::remove_dir_all(dir);
    result
}

/// The rows of a discovery pass.
fn entries(found: Vec<reyin::DiscoveryResult>, scan_bluetooth: bool) -> Vec<PrinterEntry> {
    found
        .into_iter()
        .map(|snapshot| {
            let p = snapshot.printer;
            PrinterEntry {
                id: p.id.0.clone(),
                scan_bluetooth,
                name: p.name.clone(),
                address: format!("{:?}", p.address),
                needs_setup: p.needs_setup,
                profile_id: p.profile_id.clone(),
                device: p.address.clone(),
                ids: snapshot.ids,
                candidates: snapshot.candidates,
            }
        })
        .collect()
}

/// Add the rows of `more` that `rows` does not have yet (same printer id), keeping the order.
fn merge_rows(rows: &mut Vec<PrinterEntry>, more: Vec<PrinterEntry>) {
    for entry in more {
        if !rows.iter().any(|known| known.id == entry.id) {
            rows.push(entry);
        }
    }
}

/// Look for Bluetooth printers on `transports` in the shared rounds
/// (`crate::print::bluetooth_look`) over one manager, so the platform keeps what each round
/// heard. After each round `on_round` gets every printer found so far; the last list is
/// returned. Blocks: call it off the UI thread.
pub fn discover_bluetooth_rounds(
    transports: Vec<Arc<dyn TransportProvider>>,
    on_round: impl FnMut(&[PrinterEntry]),
) -> Result<Vec<PrinterEntry>, String> {
    let mut rows = Vec::new();
    with_manager(transports, |manager| {
        // The manager's calls block, and this already runs on a thread of its own: a runtime
        // of its own drives the shared rounds here.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .map_err(|_| plain(&reyin::Error::new(reyin::ErrorCode::EInternal, "runtime")))?;
        rows = runtime.block_on(crate::print::bluetooth_look::look_in_rounds(
            |listen| async move {
                manager
                    .discover_with_candidates(listen)
                    .map(|pass| entries(pass, true))
                    .map_err(|e| plain(&e))
            },
            |a: &PrinterEntry, b: &PrinterEntry| a.id == b.id,
            on_round,
        ))?;
        Ok(())
    })?;
    Ok(rows)
}

/// [`discover_noting`] that lists printers as they appear: USB and network printers first,
/// then Bluetooth printers round by round. `on_progress` gets the list each time it may have
/// grown; the full list is returned with the reason Bluetooth was left out, if it was.
pub fn discover_progressively(
    bluetooth: bool,
    mut on_progress: impl FnMut(Vec<PrinterEntry>),
) -> (Result<Vec<PrinterEntry>, String>, Option<String>) {
    let (use_bluetooth, skipped) = plan_bluetooth(bluetooth, bluetooth_unavailable);
    let wired = discover_with(transports_with(false));
    if !use_bluetooth {
        return (wired, skipped);
    }
    let mut rows = match wired {
        Ok(rows) => rows,
        Err(error) => return (Err(error), skipped),
    };
    on_progress(rows.clone());
    let radios: Vec<_> = transports_with(true)
        .into_iter()
        .filter(|t| {
            matches!(
                t.kind(),
                reyin::TransportKind::Ble | reyin::TransportKind::BtClassic
            )
        })
        .collect();
    let found = discover_bluetooth_rounds(radios, |so_far| {
        let mut now = rows.clone();
        merge_rows(&mut now, so_far.to_vec());
        on_progress(now);
    });
    match found {
        Ok(radio_rows) => {
            merge_rows(&mut rows, radio_rows);
            (Ok(rows), skipped)
        }
        Err(error) => (Err(error), skipped),
    }
}

/// Why Bluetooth cannot be used, or `None` when it can.
///
/// On macOS the first Bluetooth use ends the whole program when the app that started it has no
/// Bluetooth permission (a `dx serve` run from a terminal, for instance), so it is checked once
/// in a child first. The bundled app carries the permission text and passes. Waits for the check
/// (up to 30 seconds while the person answers the system question): call it off the UI thread.
#[cfg(target_os = "macos")]
pub fn bluetooth_unavailable() -> Option<String> {
    reyin::bluetooth_check::unavailable_reason_blocking()
}

/// Always usable off macOS.
#[cfg(not(target_os = "macos"))]
pub fn bluetooth_unavailable() -> Option<String> {
    None
}

/// The transports to use: USB and network always; Bluetooth only when asked and usable,
/// because the OS asks the user for permission the first time it is used (and ends the program
/// when the app has no permission text: see [`bluetooth_unavailable`]).
pub fn transports(bluetooth: bool) -> Vec<Arc<dyn TransportProvider>> {
    transports_with(plan_bluetooth(bluetooth, bluetooth_unavailable).0)
}

/// Decide about Bluetooth once: whether to use it, and why not when it was asked for and is
/// unusable. `source` is the check; it runs only when Bluetooth is asked for, and once. A
/// caller that also shows the reason must use this answer, not ask again: a failed check is
/// repeated on every call, and a second answer may differ from the first.
pub(crate) fn plan_bluetooth(
    asked: bool,
    source: impl FnOnce() -> Option<String>,
) -> (bool, Option<String>) {
    let skipped = if asked { source() } else { None };
    (asked && skipped.is_none(), skipped)
}

/// The transports to use, with Bluetooth in them when `bluetooth` is true (the caller has
/// already checked it, see `plan_bluetooth`).
pub fn transports_with(bluetooth: bool) -> Vec<Arc<dyn TransportProvider>> {
    use reyin::TransportKind;
    reyin::Transports::all()
        .into_iter()
        .filter(|t| match t.kind() {
            TransportKind::Usb | TransportKind::Tcp => true,
            TransportKind::BtClassic | TransportKind::Ble => bluetooth,
            _ => false,
        })
        .collect()
}

/// Find printers on this platform's USB and network transports (and Bluetooth if asked).
pub fn discover(bluetooth: bool) -> Result<Vec<PrinterEntry>, String> {
    discover_with(transports(bluetooth))
}

/// [`discover`], and the reason Bluetooth was left out when it was asked for and is unusable.
/// The check runs once, and the reason is the one this search acted on.
pub fn discover_noting(bluetooth: bool) -> (Result<Vec<PrinterEntry>, String>, Option<String>) {
    let (use_bluetooth, skipped) = plan_bluetooth(bluetooth, bluetooth_unavailable);
    (discover_with(transports_with(use_bluetooth)), skipped)
}

fn decode_choice(choice: &str) -> (bool, &str) {
    let choice = choice.split(FIELD).next().unwrap_or(choice);
    match choice.split_once('|') {
        Some(("b", id)) => (true, id),
        Some((_, id)) => (false, id),
        None => (false, choice),
    }
}

/// The address and profile a choice carries, when it was made with
/// [`encode_choice_for`].
fn decode_known(choice: &str) -> Option<(reyin::DeviceAddress, String)> {
    crate::host::queue::known_printer(choice)
}

/// The device profile id a printer choice carries (made with [`encode_choice_for`]).
pub(crate) fn profile_of_choice(choice: &str) -> Option<String> {
    decode_known(choice).map(|(_, profile)| profile)
}

/// How a print attempt ended, in words for the user.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The printer confirmed `labels` label(s).
    Printed {
        /// How many labels the printer confirmed.
        labels: u32,
    },
    /// The job stopped and needs attention (paper, cover, connection).
    NeedsAttention(String),
    /// A print on separate labels stopped as if out of paper after its bytes reached the
    /// printer. The usual cause is a gap sensor still calibrated for the previous roll.
    GapNotFound,
    /// The printer did not answer: it could not be reached, or the link dropped and did not
    /// come back. `bluetooth`: the printer is a Bluetooth one.
    NoAnswer {
        /// Whether the printer is reached over Bluetooth.
        bluetooth: bool,
        /// Whether some labels were already sent when the link dropped.
        partly_sent: bool,
    },
    /// The job failed; the reason is in plain words, never a raw error code.
    Failed(String),
}

impl Outcome {
    /// The message shown to the user.
    pub fn message(&self) -> String {
        match self {
            Outcome::Printed { labels: 0 } => {
                "Sent to the printer; it did not confirm a label. Check the printer.".to_string()
            }
            Outcome::Printed { labels } => {
                format!("Printed. The printer confirmed {labels} label(s).")
            }
            Outcome::NeedsAttention(why) => format!(
                "The printer stopped ({why}). Check paper, cover and connection, then print again. The job was cancelled."
            ),
            Outcome::GapNotFound => format!("{GAP_NOT_FOUND} {}", gap_not_found_next(false)),
            Outcome::NoAnswer {
                bluetooth,
                partly_sent,
            } => format!("{} {}", no_answer(*bluetooth), no_answer_next(*partly_sent)),
            Outcome::Failed(why) => format!("The print failed: {why}."),
        }
    }
}

/// What [`Outcome::NoAnswer`] says happened.
pub(crate) fn no_answer(bluetooth: bool) -> &'static str {
    if bluetooth {
        crate::print::bluetooth_look::NO_ANSWER
    } else {
        "The printer did not answer."
    }
}

/// What [`Outcome::NoAnswer`] asks the user to do. `partly_sent`: labels had gone out when the
/// link dropped, so some may have printed.
pub(crate) fn no_answer_next(partly_sent: bool) -> String {
    let next = crate::print::bluetooth_look::NO_ANSWER_NEXT;
    if partly_sent {
        format!("Some labels may have printed; check the printer before printing again. {next}")
    } else {
        next.to_string()
    }
}

/// An error from the print engine without its code: a printer that did not answer, the
/// engine's own sentence (calibration refusals, permissions and the like are written for the
/// person), or one plain sentence for an internal error, whose text is for developers.
fn plain(error: &reyin::Error) -> String {
    if is_no_answer(error.code) {
        "the printer did not answer".to_string()
    } else if error.code == reyin::ErrorCode::EInternal || error.message.is_empty() {
        failure_words(error.code)
    } else {
        error.message.clone()
    }
}

/// Why the printer stopped, in plain words (never the engine's own names).
fn pause_words(reason: &reyin::event::PauseReason) -> String {
    use reyin::event::PauseReason as Pause;
    use reyin::status::StateReason as State;
    match reason {
        Pause::Printer { reasons } => {
            let words: Vec<&str> = reasons
                .iter()
                .map(|reason| match reason {
                    State::MediaEmpty | State::MediaNeeded => "out of labels",
                    State::MediaJam => "labels jammed",
                    State::CoverOpen => "cover open",
                    State::MarkerSupplyEmpty => "out of ribbon",
                    State::HeadTooHot => "print head too hot",
                    State::CutterError => "cutter problem",
                    State::Offline => "printer offline",
                    _ => "the printer reported a problem",
                })
                .collect();
            if words.is_empty() {
                "the printer reported a problem".to_string()
            } else {
                words.join(", ")
            }
        }
        Pause::Offline => "the printer stopped answering".to_string(),
        Pause::HostRestarted => "the app restarted during the job".to_string(),
        Pause::NeedsUser { .. } => "some labels may or may not have printed".to_string(),
        Pause::SecretsNotRetained => "the job's hidden values were not kept".to_string(),
        Pause::Expired => "the job waited too long".to_string(),
        Pause::UserHold => "the job is on hold".to_string(),
        _ => "the printer stopped".to_string(),
    }
}

/// Why a job failed, in plain words (no error code): the reasons a person can act on, and one
/// sentence for the rest. Link failures are [`Outcome::NoAnswer`], not this.
fn failure_words(code: reyin::ErrorCode) -> String {
    use reyin::ErrorCode as Code;
    match code {
        Code::EPermissionRequired => {
            "the app is not allowed to use this connection; allow it in the system settings"
        }
        Code::EMediaEmpty => "the printer is out of labels",
        Code::ECoverOpen => "the printer cover is open",
        Code::ERibbonOut => "the printer is out of ribbon",
        Code::ETransportBusy => "another app is using the printer",
        Code::EUnsupportedOption | Code::EUnsupportedFormat => {
            "the printer does not offer what this label or its profile needs; check that you chose the right printer"
        }
        Code::EInvalidDocument | Code::EDocumentTooLarge => {
            "the label could not be prepared for this printer"
        }
        _ => "something went wrong while sending the label",
    }
    .to_string()
}

/// Whether a failed job's code means the printer could not be reached.
fn is_no_answer(code: reyin::ErrorCode) -> bool {
    use reyin::ErrorCode as Code;
    matches!(
        code,
        Code::ETransportTimeout
            | Code::ETransportGone
            | Code::ETransportPipe
            | Code::EPrinterOffline
    )
}

/// What [`Outcome::GapNotFound`] says happened.
pub(crate) const GAP_NOT_FOUND: &str = "The printer stopped early. Check that labels are loaded.";
/// What [`Outcome::GapNotFound`] asks the user to do; `button` as in
/// [`crate::inspector::label::calibrate_advice`].
pub(crate) fn gap_not_found_next(button: bool) -> String {
    format!(
        "{} Choose Continuous roll only if your labels have no gap.",
        crate::inspector::label::calibrate_advice(button)
    )
}

/// Longest wait for a job to finish before giving up and cancelling it.
const JOB_TIMEOUT: Duration = Duration::from_secs(60);

/// How a job ended, or `None` while it runs. `separate_labels`: the job was for
/// labels of a fixed length, which the printer tracks by their gap or mark.
///
/// The gap hint needs the label sent first (`labels_sent`): a printer already out of
/// paper holds the job before any byte goes out, which is not a gap problem.
/// `labels_confirmed` cannot be the signal: printers without a label counter (TSPL)
/// confirm only when idle, so a pause after the first label leaves it at 0.
///
/// `bluetooth`: the printer is reached over Bluetooth, so a printer that does not answer is
/// told in those words.
fn outcome_of(info: &reyin::JobInfo, separate_labels: bool, bluetooth: bool) -> Option<Outcome> {
    let paper_out = info.labels_sent >= 1
        && matches!(
            &info.pause_reason,
            Some(reyin::event::PauseReason::Printer { reasons })
                if reasons.contains(&reyin::status::StateReason::MediaEmpty)
        );
    match info.state {
        JobState::Completed => Some(Outcome::Printed {
            labels: info.labels_confirmed,
        }),
        JobState::Failed => Some(match info.error {
            Some(code) if is_no_answer(code) => Outcome::NoAnswer {
                bluetooth,
                partly_sent: info.labels_sent > 0,
            },
            Some(code) => Outcome::Failed(failure_words(code)),
            None => Outcome::Failed(failure_words(reyin::ErrorCode::EInternal)),
        }),
        JobState::Canceled => Some(Outcome::Failed("the job was cancelled".to_string())),
        JobState::Paused if separate_labels && paper_out => Some(Outcome::GapNotFound),
        // The core already looked for the printer and retried before it reconnects.
        JobState::Reconnecting => Some(Outcome::NoAnswer {
            bluetooth,
            partly_sent: info.labels_sent > 0,
        }),
        JobState::Paused | JobState::Held => Some(Outcome::NeedsAttention(
            info.pause_reason
                .as_ref()
                .map(pause_words)
                .unwrap_or_else(|| "the job is waiting".to_string()),
        )),
        _ => None,
    }
}

/// Print `png` (a rendered label) on the printer with `printer_id`, on a label
/// of `width_um` x `length_um` (`length_um` 0 means continuous stock). Waits up to
/// a minute; a stopped or slow job is cancelled so nothing is left queued.
pub fn print_with(
    transports: Vec<Arc<dyn TransportProvider>>,
    printer_id: &str,
    png: &[u8],
    width_um: i32,
    length_um: i32,
) -> Result<Outcome, String> {
    print_known(
        transports,
        printer_id,
        None,
        png,
        width_um,
        length_um,
        Adjust::default(),
    )
}

/// [`print_with`] for a printer whose address and profile are already known: it
/// is registered directly, and only if that fails does the print scan for it.
pub fn print_known(
    transports: Vec<Arc<dyn TransportProvider>>,
    printer_id: &str,
    known: Option<(reyin::DeviceAddress, String)>,
    png: &[u8],
    width_um: i32,
    length_um: i32,
    adjust: Adjust,
) -> Result<Outcome, String> {
    print_known_within(
        transports,
        printer_id,
        known,
        png,
        width_um,
        length_um,
        adjust,
        JOB_TIMEOUT,
    )
}

/// [`print_known`] with its own limit on how long to wait for the job to finish.
#[allow(clippy::too_many_arguments)]
pub(crate) fn print_known_within(
    transports: Vec<Arc<dyn TransportProvider>>,
    printer_id: &str,
    known: Option<(reyin::DeviceAddress, String)>,
    png: &[u8],
    width_um: i32,
    length_um: i32,
    adjust: Adjust,
    job_timeout: Duration,
) -> Result<Outcome, String> {
    let bluetooth = match &known {
        Some((address, _)) => matches!(
            address.kind,
            reyin::TransportKind::Ble | reyin::TransportKind::BtClassic
        ),
        None => printer_id.starts_with("ble:") || printer_id.starts_with("bt:"),
    };
    with_printer(transports, printer_id, known, |manager, printer| {
        let caps = printer.capabilities().ok();
        // The contract's rule (Q10): extra feed and image shift are sent only when the
        // printer reports their range (a printer without one refuses the whole job),
        // clamped to it.
        let resolved = adjust.to_model().resolve(
            caps.as_ref().and_then(|caps| caps.tear_offset),
            caps.as_ref().and_then(|caps| caps.media_offset),
        );
        let mut options = PrintOptions {
            media_size: Some(MediaSize {
                width: Um(width_um),
                length: (length_um > 0).then_some(Um(length_um)),
            }),
            ..Default::default()
        };
        resolved.apply_to(&mut options);
        let id = printer
            .submit(
                Document::Bytes {
                    format: DocumentFormat::Png,
                    data: png.to_vec().into(),
                },
                options,
            )
            .map_err(|e| plain(&e))?;
        let started = std::time::Instant::now();
        loop {
            let info = manager.job_info(&id).map_err(|e| plain(&e))?;
            if let Some(outcome) = outcome_of(&info, length_um > 0, bluetooth) {
                if !matches!(outcome, Outcome::Printed { .. }) {
                    let _ = manager.job_cancel(&id);
                }
                return Ok(outcome);
            }
            if started.elapsed() > job_timeout {
                let _ = manager.job_cancel(&id);
                return Ok(Outcome::NeedsAttention("no answer from the printer".into()));
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    })
}

/// Run `run` on the printer with `printer_id` through a manager of its own, which is shut
/// down and whose scratch journal is removed afterwards. A printer whose address and profile
/// are `known` is registered directly; otherwise, or if that fails, it is scanned for.
fn with_printer<T>(
    transports: Vec<Arc<dyn TransportProvider>>,
    printer_id: &str,
    known: Option<(reyin::DeviceAddress, String)>,
    run: impl FnOnce(&Manager, reyin::blocking::Printer) -> Result<T, String>,
) -> Result<T, String> {
    let dir = scratch_dir();
    let manager = manager(transports, dir.clone())?;
    let result = (|| {
        // Bluetooth printers advertise now and then, so one short scan can miss a
        // printer the list scan just found. Scan again until it shows up.
        let wanted = PrinterId(printer_id.to_string());
        let mut printer = None;
        if let Some((address, profile_id)) = known
            && let Ok(info) = manager.add_manual(address, &profile_id)
        {
            printer = manager.printer(&info.id).ok();
        }
        let mut last_error = String::new();
        for _ in 0..SCANS_BEFORE_GIVING_UP {
            if printer.is_some() {
                break;
            }
            manager.discover(DISCOVER_FOR).map_err(|e| plain(&e))?;
            match manager.printer(&wanted) {
                Ok(found) => {
                    printer = Some(found);
                    break;
                }
                Err(e) => last_error = plain(&e),
            }
        }
        let printer = printer.ok_or_else(|| {
            format!(
                "printer not available after {SCANS_BEFORE_GIVING_UP} scans ({last_error}). Switch the printer on, keep it close, close other apps that use it, and search again"
            )
        })?;
        run(&manager, printer)
    })();
    let _ = manager.shutdown();
    drop(manager);
    let _ = std::fs::remove_dir_all(dir);
    result
}

/// Calibrate the printer with `printer_id` for `tracking` stock through the core printer
/// (its driver's own command, never raw bytes). Blocks until the printer is idle again.
pub(crate) fn calibrate_known(
    transports: Vec<Arc<dyn TransportProvider>>,
    printer_id: &str,
    known: Option<(reyin::DeviceAddress, String)>,
    tracking: reyin::MediaTracking,
) -> Result<(), CalibrateError> {
    with_printer(transports, printer_id, known, |_, printer| {
        Ok(printer.calibrate_for(tracking).map(|_| ()).map_err(|e| {
            // Refusals come before any byte is written; anything else may have reached it.
            let refused = matches!(
                e.code,
                reyin::ErrorCode::EUnsupportedOption | reyin::ErrorCode::ETransportBusy
            );
            if refused {
                CalibrateError::NotSent(plain(&e))
            } else {
                CalibrateError::Unconfirmed(plain(&e))
            }
        }))
    })
    .map_err(CalibrateError::NotSent)?
}

/// Why a calibration did not finish.
#[derive(Debug, PartialEq)]
pub(crate) enum CalibrateError {
    /// Nothing was sent: no printer, an unsupported stock, or the printer was busy.
    NotSent(String),
    /// The command may have reached the printer, which did not confirm it finished (for
    /// example the 30 s wait for idle ran out on a printer that never reports its status).
    Unconfirmed(String),
}

/// Calibrate a real printer chosen with [`encode_choice`] for `tracking` stock.
pub(crate) fn calibrate(
    choice: &str,
    tracking: reyin::MediaTracking,
) -> Result<(), CalibrateError> {
    let (transports, id, known) = open_choice(choice).map_err(CalibrateError::NotSent)?;
    calibrate_known(transports, id, known, tracking)
}

/// The (left, top) image offsets to send: none unless the printer reports a
/// media-offset range (it refuses the job otherwise), nothing for a zero shift,
/// and a requested shift clamped to the range.
/// (`PrintAdjust::resolve`, kept here for its tests.)
#[cfg(test)]
fn image_shift(range: Option<reyin::IntRange>, adjust: Adjust) -> (Option<Um>, Option<Um>) {
    let r = adjust.to_model().resolve(None, range);
    (r.media_left_offset, r.media_top_offset)
}

/// Print on a real printer chosen with [`encode_choice`].
pub fn print(
    choice: &str,
    png: &[u8],
    width_um: i32,
    length_um: i32,
    adjust: Adjust,
) -> Result<Outcome, String> {
    let (transports, id, known) = open_choice(choice)?;
    print_known(transports, id, known, png, width_um, length_um, adjust)
}

/// The printer a choice made with [`encode_choice`] names: the transports to reach it, its
/// id, and its address and profile when known.
#[allow(clippy::type_complexity)]
fn open_choice(
    choice: &str,
) -> Result<
    (
        Vec<Arc<dyn TransportProvider>>,
        &str,
        Option<(reyin::DeviceAddress, String)>,
    ),
    String,
> {
    let (bluetooth, id) = decode_choice(choice);
    let (use_bluetooth, skipped) = plan_bluetooth(bluetooth, bluetooth_unavailable);
    if let Some(reason) = skipped {
        return Err(format!("Bluetooth is not available: {reason}"));
    }
    Ok((transports_with(use_bluetooth), id, decode_known(choice)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_after_labels_went_out_says_some_may_have_printed() {
        let message = Outcome::NoAnswer {
            bluetooth: true,
            partly_sent: true,
        }
        .message();
        assert!(
            message
                .contains("Some labels may have printed; check the printer before printing again."),
            "{message}"
        );
        let untouched = Outcome::NoAnswer {
            bluetooth: true,
            partly_sent: false,
        }
        .message();
        assert!(!untouched.contains("may have printed"), "{untouched}");
    }
    use reyin::sim::{Emulator, SimDevice, SimProvider};

    fn sim() -> Vec<Arc<dyn TransportProvider>> {
        let provider = SimProvider::new();
        provider.add(SimDevice::new(
            Emulator::Zpl,
            "zebra-zd421-203",
            "Sim ZD421",
        ));
        vec![Arc::new(provider)]
    }

    /// A simulated printer on a loopback TCP port, served the way the standalone `reyin-sim`
    /// serves it (bytes in, replies out), so a print goes through the real network transport.
    /// The accept thread is never joined: it lives until the test process ends (one idle
    /// thread per call, which a test can afford).
    fn tcp_simulator(device: SimDevice) -> u16 {
        use reyin::TransportProvider as _;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // The network transport connects to loopback only on a printer port, so the
        // simulator takes the first free one of them.
        let listener = reyin_channel::destination::LOOPBACK_PRINTER_PORTS[..10]
            .iter()
            .find_map(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).ok())
            .expect("a free printer port on loopback");
        let port = listener.local_addr().expect("addr").port();
        listener.set_nonblocking(true).expect("nonblocking");
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        return;
                    };
                    let provider = SimProvider::new();
                    provider.add(device.clone());
                    let Ok(link) = provider
                        .open(&device.discovered().address, &Default::default())
                        .await
                    else {
                        return;
                    };
                    let mut input = [0u8; 16 * 1024];
                    while let Ok(count) = stream.read(&mut input).await {
                        if count == 0 || link.write_all(&input[..count]).await.is_err() {
                            break;
                        }
                        let mut reply = [0u8; 4096];
                        while let Ok(count) = link.read(&mut reply, Duration::from_millis(1)).await
                        {
                            if count == 0 || stream.write_all(&reply[..count]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        });
        port
    }

    /// The choice the virtual-printer harness (`scripts/virtual-printer.py desktop-home`)
    /// stores for a simulator at 127.0.0.1:PORT, written out here; the Print screen's own
    /// encoding gives the same (`the_harness_choice_is_the_print_screen_encoding`) and so does
    /// the script (`the_harness_script_settings_load_through_the_editors_reader`).
    fn harness_choice(port: u16, profile: &str) -> String {
        format!("n|tcp:127.0.0.1:{port}{FIELD}tcp{FIELD}127.0.0.1:{port}{FIELD}{profile}")
    }

    /// Run `scripts/virtual-printer.py desktop-home` into a scratch folder and read what it
    /// wrote with the editor's own settings reader (the same files, under a test settings
    /// root). Returns the printer the app would start with and the saved printers list.
    #[cfg(unix)]
    fn harness_script_settings(zpl: u16, tspl: u16) -> (String, crate::print::prefs::PrinterList) {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/virtual-printer.py");
        let scratch = tempfile::tempdir().expect("scratch");
        let home = scratch.path().join("home");
        let output = std::process::Command::new("python3")
            .arg("-I")
            .arg(&script)
            .arg("desktop-home")
            .arg(&home)
            .args(["--zpl", &zpl.to_string(), "--tspl", &tspl.to_string()])
            .output()
            .expect("python3 runs scripts/virtual-printer.py");
        assert!(
            output.status.success(),
            "desktop-home failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // Where the script writes for this platform (macOS, then Linux and others).
        let written = ["Library/Application Support/Reyin", ".local/share/Reyin"]
            .map(|folder| home.join(folder))
            .into_iter()
            .find(|folder| folder.is_dir())
            .expect("the script wrote a settings folder");
        let root = scratch.path().join("root");
        std::fs::create_dir_all(root.join("Reyin")).expect("test root");
        for name in [
            "print-printer-settings.setting",
            "print-last-printer.setting",
        ] {
            std::fs::copy(written.join(name), root.join("Reyin").join(name)).expect(name);
        }
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::storage::set_test_root(Some(root));
        let choice = crate::print::prefs::restored_printer_choice();
        let list = crate::print::prefs::known_printers();
        crate::storage::set_test_root(None);
        (choice, list)
    }

    /// The settings files the harness script writes, read by the editor's own reader: the app
    /// starts with the ZPL simulator, both simulators are saved printers filed under the key
    /// the editor computes from their choice (a wrong key would blank the choice), and each
    /// choice is the one the TCP test below prints with.
    #[cfg(unix)]
    #[test]
    fn the_harness_script_settings_load_through_the_editors_reader() {
        let (start, list) = harness_script_settings(9100, 9101);
        assert_eq!(start, harness_choice(9100, "zebra-zd421-203"));
        assert_eq!(list.printers.len(), 2, "{list:?}");
        assert_eq!(list.default, "");
        for (printer, (port, profile, nickname)) in list.printers.iter().zip([
            (9100, "zebra-zd421-203", "Virtual ZPL printer (reyin-sim)"),
            (9101, "generic-tspl-203", "Virtual TSPL printer (reyin-sim)"),
        ]) {
            assert_eq!(printer.choice, harness_choice(port, profile));
            assert_eq!(
                printer.key,
                crate::print::prefs::printer_key(&printer.choice)
            );
            assert_eq!(printer.nickname, nickname);
            assert!(crate::print::prefs::restorable(&printer.choice));
        }
    }

    #[test]
    fn the_harness_choice_is_the_print_screen_encoding() {
        let address = reyin::DeviceAddress {
            kind: reyin::TransportKind::Tcp,
            address: "127.0.0.1:9100".to_string(),
        };
        let entry = PrinterEntry {
            id: "tcp:127.0.0.1:9100".to_string(),
            scan_bluetooth: false,
            name: "Zebra ZD421".to_string(),
            address: format!("{address:?}"),
            needs_setup: false,
            profile_id: "zebra-zd421-203".to_string(),
            device: address,
            ids: Default::default(),
            candidates: Vec::new(),
        };
        assert_eq!(
            encode_choice_for(&entry),
            harness_choice(9100, "zebra-zd421-203")
        );
    }

    /// The desktop route of the virtual-printer harness: the choice the harness stores reaches
    /// a simulator over the real network transport, and the printed page is the label, dot for
    /// dot.
    #[test]
    fn a_harness_choice_prints_over_tcp_and_the_page_equals_the_render() {
        for (emulator, profile) in [
            (Emulator::Zpl, "zebra-zd421-203"),
            (Emulator::Tspl, "generic-tspl-203"),
        ] {
            let device = SimDevice::new(emulator, profile, "harness");
            let port = tcp_simulator(device.clone());
            let png = crate::preview_png(
                &reyin_editor_core::Editor::new(crate::test_label_document(50_000, 35_000))
                    .resolve(&reyin_editor_core::DataRecord::new())
                    .expect("resolve"),
            )
            .expect("render");
            let outcome = print(
                &harness_choice(port, profile),
                &png,
                50_000,
                35_000,
                Adjust::default(),
            )
            .expect("print");
            assert!(
                matches!(outcome, Outcome::Printed { .. }),
                "{profile}: {outcome:?}"
            );
            // The simulator thread may still be finishing the last bytes: wait for the page.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let pages = loop {
                let pages = device.printed();
                if !pages.is_empty() || std::time::Instant::now() > deadline {
                    break pages;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(pages.len(), 1, "{profile}: one label");
            let page = reyin::sim::dump::page_png(&pages[0]).expect("page png");
            // a = the printed page, b = the editor's render of the label.
            let comparison = reyin::sim::dump::compare_png(&page, &png, 128).expect("compare");
            assert!(
                comparison.equal(),
                "{profile}: page vs render: {comparison:?}"
            );
            assert!(
                comparison.black_a > 0,
                "{profile}: the printed page is not blank"
            );
        }
    }

    /// Two saved network printers: the chooser lists both, and printing to the second one
    /// reaches that simulator and not the first.
    #[test]
    fn printing_to_the_second_saved_printer_reaches_it() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().expect("settings root");
        crate::storage::set_test_root(Some(root.path().to_path_buf()));
        let first = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "one");
        let second = SimDevice::new(Emulator::Tspl, "generic-tspl-203", "two");
        let (port_one, port_two) = (tcp_simulator(first.clone()), tcp_simulator(second.clone()));
        let choice_one = harness_choice(port_one, "zebra-zd421-203");
        let choice_two = harness_choice(port_two, "generic-tspl-203");
        assert!(crate::print::prefs::save_last_printer(&choice_one));
        assert!(crate::print::prefs::save_last_printer(&choice_two));
        let rows = crate::printer_picker::saved_rows();
        crate::storage::set_test_root(None);
        let choices: Vec<String> = rows
            .iter()
            .map(crate::printer_picker::encode_choice_for)
            .collect();
        assert!(choices.contains(&choice_one), "{choices:?}");
        assert!(choices.contains(&choice_two), "{choices:?}");
        let png = crate::preview_png(
            &reyin_editor_core::Editor::new(crate::test_label_document(50_000, 35_000))
                .resolve(&reyin_editor_core::DataRecord::new())
                .expect("resolve"),
        )
        .expect("render");
        // The chooser's row for the second printer, as the Print screen would send it.
        let outcome = print(&choice_two, &png, 50_000, 35_000, Adjust::default()).expect("print");
        assert!(matches!(outcome, Outcome::Printed { .. }), "{outcome:?}");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while second.printed().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            second.printed().len(),
            1,
            "the second printer printed the label"
        );
        assert!(
            first.printed().is_empty(),
            "the first printer printed nothing"
        );
    }

    #[test]
    fn discovers_and_prints_on_the_simulator() {
        let printers = discover_with(sim()).expect("discover");
        assert_eq!(printers.len(), 1);
        assert!(!printers[0].name.is_empty());
        let png = crate::preview_png(
            &reyin_editor_core::Editor::new(crate::test_label_document(40_000, 30_000))
                .resolve(&reyin_editor_core::DataRecord::new())
                .expect("resolve"),
        )
        .expect("render");
        let state = print_with(sim(), &printers[0].id, &png, 40_000, 30_000).expect("print");
        assert!(matches!(state, Outcome::Printed { .. }), "{state:?}");
    }

    #[test]
    fn an_extra_feed_still_prints_on_a_printer_with_a_tear_range() {
        let printers = discover_with(sim()).expect("discover");
        let png = crate::preview_png(
            &reyin_editor_core::Editor::new(crate::test_label_document(40_000, 30_000))
                .resolve(&reyin_editor_core::DataRecord::new())
                .expect("resolve"),
        )
        .expect("render");
        // Within, at and beyond the printer's range: never a refused job.
        for feed in [3_000, 15_000, 90_000] {
            let adjust = Adjust {
                extra_feed_um: feed,
                shift_right_um: feed,
                shift_down_um: -feed,
            };
            let state = print_known(sim(), &printers[0].id, None, &png, 40_000, 30_000, adjust)
                .expect("print");
            assert!(
                matches!(state, Outcome::Printed { .. }),
                "{feed}: {state:?}"
            );
        }
    }

    #[test]
    fn the_image_shift_is_sent_only_with_a_range_and_clamped() {
        let adj = |x, y| Adjust {
            extra_feed_um: 0,
            shift_right_um: x,
            shift_down_um: y,
        };
        let range = |min, max| reyin::IntRange {
            min,
            max,
            default: 0,
        };
        assert_eq!(image_shift(None, adj(3000, 2000)), (None, None));
        assert_eq!(image_shift(Some(range(0, 10_000)), adj(0, 0)), (None, None));
        assert_eq!(
            image_shift(Some(range(0, 10_000)), adj(3000, 20_000)),
            (Some(Um(3000)), Some(Um(10_000)))
        );
        assert_eq!(
            image_shift(Some(range(0, 10_000)), adj(-2000, 0)),
            (Some(Um(0)), None)
        );
        // A range that excludes 0 never turns "no shift" into a shift.
        assert_eq!(
            image_shift(Some(range(1000, 5000)), adj(0, 0)),
            (None, None)
        );
    }

    #[test]
    fn outcomes_are_worded_for_the_user() {
        assert!(
            Outcome::Printed { labels: 2 }
                .message()
                .contains("confirmed 2")
        );
        assert!(
            Outcome::Printed { labels: 0 }
                .message()
                .contains("did not confirm")
        );
        assert!(
            Outcome::NeedsAttention("cover".into())
                .message()
                .contains("cancelled")
        );
        assert!(
            Outcome::Failed("x".into())
                .message()
                .starts_with("The print failed")
        );
    }

    #[test]
    fn choice_round_trips_and_defaults_to_no_bluetooth() {
        assert_eq!(
            decode_choice(&encode_choice(true, "usb:1|2")),
            (true, "usb:1|2")
        );
        assert_eq!(decode_choice(&encode_choice(false, "x")), (false, "x"));
        assert_eq!(decode_choice("plain"), (false, "plain"));
    }

    #[test]
    fn a_choice_can_carry_the_address_and_profile() {
        let entry = PrinterEntry {
            id: "ble:ble:abc".into(),
            scan_bluetooth: true,
            name: "Generic TSPL".into(),
            ids: Default::default(),
            candidates: Vec::new(),
            address: String::new(),
            needs_setup: false,
            profile_id: "generic-tspl-203-usb-0416-5011".into(),
            device: reyin::DeviceAddress {
                kind: reyin::TransportKind::Ble,
                address: "ble:abc".into(),
            },
        };
        let choice = encode_choice_for(&entry);
        assert_eq!(decode_choice(&choice), (true, "ble:ble:abc"));
        let (address, profile) = decode_known(&choice).expect("known");
        assert_eq!(address, entry.device);
        assert_eq!(profile, "generic-tspl-203-usb-0416-5011");
        // An unidentified printer keeps the plain form.
        let plain = encode_choice_for(&PrinterEntry {
            scan_bluetooth: false,
            needs_setup: true,
            ..entry
        });
        assert_eq!(decode_known(&plain), None);
        assert_eq!(decode_choice(&plain), (false, "ble:ble:abc"));
    }

    /// A failed job is told in plain words: a printer that cannot be reached is "did not answer"
    /// (over Bluetooth for a Bluetooth printer), and no error code ever reaches the page.
    /// The desktop path with a printer that advertises every 3 s on the scripted radio: the
    /// shared rounds find it, then it is printed to twice through the engine. Each print runs on
    /// a manager of its own after the radio has forgotten the printer, as a fresh adapter does.
    #[test]
    fn a_slow_bluetooth_printer_is_found_then_printed_to_twice() {
        use reyin_transport_ble::{
            BleProvider, GattCharacteristic, GattProperties, GattService, MockBackend,
            MockDeviceSpec,
        };
        let uart = |id: u128| uuid::Uuid::from_u128(id);
        let characteristic = |id: u128, properties: GattProperties| GattCharacteristic {
            uuid: uart(id),
            properties,
        };
        let gatt = vec![GattService {
            uuid: uart(0x6e400001b5a3f393e0a9e50e24dcca9e),
            characteristics: vec![
                characteristic(
                    0x6e400002b5a3f393e0a9e50e24dcca9e,
                    GattProperties {
                        write: true,
                        ..GattProperties::default()
                    },
                ),
                characteristic(
                    0x6e400003b5a3f393e0a9e50e24dcca9e,
                    GattProperties {
                        notify: true,
                        ..GattProperties::default()
                    },
                ),
            ],
        }];
        let mut printer = MockDeviceSpec::new("slow-1", gatt);
        printer.name = Some("TE210-4F2A".into());
        printer.advertised_services = vec![uart(0x6e400001b5a3f393e0a9e50e24dcca9e)];
        printer.advertise_every = Some(Duration::from_secs(3));
        let backend = MockBackend::new(vec![printer]);
        let radio = || -> Vec<Arc<dyn TransportProvider>> {
            vec![Arc::new(BleProvider::with_backend(Arc::new(
                backend.clone(),
            )))]
        };

        let mut rounds = 0;
        let found = discover_bluetooth_rounds(radio(), |_| rounds += 1).expect("searched");
        assert_eq!(rounds, crate::print::bluetooth_look::ROUNDS);
        let entry = found
            .iter()
            .find(|entry| entry.device.address == "ble:slow-1")
            .unwrap_or_else(|| panic!("listed: {found:?}"));

        let png = crate::preview_png(
            &reyin_editor_core::Editor::new(crate::test_label_document(40_000, 30_000))
                .resolve(&reyin_editor_core::DataRecord::new())
                .expect("resolve"),
        )
        .expect("render");
        for print in 1..=2 {
            backend.forget_seen();
            let outcome = print_known_within(
                radio(),
                &entry.id,
                Some((entry.device.clone(), "generic-tspl-203".to_string())),
                &png,
                40_000,
                30_000,
                Adjust::default(),
                Duration::from_secs(5),
            )
            .unwrap_or_else(|why| panic!("print {print}: {why}"));
            assert!(
                !matches!(outcome, Outcome::NoAnswer { .. } | Outcome::Failed(_)),
                "print {print}: {outcome:?}"
            );
            assert!(
                !backend.recorded_writes("slow-1").is_empty(),
                "print {print} reached the printer"
            );
        }
    }

    #[test]
    fn failures_are_plain_words_never_codes() {
        use reyin::ErrorCode as Code;
        for code in [
            Code::ETransportTimeout,
            Code::ETransportGone,
            Code::ETransportPipe,
            Code::EPrinterOffline,
        ] {
            assert!(is_no_answer(code), "{code:?}");
        }
        let bluetooth = Outcome::NoAnswer {
            bluetooth: true,
            partly_sent: false,
        }
        .message();
        assert_eq!(
            bluetooth,
            "The printer did not answer over Bluetooth. Make sure it is on and nearby, then try again."
        );
        for code in [
            Code::EInternal,
            Code::EPermissionRequired,
            Code::EUnsupportedOption,
            Code::EJournal,
            Code::ETransportBusy,
        ] {
            assert!(!is_no_answer(code), "{code:?}");
            let message = Outcome::Failed(failure_words(code)).message();
            assert!(
                !message.contains("E_") && !message.contains(&format!("{code:?}")),
                "{message}"
            );
        }
        let status = crate::print::status::from_outcome(
            &Outcome::NoAnswer {
                bluetooth: true,
                partly_sent: false,
            },
            false,
        );
        let crate::print::status::SendOutcome::Failed { reason, next } = status.outcome else {
            panic!("a failure");
        };
        assert!(
            reason.contains("over Bluetooth") && next.contains("nearby"),
            "{reason} {next}"
        );
    }

    /// The reference TSPL printer, out of paper after its first label: what a gap-sensing
    /// printer reports when it cannot find the gap after a label.
    fn paper_out_after_one(length_um: i32) -> Outcome {
        let device = SimDevice::new(Emulator::Tspl, "generic-tspl-203-usb-0416-5011", "gapless")
            .with_faults(vec![reyin::sim::Fault::PaperOutAfterLabels(1)]);
        sim_print(&device, length_um, JOB_TIMEOUT)
    }

    /// One print of a 40 x `length_um` label on `device` (reference TSPL profile),
    /// waiting at most `timeout`.
    fn sim_print(device: &SimDevice, length_um: i32, timeout: Duration) -> Outcome {
        let address = reyin::DeviceAddress {
            kind: reyin::TransportKind::Sim,
            address: device.address(),
        };
        let provider = SimProvider::new();
        provider.add(device.clone());
        let png = crate::preview_png(
            &reyin_editor_core::Editor::new(crate::test_label_document(40_000, 30_000))
                .resolve(&reyin_editor_core::DataRecord::new())
                .expect("resolve"),
        )
        .expect("render");
        print_known_within(
            vec![Arc::new(provider)],
            "sim-gapless",
            Some((address, "generic-tspl-203-usb-0416-5011".to_string())),
            &png,
            40_000,
            length_um,
            Adjust::default(),
            timeout,
        )
        .expect("print")
    }

    #[test]
    fn paper_out_before_any_label_gets_no_gap_hint() {
        // The first print empties the roll; the second finds the printer already out of
        // paper, so nothing is sent and the job never starts: no gap hint.
        let device = SimDevice::new(Emulator::Tspl, "generic-tspl-203-usb-0416-5011", "empty")
            .with_faults(vec![reyin::sim::Fault::PaperOutAfterLabels(1)]);
        assert_eq!(
            sim_print(&device, 30_000, JOB_TIMEOUT),
            Outcome::GapNotFound
        );
        let outcome = sim_print(&device, 30_000, Duration::from_secs(3));
        assert!(matches!(outcome, Outcome::NeedsAttention(_)), "{outcome:?}");
    }

    #[test]
    fn a_cover_open_on_separate_labels_gets_no_gap_hint() {
        let device = SimDevice::new(Emulator::Tspl, "generic-tspl-203-usb-0416-5011", "cover")
            .with_faults(vec![reyin::sim::Fault::CoverOpenAt {
                after_bytes: 64,
                duration: Duration::from_secs(60),
            }]);
        let outcome = sim_print(&device, 30_000, Duration::from_secs(10));
        assert!(matches!(outcome, Outcome::NeedsAttention(_)), "{outcome:?}");
    }

    #[test]
    fn paper_out_on_separate_labels_suggests_calibrating_the_printer() {
        let outcome = paper_out_after_one(30_000);
        assert_eq!(outcome, Outcome::GapNotFound);
        let text = outcome.message();
        assert!(text.contains("stopped early"), "{text}");
        assert!(text.contains("Check that labels are loaded."), "{text}");
        assert!(
            text.contains("Calibrate the printer for this roll"),
            "{text}"
        );
        assert!(
            text.contains("Choose Continuous roll only if your labels have no gap"),
            "{text}"
        );
        // A continuous roll has no gap to find: the plain paper message stays.
        assert!(
            matches!(paper_out_after_one(0), Outcome::NeedsAttention(_)),
            "a continuous roll out of paper is not a gap problem"
        );
    }

    #[test]
    fn a_known_printer_prints_without_a_scan() {
        let printers = discover_with(sim()).expect("discover");
        let entry = &printers[0];
        let png = crate::preview_png(
            &reyin_editor_core::Editor::new(crate::test_label_document(40_000, 30_000))
                .resolve(&reyin_editor_core::DataRecord::new())
                .expect("resolve"),
        )
        .expect("render");
        // A provider with no devices cannot find anything by scanning: only the
        // registered address can make this print work.
        let empty: Vec<Arc<dyn TransportProvider>> = vec![Arc::new(SimProvider::new())];
        let outcome = print_known(
            empty,
            &entry.id,
            Some((entry.device.clone(), entry.profile_id.clone())),
            &png,
            40_000,
            30_000,
            Adjust::default(),
        );
        // The sim provider is empty, so the open itself fails; what matters is that
        // the printer was found by address and not reported as missing.
        match outcome {
            Ok(_) => {}
            Err(e) => assert!(!e.contains("printer not available"), "{e}"),
        }
    }

    struct NoScanProvider {
        inner: SimProvider,
        scans: Arc<std::sync::atomic::AtomicUsize>,
    }
    #[async_trait::async_trait]
    impl TransportProvider for NoScanProvider {
        fn kind(&self) -> reyin::TransportKind {
            reyin::TransportKind::Sim
        }
        async fn discover(
            &self,
            _: Duration,
        ) -> Result<Vec<reyin::transport::DiscoveredDevice>, reyin::TransportError> {
            self.scans.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Vec::new())
        }
        fn watch(&self) -> futures_core::stream::BoxStream<'static, reyin::transport::DeviceEvent> {
            self.inner.watch()
        }
        async fn open(
            &self,
            addr: &reyin::DeviceAddress,
            tuning: &reyin::device::TransportTuning,
        ) -> Result<Box<dyn reyin::Transport>, reyin::TransportError> {
            self.inner.open(addr, tuning).await
        }
    }

    /// A calibration reaches the emulated TSPL printer through the core printer, and only for a
    /// sensor the profile has.
    #[test]
    fn calibration_round_trips_on_the_tspl_emulator() {
        use reyin::MediaTracking;
        let device = SimDevice::new(Emulator::Tspl, "generic-tspl-203", "Sim TSPL");
        let provider = SimProvider::new();
        provider.add(device.clone());
        let transports: Vec<Arc<dyn TransportProvider>> = vec![Arc::new(provider)];
        let known = Some((device.discovered().address, "generic-tspl-203".to_string()));
        let calibrate =
            |tracking| calibrate_known(transports.clone(), "sim-tspl", known.clone(), tracking);
        calibrate(MediaTracking::Gap).expect("gap calibration");
        let calibrated = |device: &SimDevice| {
            device
                .timeline()
                .iter()
                .filter(|event| **event == reyin::sim::SimEvent::Calibrated)
                .count()
        };
        assert_eq!(calibrated(&device), 1);
        assert!(device.printed().is_empty(), "a calibration prints nothing");
        // The generic TSPL profile has no black-mark sensor: refused before any byte is sent.
        let Err(CalibrateError::NotSent(refused)) = calibrate(MediaTracking::Mark) else {
            panic!("no mark sensor: refused before sending");
        };
        assert!(refused.contains("calibration on this printer"), "{refused}");
        assert_eq!(calibrated(&device), 1);
    }

    /// A driver without a calibration command refuses, and the action is not offered.
    #[test]
    fn a_printer_without_a_calibration_command_refuses() {
        let device = SimDevice::new(Emulator::EscPos, "generic-escpos-58mm", "Sim ESC/POS");
        let provider = SimProvider::new();
        provider.add(device.clone());
        let known = Some((
            device.discovered().address,
            "generic-escpos-58mm".to_string(),
        ));
        let refused = calibrate_known(
            vec![Arc::new(provider)],
            "sim-escpos",
            known,
            reyin::MediaTracking::Gap,
        );
        let Err(CalibrateError::NotSent(refused)) = refused else {
            panic!("ESC/POS has no calibration command: {refused:?}");
        };
        assert!(refused.contains("calibration on this printer"), "{refused}");
    }

    /// The button follows the chosen printer's profile and the label's stock.
    #[test]
    fn the_calibrate_action_follows_the_printer_and_the_stock() {
        use crate::print::calibrate::tracking_for;
        use reyin::MediaTracking;
        use reyin_model::media::MediaKind;
        let choice = |profile: &str| {
            let device = SimDevice::new(Emulator::Tspl, profile, "Sim");
            let observed = device.discovered();
            encode_choice_for(&PrinterEntry {
                id: "sim".into(),
                scan_bluetooth: false,
                name: "Sim".into(),
                address: "simulator".into(),
                needs_setup: false,
                profile_id: profile.into(),
                device: observed.address.clone(),
                ids: observed.ids,
                candidates: Vec::new(),
            })
        };
        let tspl = choice("generic-tspl-203");
        assert_eq!(
            tracking_for(&tspl, MediaKind::DieCut),
            Some(MediaTracking::Gap)
        );
        assert_eq!(tracking_for(&tspl, MediaKind::Continuous), None);
        assert_eq!(
            tracking_for(&tspl, MediaKind::BlackMark),
            None,
            "no mark sensor"
        );
        let lab = choice("tsc-te210-203");
        assert_eq!(
            tracking_for(&lab, MediaKind::BlackMark),
            Some(MediaTracking::Mark)
        );
        let escpos = choice("generic-escpos-58mm");
        assert_eq!(tracking_for(&escpos, MediaKind::DieCut), None);
        assert_eq!(tracking_for("", MediaKind::DieCut), None);
    }

    #[test]
    fn an_explicit_profile_preserves_the_target_and_prints_without_rediscovery() {
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "Setup simulator");
        let observed = device.discovered();
        let unresolved = PrinterEntry {
            id: "raw-device-id".into(),
            scan_bluetooth: true,
            name: "Observed printer".into(),
            address: "simulator".into(),
            needs_setup: true,
            profile_id: "unknown".into(),
            device: observed.address.clone(),
            ids: observed.ids,
            candidates: Vec::new(),
        };
        assert_eq!(first_ready_choice(std::slice::from_ref(&unresolved)), None);
        assert!(with_profile(&unresolved, "missing").is_err());
        let selected = with_profile(&unresolved, "generic-zpl-203").expect("explicit profile");
        assert!(unresolved.needs_setup); // drafts and confirmations do not mutate observations.
        assert_eq!(selected.id, unresolved.id);
        assert_eq!(selected.device, unresolved.device);
        assert_eq!(selected.ids, unresolved.ids);
        let choice = first_ready_choice(&[unresolved, selected.clone()]).expect("ready choice");
        assert_eq!(decode_choice(&choice), (true, "raw-device-id"));
        let known = decode_known(&choice).expect("encoded target");
        assert_eq!(
            known,
            (selected.device.clone(), selected.profile_id.clone())
        );
        let preset = reyin_editor_core::store::PrinterPreset {
            name: "Explicit setup".into(),
            printer: choice.clone(),
            printer_name: selected.name,
            width: Um(40_000),
            length: Some(Um(30_000)),
            extra_feed: Um(0),
        };
        let saved: reyin_editor_core::store::PrinterPreset =
            serde_json::from_str(&serde_json::to_string(&preset).expect("save preset"))
                .expect("load preset");
        assert_eq!(saved.printer, choice);
        assert_eq!(decode_known(&saved.printer), Some(known.clone()));
        let png = crate::preview_png(
            &reyin_editor_core::Editor::new(crate::test_label_document(40_000, 30_000))
                .resolve(&reyin_editor_core::DataRecord::new())
                .expect("resolve"),
        )
        .expect("render");
        let provider = SimProvider::new();
        provider.add(device.clone());
        let scans = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let outcome = print_known(
            vec![Arc::new(NoScanProvider {
                inner: provider,
                scans: scans.clone(),
            })],
            "raw-device-id",
            Some(known),
            &png,
            40_000,
            30_000,
            Adjust::default(),
        )
        .expect("print by explicit address");
        assert!(
            matches!(outcome, Outcome::Printed { labels: 1 }),
            "{outcome:?}"
        );
        assert_eq!(scans.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(device.printed().len(), 1);
    }

    /// A Bluetooth simulator reached through a saved BLE address, over a provider
    /// that reports the BLE kind. Discovery finds nothing: only the saved address
    /// can make the print work, as in a reported intermittent-advertising case.
    struct BleOverSim {
        inner: SimProvider,
        sim_address: String,
        scans: Arc<std::sync::atomic::AtomicUsize>,
    }
    #[async_trait::async_trait]
    impl TransportProvider for BleOverSim {
        fn kind(&self) -> reyin::TransportKind {
            reyin::TransportKind::Ble
        }
        async fn discover(
            &self,
            _: Duration,
        ) -> Result<Vec<reyin::transport::DiscoveredDevice>, reyin::TransportError> {
            self.scans.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Vec::new())
        }
        fn watch(&self) -> futures_core::stream::BoxStream<'static, reyin::transport::DeviceEvent> {
            self.inner.watch()
        }
        async fn open(
            &self,
            _: &reyin::DeviceAddress,
            tuning: &reyin::device::TransportTuning,
        ) -> Result<Box<dyn reyin::Transport>, reyin::TransportError> {
            self.inner
                .open(
                    &reyin::DeviceAddress {
                        kind: reyin::TransportKind::Sim,
                        address: self.sim_address.clone(),
                    },
                    tuning,
                )
                .await
        }
    }

    /// The BLE-kind half of the saved-address print path. The existing test above
    /// proves print-by-address on a simulator whose address kind is `Sim`; this one
    /// proves the same for a saved choice whose kind is `Ble`, through a provider
    /// selected by kind — the path the reference printer uses. The re-discovery and
    /// settings-key behaviour of the choice is covered by `printer_picker` tests.
    #[test]
    fn a_saved_ble_choice_prints_through_a_ble_provider_without_a_scan() {
        let device = SimDevice::new(
            Emulator::Tspl,
            "generic-tspl-203-usb-0416-5011",
            "BlueTooth Printer",
        );
        let observed = device.discovered();
        let ble = reyin::DeviceAddress {
            kind: reyin::TransportKind::Ble,
            address: "ble:owner-printer".into(),
        };
        let entry = PrinterEntry {
            id: "ble:ble:owner-printer".into(),
            scan_bluetooth: true,
            name: "BlueTooth Printer".into(),
            address: format!("{ble:?}"),
            needs_setup: true,
            profile_id: "unknown".into(),
            device: ble.clone(),
            ids: Default::default(),
            candidates: Vec::new(),
        };
        let applied = with_profile(&entry, "generic-tspl-203-usb-0416-5011").expect("profile");
        let saved = encode_choice_for(&applied);
        let known = decode_known(&saved).expect("the record the setup wrote");
        assert_eq!(known, (ble, "generic-tspl-203-usb-0416-5011".to_string()));
        let png = crate::preview_png(
            &reyin_editor_core::Editor::new(crate::test_label_document(40_000, 30_000))
                .resolve(&reyin_editor_core::DataRecord::new())
                .expect("resolve"),
        )
        .expect("render");
        let provider = SimProvider::new();
        provider.add(device.clone());
        let scans = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let outcome = print_known(
            vec![Arc::new(BleOverSim {
                inner: provider,
                sim_address: observed.address.address.clone(),
                scans: scans.clone(),
            })],
            &entry.id,
            Some(known),
            &png,
            40_000,
            30_000,
            Adjust::default(),
        )
        .expect("print over the saved address");
        assert!(
            matches!(outcome, Outcome::Printed { labels: 1 }),
            "{outcome:?}"
        );
        assert_eq!(
            scans.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the saved address is used, not a new search"
        );
        assert_eq!(device.printed().len(), 1);
    }

    #[test]
    fn bluetooth_is_off_unless_asked() {
        use reyin::TransportKind;
        let kinds = |bt| transports(bt).iter().map(|t| t.kind()).collect::<Vec<_>>();
        assert!(
            !kinds(false)
                .iter()
                .any(|k| matches!(k, TransportKind::Ble | TransportKind::BtClassic))
        );
        assert!(!kinds(true).iter().any(|k| matches!(k, TransportKind::Sim)));
    }

    #[test]
    fn bluetooth_is_left_out_when_the_system_would_end_the_program() {
        use reyin::TransportKind;
        // On macOS the test program has no Bluetooth permission text, so the check answers
        // (here: the child is not a Reyin program and fails); elsewhere it always passes.
        let usable = bluetooth_unavailable().is_none();
        let has_bluetooth = transports(true)
            .iter()
            .any(|t| matches!(t.kind(), TransportKind::Ble | TransportKind::BtClassic));
        assert_eq!(has_bluetooth, usable);
    }

    #[test]
    fn one_decision_asks_the_check_once_and_not_at_all_without_bluetooth() {
        let calls = std::cell::Cell::new(0);
        let source = |reason: Option<&str>| {
            let calls = &calls;
            let reason = reason.map(str::to_owned);
            move || {
                calls.set(calls.get() + 1);
                reason
            }
        };
        assert_eq!(plan_bluetooth(false, source(None)), (false, None));
        assert_eq!(calls.get(), 0);
        assert_eq!(plan_bluetooth(true, source(None)), (true, None));
        assert_eq!(calls.get(), 1);
        let unusable = plan_bluetooth(true, source(Some("off")));
        assert_eq!(unusable, (false, Some("off".to_owned())));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn no_transports_means_no_printers() {
        assert_eq!(discover_with(Vec::new()).expect("discover"), Vec::new());
    }

    #[test]
    fn unknown_printer_is_a_clear_error() {
        let err = print_with(sim(), "nope", &[], 40_000, 30_000).expect_err("must fail");
        assert!(err.contains("printer not available"), "{err}");
    }
}
