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
    Manager::from_builder(builder).map_err(|e| e.to_string())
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
    let dir = scratch_dir();
    let manager = manager(transports, dir.clone())?;
    let found = manager
        .discover_with_candidates(DISCOVER_FOR)
        .map_err(|e| e.to_string());
    let _ = manager.shutdown();
    drop(manager);
    let _ = std::fs::remove_dir_all(dir);
    Ok(found?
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
        .collect())
}

/// The transports to use: USB and network always; Bluetooth only when asked,
/// because the OS asks the user for permission the first time it is used.
pub fn transports(bluetooth: bool) -> Vec<Arc<dyn TransportProvider>> {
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
    /// The job failed.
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
            Outcome::Failed(why) => format!("The print failed: {why}."),
        }
    }
}

/// Longest wait for a job to finish before giving up and cancelling it.
const JOB_TIMEOUT: Duration = Duration::from_secs(60);

fn outcome_of(info: &reyin::JobInfo) -> Option<Outcome> {
    match info.state {
        JobState::Completed => Some(Outcome::Printed {
            labels: info.labels_confirmed,
        }),
        JobState::Failed => Some(Outcome::Failed(
            info.error
                .map(|e| format!("{e:?}"))
                .unwrap_or_else(|| "unknown error".to_string()),
        )),
        JobState::Canceled => Some(Outcome::Failed("the job was cancelled".to_string())),
        JobState::Paused | JobState::Held | JobState::Reconnecting => {
            Some(Outcome::NeedsAttention(
                info.pause_reason
                    .as_ref()
                    .map(|r| format!("{r:?}"))
                    .unwrap_or_else(|| format!("{:?}", info.state)),
            ))
        }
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
            manager.discover(DISCOVER_FOR).map_err(|e| e.to_string())?;
            match manager.printer(&wanted) {
                Ok(found) => {
                    printer = Some(found);
                    break;
                }
                Err(e) => last_error = e.to_string(),
            }
        }
        let printer = printer.ok_or_else(|| {
            format!(
                "printer not available after {SCANS_BEFORE_GIVING_UP} scans ({last_error}). Switch the printer on, keep it close, close other apps that use it, and search again"
            )
        })?;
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
            .map_err(|e| e.to_string())?;
        let started = std::time::Instant::now();
        loop {
            let info = manager.job_info(&id).map_err(|e| e.to_string())?;
            if let Some(outcome) = outcome_of(&info) {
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
    })();
    let _ = manager.shutdown();
    drop(manager);
    let _ = std::fs::remove_dir_all(dir);
    result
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
    let (bluetooth, id) = decode_choice(choice);
    print_known(
        transports(bluetooth),
        id,
        decode_known(choice),
        png,
        width_um,
        length_um,
        adjust,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn no_transports_means_no_printers() {
        assert_eq!(discover_with(Vec::new()).expect("discover"), Vec::new());
    }

    #[test]
    fn unknown_printer_is_a_clear_error() {
        let err = print_with(sim(), "nope", &[], 40_000, 30_000).expect_err("must fail");
        assert!(err.contains("printer not available"), "{err}");
    }
}
