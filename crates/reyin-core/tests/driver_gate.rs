//! The core-level half of the driver gate (spec DRV-8, DRV-6): a value that reaches
//! `Manager::submit` with `untrusted_values = true` only ever reaches a driver as pixels.
//!
//! A recording driver wraps each of the nine real drivers and keeps every byte the encoder
//! produces, split by the call that produced it: `band` output is the graphic payload, every
//! other call (and, for Niimbot, every step that is not an image-row command) is framing.
//! Labels whose text, barcode and QR elements carry each corpus value are submitted through a
//! simulator `Manager`; the framing of a hostile value must be byte-identical to that of a
//! benign value, and only the graphic payload may differ (within a size budget). The joined
//! bytes of every job are also read by the strict framing reader of the driver (`framing.rs`),
//! which accounts for every byte, so the graphic payload is no longer taken on trust as a whole:
//! each command token and each graphic block (row width and row count) must equal that of a benign
//! job, and row, length and count fields are recomputed. This path has no fixture geometry and
//! no independent codec: it compares jobs with each other, so a header that is wrong in the same
//! way for every value is not caught here (the driver tests check the geometry against their
//! fixtures). The emulator runs carry no firmware coverage.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use reyin_core::{Document, JobOrigin, JobState, Manager, SubmitRequest};
use reyin_model::capabilities::Capabilities;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::{
    Confirmation, Driver, Identity, InteractiveEncoder, JobEncoder, PhysicalLabels, ProbeQuery,
    StatusParse, StatusQuery, Step,
};
use reyin_model::options::{PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::{Error, document::Language};
use reyin_sim::{Emulator, SimDevice, SimProvider};

#[path = "../../../tests/corpus/gate.rs"]
mod gate;

#[path = "../../../tests/corpus/framing.rs"]
mod framing;

/// One piece of encoder output.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seg {
    /// Output of `begin_job`, `begin_page`, `end_page`, `end_job` or `raw`.
    Framing(Vec<u8>),
    /// Output of `band`: the graphic payload.
    Band(Vec<u8>),
    /// A Niimbot interactive step.
    Step(Vec<u8>),
}

type Log = Arc<Mutex<Vec<Seg>>>;

/// Niimbot image-row commands: the graphic payload of that protocol.
const NIIMBOT_IMAGE_COMMANDS: [u8; 3] = [0x83, 0x84, 0x85];

/// Every byte one job produced, in order.
struct Recording {
    inner: Arc<dyn Driver>,
    log: Log,
}

struct RecEncoder {
    inner: Box<dyn JobEncoder>,
    log: Log,
}

impl RecEncoder {
    fn record(&self, bytes: &[u8]) {
        self.log.lock().unwrap().push(Seg::Framing(bytes.to_vec()));
    }
}

impl JobEncoder for RecEncoder {
    fn physical_labels(&self) -> PhysicalLabels {
        self.inner.physical_labels()
    }
    fn physical_labels_for(&self, pages: u32) -> PhysicalLabels {
        self.inner.physical_labels_for(pages)
    }
    fn begin_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        let at = out.len();
        self.inner.begin_job(out)?;
        self.record(&out[at..]);
        Ok(())
    }
    fn begin_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        let at = out.len();
        self.inner.begin_page(page, out)?;
        self.record(&out[at..]);
        Ok(())
    }
    fn band(&mut self, band: &RasterBand<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        let at = out.len();
        self.inner.band(band, out)?;
        self.log.lock().unwrap().push(Seg::Band(out[at..].to_vec()));
        Ok(())
    }
    fn end_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        let at = out.len();
        self.inner.end_page(page, out)?;
        self.record(&out[at..]);
        Ok(())
    }
    fn end_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        let at = out.len();
        self.inner.end_job(out)?;
        self.record(&out[at..]);
        Ok(())
    }
    fn raw(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        let at = out.len();
        self.inner.raw(data, out)?;
        self.record(&out[at..]);
        Ok(())
    }
    fn interactive(&mut self) -> Option<&mut dyn InteractiveEncoder> {
        self.inner.interactive()?;
        Some(self)
    }
}

impl InteractiveEncoder for RecEncoder {
    fn next_step(&mut self, last_reply: Option<&[u8]>) -> Result<Option<Step>, Error> {
        let step = self
            .inner
            .interactive()
            .expect("checked in interactive()")
            .next_step(last_reply)?;
        if let Some(step) = &step {
            self.log.lock().unwrap().push(Seg::Step(step.send.clone()));
        }
        Ok(step)
    }
}

impl Driver for Recording {
    fn raw_filter(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> Option<reyin_model::driver::RawFilter> {
        self.inner.raw_filter(profile)
    }
    fn id(&self) -> &'static str {
        self.inner.id()
    }
    fn language(&self) -> Language {
        self.inner.language()
    }
    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        self.inner.capabilities(profile)
    }
    fn automation_safe(&self) -> bool {
        self.inner.automation_safe()
    }
    fn native_copies(&self, profile: &DeviceProfile) -> bool {
        self.inner.native_copies(profile)
    }
    fn printable_width(
        &self,
        profile: &DeviceProfile,
        options: &ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, Error> {
        self.inner.printable_width(profile, options)
    }
    fn new_job(
        &self,
        profile: &DeviceProfile,
        setup: &JobSetup,
    ) -> Result<Box<dyn JobEncoder>, Error> {
        Ok(Box::new(RecEncoder {
            inner: self.inner.new_job(profile, setup)?,
            log: Arc::clone(&self.log),
        }))
    }
    fn settings_commands(
        &self,
        profile: &DeviceProfile,
        options: &ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        self.inner.settings_commands(profile, options, out)
    }
    fn status_query(&self) -> Option<StatusQuery> {
        self.inner.status_query()
    }
    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        self.inner.parse_status(reply)
    }
    fn probe(&self) -> Option<ProbeQuery> {
        self.inner.probe()
    }
    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        self.inner.parse_probe(reply)
    }
    fn confirmation(&self) -> Confirmation {
        self.inner.confirmation()
    }
    fn cancel_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.inner.cancel_commands(out)
    }
    fn feed_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.inner.feed_commands(out)
    }
    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        self.inner.validate_options(options)
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.inner.calibrate_commands(out)
    }
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.inner.identify_commands(out)
    }
}

/// The asset-tag template; for the P-touch case (12 mm tape, no shipped profile) a test-only
/// label that fits the tape, with the same variables.
fn label_doc(case: &Case) -> reyin_model::label::LabelDocument {
    match case.profile_toml {
        Some(_) => reyin_model::label::LabelDocument::from_json_value(
            serde_json::from_str(include_str!("brother-pt-test-label.json")).unwrap(),
        )
        .unwrap(),
        None => reyin_templates::builtin::get("builtin:asset-tag").unwrap(),
    }
}

struct Case {
    name: &'static str,
    emulator: Emulator,
    profile: &'static str,
    /// A test-only profile file (id = `profile`) for drivers with no shipped profile.
    profile_toml: Option<&'static str>,
    driver: Arc<dyn Driver>,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "zpl",
            emulator: Emulator::Zpl,
            profile: "zebra-zd421-203",
            profile_toml: None,
            driver: Arc::new(reyin_driver_zpl::ZplDriver),
        },
        Case {
            name: "epl",
            emulator: Emulator::Epl,
            profile: "generic-epl-203",
            profile_toml: None,
            driver: Arc::new(reyin_driver_epl::EplDriver),
        },
        Case {
            name: "cpcl",
            emulator: Emulator::Cpcl,
            profile: "generic-cpcl-203",
            profile_toml: None,
            driver: Arc::new(reyin_driver_cpcl::CpclDriver),
        },
        Case {
            name: "tspl",
            emulator: Emulator::Tspl,
            profile: "generic-tspl-203",
            profile_toml: None,
            driver: Arc::new(reyin_driver_tspl::TsplDriver),
        },
        Case {
            name: "escpos",
            emulator: Emulator::EscPos,
            profile: "phomemo-m110",
            profile_toml: None,
            driver: Arc::new(reyin_driver_escpos::EscPosDriver),
        },
        Case {
            name: "dymo",
            emulator: Emulator::DymoLw4,
            profile: "dymo-lw450",
            profile_toml: None,
            driver: Arc::new(reyin_driver_dymo::DymoDriver),
        },
        Case {
            name: "brother-ql",
            emulator: Emulator::BrotherQl,
            profile: "brother-ql-820nwb",
            profile_toml: None,
            driver: Arc::new(reyin_driver_brother_ql::BrotherQlDriver),
        },
        Case {
            name: "brother-pt",
            emulator: Emulator::BrotherPt,
            profile: "brother-pt-test",
            profile_toml: Some(include_str!("brother-pt-test.toml")),
            driver: Arc::new(reyin_driver_brother_pt::BrotherPtDriver),
        },
        Case {
            name: "niimbot",
            emulator: Emulator::Niimbot,
            profile: "niimbot-b1",
            profile_toml: None,
            driver: Arc::new(reyin_driver_niimbot::NiimbotDriver),
        },
    ]
}

/// Outcome of one submission: the bytes the encoder produced, or `None` when the value was
/// refused before any driver byte (a barcode alphabet, a length limit, a control character).
async fn print_value(case: &Case, asset: &str, value: &str) -> Option<Vec<Seg>> {
    let dir = tempfile::tempdir().unwrap();
    let log: Log = Arc::default();
    let provider = SimProvider::new();
    let device = SimDevice::new(case.emulator, case.profile, "gate");
    let address = reyin_model::transport::DeviceAddress {
        kind: reyin_model::transport::TransportKind::Sim,
        address: device.address(),
    };
    provider.add(device);
    let mut builder = Manager::builder().data_dir(dir.path());
    if let Some(toml) = case.profile_toml {
        // A test-only profile (not in the shipped catalogue): written to a temp folder.
        let profiles = dir.path().join("test-profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        std::fs::write(profiles.join("case.toml"), toml).unwrap();
        let (catalog, issues) = reyin_profiles::Catalog::with_overrides(&profiles);
        assert!(issues.is_empty(), "{issues:?}");
        builder = builder.catalog(catalog);
    }
    let manager = builder
        .driver(Arc::new(Recording {
            inner: Arc::clone(&case.driver),
            log: Arc::clone(&log),
        }))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    // Registered with its own profile: discovery would pick the profile from the ids.
    let info = manager.add_manual(address, case.profile).await.unwrap();
    let printer = manager.printer(&info.id).await.unwrap();
    assert!(
        printer.automation_safe().await.unwrap(),
        "{}: automation_safe",
        case.name
    );
    // The value goes into the text (and the barcode and QR when the template takes it).
    let mut record = reyin_templates::builtin::sample("builtin:asset-tag").unwrap();
    record.insert("owner".into(), serde_json::Value::String(value.into()));
    record.insert("asset_id".into(), serde_json::Value::String(asset.into()));
    let req = SubmitRequest {
        document: Document::Label {
            doc: Box::new(label_doc(case)),
            data: vec![record],
        },
        options: PrintOptions::default(),
        title: String::new(),
        origin: JobOrigin::Api,
        hold: false,
        reprint_safe: false,
        contains_secrets: false,
        render_time: Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap()),
        untrusted_values: true,
        value_source: Default::default(),
    };
    let job = match printer.submit_with(req).await {
        Ok(job) => job,
        Err(_) => return None,
    };
    let info = job.wait().await.unwrap();
    if info.state != JobState::Completed {
        return None;
    }
    let segs = log.lock().unwrap().clone();
    assert!(!segs.is_empty(), "{}: no encoder bytes", case.name);
    Some(segs)
}

/// Brother QL and P-touch buffer their raster lines and write them in `end_page`, between the margin
/// command (`ESC i d nn`, then `M 02` when compression is on) and the final print byte.
/// Split such a page into (framing, payload length); other output is all framing.
fn split_ql_page(seg: &[u8]) -> (Vec<u8>, usize) {
    let end = seg.len().saturating_sub(1);
    let last_ok = matches!(seg.last(), Some(0x1A | 0x0C));
    if let Some(p) = seg.windows(3).position(|w| w == b"\x1Bid")
        && last_ok
        && p + 5 <= end
    {
        let mut start = p + 5;
        if seg[start..end].starts_with(b"M\x02") {
            start += 2;
        }
        let mut framing = seg[..start].to_vec();
        framing.extend_from_slice(&seg[end..]);
        return (framing, end - start);
    }
    (seg.to_vec(), 0)
}

/// The framing of a job: every byte that is not graphic payload, in order.
fn framing(segs: &[Seg]) -> Vec<Vec<u8>> {
    segs.iter()
        .filter_map(|s| match s {
            Seg::Framing(b) => Some(split_ql_page(b).0),
            Seg::Step(b) if !is_image_step(b) => Some(b.clone()),
            _ => None,
        })
        .collect()
}

fn is_image_step(step: &[u8]) -> bool {
    // 55 55 <command> <length> ...
    step.len() > 3 && step[..2] == [0x55, 0x55] && NIIMBOT_IMAGE_COMMANDS.contains(&step[2])
}

/// Total size of the graphic payload of a job.
fn payload_len(segs: &[Seg]) -> usize {
    segs.iter()
        .map(|s| match s {
            Seg::Band(b) => b.len(),
            Seg::Step(b) if is_image_step(b) => b.len(),
            Seg::Framing(b) => split_ql_page(b).1,
            _ => 0,
        })
        .sum()
}

/// Every byte of a job in order: the strict readers work on the joined stream, not on the
/// recorder's guess of which call wrote a payload.
fn job_bytes(segs: &[Seg]) -> Vec<u8> {
    segs.iter()
        .flat_map(|s| match s {
            Seg::Framing(b) | Seg::Band(b) | Seg::Step(b) => b.iter().copied(),
        })
        .collect()
}

/// The command tokens and graphic blocks of a job as the driver's strict reader sees them.
///
/// What this path checks, exactly: the reader walks every byte of the joined job and refuses
/// anything it cannot account for, and the tokens and blocks it reports must equal those of the
/// first benign job. The blocks are the row width and row count the job's own fields give, so
/// they are compared between jobs and not with the fixture geometry of a driver test: a label
/// is rendered at a size the profile and template decide, and this test names no raster size, no
/// codec input and no expected stride or row count. Pixels are not compared (the pixel and the
/// fixture-geometry checks live in each driver's `hostile_corpus`), `:Z64:` bodies are checked for
/// their shape only (no CRC, no decoding), and the Niimbot reader runs without a row width or a
/// black-count chunk, so it only checks that rows agree with each other.
fn strict_tokens(case: &str, segs: &[Seg]) -> (Vec<Vec<u8>>, Vec<framing::Block>) {
    let job = job_bytes(segs);
    let parsed = match case {
        "zpl" => framing::zpl(&job, None),
        "epl" => framing::epl(&job),
        "cpcl" => framing::cpcl(&job),
        "tspl" => framing::tspl(&job),
        "escpos" => framing::escpos(&job),
        "dymo" => framing::dymo(&job),
        "brother-ql" => framing::brother(&job, framing::RowForm::Ql, None),
        "brother-pt" => framing::brother(&job, framing::RowForm::Pt, None),
        "niimbot" => framing::niimbot(&job, None, None),
        other => panic!("no strict reader for {other}"),
    };
    let parsed =
        parsed.unwrap_or_else(|error| panic!("{case}: the job is not well formed: {error}"));
    (parsed.tokens, parsed.blocks)
}

/// `drivers::untrusted_output_differs_only_in_graphic_payload`
#[tokio::test(start_paused = true)]
async fn untrusted_output_differs_only_in_graphic_payload() {
    for case in cases() {
        // Benign values that change every band of the label (text, barcode, QR).
        let mut benign = Vec::new();
        for (a, v) in [
            ("NB-2026-014", "Infra team"),
            ("A1", "Jane Doe"),
            ("ZZZ99", "AAAAAAAAAA"),
            ("12345678901", "Order 12345"),
            ("X", "x"),
        ] {
            benign.push(
                print_value(&case, a, v)
                    .await
                    .unwrap_or_else(|| panic!("{}: benign value {v:?} was refused", case.name)),
            );
        }
        let reference = framing(&benign[0]);
        assert!(!reference.is_empty(), "{}: no framing", case.name);
        // The strict reader reads every byte of the joined job, not only the segments the
        // recorder labels as framing.
        let strict = strict_tokens(case.name, &benign[0]);
        assert!(!strict.0.is_empty(), "{}: no tokens", case.name);
        assert!(!strict.1.is_empty(), "{}: no graphic block", case.name);
        for b in &benign {
            let f = framing(b);
            assert_eq!(f, reference, "{}: benign framing differs", case.name);
            assert_eq!(
                strict_tokens(case.name, b),
                strict,
                "{}: benign command tokens or graphic blocks differ",
                case.name
            );
        }
        // A 50x25 mm label at 203 dpi is about 10 kB of raster: the payload stays within a
        // small multiple of that, whatever the value.
        let budget = 64 * 1024;
        let largest = benign.iter().map(|b| payload_len(b)).max().unwrap();
        assert!(largest > 0 && largest <= budget, "{}: {largest}", case.name);
        let mut printed = 0usize;
        for e in gate::entries_for(gate::Mode::Allow) {
            // The value as text only, and as text plus barcode and QR data.
            for segs in [
                print_value(&case, "NB-2026-014", &e.value).await,
                print_value(&case, &e.value, &e.value).await,
            ]
            .into_iter()
            .flatten()
            {
                printed += 1;
                assert_eq!(
                    framing(&segs),
                    reference,
                    "{}: {} changed bytes outside the graphic payload",
                    case.name,
                    e.id
                );
                assert_eq!(
                    strict_tokens(case.name, &segs),
                    strict,
                    "{}: {} changed a command token or graphic block of the strict reader",
                    case.name,
                    e.id
                );
                assert!(
                    payload_len(&segs) <= budget,
                    "{}: {} grew the graphic payload",
                    case.name,
                    e.id
                );
            }
        }
        assert!(
            printed >= 10,
            "{}: only {printed} corpus values reached a driver",
            case.name
        );
    }
}

/// `drivers::automation_safe_matches_corpus`: a driver reports `automation_safe` exactly
/// when it passed the gate above; the five text languages and the four raster-only
/// drivers (Dymo, Brother QL, Brother P-touch, Niimbot) pass, nothing else is claimed.
#[test]
fn drivers_automation_safe_matches_corpus() {
    for case in cases() {
        assert!(case.driver.automation_safe(), "{}", case.name);
    }
    assert!(!reyin_model::testing::NullDriver.automation_safe());
}

/// The encoder trait offers raster methods and `raw` only (plus the interactive hook). A new
/// method would be a new path for a value to reach a printer: this guard fails until the
/// DRV-8 review of `automation_safe` is repeated and this list is updated.
#[test]
fn drivers_encoder_trait_has_no_new_value_path() {
    let src = include_str!("../../reyin-model/src/driver.rs");
    let start = src.find("pub trait JobEncoder").expect("trait present");
    let body = &src[start..];
    let end = body.find("\n}\n").expect("trait end");
    let body = &body[..end];
    let mut names: Vec<&str> = body
        .lines()
        .filter_map(|l| l.trim().strip_prefix("fn "))
        .map(|l| l.split(['(', '<']).next().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "band",
            "begin_job",
            "begin_page",
            "end_job",
            "end_page",
            "interactive",
            "physical_labels",
            "physical_labels_for",
            "raw"
        ],
        "JobEncoder changed: review DRV-8 and `automation_safe` of every driver"
    );
    let start = src
        .find("pub trait InteractiveEncoder")
        .expect("trait present");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").unwrap()];
    let names: Vec<&str> = body
        .lines()
        .filter_map(|l| l.trim().strip_prefix("fn "))
        .map(|l| l.split(['(', '<']).next().unwrap())
        .collect();
    assert_eq!(names, ["next_step"]);
}

/// `drivers::emulator_runs_labelled_no_firmware_coverage`: the gate modules say so.
#[test]
fn drivers_emulator_runs_labelled_no_firmware_coverage() {
    assert!(gate::CORPUS_JSON.contains("\"version\""));
    let this = include_str!("driver_gate.rs");
    let shared = include_str!("../../../tests/corpus/gate.rs");
    assert!(this.contains("no firmware coverage"));
    assert!(shared.contains("no firmware coverage"));
}

/// A toy format that is unrelated to any supported printer: a header `[H]` and rows
/// `[R:<n>]` followed by `n` payload bytes and `;`. Its reader accounts for every byte and
/// checks each declared length against the payload it walked. All rows of a toy job form one
/// block, whose row width is the length of its rows.
fn toy_read(job: &[u8]) -> Result<framing::Parsed, String> {
    let (mut tokens, mut pixels, mut at) = (Vec::<Vec<u8>>::new(), Vec::new(), 0usize);
    let mut block: Option<framing::Block> = None;
    while at < job.len() {
        let rest = &job[at..];
        let close = rest
            .iter()
            .position(|&b| b == b']')
            .ok_or("an unterminated marker")?;
        if rest.starts_with(b"[H") {
            tokens.push(rest[..=close].to_vec());
            at += close + 1;
        } else if let Some(count) = rest[..close].strip_prefix(b"[R:") {
            let n: usize = std::str::from_utf8(count)
                .map_err(|e| e.to_string())?
                .parse()
                .map_err(|e: std::num::ParseIntError| e.to_string())?;
            let body = rest
                .get(close + 1..close + 1 + n)
                .ok_or("a row shorter than it declares")?;
            if rest.get(close + 1 + n) != Some(&b';') {
                return Err("a row longer than it declares".into());
            }
            pixels.extend_from_slice(body);
            let known = block.get_or_insert(framing::Block { stride: n, rows: 0 });
            if known.stride != n {
                return Err("rows of different lengths".into());
            }
            known.rows += 1;
            tokens.push(b"<row>".to_vec());
            at += close + n + 2;
        } else {
            return Err(format!("an unknown marker at offset {at}"));
        }
    }
    Ok(framing::Parsed {
        tokens,
        pixels,
        blocks: block.into_iter().collect(),
    })
}

/// The text of a panic caught by `catch_unwind`, or a note that nothing panicked.
fn panic_text(result: std::thread::Result<usize>) -> String {
    match result {
        Ok(checked) => format!("no panic, {checked} rasters checked"),
        Err(payload) => payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_string())
            })
            .unwrap_or_else(|| "a panic that is not text".into()),
    }
}

/// The checker has to be able to fail, and each way of failing has to be the one named. A toy
/// encoder that is well formed passes. A toy encoder that leaks a row-dependent value into the
/// header is refused for its command tokens; one that loses a pixel, for its decoded pixels; one
/// that carries the right pixels in rows of the wrong width, for its geometry (it passes the
/// token and pixel comparisons, since the blank job has the same wrong rows); one whose declared
/// length does not match its payload, as not well formed. (The markers are invented for this
/// test; no supported driver or device command is involved, and it only shows the comparison
/// logic.)
#[test]
fn framing_checker_fails_on_a_row_dependent_header_and_a_wrong_length() {
    let (stride, rows) = (8usize, 4u32);
    let rasters = gate::row_rasters(stride, rows);
    // The geometry the toy fixture implies: rows of 8 bytes, four of them.
    let fixture = [framing::Block { stride: 8, rows: 4 }];
    let wire = |raster: &[u8]| raster.to_vec();
    let rows_of =
        |data: &[u8]| -> Vec<Vec<u8>> { data.chunks(stride).map(<[u8]>::to_vec).collect() };
    let good = |_title: &str, data: &[u8]| -> Vec<u8> {
        let mut out = b"[H]".to_vec();
        for row in rows_of(data) {
            out.extend_from_slice(format!("[R:{}]", row.len()).as_bytes());
            out.extend_from_slice(&row);
            out.push(b';');
        }
        out
    };
    let counted_header = |_title: &str, data: &[u8]| -> Vec<u8> {
        let filled = rows_of(data)
            .iter()
            .filter(|r| r.iter().any(|&b| b != 0))
            .count();
        let mut out = format!("[H:{filled}]").into_bytes();
        out.extend_from_slice(&good("", data)[3..]);
        out
    };
    let wrong_length = |_title: &str, data: &[u8]| -> Vec<u8> {
        let mut out = b"[H]".to_vec();
        for row in rows_of(data) {
            out.extend_from_slice(format!("[R:{}]", row.len() + 1).as_bytes());
            out.extend_from_slice(&row);
            out.push(b';');
        }
        out
    };
    // Same rows, but the first non-blank byte of any raster has a bit cleared or set: a lost pixel.
    let lossy = |title: &str, data: &[u8]| -> Vec<u8> {
        let mut changed = data.to_vec();
        if let Some(byte) = changed.iter_mut().find(|byte| **byte != 0) {
            *byte ^= 0x01;
        }
        good(title, &changed)
    };
    // The same pixels cut into rows of 4 bytes: eight rows, not four. Blank jobs have the same
    // shape, so only the comparison with the fixture geometry can see it.
    let narrow_rows = |_title: &str, data: &[u8]| -> Vec<u8> {
        let mut out = b"[H]".to_vec();
        for row in data.chunks(4) {
            out.extend_from_slice(format!("[R:{}]", row.len()).as_bytes());
            out.extend_from_slice(row);
            out.push(b';');
        }
        out
    };
    let run = |encode: &dyn Fn(&str, &[u8]) -> Vec<u8>| {
        panic_text(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || framing::check_rasters("toy", &toy_read, encode, &wire, &fixture, &rasters),
        )))
    };
    assert_eq!(
        run(&good),
        format!("no panic, {} rasters checked", rasters.len())
    );
    let text = run(&counted_header);
    assert!(
        text.contains("command tokens differ from a blank job"),
        "a row-dependent header was not refused for its tokens: {text}"
    );
    let text = run(&lossy);
    assert!(
        text.contains("decoded pixels differ from the input raster"),
        "a lost pixel was not refused for its pixels: {text}"
    );
    let text = run(&narrow_rows);
    assert!(
        text.contains("blank job geometry differs from the fixture geometry"),
        "rows of the wrong width were not refused for their geometry: {text}"
    );
    let text = run(&wrong_length);
    assert!(
        text.contains("job is not well formed"),
        "a wrong declared length was not refused as malformed: {text}"
    );
}

#[path = "../../../tests/corpus/raw_gate.rs"]
mod raw_gate;

/// Every `fn raw(` body in the sources of the driver crates: `(crate directory, file, body)`.
fn raw_overrides() -> Vec<(String, String, String)> {
    fn walk(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&crates).unwrap() {
        let dir = entry.unwrap().path();
        let name = dir.file_name().unwrap().to_string_lossy().to_string();
        if !name.starts_with("reyin-driver-") {
            continue;
        }
        let mut files = Vec::new();
        walk(&dir.join("src"), &mut files);
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            for (at, _) in text.match_indices("fn raw(") {
                // The body: from the first brace after the signature to its match.
                let open = at + text[at..].find('{').expect("a body");
                let mut depth = 0usize;
                let mut end = open;
                for (i, c) in text[open..].char_indices() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = open + i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                found.push((
                    name.clone(),
                    file.display().to_string(),
                    text[open..=end].to_string(),
                ));
            }
        }
    }
    found
}

/// `drivers::raw_allow_list_covers_every_raw_capable_driver` (spec DRV-10): a
/// driver whose encoder takes raw payloads exposes a `Driver::raw_filter`, that filter gives
/// the corpus verdicts (`tests/corpus/hostile-raw.json`) in both scopes, every `fn raw(`
/// override in a driver crate calls `check_raw`, and the drivers without raw stay
/// unsupported. A new raw-capable driver that appends verbatim fails here. No firmware
/// coverage: this proves what the allow-lists decide.
#[test]
fn drivers_raw_allow_list_covers_every_raw_capable_driver() {
    let overrides = raw_overrides();
    // 1. Every override runs the allow-list.
    assert!(!overrides.is_empty(), "the scan found no `fn raw(`");
    for (krate, file, body) in &overrides {
        // The encoder's last line of defence uses the filter its driver returned for the
        // profile (`self.check_raw`, which calls the stored `raw_filter(profile)`), never
        // the language's generic list directly.
        assert!(
            body.contains("self.check_raw("),
            "{krate}: `fn raw` in {file} does not call the profile's filter (`self.check_raw`)"
        );
        assert!(
            !body.contains("crate::raw::check_raw"),
            "{krate}: `fn raw` in {file} calls the generic list directly"
        );
    }
    // 2. Raw-capable (an override exists) and filter agree, driver by driver.
    let mut covered = 0;
    for case in cases() {
        let has_override = overrides
            .iter()
            .any(|(krate, _, _)| *krate == format!("reyin-driver-{}", case.name));
        let filter = case
            .driver
            .raw_filter(&reyin_model::testing::test_profile());
        assert_eq!(
            has_override,
            filter.is_some(),
            "{}: a raw override and `raw_filter` go together",
            case.name
        );
        let Some(filter) = filter else {
            continue;
        };
        // 3. The filter gives every corpus verdict, and the corpus has both kinds.
        let entries = raw_gate::entries_for(case.name);
        assert!(
            entries.iter().any(|e| e.accept),
            "{}: no accept entry",
            case.name
        );
        assert!(
            entries.iter().any(|e| !e.accept),
            "{}: no refuse entry",
            case.name
        );
        assert!(
            raw_gate::run(filter, case.name) >= raw_gate::FLOOR,
            "{}",
            case.name
        );
        covered += 1;
    }
    assert_eq!(
        covered, 6,
        "zpl, dymo, epl, cpcl, tspl and escpos are raw-capable"
    );
    // 4. Brother QL, Brother PT, Niimbot and the cat printer stay unsupported: passing the
    //    raster-only gate does not open a raw path, even though Brother PT is now
    //    `automation_safe`.
    for name in [
        "reyin-driver-brother-ql",
        "reyin-driver-brother-pt",
        "reyin-driver-niimbot",
        "reyin-driver-catprinter",
    ] {
        assert!(
            overrides.iter().all(|(krate, _, _)| krate != name),
            "{name} gained a raw override: give it an allow-list and a corpus"
        );
    }
    assert!(
        reyin_driver_brother_ql::BrotherQlDriver
            .raw_filter(&reyin_model::testing::test_profile())
            .is_none()
    );
    assert!(
        reyin_driver_brother_pt::BrotherPtDriver
            .raw_filter(&reyin_model::testing::test_profile())
            .is_none()
    );
    assert!(
        reyin_driver_niimbot::NiimbotDriver
            .raw_filter(&reyin_model::testing::test_profile())
            .is_none()
    );
}
