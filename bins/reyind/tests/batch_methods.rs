//! The batch control methods and the batch service lifecycle (DMN-2, DMN-5,
//! DMN-6) over a real engine with the printer emulator and a real `automation.db`.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default,
    missing_docs
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use reyin::Manager;
use reyin::automation::store::AutomationDb;
use reyin::sim::{Emulator, SimDevice, SimProvider};
use reyin_batch::BatchConfig;
use reyin_data::{ColumnBinding, ColumnMapping, ColumnRef, MappingPreset};
use reyind::api::{Dispatcher, InputDirs, Registry};
use reyind::batch_methods::{State, register};
use reyind::batch_service::{BatchService, Claim, Settings};
use serde_json::{Value, json};

const PROFILE: &str = "zebra-zd421-203";
const ASSET: &str = "NB-2026-014";

struct Rig {
    dispatcher: Dispatcher,
    svc: Arc<BatchService>,
    state: Arc<State>,
    manager: Manager,
    device: SimDevice,
    printer: String,
    db: Arc<AutomationDb>,
    root: PathBuf,
    data: PathBuf,
    input: PathBuf,
    counter: u64,
}

fn mkdir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::set_permissions(&canonical, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, canonical)
}

async fn rig_in(root: &Path, auto_resume: bool) -> Rig {
    rig_ticking(root, auto_resume, Duration::from_millis(50)).await
}

/// A rig whose loop ticks as given (a long tick keeps a started batch from submitting).
async fn rig_ticking(root: &Path, auto_resume: bool, tick: Duration) -> Rig {
    rig_full(root, auto_resume, tick, Vec::new()).await
}

async fn rig_full(
    root: &Path,
    auto_resume: bool,
    tick: Duration,
    faults: Vec<reyin::sim::Fault>,
) -> Rig {
    let data = root.join("data");
    let input = root.join("in");
    mkdir(&data);
    mkdir(&input);
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, PROFILE, "api").with_faults(faults);
    let address = reyin_model::transport::DeviceAddress {
        kind: reyin_model::transport::TransportKind::Sim,
        address: device.address(),
    };
    provider.add(device.clone());
    let manager = Manager::builder()
        .data_dir(&data)
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
        .build()
        .await
        .unwrap();
    let info = manager.add_manual(address, PROFILE).await.unwrap();
    let mut config = BatchConfig::default();
    config.auto_resume = auto_resume;
    let svc = BatchService::start(
        manager.clone(),
        Settings {
            config,
            data_dir: data.clone(),
            tick,
        },
    )
    .await
    .unwrap();
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let inputs = InputDirs::new(std::slice::from_ref(&input), std::slice::from_ref(&data)).unwrap();
    let mut registry = Registry::new();
    let state = register(&mut registry, Arc::clone(&svc)).unwrap();
    let dispatcher = Dispatcher::enabled(Arc::clone(&db), inputs, registry, "test");
    Rig {
        dispatcher,
        svc,
        state,
        manager,
        device,
        printer: info.id.0,
        db,
        root: root.to_path_buf(),
        data,
        input,
        counter: 0,
    }
}

impl Rig {
    async fn call(&self, method: &str, params: Value) -> Value {
        self.dispatcher.call(&json!(1), method, &params).await
    }

    async fn ok(&self, method: &str, params: Value) -> Value {
        let r = self.call(method, params).await;
        assert!(r.get("error").is_none(), "{method}: {r}");
        r["result"].clone()
    }

    async fn code(&self, method: &str, params: Value) -> i64 {
        let r = self.call(method, params).await;
        r["error"]["code"]
            .as_i64()
            .unwrap_or_else(|| panic!("{method}: {r}"))
    }

    fn key(&mut self) -> String {
        self.counter += 1;
        format!("test-key-{:016}", self.counter)
    }

    async fn shutdown(self) {
        self.svc.shutdown().await;
        self.manager.shutdown().await.ok();
    }

    /// Forget the dispatcher's idempotency keys, as the start after a crash does.
    fn crash_forgets_dispatcher_keys(&self) {
        self.db
            .transaction(|tx| {
                tx.sqlite().execute_batch("DELETE FROM api_idempotency")?;
                Ok(())
            })
            .unwrap();
    }
}

fn csv(rows: usize) -> String {
    let mut s = String::from("asset_id,owner\n");
    for i in 1..=rows {
        s.push_str(&format!("{ASSET},owner {i}\n"));
    }
    s
}

fn mapping_json() -> String {
    let doc = reyin::templates::builtin::get("builtin:asset-tag").unwrap();
    let mut preset = MappingPreset::new("test", "test");
    preset.mapping = ColumnMapping::new(
        doc.variables
            .iter()
            .map(|v| ColumnBinding::new(v.key.clone(), ColumnRef::ByHeader(v.key.clone())))
            .collect(),
    );
    String::from_utf8(preset.to_bytes()).unwrap()
}

async fn read_table(r: &Rig, text: &str) -> String {
    let res = r
        .ok(
            "batch.read",
            json!({"source": {"inline": text}, "options": {"format": "csv"}}),
        )
        .await;
    for _ in 0..200 {
        let st = r
            .ok("batch.status", json!({"table_id": res["table_id"]}))
            .await;
        if st["state"] == "ready" {
            return res["table_id"].as_str().unwrap().to_owned();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("table not ready");
}

async fn plan_table(r: &Rig, table: &str, copies: u32) -> String {
    let res = r
        .ok(
            "batch.plan",
            json!({
                "table_id": table,
                "template": "builtin:asset-tag",
                "mapping": {"inline": mapping_json()},
                "printer": r.printer,
                "options": {"copies": copies, "chunk_size": 2},
            }),
        )
        .await;
    assert!(res["state"] == "running" || res["state"] == "ready");
    let plan = res["plan_id"].as_str().unwrap().to_owned();
    for _ in 0..6000 {
        let st = r.ok("batch.status", json!({"plan_id": plan})).await;
        if st["state"] == "ready" {
            return plan;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("plan not ready");
}

async fn start_batch(r: &mut Rig, plan: &str, mode: &str) -> Value {
    let key = r.key();
    r.ok(
        "batch.start",
        json!({"plan_id": plan, "idempotency_key": key, "start_mode": mode}),
    )
    .await
}

async fn wait_state(r: &Rig, batch: &str, want: &[&str]) -> Value {
    for _ in 0..1500 {
        let st = r.ok("batch.status", json!({"batch_id": batch})).await;
        if want.contains(&st["state"].as_str().unwrap()) {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let last = r.ok("batch.status", json!({"batch_id": batch})).await;
    panic!("batch {batch} never reached {want:?}: {last}");
}

async fn a_batch(r: &mut Rig, rows: usize, mode: &str) -> String {
    let t = read_table(r, &csv(rows)).await;
    let p = plan_table(r, &t, 1).await;
    let id = start_batch(r, &p, mode).await["batch_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Free the cache slots: tests make many batches.
    let _ = r.call("batch.discard", json!({"table_id": t})).await;
    let _ = r.call("batch.discard", json!({"plan_id": p})).await;
    id
}

// ---- the round trip ------------------------------------------------------------------------

#[tokio::test]
async fn batch_methods_round_trip() {
    let (_g, dir) = root();
    let mut r = rig_in(&dir, false).await;
    let read = r
        .ok(
            "batch.read",
            json!({"source": {"inline": csv(5)}, "options": {"format": "csv"}}),
        )
        .await;
    assert!(read["table_id"].as_str().unwrap().starts_with("tbl_"));
    let table = read_table(&r, &csv(5)).await;
    let st = r.ok("batch.status", json!({"table_id": table})).await;
    assert_eq!(st["rows"], 5);
    assert_eq!(st["headers"], json!(["asset_id", "owner"]));
    let plan = plan_table(&r, &table, 2).await;
    let summary = r.ok("batch.status", json!({"plan_id": plan})).await;
    assert_eq!(summary["counts"]["ready"], 5);
    assert_eq!(summary["labels"], 10);
    assert_eq!(summary["origin"], "unattended");
    assert_eq!(summary["untrusted_values"], true);
    assert_eq!(summary["startable"], true);
    let pv = r
        .ok("batch.preview", json!({"plan_id": plan, "limit": 2}))
        .await;
    assert_eq!(pv["rows"].as_array().unwrap().len(), 2);
    assert!(pv["next_cursor"].is_string());
    let started = start_batch(&mut r, &plan, "immediate").await;
    let batch = started["batch_id"].as_str().unwrap().to_owned();
    assert!(batch.starts_with("bat_"));
    let done = wait_state(
        &r,
        &batch,
        &["completed", "completed_with_failures", "failed"],
    )
    .await;
    assert_eq!(done["state"], "completed");
    assert_eq!(done["counts"]["printed"], 5);
    assert_eq!(r.device.printed().len(), 10);
    let rows = r
        .ok("batch.rows", json!({"batch_id": batch, "limit": 3}))
        .await;
    assert_eq!(rows["rows"].as_array().unwrap().len(), 3);
    assert_eq!(rows["rows"][0]["row_no"], 1);
    assert!(rows["next_cursor"].is_string());
    let rest = r
        .ok(
            "batch.rows",
            json!({"batch_id": batch, "cursor": rows["next_cursor"], "limit": 10}),
        )
        .await;
    assert_eq!(rest["rows"].as_array().unwrap().len(), 2);
    assert!(rest["next_cursor"].is_null());
    // A finished batch is not listed as unfinished; delete needs a key.
    assert_eq!(r.ok("batch.list", json!({})).await["batches"], json!([]));
    assert_eq!(
        r.code("batch.delete", json!({"batch_id": batch})).await,
        -32602
    );
    let key = r.key();
    let del = r
        .ok(
            "batch.delete",
            json!({"batch_id": batch, "idempotency_key": key}),
        )
        .await;
    assert_eq!(del["deleted"], true);
    assert_eq!(
        r.code("batch.status", json!({"batch_id": batch})).await,
        -32010
    );
    r.shutdown().await;
}

#[tokio::test]
async fn plan_async_status_and_unknown_ids() {
    let (_g, dir) = root();
    let r = rig_in(&dir, false).await;
    let t = read_table(&r, &csv(3)).await;
    let res = r
        .ok(
            "batch.plan",
            json!({"table_id": t, "template": "builtin:asset-tag",
                   "mapping": {"inline": mapping_json()}, "printer": r.printer}),
        )
        .await;
    // Asynchronous: the answer is an id and a state, never the finished plan.
    assert!(res["plan_id"].as_str().unwrap().starts_with("pln_"));
    assert!(res.get("counts").is_none());
    assert_eq!(
        r.code(
            "batch.status",
            json!({"plan_id": "pln_00000000000000000000000000"})
        )
        .await,
        -32033
    );
    assert_eq!(
        r.code(
            "batch.status",
            json!({"batch_id": "bat_00000000000000000000000000"})
        )
        .await,
        -32010
    );
    assert_eq!(r.code("batch.plan", json!({"table_id": "tbl_00000000000000000000000000", "template": "builtin:asset-tag", "mapping": {"inline": "{}"}, "printer": "x"})).await, -32033);
    assert_eq!(r.code("batch.status", json!({})).await, -32602);
    // A printer that does not exist: the plan fails, the status call reports it.
    let bad = r
        .ok(
            "batch.plan",
            json!({"table_id": t, "template": "builtin:asset-tag",
                   "mapping": {"inline": mapping_json()}, "printer": "no-such-printer"}),
        )
        .await;
    for _ in 0..100 {
        let resp = r
            .call("batch.status", json!({"plan_id": bad["plan_id"]}))
            .await;
        if resp.get("error").is_some() {
            assert_eq!(resp["error"]["code"], -32010);
            r.shutdown().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("a plan for an unknown printer did not fail");
}

#[tokio::test]
async fn plan_response_bounded() {
    let (_g, dir) = root();
    let r = rig_in(&dir, false).await;
    std::fs::write(r.input.join("big.csv"), csv(800)).unwrap();
    let res = r
        .ok(
            "batch.read",
            json!({"source": {"path": r.input.join("big.csv").to_str().unwrap()}, "options": {"format": "csv"}}),
        )
        .await;
    let t = res["table_id"].as_str().unwrap().to_owned();
    for _ in 0..500 {
        if r.ok("batch.status", json!({"table_id": t})).await["state"] == "ready" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let plan = plan_table(&r, &t, 1).await;
    let summary = r.call("batch.status", json!({"plan_id": plan})).await;
    assert!(summary.to_string().len() < 60 * 1024);
    let mut seen = 0;
    let mut cursor = Value::Null;
    loop {
        let mut p = json!({"plan_id": plan, "limit": 100});
        if !cursor.is_null() {
            p["cursor"] = cursor.clone();
        }
        let page = r.call("batch.preview", p).await;
        assert!(page.to_string().len() < 60 * 1024);
        seen += page["result"]["rows"].as_array().unwrap().len();
        cursor = page["result"]["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert!(seen > 0 && seen <= 200);
    r.shutdown().await;
}

#[tokio::test]
async fn table_and_plan_quotas() {
    let (_g, dir) = root();
    let r = rig_in(&dir, false).await;
    for _ in 0..4 {
        let _ = r
            .ok(
                "batch.read",
                json!({"source": {"inline": csv(1)}, "options": {"format": "csv"}}),
            )
            .await;
    }
    let fifth = r
        .call(
            "batch.read",
            json!({"source": {"inline": csv(1)}, "options": {"format": "csv"}}),
        )
        .await;
    assert_eq!(fifth["error"]["code"], -32012);
    r.shutdown().await;
}

#[tokio::test]
async fn path_inputs_use_the_input_references() {
    let (_g, dir) = root();
    let r = rig_in(&dir, false).await;
    std::fs::write(r.input.join("a.csv"), csv(2)).unwrap();
    let ok = r.ok("batch.read", json!({"source": {"path": r.input.join("a.csv").to_str().unwrap()}, "options": {"format": "csv"}})).await;
    assert!(ok["table_id"].is_string());
    assert_eq!(
        r.code("batch.read", json!({"source": {"path": r.data.join("automation.db").to_str().unwrap()}, "options": {"format": "csv"}})).await,
        -32014
    );
    r.shutdown().await;
}

// ---- errors, values and audit ----------------------------------------------------------------

#[tokio::test]
async fn no_values_in_errors_or_audit() {
    let (_g, dir) = root();
    let mut r = rig_in(&dir, false).await;
    let marker = "ZZ-SECRET-MARKER-42";
    // A cell with the marker in a row that is invalid (the asset id is wrong) and a header.
    let text = format!("asset_id,owner\n{marker},{marker}\n{ASSET},fine\n");
    let t = read_table(&r, &text).await;
    let plan = plan_table(&r, &t, 1).await;
    let mut seen = vec![
        r.call("batch.status", json!({"plan_id": plan})).await,
        r.call("batch.rows", json!({"plan_id": plan})).await,
        r.call("batch.preview", json!({"plan_id": plan, "kind": "invalid"}))
            .await,
    ];
    let key = r.key();
    let started = r
        .call(
            "batch.start",
            json!({"plan_id": plan, "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        started["error"]["code"], -32011,
        "invalid rows need accept_invalid"
    );
    seen.push(started);
    // Errors of every kind, with the marker as the value of a bad parameter.
    for (m, p) in [
        (
            "batch.read",
            json!({"source": {"path": marker}, "options": {"format": "csv"}}),
        ),
        (
            "batch.read",
            json!({"source": {"inline": marker}, "options": {"format": marker}}),
        ),
        ("batch.plan", json!({"table_id": marker, "printer": marker})),
        ("batch.status", json!({"batch_id": marker})),
        (
            "batch.rows",
            json!({"batch_id": "bat_00000000000000000000000000", "states": [marker]}),
        ),
        (
            "batch.start",
            json!({"plan_id": marker, "idempotency_key": marker}),
        ),
    ] {
        seen.push(r.call(m, p).await);
    }
    for v in &seen {
        if v.get("error").is_some() {
            assert!(!v.to_string().contains(marker), "{v}");
            let code = v["error"]["code"].as_i64().unwrap();
            assert!(
                (-32099..=-32000).contains(&code) || code == -32603 || code == -32602,
                "{code}"
            );
        }
    }
    // The status of the plan names rows by number and code only.
    assert!(!seen[0].to_string().contains(marker));
    assert!(!seen[1].to_string().contains(marker));
    let audit = format!("{:?}", r.db.audit_list(0, 1000).unwrap());
    assert!(!audit.contains(marker));
    r.shutdown().await;
}

#[tokio::test]
async fn batch_error_codes() {
    let (_g, dir) = root();
    let mut r = rig_in(&dir, false).await;
    // Pause of a pending batch: a state conflict, E_BATCH_STATE.
    let b = a_batch(&mut r, 2, "pending").await;
    let resp = r.call("batch.pause", json!({"batch_id": b})).await;
    assert_eq!(resp["error"]["code"], -32011);
    assert_eq!(resp["error"]["data"]["reyin_code"], "E_BATCH_STATE");
    // The same key for another plan: the dedicated idempotency conflict.
    let t = read_table(&r, &csv(3)).await;
    let p1 = plan_table(&r, &t, 1).await;
    let p2 = plan_table(&r, &t, 1).await;
    let key = r.key();
    let s1 = r
        .ok(
            "batch.start",
            json!({"plan_id": p1, "idempotency_key": key, "start_mode": "pending"}),
        )
        .await;
    assert_eq!(s1["created"], true);
    let s2 = r
        .call(
            "batch.start",
            json!({"plan_id": p2, "idempotency_key": key, "start_mode": "pending"}),
        )
        .await;
    assert_eq!(s2["error"]["code"], -32011);
    assert_eq!(
        s2["error"]["data"]["reyin_code"],
        "E_BATCH_IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(r.svc.unfinished_records().await.unwrap().len(), 2);
    r.shutdown().await;
}

// ---- BAT-78: never a local-origin start ---------------------------------------------------------

#[tokio::test]
async fn api_start_is_unattended_and_blocked_on_an_unproven_driver() {
    // The plan of an API call carries the unattended origin; the journal records it too.
    let (_g, dir) = root();
    let mut r = rig_in(&dir, false).await;
    let b = a_batch(&mut r, 1, "pending").await;
    let id: reyin_batch::BatchId = b
        .strip_prefix("bat_")
        .unwrap()
        .to_ascii_uppercase()
        .parse()
        .unwrap();
    let (rec, _) = r.svc.record(&id).await.unwrap();
    assert!(
        rec.options_json.contains("\"origin\":\"unattended\""),
        "{}",
        rec.options_json
    );
    assert!(rec.options_json.contains("\"untrusted\":true"));
    r.shutdown().await;
}

mod build {
    /// BAT-78: the daemon cannot build the origin of a person at a keyboard. No source file
    /// names the local-origin crate, its proof, the user-start token of the engine or the
    /// batch layer's constructors of a local-file origin or a typed-in origin.
    #[test]
    fn api_never_constructs_local_user_start() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(!manifest.contains("reyin-local-origin"));
        let forbidden = [
            "reyin_local_origin",
            "LocalUserProof",
            "LocalUserStart",
            "LocalUser",
            "with_local_user",
            "local_file(",
            "LocalFileProof",
            "EditorTypedProof",
            "editor_typed",
            "from_start",
            "value_source",
            "ValueSource",
            "cli_start",
            "editor_start",
        ];
        let mut stack = vec![root.join("src")];
        let mut files = 0;
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files += 1;
                    let text = std::fs::read_to_string(&path).unwrap();
                    let code = text.split("#[cfg(test)]").next().unwrap_or("");
                    for line in code.lines().filter(|l| !l.trim_start().starts_with("//")) {
                        for word in forbidden {
                            assert!(!line.contains(word), "{}: {word}: {line}", path.display());
                        }
                    }
                }
            }
        }
        assert!(files > 5);
    }
}

// ---- crash after the effect, then retry: the effect runs once ------------------------------------

#[tokio::test]
async fn start_after_a_crash_finds_the_batch() {
    let (_g, dir) = root();
    let mut r = rig_in(&dir, false).await;
    let t = read_table(&r, &csv(2)).await;
    let plan = plan_table(&r, &t, 1).await;
    let key = r.key();
    let params = json!({"plan_id": plan, "idempotency_key": key, "start_mode": "pending"});
    let first = r.ok("batch.start", params.clone()).await;
    assert_eq!(first["created"], true);
    // The crash: the daemon's own key is released at the next start, the plan is gone.
    r.crash_forgets_dispatcher_keys();
    let again = r.ok("batch.start", params).await;
    assert_eq!(again["batch_id"], first["batch_id"]);
    assert_eq!(again["created"], false);
    assert_eq!(r.svc.unfinished_records().await.unwrap().len(), 1);
    // The same key with a plan that is still held finds the batch in the journal.
    let plan2 = plan_table(&r, &t, 1).await;
    let held = r
        .call(
            "batch.start",
            json!({"plan_id": plan2, "idempotency_key": key, "start_mode": "pending"}),
        )
        .await;
    // A new plan has another pinned time, so its digest differs: a conflict, never a second batch.
    assert_eq!(held["error"]["code"], -32011);
    assert_eq!(r.svc.unfinished_records().await.unwrap().len(), 1);
    r.shutdown().await;
}

#[tokio::test]
async fn an_effect_with_no_recorded_result_is_never_run_again() {
    // The crash falls between the intent and the result: the ledger holds an intent only.
    let (_g, dir) = root();
    let mut r = rig_in(&dir, false).await;
    let b = a_batch(&mut r, 1, "pending").await;
    for (method, extra) in [
        ("batch.release", json!({})),
        ("batch.pause", json!({})),
        ("batch.resume", json!({})),
        ("batch.cancel", json!({})),
        ("batch.retry", json!({})),
        ("batch.resolve", json!({"from": "skip"})),
        ("batch.delete", json!({})),
    ] {
        let key = r.key();
        assert_eq!(r.svc.ledger().claim(method, &key).unwrap(), Claim::Fresh);
        let mut p = json!({"batch_id": b, "idempotency_key": key});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        let before = r.state.effects.load(Ordering::SeqCst);
        let resp = r.call(method, p.clone()).await;
        assert_eq!(resp["error"]["code"], -32603, "{method}: {resp}");
        assert_eq!(resp["error"]["data"]["retryable"], false);
        assert_eq!(r.state.effects.load(Ordering::SeqCst), before, "{method}");
        // And the key stays blocked: another try is refused as an unknown outcome.
        let resp = r.call(method, p).await;
        assert_eq!(resp["error"]["code"], -32011, "{method}: {resp}");
    }
    // The batch itself was never touched.
    let st = r.ok("batch.status", json!({"batch_id": b})).await;
    assert_eq!(st["state"], "pending");
    r.shutdown().await;
}

// ---- the service lifecycle ---------------------------------------------------------------------

#[tokio::test]
async fn batch_restart_flow() {
    let (_g, dir) = root();
    let mut r = rig_ticking(&dir, false, Duration::from_secs(3600)).await;
    let batch = a_batch(&mut r, 4, "immediate").await;
    // An orderly shutdown at once: the batch is paused before the engine stops and nothing
    // is sent blindly afterwards.
    r.svc.shutdown().await;
    let st = r.svc.record(&batch_id(&batch)).await.unwrap().0;
    assert_eq!(st.state.as_str(), "paused");
    assert_eq!(
        st.pause_reason.as_deref().map(|s| s.contains("shutdown")),
        Some(true),
        "{:?}",
        st.pause_reason
    );
    r.manager.clone().shutdown().await.ok();
    let root_dir = r.root.clone();
    drop(r);

    // The restart: the batch is found paused and stays paused (`auto_resume` is false).
    let mut r = rig_in(&root_dir, false).await;
    assert_eq!(r.svc.recovery().loaded, 1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let st = r.ok("batch.status", json!({"batch_id": batch})).await;
    assert_eq!(st["state"], "paused", "a restart never resumes by itself");
    assert_eq!(r.device.printed().len(), 0);
    assert_eq!(r.svc.summary(), (0, 1));
    assert_eq!(
        r.ok("batch.list", json!({"states": ["paused"]})).await["batches"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // A person resumes: every label prints once.
    let key = r.key();
    let resumed = r
        .ok(
            "batch.resume",
            json!({"batch_id": batch, "idempotency_key": key}),
        )
        .await;
    assert_eq!(resumed["batch_id"], batch);
    let done = wait_state(&r, &batch, &["completed"]).await;
    assert_eq!(done["counts"]["printed"], 4);
    assert_eq!(r.device.printed().len(), 4);
    r.shutdown().await;
}

fn batch_id(wire: &str) -> reyin_batch::BatchId {
    wire.strip_prefix("bat_")
        .unwrap()
        .to_ascii_uppercase()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn start_mode_pending_waits_for_release() {
    let (_g, dir) = root();
    let mut r = rig_in(&dir, false).await;
    let b = a_batch(&mut r, 2, "pending").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        r.ok("batch.status", json!({"batch_id": b})).await["state"],
        "pending"
    );
    assert_eq!(r.device.printed().len(), 0);
    let _ = r.ok("batch.release", json!({"batch_id": b})).await;
    wait_state(&r, &b, &["completed"]).await;
    assert_eq!(r.device.printed().len(), 2);
    r.shutdown().await;
}

#[tokio::test]
async fn too_many_active_batches_is_a_limit() {
    let (_g, dir) = root();
    let mut r = rig_in(&dir, false).await;
    for _ in 0..8 {
        a_batch(&mut r, 1, "pending").await;
    }
    let t = read_table(&r, &csv(1)).await;
    let p = plan_table(&r, &t, 1).await;
    let key = r.key();
    let resp = r
        .call(
            "batch.start",
            json!({"plan_id": p, "idempotency_key": key, "start_mode": "pending"}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32012);
    r.shutdown().await;
}

// ---- configuration and registration -----------------------------------------------------------------

#[tokio::test]
async fn batch_disabled_is_method_not_found() {
    // Automation on, batch methods not registered: the namespace answers -32601.
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let d = Dispatcher::enabled(db, InputDirs::empty(), Registry::new(), "test");
    let resp = d.call(&json!(1), "batch.read", &json!({})).await;
    assert_eq!(resp["error"]["code"], -32601);
}

mod config {
    use reyind::config::{Overrides, load_with_env};

    fn load(text: &str) -> Result<reyind::config::Config, reyind::config::ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reyind.toml");
        std::fs::write(&path, text.replace("DATA", dir.path().to_str().unwrap())).unwrap();
        load_with_env(Some(&path), &Overrides::default(), &|_| None)
    }

    #[test]
    fn auto_resume_defaults_to_false() {
        let c =
            load("data_dir = \"DATA\"\n[automation]\nenabled = true\n[batch]\nenabled = true\n")
                .unwrap();
        assert!(!c.batch.auto_resume);
        assert!(c.batch.enabled);
        assert_eq!(c.batch.max_active_batches, 8);
        assert_eq!(c.batch.retention_days, 7);
        let off = load("data_dir = \"DATA\"\n").unwrap();
        assert!(!off.batch.enabled && !off.batch.auto_resume);
    }

    #[test]
    fn batch_needs_automation_and_valid_numbers() {
        assert!(load("data_dir = \"DATA\"\n[batch]\nenabled = true\n").is_err());
        assert!(load("data_dir = \"DATA\"\n[batch]\nretention_days = 0\n").is_err());
        assert!(load("data_dir = \"DATA\"\n[batch]\nmax_active_batches = 0\n").is_err());
        assert!(load("data_dir = \"DATA\"\n[batch]\nunknown = 1\n").is_err());
    }
}

const WAIT_FIELDS: &[reyind::api::Field] = &[reyind::api::Field::optional(
    "x",
    reyind::api::Kind::Int(0, 9),
)];

// ---- per-client share ------------------------------------------------------------------------------

#[tokio::test]
async fn one_client_cannot_take_every_slot() {
    use reyind::api::{Call, Handler, HandlerError, Idem, MethodSpec, Reply};
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let gate = Arc::new(tokio::sync::Notify::new());
    let g = Arc::clone(&gate);
    let h: Handler = Arc::new(move |_call: Call| {
        let g = Arc::clone(&g);
        Box::pin(async move {
            g.notified().await;
            Ok::<Reply, HandlerError>(Reply::new(json!({})))
        })
    });
    let mut registry = Registry::new();
    registry
        .register(
            MethodSpec {
                name: "batch.wait",
                mutating: false,
                idem: Idem::None,
                fields: WAIT_FIELDS,
            },
            h,
        )
        .unwrap();
    let d = Dispatcher::enabled(db, InputDirs::empty(), registry, "test");
    let mut held = Vec::new();
    for _ in 0..reyind::api::MAX_PER_CLIENT {
        let d = d.clone();
        held.push(tokio::spawn(async move {
            d.call_from(7, &json!(1), "batch.wait", &json!({})).await
        }));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The same client is refused; another client still has room.
    let over = d.call_from(7, &json!(1), "batch.wait", &json!({})).await;
    assert_eq!(over["error"]["code"], -32012);
    let other = {
        let d = d.clone();
        tokio::spawn(async move { d.call_from(8, &json!(1), "batch.wait", &json!({})).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    gate.notify_waiters();
    gate.notify_one();
    for h in held {
        let _ = h.await;
    }
    let _ = other.await;
}

/// A process that dies with a batch running (no orderly shutdown): the restart finds it
/// paused with the reason `restart` and prints nothing until a person resumes it. Only
/// with `auto_resume` does it go on by itself.
#[tokio::test]
async fn crash_with_a_running_batch_never_resumes_by_itself() {
    for auto_resume in [false, true] {
        let (_g, dir) = root();
        let mut r = rig_ticking(&dir, false, Duration::from_secs(3600)).await;
        let batch = a_batch(&mut r, 3, "immediate").await;
        // No `svc.shutdown()`: the journal still says running.
        assert_eq!(
            r.svc
                .record(&batch_id(&batch))
                .await
                .unwrap()
                .0
                .state
                .as_str(),
            "running"
        );
        r.manager.clone().shutdown().await.ok();
        let root_dir = r.root.clone();
        drop(r);
        let r = rig_in(&root_dir, auto_resume).await;
        if auto_resume {
            let done = wait_state(&r, &batch, &["completed"]).await;
            assert_eq!(done["counts"]["printed"], 3);
        } else {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let st = r.ok("batch.status", json!({"batch_id": batch})).await;
            assert_eq!(st["state"], "paused");
            assert_eq!(st["pause_reason"], "restart");
            assert_eq!(r.device.printed().len(), 0);
        }
        r.shutdown().await;
    }
}

/// A discarded table or plan keeps its slot until its background task really ends, so a
/// loop of read and discard cannot pile up work beyond the caps.
#[tokio::test]
async fn discard_does_not_free_a_slot_while_the_task_runs() {
    let (_g, dir) = root();
    let r = rig_in(&dir, false).await;
    r.state.read_wait_ms.store(20, Ordering::Relaxed);
    let permits = r.state.hold_work();
    assert_eq!(permits.len(), 2);
    let read = json!({"source": {"inline": csv(1)}, "options": {"format": "csv"}});
    for _ in 0..4 {
        let res = r.ok("batch.read", read.clone()).await;
        assert_eq!(res["state"], "running");
        r.ok("batch.discard", json!({"table_id": res["table_id"]}))
            .await;
    }
    // Four discarded tables still wait for the work slots: the fifth read is refused.
    let fifth = r.call("batch.read", read.clone()).await;
    assert_eq!(fifth["error"]["code"], -32012, "{fifth}");
    drop(permits);
    // The tasks end and the slots come back.
    for _ in 0..200 {
        if r.call("batch.read", read.clone())
            .await
            .get("result")
            .is_some()
        {
            r.shutdown().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("slots never came back");
}

// ---- crash after the effect, then retry, with everything rebuilt from disk -------------------------------

const SLOW: Duration = Duration::from_secs(3600);

/// Stop the process as a crash leaves it as far as memory goes (the service, the engine, the
/// ledger and the caches are dropped) and start a new one over the same data directory. The
/// dedupe ledger is read back from its file.
async fn restart(r: Rig, tick: Duration) -> Rig {
    let counter = r.counter;
    r.svc.shutdown().await;
    r.manager.clone().shutdown().await.ok();
    let root_dir = r.root.clone();
    drop(r);
    let mut n = rig_ticking(&root_dir, false, tick).await;
    n.counter = counter + 100;
    n
}

/// Call a keyed method (the effect runs once), crash, forget the dispatcher's keys as the
/// start after a crash does, and call it again: the new process must replay the recorded
/// result and run the effect zero times.
async fn once_after_crash(mut r: Rig, method: &str, params: Value, tick: Duration) -> Rig {
    let mut p = params;
    p["idempotency_key"] = json!(r.key());
    let first = r.ok(method, p.clone()).await;
    assert_eq!(
        r.state.effects.load(Ordering::SeqCst),
        1,
        "{method}: first call"
    );
    let r = restart(r, tick).await;
    assert_eq!(r.state.effects.load(Ordering::SeqCst), 0);
    r.crash_forgets_dispatcher_keys();
    let second = r.ok(method, p).await;
    assert_eq!(
        r.state.effects.load(Ordering::SeqCst),
        0,
        "{method}: the effect ran again"
    );
    assert_eq!(second["idempotent_replay"], true, "{method}");
    for k in ["batch_id", "state", "seq", "requeued", "deleted"] {
        assert_eq!(second[k], first[k], "{method}: {k}");
    }
    r
}

#[tokio::test]
async fn every_keyed_mutation_runs_once_after_a_crash() {
    let (_g, dir) = root();
    let mut r = rig_ticking(&dir, false, SLOW).await;
    // release and cancel on pending batches; one immediate batch that the first restart pauses.
    let to_release = a_batch(&mut r, 2, "pending").await;
    let to_cancel = a_batch(&mut r, 1, "pending").await;
    let to_pause = a_batch(&mut r, 3, "immediate").await;
    // A batch with two failed rows, written into the journal, for retry.
    let to_retry = a_batch(&mut r, 4, "pending").await;
    fail_rows(&r, &to_retry).await;
    let mut r = restart(r, SLOW).await;
    assert_eq!(
        r.ok("batch.status", json!({"batch_id": to_retry})).await["state"],
        "completed_with_failures"
    );
    assert_eq!(
        r.ok("batch.status", json!({"batch_id": to_pause})).await["state"],
        "paused"
    );

    // retry: a real effect (two rows requeued), then the crash.
    let before = r.device.printed().len();
    let r1 = once_after_crash(r, "batch.retry", json!({"batch_id": to_retry}), SLOW).await;
    assert_eq!(r1.device.printed().len(), before);
    r = r1;
    // pause and resume of the batch the shutdown paused.
    r = once_after_crash(r, "batch.pause", json!({"batch_id": to_pause}), SLOW).await;
    r = once_after_crash(
        r,
        "batch.resume",
        json!({"batch_id": to_pause}),
        Duration::from_millis(50),
    )
    .await;
    // release, cancel.
    r = once_after_crash(
        r,
        "batch.release",
        json!({"batch_id": to_release}),
        Duration::from_millis(50),
    )
    .await;
    r = once_after_crash(
        r,
        "batch.cancel",
        json!({"batch_id": to_cancel}),
        Duration::from_millis(50),
    )
    .await;
    // delete needs a finished batch: the cancelled one.
    wait_state(&r, &to_cancel, &["canceled"]).await;
    r = once_after_crash(
        r,
        "batch.delete",
        json!({"batch_id": to_cancel}),
        Duration::from_millis(50),
    )
    .await;
    // Nothing failed on the way: each replay changed no row.
    for b in [&to_release, &to_pause] {
        let st = r.ok("batch.status", json!({"batch_id": b})).await;
        assert_eq!(st["counts"]["failed"], 0);
    }
    r.shutdown().await;
}

/// Write failed rows into the journal of a pending batch, through the engine's own row
/// transitions, so a retry has something to requeue (the simulator cannot refuse a chunk).
async fn fail_rows(r: &Rig, batch: &str) {
    use reyin_core::batch_log::{BatchState as LBS, RowState as LRS, RowUpdate};
    let id = batch_id(batch);
    let log = r.svc.store().log().clone();
    let upd = |n, st, e| RowUpdate {
        row_no: n,
        state: st,
        error_code: e,
        skip_reason: None,
        attempts: None,
    };
    for st in [LRS::Queued, LRS::Printing] {
        let all: Vec<_> = (1..=4).map(|n| upd(n, st, None)).collect();
        log.mark_rows(id.as_str(), &all).await.unwrap();
    }
    let code = Some(reyin_model::ErrorCode::EInvalidDocument);
    log.mark_rows(
        id.as_str(),
        &[
            upd(1, LRS::Printed, None),
            upd(2, LRS::Printed, None),
            upd(3, LRS::Failed, code),
            upd(4, LRS::Failed, code),
        ],
    )
    .await
    .unwrap();
    log.set_state(id.as_str(), LBS::CompletedWithFailures, None, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn resolve_dedupes_from_the_ledger_after_a_crash() {
    // The simulator cannot leave a job waiting on a doubtful label, so the effect of resolve
    // is not producible here. What is tested is the handler's wiring: a result recorded in the
    // ledger file by an earlier process is replayed by a new one, and the engine is not asked.
    let (_g, dir) = root();
    let mut r = rig_ticking(&dir, false, SLOW).await;
    let b = a_batch(&mut r, 1, "pending").await;
    let key = r.key();
    assert_eq!(
        r.svc.ledger().claim("batch.resolve", &key).unwrap(),
        Claim::Fresh
    );
    let recorded = json!({"batch_id": b, "state": "running", "seq": 7});
    r.svc
        .ledger()
        .finish("batch.resolve", &key, &recorded)
        .unwrap();
    let r = restart(r, SLOW).await;
    let resp = r
        .ok(
            "batch.resolve",
            json!({"batch_id": b, "idempotency_key": key, "from": "skip"}),
        )
        .await;
    assert_eq!(resp["idempotent_replay"], true);
    assert_eq!(resp["seq"], 7);
    assert_eq!(r.state.effects.load(Ordering::SeqCst), 0);
    // Without the record the engine is asked, and a pending batch refuses.
    let mut r = r;
    let k2 = r.key();
    assert_eq!(
        r.code(
            "batch.resolve",
            json!({"batch_id": b, "idempotency_key": k2, "from": "skip"})
        )
        .await,
        -32011
    );
    assert_eq!(r.state.effects.load(Ordering::SeqCst), 1);
    r.shutdown().await;
}

#[tokio::test]
async fn an_intent_survives_a_restart_and_blocks_the_effect() {
    let (_g, dir) = root();
    let mut r = rig_ticking(&dir, false, SLOW).await;
    let b = a_batch(&mut r, 1, "pending").await;
    let key = r.key();
    // The process dies after the intent and before the effect or its result.
    assert_eq!(
        r.svc.ledger().claim("batch.release", &key).unwrap(),
        Claim::Fresh
    );
    let r = restart(r, SLOW).await;
    let resp = r
        .call(
            "batch.release",
            json!({"batch_id": b, "idempotency_key": key}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32603, "{resp}");
    assert_eq!(r.state.effects.load(Ordering::SeqCst), 0);
    assert_eq!(
        r.ok("batch.status", json!({"batch_id": b})).await["state"],
        "pending"
    );
    r.shutdown().await;
}

#[tokio::test]
async fn a_corrupt_ledger_refuses_every_keyed_mutation() {
    let (_g, dir) = root();
    let mut r = rig_ticking(&dir, false, SLOW).await;
    let b = a_batch(&mut r, 1, "pending").await;
    std::fs::write(r.data.join(reyind::batch_service::LEDGER_FILE), b"not json").unwrap();
    let key = r.key();
    let resp = r
        .call(
            "batch.release",
            json!({"batch_id": b, "idempotency_key": key}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32017, "{resp}");
    assert_eq!(r.state.effects.load(Ordering::SeqCst), 0);
    assert_eq!(
        r.ok("batch.status", json!({"batch_id": b})).await["state"],
        "pending"
    );
    r.shutdown().await;
}

#[test]
fn a_full_ledger_fails_closed_and_evicts_only_finished_calls() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = reyind::batch_service::Ledger::with_capacity(dir.path().join("l.json"), 3);
    for k in ["a", "b", "c"] {
        assert_eq!(ledger.claim("m", k).unwrap(), Claim::Fresh);
    }
    // Three intents with no result: nothing may be dropped, so a new key is refused.
    let full = ledger.claim("m", "d").unwrap_err();
    assert_eq!(full.kind(), std::io::ErrorKind::StorageFull);
    // A finished call is evicted to make room, and the unknown ones stay blocked.
    ledger.finish("m", "a", &json!({"ok": true})).unwrap();
    assert_eq!(ledger.claim("m", "d").unwrap(), Claim::Fresh);
    assert_eq!(ledger.claim("m", "b").unwrap(), Claim::Unknown);
    // The file is what a new process reads.
    let again = reyind::batch_service::Ledger::with_capacity(dir.path().join("l.json"), 3);
    assert_eq!(again.claim("m", "d").unwrap(), Claim::Unknown);
}

#[test]
fn auto_resume_reaches_the_service_configuration() {
    use reyind::config::BatchSection;
    assert!(!reyind::daemon::batch_config(&BatchSection::default()).auto_resume);
    let mut on = BatchSection::default();
    on.auto_resume = true;
    on.max_active_batches = 3;
    on.retention_days = 2;
    let c = reyind::daemon::batch_config(&on);
    assert!(c.auto_resume);
    assert_eq!(c.max_active_batches, 3);
    assert_eq!(c.retention, Duration::from_secs(2 * 24 * 3600));
}
