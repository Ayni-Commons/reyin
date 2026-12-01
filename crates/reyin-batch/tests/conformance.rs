//! The print queue contract's conformance suite (Q1 to Q19) and picture crash recovery,
//! run against `QueueService` on the simulator. No hardware.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

mod rig;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reyin_batch::BatchConfig;
use reyin_batch::queue::{LabelRequest, PICTURE_JOB_TITLE, QueueLimits, QueueService, RunRequest};
use reyin_core::Manager;
use reyin_data::pack::SecretText;
use reyin_model::capabilities::{Capabilities, IntRange};
use reyin_model::device::DeviceProfile;
use reyin_model::driver::Driver;
use reyin_model::ids::PrinterId;
use reyin_model::media::MediaSize;
use reyin_model::options::ResolvedOptions;
use reyin_model::queue::{
    ConfirmationToken, NativeQueueOps, PrintAdjust, PrintQueueContract, PrintScope, QueueError,
    QueueItemId, QueueItemState, ResolvedAdjust,
};
use reyin_model::units::Um;
use reyin_queue_conformance::{Harness, NativeProbe, Script, conformance_tests, skipped};
use reyin_sim::{Emulator, SimDevice, SimProvider};
use serde_json::json;

const PROFILE_ONE: &str = "zebra-zd421-203";
const PROFILE_TWO: &str = "generic-zpl-203";

/// What the fake printers report and what they received, by profile id (one printer per
/// profile).
#[derive(Default)]
struct Script_ {
    ranges: BTreeMap<String, (Option<IntRange>, Option<IntRange>)>,
    seen: BTreeMap<String, ResolvedAdjust>,
}

/// The ZPL driver with scripted adjustment ranges, recording the offsets each job sets.
struct ScriptedZpl {
    inner: reyin_driver_zpl::ZplDriver,
    script: Arc<Mutex<Script_>>,
}

impl ScriptedZpl {
    /// Record the offsets a job sets (zero is "not sent").
    fn record(&self, profile: &DeviceProfile, options: &ResolvedOptions) {
        let some = |u: Um| (u.0 != 0).then_some(u);
        let mut seen = ResolvedAdjust::default();
        seen.tear_offset = some(options.tear_offset);
        seen.media_left_offset = some(options.media_left_offset);
        seen.media_top_offset = some(options.media_top_offset);
        self.script
            .lock()
            .unwrap()
            .seen
            .insert(profile.id.clone(), seen);
    }
}

impl Driver for ScriptedZpl {
    fn id(&self) -> &'static str {
        self.inner.id()
    }
    fn language(&self) -> reyin_model::document::Language {
        self.inner.language()
    }
    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        let mut c = self.inner.capabilities(profile);
        if let Some((tear, offset)) = self.script.lock().unwrap().ranges.get(&profile.id) {
            c.tear_offset = *tear;
            c.media_offset = *offset;
        }
        c
    }
    fn automation_safe(&self) -> bool {
        self.inner.automation_safe()
    }
    fn native_copies(&self, profile: &DeviceProfile) -> bool {
        self.inner.native_copies(profile)
    }
    fn raw_filter(&self, profile: &DeviceProfile) -> Option<reyin_model::driver::RawFilter> {
        self.inner.raw_filter(profile)
    }
    fn printable_width(
        &self,
        profile: &DeviceProfile,
        options: &ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, reyin_model::Error> {
        self.inner.printable_width(profile, options)
    }
    fn new_job(
        &self,
        profile: &DeviceProfile,
        setup: &reyin_model::raster::JobSetup,
    ) -> Result<Box<dyn reyin_model::driver::JobEncoder>, reyin_model::Error> {
        self.record(profile, &setup.options);
        self.inner.new_job(profile, setup)
    }
    fn settings_commands(
        &self,
        profile: &DeviceProfile,
        options: &ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.record(profile, options);
        self.inner.settings_commands(profile, options, out)
    }
    fn status_query(&self) -> Option<reyin_model::driver::StatusQuery> {
        self.inner.status_query()
    }
    fn parse_status(
        &self,
        reply: &[u8],
    ) -> Result<reyin_model::driver::StatusParse, reyin_model::Error> {
        self.inner.parse_status(reply)
    }
    fn probe(&self) -> Option<reyin_model::driver::ProbeQuery> {
        self.inner.probe()
    }
    fn parse_probe(&self, reply: &[u8]) -> Option<reyin_model::driver::Identity> {
        self.inner.parse_probe(reply)
    }
    fn confirmation(&self) -> reyin_model::driver::Confirmation {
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

struct Sim {
    _dir: tempfile::TempDir,
    data: PathBuf,
    script: Arc<Mutex<Script_>>,
    rig: rig::Rig,
    queue: QueueService,
    /// Pages printed by the devices of earlier runs (before a restart).
    printed_before: BTreeMap<String, usize>,
}

async fn open(data: &Path, script: &Arc<Mutex<Script_>>) -> (rig::Rig, QueueService) {
    open_at(data, script, None).await
}

/// `clock`: the microseconds the queue's first revision is taken from (`None`: now).
async fn open_at(
    data: &Path,
    script: &Arc<Mutex<Script_>>,
    clock: Option<u64>,
) -> (rig::Rig, QueueService) {
    let provider = SimProvider::new();
    let mut devs = Vec::new();
    let mut addrs = Vec::new();
    for (profile, serial) in [(PROFILE_ONE, "conf-one"), (PROFILE_TWO, "conf-two")] {
        let d = SimDevice::new(Emulator::Zpl, profile, serial);
        provider.add(d.clone());
        addrs.push(reyin_model::transport::DeviceAddress {
            kind: reyin_model::transport::TransportKind::Sim,
            address: d.address(),
        });
        devs.push(d);
    }
    let manager = Manager::builder()
        .data_dir(data.join("core"))
        .driver(Arc::new(ScriptedZpl {
            inner: reyin_driver_zpl::ZplDriver,
            script: script.clone(),
        }))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
        .build()
        .await
        .unwrap();
    let p1 = manager
        .add_manual(addrs[0].clone(), PROFILE_ONE)
        .await
        .unwrap()
        .id;
    let p2 = manager
        .add_manual(addrs[1].clone(), PROFILE_TWO)
        .await
        .unwrap()
        .id;
    let queue = match clock {
        None => QueueService::new(&manager, BatchConfig::default()).unwrap(),
        Some(c) => QueueService::with_runs_at_clock(
            &manager,
            reyin_batch::pack_run::PackRuns::new(&manager, BatchConfig::default()).unwrap(),
            c,
        )
        .unwrap(),
    };
    queue.set_picture_store(data.join("pictures")).unwrap();
    queue.recover().await.unwrap();
    let dev2 = devs.pop().unwrap();
    let dev1 = devs.pop().unwrap();
    (
        rig::Rig {
            manager,
            dev1,
            dev2,
            p1,
            p2,
        },
        queue,
    )
}

impl Sim {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_path_buf();
        let script = Arc::new(Mutex::new(Script_::default()));
        let (rig, queue) = open(&data, &script).await;
        Self {
            _dir: dir,
            data,
            script,
            rig,
            queue,
            printed_before: BTreeMap::new(),
        }
    }

    fn dev(&self, p: &PrinterId) -> &SimDevice {
        if *p == self.rig.p1 {
            &self.rig.dev1
        } else {
            &self.rig.dev2
        }
    }

    fn profile(&self, p: &PrinterId) -> &'static str {
        if *p == self.rig.p1 {
            PROFILE_ONE
        } else {
            PROFILE_TWO
        }
    }
}

#[async_trait::async_trait(?Send)]
impl Harness for Sim {
    type Queue = QueueService;

    fn queue(&self) -> &QueueService {
        &self.queue
    }

    fn printers(&self) -> (PrinterId, PrinterId) {
        (self.rig.p1.clone(), self.rig.p2.clone())
    }

    fn png(&self) -> Bytes {
        Bytes::from(reyin_fixtures::input("alpha_120x80.png"))
    }

    fn sizes(&self) -> (MediaSize, MediaSize) {
        (
            MediaSize {
                width: Um::from_mm(50),
                length: Some(Um::from_mm(30)),
            },
            MediaSize {
                width: Um::from_mm(40),
                length: Some(Um::from_mm(20)),
            },
        )
    }

    async fn script(&mut self, printer: &PrinterId, step: Script) {
        match step {
            Script::Succeed => self.dev(printer).reload_media(),
            Script::FailAfter(n) => {
                let done = u32::try_from(self.dev(printer).printed().len()).unwrap();
                let _ = self
                    .dev(printer)
                    .clone()
                    .with_faults(vec![reyin_sim::Fault::PaperOutAfterLabels(done + n)]);
            }
            Script::Ranges { tear, offset } => {
                let profile = self.profile(printer).to_owned();
                self.script
                    .lock()
                    .unwrap()
                    .ranges
                    .insert(profile, (tear, offset));
            }
            _ => unreachable!("no other script steps"),
        }
    }

    async fn restart(&mut self) {
        for p in [self.rig.p1.clone(), self.rig.p2.clone()] {
            let n = self.dev(&p).printed().len();
            *self.printed_before.entry(p.0.clone()).or_default() += n;
        }
        self.rig.manager.clone().shutdown().await.ok();
        let (rig, queue) = open(&self.data, &self.script).await;
        self.rig = rig;
        self.queue = queue;
    }

    async fn settle(&self) {
        self.queue.settle().await.unwrap();
    }

    fn printed(&self, printer: &PrinterId) -> usize {
        self.dev(printer).printed().len()
            + self.printed_before.get(&printer.0).copied().unwrap_or(0)
    }

    fn last_adjust(&self, printer: &PrinterId) -> Option<ResolvedAdjust> {
        self.script
            .lock()
            .unwrap()
            .seen
            .get(self.profile(printer))
            .copied()
    }

    async fn change_limits(&mut self) -> bool {
        self.queue.set_limits(QueueLimits::default()).await;
        true
    }

    async fn advance_past_expiry(&mut self) {
        let later = Instant::now() + reyin_batch::pack_run::SECRET_EXPIRY + Duration::from_secs(1);
        self.queue.pump_at(later).await.unwrap();
    }

    async fn native_ops(&mut self) -> Vec<NativeProbe> {
        let caps = self.queue.capabilities();
        let unsupported =
            |r: &Result<(), QueueError>| matches!(r, Err(QueueError::Unsupported { .. }));
        let doc = rig::template(
            json!([rig::tvar("name", false)]),
            vec![rig::text_el("t", "Shelf", 30000, 15000)],
            50000,
            30000,
        );
        let label = NativeQueueOps::add_label(
            &self.queue,
            LabelRequest::new(self.rig.p1.clone(), doc, "label"),
        )
        .await
        .map(|_| ());
        let plan = rig::plan_list(&self.rig, 2, &self.rig.p1, &self.rig.p2, None).await;
        let run = self
            .queue
            .add_run(RunRequest::new(plan, Default::default()))
            .await
            .map(|_| ());
        let missing = QueueItemId("pic:missing".into());
        let secret = NativeQueueOps::supply_secret(
            &self.queue,
            &missing,
            "m",
            "k",
            SecretText::new("x".into()),
        )
        .await;
        let confirm = NativeQueueOps::confirm_secret_transport(&self.queue, &missing).await;
        assert!(matches!(secret, Err(QueueError::UnknownItem { .. })));
        vec![
            NativeProbe {
                op: "add_label",
                declared: caps.labels,
                unsupported: unsupported(&label),
            },
            NativeProbe {
                op: "add_run",
                declared: caps.packs,
                unsupported: unsupported(&run),
            },
            NativeProbe {
                op: "supply_secret",
                declared: caps.secret_items,
                unsupported: unsupported(&secret),
            },
            NativeProbe {
                op: "confirm_secret_transport",
                declared: caps.secret_items,
                unsupported: unsupported(&confirm),
            },
        ]
    }
}

async fn sim() -> Sim {
    Sim::new().await
}

conformance_tests!(sim);

/// `QueueService` declares every capability the suite gates on: nothing is skipped.
#[tokio::test(flavor = "multi_thread")]
async fn no_conformance_test_is_skipped() {
    let h = sim().await;
    assert_eq!(skipped(&h.queue.capabilities()), []);
    assert_eq!(
        h.queue.capabilities().missing(),
        ["confirm_native"],
        "the queue opens no window"
    );
}

// ---- crash recovery of pictures -------------------------------------------------------

async fn add(h: &Sim, printer: &PrinterId, secret: bool) -> QueueItemId {
    let size = h.sizes().0;
    let job = reyin_queue_conformance::picture(h, printer, size, 2)
        .with_adjust(PrintAdjust::new(2000, 1000, 500));
    PrintQueueContract::add_picture(&h.queue, job.with_contains_secrets(secret))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn pictures_come_back_listed_and_unreleased() {
    let mut h = sim().await;
    let (p1, p2) = h.printers();
    let a = add(&h, &p1, false).await;
    let b = add(&h, &p2, false).await;
    // A release a person confirmed before the crash is not carried over.
    h.restart().await;
    let l = PrintQueueContract::list(&h.queue).await.unwrap();
    assert_eq!(l.iter().map(|i| &i.id).collect::<Vec<_>>(), [&a, &b]);
    assert!(
        l.iter()
            .all(|i| i.state == QueueItemState::Pending && i.copies == 2)
    );
    h.settle().await;
    assert_eq!(h.printed(&p1) + h.printed(&p2), 0, "nothing prints");
    // They print after a new confirmed release, with the adjustments stored raw.
    let t = ConfirmationToken::new(PrintQueueContract::totals(&h.queue).await.unwrap().revision);
    PrintQueueContract::print_all(&h.queue, PrintScope::All, t)
        .await
        .unwrap();
    h.settle().await;
    assert_eq!(h.printed(&p1) + h.printed(&p2), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_picture_is_gone_after_restart() {
    let mut h = sim().await;
    let (p1, _) = h.printers();
    let kept = add(&h, &p1, false).await;
    let secret = add(&h, &p1, true).await;
    let l = PrintQueueContract::list(&h.queue).await.unwrap();
    assert!(l.iter().any(|i| i.id == secret && i.secret));
    h.restart().await;
    let ids: Vec<QueueItemId> = PrintQueueContract::list(&h.queue)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(ids, [kept]);
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_picture_expires_in_process() {
    let h = sim().await;
    let (p1, _) = h.printers();
    let secret = add(&h, &p1, true).await;
    // A fake clock: just past the expiry.
    let later = Instant::now() + reyin_batch::pack_run::SECRET_EXPIRY + Duration::from_secs(1);
    h.queue.pump_at(later).await.unwrap();
    let it = PrintQueueContract::list(&h.queue)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.id == secret)
        .unwrap();
    assert_eq!(it.state, QueueItemState::AwaitingSecret);
    // A release does not print an expired picture.
    let t = ConfirmationToken::new(PrintQueueContract::totals(&h.queue).await.unwrap().revision);
    PrintQueueContract::print_all(&h.queue, PrintScope::All, t)
        .await
        .unwrap();
    h.settle().await;
    assert_eq!(h.printed(&p1), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn release_without_ranges_sends_no_offsets() {
    let mut h = sim().await;
    let (p1, _) = h.printers();
    h.script(
        &p1,
        Script::Ranges {
            tear: None,
            offset: None,
        },
    )
    .await;
    add(&h, &p1, false).await;
    h.restart().await;
    let t = ConfirmationToken::new(PrintQueueContract::totals(&h.queue).await.unwrap().revision);
    PrintQueueContract::print_all(&h.queue, PrintScope::All, t)
        .await
        .unwrap();
    h.settle().await;
    assert_eq!(h.printed(&p1), 2);
    assert_eq!(h.last_adjust(&p1), Some(ResolvedAdjust::default()));
}

/// A crash between a picture's held submit and its record leaves a held job nothing names:
/// the restart cancels it, lists nothing and prints nothing.
#[tokio::test(flavor = "multi_thread")]
async fn orphan_picture_job_is_canceled_on_restart() {
    let mut h = sim().await;
    let (p1, _) = h.printers();
    let printer = h.rig.manager.printer(&p1).await.unwrap();
    let options = reyin_model::options::PrintOptions {
        media_size: Some(h.sizes().0),
        ..Default::default()
    };
    let job = printer
        .submit_with(reyin_core::SubmitRequest {
            document: reyin_core::Document::Bytes {
                format: reyin_core::DocumentFormat::Png,
                data: h.png(),
            },
            options,
            title: format!("{PICTURE_JOB_TITLE}{}", ulid::Ulid::new()),
            origin: reyin_core::JobOrigin::Api,
            hold: true,
            reprint_safe: false,
            contains_secrets: false,
            render_time: None,
            untrusted_values: false,
            value_source: reyin_core::ValueSource::unattended(),
        })
        .await
        .unwrap()
        .id();
    h.restart().await;
    assert!(PrintQueueContract::list(&h.queue).await.unwrap().is_empty());
    let state = h
        .rig
        .manager
        .job(&job)
        .await
        .unwrap()
        .info()
        .await
        .unwrap()
        .state;
    assert_eq!(state, reyin_core::JobState::Canceled);
    h.settle().await;
    assert_eq!(h.printed(&p1), 0);
}

/// A failed submission reports the risk of buffered copies and retry sends only the
/// outstanding copies.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_picture_retries_only_the_remaining_copies() {
    let mut h = sim().await;
    let (p1, _) = h.printers();
    h.script(&p1, Script::FailAfter(1)).await;
    let a = h
        .add_kept_picture(reyin_queue_conformance::picture(&h, &p1, h.sizes().0, 3))
        .await;
    let t = ConfirmationToken::new(PrintQueueContract::totals(&h.queue).await.unwrap().revision);
    PrintQueueContract::print_all(&h.queue, PrintScope::All, t)
        .await
        .unwrap();
    h.settle().await;
    let it = PrintQueueContract::list(&h.queue).await.unwrap().remove(0);
    assert_eq!(it.id, a);
    assert!(
        it.failure
            .as_deref()
            .unwrap()
            .contains("may not have printed")
    );
    h.script(&p1, Script::Succeed).await;
    let t = ConfirmationToken::new(PrintQueueContract::totals(&h.queue).await.unwrap().revision);
    PrintQueueContract::print_all(&h.queue, PrintScope::All, t)
        .await
        .unwrap();
    h.settle().await;
    let it = PrintQueueContract::list(&h.queue).await.unwrap().remove(0);
    assert_eq!(it.state, QueueItemState::Completed);
    assert_eq!(h.printed(&p1), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn picture_store_cannot_be_set_after_recover() {
    let h = sim().await;
    assert!(h.queue.set_picture_store(h.data.join("other")).is_err());
}

/// The clock moves backwards across a restart: the revision still rises, from the
/// reservation kept in the store, so an old token is refused.
#[tokio::test(flavor = "multi_thread")]
async fn revision_rises_when_the_clock_goes_back() {
    let mut h = sim().await;
    let (p1, _) = h.printers();
    add(&h, &p1, false).await;
    let before = PrintQueueContract::totals(&h.queue).await.unwrap().revision;
    h.rig.manager.clone().shutdown().await.ok();
    let (rig, queue) = open_at(&h.data, &h.script, Some(1)).await;
    h.rig = rig;
    h.queue = queue;
    let after = PrintQueueContract::totals(&h.queue).await.unwrap().revision;
    assert!(after > before, "{after:?} <= {before:?}");
    let stale = ConfirmationToken::new(before);
    assert_eq!(
        PrintQueueContract::print_all(&h.queue, PrintScope::All, stale)
            .await
            .unwrap(),
        reyin_model::queue::ReleaseOutcome::Changed
    );
}

/// The record cannot be written at release: the held job is canceled, the picture fails
/// with reason `store`, nothing prints.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn store_write_failure_releases_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let h = sim().await;
    let (p1, _) = h.printers();
    let a = add(&h, &p1, false).await;
    let dir = h.data.join("pictures");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let t = ConfirmationToken::new(PrintQueueContract::totals(&h.queue).await.unwrap().revision);
    PrintQueueContract::print_all(&h.queue, PrintScope::All, t)
        .await
        .unwrap();
    h.settle().await;
    let it = PrintQueueContract::list(&h.queue).await.unwrap().remove(0);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(it.id, a);
    assert_eq!(it.state, QueueItemState::Failed);
    assert_eq!(it.failure.as_deref(), Some("store"));
    assert_eq!(h.printed(&p1), 0);
    let held = h.rig.manager.held_jobs().await.unwrap();
    assert!(held.is_empty(), "the held job was canceled");
}
