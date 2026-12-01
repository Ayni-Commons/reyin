//! `BatchPrintPort` over a real engine, the batch journal and the printer emulator
//! (feature `flow`). No hardware and no firmware: the emulator shows what the engine sends.
#![cfg(feature = "flow")]
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use reyin::Manager;
use reyin::automation::{BatchHost, BatchPrintPort, HostProgress, HostStart};
use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPlan, BatchState, CoreRunnerHost, CoreStore, Runner,
    RunnerSetup, StartMode,
};
use reyin_flow::{Alias, BatchKey, BoxFuture, PrintError, PrintPort, PrintRequest};
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use reyin_sim::{Emulator, SimDevice, SimProvider};
use serde_json::{Map, Value, json};

const PROFILE: &str = "zebra-zd421-203";
const MARKER: &str = "BUYER-MARKER-7c41";

type Rn = Runner<CoreStore, CoreRunnerHost>;

struct Host {
    manager: Manager,
    config: BatchConfig,
    printer: PrinterId,
    store: CoreStore,
    runners: tokio::sync::Mutex<HashMap<String, Rn>>,
    /// Runners created: one per batch the journal made.
    created: AtomicU32,
    /// Do the start for real, then lose the answer (a timeout after the effect).
    lose_reply: AtomicBool,
}

impl BatchHost for Host {
    fn manager(&self) -> &Manager {
        &self.manager
    }
    fn config(&self) -> &BatchConfig {
        &self.config
    }
    fn printer(&self, alias: &Alias) -> Option<PrinterId> {
        (alias.as_str() == "dock").then(|| self.printer.clone())
    }
    fn template<'a>(&'a self, alias: &'a Alias) -> BoxFuture<'a, Option<LabelDocument>> {
        Box::pin(async move {
            match alias.as_str() {
                "tag" => Some(template()),
                "vault" => Some(secret_template()),
                // Templates with variables a flow does not (or cannot) feed.
                "rich" => Some(extended(&[
                    json!({"key": "serial", "kind": {"type": "counter", "start": 100, "step": 1, "pad": 4},
                           "label": "Serial", "required": false}),
                    json!({"key": "site", "kind": {"type": "qr"}, "label": "Site", "required": true,
                           "default": {"format": "text", "text": "DEFAULT-SITE"}}),
                    json!({"key": "note", "kind": {"type": "text", "maxLen": 20}, "label": "Note",
                           "required": false}),
                ])),
                "optional-only" => Some(optional_only()),
                "needs-note" => Some(extended(&[
                    json!({"key": "note", "kind": {"type": "text", "maxLen": 20}, "label": "Note",
                           "required": true}),
                ])),
                "pick" => Some(extended(&[
                    json!({"key": "grade", "kind": {"type": "choice", "options": ["A", "B"]},
                           "label": "Grade", "required": false}),
                ])),
                _ => None,
            }
        })
    }
    fn start_plan<'a>(
        &'a self,
        plan: &'a mut BatchPlan,
        _key: &'a str,
        mode: StartMode,
    ) -> BoxFuture<'a, Result<HostStart, BatchError>> {
        // The key is already the plan's own idempotency key; this host does not set it.
        Box::pin(async move {
            let initial = match mode {
                StartMode::Pending => BatchState::Pending,
                _ => BatchState::Running,
            };
            let started = self.store.start_batch(plan, initial).await?;
            if started.created {
                let host = CoreRunnerHost::new(&self.manager);
                host.prime(&started.id, plan);
                let setup = RunnerSetup::from_plan(started.id.clone(), plan, &self.config);
                let runner = Runner::new(
                    self.store.clone(),
                    host,
                    setup,
                    plan.chunks().to_vec(),
                    initial,
                )?;
                self.runners
                    .lock()
                    .await
                    .insert(started.id.to_string(), runner);
                self.created.fetch_add(1, Ordering::SeqCst);
            }
            if self.lose_reply.swap(false, Ordering::SeqCst) {
                return Err(BatchError::Store("reply lost".into()));
            }
            Ok(HostStart::new(started.id, started.created))
        })
    }
    fn progress<'a>(&'a self, id: &'a BatchId) -> BoxFuture<'a, Result<HostProgress, BatchError>> {
        Box::pin(async move {
            let mut map = self.runners.lock().await;
            let r = map.get_mut(id.as_str()).ok_or(BatchError::Unknown)?;
            for _ in 0..2000 {
                r.drive().await?;
                if r.is_finished() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok(HostProgress::new(r.state(), r.counts()))
        })
    }
    fn release<'a>(&'a self, id: &'a BatchId) -> BoxFuture<'a, Result<HostProgress, BatchError>> {
        Box::pin(async move {
            {
                let mut map = self.runners.lock().await;
                let r = map.get_mut(id.as_str()).ok_or(BatchError::Unknown)?;
                r.release().await?;
            }
            self.progress(id).await
        })
    }
}

/// The built-in asset tag on 40 mm stock without its wide barcode, as the batch tests use.
fn template() -> LabelDocument {
    let doc = reyin::templates::builtin::get("builtin:asset-tag").unwrap();
    let mut v = serde_json::to_value(&doc).unwrap();
    v["media"]["size"]["width"] = 40_000.into();
    let elements = v["elements"].as_array_mut().unwrap();
    elements.retain(|e| e["id"] != "asset-barcode");
    for e in elements {
        match e["id"].as_str().unwrap() {
            "asset-qr" => e["frame"]["x"] = 24000.into(),
            "owner-line" => {
                e["fit"] = "clip".into();
                e["frame"]["w"] = 20000.into();
            }
            "seq-no" => e["frame"]["w"] = 20000.into(),
            _ => {}
        }
    }
    serde_json::from_value(v).unwrap()
}

/// The tag template with more variables declared, each shown by a text element of its own.
fn extended(extra: &[Value]) -> LabelDocument {
    let mut v = serde_json::to_value(template()).unwrap();
    for (i, d) in extra.iter().enumerate() {
        v["variables"].as_array_mut().unwrap().push(d.clone());
        let key = d["key"].as_str().unwrap();
        v["elements"].as_array_mut().unwrap().push(json!({
            "type": "text", "id": format!("extra-{i}"),
            "frame": {"x": 2000, "y": 22000 + 3000 * i as i64, "w": 20000, "h": 2500},
            "text": format!("{{{{{key}}}}}"), "sizePt": 6, "weight": 400,
            "align": "left", "valign": "top", "fit": "clip"
        }));
    }
    serde_json::from_value(v).unwrap()
}

/// The tag template with `asset_id` optional too, so a request needs no key at all.
fn optional_only() -> LabelDocument {
    let mut v = serde_json::to_value(template()).unwrap();
    for d in v["variables"].as_array_mut().unwrap() {
        d["required"] = false.into();
    }
    serde_json::from_value(v).unwrap()
}

/// The same template with the owner variable declared Secret.
fn secret_template() -> LabelDocument {
    let mut v = serde_json::to_value(template()).unwrap();
    for d in v["variables"].as_array_mut().unwrap() {
        if d["key"] == "owner" {
            d["kind"] = json!({"type": "secret"});
        }
    }
    serde_json::from_value(v).unwrap()
}

struct Rig {
    host: Arc<Host>,
    port: BatchPrintPort,
    device: SimDevice,
    _dir: tempfile::TempDir,
}

async fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, PROFILE, "port");
    let address = reyin_model::transport::DeviceAddress {
        kind: reyin_model::transport::TransportKind::Sim,
        address: device.address(),
    };
    provider.add(device.clone());
    let manager = Manager::builder()
        .data_dir(Path::new(dir.path()))
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
        .build()
        .await
        .unwrap();
    let info = manager.add_manual(address, PROFILE).await.unwrap();
    let host = Arc::new(Host {
        store: CoreStore::new(&manager),
        manager,
        config: BatchConfig::default(),
        printer: info.id,
        runners: tokio::sync::Mutex::new(HashMap::new()),
        created: AtomicU32::new(0),
        lose_reply: AtomicBool::new(false),
    });
    let port = BatchPrintPort::new(host.clone());
    Rig {
        host,
        port,
        device,
        _dir: dir,
    }
}

fn row(owner: &str) -> Map<String, Value> {
    let Value::Object(m) = json!({"asset_id": "NB-2026-014", "owner": owner}) else {
        unreachable!()
    };
    m
}

fn request(rows: Vec<Map<String, Value>>, copies: u32) -> PrintRequest {
    PrintRequest::new(
        Alias::parse("tag").unwrap(),
        Alias::parse("dock").unwrap(),
        rows,
        copies,
    )
    .unwrap()
}

fn request_for(template: &str, rows: Vec<Map<String, Value>>) -> PrintRequest {
    PrintRequest::new(
        Alias::parse(template).unwrap(),
        Alias::parse("dock").unwrap(),
        rows,
        1,
    )
    .unwrap()
}

fn only(k: &str, v: Value) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(k.to_owned(), v);
    m
}

fn key(step: &str) -> BatchKey {
    BatchKey::parse(&format!("flow:run-1:{step}")).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_step_key_prints_once() {
    // Mutation checked: with the plan's idempotency key left unset in `build`, the second
    // start makes a second batch and this test fails (the printer prints twice).
    let r = rig().await;
    let k = key("print");
    let req = || request(vec![row("owner 1"), row("owner 2")], 1).pending(false);
    let first = r.port.start(req(), &k).await.unwrap();
    let second = r.port.start(req(), &k).await.unwrap();
    assert!(first.created);
    assert!(
        !second.created,
        "the repeat finds the batch of the first call"
    );
    assert_eq!(first.batch, second.batch);
    let done = r.port.status(&first).await.unwrap();
    assert!(done.state.is_final());
    assert_eq!(done.printed, 2);
    assert_eq!(r.host.created.load(Ordering::SeqCst), 1);
    assert_eq!(
        r.device.printed().len(),
        2,
        "two rows, one copy, printed once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_after_a_lost_reply_finds_the_batch_and_prints_once() {
    let r = rig().await;
    let k = key("print");
    let req = || request(vec![row("owner 1")], 1).pending(false);
    r.host.lose_reply.store(true, Ordering::SeqCst);
    let err = r.port.start(req(), &k).await.unwrap_err();
    assert!(
        err.is_transient(),
        "an unknown outcome is retried, not failed for good"
    );
    let again = r.port.start(req(), &k).await.unwrap();
    assert!(!again.created);
    r.port.status(&again).await.unwrap();
    assert_eq!(r.host.created.load(Ordering::SeqCst), 1);
    assert_eq!(r.device.printed().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_key_with_another_request_is_a_conflict() {
    let r = rig().await;
    let k = key("print");
    r.port
        .start(request(vec![row("owner 1")], 1), &k)
        .await
        .unwrap();
    let err = r
        .port
        .start(request(vec![row("owner 2")], 1), &k)
        .await
        .unwrap_err();
    assert_eq!(err, PrintError::KeyConflict);
    assert_eq!(r.host.created.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_starts_pending_and_prints_only_when_released() {
    let r = rig().await;
    let receipt = r
        .port
        .start(request(vec![row("owner 1")], 2), &key("print"))
        .await
        .unwrap();
    assert_eq!(receipt.labels, 2);
    let st = r.port.status(&receipt).await.unwrap();
    assert_eq!(st.state, reyin_flow::BatchState::Pending);
    assert_eq!(
        r.device.printed().len(),
        0,
        "nothing prints before the release"
    );
    let st = r.port.release(&receipt).await.unwrap();
    assert!(st.state.is_final());
    assert_eq!(r.device.printed().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_creates_nothing_and_counts_physical_labels() {
    let r = rig().await;
    let plan = r
        .port
        .plan(request(vec![row("a"), row("b"), row("c")], 2))
        .await
        .unwrap();
    assert_eq!((plan.rows, plan.labels), (3, 6));
    assert_eq!(plan.physical_labels, Some(6));
    assert_eq!(r.host.created.load(Ordering::SeqCst), 0);
    assert_eq!(r.device.printed().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_cannot_print_whole_creates_nothing() {
    let r = rig().await;
    let k = key("print");
    // A value that is a list, a row without a required variable, an unknown template, an
    // unknown printer, a key that is not a flow key.
    let mut nested = row("x");
    nested.insert("owner".into(), json!(["not", "a", "scalar"]));
    let mut missing = row("x");
    missing.remove("asset_id");
    let bad_tpl = PrintRequest::new(
        Alias::parse("nope").unwrap(),
        Alias::parse("dock").unwrap(),
        vec![row("x")],
        1,
    )
    .unwrap();
    let bad_printer = PrintRequest::new(
        Alias::parse("tag").unwrap(),
        Alias::parse("nope").unwrap(),
        vec![row("x")],
        1,
    )
    .unwrap();
    assert_eq!(
        r.port
            .start(request(vec![nested], 1), &k)
            .await
            .unwrap_err(),
        PrintError::Invalid
    );
    assert_eq!(
        r.port
            .start(request(vec![row("ok"), missing], 1), &k)
            .await
            .unwrap_err(),
        PrintError::Invalid,
        "one bad row refuses the whole request"
    );
    assert_eq!(
        r.port.start(bad_tpl, &k).await.unwrap_err(),
        PrintError::NotFound
    );
    assert_eq!(
        r.port.start(bad_printer, &k).await.unwrap_err(),
        PrintError::NotFound
    );
    let not_flow = BatchKey::parse("api:run-1:print").unwrap();
    assert_eq!(
        r.port
            .start(request(vec![row("x")], 1), &not_flow)
            .await
            .unwrap_err(),
        PrintError::Invalid
    );
    assert_eq!(r.host.created.load(Ordering::SeqCst), 0);
    assert_eq!(r.device.printed().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_over_long_value_refuses_the_request() {
    // A value longer than the variable allows refuses the whole request. (The template's own
    // bound also stops it; the data layer's untrusted flag is set anyway and is not what this
    // test proves.)
    let r = rig().await;
    let long = "x".repeat(2000);
    let err = r
        .port
        .start(request(vec![row(&long)], 1), &key("print"))
        .await
        .unwrap_err();
    assert_eq!(err, PrintError::Invalid);
    assert_eq!(r.host.created.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_value_never_goes_through_a_flow() {
    // Mutation checked: with the `contains_secrets` guard removed in `build`, the planner
    // lets the secret through and this test fails.
    let r = rig().await;
    let req = PrintRequest::new(
        Alias::parse("vault").unwrap(),
        Alias::parse("dock").unwrap(),
        vec![row("s3cret")],
        1,
    )
    .unwrap();
    assert!(r.port.start(req, &key("print")).await.is_err());
    assert_eq!(r.host.created.load(Ordering::SeqCst), 0);
    assert_eq!(r.device.printed().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_port_shows_no_value_in_debug_or_errors() {
    let r = rig().await;
    let req = request(vec![row(MARKER)], 1);
    let shown = format!("{:?} {:?}", r.port, req);
    assert!(!shown.contains(MARKER));
    let mut bad = row(MARKER);
    bad.remove("asset_id");
    let err = r
        .port
        .start(request(vec![bad], 1), &key("print"))
        .await
        .unwrap_err();
    assert!(!format!("{err} {err:?}").contains(MARKER));
    // The new refusals name neither the key nor its value.
    let mut extra = row(MARKER);
    extra.insert("stray_key".into(), json!(MARKER));
    let err = r
        .port
        .start(request(vec![extra], 1), &key("print"))
        .await
        .unwrap_err();
    assert_eq!(err, PrintError::UnknownVariable);
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains(MARKER) && !shown.contains("stray_key"));
}

/// Prints `rows` against `template` and returns how many labels came out.
async fn printed_by(r: &Rig, template: &str, rows: Vec<Map<String, Value>>, step: &str) -> usize {
    let before = r.device.printed().len();
    let req = request_for(template, rows).pending(false);
    let receipt = r.port.start(req, &key(step)).await.unwrap();
    let done = r.port.status(&receipt).await.unwrap();
    assert!(done.state.is_final());
    r.device.printed().len() - before
}

// Mutation checked: with the filter that keeps only mappable variables removed from
// `records_of` (every declared variable bound again), this test fails: the counter is
// `Unmappable` and the request is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_counter_variable_the_flow_does_not_feed_prints() {
    let r = rig().await;
    // The same row twice: the labels can differ only by the counter.
    let n = printed_by(&r, "rich", vec![row("a"), row("a")], "counter").await;
    assert_eq!(n, 2);
    let pages = r.device.printed();
    assert_ne!(pages[0].raster, pages[1].raster, "the counter advanced");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_qr_variable_with_a_default_prints_unfed() {
    let r = rig().await;
    assert_eq!(printed_by(&r, "rich", vec![row("a")], "qr").await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_optional_variable_left_out_prints() {
    let r = rig().await;
    // `owner` is optional and has a default in the element; `note` is optional.
    let only_id = only("asset_id", json!("NB-1"));
    assert_eq!(
        printed_by(&r, "rich", vec![only_id.clone()], "opt").await,
        1
    );
    assert_eq!(printed_by(&r, "tag", vec![only_id], "opt2").await, 1);
}

// Mutation checked: with the undeclared-key refusal removed from `records_of`, the key is
// ignored by `map`, the label prints without it and this test fails.
#[tokio::test(flavor = "multi_thread")]
async fn an_undeclared_key_refuses_the_request() {
    let r = rig().await;
    let mut bad = row("x");
    bad.insert("no_such_variable".into(), json!(MARKER));
    for call in ["plan", "start"] {
        let req = request(vec![row("ok"), bad.clone()], 1);
        let err = if call == "plan" {
            r.port.plan(req).await.map(|_| ()).unwrap_err()
        } else {
            r.port
                .start(req, &key("undeclared"))
                .await
                .map(|_| ())
                .unwrap_err()
        };
        assert_eq!(err, PrintError::UnknownVariable);
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains(MARKER) && !shown.contains("no_such_variable"));
    }
    assert_eq!(r.host.created.load(Ordering::SeqCst), 0);
    assert_eq!(r.device.printed().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_counter_or_qr_key_fed_by_the_flow_is_refused() {
    let r = rig().await;
    for (k, v) in [
        ("serial", json!("0001")),
        ("serial", json!(7)),
        ("site", json!("https://example.org")),
    ] {
        let mut m = row("x");
        m.insert(k.into(), v);
        assert_eq!(
            r.port
                .start(request_for("rich", vec![m]), &key("fed"))
                .await
                .unwrap_err(),
            PrintError::UnknownVariable,
            "{k}"
        );
    }
    assert_eq!(r.host.created.load(Ordering::SeqCst), 0);
    assert_eq!(r.device.printed().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_required_variable_left_out_fails_whole_and_creates_nothing() {
    let r = rig().await;
    // `note` is required without a default; one row leaves it out.
    let rows = vec![row("a"), row("b")];
    let mut with_note = row("a");
    with_note.insert("note".into(), json!("hello"));
    for rows in [rows, vec![with_note.clone(), row("b")]] {
        assert_eq!(
            r.port
                .start(request_for("needs-note", rows), &key("req"))
                .await
                .unwrap_err(),
            PrintError::Invalid
        );
    }
    // Fed `null` is the same as left out.
    let mut null_note = row("a");
    null_note.insert("note".into(), Value::Null);
    assert_eq!(
        r.port
            .start(request_for("needs-note", vec![null_note]), &key("req"))
            .await
            .unwrap_err(),
        PrintError::Invalid
    );
    assert_eq!(r.host.created.load(Ordering::SeqCst), 0);
    assert_eq!(r.device.printed().len(), 0);
    // Fed, it prints.
    assert_eq!(
        printed_by(&r, "needs-note", vec![with_note], "req-ok").await,
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_without_default_left_out_fails_whole() {
    let r = rig().await;
    assert_eq!(
        r.port
            .start(request_for("pick", vec![row("a")]), &key("choice"))
            .await
            .unwrap_err(),
        PrintError::Invalid
    );
    assert_eq!(r.host.created.load(Ordering::SeqCst), 0);
    let mut fed = row("a");
    fed.insert("grade".into(), json!("B"));
    assert_eq!(printed_by(&r, "pick", vec![fed], "choice-ok").await, 1);
}

// The probe: a request whose rows carry no key at all builds as far as the template's own
// rules go (the required `asset_id` is missing, so the planner refuses it as invalid, not
// the data layer as a malformed table); a template with nothing required prints.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_request_still_builds() {
    let r = rig().await;
    let empty = vec![Map::new()];
    assert_eq!(
        r.port
            .start(request_for("tag", empty.clone()), &key("empty"))
            .await
            .unwrap_err(),
        PrintError::Invalid
    );
    assert_eq!(r.host.created.load(Ordering::SeqCst), 0);
    // `rich` still needs `asset_id`, so use a template where nothing is required.
    assert_eq!(printed_by(&r, "optional-only", empty, "empty-ok").await, 1);
}
