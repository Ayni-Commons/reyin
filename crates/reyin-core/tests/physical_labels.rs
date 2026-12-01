//! Physical label counts (spec DRV-9): every driver reports how many labels an encoded job
//! prints, from its encoder's own page and copies model, and that count equals what the
//! simulator actually printed.
//!
//! A counting wrapper around each of the nine real drivers records the count the encoder
//! reports at the end of the job; the same job is run through a simulator `Manager`, and the
//! encoder's count, the pre-encode count of `Printer::physical_labels` and the number of
//! pages the simulated device printed must agree. A count lower than what is printed would
//! let a cap be passed, so the comparison is exact in both directions. The emulator runs
//! carry no firmware coverage.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use reyin_core::{Document, JobOrigin, JobState, Manager, Printer, SubmitRequest};
use reyin_model::Error;
use reyin_model::capabilities::Capabilities;
use reyin_model::device::DeviceProfile;
use reyin_model::document::{DocumentFormat, Language};
use reyin_model::driver::{
    Confirmation, Driver, Identity, InteractiveEncoder, JobEncoder, PhysicalLabels, ProbeQuery,
    StatusParse, StatusQuery,
};
use reyin_model::media::MediaSize;
use reyin_model::options::{PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::units::Um;
use reyin_sim::{Emulator, SimDevice, SimProvider};

/// How the wrapper reports: honestly, or one label short (the mutation under test).
#[derive(Copy, Clone, PartialEq, Eq)]
enum Report {
    Honest,
    UnderByOne,
}

type Counts = Arc<Mutex<Vec<PhysicalLabels>>>;

struct Counting {
    inner: Arc<dyn Driver>,
    counts: Counts,
    report: Report,
}

struct CountEnc {
    inner: Box<dyn JobEncoder>,
    counts: Counts,
    report: Report,
}

fn skew(report: Report, n: PhysicalLabels) -> PhysicalLabels {
    match (report, n) {
        (Report::UnderByOne, PhysicalLabels::Known(k)) => {
            PhysicalLabels::Known(k.saturating_sub(1))
        }
        _ => n,
    }
}

impl JobEncoder for CountEnc {
    fn begin_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.inner.begin_job(out)
    }
    fn begin_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.inner.begin_page(page, out)
    }
    fn band(&mut self, band: &RasterBand<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        self.inner.band(band, out)
    }
    fn end_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.inner.end_page(page, out)
    }
    fn end_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.inner.end_job(out)?;
        self.counts.lock().unwrap().push(self.physical_labels());
        Ok(())
    }
    fn raw(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.inner.raw(data, out)
    }
    fn interactive(&mut self) -> Option<&mut dyn InteractiveEncoder> {
        self.inner.interactive()
    }
    fn physical_labels(&self) -> PhysicalLabels {
        skew(self.report, self.inner.physical_labels())
    }
    fn physical_labels_for(&self, pages: u32) -> PhysicalLabels {
        skew(self.report, self.inner.physical_labels_for(pages))
    }
}

impl Driver for Counting {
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
        Ok(Box::new(CountEnc {
            inner: self.inner.new_job(profile, setup)?,
            counts: Arc::clone(&self.counts),
            report: self.report,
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

/// The asset-tag template; for 12 mm tape (the P-touch case, which has no shipped profile) a
/// test-only label that fits the tape, with the same variables.
fn label_doc(width_mm: i32) -> reyin_model::label::LabelDocument {
    if width_mm == 12 {
        reyin_model::label::LabelDocument::from_json_value(
            serde_json::from_str(include_str!("brother-pt-test-label.json")).unwrap(),
        )
        .unwrap()
    } else {
        reyin_templates::builtin::get("builtin:asset-tag").unwrap()
    }
}

struct Case {
    name: &'static str,
    emulator: Emulator,
    profile: &'static str,
    /// A test-only profile file (id = `profile`) for drivers with no shipped profile.
    profile_toml: Option<&'static str>,
    /// Stock width the profile's media supports.
    width_mm: i32,
    driver: Arc<dyn Driver>,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "zpl",
            emulator: Emulator::Zpl,
            profile: "zebra-zd421-203",
            profile_toml: None,
            width_mm: 50,
            driver: Arc::new(reyin_driver_zpl::ZplDriver),
        },
        Case {
            name: "epl",
            emulator: Emulator::Epl,
            profile: "generic-epl-203",
            profile_toml: None,
            width_mm: 50,
            driver: Arc::new(reyin_driver_epl::EplDriver),
        },
        Case {
            name: "cpcl",
            emulator: Emulator::Cpcl,
            profile: "generic-cpcl-203",
            profile_toml: None,
            width_mm: 50,
            driver: Arc::new(reyin_driver_cpcl::CpclDriver),
        },
        Case {
            name: "tspl",
            emulator: Emulator::Tspl,
            profile: "generic-tspl-203",
            profile_toml: None,
            width_mm: 50,
            driver: Arc::new(reyin_driver_tspl::TsplDriver),
        },
        Case {
            name: "escpos",
            emulator: Emulator::EscPos,
            profile: "phomemo-m110",
            profile_toml: None,
            width_mm: 50,
            driver: Arc::new(reyin_driver_escpos::EscPosDriver),
        },
        Case {
            name: "dymo",
            emulator: Emulator::DymoLw4,
            profile: "dymo-lw450",
            profile_toml: None,
            width_mm: 50,
            driver: Arc::new(reyin_driver_dymo::DymoDriver),
        },
        Case {
            name: "brother-ql",
            emulator: Emulator::BrotherQl,
            profile: "brother-ql-820nwb",
            profile_toml: None,
            width_mm: 62,
            driver: Arc::new(reyin_driver_brother_ql::BrotherQlDriver),
        },
        Case {
            name: "brother-pt",
            emulator: Emulator::BrotherPt,
            profile: "brother-pt-test",
            profile_toml: Some(include_str!("brother-pt-test.toml")),
            width_mm: 12,
            driver: Arc::new(reyin_driver_brother_pt::BrotherPtDriver),
        },
        Case {
            name: "niimbot",
            emulator: Emulator::Niimbot,
            profile: "niimbot-b1",
            profile_toml: None,
            width_mm: 50,
            driver: Arc::new(reyin_driver_niimbot::NiimbotDriver),
        },
    ]
}

struct Rig {
    manager: Manager,
    printer: Printer,
    device: SimDevice,
    counts: Counts,
    _dir: tempfile::TempDir,
}

async fn rig(case: &Case, report: Report) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let counts: Counts = Arc::default();
    let provider = SimProvider::new();
    let device = SimDevice::new(case.emulator, case.profile, "labels");
    let address = reyin_model::transport::DeviceAddress {
        kind: reyin_model::transport::TransportKind::Sim,
        address: device.address(),
    };
    provider.add(device.clone());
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
        .driver(Arc::new(Counting {
            inner: Arc::clone(&case.driver),
            counts: Arc::clone(&counts),
            report,
        }))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    let info = manager.add_manual(address, case.profile).await.unwrap();
    let printer = manager.printer(&info.id).await.unwrap();
    Rig {
        manager,
        printer,
        device,
        counts,
        _dir: dir,
    }
}

fn options(width_mm: i32, copies: Option<u32>) -> PrintOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(width_mm),
            // The 12 mm test label is 40 mm long, the others 25 mm.
            length: Some(Um::from_mm(if width_mm == 12 { 40 } else { 25 })),
        }),
        copies,
        ..Default::default()
    }
}

fn request(document: Document, options: PrintOptions) -> SubmitRequest {
    SubmitRequest {
        document,
        options,
        title: String::new(),
        origin: JobOrigin::Api,
        hold: false,
        reprint_safe: false,
        contains_secrets: false,
        render_time: Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap()),
        untrusted_values: false,
        value_source: Default::default(),
    }
}

/// A label document with `records` records: one page per record, copies expanded by core.
fn label_request(width_mm: i32, records: usize, copies: u32) -> SubmitRequest {
    let sample = reyin_templates::builtin::sample("builtin:asset-tag").unwrap();
    request(
        Document::Label {
            doc: Box::new(label_doc(width_mm)),
            data: vec![sample; records],
        },
        options(width_mm, Some(copies)),
    )
}

/// One PNG page: copies stay with the driver where it repeats them itself (`^PQ`, `PRINT`).
fn png_request(width_mm: i32, copies: u32) -> SubmitRequest {
    request(
        Document::Bytes {
            format: DocumentFormat::Png,
            data: reyin_fixtures::input("gradient_400x300.png").into(),
        },
        options(width_mm, Some(copies)),
    )
}

struct Observed {
    /// Labels the simulated device printed.
    printed: u64,
    /// The encoder's own count at the end of the job.
    encoder: Vec<PhysicalLabels>,
    state: JobState,
}

async fn run(rig: &Rig, req: SubmitRequest) -> Observed {
    let job = rig.printer.submit_with(req).await.unwrap();
    // The device has its own clock: keep it moving so page replies arrive. Real time, with a
    // bound, so a stall fails in seconds (a paused tokio clock jumps over the device's
    // replies and looks like a hang on the Brother QL emulator).
    let info = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            rig.device.advance_time(Duration::from_secs(120));
            let info = job.info().await.unwrap();
            if info.state.is_terminal() {
                return info;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the job did not finish within 60 seconds");
    Observed {
        printed: rig.device.printed().len() as u64 + rig.device.pages_dropped(),
        encoder: rig.counts.lock().unwrap().clone(),
        state: info.state,
    }
}

/// `Ok` when the encoder's count and the pre-encode count both equal what printed.
fn agree(name: &str, o: &Observed, expected: PhysicalLabels) -> Result<(), String> {
    if o.state != JobState::Completed {
        return Err(format!("{name}: job ended {:?}", o.state));
    }
    let printed = PhysicalLabels::Known(o.printed);
    if o.encoder != [printed] {
        return Err(format!(
            "{name}: encoder reported {:?}, printer printed {}",
            o.encoder, o.printed
        ));
    }
    if expected != printed {
        return Err(format!(
            "{name}: pre-encode count {expected:?}, printer printed {}",
            o.printed
        ));
    }
    Ok(())
}

/// `drivers::physical_labels_equals_emitted_pages`: the count of each of the nine drivers
/// equals what the simulator printed, for label documents (copies expanded by core into
/// pages) and for a single image whose copies the driver repeats itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn physical_labels_equals_emitted_pages() {
    // Most of the time of this test is waiting, not computing: a driver without a status
    // reply is confirmed by its drain deadline (about ten seconds a job for EPL in the real
    // clock), and 72 jobs in a row took about two minutes. Every job is independent (its own
    // data directory and emulator), so each runs as its own task on a worker thread and the
    // test takes as long as the slowest job.
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..cases().len() {
        for (records, copies) in [(1usize, 1u32), (1, 4), (3, 1), (3, 2), (1, 2), (1, 3)] {
            tasks.spawn(async move {
                let case = cases().swap_remove(index);
                label_job_equals_emitted_pages(&case, records, copies).await;
            });
        }
        for copies in [1u32, 2, 5] {
            tasks.spawn(async move {
                let case = cases().swap_remove(index);
                image_job_equals_emitted_pages(&case, copies).await;
            });
        }
    }
    while let Some(done) = tasks.join_next().await {
        if let Err(e) = done {
            std::panic::resume_unwind(e.into_panic());
        }
    }
}

async fn label_job_equals_emitted_pages(case: &Case, records: usize, copies: u32) {
    let rig = rig(case, Report::Honest).await;
    let pages = u32::try_from(records).unwrap() * copies;
    let expected = rig
        .printer
        .physical_labels(&options(case.width_mm, None), None, pages, 1)
        .await
        .unwrap();
    let o = run(&rig, label_request(case.width_mm, records, copies)).await;
    agree(case.name, &o, expected).unwrap_or_else(|e| panic!("label {records}x{copies}: {e}"));
}

async fn image_job_equals_emitted_pages(case: &Case, copies: u32) {
    let rig = rig(case, Report::Honest).await;
    let expected = rig
        .printer
        .physical_labels(&options(case.width_mm, None), None, 1, copies)
        .await
        .unwrap();
    let o = run(&rig, png_request(case.width_mm, copies)).await;
    agree(case.name, &o, expected).unwrap_or_else(|e| panic!("image x{copies}: {e}"));
    assert_eq!(expected, PhysicalLabels::Known(u64::from(copies)));
}

/// Mutation check kept as a test: a driver that reports one label too few is caught by the
/// same comparison, for every driver. (Making a real driver under-report fails the test
/// above in the same way.)
#[tokio::test]
async fn under_reporting_driver_is_caught() {
    for case in cases() {
        let rig = rig(&case, Report::UnderByOne).await;
        let expected = rig
            .printer
            .physical_labels(&options(case.width_mm, None), None, 3, 1)
            .await
            .unwrap();
        let o = run(&rig, label_request(case.width_mm, 3, 1)).await;
        assert!(
            agree(case.name, &o, expected).is_err(),
            "{}: an under-reporting driver passed the comparison",
            case.name
        );
    }
}

/// `drivers::physical_labels_counts_in_command_copies`: a copy count carried inside the
/// printer command is part of the count, not only the pages.
#[tokio::test]
async fn physical_labels_counts_in_command_copies() {
    let zpl = &cases()[0];
    let case = zpl;
    let rig = rig(zpl, Report::Honest).await;
    // One page whose `^PQ` carries 12 copies: 12 labels, not 1.
    assert_eq!(
        rig.printer
            .physical_labels(&options(case.width_mm, None), None, 1, 12)
            .await
            .unwrap(),
        PhysicalLabels::Known(12)
    );
    let o = run(&rig, png_request(zpl.width_mm, 12)).await;
    assert_eq!(o.printed, 12);
    assert_eq!(o.encoder, [PhysicalLabels::Known(12)]);
}

/// Hostile and boundary copy counts and page counts: never a count below what the encoder
/// would print, never a panic, never an allocation driven by the number.
#[tokio::test(start_paused = true)]
async fn physical_labels_hostile_counts_never_under_report() {
    for case in cases() {
        let rig = rig(&case, Report::Honest).await;
        for copies in [
            0u32,
            1,
            99_999,
            100_000,
            65_535,
            65_536,
            u32::MAX - 1,
            u32::MAX,
        ] {
            match rig
                .printer
                .physical_labels(&options(case.width_mm, None), None, 1, copies)
                .await
            {
                Ok(PhysicalLabels::Known(n)) => assert!(
                    n >= u64::from(copies.max(1)),
                    "{}: copies {copies} reported {n}",
                    case.name
                ),
                // A refused copy count or an unknown count is a refusal for every consumer.
                Ok(PhysicalLabels::Unknown) | Err(_) => {}
            }
        }
        // Zero copies count as one, never as zero.
        assert_eq!(
            rig.printer
                .physical_labels(&options(case.width_mm, None), None, 1, 0)
                .await
                .ok(),
            Some(PhysicalLabels::Known(1)),
            "{}",
            case.name
        );
        // Zero pages print nothing.
        assert_eq!(
            rig.printer
                .physical_labels(&options(case.width_mm, None), None, 0, 1)
                .await
                .ok(),
            Some(PhysicalLabels::Known(0)),
            "{}",
            case.name
        );
        // Overflow of pages x copies is unknown (or refused), never a wrapped small number.
        match rig
            .printer
            .physical_labels(&options(case.width_mm, None), None, u32::MAX, u32::MAX)
            .await
        {
            Ok(PhysicalLabels::Known(n)) => {
                assert!(n >= u64::from(u32::MAX), "{}: {n}", case.name);
            }
            Ok(PhysicalLabels::Unknown) | Err(_) => {}
        }
        assert!(
            matches!(
                rig.printer
                    .physical_labels(&options(case.width_mm, None), None, u32::MAX, 2)
                    .await,
                Ok(PhysicalLabels::Unknown | PhysicalLabels::Known(_)) | Err(_)
            ),
            "{}",
            case.name
        );
    }
}

/// Errors name no value: the refusal of an oversize copy count is fixed text.
#[tokio::test(start_paused = true)]
async fn physical_labels_errors_carry_no_values() {
    let case = &cases()[0];
    let rig = rig(case, Report::Honest).await;
    let _ = rig.manager.clone();
    if let Err(e) = rig
        .printer
        .physical_labels(&options(case.width_mm, None), None, 1, u32::MAX)
        .await
    {
        assert!(!e.to_string().contains("asset"), "{e}");
    }
}

/// The encoder guard: `physical_labels` and `physical_labels_for` are required trait items
/// (no default body, so a new encoder cannot skip them) and every driver encoder keeps its
/// count in a `LabelCounter` and feeds it from `begin_page` and `raw`.
#[test]
fn drivers_encoder_trait_requires_the_count() {
    let src = include_str!("../../reyin-model/src/driver.rs");
    let start = src.find("pub trait JobEncoder").expect("trait present");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").unwrap()];
    for sig in [
        "fn physical_labels(&self) -> PhysicalLabels;",
        "fn physical_labels_for(&self, pages: u32) -> PhysicalLabels;",
    ] {
        assert!(body.contains(sig), "JobEncoder must require `{sig}`");
    }
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut checked = 0;
    for entry in std::fs::read_dir(&crates).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with("reyin-driver-") {
            continue;
        }
        let job = path.join("src/job.rs");
        let Ok(text) = std::fs::read_to_string(&job) else {
            continue;
        };
        if !text.contains("JobEncoder for") {
            continue;
        }
        checked += 1;
        assert!(
            text.contains("LabelCounter::new(") && text.contains("self.labels.page();"),
            "{name}: the encoder must count pages with a LabelCounter"
        );
        if text.contains("fn raw(") {
            assert!(
                text.contains("self.labels.raw();"),
                "{name}: a raw passthrough must make the count unknown"
            );
        }
    }
    assert!(checked >= 9, "only {checked} driver encoders found");
}

/// Brother QL jobs of more than three pages finish in the emulator when the device clock is
/// driven in real time (the earlier "stall" was a paused tokio clock, not the driver, core's
/// two-page confirmation window or the emulator). Bounded: a stall fails in seconds.
#[tokio::test]
async fn brother_ql_four_pages_complete() {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "brother-ql")
        .unwrap();
    let rig = rig(&case, Report::Honest).await;
    let expected = rig
        .printer
        .physical_labels(&options(case.width_mm, None), None, 4, 1)
        .await
        .unwrap();
    let o = run(&rig, label_request(case.width_mm, 4, 1)).await;
    agree(case.name, &o, expected).unwrap();
    assert_eq!(o.printed, 4);
}
