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

    /// A simulated printer on a loopback TCP port, served the way the standalone `reyin-sim`
    /// serves it (bytes in, replies out), so a print goes through the real network transport.
    /// The accept thread is never joined: it lives until the test process ends (one idle
    /// thread per call, which a test can afford).
    fn tcp_simulator(device: SimDevice) -> u16 {
        use reyin::TransportProvider as _;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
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
