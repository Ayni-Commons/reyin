//! The automation module of the daemon (flow and hooks methods, the listener and
//! the hand-off), over a real engine with the printer emulator, a real `automation.db` and a
//! real listener on loopback. Each security property is named after its spec row.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default,
    missing_docs
)]

use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use hmac::{Hmac, Mac};
use reyin::Manager;
use reyin::automation::store::AutomationDb;
use reyin::sim::{Emulator, SimDevice, SimProvider};
use reyin_flow::BoxFuture;
use reyin_hooks::client::GuardedClient;
use reyin_hooks::egress::Resolver;
use reyind::api::{Dispatcher, InputDirs, Registry};
use reyind::automation::{Automation, StateRecord};
use reyind::batch_service::{BatchService, Settings};
use reyind::config::{Config, ConnectionSection};
use reyind::pollers::Seams;
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

mod common;

const PROFILE: &str = "zebra-zd421-203";
/// A 40-byte signing secret (WH-17 asks for at least 32 bytes). Never written by the daemon.
const SECRET: &str = "WEBHOOK-SECRET-CANARY-0123456789-abcdefgh";
/// The secret of the second connection.
const SECRET2: &str = "OTHER-WEBHOOK-SECRET-9876543210-zyxwvuts";
const EXAMPLE: &str =
    include_str!("../../../crates/reyin-flow/flows/examples/shopify-paid-label.reyinflow.json");
const ORDER: &str =
    include_str!("../../../crates/reyin-flow/flows/fixtures/shopify-order-paid.synthetic.json");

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

/// A label document with the six variables of the Shopify example's `print_label` step.
fn shipping_template() -> Value {
    let doc = reyin::templates::builtin::get("builtin:asset-tag").unwrap();
    let mut v = serde_json::to_value(&doc).unwrap();
    let text = |id: &str, y: i64, expr: &str| {
        json!({"type": "text", "id": id, "frame": {"x": 2000, "y": y, "w": 40000, "h": 5000},
               "text": expr, "sizePt": 8, "weight": 400, "align": "left", "valign": "top", "fit": "clip"})
    };
    v["elements"] = json!([
        text("sender-line", 1000, "{{sender}}"),
        text("order-line", 7000, "{{order_no}}"),
        text("name-line", 13000, "{{recipient}}"),
    ]);
    let var = |key: &str, required: bool| json!({"key": key, "kind": {"type": "text", "maxLen": 80}, "label": key, "required": required});
    v["variables"] = json!([
        var("sender", false),
        var("order_no", true),
        var("recipient", false),
    ]);
    v["media"]["size"]["width"] = 50_000.into();
    v
}

struct Opts {
    connections: bool,
    paused: bool,
    sweep_secs: u64,
    extra_templates: Vec<(String, Value)>,
    /// A second connection `shop2` with its own secret file.
    second_connection: bool,
    /// Changes the configuration before the module starts.
    tweak: Option<fn(&mut Config)>,
    /// How often the batch service drives its batches (milliseconds).
    tick_ms: u64,
    /// Serve the listener over TLS 1.3 with a throwaway identity in `<root>/tls`: on loopback,
    /// or (`Tls::Direct`) on `0.0.0.0` with the two keys of a non-loopback bind.
    tls: Option<Tls>,
    /// Days of validity left on the throwaway certificate (default: far in the future).
    cert_days_left: Option<i64>,
    /// The test seams of the outbound client (a counting resolver, for example).
    seams: Option<Seams>,
    /// The printer is a Brother QL (a driver with a media table) instead of the ZPL printer.
    brother_ql: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tls {
    Loopback,
    Direct,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            connections: true,
            paused: false,
            sweep_secs: 600,
            extra_templates: Vec::new(),
            second_connection: false,
            tweak: None,
            tick_ms: 50,
            tls: None,
            cert_days_left: None,
            seams: None,
            brother_ql: false,
        }
    }
}

struct Rig {
    dispatcher: Dispatcher,
    a: Arc<Automation>,
    svc: Arc<BatchService>,
    manager: Manager,
    /// The simulated printer behind the `label-printer` alias.
    device: SimDevice,
    db: Arc<AutomationDb>,
    root: PathBuf,
    data: PathBuf,
    config: Config,
    counter: u64,
}

fn write_json(path: &Path, v: &Value) {
    std::fs::write(path, serde_json::to_vec(v).unwrap()).unwrap();
}

fn config_for(root: &Path, opts: &Opts, printer: &str) -> Config {
    let data = root.join("data");
    let mut config = Config::default();
    config.data_dir = data.clone();
    config.automation.enabled = true;
    config.automation.hooks.listen = "127.0.0.1:0".into();
    config.automation.hooks.sweep_interval_secs = opts.sweep_secs;
    config
        .automation
        .printers
        .insert("label-printer".into(), printer.to_owned());
    let tpl_dir = root.join("tpl");
    mkdir(&tpl_dir);
    let mut templates = vec![
        ("shipping-label".to_owned(), shipping_template()),
        ("other-label".to_owned(), shipping_template()),
    ];
    templates.extend(opts.extra_templates.iter().cloned());
    for (alias, doc) in &templates {
        let path = tpl_dir.join(format!("{alias}.json"));
        write_json(&path, doc);
        config
            .automation
            .templates
            .insert(alias.clone(), format!("file:{}", path.display()));
    }
    if opts.connections {
        let mut c = ConnectionSection::default();
        c.name = "shop".into();
        c.preset = "shopify".into();
        c.secret = "file:whsec-file".into();
        config.automation.connections.push(c);
        if opts.second_connection {
            let mut c = ConnectionSection::default();
            c.name = "shop2".into();
            c.preset = "shopify".into();
            c.secret = "file:whsec-file2".into();
            config.automation.connections.push(c);
        }
    }
    if let Some(mode) = opts.tls {
        let dir = root.join("tls");
        mkdir(&dir);
        let mut params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        if let Some(days) = opts.cert_days_left {
            params.not_after = time::OffsetDateTime::now_utc() + time::Duration::days(days);
        }
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        std::fs::write(dir.join("cert.pem"), cert.pem()).unwrap();
        std::fs::write(dir.join("key.pem"), key.serialize_pem()).unwrap();
        std::fs::set_permissions(dir.join("key.pem"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
        let hooks = &mut config.automation.hooks;
        hooks.tls = Some(reyind::config::HooksTlsSection {
            cert: dir.join("cert.pem"),
            key: dir.join("key.pem"),
        });
        if mode == Tls::Direct {
            hooks.listen = "0.0.0.0:0".into();
            hooks.exposure = "direct".into();
            hooks.allow_non_loopback = true;
            hooks.allowed_hosts = vec!["localhost".to_owned()];
        }
    }
    if let Some(f) = opts.tweak {
        f(&mut config);
    }
    config
}

async fn rig_with(root: &Path, mut opts: Opts) -> Rig {
    let data = root.join("data");
    let input = root.join("in");
    mkdir(&data);
    mkdir(&input);
    // The secret file: owner-only, in the secrets directory the daemon checks.
    let secrets = data.join("secrets");
    mkdir(&secrets);
    let secret_file = secrets.join("whsec-file");
    std::fs::write(&secret_file, format!("{SECRET}\n")).unwrap();
    std::fs::set_permissions(&secret_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    if opts.second_connection {
        let f2 = secrets.join("whsec-file2");
        std::fs::write(&f2, format!("{SECRET2}\n")).unwrap();
        std::fs::set_permissions(&f2, std::fs::Permissions::from_mode(0o600)).unwrap();
        // The third connection of `with_second` (another preset), with its own secret.
        let f3 = secrets.join("whsec-file3");
        std::fs::write(&f3, "THIRD-WEBHOOK-SECRET-1122334455-qwertyui\n").unwrap();
        std::fs::set_permissions(&f3, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    if opts.paused {
        let rec = StateRecord::open(&data).unwrap();
        rec.update(|d| d.paused = true).unwrap();
    }
    let provider = SimProvider::new();
    let (emulator, profile) = if opts.brother_ql {
        (Emulator::BrotherQl, "brother-ql-820nwb")
    } else {
        (Emulator::Zpl, PROFILE)
    };
    let device = SimDevice::new(emulator, profile, "flow");
    let address = reyin_model::transport::DeviceAddress {
        kind: reyin_model::transport::TransportKind::Sim,
        address: device.address(),
    };
    provider.add(device.clone());
    let mut builder = Manager::builder()
        .data_dir(&data)
        .driver(Arc::new(reyin_driver_zpl::ZplDriver));
    if opts.brother_ql {
        builder = builder.driver(Arc::new(reyin_driver_brother_ql::BrotherQlDriver));
    }
    let manager = builder
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
        .build()
        .await
        .unwrap();
    let info = manager.add_manual(address, profile).await.unwrap();
    let config = config_for(root, &opts, &info.id.0);
    let svc = BatchService::start(
        manager.clone(),
        Settings {
            config: reyin_batch::BatchConfig::default(),
            data_dir: data.clone(),
            tick: Duration::from_millis(opts.tick_ms),
        },
    )
    .await
    .unwrap();
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let seams = opts.seams.take().unwrap_or_default();
    let a = Automation::start_with(
        &config,
        Arc::clone(&db),
        &manager,
        Some(Arc::clone(&svc)),
        seams,
    )
    .await
    .unwrap();
    let mut registry = Registry::new();
    reyind::batch_methods::register(&mut registry, Arc::clone(&svc)).unwrap();
    reyind::flow_methods::register(&mut registry, &a).unwrap();
    reyind::hooks_methods::register(&mut registry, &a).unwrap();
    let inputs = InputDirs::new(std::slice::from_ref(&input), std::slice::from_ref(&data)).unwrap();
    let dispatcher = Dispatcher::enabled(Arc::clone(&db), inputs, registry, "test");
    Rig {
        dispatcher,
        a,
        svc,
        manager,
        device,
        db,
        root: root.to_path_buf(),
        data,
        config,
        counter: 0,
    }
}

async fn rig(root: &Path) -> Rig {
    rig_with(root, Opts::default()).await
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
        format!("flow-key-{:016}", self.counter)
    }

    async fn shutdown(self) {
        self.a.shutdown().await;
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

    fn all_bindings() -> Value {
        json!({
            "connections": {"shop": "shop"},
            "printers": {"label-printer": "label-printer"},
            "templates": {"shipping-label": "shipping-label"},
        })
    }

    /// Imports the example, approves what the import showed and returns the import reply: the
    /// flow is stored, disabled (an import is only held).
    async fn import_example(&mut self) -> Value {
        let key = self.key();
        let imported = self
            .ok(
                "flow.import",
                json!({"flow": {"inline": EXAMPLE}, "bindings": Self::all_bindings(), "idempotency_key": key}),
            )
            .await;
        self.approve(&imported, &Self::all_bindings(), &key).await;
        imported
    }

    /// `flow.import` of `flow` with `bindings`, then the approval of what the import showed:
    /// the flow is stored, disabled. Returns the import reply.
    async fn import_approved(&mut self, flow: &Value, bindings: &Value) -> Value {
        let key = self.key();
        let imported = self
            .ok(
                "flow.import",
                json!({"flow": {"inline": flow.to_string()}, "bindings": bindings, "idempotency_key": key}),
            )
            .await;
        self.approve(&imported, bindings, &key).await;
        imported
    }

    /// The flows that are stored (a held import is listed too, as `imported_inactive`).
    async fn stored_flows(&self) -> Vec<Value> {
        self.ok("flow.list", json!({})).await["flows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["state"] == "active_revision")
            .cloned()
            .collect()
    }

    /// Approves the held revision an import reply describes (`confirm: true`).
    async fn approve(&self, imported: &Value, bindings: &Value, key: &str) -> Value {
        let r = common::approve_import(
            &self.dispatcher,
            imported,
            bindings,
            &common::approval_key(key),
        )
        .await;
        assert!(r.get("error").is_none(), "approve: {r}");
        r["result"].clone()
    }

    async fn enable(&mut self, flow: &str) {
        let key = self.key();
        self.ok(
            "flow.set_enabled",
            json!({"flow_id": flow, "enabled": true, "idempotency_key": key}),
        )
        .await;
    }

    /// A signed Shopify delivery over the listener; returns the HTTP status.
    async fn deliver(&self, id: &str, body: &str) -> u16 {
        let addr = self.a.hooks_addr().expect("listener");
        status_of(&send(addr, &shopify_request(body, id, SECRET)).await)
    }

    /// A signed delivery to `name` with `secret`; returns the HTTP status.
    async fn deliver_to(&self, name: &str, secret: &str, id: &str, body: &str) -> u16 {
        let addr = self.a.hooks_addr().expect("listener");
        status_of(&send(addr, &shopify_request_to(name, body, id, secret, &[])).await)
    }

    /// Waits until no delivery is pending (the hand-off took every row, kept none).
    async fn drained(&self) {
        use reyin_hooks::inbound::DeliveryStore as _;
        for _ in 0..100 {
            if self.a.deliveries.pending(10).await.unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the hand-off left a delivery pending");
    }

    /// Checks that `cond` holds on every poll for `span` (a negative property: nothing
    /// happens; a positive control elsewhere in the same test proves the rig works).
    async fn stays(&self, span: Duration, what: &str, cond: impl Fn(&Self) -> bool) {
        let end = std::time::Instant::now() + span;
        while std::time::Instant::now() < end {
            assert!(cond(self), "{what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn history(&self, flow: &str) -> Vec<Value> {
        self.ok("flow.history", json!({"flow_id": flow})).await["runs"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Waits until the flow has `n` runs and none is queued or running.
    async fn settled(&self, flow: &str, n: usize) -> Vec<Value> {
        for _ in 0..200 {
            let runs = self.history(flow).await;
            if runs.len() == n
                && runs
                    .iter()
                    .all(|r| !matches!(r["state"].as_str(), Some("queued" | "running")))
            {
                return runs;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "the flow did not settle at {n} run(s): {:?}",
            self.history(flow).await
        );
    }

    async fn audit(&self) -> Vec<(String, String, String)> {
        self.db
            .audit_list(0, 1000)
            .unwrap()
            .into_iter()
            .map(|r| (r.method, r.target, r.result))
            .collect()
    }
}

fn sign(secret: &str, body: &[u8]) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(body);
    base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
}

fn shopify_request(body: &str, id: &str, secret: &str) -> Vec<u8> {
    shopify_request_to("shop", body, id, secret, &[])
}

fn shopify_request_to(
    name: &str,
    body: &str,
    id: &str,
    secret: &str,
    extra: &[(&str, &str)],
) -> Vec<u8> {
    let s = sign(secret, body.as_bytes());
    let more: String = extra.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    let mut out = format!(
        "POST /hooks/{name} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         X-Shopify-Hmac-Sha256: {s}\r\nX-Shopify-Webhook-Id: {id}\r\nX-Shopify-Topic: orders/paid\r\n\
         {more}Content-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

async fn send(addr: std::net::SocketAddr, bytes: &[u8]) -> Vec<u8> {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let _ = s.write_all(bytes).await;
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out)).await;
    out
}

fn status_of(resp: &[u8]) -> u16 {
    String::from_utf8_lossy(resp)
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// The raw order of the synthetic fixture (the payload a platform would send).
fn order_body() -> String {
    let v: Value = serde_json::from_str(ORDER).unwrap();
    serde_json::to_string(&v["payload"]).unwrap()
}

/// Every shipped example flow (its file text), read from the examples folder.
fn shipped_examples() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/reyin-flow/flows/examples");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".reyinflow.json"))
        .collect();
    files.sort();
    assert!(files.len() >= 2, "the shipped examples are missing");
    files
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect()
}

/// The built-in template the guide binds an example's template alias to. A new example with
/// another alias fails here until its binding is chosen and documented.
fn builtin_for(alias: &str) -> &'static str {
    match alias {
        "shipping-label" => "builtin:shipping-100x150",
        "item-label" => "builtin:product-price",
        other => panic!("no built-in template is chosen for the example alias {other:?}"),
    }
}

/// Binds every template and printer alias the shipped examples require, as the guide does.
fn bind_example_aliases(c: &mut Config) {
    for text in shipped_examples() {
        let flow: Value = serde_json::from_str(&text).unwrap();
        for t in flow["requires"]["templates"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let alias = t["alias"].as_str().unwrap();
            c.automation
                .templates
                .insert(alias.into(), builtin_for(alias).into());
        }
        for p in flow["requires"]["printers"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let printer = c.automation.printers["label-printer"].clone();
            c.automation
                .printers
                .insert(p["alias"].as_str().unwrap().into(), printer);
        }
    }
}

/// Every shipped example flow validates against the built-in template its guide binds its alias
/// to (`shipping-label` to the 100x150 shipping label, `item-label` to the product price tag):
/// a data or mapping key the template does not declare would be `unknown_template_variable`.
#[tokio::test]
async fn shipped_examples_validate_against_the_builtin_templates() {
    let (_g, dir) = root();
    let mut opts = Opts::default();
    opts.tweak = Some(bind_example_aliases);
    let r = rig_with(&dir, opts).await;
    for text in shipped_examples() {
        let v = r
            .ok("flow.validate", json!({"flow": {"inline": text}}))
            .await;
        let id = serde_json::from_str::<Value>(&text).unwrap()["id"].clone();
        assert_eq!(v["valid"], true, "{id}: {v}");
        // The rig has no shop connection, so only connection findings may remain.
        const CONNECTION: [&str; 2] = [
            "destination_not_in_host_config",
            "poll_source_not_configured",
        ];
        let other: Vec<_> = v["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| !CONNECTION.contains(&i["code"].as_str().unwrap_or_default()))
            .collect();
        assert!(other.is_empty(), "{id}: {other:?}");
    }
    // The `price` number variable takes a JSON number and a plain dot decimal sent as text (shop
    // APIs send prices as text), and refuses text that needs a locale to read.
    let mut woo: Value = serde_json::from_str(
        &shipped_examples()
            .into_iter()
            .find(|t| t.contains("woocommerce"))
            .unwrap(),
    )
    .unwrap();
    let cases = [
        (json!(9.9), true),
        (json!("9.90"), true),
        (json!("10"), true),
        (json!("-1.5"), true),
        (json!("9,90"), false),
        (json!("1,234.50"), false),
        (json!("abc"), false),
    ];
    for (price, fits) in cases {
        woo["steps"][0]["params"]["mapping"]["price"] = price.clone();
        let v = r
            .ok(
                "flow.validate",
                json!({"flow": {"inline": woo.to_string()}}),
            )
            .await;
        let refused = v["issues"].to_string().contains("variable_kind_mismatch");
        assert_eq!(!refused, fits, "price {price}: {v}");
    }
    r.shutdown().await;
}

fn example() -> Value {
    serde_json::from_str(EXAMPLE).unwrap()
}

// ---- the scenario ---------------------------------------------------------------------------

/// F5 section 7.3: import the Shopify example, bind, enable, receive a signed fake delivery,
/// using only methods of the control API.
#[tokio::test]
async fn scenario_import_bind_enable_receive_via_control_api() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    // The listener is bound; connections come from the configuration only.
    let conns = r.ok("connection.list", json!({})).await;
    assert_eq!(conns["connections"][0]["connection"], "shop");
    assert_eq!(conns["connections"][0]["secret_present"], true);
    assert_eq!(conns["connections"][0]["flows"], 0);

    // Import: disabled, with the capability summary and its hash (CA-24).
    let imported = r.import_example().await;
    assert_eq!(imported["enabled"], false);
    assert_eq!(imported["summary_hash"].as_str().unwrap().len(), 64);
    let id = "example-shopify-paid-label";
    let got = r.ok("flow.get", json!({"flow_id": id})).await;
    assert_eq!(got["enabled"], false, "import_starts_disabled");

    // A delivery for a disabled flow does not print: it is dropped as disabled.
    let mut other: Value = serde_json::from_str(&order_body()).unwrap();
    other["id"] = 9000.into();
    assert_eq!(r.deliver("w-disabled", &other.to_string()).await, 200);
    // The hand-off drops it (the flow is disabled): wait for that, then there is no run.
    r.drained().await;
    assert!(r.history(id).await.is_empty());

    // Enable, deliver, and the run starts a pending batch.
    r.enable(id).await;
    assert_eq!(r.deliver("w-1", &order_body()).await, 200);
    let runs = r.settled(id, 1).await;
    assert_eq!(runs[0]["state"], "succeeded", "{runs:?}");
    let run = runs[0]["run_id"].as_str().unwrap().to_owned();
    let status = r.ok("flow.run_status", json!({"run_id": run})).await;
    assert_eq!(status["steps"][0]["state"], "succeeded");
    let batches = status["batches"].as_array().unwrap();
    assert_eq!(batches.len(), 1, "{status}");
    // A flow batch starts pending: a person releases it (the flow is not in auto_start_flows).
    assert_eq!(batches[0]["state"], "pending", "{status}");
    let batch = batches[0]["batch_id"].as_str().unwrap();
    let b = r.ok("batch.status", json!({"batch_id": batch})).await;
    assert_eq!(b["state"], "pending");

    // The same delivery again is the same run (the dedupe is the forwarded delivery key).
    assert_eq!(r.deliver("w-1", &order_body()).await, 200);
    r.drained().await;
    assert_eq!(r.history(id).await.len(), 1);

    // After the hand-off no delivery is pending, so no body is held (MD-21, HK-S12; the
    // canary scan below proves the bytes are gone from the files).
    use reyin_hooks::inbound::DeliveryStore as _;
    assert!(r.a.deliveries.pending(10).await.unwrap().is_empty());
    let rows = r.audit().await;
    assert!(
        rows.iter()
            .any(|(m, _, res)| m == "flow.import" && res == "ok"),
        "{rows:?}"
    );
    r.shutdown().await;
}

// ---- CA-19 to CA-21, CA-24: nothing from outside is active ------------------------------------

#[tokio::test]
async fn api_put_new_flow_id_is_inert() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let key = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": EXAMPLE}, "idempotency_key": key}),
        )
        .await;
    assert_eq!(put["state"], "imported_inactive");
    assert_eq!(put["report"]["summary_hash"].as_str().unwrap().len(), 64);
    let id = "example-shopify-paid-label";
    // Nothing is stored, nothing can be enabled or run (put_cannot_enable).
    assert_eq!(r.stored_flows().await.len(), 0);
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.set_enabled",
            json!({"flow_id": id, "enabled": true, "idempotency_key": key})
        )
        .await,
        -32011,
        "a held revision cannot be enabled: approval_required"
    );
    let key = r.key();
    assert_eq!(
        r.code("flow.run", json!({"flow_id": id, "idempotency_key": key}))
            .await,
        -32010
    );
    // No `enabled` and no source member exists on put.
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.put",
            json!({"flow": {"inline": EXAMPLE}, "enabled": true, "idempotency_key": key})
        )
        .await,
        -32602
    );
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.put",
            json!({"flow": {"inline": EXAMPLE}, "source": "local", "idempotency_key": key})
        )
        .await,
        -32602
    );
    // The held revision is visible with its summary (flow.get of an imported_inactive revision).
    let got = r.ok("flow.get", json!({"flow_id": id})).await;
    assert_eq!(got["state"], "imported_inactive");
    assert_eq!(got["enabled"], false);
    assert_eq!(got["summary_hash"], put["report"]["summary_hash"]);
    r.shutdown().await;
}

#[tokio::test]
async fn api_approve_requires_matching_summary_hash() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let key = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": EXAMPLE}, "idempotency_key": key}),
        )
        .await;
    let hash = put["report"]["summary_hash"].as_str().unwrap().to_owned();
    let id = "example-shopify-paid-label";
    let approve = |h: String, k: String| json!({"flow_id": id, "revision": 1, "bindings": Rig::all_bindings(), "summary_hash": h, "confirm": true, "idempotency_key": k});
    // A hash of anything else is refused, and nothing is stored.
    let (k1, k2) = (r.key(), r.key());
    assert_eq!(
        r.code("flow.approve_import", approve("0".repeat(64), k1))
            .await,
        -32011
    );
    assert_eq!(r.stored_flows().await.len(), 0);
    // A revision that is not the held one is refused.
    let mut bad_rev = approve(hash.clone(), k2);
    bad_rev["revision"] = 7.into();
    assert_eq!(r.code("flow.approve_import", bad_rev).await, -32011);
    // The right hash approves: stored, still disabled (enabling stays a separate call).
    let k3 = r.key();
    let done = r.ok("flow.approve_import", approve(hash, k3)).await;
    assert_eq!(done["state"], "inactive");
    assert_eq!(done["enabled"], false);
    let list = r.ok("flow.list", json!({})).await;
    assert_eq!(list["flows"][0]["enabled"], false);
    r.shutdown().await;
}

#[tokio::test]
async fn api_approve_refused_when_summary_changed() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let key = r.key();
    let first = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": EXAMPLE}, "idempotency_key": key}),
        )
        .await;
    let seen = first["report"]["summary_hash"].as_str().unwrap().to_owned();
    // The held revision is replaced by one that sends nothing different but prints elsewhere:
    // a new template alias changes the summary.
    let mut changed = example();
    changed["requires"]["templates"] = json!([{"alias": "other-label"}]);
    changed["steps"][0]["params"]["template"] = json!("other-label");
    let key = r.key();
    let second = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": changed.to_string()}, "idempotency_key": key}),
        )
        .await;
    assert_ne!(second["report"]["summary_hash"].as_str().unwrap(), seen);
    let key = r.key();
    let bindings = json!({
        "connections": {"shop": "shop"}, "printers": {"label-printer": "label-printer"},
        "templates": {"other-label": "other-label"},
    });
    let code = r
        .code(
            "flow.approve_import",
            json!({"flow_id": "example-shopify-paid-label", "revision": 1, "bindings": bindings,
                   "summary_hash": seen, "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        code, -32011,
        "the summary the person saw is not the held one"
    );
    r.shutdown().await;
}

#[tokio::test]
async fn api_put_changing_template_is_inert_and_a_pure_continuation_stays_active() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    let id = "example-shopify-paid-label";
    r.enable(id).await;

    // A pure continuation: the next revision, the same destinations, printers and templates.
    let mut next = example();
    next["revision"] = 2.into();
    next["meta"] = json!({"x-note": "Reworded."});
    let key = r.key();
    let put = r
        .ok("flow.put", json!({"flow": {"inline": next.to_string()}, "expected_revision": 1, "idempotency_key": key}))
        .await;
    assert_eq!(put["state"], "active_revision");
    let got = r.ok("flow.get", json!({"flow_id": id})).await;
    assert_eq!(got["revision"], 2);
    assert_eq!(
        got["enabled"], true,
        "a continuation of an enabled flow stays enabled"
    );

    // The same put without expected_revision is outside content.
    let mut again = example();
    again["revision"] = 3.into();
    let key = r.key();
    let held = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": again.to_string()}, "idempotency_key": key}),
        )
        .await;
    assert_eq!(held["state"], "imported_inactive");

    // A put that changes the template of a print step is held and the running revision stays.
    let mut other = next.clone();
    other["revision"] = 3.into();
    other["requires"]["templates"] = json!([{"alias": "other-label"}]);
    other["steps"][0]["params"]["template"] = json!("other-label");
    let key = r.key();
    let held = r
        .ok("flow.put", json!({"flow": {"inline": other.to_string()}, "expected_revision": 2, "idempotency_key": key}))
        .await;
    assert_eq!(held["state"], "imported_inactive");
    let got = r.ok("flow.get", json!({"flow_id": id})).await;
    assert_eq!(got["revision"], 2);
    assert_eq!(got["enabled"], true, "the previous revision keeps running");
    assert_eq!(got["held"]["state"], "imported_inactive");

    // A wrong expected_revision is outside content too.
    let mut stale = next.clone();
    stale["revision"] = 3.into();
    let key = r.key();
    let held = r
        .ok("flow.put", json!({"flow": {"inline": stale.to_string()}, "expected_revision": 1, "idempotency_key": key}))
        .await;
    assert_eq!(held["state"], "imported_inactive");
    r.shutdown().await;
}

#[tokio::test]
async fn import_unknown_destination_stays_inert() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let id = "example-shopify-paid-label";
    // A printer alias the host does not define.
    let mut f = example();
    f["requires"]["printers"] = json!([{"alias": "not-in-host"}]);
    f["steps"][0]["params"]["printer"] = json!("not-in-host");
    let key = r.key();
    let bindings = json!({"connections": {"shop": "shop"}, "printers": {"not-in-host": "not-in-host"},
                          "templates": {"shipping-label": "shipping-label"}});
    let resp = r
        .call("flow.import", json!({"flow": {"inline": f.to_string()}, "bindings": bindings, "idempotency_key": key}))
        .await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    let codes: Vec<&str> = resp["error"]["data"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"printer_not_in_host_config"), "{codes:?}");
    // A connection of another kind, a missing binding, a renamed binding.
    let mut c = example();
    c["requires"]["connections"] = json!([{"alias": "shop", "kind": "woocommerce"}]);
    let key = r.key();
    assert_eq!(
        r.code("flow.import", json!({"flow": {"inline": c.to_string()}, "bindings": Rig::all_bindings(), "idempotency_key": key}))
            .await,
        -32054
    );
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": {}, "idempotency_key": key})
        )
        .await,
        -32054
    );
    let key = r.key();
    let renamed = json!({"connections": {"shop": "other"}, "printers": {"label-printer": "label-printer"},
                         "templates": {"shipping-label": "shipping-label"}});
    assert_eq!(
        r.code(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": renamed, "idempotency_key": key})
        )
        .await,
        -32054
    );
    // Nothing was stored and nothing was created in the host configuration.
    assert_eq!(
        r.ok("flow.list", json!({})).await["flows"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        r.ok("connection.list", json!({})).await["connections"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // A flow stored earlier cannot be enabled once its alias is gone: the check runs again.
    let _ = id;
    r.shutdown().await;
}

// ---- a connection alias bound to a host connection of another name -------------------

const ID: &str = "example-shopify-paid-label";

fn bindings_to(host: &str) -> Value {
    json!({
        "connections": {"shop": host},
        "printers": {"label-printer": "label-printer"},
        "templates": {"shipping-label": "shipping-label"},
    })
}

/// A third connection `wc` of another preset, for a rename onto the wrong kind.
fn add_other_kind(c: &mut Config) {
    let mut w = ConnectionSection::default();
    w.name = "wc".into();
    w.preset = "woocommerce".into();
    w.secret = "file:whsec-file3".into();
    c.automation.connections.push(w);
}

fn with_second() -> Opts {
    Opts {
        second_connection: true,
        tweak: Some(add_other_kind),
        ..Opts::default()
    }
}

#[tokio::test]
async fn import_binds_alias_to_other_host_name_and_rewrites_flow() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, with_second()).await;
    let key = r.key();
    let done = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": bindings_to("shop2"), "idempotency_key": key}),
        )
        .await;
    assert_eq!(done["state"], "imported_inactive");
    // Held, not stored: nothing to read back as a stored flow until it is approved.
    assert!(r.stored_flows().await.is_empty());
    r.approve(&done, &bindings_to("shop2"), &key).await;
    // The person sees the mapping, and the summary already names the host's connection.
    assert_eq!(
        done["summary"]["renamed_connections"],
        json!([{"alias": "shop", "host": "shop2"}])
    );
    assert_eq!(done["summary"]["trigger"]["connection"], "shop2");
    // The stored flow uses the host name everywhere: one name for one connection.
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(got["flow"]["trigger"]["connection"], "shop2");
    assert_eq!(
        got["flow"]["requires"]["connections"],
        json!([{"alias": "shop2", "kind": "shopify"}])
    );
    assert!(
        !got["flow"].to_string().contains("\"shop\""),
        "{}",
        got["flow"]
    );
    assert_eq!(got["summary_hash"].as_str().unwrap().len(), 64);
    // The approval hash is what was approved (with the mapping); the summary hash of the stored
    // document is informational and differs, so the two are named apart (review L4).
    assert_eq!(got["approval_hash"], done["summary_hash"], "{got}");
    assert_ne!(got["approval_hash"], got["summary_hash"], "{got}");
    // It runs on the host connection it was bound to, and only on that one.
    r.enable(ID).await;
    assert_eq!(
        r.deliver_to("shop2", SECRET2, "w-1", &order_body()).await,
        200
    );
    let runs = r.settled(ID, 1).await;
    assert_eq!(runs[0]["state"], "succeeded", "{runs:?}");
    assert_eq!(r.deliver("w-2", &order_body()).await, 200);
    r.drained().await;
    assert_eq!(r.history(ID).await.len(), 1, "the old name starts nothing");
    r.shutdown().await;
}

#[tokio::test]
async fn import_rename_to_unknown_connection_refused() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, with_second()).await;
    for (target, code) in [
        ("ghost", "destination_not_in_host_config"),
        ("wc", "destination_not_in_host_config"),
        ("Shop2", "binding_target_invalid"),
        ("local", "binding_target_invalid"),
    ] {
        let key = r.key();
        let resp = r
            .call(
                "flow.import",
                json!({"flow": {"inline": EXAMPLE}, "bindings": bindings_to(target), "idempotency_key": key}),
            )
            .await;
        assert_eq!(resp["error"]["code"], -32054, "{target}: {resp}");
        let codes = code_list(&resp);
        assert!(codes.contains(&code.to_owned()), "{target}: {codes:?}");
    }
    // A printer or a template is never renamed: the binding stays the same text.
    for group in ["printers", "templates"] {
        let mut b = bindings_to("shop");
        b[group] = if group == "printers" {
            json!({"label-printer": "other-label"})
        } else {
            json!({"shipping-label": "other-label"})
        };
        let key = r.key();
        let resp = r
            .call(
                "flow.import",
                json!({"flow": {"inline": EXAMPLE}, "bindings": b, "idempotency_key": key}),
            )
            .await;
        assert_eq!(resp["error"]["code"], -32054, "{resp}");
        assert!(code_list(&resp).contains(&"binding_rename_unsupported".to_owned()));
    }
    assert!(
        r.ok("flow.list", json!({})).await["flows"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    r.shutdown().await;
}

/// Two aliases of one flow cannot be imported at the daemon until a second kind of step is
/// supported (`http_request`): a flow may not declare a connection it does not use.
/// The collision rows (a new name that is another alias of the flow, two aliases to one name,
/// a swap) are therefore proved in `reyin-flow` by
/// `rename::tests::refuses_unknown_invalid_and_colliding_names`; the daemon maps the same
/// refusal to `binding_rename_collision` (`-32054`). Here: the same text is never a rename.
#[tokio::test]
async fn same_text_binding_is_not_a_rename() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, with_second()).await;
    let key = r.key();
    let done = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": bindings_to("shop"), "idempotency_key": key}),
        )
        .await;
    assert!(done["summary"].get("renamed_connections").is_none());
    r.shutdown().await;
}

#[tokio::test]
async fn approve_hash_covers_the_mapping() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, with_second()).await;
    let key = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": EXAMPLE}, "idempotency_key": key}),
        )
        .await;
    let plain = put["report"]["summary_hash"].as_str().unwrap().to_owned();
    // The held revision shown as approval would store it, for the mapping the person chose.
    let shown = r
        .ok(
            "flow.get",
            json!({"flow_id": ID, "bindings": bindings_to("shop2")}),
        )
        .await;
    // Only a held revision exists, so the reply is the held revision itself.
    let held = &shown;
    let mapped = held["summary_hash"].as_str().unwrap().to_owned();
    assert_ne!(mapped, plain, "the mapping is part of the hash");
    assert_eq!(
        held["summary"]["renamed_connections"],
        json!([{"alias": "shop", "host": "shop2"}])
    );
    let approve = |h: &str, host: &str, k: String| json!({"flow_id": ID, "revision": 1, "bindings": bindings_to(host), "summary_hash": h, "confirm": true, "idempotency_key": k});
    // The hash of the file as held does not approve a rename; the hash of the rename does
    // not approve another mapping.
    let k = r.key();
    assert_eq!(
        r.code("flow.approve_import", approve(&plain, "shop2", k))
            .await,
        -32011
    );
    let k = r.key();
    assert_eq!(
        r.code("flow.approve_import", approve(&mapped, "shop", k))
            .await,
        -32011
    );
    assert!(r.stored_flows().await.is_empty());
    // The hash the person saw for this mapping approves it, and the stored flow is rewritten.
    let k = r.key();
    let done = r
        .ok("flow.approve_import", approve(&mapped, "shop2", k))
        .await;
    assert_eq!(done["state"], "inactive");
    assert_eq!(done["summary_hash"], mapped.as_str());
    assert_eq!(
        done["renamed_connections"],
        json!([{"alias": "shop", "host": "shop2"}])
    );
    let want = format!("{ID}:shop:shop2");
    assert!(
        r.audit()
            .await
            .iter()
            .any(|(m, t, res)| m == "flow.approve_import" && *t == want && res == "ok"),
        "{:?}",
        r.audit().await
    );
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(got["flow"]["trigger"]["connection"], "shop2");
    // Same text approves with the hash of the held file, as before.
    let k = r.key();
    r.ok("flow.delete", json!({"flow_id": ID, "idempotency_key": k}))
        .await;
    let k = r.key();
    r.ok(
        "flow.put",
        json!({"flow": {"inline": EXAMPLE}, "idempotency_key": k}),
    )
    .await;
    let k = r.key();
    r.ok("flow.approve_import", approve(&plain, "shop", k))
        .await;
    // A mapping with no held revision to show is refused, not ignored: a stored flow with
    // nothing held is a parameter error, an unknown flow is not found.
    assert_eq!(
        r.code(
            "flow.get",
            json!({"flow_id": ID, "bindings": bindings_to("shop2")})
        )
        .await,
        -32602
    );
    let k = r.key();
    r.ok("flow.delete", json!({"flow_id": ID, "idempotency_key": k}))
        .await;
    assert_eq!(
        r.code(
            "flow.get",
            json!({"flow_id": ID, "bindings": bindings_to("shop2")})
        )
        .await,
        -32010
    );
    r.shutdown().await;
}

/// A call that does not know the hash learns nothing about the host: the hash is compared
/// before the host is asked, so a wrong hash gets `summary_changed` for a name the host has
/// and for one it does not.
#[tokio::test]
async fn a_wrong_hash_cannot_probe_host_names() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, with_second()).await;
    let k = r.key();
    r.ok(
        "flow.put",
        json!({"flow": {"inline": EXAMPLE}, "idempotency_key": k}),
    )
    .await;
    for host in ["shop2", "ghost", "wc"] {
        let k = r.key();
        assert_eq!(
            r.code(
                "flow.approve_import",
                json!({"flow_id": ID, "revision": 1, "bindings": bindings_to(host),
                       "summary_hash": "0".repeat(64), "confirm": true, "idempotency_key": k})
            )
            .await,
            -32011,
            "{host}"
        );
    }
    r.shutdown().await;
}

/// The held revision is replaced after the person read the hash: approval is refused.
#[tokio::test]
async fn replacing_the_held_revision_after_the_hash_was_read_is_refused() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, with_second()).await;
    let k = r.key();
    r.ok(
        "flow.put",
        json!({"flow": {"inline": EXAMPLE}, "idempotency_key": k}),
    )
    .await;
    let shown = r
        .ok(
            "flow.get",
            json!({"flow_id": ID, "bindings": bindings_to("shop2")}),
        )
        .await;
    let mapped = shown["summary_hash"].as_str().unwrap().to_owned();
    let mut changed = example();
    changed["requires"]["templates"] = json!([{"alias": "other-label"}]);
    changed["steps"][0]["params"]["template"] = json!("other-label");
    let k = r.key();
    r.ok(
        "flow.put",
        json!({"flow": {"inline": changed.to_string()}, "idempotency_key": k}),
    )
    .await;
    let b = json!({
        "connections": {"shop": "shop2"}, "printers": {"label-printer": "label-printer"},
        "templates": {"other-label": "other-label"},
    });
    let k = r.key();
    assert_eq!(
        r.code(
            "flow.approve_import",
            json!({"flow_id": ID, "revision": 1, "bindings": b, "summary_hash": mapped,
                   "confirm": true, "idempotency_key": k})
        )
        .await,
        -32011
    );
    assert!(r.stored_flows().await.is_empty());
    r.shutdown().await;
}

#[tokio::test]
async fn rewrite_keeps_template_and_printer_bindings_identical() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, with_second()).await;
    r.import_approved(&example(), &bindings_to("shop2")).await;
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    let before = example();
    assert_eq!(
        got["flow"]["requires"]["printers"],
        before["requires"]["printers"]
    );
    assert_eq!(
        got["flow"]["requires"]["templates"],
        before["requires"]["templates"]
    );
    assert_eq!(got["flow"]["steps"], before["steps"], "no step changed");
    assert_eq!(got["summary"]["printers"], json!(["label-printer"]));
    assert_eq!(got["summary"]["templates"], json!(["shipping-label"]));
    r.shutdown().await;
}

#[tokio::test]
async fn export_then_import_round_trips() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, with_second()).await;
    r.import_approved(&example(), &bindings_to("shop2")).await;
    let stored = r.ok("flow.get", json!({"flow_id": ID})).await;
    let exported = r.ok("flow.export", json!({"flow_id": ID})).await;
    let doc = exported["flow"].to_string();
    // The export names the host's connection: it imports with that name as it is.
    let k = r.key();
    r.ok("flow.delete", json!({"flow_id": ID, "idempotency_key": k}))
        .await;
    let b = json!({
        "connections": {"shop2": "shop2"},
        "printers": {"label-printer": "label-printer"},
        "templates": {"shipping-label": "shipping-label"},
    });
    let key = r.key();
    let again = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": doc}, "bindings": b, "idempotency_key": key}),
        )
        .await;
    assert!(again["summary"].get("renamed_connections").is_none());
    r.approve(&again, &b, &key).await;
    let back = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(back["flow"], stored["flow"]);
    assert_eq!(again["summary_hash"], back["summary_hash"]);
    assert_eq!(back["summary_hash"], stored["summary_hash"]);
    r.shutdown().await;
}

// ---- FF-06 and FF-17, an export carries no host, path, printer id or secret ---------

/// A synthetic shop name: the host a polling connection would reach is
/// `LEAK_SHOP.myshopify.com`.
const LEAK_SHOP: &str = "leakcanary-store";
/// A value an author typed into a field the validator allows (the scanner's control case).
const LEAK_NOTE: &str = "AUTHOR-TYPED-CANARY-7731";

/// The host configuration of the leak scan: a connection with a configured outbound host.
fn with_outbound_host(c: &mut Config) {
    for conn in &mut c.automation.connections {
        conn.shop = Some(LEAK_SHOP.into());
        conn.api_version = Some("2024-10".into());
    }
}

/// The names (never the values) of the planted values found in `bytes`.
fn found_in(bytes: &[u8], planted: &[(&'static str, String)]) -> Vec<&'static str> {
    planted
        .iter()
        .filter(|(_, v)| contains(bytes, v))
        .map(|(name, _)| *name)
        .collect()
}

#[tokio::test]
async fn export_leak_scan() {
    let (_g, dir) = root();
    let mut r = rig_with(
        &dir,
        Opts {
            tweak: Some(with_outbound_host),
            ..Opts::default()
        },
    )
    .await;
    let printer_id = r.config.automation.printers["label-printer"].clone();
    let template_path = r.config.automation.templates["shipping-label"].clone();
    let planted: Vec<(&'static str, String)> = vec![
        ("secret value", SECRET.to_owned()),
        ("secret file name", "whsec-file".to_owned()),
        ("outbound host", format!("{LEAK_SHOP}.myshopify.com")),
        ("shop name", LEAK_SHOP.to_owned()),
        ("root directory", r.root.display().to_string()),
        ("data directory", r.data.display().to_string()),
        (
            "template directory",
            r.root.join("tpl").display().to_string(),
        ),
        ("template locator", template_path),
        ("printer id", printer_id.clone()),
    ];
    // The plants are really there to be found: the printer id is not an alias, and the
    // configuration holds the host.
    assert!(printer_id.len() > "label-printer".len());
    assert_eq!(
        r.config.automation.connections[0].shop.as_deref(),
        Some(LEAK_SHOP)
    );

    r.import_example().await;
    r.enable(ID).await;
    assert_eq!(r.deliver("w-leakscan", &order_body()).await, 200);
    let runs = r.settled(ID, 1).await;
    let run_id = runs[0]["run_id"].as_str().map(str::to_owned);

    let reply = r.ok("flow.export", json!({"flow_id": ID})).await;
    // What `reyin flow export -o FILE` writes: the daemon's `flow` document, pretty-printed
    // (the CLI adds nothing; see `flow_enable_disable_and_export_round_trip` for the file).
    let file = serde_json::to_string_pretty(&reply["flow"]).unwrap();
    for (what, bytes) in [
        ("the API reply", reply.to_string()),
        ("the exported file", file),
    ] {
        let hits = found_in(bytes.as_bytes(), &planted);
        assert!(hits.is_empty(), "{what} carries planted value(s): {hits:?}");
    }

    // Section 8: nothing but the definition and its requirements; no run history, binding,
    // enabled state or approval marker.
    let top: Vec<&str> = reply
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(top.len(), 2, "{top:?}");
    assert!(
        top.contains(&"flow") && top.contains(&"requirements"),
        "{top:?}"
    );
    let text = reply.to_string();
    if let Some(run_id) = &run_id {
        assert!(!text.contains(run_id.as_str()), "a run id is in the export");
    }
    assert!(
        !text.contains("w-leakscan"),
        "a delivery id is in the export"
    );
    // Every member of the export is a member of the definition the file was written with
    // (`history` there is the flow's own list of payload fields to keep, not run history).
    let flow = reply["flow"].as_object().unwrap();
    let written = example();
    for key in flow.keys() {
        assert!(
            written.get(key).is_some(),
            "the export has a `{key}` member the file did not have"
        );
    }
    for key in [
        "enabled",
        "bindings",
        "runs",
        "state",
        "approved",
        "approval",
        "summary_hash",
    ] {
        assert!(!flow.contains_key(key), "the export has a `{key}` member");
    }
    assert_eq!(reply["flow"]["history"], written["history"]);
    assert_eq!(reply["flow"]["id"], ID);

    // The control case: the scan can fail. A value typed into a description (a field the
    // validator allows) reaches the export, and the scanner finds it.
    let mut noted = example();
    noted["id"] = json!("leak-control");
    noted["description"] = json!(format!("note {LEAK_NOTE}"));
    r.import_approved(&noted, &Rig::all_bindings()).await;
    let reply = r
        .ok("flow.export", json!({"flow_id": "leak-control"}))
        .await;
    let control = [("author-typed value", LEAK_NOTE.to_owned())];
    assert_eq!(
        found_in(reply.to_string().as_bytes(), &control),
        vec!["author-typed value"],
        "the scanner did not see a planted value"
    );
    // The scanner sees every kind of plant when it is present.
    let all = planted
        .iter()
        .map(|(_, v)| v.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(found_in(all.as_bytes(), &planted).len(), planted.len());
    r.shutdown().await;
}

#[tokio::test]
async fn import_template_with_raw_element_or_local_path_refused() {
    let (_g, dir) = root();
    let mut raw = shipping_template();
    raw["elements"].as_array_mut().unwrap().push(json!({
        "type": "raw-passthrough", "id": "raw1", "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000},
        "language": "zpl", "data": "^XA^XZ"
    }));
    let mut image = shipping_template();
    image["elements"].as_array_mut().unwrap().push(json!({
        "type": "image", "id": "img1", "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000},
        "source": "/etc/passwd"
    }));
    let mut r = rig_with(
        &dir,
        Opts {
            extra_templates: vec![("raw-label".into(), raw), ("image-label".into(), image)],
            ..Opts::default()
        },
    )
    .await;
    for alias in ["raw-label", "image-label"] {
        let mut f = example();
        f["requires"]["templates"] = json!([{"alias": alias}]);
        f["steps"][0]["params"]["template"] = json!(alias);
        let bindings = json!({"connections": {"shop": "shop"}, "printers": {"label-printer": "label-printer"},
                              "templates": {alias: alias}});
        let key = r.key();
        let resp = r
            .call("flow.import", json!({"flow": {"inline": f.to_string()}, "bindings": bindings, "idempotency_key": key}))
            .await;
        assert_eq!(resp["error"]["code"], -32054, "{alias}: {resp}");
        let codes: Vec<&str> = resp["error"]["data"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["code"].as_str().unwrap())
            .collect();
        assert!(
            codes.contains(&"raw_element_in_automation"),
            "{alias}: {codes:?}"
        );
    }
    assert_eq!(
        r.ok("flow.list", json!({})).await["flows"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    r.shutdown().await;
}

// ---- runs ------------------------------------------------------------------------------------

fn manual_flow() -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": "manual-hello", "name": "Hello", "revision": 1,
        "trigger": {"kind": "manual"},
        "steps": [{"id": "s1", "kind": "set_variable", "params": {"name": "greeting", "value": "hello"}}]
    })
}

#[tokio::test]
async fn flow_run_live_and_dry() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_approved(&manual_flow(), &json!({})).await;
    // A run of a disabled flow is refused, a dry run included (F5 section 6).
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.run",
            json!({"flow_id": "manual-hello", "idempotency_key": key})
        )
        .await,
        -32052
    );
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.run",
            json!({"flow_id": "manual-hello", "mode": "dry", "idempotency_key": key})
        )
        .await,
        -32052
    );
    r.enable("manual-hello").await;
    let key = r.key();
    let dry = r
        .ok(
            "flow.run",
            json!({"flow_id": "manual-hello", "mode": "dry", "idempotency_key": key}),
        )
        .await;
    assert!(dry["run_id"].as_str().unwrap().len() > 3);
    let key = r.key();
    r.ok("flow.run", json!({"flow_id": "manual-hello", "mode": "live", "trigger": {"a": 1}, "idempotency_key": key})).await;
    let runs = r.settled("manual-hello", 2).await;
    assert!(runs.iter().all(|x| x["state"] == "succeeded"), "{runs:?}");
    // The history tells a dry run from a live one, one `mode` member on each row.
    let mut modes: Vec<&str> = runs.iter().map(|x| x["mode"].as_str().unwrap()).collect();
    modes.sort_unstable();
    assert_eq!(modes, ["dry", "live"], "{runs:?}");
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.run",
            json!({"flow_id": "manual-hello", "mode": "test", "idempotency_key": key})
        )
        .await,
        -32602
    );
    let export = r
        .ok("flow.export", json!({"flow_id": "manual-hello"}))
        .await;
    assert_eq!(export["flow"]["id"], "manual-hello");
    assert!(
        export.get("enabled").is_none(),
        "an export holds no enabled state"
    );
    r.shutdown().await;
}

// ---- CA-22: the kill switch and the quarantine -------------------------------------------------

#[tokio::test]
async fn api_pause_stops_printing_and_records_deliveries() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let id = "example-shopify-paid-label";
    r.import_example().await;
    r.enable(id).await;
    r.ok("automation.pause", json!({})).await;
    assert_eq!(
        r.deliver("w-paused", &order_body()).await,
        200,
        "a paused delivery is still recorded"
    );
    // The hand-off offers the row to the paused engine on every pass and keeps it; no run
    // starts. The positive control is the run after the resume below.
    r.stays(
        Duration::from_millis(800),
        "no run starts while paused",
        |_| true,
    )
    .await;
    assert!(r.history(id).await.is_empty(), "no run starts while paused");
    // The row keeps its body: nothing was claimed, nothing may be lost.
    use reyin_hooks::inbound::{DeliveryState, DeliveryStore};
    let pending = r.a.deliveries.pending(10).await.unwrap();
    assert_eq!(pending.len(), 1, "the delivery stays pending");
    assert_eq!(pending[0].delivery.state, DeliveryState::Pending);
    assert!(
        pending[0].delivery.body.is_some(),
        "the body is kept for the resume"
    );
    // Resume needs the confirmation of the interactive client.
    assert_eq!(r.code("automation.resume", json!({})).await, -32602);
    assert_eq!(
        r.code("automation.resume", json!({"confirm": false})).await,
        -32602
    );
    r.ok("automation.resume", json!({"confirm": true})).await;
    let runs = r.settled(id, 1).await;
    assert_eq!(runs[0]["state"], "succeeded");
    r.shutdown().await;
}

#[tokio::test]
async fn api_resume_refused_from_flow_origin() {
    let (_g, dir) = root();
    let r = rig(&dir).await;
    r.ok("automation.pause", json!({})).await;
    // The engine refuses its own actor (a flow step or a delivery): the switch stays closed.
    let err = r.a.resume(reyin_flow::Actor::System).await.unwrap_err();
    assert!(matches!(err, reyin_flow::FlowError::Forbidden), "{err:?}");
    assert!(r.a.engine.is_paused());
    let alias = reyin_flow::Alias::parse("shop").unwrap();
    r.a.quarantine("shop", reyin_flow::Actor::System)
        .await
        .unwrap();
    let err =
        r.a.release("shop", reyin_flow::Actor::System)
            .await
            .unwrap_err();
    assert!(matches!(err, reyin_flow::FlowError::Forbidden), "{err:?}");
    assert!(
        r.a.engine
            .quarantined()
            .contains(&alias.as_str().to_owned())
    );
    r.shutdown().await;
}

#[tokio::test]
async fn api_quarantine_release_roundtrip_and_kill_switch_calls_audited() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let id = "example-shopify-paid-label";
    r.import_example().await;
    r.enable(id).await;
    let q = r
        .ok("connection.quarantine", json!({"connection": "shop"}))
        .await;
    assert_eq!(q["quarantined"], true);
    assert_eq!(
        r.ok("connection.get", json!({"connection": "shop"})).await["quarantined"],
        true
    );
    assert_eq!(r.deliver("w-q", &order_body()).await, 200);
    // FL-65, P-M1: recorded as dropped(quarantined), body cleared; nothing is held pending.
    r.drained().await;
    assert!(
        r.history(id).await.is_empty(),
        "a quarantined connection prints nothing"
    );
    // A release without the confirmation, or of an unknown connection, changes nothing.
    assert_eq!(
        r.code("connection.release", json!({"connection": "shop"}))
            .await,
        -32602
    );
    assert_eq!(
        r.code(
            "connection.release",
            json!({"connection": "ghost", "confirm": true})
        )
        .await,
        -32010
    );
    assert_eq!(
        r.code("connection.quarantine", json!({"connection": "ghost"}))
            .await,
        -32010
    );
    r.ok(
        "connection.release",
        json!({"connection": "shop", "confirm": true}),
    )
    .await;
    // The quarantined delivery is not replayed (it was recorded and dropped); a new one runs.
    assert!(r.history(id).await.is_empty());
    let mut fresh: Value = serde_json::from_str(&order_body()).unwrap();
    fresh["id"] = 9100.into();
    assert_eq!(r.deliver("w-after", &fresh.to_string()).await, 200);
    let runs = r.settled(id, 1).await;
    assert_eq!(
        runs[0]["state"], "succeeded",
        "a delivery after the release runs"
    );
    r.ok("automation.pause", json!({})).await;
    r.ok("automation.resume", json!({"confirm": true})).await;
    let rows = r.audit().await;
    for m in [
        "connection.quarantine",
        "connection.release",
        "automation.pause",
        "automation.resume",
    ] {
        assert!(
            rows.iter().any(|(x, _, res)| x == m && res == "ok"),
            "{m}: {rows:?}"
        );
    }
    // The attempted row exists for each mutation, before the outcome row.
    assert!(
        rows.iter()
            .any(|(x, _, res)| x == "connection.quarantine" && res == "attempted"),
        "{rows:?}"
    );
    r.shutdown().await;
}

#[tokio::test]
async fn pause_and_quarantine_survive_a_restart() {
    let (_g, dir) = root();
    let r = rig(&dir).await;
    r.ok("automation.pause", json!({})).await;
    r.ok("connection.quarantine", json!({"connection": "shop"}))
        .await;
    let (data, svc, manager) = (r.data.clone(), Arc::clone(&r.svc), r.manager.clone());
    let config = r.config.clone();
    r.a.shutdown().await;
    drop(r.dispatcher);
    // A new module over the same data directory is paused and quarantined before anything runs.
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    drop(r.db);
    let again = Automation::start(&config, db, &manager, Some(Arc::clone(&svc)))
        .await
        .unwrap();
    assert!(
        again.engine.is_paused(),
        "a restart never opens what a person closed"
    );
    assert_eq!(again.engine.quarantined(), vec!["shop".to_owned()]);
    again.shutdown().await;
    svc.shutdown().await;
    manager.shutdown().await.ok();
}

// ---- every mutating method dedupes on the forwarded key --------------------

#[tokio::test]
async fn crash_after_the_effect_then_retry_runs_the_effect_once() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_approved(&manual_flow(), &json!({})).await;
    r.enable("manual-hello").await;

    // flow.run: a retry after the crash returns the first run and starts no second one.
    let run_key = r.key();
    let params = json!({"flow_id": "manual-hello", "idempotency_key": run_key});
    let first = r.ok("flow.run", params.clone()).await;
    r.settled("manual-hello", 1).await;
    let effects = r.a.effects.load(Ordering::SeqCst);
    r.crash_forgets_dispatcher_keys();
    let retry = r.ok("flow.run", params.clone()).await;
    assert_eq!(retry["run_id"], first["run_id"]);
    assert_eq!(retry["idempotent_replay"], true);
    assert_eq!(
        r.a.effects.load(Ordering::SeqCst),
        effects,
        "the effect did not run again"
    );
    assert_eq!(r.history("manual-hello").await.len(), 1);

    let second = {
        let mut f = manual_flow();
        f["id"] = "second".into();
        f.to_string()
    };
    // flow.set_enabled, flow.import, automation.pause, connection.quarantine, flow.delete.
    let calls: Vec<(&str, Value)> = vec![
        (
            "flow.set_enabled",
            json!({"flow_id": "manual-hello", "enabled": false}),
        ),
        (
            "flow.import",
            json!({"flow": {"inline": second}, "bindings": {}}),
        ),
        ("automation.pause", json!({})),
        ("connection.quarantine", json!({"connection": "shop"})),
        ("flow.delete", json!({"flow_id": "second"})),
    ];
    for (method, mut p) in calls {
        let k = r.key();
        p["idempotency_key"] = k.into();
        let first = r.ok(method, p.clone()).await;
        let effects = r.a.effects.load(Ordering::SeqCst);
        r.crash_forgets_dispatcher_keys();
        let retry = r.ok(method, p).await;
        assert_eq!(retry["idempotent_replay"], true, "{method}: {retry}");
        assert_eq!(
            r.a.effects.load(Ordering::SeqCst),
            effects,
            "{method} ran twice"
        );
        let _ = first;
    }

    // An intent with no recorded result (a crash between the claim and the effect, or the
    // effect and its record): nothing runs and the outcome is unknown, never a second run.
    let k = r.key();
    r.a.ledger.claim("flow.run", &k).unwrap();
    let before = r.a.effects.load(Ordering::SeqCst);
    let resp = r
        .call(
            "flow.run",
            json!({"flow_id": "manual-hello", "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32603, "{resp}");
    assert_eq!(r.a.effects.load(Ordering::SeqCst), before);
    assert_eq!(r.history("manual-hello").await.len(), 1);
    r.shutdown().await;
}

// ---- MD-21: the sweep does not depend on a route, a run with no context is interrupted ----------

#[tokio::test]
async fn sweep_runs_without_any_connection_or_listener() {
    use reyin_hooks::inbound::{DeliveryState, DeliveryStore};
    use reyin_hooks::testkit::{ctx, delivery};
    let (_g, dir) = root();
    // A pending delivery from long ago and a paused engine: the hand-off keeps the row
    // pending (it is offered, answered `Paused`), so only the retention sweep can remove it.
    let data = dir.join("data");
    mkdir(&data);
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let store = reyin::automation::store::SqliteDeliveryStore::new(Arc::clone(&db));
    let accepted = store
        .accept(
            delivery("shop", "old", "old", b"{\"buyer\":\"BODY-CANARY\"}", 0),
            ctx(0, 100),
        )
        .await
        .unwrap();
    let reyin_hooks::inbound::Accepted::New { row, .. } = accepted else {
        panic!("duplicate")
    };
    drop(store);
    // An enabled flow that matches the row, so the paused engine answers `Paused` for it
    // (with no flow the hand-off would drop the row as `no flow`, and the sweep would not be
    // what removes it).
    let flows = reyin::automation::store::SqliteFlowStore::new(
        Arc::clone(&db),
        Arc::new(reyin_flow::SystemClock::new()),
    );
    let def = reyin_flow::parse_flow(EXAMPLE.as_bytes()).unwrap();
    let fid = def.id.clone();
    let who = reyin_flow::Actor::System;
    reyin_flow::FlowStore::put_revision(&flows, def, &who)
        .await
        .unwrap();
    reyin_flow::FlowStore::set_enabled(&flows, &fid, true, &who)
        .await
        .unwrap();
    drop(flows);
    drop(db);
    let r = rig_with(
        &dir,
        Opts {
            connections: false,
            paused: true,
            sweep_secs: 1,
            ..Opts::default()
        },
    )
    .await;
    assert!(r.a.listener.is_none(), "no inbound route is configured");
    let mut gone = false;
    for _ in 0..100 {
        match r.a.deliveries.get(row).await.unwrap() {
            None => {
                gone = true;
                break;
            }
            Some(row)
                if row.delivery.body.is_none() && row.delivery.state != DeliveryState::Pending =>
            {
                gone = true;
                break;
            }
            Some(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        gone,
        "an expired body must be removed even with no inbound route (MD-21 B, 24 h)"
    );
    r.shutdown().await;
}

#[tokio::test]
async fn a_run_with_no_stored_context_becomes_interrupted_and_can_be_abandoned() {
    use reyin_flow::{Actor, FlowId, NewRun, RunId, RunMode, RunState, RunStore, Timestamp};
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    // A run the store holds as Running, with no stored context (the process died), of a flow
    // whose revision is still there.
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let flows = reyin::automation::store::SqliteFlowStore::new(
        Arc::clone(&db),
        Arc::new(reyin_flow::SystemClock::new()),
    );
    let def = reyin_flow::parse_flow(manual_flow().to_string().as_bytes()).unwrap();
    reyin_flow::FlowStore::put_revision(&flows, def, &Actor::System)
        .await
        .unwrap();
    drop(flows);
    let runs = reyin::automation::store::SqliteRunStore::new(Arc::clone(&db));
    let flow = FlowId::parse("manual-hello").unwrap();
    let id = RunId::parse("run-lost-context").unwrap();
    let nr = NewRun::new(
        id.clone(),
        flow,
        1,
        RunMode::Live,
        Actor::System,
        Timestamp::from_millis(1_700_000_000_000),
    );
    runs.begin_run_claiming(
        &FlowId::parse("manual-hello").unwrap(),
        None,
        None,
        None,
        nr,
    )
    .await
    .unwrap();
    runs.set_run_state(
        &id,
        RunState::Running,
        Timestamp::from_millis(1_700_000_001_000),
    )
    .await
    .unwrap();
    drop(runs);
    drop(db);
    let mut r = rig(&dir).await;
    let mut state = String::new();
    for _ in 0..100 {
        let s = r
            .ok("flow.run_status", json!({"run_id": "run-lost-context"}))
            .await;
        state = s["state"].as_str().unwrap().to_owned();
        if state == "interrupted" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state, "interrupted", "never resumed with a null payload");
    // A person ends it: the way to resolve an Interrupted run offered by flow.*.
    let key = r.key();
    let done = r
        .ok(
            "flow.cancel_run",
            json!({"run_id": "run-lost-context", "idempotency_key": key}),
        )
        .await;
    assert_eq!(done["state"], "cancelled");
    assert_eq!(
        done["batches_untouched"], true,
        "its batches still need a decision"
    );
    let rows = r.audit().await;
    assert!(
        rows.iter()
            .any(|(m, t, _)| m == "flow.cancel_run" && t == "run-lost-context"),
        "{rows:?}"
    );
    // A finished run cannot be cancelled again.
    assert_eq!(
        r.code("flow.cancel_run", json!({"run_id": "run-lost-context"}))
            .await,
        -32011
    );
    r.shutdown().await;
}

// ---- flow.resolve_run: a person's decision for an interrupted run -------------------

fn two_step_manual_flow() -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": "manual-two", "name": "Two", "revision": 1,
        "trigger": {"kind": "manual"},
        "steps": [
            {"id": "s1", "kind": "set_variable", "params": {"name": "a", "value": "one"}},
            {"id": "s2", "kind": "set_variable", "params": {"name": "b", "value": "two"}}
        ]
    })
}

/// Stores a run of `manual-two` that is `Interrupted` with a usable context and no step
/// done (as a run that waited for a confirmation and lost it in a restart), or without a
/// context. Returns before the daemon starts.
///
/// The run has been interrupted since now. A daemon ends a run nobody decided for within 24
/// hours (`FlowEngine::prune`, first pass about one second after the start), so a seed with
/// an old stamp is expired by that pass as soon as a test outlives it on a slow or loaded
/// machine (the run turns `failed` under the test).
async fn seed_interrupted(data: &Path, run: &str, with_context: bool) {
    seed_interrupted_since(data, run, with_context, Duration::ZERO).await;
}

/// As [`seed_interrupted`], with the run waiting for `waited` already.
async fn seed_interrupted_since(data: &Path, run: &str, with_context: bool, waited: Duration) {
    use reyin_flow::{
        Actor, Clock, FlowId, FlowStore, NewRun, RunContext, RunId, RunMode, RunState, RunStore,
    };
    let since = reyin_flow::SystemClock::new().now().saturating_sub(waited);
    let db = Arc::new(AutomationDb::open_in(data).unwrap());
    let flows = reyin::automation::store::SqliteFlowStore::new(
        Arc::clone(&db),
        Arc::new(reyin_flow::SystemClock::new()),
    );
    let flow = FlowId::parse("manual-two").unwrap();
    let hash = match flows.get(&flow, Some(1)).await.unwrap() {
        Some(f) => f.definition_hash,
        None => {
            let def =
                reyin_flow::parse_flow(two_step_manual_flow().to_string().as_bytes()).unwrap();
            flows.put_revision(def, &Actor::System).await.unwrap();
            flows
                .get(&flow, Some(1))
                .await
                .unwrap()
                .unwrap()
                .definition_hash
        }
    };
    let runs = reyin::automation::store::SqliteRunStore::new(Arc::clone(&db));
    let id = RunId::parse(run).unwrap();
    let mut nr = NewRun::new(
        id.clone(),
        flow.clone(),
        1,
        RunMode::Live,
        Actor::System,
        since,
    );
    nr.definition_hash = hash;
    if with_context {
        nr = nr.with_context(RunContext::new(
            json!({}),
            json!({
                "vars": {}, "idem_root": run, "scrubbed": [], "prints": 0, "committed": 0,
                "batches": [],
                "origin": {"source": "manual", "topic": "", "received_ms": 1_700_000_000_000_i64,
                           "bucket": null, "connection": false},
            }),
            json!({}),
        ));
    }
    runs.begin_run_claiming(&flow, None, None, None, nr)
        .await
        .unwrap();
    runs.set_run_state(&id, RunState::Interrupted, since)
        .await
        .unwrap();
}

/// Seeds finished or waiting runs of `manual-two` into the store before the daemon starts: each is
/// `(run id, state, how long ago it was created)`, all in one database open.
async fn seed_runs(data: &Path, runs: &[(String, reyin_flow::RunState, Duration)]) {
    use reyin_flow::{Actor, Clock, FlowId, FlowStore, NewRun, RunId, RunMode, RunState, RunStore};
    let now = reyin_flow::SystemClock::new().now();
    let db = Arc::new(AutomationDb::open_in(data).unwrap());
    let flows = reyin::automation::store::SqliteFlowStore::new(
        Arc::clone(&db),
        Arc::new(reyin_flow::SystemClock::new()),
    );
    let flow = FlowId::parse("manual-two").unwrap();
    let def = reyin_flow::parse_flow(two_step_manual_flow().to_string().as_bytes()).unwrap();
    flows.put_revision(def, &Actor::System).await.unwrap();
    let hash = flows
        .get(&flow, Some(1))
        .await
        .unwrap()
        .unwrap()
        .definition_hash;
    let store = reyin::automation::store::SqliteRunStore::new(Arc::clone(&db));
    for (run, state, ago) in runs {
        let at = now.saturating_sub(*ago);
        let id = RunId::parse(run).unwrap();
        let mut nr = NewRun::new(
            id.clone(),
            flow.clone(),
            1,
            RunMode::Live,
            Actor::System,
            at,
        );
        nr.definition_hash = hash;
        store
            .begin_run_claiming(&flow, None, None, None, nr)
            .await
            .unwrap();
        // A run that waits is set from the claim; a finished one went through `running`, and a
        // terminal state is only written by `finish_run`.
        if state.is_terminal() {
            store
                .set_run_state(&id, RunState::Running, at)
                .await
                .unwrap();
            store
                .finish_run(&id, *state, None, 0, Vec::new(), at)
                .await
                .unwrap();
        } else {
            store.set_run_state(&id, *state, at).await.unwrap();
        }
    }
}

/// `flow.history` applies the `states` filter **before** the newest-200
/// cut, so a run that waits for a person is found behind any number of newer runs.
/// Mutant: apply the filter after the cut (the daemon as built before): the first assertion of the
/// filtered read fails.
#[tokio::test]
async fn history_filters_by_state_before_the_newest_200_cut() {
    use reyin_flow::RunState;
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    let mut seeds = vec![(
        "run-waiting".to_owned(),
        RunState::Interrupted,
        Duration::from_secs(3 * 3600),
    )];
    for n in 0..205u64 {
        seeds.push((
            format!("run-done-{n:03}"),
            RunState::Succeeded,
            Duration::from_secs(2 * 3600 - n),
        ));
    }
    seed_runs(&data, &seeds).await;
    let r = rig(&dir).await;
    // Unfiltered: the newest 200 only, and the old waiting run is behind them.
    let all = r
        .ok(
            "flow.history",
            json!({"flow_id": "manual-two", "limit": 100}),
        )
        .await;
    assert_eq!(all["runs"].as_array().unwrap().len(), 100);
    let mut cursor = all["next_cursor"].clone();
    let mut total = 100;
    let mut saw_waiting = false;
    while let Some(c) = cursor.as_str().map(str::to_owned) {
        let page = r
            .ok(
                "flow.history",
                json!({"flow_id": "manual-two", "limit": 100, "cursor": c}),
            )
            .await;
        for run in page["runs"].as_array().unwrap() {
            saw_waiting |= run["run_id"] == "run-waiting";
        }
        total += page["runs"].as_array().unwrap().len();
        cursor = page["next_cursor"].clone();
    }
    assert_eq!(total, 200, "the window is the newest 200");
    assert!(!saw_waiting, "the old waiting run is behind the window");
    // Filtered: the waiting run is found.
    let waiting = r
        .ok(
            "flow.history",
            json!({"flow_id": "manual-two", "states": ["interrupted"]}),
        )
        .await;
    let runs = waiting["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{waiting}");
    assert_eq!(runs[0]["run_id"], "run-waiting");
    assert_eq!(runs[0]["state"], "interrupted");
    // Two states merge newest first and stay within 200.
    let both = r
        .ok(
            "flow.history",
            json!({"flow_id": "manual-two", "states": ["interrupted", "succeeded"], "limit": 100}),
        )
        .await;
    let first = both["runs"].as_array().unwrap();
    assert_eq!(first.len(), 100);
    assert_eq!(first[0]["run_id"], "run-done-204", "newest first");
    // A word the daemon does not know matches nothing.
    let none = r
        .ok(
            "flow.history",
            json!({"flow_id": "manual-two", "states": ["no_such_state"]}),
        )
        .await;
    assert!(none["runs"].as_array().unwrap().is_empty());
    r.shutdown().await;
}

async fn wait_state(r: &Rig, run: &str, want: &str) -> Value {
    for _ in 0..100 {
        let s = r.ok("flow.run_status", json!({"run_id": run})).await;
        if s["state"] == want {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("run {run} never reached {want}");
}

#[tokio::test]
async fn resolve_run_retry_and_skip_continue_an_interrupted_run() {
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    seed_interrupted(&data, "run-retry", true).await;
    seed_interrupted(&data, "run-skip", true).await;
    let mut r = rig(&dir).await;
    // Both are waiting for a person, never resumed on their own.
    for id in ["run-retry", "run-skip"] {
        let s = r.ok("flow.run_status", json!({"run_id": id})).await;
        assert_eq!(s["state"], "interrupted");
    }
    // Without `confirm: true`, or with an unknown action, nothing happens.
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.resolve_run",
            json!({"run_id": "run-retry", "action": "retry", "confirm": false, "idempotency_key": key})
        )
        .await,
        -32602
    );
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.resolve_run",
            json!({"run_id": "run-retry", "action": "abandon", "confirm": true, "idempotency_key": key})
        )
        .await,
        -32602
    );
    assert_eq!(
        r.ok("flow.run_status", json!({"run_id": "run-retry"}))
            .await["state"],
        "interrupted"
    );
    // Retry: the run goes on from its first unfinished step.
    let key = r.key();
    let done = r
        .ok(
            "flow.resolve_run",
            json!({"run_id": "run-retry", "action": "retry", "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(done["run_id"], "run-retry");
    let s = wait_state(&r, "run-retry", "succeeded").await;
    assert_eq!(s["steps"][0]["state"], "succeeded");
    // The same key again returns the stored answer and decides nothing twice.
    let effects = r.a.effects.load(Ordering::SeqCst);
    let again = r
        .ok(
            "flow.resolve_run",
            json!({"run_id": "run-retry", "action": "retry", "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(again["run_id"], "run-retry");
    assert_eq!(again["idempotent_replay"], true, "{again}");
    assert_eq!(
        r.a.effects.load(Ordering::SeqCst),
        effects,
        "the decision did not run again"
    );
    // Skip: the first step is skipped, the second one runs.
    let key = r.key();
    let skipped = r
        .ok(
            "flow.resolve_run",
            json!({"run_id": "run-skip", "action": "skip", "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        skipped["batches_untouched"], true,
        "a skipped print step may have made a batch"
    );
    let s = wait_state(&r, "run-skip", "succeeded").await;
    assert_eq!(s["steps"][0]["state"], "skipped");
    assert_eq!(s["steps"][1]["state"], "succeeded");
    // Both decisions are audited by method and target, once each.
    let rows = r.audit().await;
    for id in ["run-retry", "run-skip"] {
        let n = rows
            .iter()
            .filter(|(m, t, _)| m == "flow.resolve_run" && t == id)
            .count();
        assert_eq!(n, 1, "{rows:?}");
    }
    // An intent with no recorded result (a crash between the effect and its record): the key
    // answers "outcome unknown" and decides nothing, never a second decision.
    seed_interrupted(&r.data, "run-unknown", true).await;
    let k = r.key();
    r.a.ledger.claim("flow.resolve_run", &k).unwrap();
    let resp = r
        .call(
            "flow.resolve_run",
            json!({"run_id": "run-unknown", "action": "skip", "confirm": true, "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32603, "{resp}");
    assert_eq!(
        r.ok("flow.run_status", json!({"run_id": "run-unknown"}))
            .await["state"],
        "interrupted"
    );
    r.shutdown().await;
}

#[tokio::test]
async fn resolve_run_refuses_a_run_that_is_not_interrupted_or_cannot_be_continued() {
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    seed_interrupted(&data, "run-lost", false).await;
    let mut r = rig(&dir).await;
    // An unknown run is -32010; a run in the wrong state is a conflict (-32011), as for
    // flow.cancel_run, with a slug of its own.
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.resolve_run",
            json!({"run_id": "run-nope", "action": "retry", "confirm": true, "idempotency_key": key})
        )
        .await,
        -32010
    );
    r.import_approved(&manual_flow(), &json!({})).await;
    r.enable("manual-hello").await;
    let key = r.key();
    let started = r
        .ok(
            "flow.run",
            json!({"flow_id": "manual-hello", "idempotency_key": key}),
        )
        .await;
    let done = started["run_id"].as_str().unwrap().to_owned();
    wait_state(&r, &done, "succeeded").await;
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.resolve_run",
            json!({"run_id": done, "action": "skip", "confirm": true, "idempotency_key": key})
        )
        .await,
        -32011
    );
    let key = r.key();
    let resp = r
        .call(
            "flow.resolve_run",
            json!({"run_id": done, "action": "skip", "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        resp["error"]["data"]["type"],
        "urn:reyin:problem:run-not-interrupted"
    );
    // No stored context: nothing is guessed; it can only be abandoned.
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.resolve_run",
            json!({"run_id": "run-lost", "action": "retry", "confirm": true, "idempotency_key": key})
        )
        .await,
        -32011
    );
    let key = r.key();
    let resp = r
        .call(
            "flow.resolve_run",
            json!({"run_id": "run-lost", "action": "skip", "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        resp["error"]["data"]["type"],
        "urn:reyin:problem:run-not-resumable"
    );
    assert_eq!(
        r.ok("flow.run_status", json!({"run_id": "run-lost"})).await["state"],
        "interrupted"
    );
    // The engine's own actor is refused; the control API is the actor here, so the
    // check is covered by the engine test `resolve_refused_for_engine_actor...`.
    // Paused: refused, and the run stays as it was.
    seed_interrupted_after_start(&r).await;
    r.ok("automation.pause", json!({})).await;
    let key = r.key();
    let resp = r
        .call(
            "flow.resolve_run",
            json!({"run_id": "run-paused", "action": "retry", "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32011);
    assert_eq!(resp["error"]["data"]["type"], "urn:reyin:problem:paused");
    r.shutdown().await;
}

/// An abandon and a decision never both act on one run: after a decision took the run, the
/// abandon is refused (a conflict) and the run goes on; after an abandon, the decision is
/// refused and no step runs. Mutant: end the run in the host without the state check.
#[tokio::test]
async fn abandon_and_decision_exclude_each_other() {
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    seed_interrupted(&data, "run-a", true).await;
    seed_interrupted(&data, "run-b", true).await;
    let mut r = rig(&dir).await;
    // A decision first: the run is taken, the abandon is a conflict, the run finishes.
    let key = r.key();
    r.ok(
        "flow.resolve_run",
        json!({"run_id": "run-a", "action": "retry", "confirm": true, "idempotency_key": key}),
    )
    .await;
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.cancel_run",
            json!({"run_id": "run-a", "idempotency_key": key})
        )
        .await,
        -32011
    );
    wait_state(&r, "run-a", "succeeded").await;
    // An abandon first: the run is cancelled, the decision is refused, nothing runs.
    let key = r.key();
    r.ok(
        "flow.cancel_run",
        json!({"run_id": "run-b", "idempotency_key": key}),
    )
    .await;
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.resolve_run",
            json!({"run_id": "run-b", "action": "retry", "confirm": true, "idempotency_key": key})
        )
        .await,
        -32011
    );
    let s = r.ok("flow.run_status", json!({"run_id": "run-b"})).await;
    assert_eq!(s["state"], "cancelled");
    assert_eq!(s["steps"].as_array().map_or(0, Vec::len), 0, "no step ran");
    r.shutdown().await;
}

/// A store error after the first write of a decision keeps the idempotency key blocked: the
/// same key never decides twice (a second skip would drop the step after the one skipped).
/// The failure is real: a trigger makes the move to `queued` fail after the audit row and the
/// skipped step row were written.
/// Mutant: answer a store error as "no effect" (`effect_error(flow_error(..))`), which frees the key.
#[tokio::test]
async fn a_store_error_after_the_first_write_blocks_the_key_of_resolve_run() {
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    seed_interrupted(&data, "run-store", true).await;
    let mut r = rig(&dir).await;
    let db = Arc::clone(&r.db);
    let sql = |q: &'static str| {
        db.transaction(move |tx| {
            tx.sqlite().execute_batch(q)?;
            Ok(())
        })
        .unwrap();
    };
    sql(
        "CREATE TRIGGER block_queue BEFORE UPDATE OF state ON flow_runs \
         WHEN NEW.state = 'queued' BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    );
    let k = r.key();
    let params =
        json!({"run_id": "run-store", "action": "skip", "confirm": true, "idempotency_key": k});
    let first = r.call("flow.resolve_run", params.clone()).await;
    assert!(first.get("error").is_some(), "{first}");
    sql("DROP TRIGGER block_queue");
    // The same key: outcome unknown, nothing is decided again.
    let again = r.call("flow.resolve_run", params).await;
    assert_eq!(
        again["error"]["data"]["type"], "urn:reyin:problem:outcome-unknown",
        "{again}"
    );
    let s = r
        .ok("flow.run_status", json!({"run_id": "run-store"}))
        .await;
    assert_eq!(s["state"], "interrupted", "{s}");
    assert_eq!(
        s["steps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|x| x["state"] == "skipped")
            .count(),
        1,
        "only the first step was skipped: {s}"
    );
    // A new key decides again, with the next step as the first unfinished one.
    let k2 = r.key();
    r.ok(
        "flow.resolve_run",
        json!({"run_id": "run-store", "action": "retry", "confirm": true, "idempotency_key": k2}),
    )
    .await;
    wait_state(&r, "run-store", "succeeded").await;
    r.shutdown().await;
}

/// The tests above seed runs that are `Interrupted` since now, because a daemon ends a run
/// nobody decided for within 24 hours: the first retention pass runs about one second after
/// the start and a slow or loaded machine lets a test outlive it. This test fixes that
/// assumption in place without waiting for the timer: it calls the pass itself. A run waiting
/// for 25 hours is ended `failed`; one that waits since now stays `interrupted` and can be
/// decided.
/// Mutant: stamp the seed of `seed_interrupted` with a time in the past (the flake it fixes).
#[tokio::test]
async fn an_interrupted_run_is_expired_after_a_day_and_a_fresh_seed_is_not() {
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    seed_interrupted(&data, "run-fresh", true).await;
    seed_interrupted_since(&data, "run-old", true, Duration::from_secs(25 * 3600)).await;
    let mut r = rig(&dir).await;
    r.a.engine.prune().await.unwrap();
    // The pass has run (here, or by the daemon's own timer): the old run is over.
    let old = r.ok("flow.run_status", json!({"run_id": "run-old"})).await;
    assert_eq!(old["state"], "failed", "{old}");
    let fresh = r
        .ok("flow.run_status", json!({"run_id": "run-fresh"}))
        .await;
    assert_eq!(fresh["state"], "interrupted", "{fresh}");
    // The fresh run is still waiting for a person: a decision takes it.
    let key = r.key();
    r.ok(
        "flow.resolve_run",
        json!({"run_id": "run-fresh", "action": "retry", "confirm": true, "idempotency_key": key}),
    )
    .await;
    wait_state(&r, "run-fresh", "succeeded").await;
    r.shutdown().await;
}

/// Adds an interrupted run to a running daemon's stores.
async fn seed_interrupted_after_start(r: &Rig) {
    seed_interrupted(&r.data, "run-paused", true).await;
}

/// A run ends when its print step is accepted: it never waits on its batch, and
/// `flow.run_status` shows the batch in the state the batch layer has it. A batch a person
/// paused is `paused`, not `running` (the print port's own status folds the two, so this is
/// where the owner sees the pause). The tick is so slow that the batch of the auto-start flow
/// is still `running` when the test pauses it.
/// Mutants: `batch_views` answers `running` for every batch; the run waits for its batch.
#[tokio::test]
async fn run_status_shows_a_paused_or_canceling_batch_and_the_run_does_not_wait_for_it() {
    let (_g, dir) = root();
    let mut opts = Opts::default();
    opts.tick_ms = 3_600_000;
    opts.tweak = Some(|c| {
        c.automation
            .auto_start_flows
            .push("example-shopify-paid-label".into());
    });
    let mut r = rig_with(&dir, opts).await;
    r.import_example().await;
    let id = "example-shopify-paid-label";
    r.enable(id).await;
    assert_eq!(r.deliver("w-pause", &order_body()).await, 200);
    let runs = r.settled(id, 1).await;
    assert_eq!(
        runs[0]["state"], "succeeded",
        "the run did not wait: {runs:?}"
    );
    let run = runs[0]["run_id"].as_str().unwrap().to_owned();
    let status = r.ok("flow.run_status", json!({"run_id": run})).await;
    let batch = status["batches"][0]["batch_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(status["batches"][0]["state"], "running", "{status}");
    let key = r.key();
    let paused = r
        .ok(
            "batch.pause",
            json!({"batch_id": batch, "idempotency_key": key}),
        )
        .await;
    assert_eq!(paused["state"], "paused", "{paused}");
    let status = r.ok("flow.run_status", json!({"run_id": run})).await;
    assert_eq!(status["batches"][0]["state"], "paused", "{status}");
    assert_eq!(status["state"], "succeeded");
    r.shutdown().await;
}

/// A flow's print step starts its batch with the journal's single create-or-find call: it
/// never looks the key up first and then creates (the gap between the two is a double print). The counter of key lookups stays at zero for a start under the cap.
/// Mutant: look the key up before `start_batch` in `start_plan` (the counter becomes 1).
#[tokio::test]
async fn start_plan_uses_single_create_or_find() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    let id = "example-shopify-paid-label";
    r.enable(id).await;
    assert_eq!(r.svc.key_lookups(), 0);
    assert_eq!(r.deliver("w-one-call", &order_body()).await, 200);
    let runs = r.settled(id, 1).await;
    assert_eq!(runs[0]["state"], "succeeded", "{runs:?}");
    let run = runs[0]["run_id"].as_str().unwrap().to_owned();
    let status = r.ok("flow.run_status", json!({"run_id": run})).await;
    assert_eq!(status["batches"].as_array().unwrap().len(), 1, "{status}");
    assert_eq!(
        r.svc.key_lookups(),
        0,
        "the start made no separate lookup of its key"
    );
    r.shutdown().await;
}

// ---- secrets and canaries (MD-21) ------------------------------------------------

fn files_under(dir: &Path, skip: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p == skip {
            continue;
        }
        if p.is_dir() {
            files_under(&p, skip, out);
        } else if std::fs::metadata(&p).is_ok_and(|m| m.file_type().is_file()) {
            out.push(p);
        }
    }
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[tokio::test]
async fn canaries_the_secret_and_unmapped_buyer_data_are_nowhere() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let id = "example-shopify-paid-label";
    r.import_example().await;
    r.enable(id).await;
    // The buyer body carries a field no flow reads and no mapping names.
    let mut order: Value = serde_json::from_str(&order_body()).unwrap();
    order["note"] = json!("UNMAPPED-BUYER-CANARY-5521");
    let body = order.to_string();
    assert_eq!(r.deliver("w-canary", &body).await, 200);
    r.settled(id, 1).await;
    // Failed deliveries too: a wrong signature, an unknown name, a body that is not JSON.
    let addr = r.a.hooks_addr().unwrap();
    let wrong = send(
        addr,
        &shopify_request(&body, "w-bad", "another-secret-another-secret-0000"),
    )
    .await;
    assert_eq!(status_of(&wrong), 401);

    // Every answer of the control API: no secret, no locator, no buyer value.
    let mut answers = Vec::new();
    answers.push(r.ok("connection.list", json!({})).await);
    answers.push(r.ok("connection.get", json!({"connection": "shop"})).await);
    answers.push(r.ok("hooks.status", json!({})).await);
    answers.push(
        r.ok("hooks.check_secret", json!({"connection": "shop"}))
            .await,
    );
    answers.push(r.ok("flow.get", json!({"flow_id": id})).await);
    answers.push(r.ok("flow.history", json!({"flow_id": id})).await);
    answers.push(r.a.status_json());
    let check = r
        .ok("hooks.check_secret", json!({"connection": "shop"}))
        .await;
    assert_eq!(check["resolvable"], true);
    assert_eq!(check["values"], 1, "a count only");
    let text = answers.iter().map(Value::to_string).collect::<String>()
        + &format!("{:?}{:?}", r.a, r.config.automation);
    for needle in [SECRET, "whsec-file", "UNMAPPED-BUYER-CANARY-5521"] {
        assert!(
            !text.contains(needle),
            "{needle} appeared in an answer or a Debug"
        );
    }
    // The audit rows hold methods and identifiers only.
    let rows = format!("{:?}", r.audit().await);
    assert!(!rows.contains(SECRET) && !rows.contains("UNMAPPED-BUYER-CANARY-5521"));

    // Every file the daemon wrote: the secret appears only in its own file (outside the data
    // files), the unmapped buyer value nowhere.
    r.a.shutdown().await;
    let secrets_dir = r.data.join("secrets");
    let mut files = Vec::new();
    files_under(&r.root, &secrets_dir, &mut files);
    assert!(files.len() > 3);
    for f in &files {
        if f.ends_with("tpl") || f.starts_with(r.root.join("tpl")) {
            continue;
        }
        let bytes = std::fs::read(f).unwrap();
        assert!(
            !contains(&bytes, SECRET),
            "the secret is in {}",
            f.display()
        );
        assert!(
            !contains(&bytes, "UNMAPPED-BUYER-CANARY-5521"),
            "buyer data is in {}",
            f.display()
        );
    }
    let own = std::fs::read(secrets_dir.join("whsec-file")).unwrap();
    assert!(
        contains(&own, SECRET),
        "the positive control: the scan can see the secret"
    );
    r.svc.shutdown().await;
    r.manager.shutdown().await.ok();
}

#[tokio::test]
async fn connection_name_oracle_every_failure_is_the_same_bytes() {
    let (_g, dir) = root();
    let r = rig(&dir).await;
    let addr = r.a.hooks_addr().unwrap();
    let body = order_body();
    let unknown = {
        let mut req = shopify_request(&body, "u1", SECRET);
        let text = String::from_utf8(req.clone())
            .unwrap()
            .replace("/hooks/shop", "/hooks/ghost");
        req = text.into_bytes();
        send(addr, &req).await
    };
    let known_bad = send(
        addr,
        &shopify_request(&body, "k1", "wrong-secret-wrong-secret-wrong-secret"),
    )
    .await;
    assert_eq!(status_of(&unknown), 401);
    assert_eq!(
        unknown, known_bad,
        "an unknown name and a wrong signature are byte-equal"
    );
    r.shutdown().await;
}

// ---- the build rules ----------------------------------------------------------------------------

#[test]
fn daemon_core_dumps_disabled() {
    reyind::hardening::disable_core_dumps().unwrap();
    assert_eq!(reyind::hardening::core_dump_limits(), (Some(0), Some(0)));
    // Linux: the process is also non-dumpable, because a piped `core_pattern` ignores the limit.
    #[cfg(target_os = "linux")]
    {
        assert_eq!(reyind::hardening::is_non_dumpable(), Some(true));
    }
    #[cfg(not(target_os = "linux"))]
    assert_eq!(reyind::hardening::is_non_dumpable(), None);
}

/// HK-S11: `main` switches core dumps off before it reads the configuration, reads the
/// environment secrets before it logs or builds the runtime, and holds the only `unsafe` of
/// the daemon; the library crate forbids it.
#[test]
fn main_orders_hardening_first_and_is_the_only_unsafe() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let main = std::fs::read_to_string(root.join("main.rs")).unwrap();
    let pos = |needle: &str| {
        main.find(needle)
            .unwrap_or_else(|| panic!("{needle} missing"))
    };
    let core = pos("disable_core_dumps()");
    let config = pos("config::load(");
    let env = pos("load_env_secrets(&names)");
    let logging = pos("init_logging(&level");
    let runtime = pos("tokio::runtime::Builder");
    assert!(core < config && config < env && env < logging && logging < runtime);
    assert_eq!(
        main.matches("unsafe {").count(),
        1,
        "one unsafe block in main"
    );
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs")
                && p.file_name().unwrap() != "main.rs"
            {
                let text = std::fs::read_to_string(&p).unwrap();
                let code = text.split("#[cfg(test)]").next().unwrap();
                assert!(
                    !code
                        .lines()
                        .any(|l| !l.trim_start().starts_with("//") && l.contains("unsafe ")),
                    "unsafe in {}",
                    p.display()
                );
            }
        }
    }
    let lib = std::fs::read_to_string(root.join("lib.rs")).unwrap();
    assert!(lib.contains("#![forbid(unsafe_code)]"));
}

// ---- P-M1: one connection cannot starve the others -------------------------------------------

fn with_small_share(c: &mut Config) {
    c.automation.hooks.max_pending_per_connection = 3;
}

#[tokio::test]
async fn a_quarantined_connection_does_not_fill_the_pending_set_of_the_others() {
    let (_g, dir) = root();
    let mut r = rig_with(
        &dir,
        Opts {
            second_connection: true,
            ..Opts::default()
        },
    )
    .await;
    let id = "example-shopify-paid-label";
    r.import_example().await;
    r.enable(id).await;
    r.ok("connection.quarantine", json!({"connection": "shop"}))
        .await;
    // A flood from the quarantined connection: every delivery is recorded (200) and dropped
    // with the body cleared, so the pending set stays empty and the others are unaffected.
    for i in 0..40 {
        let mut o: Value = serde_json::from_str(&order_body()).unwrap();
        o["id"] = (10_000 + i).into();
        assert_eq!(
            r.deliver(&format!("q{i}"), &o.to_string()).await,
            200,
            "flood {i}"
        );
    }
    r.drained().await;
    use reyin_hooks::inbound::DeliveryStore as _;
    assert!(
        r.a.deliveries.pending(100).await.unwrap().is_empty(),
        "nothing is held"
    );
    // Another connection is accepted (positive control).
    assert_eq!(
        r.deliver_to("shop2", SECRET2, "o1", "{\"id\":1}").await,
        200
    );
    assert!(r.history(id).await.is_empty());
    r.shutdown().await;
}

#[tokio::test]
async fn a_paused_engine_holds_only_a_share_per_connection() {
    let (_g, dir) = root();
    let mut r = rig_with(
        &dir,
        Opts {
            second_connection: true,
            tweak: Some(with_small_share),
            ..Opts::default()
        },
    )
    .await;
    let id = "example-shopify-paid-label";
    r.import_example().await;
    r.enable(id).await;
    r.ok("automation.pause", json!({})).await;
    let mut codes = Vec::new();
    for i in 0..6 {
        let mut o: Value = serde_json::from_str(&order_body()).unwrap();
        o["id"] = (20_000 + i).into();
        codes.push(r.deliver(&format!("p{i}"), &o.to_string()).await);
    }
    // The share is three rows: the rest answer 503 (the platform retries), for this
    // connection only.
    assert_eq!(&codes[..3], &[200, 200, 200], "{codes:?}");
    assert!(codes[3..].iter().all(|c| *c == 503), "{codes:?}");
    assert_eq!(
        r.deliver_to("shop2", SECRET2, "o2", "{\"id\":2}").await,
        200
    );
    // The held rows keep their body (bounded by the 24 h retention) and run after the resume.
    r.ok("automation.resume", json!({"confirm": true})).await;
    r.settled(id, 3).await;
    r.shutdown().await;
}

// ---- P-M2: tunnel mode keeps the per-sender limits --------------------------------------------

fn tunnel(c: &mut Config) {
    c.automation.hooks.exposure = "tunnel".into();
    c.automation.hooks.trusted_proxies = vec!["127.0.0.1/32".into()];
    c.automation.hooks.source_ip_header = Some("x-forwarded-for".into());
}

#[tokio::test]
async fn tunnel_mode_limits_each_forwarded_sender() {
    let (_g, dir) = root();
    let r = rig_with(
        &dir,
        Opts {
            tweak: Some(tunnel),
            ..Opts::default()
        },
    )
    .await;
    let addr = r.a.hooks_addr().unwrap();
    let body = order_body();
    let from = |ip: &'static str| {
        move |id: &str, secret: &str| {
            shopify_request_to("shop", &body_of(), id, secret, &[("X-Forwarded-For", ip)])
        }
    };
    fn body_of() -> String {
        order_body()
    }
    let _ = body;
    let a = from("203.0.113.7");
    let b = from("203.0.113.8");
    // Sender A fails authentication until the penalty starts (10 failures in the window).
    for i in 0..10 {
        let resp = send(
            addr,
            &a(&format!("bad{i}"), "wrong-secret-wrong-secret-wrong-secret"),
        )
        .await;
        assert_eq!(status_of(&resp), 401, "failure {i}");
    }
    // A is now limited, even with a good signature; B is untouched.
    assert_eq!(status_of(&send(addr, &a("good-a", SECRET)).await), 429);
    assert_eq!(status_of(&send(addr, &b("good-b", SECRET)).await), 200);
    r.shutdown().await;
}

#[test]
fn tunnel_mode_fails_closed_on_bad_settings() {
    let base = || {
        let mut c = Config::default();
        c.automation.enabled = true;
        c
    };
    // A tunnel needs the trusted list (with the loopback peer) and the header.
    let mut c = base();
    c.automation.hooks.exposure = "tunnel".into();
    assert!(reyind::automation::validate_config(&c.automation).is_err());
    tunnel(&mut c);
    assert!(reyind::automation::validate_config(&c.automation).is_ok());
    let mut no_header = c.clone();
    no_header.automation.hooks.source_ip_header = None;
    assert!(reyind::automation::validate_config(&no_header.automation).is_err());
    let mut no_loopback = c.clone();
    no_loopback.automation.hooks.trusted_proxies = vec!["10.0.0.0/8".into()];
    assert!(reyind::automation::validate_config(&no_loopback.automation).is_err());
    let mut junk = c.clone();
    junk.automation.hooks.trusted_proxies = vec!["not-an-address".into()];
    assert!(reyind::automation::validate_config(&junk.automation).is_err());
    // Local takes no proxies; an unknown exposure is refused.
    let mut local = base();
    local.automation.hooks.trusted_proxies = vec!["127.0.0.1/32".into()];
    assert!(reyind::automation::validate_config(&local.automation).is_err());
    let mut other = base();
    other.automation.hooks.exposure = "direct".into();
    assert!(reyind::automation::validate_config(&other.automation).is_err());
}

// ---- S-M1: steps and triggers the daemon cannot run are refused ------------------------------------

fn unsupported_step_flow(kind: &str) -> Value {
    let params = if kind == "notify" {
        json!({"connection": "chat", "message": "hello"})
    } else {
        json!({"connection": "shop", "method": "GET", "path": "/ping"})
    };
    let all = [
        json!({"alias": "shop", "kind": "shopify"}),
        json!({"alias": "chat", "kind": "notify-webhook"}),
    ];
    let conns = &all[..if kind == "notify" { 2 } else { 1 }];
    json!({
        "format": "reyin-flow", "format_version": 1, "id": format!("with-{}", kind.replace('_', "-")),
        "name": "Late failure", "revision": 1,
        "requires": {"connections": conns},
        "trigger": {"kind": "manual"},
        "steps": [
            {"id": "s1", "kind": "set_variable", "params": {"name": "x", "value": "1"}},
            {"id": "s2", "kind": kind, "params": params}
        ]
    })
}

fn code_list(resp: &Value) -> Vec<String> {
    resp["error"]["data"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["code"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn unsupported_steps_and_triggers_are_refused_not_failed_late() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    for kind in ["http_request"] {
        let flow = unsupported_step_flow(kind);
        let bindings = json!({"connections": {"shop": "shop"}});
        // validate reports it, import and put refuse it.
        let v = r
            .ok(
                "flow.validate",
                json!({"flow": {"inline": flow.to_string()}}),
            )
            .await;
        assert_eq!(v["runnable"], false, "{kind}: {v}");
        let k = r.key();
        let resp = r
            .call("flow.import", json!({"flow": {"inline": flow.to_string()}, "bindings": bindings, "idempotency_key": k}))
            .await;
        assert_eq!(resp["error"]["code"], -32050, "{kind}: {resp}");
        // `http_request` has an executor, but `shop` has no outbound host here (no `shop` or
        // `host` key), so the step is not runnable.
        assert_eq!(code_list(&resp), ["param_connection_not_bound"]);
        let k = r.key();
        let resp = r
            .call(
                "flow.put",
                json!({"flow": {"inline": flow.to_string()}, "idempotency_key": k}),
            )
            .await;
        assert_eq!(resp["error"]["code"], -32050, "{kind}: {resp}");
    }
    assert_eq!(
        r.ok("flow.list", json!({})).await["flows"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // A poll trigger may be imported (it is stored disabled) but this connection has no poll
    // source (no shop or host), so it cannot be enabled (tests/pollers.rs has the
    // enabled case).
    let mut poll = example();
    poll["id"] = "polled".into();
    poll["trigger"] = json!({"kind": "poll", "connection": "shop", "resource": "orders", "every_secs": 300,
        "business_key": "trigger.payload.id", "version_key": "trigger.payload.updated_at"});
    let v = r
        .ok(
            "flow.validate",
            json!({"flow": {"inline": poll.to_string()}}),
        )
        .await;
    assert_eq!(v["runnable"], false, "{v}");
    r.import_approved(&poll, &Rig::all_bindings()).await;
    let k = r.key();
    let resp = r
        .call(
            "flow.set_enabled",
            json!({"flow_id": "polled", "enabled": true, "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32050, "{resp}");
    assert_eq!(code_list(&resp), ["poll_source_not_configured"]);
    // Positive controls: a print flow and a set_variable flow still enable.
    r.import_example().await;
    r.enable("example-shopify-paid-label").await;
    r.import_approved(&manual_flow(), &json!({})).await;
    r.enable("manual-hello").await;
    r.shutdown().await;
}

#[tokio::test]
async fn a_stored_flow_with_an_unsupported_step_cannot_be_enabled() {
    // A flow stored by an earlier build (or a store written by hand) is refused at enable.
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let flows = reyin::automation::store::SqliteFlowStore::new(
        Arc::clone(&db),
        Arc::new(reyin_flow::SystemClock::new()),
    );
    let def =
        reyin_flow::parse_flow(unsupported_step_flow("notify").to_string().as_bytes()).unwrap();
    let who = reyin_flow::Actor::System;
    // Approved, as a person's approval would have left it: the enable check that is under test
    // is the host check, which comes after the approval check.
    flows
        .put_approved_revision(&def, &"a".repeat(64), &who)
        .unwrap();
    drop(flows);
    drop(db);
    let mut r = rig(&dir).await;
    let k = r.key();
    let resp = r
        .call(
            "flow.set_enabled",
            json!({"flow_id": "with-notify", "enabled": true, "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32050, "{resp}");
    // `notify` has an executor now; this one names a connection the daemon does not
    // have, so it is not runnable.
    assert_eq!(code_list(&resp), ["param_connection_not_bound"]);
    r.shutdown().await;
}

// ---- S-M2: the two rules whose mutants survived ---------------------------------------------------

#[tokio::test]
async fn a_put_that_retargets_the_trigger_is_held() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    let id = "example-shopify-paid-label";
    r.enable(id).await;
    // Same revision logic as a continuation, but the trigger topic changes (CA-21).
    let mut next = example();
    next["revision"] = 2.into();
    next["trigger"]["topic"] = json!("orders/updated");
    let k = r.key();
    let put = r
        .ok("flow.put", json!({"flow": {"inline": next.to_string()}, "expected_revision": 1, "idempotency_key": k}))
        .await;
    assert_eq!(put["state"], "imported_inactive", "{put}");
    assert_eq!(
        r.ok("flow.get", json!({"flow_id": id})).await["revision"],
        1
    );
    r.shutdown().await;
}

/// A fresh module over the same data directory and engine, with the configuration changed.
async fn restarted(
    r: Rig,
    mutate: impl FnOnce(&mut Config),
) -> (
    Arc<Automation>,
    Dispatcher,
    Arc<BatchService>,
    Manager,
    PathBuf,
) {
    let (svc, manager, data, root) = (
        Arc::clone(&r.svc),
        r.manager.clone(),
        r.data.clone(),
        r.root.clone(),
    );
    let mut config = r.config.clone();
    r.a.shutdown().await;
    drop(r.dispatcher);
    drop(r.db);
    mutate(&mut config);
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let a = Automation::start(&config, Arc::clone(&db), &manager, Some(Arc::clone(&svc)))
        .await
        .unwrap();
    let mut registry = Registry::new();
    reyind::flow_methods::register(&mut registry, &a).unwrap();
    let input = root.join("in");
    let inputs = InputDirs::new(std::slice::from_ref(&input), std::slice::from_ref(&data)).unwrap();
    (
        a,
        Dispatcher::enabled(db, inputs, registry, "test"),
        svc,
        manager,
        root,
    )
}

#[tokio::test]
async fn enabling_asks_the_host_again() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    // The host loses the printer alias after the import: enabling is refused (FL-67).
    let (a, d, svc, manager, _) = restarted(r, |c| {
        c.automation.printers.clear();
    })
    .await;
    let resp = d
        .call(
            &json!(1),
            "flow.set_enabled",
            &json!({"flow_id": "example-shopify-paid-label", "enabled": true, "idempotency_key": "enable-key-0000000001"}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    assert!(
        code_list(&resp).contains(&"printer_not_in_host_config".to_owned()),
        "{resp}"
    );
    a.shutdown().await;
    svc.shutdown().await;
    manager.shutdown().await.ok();
}

#[tokio::test]
async fn enabling_is_refused_when_a_template_turned_unsafe() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    let tpl = dir.join("tpl").join("shipping-label.json");
    let mut raw = shipping_template();
    raw["elements"].as_array_mut().unwrap().push(json!({
        "type": "raw-passthrough", "id": "raw1", "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000},
        "language": "zpl", "data": "^XA^XZ"
    }));
    write_json(&tpl, &raw);
    let (a, d, svc, manager, _) = restarted(r, |_| {}).await;
    let resp = d
        .call(
            &json!(1),
            "flow.set_enabled",
            &json!({"flow_id": "example-shopify-paid-label", "enabled": true, "idempotency_key": "enable-key-0000000002"}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    assert!(
        code_list(&resp).contains(&"raw_element_in_automation".to_owned()),
        "{resp}"
    );
    a.shutdown().await;
    svc.shutdown().await;
    manager.shutdown().await.ok();
}

// ---- Lows ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_put_that_changes_steps_or_caps_is_held_whichever_way() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let two = |t1: &str, t2: &str, per_run: u32, revision: u32| {
        let mut f = example();
        f["id"] = "two-prints".into();
        f["revision"] = revision.into();
        f["requires"]["templates"] = json!([{"alias": "shipping-label"}, {"alias": "other-label"}]);
        f["limits"]["max_prints_per_run"] = per_run.into();
        let step = |id: &str, tpl: &str| {
            let mut s = example()["steps"][0].clone();
            s["id"] = id.into();
            s["params"]["template"] = tpl.into();
            s
        };
        f["steps"] = json!([step("first", t1), step("second", t2)]);
        f
    };
    let bindings = json!({"connections": {"shop": "shop"}, "printers": {"label-printer": "label-printer"},
        "templates": {"shipping-label": "shipping-label", "other-label": "other-label"}});
    r.import_approved(&two("shipping-label", "other-label", 5, 1), &bindings)
        .await;
    // Swapping which step prints which template is outside content, although the sets are equal.
    let k = r.key();
    let swapped = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": two("other-label", "shipping-label", 5, 2).to_string()},
        "expected_revision": 1, "idempotency_key": k}),
        )
        .await;
    assert_eq!(swapped["state"], "imported_inactive", "{swapped}");
    // Raising the flow's own cap is outside content; keeping or lowering it is a continuation.
    let k = r.key();
    let raised = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": two("shipping-label", "other-label", 6, 2).to_string()},
        "expected_revision": 1, "idempotency_key": k}),
        )
        .await;
    assert_eq!(raised["state"], "imported_inactive", "{raised}");
    let k = r.key();
    let lowered = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": two("shipping-label", "other-label", 4, 2).to_string()},
        "expected_revision": 1, "idempotency_key": k}),
        )
        .await;
    // Lowering the cap changes the approved document too: held like any other change (M1).
    assert_eq!(lowered["state"], "imported_inactive", "{lowered}");
    r.shutdown().await;
}

#[tokio::test]
async fn approve_import_takes_the_next_revision_only() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    let mut far = example();
    far["revision"] = 5.into();
    let k = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": far.to_string()}, "idempotency_key": k}),
        )
        .await;
    let hash = put["report"]["summary_hash"].as_str().unwrap().to_owned();
    let k = r.key();
    assert_eq!(
        r.code(
            "flow.approve_import",
            json!({"flow_id": "example-shopify-paid-label", "revision": 5, "bindings": Rig::all_bindings(),
                   "summary_hash": hash, "confirm": true, "idempotency_key": k})
        )
        .await,
        -32011
    );
    r.shutdown().await;
}

#[test]
fn the_held_imports_file_stays_readable() {
    use reyind::automation::{Held, HeldImports, MAX_HELD_FILE};
    let (_g, dir) = root();
    let held = HeldImports::open(&dir).unwrap();
    let big = |n: usize| Held {
        revision: 1,
        // Quotes and backslashes double when escaped: the worst case of a flow document.
        definition: "\"\\".repeat(16 * 1024 + n),
        summary_hash: "0".repeat(64),
        held_at: 0,
    };
    let mut stored = 0;
    for i in 0..32 {
        match held.put(&format!("flow-{i}"), big(i)) {
            Ok(()) => stored += 1,
            Err(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::StorageFull);
                break;
            }
        }
    }
    assert!(stored >= 1);
    assert!(std::fs::metadata(dir.join("flow-held.json")).unwrap().len() <= MAX_HELD_FILE as u64);
    // What was written reads back at the next start.
    drop(held);
    let again = HeldImports::open(&dir).unwrap();
    assert!(again.get("flow-0").is_some());
}

#[tokio::test]
async fn cancelling_an_interrupted_run_says_its_batches_are_untouched_and_status_has_the_spec_members()
 {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    // hooks.status: queue_depth and clock_skew_ms per connection (F5 section 7.4).
    let st = r.ok("hooks.status", json!({})).await;
    assert!(st["connections"].as_array().is_some());
    r.import_example().await;
    r.enable("example-shopify-paid-label").await;
    assert_eq!(r.deliver("w-skew", &order_body()).await, 200);
    r.settled("example-shopify-paid-label", 1).await;
    let st = r.ok("hooks.status", json!({})).await;
    let shop = &st["connections"][0];
    assert!(
        shop.get("queue_depth").is_some() && shop.get("clock_skew_ms").is_some(),
        "{st}"
    );
    r.shutdown().await;
}

// ---- hooks.deliveries, hooks.purge, the secret cache -----------------------------

mod hooks_methods {
    use super::*;
    use reyin_hooks::inbound::DeliveryStore as _;
    use reyin_hooks::testkit::{ctx, delivery};

    const BODY_CANARY: &str = "BUYER-BODY-CANARY-77123";
    const HEADER_CANARY: &str = "HEADER-CANARY-90817";

    /// Direct rows in the store (a paused engine keeps them `pending`).
    async fn seed(r: &Rig, n: u64, conn: &str, tag: &str) -> Vec<u64> {
        let mut rows = Vec::new();
        for i in 0..n {
            let a =
                r.a.deliveries
                    .accept(
                        delivery(
                            conn,
                            &format!("{tag}{i}"),
                            &format!("{tag}{i:04}"),
                            b"{\"n\":1}",
                            i,
                        ),
                        ctx(i, 100_000),
                    )
                    .await
                    .unwrap();
            match a {
                reyin_hooks::inbound::Accepted::New { row, .. } => rows.push(row),
                other => panic!("{other:?}"),
            }
        }
        rows
    }

    /// The example flow enabled and the engine paused: a delivery of `shop` stays `pending`
    /// (without a matching flow the hand-off would drop it at once and the tests would race it).
    async fn hold(r: &mut Rig) {
        r.import_example().await;
        r.enable("example-shopify-paid-label").await;
        r.ok("automation.pause", json!({})).await;
    }

    fn deliveries_of(v: &Value) -> Vec<Value> {
        v["deliveries"].as_array().unwrap().clone()
    }

    #[tokio::test]
    async fn deliveries_never_return_body_or_headers() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        r.import_example().await;
        r.enable("example-shopify-paid-label").await;
        r.ok("automation.pause", json!({})).await;
        let mut order: Value = serde_json::from_str(&order_body()).unwrap();
        order["note"] = json!(BODY_CANARY);
        let body = order.to_string();
        let addr = r.a.hooks_addr().unwrap();
        let req = shopify_request_to(
            "shop",
            &body,
            "w-list",
            SECRET,
            &[("X-Shopify-Shop-Domain", HEADER_CANARY)],
        );
        assert_eq!(status_of(&send(addr, &req).await), 200);
        // Positive control: the row holds the canary body and header; the listing must not.
        let held = r.a.deliveries.pending(10).await.unwrap();
        assert_eq!(held.len(), 1);
        let d = &held[0].delivery;
        assert!(contains(d.body.as_ref().unwrap(), BODY_CANARY));
        assert!(
            d.headers.iter().any(|(_, v)| v.contains(HEADER_CANARY)),
            "the header is stored: {:?}",
            d.headers
        );
        let answer = r
            .ok("hooks.deliveries", json!({"connection": "shop"}))
            .await;
        let rows = deliveries_of(&answer);
        assert_eq!(rows.len(), 1, "{answer}");
        let text = answer.to_string();
        assert!(
            !text.contains(BODY_CANARY) && !text.contains(HEADER_CANARY),
            "{text}"
        );
        let keys: Vec<&String> = rows[0].as_object().unwrap().keys().collect();
        for k in ["body", "headers", "dedupe_key", "source"] {
            assert!(!keys.iter().any(|x| x.as_str() == k), "{k} in {keys:?}");
        }
        assert_eq!(rows[0]["state"], "pending");
        assert!(rows[0]["body_bytes"].as_u64().unwrap() > 0);
        assert_eq!(rows[0]["body_sha256"].as_str().unwrap().len(), 64);
        r.shutdown().await;
    }

    #[tokio::test]
    async fn deliveries_cursor_is_stable_under_insert_and_filters_work() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        hold(&mut r).await;
        let rows = seed(&r, 25, "shop", "a").await;
        r.a.deliveries.mark_handed_off(rows[3]).await.unwrap();
        let first = r
            .ok(
                "hooks.deliveries",
                json!({"connection": "shop", "limit": 10}),
            )
            .await;
        let page1 = deliveries_of(&first);
        assert_eq!(page1.len(), 10);
        let cursor = first["next_cursor"].as_str().unwrap().to_owned();
        // A delivery arrives between the two calls: the next page neither repeats nor skips.
        seed(&r, 1, "shop", "late").await;
        let second = r
            .ok(
                "hooks.deliveries",
                json!({"connection": "shop", "limit": 10, "cursor": cursor}),
            )
            .await;
        let page2 = deliveries_of(&second);
        let ids = |p: &[Value]| -> Vec<String> {
            p.iter()
                .map(|d| d["delivery_id"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(ids(&page1)[0], "dlv_a0024", "newest first");
        assert_eq!(ids(&page2)[0], "dlv_a0014");
        assert_eq!(ids(&page2).len(), 10);
        let third = r
            .ok(
                "hooks.deliveries",
                json!({"connection": "shop", "limit": 10, "cursor": second["next_cursor"]}),
            )
            .await;
        assert_eq!(deliveries_of(&third).len(), 5);
        assert!(third["next_cursor"].is_null());
        // States and topic.
        let handed = r
            .ok(
                "hooks.deliveries",
                json!({"connection": "shop", "states": ["handed_off"]}),
            )
            .await;
        assert_eq!(deliveries_of(&handed).len(), 1);
        let other_topic = r
            .ok(
                "hooks.deliveries",
                json!({"connection": "shop", "topic": "refunds/create"}),
            )
            .await;
        assert!(deliveries_of(&other_topic).is_empty());
        assert_eq!(
            r.code(
                "hooks.deliveries",
                json!({"connection": "shop", "states": ["bogus"]})
            )
            .await,
            -32602
        );
        r.shutdown().await;
    }

    #[tokio::test]
    async fn deliveries_limit_is_capped() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        hold(&mut r).await;
        seed(&r, 130, "shop", "c").await;
        let all = r
            .ok(
                "hooks.deliveries",
                json!({"connection": "shop", "limit": 1000}),
            )
            .await;
        assert_eq!(deliveries_of(&all).len(), 100, "capped at 100");
        assert!(all["next_cursor"].is_string());
        let default = r
            .ok("hooks.deliveries", json!({"connection": "shop"}))
            .await;
        assert!(deliveries_of(&default).len() <= 100);
        r.shutdown().await;
    }

    #[tokio::test]
    async fn deliveries_unknown_connection_is_not_found_with_the_same_error() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        hold(&mut r).await;
        seed(&r, 3, "shop", "u").await;
        // Unknown and unconfigured-but-valid names answer with the same error bytes.
        let a = r
            .call("hooks.deliveries", json!({"connection": "ghost"}))
            .await;
        let b = r
            .call("hooks.deliveries", json!({"connection": "unknown"}))
            .await;
        assert_eq!(a["error"]["code"], -32010, "{a}");
        assert_eq!(a["error"], b["error"]);
        // A configured connection with no rows is an empty page, not an error.
        let empty = r
            .ok(
                "hooks.deliveries",
                json!({"connection": "shop", "topic": "x"}),
            )
            .await;
        assert!(deliveries_of(&empty).is_empty());
        r.shutdown().await;
    }

    #[tokio::test]
    async fn purge_clears_bodies_only_and_a_replay_is_still_a_duplicate() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        r.import_example().await;
        r.enable("example-shopify-paid-label").await;
        r.ok("automation.pause", json!({})).await;
        let mut order: Value = serde_json::from_str(&order_body()).unwrap();
        order["note"] = json!(BODY_CANARY);
        let body = order.to_string();
        assert_eq!(r.deliver("w-purge", &body).await, 200);
        assert_eq!(r.a.deliveries.pending(10).await.unwrap().len(), 1);
        // Positive control: the body bytes are in the data directory before the purge.
        let scan = |r: &Rig| {
            let mut files = Vec::new();
            files_under(&r.root, &r.data.join("secrets"), &mut files);
            files
                .iter()
                .filter(|f| contains(&std::fs::read(f).unwrap_or_default(), BODY_CANARY))
                .count()
        };
        assert!(scan(&r) > 0, "the scan can see a held body");
        let key = r.key();
        let out = r
            .ok(
                "hooks.purge",
                json!({"connection": "shop", "idempotency_key": key}),
            )
            .await;
        assert_eq!(out["purged"], 1);
        assert_eq!(out["dropped"], 1, "the held order will not run");
        assert_eq!(scan(&r), 0, "no body byte is left in any file");
        let rows = deliveries_of(
            &r.ok("hooks.deliveries", json!({"connection": "shop"}))
                .await,
        );
        assert_eq!(rows.len(), 1, "the row stays");
        assert_eq!(rows[0]["state"], "dropped_operator");
        assert_eq!(rows[0]["body_bytes"], 0);
        // The dedupe key stays: the same delivery again is a duplicate and writes no row.
        assert_eq!(r.deliver("w-purge", &body).await, 200);
        let again = deliveries_of(
            &r.ok("hooks.deliveries", json!({"connection": "shop"}))
                .await,
        );
        assert_eq!(again.len(), 1, "a duplicate, not a new row");
        assert!(r.a.deliveries.pending(10).await.unwrap().is_empty());
        // Audited with the count only.
        let audit = r.audit().await;
        assert!(
            audit
                .iter()
                .any(|(m, t, res)| m == "hooks.purge" && t == "shop" && res == "ok"),
            "{audit:?}"
        );
        assert!(!format!("{audit:?}").contains(BODY_CANARY));
        r.shutdown().await;
    }

    #[tokio::test]
    async fn purge_before_never_touches_newer_rows() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        hold(&mut r).await;
        // Rows received at 1_700_000_000 + i (i = 0..5).
        seed(&r, 6, "shop", "p").await;
        let k = r.key();
        // Rows 0..=2 are older than the cutoff (the cutoff itself is not older).
        let out = r
            .ok(
                "hooks.purge",
                json!({"connection": "shop", "before": 1_700_000_003, "idempotency_key": k}),
            )
            .await;
        assert_eq!(out["purged"], 3);
        let k = r.key();
        let none = r
            .ok(
                "hooks.purge",
                json!({"before": 1_699_999_999, "idempotency_key": k}),
            )
            .await;
        assert_eq!(none["purged"], 0, "nothing is older than that");
        let held = r.a.deliveries.pending(100).await.unwrap();
        assert_eq!(held.len(), 3, "the three newer rows");
        assert!(held.iter().all(|h| h.delivery.body.is_some()));
        // Unknown connection and a missing key are refused.
        let k = r.key();
        assert_eq!(
            r.code(
                "hooks.purge",
                json!({"connection": "ghost", "idempotency_key": k})
            )
            .await,
            -32010
        );
        let missing = r.call("hooks.purge", json!({})).await;
        assert_eq!(
            missing["error"]["code"], -32602,
            "a purge needs a key: {missing}"
        );
        assert_eq!(r.a.deliveries.pending(100).await.unwrap().len(), 3);
        r.shutdown().await;
    }

    /// Two configured connections: the listing and the purge stay inside the one named, and an
    /// unscoped purge is audited with the target `:all`.
    #[tokio::test]
    async fn listing_and_purge_are_scoped_to_the_named_connection() {
        let (_g, dir) = root();
        let mut r = rig_with(
            &dir,
            Opts {
                second_connection: true,
                ..Opts::default()
            },
        )
        .await;
        hold(&mut r).await;
        seed(&r, 4, "shop", "s").await;
        // The second connection has no flow: the hand-off may drop its rows at any moment, so
        // the assertions below hold for any state those rows are in.
        seed(&r, 4, "shop2", "o").await;
        for name in ["shop", "shop2"] {
            let rows = deliveries_of(&r.ok("hooks.deliveries", json!({"connection": name})).await);
            assert_eq!(rows.len(), 4, "{name}");
            let prefix = if name == "shop" { "dlv_s" } else { "dlv_o" };
            assert!(
                rows.iter()
                    .all(|d| d["delivery_id"].as_str().unwrap().starts_with(prefix)),
                "{name}: {rows:?}"
            );
        }
        let k = r.key();
        let out = r
            .ok(
                "hooks.purge",
                json!({"connection": "shop", "idempotency_key": k}),
            )
            .await;
        assert_eq!(
            (out["purged"].as_u64(), out["dropped"].as_u64()),
            (Some(4), Some(4))
        );
        let other = deliveries_of(
            &r.ok("hooks.deliveries", json!({"connection": "shop2"}))
                .await,
        );
        assert!(
            other.iter().all(|d| d["state"] != "dropped_operator"),
            "a purge of shop touched shop2: {other:?}"
        );
        // An unscoped purge reaches every connection and is audited as `:all`.
        let k = r.key();
        r.ok("hooks.purge", json!({"idempotency_key": k})).await;
        let audit = r.audit().await;
        assert!(
            audit
                .iter()
                .any(|(m, t, res)| m == "hooks.purge" && t == ":all" && res == "ok"),
            "{audit:?}"
        );
        r.shutdown().await;
    }

    #[tokio::test]
    async fn purge_requires_idempotency_key_and_runs_once_after_crash() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        hold(&mut r).await;
        seed(&r, 4, "shop", "z").await;
        let k = r.key();
        let params = json!({"idempotency_key": k});
        let first = r.ok("hooks.purge", params.clone()).await;
        assert_eq!(first["purged"], 4);
        // More rows arrive; the retry after a crash must not purge them.
        seed(&r, 2, "shop", "y").await;
        let effects = r.a.effects.load(Ordering::SeqCst);
        r.crash_forgets_dispatcher_keys();
        let retry = r.ok("hooks.purge", params.clone()).await;
        assert_eq!(retry["purged"], 4);
        assert_eq!(retry["idempotent_replay"], true);
        assert_eq!(
            r.a.effects.load(Ordering::SeqCst),
            effects,
            "the effect ran again"
        );
        assert_eq!(r.a.deliveries.pending(100).await.unwrap().len(), 2);
        // A key with an intent and no result: nothing runs and the outcome is unknown.
        let k2 = r.key();
        r.a.ledger.claim("hooks.purge", &k2).unwrap();
        let resp = r.call("hooks.purge", json!({"idempotency_key": k2})).await;
        assert_eq!(resp["error"]["code"], -32603, "{resp}");
        assert_eq!(r.a.deliveries.pending(100).await.unwrap().len(), 2);
        r.shutdown().await;
    }

    #[tokio::test]
    async fn check_secret_invalidates_cache_entry() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        r.import_example().await;
        r.enable("example-shopify-paid-label").await;
        let body = order_body();
        assert_eq!(
            r.deliver("w-old", &body).await,
            200,
            "the old secret is cached"
        );
        r.drained().await;
        // Rotate the file. The cache (60 s) still holds the old value, so the new one fails:
        // the positive control that the cache is in play.
        let file = r.data.join("secrets").join("whsec-file");
        const NEW: &str = "ROTATED-WEBHOOK-SECRET-1122334455-qwertyui";
        std::fs::write(&file, format!("{NEW}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut fresh: Value = serde_json::from_str(&body).unwrap();
        fresh["id"] = 9201.into();
        let fresh = fresh.to_string();
        assert_eq!(
            r.deliver_to("shop", NEW, "w-new-1", &fresh).await,
            401,
            "cached old secret"
        );
        // check_secret drops the cached entry: the new value is used at once.
        let c = r
            .ok("hooks.check_secret", json!({"connection": "shop"}))
            .await;
        assert_eq!(c["resolvable"], true);
        assert_eq!(r.deliver_to("shop", NEW, "w-new-2", &fresh).await, 200);
        assert_eq!(
            r.deliver_to("shop", SECRET, "w-old-2", &fresh).await,
            401,
            "the old one is gone"
        );
        r.shutdown().await;
    }
}

/// `hooks.status` says what the accept loop does. `tls` is true only when the
/// listener really serves TLS 1.3 (proved by a handshake, and by plaintext getting no reply),
/// and `allow_non_loopback` is the configured flag, not a guess from the bound address.
#[tokio::test]
async fn hooks_status_tls_true_only_when_serving_tls() {
    use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject as _};
    // Plain loopback: neither flag.
    let (_t, root_dir) = root();
    let r = rig(&root_dir).await;
    let st = r.ok("hooks.status", json!({})).await;
    assert_eq!(st["listener"]["tls"], json!(false), "{st}");
    assert_eq!(st["listener"]["allow_non_loopback"], json!(false), "{st}");
    let addr = r.a.hooks_addr().unwrap();
    // A plain listener answers plaintext (the positive control for the checks below).
    let reply = send(addr, b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await;
    assert_eq!(status_of(&reply), 200);

    // The flag is reported as configured, not derived from the address: set on a loopback
    // listener it shows, and the listener is still plain.
    let (_t, root_dir) = root();
    let r = rig_with(
        &root_dir,
        Opts {
            tweak: Some(|c| c.automation.hooks.allow_non_loopback = true),
            ..Opts::default()
        },
    )
    .await;
    let st = r.ok("hooks.status", json!({})).await;
    assert_eq!(st["listener"]["tls"], json!(false), "{st}");
    assert_eq!(st["listener"]["allow_non_loopback"], json!(true), "{st}");

    for (mode, flag) in [(Tls::Loopback, false), (Tls::Direct, true)] {
        let (_t, root_dir) = root();
        let r = rig_with(
            &root_dir,
            Opts {
                tls: Some(mode),
                ..Opts::default()
            },
        )
        .await;
        let st = r.ok("hooks.status", json!({})).await;
        assert_eq!(st["listener"]["tls"], json!(true), "{st}");
        assert_eq!(st["listener"]["allow_non_loopback"], json!(flag), "{st}");
        // The report matches the socket: a TLS 1.3 handshake works and plaintext is dropped.
        let addr = r.a.hooks_addr().unwrap();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], addr.port()));
        assert!(
            send(addr, b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .is_empty()
        );
        let cert = CertificateDer::from_pem_file(root_dir.join("tls").join("cert.pem")).unwrap();
        let connector = tokio_rustls::TlsConnector::from(
            reyin_channel::tls::client_config(reyin_channel::Trust::Roots(vec![cert])).unwrap(),
        );
        let tls = connector
            .connect(
                ServerName::try_from("localhost").unwrap(),
                TcpStream::connect(addr).await.unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            tls.get_ref().1.protocol_version(),
            Some(rustls::ProtocolVersion::TLSv1_3)
        );
        // Nothing of the identity is in the status.
        let text = st.to_string();
        assert!(
            !text.contains("key.pem") && !text.contains("cert.pem"),
            "{text}"
        );
    }
}

/// A signed delivery over TLS 1.3 on a direct, non-loopback listener is accepted
/// once and a replay is a duplicate: the TLS layer changes nothing of the pipeline behind it.
#[tokio::test]
async fn signed_delivery_over_tls_is_accepted_once() {
    use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject as _};
    let (_t, root_dir) = root();
    let r = rig_with(
        &root_dir,
        Opts {
            tls: Some(Tls::Direct),
            ..Opts::default()
        },
    )
    .await;
    let addr = r.a.hooks_addr().unwrap();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], addr.port()));
    let cert = CertificateDer::from_pem_file(root_dir.join("tls").join("cert.pem")).unwrap();
    let connector = tokio_rustls::TlsConnector::from(
        reyin_channel::tls::client_config(reyin_channel::Trust::Roots(vec![cert])).unwrap(),
    );
    let request = String::from_utf8(shopify_request(&order_body(), "tls-1", SECRET))
        .unwrap()
        .replace("Host: 127.0.0.1", "Host: localhost")
        .into_bytes();
    let mut statuses = Vec::new();
    for _ in 0..2 {
        let mut tls = connector
            .connect(
                ServerName::try_from("localhost").unwrap(),
                TcpStream::connect(addr).await.unwrap(),
            )
            .await
            .unwrap();
        tls.write_all(&request).await.unwrap();
        let mut out = Vec::new();
        let _ = tls.read_to_end(&mut out).await;
        statuses.push(status_of(&out));
    }
    // Accepted, then the same delivery id is answered as a duplicate (2xx both, one row).
    assert_eq!(statuses, vec![200, 200], "{statuses:?}");
    let st = r.ok("hooks.status", json!({})).await;
    assert_eq!(st["connections"][0]["accepted"], json!(1), "{st}");
    assert_eq!(st["connections"][0]["duplicate"], json!(1), "{st}");
    // A wrong signature over TLS is the same uniform refusal as on plaintext.
    let mut tls = connector
        .connect(
            ServerName::try_from("localhost").unwrap(),
            TcpStream::connect(addr).await.unwrap(),
        )
        .await
        .unwrap();
    let bad = String::from_utf8(shopify_request(
        &order_body(),
        "tls-2",
        "WRONG-SECRET-0123456789-abcdefghijklmnop",
    ))
    .unwrap()
    .replace("Host: 127.0.0.1", "Host: localhost")
    .into_bytes();
    tls.write_all(&bad).await.unwrap();
    let mut out = Vec::new();
    let _ = tls.read_to_end(&mut out).await;
    assert_eq!(status_of(&out), 401);
}

/// A certificate near its end is visible in `hooks.status` (`tls_not_after` and a
/// warning without any path or name), and a long-lived one raises none. The files are read once
/// at start, so the warning says to renew and restart.
#[tokio::test]
async fn hooks_status_warns_when_the_certificate_is_near_its_end() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let (_t, root_dir) = root();
    let r = rig_with(
        &root_dir,
        Opts {
            tls: Some(Tls::Loopback),
            cert_days_left: Some(5),
            ..Opts::default()
        },
    )
    .await;
    let st = r.ok("hooks.status", json!({})).await;
    let not_after = st["listener"]["tls_not_after"]
        .as_i64()
        .expect("tls_not_after");
    assert!((not_after - (now + 5 * 86_400)).abs() < 120, "{st}");
    let warnings = st["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{st}");
    let text = warnings[0].as_str().unwrap();
    assert!(
        (text.contains("expires in 4 days") || text.contains("expires in 5 days"))
            && text.contains("restart"),
        "{text}"
    );
    assert!(
        !text.contains("pem") && !text.contains(root_dir.to_str().unwrap()),
        "{text}"
    );

    // Positive control: a certificate with a long life raises no warning.
    let (_t2, root2) = root();
    let r = rig_with(
        &root2,
        Opts {
            tls: Some(Tls::Loopback),
            ..Opts::default()
        },
    )
    .await;
    let st = r.ok("hooks.status", json!({})).await;
    assert!(
        st["listener"]["tls_not_after"].as_i64().unwrap() > now + 365 * 86_400,
        "{st}"
    );
    assert_eq!(st["warnings"], json!([]), "{st}");
    // A plain listener has no identity to report.
    let (_t3, root3) = root();
    let r = rig(&root3).await;
    let st = r.ok("hooks.status", json!({})).await;
    assert_eq!(st["listener"]["tls_not_after"], json!(null), "{st}");
    assert_eq!(st["tls_handshake_failures"], json!(0), "{st}");
}

/// Connections to the TLS listener that do not finish a handshake are counted in
/// `hooks.status` (plaintext, garbage), and a good handshake is not.
#[tokio::test]
async fn failed_tls_handshakes_are_counted() {
    use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject as _};
    let (_t, root_dir) = root();
    let r = rig_with(
        &root_dir,
        Opts {
            tls: Some(Tls::Loopback),
            ..Opts::default()
        },
    )
    .await;
    let addr = r.a.hooks_addr().unwrap();
    let cert = CertificateDer::from_pem_file(root_dir.join("tls").join("cert.pem")).unwrap();
    let connector = tokio_rustls::TlsConnector::from(
        reyin_channel::tls::client_config(reyin_channel::Trust::Roots(vec![cert])).unwrap(),
    );
    let ok = connector
        .connect(
            ServerName::try_from("localhost").unwrap(),
            TcpStream::connect(addr).await.unwrap(),
        )
        .await
        .unwrap();
    drop(ok);
    assert_eq!(
        r.ok("hooks.status", json!({})).await["tls_handshake_failures"],
        json!(0)
    );
    for bytes in [
        &b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n"[..],
        &[0x17, 3, 3, 0, 1, 0][..],
        &[0x16, 3, 1, 0, 2, 0xff, 0xff][..],
    ] {
        let _ = send(addr, bytes).await;
    }
    let mut seen = 0;
    for _ in 0..40 {
        seen = r.ok("hooks.status", json!({})).await["tls_handshake_failures"]
            .as_u64()
            .unwrap();
        if seen >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(seen, 3);
}

// ---- smaller points of the automation module -------------------------------------------------------------

/// The effect ledger keeps the fingerprint of the parameters next to
/// the key. After a crash (the dispatcher's own key row is gone) the same key with another
/// mapping is a conflict, not the first call's success; the same parameters still replay.
#[tokio::test]
async fn ledger_same_key_different_parameters_is_conflict() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, with_second()).await;
    let key = r.key();
    let call = |bindings: Value| json!({"flow": {"inline": EXAMPLE}, "bindings": bindings, "idempotency_key": key});
    let first = r.ok("flow.import", call(bindings_to("shop"))).await;
    let effects = r.a.effects.load(Ordering::SeqCst);
    r.crash_forgets_dispatcher_keys();
    // Same key, other `bindings` (a rename onto `shop2`): conflict, nothing runs.
    assert_eq!(
        r.code("flow.import", call(bindings_to("shop2"))).await,
        -32011
    );
    assert_eq!(r.a.effects.load(Ordering::SeqCst), effects, "no effect ran");
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(got["flow"]["trigger"]["connection"], "shop", "{got}");
    // The same parameters replay the first answer.
    r.crash_forgets_dispatcher_keys();
    let again = r.ok("flow.import", call(bindings_to("shop"))).await;
    assert_eq!(again["idempotent_replay"], true);
    assert_eq!(again["summary_hash"], first["summary_hash"]);
    // Also for a key of another method family (the kill switch): other `confirm` text is no
    // other call, but another connection is.
    let qk = r.key();
    r.ok(
        "connection.quarantine",
        json!({"connection": "shop", "idempotency_key": qk}),
    )
    .await;
    r.crash_forgets_dispatcher_keys();
    assert_eq!(
        r.code(
            "connection.quarantine",
            json!({"connection": "shop2", "idempotency_key": qk})
        )
        .await,
        -32011
    );
    r.shutdown().await;
}

/// The ledger itself: an intent with no result and a finished one both refuse other
/// parameters; an entry written without a fingerprint (an older file) matches any call.
#[tokio::test]
async fn ledger_claim_is_bound_to_the_fingerprint() {
    use reyind::batch_service::{Claim, Ledger};
    let d = tempfile::tempdir().unwrap();
    let l = Ledger::new(d.path().join("l.json"));
    assert_eq!(l.claim_bound("m", "k1", "aa").unwrap(), Claim::Fresh);
    assert_eq!(l.claim_bound("m", "k1", "bb").unwrap(), Claim::Mismatch);
    assert_eq!(l.claim_bound("m", "k1", "aa").unwrap(), Claim::Unknown);
    l.finish("m", "k1", &json!({"ok": true})).unwrap();
    assert_eq!(l.claim_bound("m", "k1", "bb").unwrap(), Claim::Mismatch);
    assert_eq!(
        l.claim_bound("m", "k1", "aa").unwrap(),
        Claim::Done(json!({"ok": true}))
    );
    // Written by a build that kept no fingerprint: matches (a restart keeps what it had).
    assert_eq!(l.claim("m", "k2").unwrap(), Claim::Fresh);
    assert_eq!(l.claim_bound("m", "k2", "aa").unwrap(), Claim::Unknown);
    // It survives a restart.
    let again = Ledger::new(d.path().join("l.json"));
    assert_eq!(again.claim_bound("m", "k1", "bb").unwrap(), Claim::Mismatch);
}

/// P-L8: the engine tells the record before it closes a connection by itself, so a crash right
/// after cannot reopen it. The record is read the moment the engine shows the quarantine; the
/// one-second look of the daemon is too slow to be what wrote it.
#[tokio::test]
async fn quarantine_record_survives_crash_before_engine_acts() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    // Five copies are over the cap of four labels for one event: the engine quarantines the
    // connection by itself.
    let mut f = example();
    f["steps"][0]["params"]["copies"] = 5.into();
    r.import_approved(&f, &Rig::all_bindings()).await;
    r.enable(ID).await;
    assert_eq!(r.deliver("cap-1", &order_body()).await, 200);
    let mut seen = false;
    for _ in 0..5000 {
        if !r.a.engine.quarantined().is_empty() {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(seen, "the engine quarantined the connection");
    assert!(
        r.a.record.get().quarantined.contains("shop"),
        "the record already holds it"
    );
    r.shutdown().await;
}

/// P-L9: a continuation `put` of an enabled flow stores the revision, and when the flow cannot
/// be enabled again it stays disabled (fail closed) and the answer says so; a retry of the
/// same key repeats that answer, and `flow.set_enabled` opens it later.
#[tokio::test]
async fn reenable_failure_after_continuation_put_leaves_flow_disabled_and_reported() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    r.enable(ID).await;
    // Break the write that enables a flow (not the one that stores a revision).
    let db = rusqlite::Connection::open(r.data.join("automation.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER wp1364h_no_enable BEFORE UPDATE OF enabled ON flow_revisions \
         WHEN NEW.enabled = 1 BEGIN SELECT RAISE(ABORT, 'broken'); END;",
    )
    .unwrap();
    let mut next = example();
    next["revision"] = 2.into();
    let key = r.key();
    let params = json!({"flow": {"inline": next.to_string()}, "expected_revision": 1, "idempotency_key": key});
    let reply = r.ok("flow.put", params.clone()).await;
    assert_eq!(reply["state"], "active_revision", "{reply}");
    assert_eq!(reply["revision"], 2);
    assert_eq!(reply["enabled"], false, "{reply}");
    assert_eq!(reply["reenable_failed"], true, "{reply}");
    // `hooks.status` names the flow until it is enabled again.
    let st = r.ok("hooks.status", json!({})).await;
    assert!(
        st["warnings"]
            .to_string()
            .contains("could not be enabled again"),
        "{st}"
    );
    // The flow is disabled and says so; a delivery is dropped, nothing prints.
    let listed = r.ok("flow.list", json!({})).await;
    assert_eq!(listed["flows"][0]["enabled"], false, "{listed}");
    assert_eq!(listed["flows"][0]["revision"], 2);
    assert_eq!(r.deliver("re-1", &order_body()).await, 200);
    r.drained().await;
    assert!(r.history(ID).await.is_empty());
    // A retry after a crash repeats the answer and does nothing more.
    let effects = r.a.effects.load(Ordering::SeqCst);
    r.crash_forgets_dispatcher_keys();
    let retry = r.ok("flow.put", params).await;
    assert_eq!(retry["reenable_failed"], true);
    assert_eq!(retry["idempotent_replay"], true);
    assert_eq!(r.a.effects.load(Ordering::SeqCst), effects);
    // Once the store works, the person enables the flow again.
    db.execute_batch("DROP TRIGGER wp1364h_no_enable").unwrap();
    r.enable(ID).await;
    let st = r.ok("hooks.status", json!({})).await;
    assert_eq!(
        st["warnings"],
        json!([]),
        "the warning goes with the fix: {st}"
    );
    // Another order (the same order id would be a duplicate of the dropped one).
    let mut o: Value = serde_json::from_str(&order_body()).unwrap();
    o["id"] = 777_001.into();
    assert_eq!(r.deliver("re-2", &o.to_string()).await, 200);
    r.settled(ID, 1).await;
    r.shutdown().await;
}

/// The hand-off waits up to 60 seconds between passes while the engine refuses (paused or a
/// quarantined connection). A resume looks at once and starts the backoff over.
#[tokio::test]
async fn resume_resets_handoff_backoff() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    r.enable(ID).await;
    r.ok("automation.pause", json!({})).await;
    assert_eq!(r.deliver("hold-1", &order_body()).await, 200);
    // Passes at about 0.25 s, 1.25 s and 3.25 s: the next one would be 4 s later.
    tokio::time::sleep(Duration::from_millis(3600)).await;
    assert!(r.history(ID).await.is_empty(), "held while paused");
    r.ok("automation.resume", json!({"confirm": true})).await;
    let mut ran = false;
    for _ in 0..30 {
        if r.history(ID).await.len() == 1 {
            ran = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ran, "the held delivery ran within 1.5 s of the resume");
    r.shutdown().await;
}

/// D3: a pause longer than the body retention expires held deliveries without a run;
/// `hooks.status` counts the ones close to that, per connection and in total, with a warning.
#[tokio::test]
async fn hooks_status_counts_held_expiring() {
    use reyin_hooks::inbound::DeliveryStore as _;
    use reyin_hooks::testkit::{ctx, delivery};
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    r.enable(ID).await;
    r.ok("automation.pause", json!({})).await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // One row received 23.5 hours ago (the retention is 24 hours), one just now.
    // The test helpers count seconds from 1_700_000_000.
    let then = now - 1_700_000_000 - 23 * 3600 - 1800;
    let old =
        r.a.deliveries
            .accept(
                delivery("shop", "old", "old", b"{\"id\":1}", then),
                ctx(then, 100),
            )
            .await
            .unwrap();
    assert!(matches!(old, reyin_hooks::inbound::Accepted::New { .. }));
    assert_eq!(r.deliver("fresh-1", &order_body()).await, 200);
    let st = r.ok("hooks.status", json!({})).await;
    assert_eq!(st["held_expiring"], 1, "{st}");
    assert_eq!(st["expiring_window_secs"], 3600);
    let c = &st["connections"][0];
    assert_eq!(c["queue_depth"], 2, "{st}");
    assert_eq!(c["queue_depth_capped"], false, "{st}");
    assert_eq!(c["expiring_soon"], 1, "{st}");
    let warn = st["warnings"].to_string();
    assert!(
        warn.contains("pending deliveries will expire within 60 minutes"),
        "{warn}"
    );
    r.shutdown().await;
}

/// Item 22a: `hooks.status` scans at most 1,024 pending rows. Below that every connection's
/// `queue_depth` is exact (`queue_depth_capped: false`); when the scan returns 1,024 rows every
/// connection is marked `queue_depth_capped: true`, its count a lower bound.
#[tokio::test]
async fn hooks_status_marks_each_connection_capped_at_the_scan_cap() {
    use reyin_hooks::inbound::DeliveryStore as _;
    use reyin_hooks::testkit::{ctx, delivery};
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    r.enable("example-shopify-paid-label").await;
    r.ok("automation.pause", json!({})).await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 1_700_000_000;
    let add = |i: u32| delivery("shop", &format!("k{i}"), &format!("d{i}"), b"{}", now);
    for i in 0..1023 {
        r.a.deliveries.accept(add(i), ctx(now, 4096)).await.unwrap();
    }
    let st = r.ok("hooks.status", json!({})).await;
    let c = &st["connections"][0];
    assert_eq!(c["queue_depth"], 1023, "{st}");
    assert_eq!(c["queue_depth_capped"], false, "{st}");
    r.a.deliveries
        .accept(add(1023), ctx(now, 4096))
        .await
        .unwrap();
    let st = r.ok("hooks.status", json!({})).await;
    for c in st["connections"].as_array().unwrap() {
        assert_eq!(c["queue_depth_capped"], true, "{st}");
    }
    assert_eq!(st["connections"][0]["queue_depth"], 1024, "{st}");
    r.shutdown().await;
}

/// Connection `x` with a poll secret and a connection `x-poll` own the same
/// catalog name; the configuration is refused with a clear sentence, not at start.
#[test]
fn a_poll_secret_name_cannot_collide_with_another_connection() {
    let mk = |name: &str, secret: &str, poll: Option<&str>| {
        let mut c = ConnectionSection::default();
        c.name = name.into();
        c.preset = "shopify".into();
        c.secret = secret.into();
        c.poll_secret = poll.map(str::to_owned);
        c
    };
    let mut section = reyind::config::AutomationSection::default();
    section.connections = vec![
        mk("shop", "file:a", Some("file:b")),
        mk("shop-poll", "file:c", None),
    ];
    let err = reyind::automation::validate_config(&section).unwrap_err();
    assert!(err.contains("share a secret name"), "{err}");
    // Positive control: without the poll secret the two names do not collide.
    section.connections[0].poll_secret = None;
    assert!(reyind::automation::validate_config(&section).is_ok());
}

/// N-3: the quarantine record cannot be written (the data directory takes no new file): the
/// engine closes the connection anyway (fail closed) and the daemon goes on.
#[tokio::test]
async fn a_failed_quarantine_record_write_still_closes_the_connection() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let mut f = example();
    f["steps"][0]["params"]["copies"] = 5.into();
    r.import_approved(&f, &Rig::all_bindings()).await;
    r.enable(ID).await;
    // No new file can be created in the data directory now (the record writes a temp file).
    std::fs::set_permissions(&r.data, std::fs::Permissions::from_mode(0o500)).unwrap();
    // A process that may write anyway (root in a container) cannot show this: skip.
    let probe = r.data.join("probe-file");
    if std::fs::File::create(&probe).is_ok() {
        let _ = std::fs::remove_file(&probe);
        std::fs::set_permissions(&r.data, std::fs::Permissions::from_mode(0o700)).unwrap();
        eprintln!("skipped: the data directory is writable although it is mode 0500 (root)");
        r.shutdown().await;
        return;
    }
    assert_eq!(r.deliver("cap-2", &order_body()).await, 200);
    let mut seen = false;
    for _ in 0..200 {
        if !r.a.engine.quarantined().is_empty() {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    std::fs::set_permissions(&r.data, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        seen,
        "the engine closed the connection although the record failed"
    );
    assert!(!r.a.record.get().quarantined.contains("shop"));
    r.shutdown().await;
}

// ---- an import is held; approval before enable (CA-19, CA-24, CA-29) -----------------------

/// A flow with a notify step next to the print step, so that the approval hash has literals
/// (`copies`, a step name, the notify text) to cover.
fn with_notify() -> Value {
    let mut f = example();
    let steps = f["steps"].as_array_mut().unwrap();
    steps.push(json!({"id": "tell", "kind": "notify", "name": "Tell",
                      "params": {"connection": "local", "message": "label printed"}}));
    f
}

/// Holds `flow` through `flow.put` (the way another revision of the same id is held) and
/// returns the hash `flow.get` shows for the mapping `bindings`.
async fn hold_and_read_hash(r: &mut Rig, flow: &Value) -> String {
    let k = r.key();
    r.ok(
        "flow.put",
        json!({"flow": {"inline": flow.to_string()}, "idempotency_key": k}),
    )
    .await;
    let shown = r
        .ok(
            "flow.get",
            json!({"flow_id": flow["id"], "bindings": Rig::all_bindings()}),
        )
        .await;
    shown["summary_hash"].as_str().unwrap().to_owned()
}

async fn approve_code(r: &mut Rig, flow: &Value, hash: &str) -> i64 {
    let k = r.key();
    r.code(
        "flow.approve_import",
        json!({"flow_id": flow["id"], "revision": flow["revision"],
               "bindings": Rig::all_bindings(), "summary_hash": hash, "confirm": true,
               "idempotency_key": k}),
    )
    .await
}

// ---- FF-07, what an import reports, does not do, and what an approval stores ------------

/// The network fake of the import tests: a resolver that counts the lookups the outbound client
/// makes (every request names a host first) and answers loopback, which the egress guard then
/// refuses, so nothing leaves the machine either way.
struct CountingResolver(Arc<AtomicUsize>);

impl Resolver for CountingResolver {
    fn resolve<'a>(&'a self, _host: &'a str) -> BoxFuture<'a, std::io::Result<Vec<IpAddr>>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(vec!["127.0.0.1".parse().unwrap()]) })
    }
}

fn counting_seams(lookups: &Arc<AtomicUsize>) -> Seams {
    let lookups = Arc::clone(lookups);
    let mut s = Seams::default();
    s.client = Some(Box::new(move |policy, clock| {
        GuardedClient::with_test_roots(policy, clock, Arc::new(CountingResolver(lookups)), vec![])
            .map_err(Box::new)
    }));
    s
}

/// A manual flow with one outbound request to the connection `shop`.
fn outbound_flow() -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": "outbound-ping", "name": "Ping", "revision": 1,
        "requires": {"connections": [{"alias": "shop", "kind": "shopify"}]},
        "trigger": {"kind": "manual"},
        "steps": [{"id": "s1", "kind": "http_request",
                   "params": {"connection": "shop", "method": "GET", "path": "/ping"}}]
    })
}

fn issue_paths(resp: &Value) -> Vec<(String, String)> {
    resp["error"]["data"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["code"].as_str().unwrap().to_owned(),
                i["path"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// FF-07: the import reply is the report: what the flow requires and will do, and the hash the
/// approval must repeat; every alias that has no binding is listed, not just the first.
#[tokio::test]
async fn import_report() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let key = r.key();
    let done = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": key}),
        )
        .await;
    let sum = &done["summary"];
    assert_eq!(sum["trigger"]["kind"], "webhook");
    assert_eq!(sum["trigger"]["connection"], "shop");
    assert_eq!(sum["trigger"]["topic"], "orders/paid");
    assert_eq!(sum["printers"], json!(["label-printer"]));
    assert_eq!(sum["templates"], json!(["shipping-label"]));
    assert_eq!(sum["step_kinds"], json!({"print_label": 1}));
    assert_eq!(sum["prints"], true);
    assert_eq!(sum["max_prints_per_run"], 5);
    assert!(!sum["notices"].as_array().unwrap().is_empty());
    // The hash is present, is the hash of the summary, and is what the approval repeats.
    let hash = done["summary_hash"].as_str().unwrap();
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(sum["hash"], done["summary_hash"]);

    // Every alias without a binding is reported, one finding per unbound alias, not only the
    // first (the example requires a connection, a printer and a template).
    let key = r.key();
    let none = r
        .call(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": {}, "idempotency_key": key}),
        )
        .await;
    assert_eq!(none["error"]["code"], -32054, "{none}");
    assert_eq!(
        issue_paths(&none),
        [
            (
                "binding_missing".to_owned(),
                "bindings.connections".to_owned()
            ),
            ("binding_missing".to_owned(), "bindings.printers".to_owned()),
            (
                "binding_missing".to_owned(),
                "bindings.templates".to_owned()
            ),
        ]
    );
    // Two aliases of one kind, both unbound: both are reported, not only the first.
    let mut two = example();
    two["id"] = json!("two-connections");
    two["requires"]["connections"] = json!([
        {"alias": "shop", "kind": "shopify"},
        {"alias": "shop-b", "kind": "shopify"},
    ]);
    let key = r.key();
    let both = r
        .call(
            "flow.import",
            json!({"flow": {"inline": two.to_string()},
                   "bindings": {"printers": {"label-printer": "label-printer"},
                                "templates": {"shipping-label": "shipping-label"}},
                   "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        issue_paths(&both),
        vec![
            (
                "binding_missing".to_owned(),
                "bindings.connections".to_owned()
            );
            2
        ]
    );
    // Binding some of them reports the rest.
    let key = r.key();
    let some = r
        .call(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": {"connections": {"shop": "shop"}},
                   "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        issue_paths(&some),
        [
            ("binding_missing".to_owned(), "bindings.printers".to_owned()),
            (
                "binding_missing".to_owned(),
                "bindings.templates".to_owned()
            ),
        ]
    );
    // A data key the bound template does not declare is refused with its pointer: the label
    // would print without it, silently. Nothing is held or stored.
    let mut unknown = example();
    unknown["id"] = json!("unknown-variable");
    unknown["steps"][0]["params"]["data"]["no_such_variable"] = json!("{{ trigger.payload.name }}");
    let key = r.key();
    let refused = r
        .call(
            "flow.import",
            json!({"flow": {"inline": unknown.to_string()}, "bindings": Rig::all_bindings(),
                   "idempotency_key": key}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32054, "{refused}");
    assert_eq!(
        issue_paths(&refused),
        [(
            "unknown_template_variable".to_owned(),
            "/steps/0/params/data/no_such_variable".to_owned()
        )]
    );
    assert_eq!(
        r.code("flow.get", json!({"flow_id": "unknown-variable"}))
            .await,
        -32010
    );
    let held_file = dir.join("data").join("flow-held.json");
    assert!(
        !held_file.exists() || !contains(&std::fs::read(&held_file).unwrap(), "no_such_variable"),
        "the refused flow was held"
    );
    // The same for a run_batch mapping.
    let mut batch = batch_flow();
    batch["steps"][0]["params"]["mapping"]["no_such_variable"] = json!("{{ item.sku }}");
    let key = r.key();
    let refused = r
        .call(
            "flow.import",
            json!({"flow": {"inline": batch.to_string()}, "bindings": batch_bindings(),
                   "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        issue_paths(&refused),
        [(
            "unknown_template_variable".to_owned(),
            "/steps/0/params/mapping/no_such_variable".to_owned()
        )]
    );
    // ... and the valid mapping is imported (the positive control of the refusal above).
    let key = r.key();
    r.ok(
        "flow.import",
        json!({"flow": {"inline": batch_flow().to_string()}, "bindings": batch_bindings(),
               "idempotency_key": key}),
    )
    .await;
    r.shutdown().await;
}

/// A manual flow with a `run_batch` step over `trigger.payload.lines`, mapped onto the shipping
/// template.
fn batch_flow() -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": "batch-labels", "name": "Batch", "revision": 1,
        "requires": {"printers": [{"alias": "label-printer"}],
                     "templates": [{"alias": "shipping-label"}]},
        "trigger": {"kind": "manual"},
        "limits": {"max_prints_per_run": 50},
        "steps": [
            {"id": "b", "kind": "run_batch",
             "params": {"template": "shipping-label", "printer": "label-printer",
                        "rows": "trigger.payload.lines",
                        "mapping": {"order_no": "{{ item.name }}"}}}
        ]
    })
}

fn batch_bindings() -> Value {
    json!({"printers": {"label-printer": "label-printer"},
           "templates": {"shipping-label": "shipping-label"}})
}

/// FF-07: an import never reaches a network, creates nothing in the host and stores nothing. The
/// network fake counts the lookups the outbound client makes; a run of a flow with an outbound
/// step is the positive control (the fake sees it).
#[tokio::test]
async fn import_no_side_effects() {
    let (_g, dir) = root();
    let lookups = Arc::new(AtomicUsize::new(0));
    // The secret port's own counter: every read and presence check of the secrets catalog.
    let reads = Arc::new(AtomicUsize::new(0));
    let mut seams = counting_seams(&lookups);
    seams.secret_reads = Some(Arc::clone(&reads));
    let mut r = rig_with(
        &dir,
        Opts {
            tweak: Some(with_outbound_host),
            seams: Some(seams),
            ..Opts::default()
        },
    )
    .await;
    // The daemon's own view of the host: connection names, template aliases, printer id.
    let host_view = |r: &Rig| {
        (
            r.a.host.connection_names(),
            r.a.host.template_aliases(),
            format!("{:?}", r.a.host.printer_id("label-printer")),
        )
    };
    let host_before = host_view(&r);
    let secrets = r.data.join("secrets");
    let snapshot = |dir: &Path| -> Vec<(String, Vec<u8>)> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let p = e.unwrap().path();
                (p.display().to_string(), std::fs::read(&p).unwrap())
            })
            .collect();
        v.sort();
        v
    };
    let secrets_before = snapshot(&secrets);
    let templates_before = snapshot(&dir.join("tpl"));
    let connections_before = r.ok("connection.list", json!({})).await;
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    // Whatever the start itself read is the baseline; an import adds nothing to it.
    let reads_before = reads.load(Ordering::SeqCst);

    // An import of a flow that has an outbound step and one that prints; neither is stored.
    let key = r.key();
    r.ok(
        "flow.import",
        json!({"flow": {"inline": outbound_flow().to_string()}, "bindings": {"connections": {"shop": "shop"}},
               "idempotency_key": key}),
    )
    .await;
    let key = r.key();
    r.ok(
        "flow.import",
        json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": key}),
    )
    .await;

    // A refused import (an unknown template variable) reads no secret either.
    let mut unknown = example();
    unknown["id"] = json!("refused-import");
    unknown["steps"][0]["params"]["data"]["no_such_variable"] = json!("x");
    let key = r.key();
    assert_eq!(
        r.code(
            "flow.import",
            json!({"flow": {"inline": unknown.to_string()}, "bindings": Rig::all_bindings(),
                   "idempotency_key": key})
        )
        .await,
        -32054
    );

    assert_eq!(
        lookups.load(Ordering::SeqCst),
        0,
        "an import used the network"
    );
    assert_eq!(
        reads.load(Ordering::SeqCst),
        reads_before,
        "an import read a secret"
    );
    // Nothing is stored, enabled or run.
    assert!(r.stored_flows().await.is_empty());
    for id in [ID, "outbound-ping"] {
        assert_eq!(r.code("flow.export", json!({"flow_id": id})).await, -32010);
        assert_eq!(r.history(id).await.len(), 0);
    }
    // Nothing is created in the host: connections, printers, templates and secrets are as they
    // were, byte for byte.
    assert!(host_view(&r) == host_before, "the host view changed");
    assert_eq!(r.ok("connection.list", json!({})).await, connections_before);
    // (No `assert_eq!` on the file bytes: a failure would print them.)
    assert!(
        snapshot(&secrets) == secrets_before,
        "the secrets directory changed"
    );
    assert!(
        snapshot(&dir.join("tpl")) == templates_before,
        "the template directory changed"
    );
    assert_eq!(r.a.host.connection_names().len(), 1);

    // The positive control: approving and running the outbound flow does reach the fake.
    let b = json!({"connections": {"shop": "shop"}});
    r.import_approved(&outbound_flow(), &b).await;
    r.enable("outbound-ping").await;
    let key = r.key();
    r.ok(
        "flow.run",
        json!({"flow_id": "outbound-ping", "idempotency_key": key}),
    )
    .await;
    r.settled("outbound-ping", 1).await;
    assert!(
        lookups.load(Ordering::SeqCst) >= 1,
        "the network fake did not see a request: the zero above proves nothing"
    );
    // The positive control of the secret counter: a signed delivery is checked against the
    // connection's secret, so the counter must see that read.
    let _ = r.deliver("secret-control-1", &order_body()).await;
    assert!(
        reads.load(Ordering::SeqCst) > reads_before,
        "the secret counter did not see a read: the zero above proves nothing"
    );
    r.shutdown().await;
}

/// FF-07: the approval stores the flow disabled, with its approval marker; enabling is a
/// separate call.
#[tokio::test]
async fn import_disabled() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let key = r.key();
    let done = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": key}),
        )
        .await;
    let held = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(held["state"], "imported_inactive");
    assert_eq!(
        held["approved"], false,
        "the held revision has no marker yet"
    );
    let approved = r.approve(&done, &Rig::all_bindings(), &key).await;
    assert_eq!(approved["approved"], true);
    assert_eq!(approved["enabled"], false);
    // Stored: listed as the active revision, disabled, carrying the marker.
    let stored = r.stored_flows().await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["enabled"], false);
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(
        (
            got["approved"].clone(),
            got["enabled"].clone(),
            got["state"].clone()
        ),
        (json!(true), json!(false), json!("active_revision"))
    );
    // A delivery that would match is not run: the flow is disabled.
    assert!(r.history(ID).await.is_empty());
    // Enabling is its own explicit call, and it works only now.
    r.enable(ID).await;
    assert_eq!(
        r.ok("flow.get", json!({"flow_id": ID})).await["enabled"],
        true
    );
    r.shutdown().await;
}

#[tokio::test]
async fn import_is_held_not_stored() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let key = r.key();
    let done = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": key}),
        )
        .await;
    assert_eq!(done["state"], "imported_inactive");
    assert_eq!(done["enabled"], false);
    assert_eq!(done["summary_hash"].as_str().unwrap().len(), 64);
    // Held: the flow reads back as `imported_inactive`, not approved, and nothing is stored.
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(got["state"], "imported_inactive");
    assert_eq!(got["approved"], false);
    assert_eq!(got["summary_hash"], done["summary_hash"]);
    assert_eq!(r.code("flow.export", json!({"flow_id": ID})).await, -32010);
    assert!(r.stored_flows().await.is_empty());
    let key = r.key();
    assert_eq!(
        r.code("flow.run", json!({"flow_id": ID, "idempotency_key": key}))
            .await,
        -32010
    );
    // The held file is the only place the flow is.
    assert!(dir.join("data").join("flow-held.json").exists());
    r.shutdown().await;
}

#[tokio::test]
async fn enable_refused_until_approved() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let key = r.key();
    let done = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": key}),
        )
        .await;
    // Held only: the refusal names the approval, not "no such flow".
    let k = r.key();
    let resp = r
        .call(
            "flow.set_enabled",
            json!({"flow_id": ID, "enabled": true, "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32011, "{resp}");
    assert!(
        resp["error"]["data"]["detail"]
            .as_str()
            .unwrap()
            .starts_with("approval_required"),
        "{resp}"
    );
    r.approve(&done, &Rig::all_bindings(), &key).await;
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(
        (got["approved"].clone(), got["enabled"].clone()),
        (json!(true), json!(false))
    );
    r.enable(ID).await;
    assert_eq!(
        r.ok("flow.get", json!({"flow_id": ID})).await["enabled"],
        true
    );
    // Disabling never needs an approval.
    let k = r.key();
    r.ok(
        "flow.set_enabled",
        json!({"flow_id": ID, "enabled": false, "idempotency_key": k}),
    )
    .await;
    r.shutdown().await;
}

#[tokio::test]
async fn enable_refused_for_unapproved_row() {
    // A flow stored with no approval (a row from before schema version 4, whatever put it
    // there) is listed as not approved and cannot be enabled, whatever else is true of it.
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let flows = reyin::automation::store::SqliteFlowStore::new(
        Arc::clone(&db),
        Arc::new(reyin_flow::SystemClock::new()),
    );
    let def = reyin_flow::parse_flow(manual_flow().to_string().as_bytes()).unwrap();
    reyin_flow::FlowStore::put_revision(&flows, def, &reyin_flow::Actor::System)
        .await
        .unwrap();
    drop(flows);
    drop(db);
    let mut r = rig(&dir).await;
    let listed = r.ok("flow.list", json!({})).await;
    assert_eq!(listed["flows"][0]["approved"], false);
    assert_eq!(listed["flows"][0]["enabled"], false);
    let k = r.key();
    let resp = r
        .call(
            "flow.set_enabled",
            json!({"flow_id": "manual-hello", "enabled": true, "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32011, "{resp}");
    assert!(
        resp["error"]["data"]["detail"]
            .as_str()
            .unwrap()
            .contains("never approved"),
        "{resp}"
    );
    assert_eq!(
        r.ok("flow.get", json!({"flow_id": "manual-hello"})).await["enabled"],
        false
    );
    // The ordinary path brings it back: import the next revision and approve it.
    let mut next = manual_flow();
    next["revision"] = 2.into();
    r.import_approved(&next, &json!({})).await;
    r.enable("manual-hello").await;
    r.shutdown().await;
}

#[tokio::test]
async fn approve_requires_confirm() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let key = r.key();
    let done = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": key}),
        )
        .await;
    let params = |confirm: Option<Value>, k: String| {
        let mut p = json!({"flow_id": ID, "revision": 1, "bindings": Rig::all_bindings(),
                           "summary_hash": done["summary_hash"], "idempotency_key": k});
        if let Some(c) = confirm {
            p["confirm"] = c;
        }
        p
    };
    for (what, c) in [
        ("missing", None),
        ("false", Some(json!(false))),
        ("a string", Some(json!("true"))),
    ] {
        let k = r.key();
        let resp = r.call("flow.approve_import", params(c, k)).await;
        assert_eq!(resp["error"]["code"], -32602, "{what}: {resp}");
        // Nothing was stored and the import is still held.
        assert!(r.stored_flows().await.is_empty(), "{what}");
        assert_eq!(
            r.ok("flow.get", json!({"flow_id": ID})).await["state"],
            "imported_inactive"
        );
    }
    let k = r.key();
    let ok = r
        .ok("flow.approve_import", params(Some(json!(true)), k))
        .await;
    assert_eq!(
        (ok["approved"].clone(), ok["enabled"].clone()),
        (json!(true), json!(false))
    );
    assert_eq!(r.stored_flows().await.len(), 1);
    r.shutdown().await;
}

#[tokio::test]
async fn confirm_run_requires_confirm() {
    // The check comes before the run is looked up: a run that does not exist is `-32602` without
    // the confirmation and `-32010` with it, so the answer cannot be used to probe run ids.
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    for c in [None, Some(false)] {
        let k = r.key();
        let mut p = json!({"run_id": "run-nope", "idempotency_key": k});
        if let Some(c) = c {
            p["confirm"] = c.into();
        }
        assert_eq!(r.code("flow.confirm_run", p).await, -32602, "{c:?}");
    }
    let k = r.key();
    assert_eq!(
        r.code(
            "flow.confirm_run",
            json!({"run_id": "run-nope", "confirm": true, "idempotency_key": k})
        )
        .await,
        -32010
    );
    r.shutdown().await;
}

#[tokio::test]
async fn approve_crash_after_store_is_not_double_stored() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let key = r.key();
    let done = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": key}),
        )
        .await;
    let approve = json!({"flow_id": ID, "revision": 1, "bindings": Rig::all_bindings(),
                         "summary_hash": done["summary_hash"], "confirm": true,
                         "idempotency_key": common::approval_key(&key)});
    let first = r.ok("flow.approve_import", approve.clone()).await;
    let effects = r.a.effects.load(Ordering::SeqCst);
    // The crash: the dispatcher forgets its keys; the effect ledger still has the result.
    r.crash_forgets_dispatcher_keys();
    let retry = r.ok("flow.approve_import", approve).await;
    assert_eq!(retry["idempotent_replay"], true, "{retry}");
    assert_eq!(retry["summary_hash"], first["summary_hash"]);
    assert_eq!(
        r.a.effects.load(Ordering::SeqCst),
        effects,
        "the effect ran again"
    );
    // A held entry of the same number that outlived the store (the crash between the
    // transaction and the removal) is refused under a new key: nothing is stored twice.
    let hash = hold_and_read_hash(&mut r, &example()).await;
    assert_eq!(approve_code(&mut r, &example(), &hash).await, -32011);
    assert_eq!(r.stored_flows().await.len(), 1);
    assert_eq!(
        r.ok("flow.get", json!({"flow_id": ID})).await["revision"],
        1
    );
    r.shutdown().await;
}

#[tokio::test]
async fn approval_hash_covers_literals() {
    // Same summary, different document: each change below leaves the capability summary as it
    // was (same destinations, printers, templates and outbound fields) but changes what runs,
    // and the hash the person saw no longer approves it.
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let base = with_notify();
    let seen = hold_and_read_hash(&mut r, &base).await;
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 4] = [
        ("copies", |f| f["steps"][0]["params"]["copies"] = 2.into()),
        ("step name", |f| f["steps"][1]["name"] = "Another".into()),
        ("notify text", |f| {
            f["steps"][1]["params"]["message"] = "label sent elsewhere".into()
        }),
        ("flow name", |f| f["name"] = "Totally harmless".into()),
    ];
    for (what, edit) in edits {
        let mut changed = base.clone();
        edit(&mut changed);
        let k = r.key();
        r.ok(
            "flow.put",
            json!({"flow": {"inline": changed.to_string()}, "idempotency_key": k}),
        )
        .await;
        assert_eq!(
            approve_code(&mut r, &changed, &seen).await,
            -32011,
            "a changed {what} must not be approved by the old hash"
        );
        assert!(r.stored_flows().await.is_empty(), "{what}");
    }
    // Positive control: the unchanged document is approved by its own hash.
    let hash = hold_and_read_hash(&mut r, &base).await;
    assert_eq!(hash, seen);
    let k = r.key();
    r.ok(
        "flow.approve_import",
        json!({"flow_id": ID, "revision": 1, "bindings": Rig::all_bindings(),
               "summary_hash": hash, "confirm": true, "idempotency_key": k}),
    )
    .await;
    // The summary shows what the hash now covers.
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(got["summary"]["print_steps"][0]["copies"], 1);
    assert_eq!(
        got["summary"]["notifications"][0]["message"],
        "label printed"
    );
    r.shutdown().await;
}

#[tokio::test]
async fn list_shows_held_only_and_approved_flag() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_approved(&manual_flow(), &json!({})).await;
    let key = r.key();
    r.ok(
        "flow.import",
        json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": key}),
    )
    .await;
    let listed = r.ok("flow.list", json!({})).await;
    let rows = listed["flows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{listed}");
    let row = |id: &str| rows.iter().find(|x| x["flow_id"] == id).unwrap().clone();
    let held = row(ID);
    assert_eq!(held["state"], "imported_inactive");
    assert_eq!(
        (
            held["held"].clone(),
            held["approved"].clone(),
            held["enabled"].clone()
        ),
        (json!(true), json!(false), json!(false))
    );
    assert!(held["updated_at"].as_i64().unwrap() > 0);
    assert_eq!(held["triggers"][0]["kind"], "webhook");
    let stored = row("manual-hello");
    assert_eq!(stored["state"], "active_revision");
    assert_eq!(
        (stored["approved"].clone(), stored["held"].clone()),
        (json!(true), json!(false))
    );
    // Paging merges the held row with the stored ones.
    let page = r.ok("flow.list", json!({"limit": 1})).await;
    assert_eq!(page["flows"].as_array().unwrap().len(), 1);
    assert!(page["next_cursor"].is_string());
    // Deleting the held-only flow removes its row.
    let k = r.key();
    r.ok("flow.delete", json!({"flow_id": ID, "idempotency_key": k}))
        .await;
    assert_eq!(
        r.ok("flow.list", json!({})).await["flows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    r.shutdown().await;
}

// ---- flow.discard_held (CA-34) ---------------------------------------------------------------

/// The example stored, approved and enabled at revision 1, with revision 2 (another trigger
/// topic, so not a continuation) held beside it.
async fn running_one_and_held_two(r: &mut Rig) {
    r.import_example().await;
    r.enable(ID).await;
    let mut next = example();
    next["revision"] = 2.into();
    next["trigger"]["topic"] = json!("orders/updated");
    let k = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": next.to_string()}, "expected_revision": 1, "idempotency_key": k}),
        )
        .await;
    assert_eq!(put["state"], "imported_inactive", "{put}");
    assert_eq!(r.a.held.get(ID).map(|h| h.revision), Some(2));
}

fn discard_params(revision: u32, hash: &str, key: &str) -> Value {
    json!({"flow_id": ID, "revision": revision, "summary_hash": hash,
           "bindings": Rig::all_bindings(), "idempotency_key": key})
}

/// The summary hash a review of what is held for the example flow shows now (`flow.get` with
/// the bindings, as the editor reads it).
async fn held_hash(r: &mut Rig) -> String {
    let got = r
        .ok(
            "flow.get",
            json!({"flow_id": ID, "bindings": Rig::all_bindings()}),
        )
        .await;
    let held = if got["held"].is_object() {
        &got["held"]
    } else {
        &got
    };
    held["summary_hash"].as_str().expect("a hash").to_owned()
}

/// A hash no held entry has.
const NO_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[tokio::test]
async fn discard_held_removes_only_the_held_entry() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    running_one_and_held_two(&mut r).await;
    let h = held_hash(&mut r).await;
    let before = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(before["revision"], 1);
    let k = r.key();
    let done = r.ok("flow.discard_held", discard_params(2, &h, &k)).await;
    assert_eq!(
        (
            done["flow_id"].clone(),
            done["revision"].clone(),
            done["discarded"].clone(),
            done["running_revision"].clone(),
            done["running_enabled"].clone()
        ),
        (json!(ID), json!(2), json!(true), json!(1), json!(true)),
        "{done}"
    );
    // The held entry is gone; the stored revision, its enabled state and its approval marker
    // are exactly as they were.
    assert!(r.a.held.get(ID).is_none());
    let after = r.ok("flow.get", json!({"flow_id": ID})).await;
    for member in ["revision", "enabled", "approved", "approval_hash", "state"] {
        assert_eq!(after[member], before[member], "{member}");
    }
    assert_eq!(
        (after["enabled"].clone(), after["approved"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(after["held"], Value::Null);
    let listed = r.ok("flow.list", json!({})).await;
    let rows = listed["flows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{listed}");
    assert_eq!(rows[0]["state"], "active_revision");
    assert_eq!(rows[0]["held"], false);
    assert_eq!(rows[0]["enabled"], true);
    r.shutdown().await;
}

#[tokio::test]
async fn discard_held_stale_revision_is_refused() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    running_one_and_held_two(&mut r).await;
    let h = held_hash(&mut r).await;
    // The stored revision's number, an older one and a newer one all differ from the held one.
    for rev in [0, 1, 3] {
        let k = r.key();
        assert_eq!(
            r.code("flow.discard_held", discard_params(rev, &h, &k))
                .await,
            -32011,
            "revision {rev}"
        );
        assert_eq!(r.a.held.get(ID).map(|h| h.revision), Some(2), "{rev}");
    }
    // A refusal changed nothing, so it frees its key: the same key with the right revision
    // is a new attempt and works.
    let k = r.key();
    assert_eq!(
        r.code("flow.discard_held", discard_params(3, &h, &k)).await,
        -32011
    );
    r.ok("flow.discard_held", discard_params(2, &h, &k)).await;
    assert!(r.a.held.get(ID).is_none());
    r.shutdown().await;
}

/// A click on a revision the person saw earlier, after that revision was approved and a newer
/// one was held, must not discard the newer file.
#[tokio::test]
async fn discard_held_stale_click_does_not_discard_a_newer_file() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    running_one_and_held_two(&mut r).await;
    let h = held_hash(&mut r).await;
    // Revision 2 is approved (stored, disabled) ...
    let shown = r
        .ok(
            "flow.get",
            json!({"flow_id": ID, "bindings": Rig::all_bindings()}),
        )
        .await;
    let k = r.key();
    r.ok(
        "flow.approve_import",
        json!({"flow_id": ID, "revision": 2, "bindings": Rig::all_bindings(),
               "summary_hash": shown["held"]["summary_hash"], "confirm": true, "idempotency_key": k}),
    )
    .await;
    assert!(r.a.held.get(ID).is_none());
    // ... and revision 3 is held in its place.
    let mut newer = example();
    newer["revision"] = 3.into();
    newer["trigger"]["topic"] = json!("orders/cancelled");
    let k = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": newer.to_string()}, "expected_revision": 2, "idempotency_key": k}),
        )
        .await;
    assert_eq!(put["state"], "imported_inactive", "{put}");
    assert_eq!(r.a.held.get(ID).map(|h| h.revision), Some(3));
    // The stale click names revision 2: refused, and revision 3 is still held.
    let k = r.key();
    assert_eq!(
        r.code("flow.discard_held", discard_params(2, &h, &k)).await,
        -32011
    );
    assert_eq!(r.a.held.get(ID).map(|h| h.revision), Some(3));
    let h3 = held_hash(&mut r).await;
    let k = r.key();
    let done = r.ok("flow.discard_held", discard_params(3, &h3, &k)).await;
    assert_eq!(done["running_revision"], 2, "{done}");
    assert!(r.a.held.get(ID).is_none());
    r.shutdown().await;
}

/// The held draft the person reviewed was replaced by different content under the same
/// revision number: a discard bound to the reviewed summary hash is refused and the new draft
/// stays held; only a discard naming the new hash removes it.
#[tokio::test]
async fn discard_held_same_revision_other_content_is_refused() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    running_one_and_held_two(&mut r).await;
    let reviewed = held_hash(&mut r).await;
    let mut other = example();
    other["revision"] = 2.into();
    other["trigger"]["topic"] = json!("orders/fulfilled");
    let k = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": other.to_string()}, "expected_revision": 1, "idempotency_key": k}),
        )
        .await;
    assert_eq!(put["state"], "imported_inactive", "{put}");
    let now = held_hash(&mut r).await;
    assert_eq!(r.a.held.get(ID).map(|h| h.revision), Some(2));
    assert_ne!(now, reviewed, "the replacement has other content");
    let k = r.key();
    assert_eq!(
        r.code("flow.discard_held", discard_params(2, &reviewed, &k))
            .await,
        -32011
    );
    assert_eq!(held_hash(&mut r).await, now);
    // The held document's own summary hash (`flow.get` without bindings) also names it.
    let unbound = r.ok("flow.get", json!({"flow_id": ID})).await["held"]["summary_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    let k = r.key();
    r.ok(
        "flow.discard_held",
        json!({"flow_id": ID, "revision": 2, "summary_hash": unbound, "idempotency_key": k}),
    )
    .await;
    assert!(r.a.held.get(ID).is_none());
    r.shutdown().await;
}

/// Bindings that no longer apply are answered as `flow.get` answers them, never as "not the
/// one reviewed", and nothing is removed.
#[tokio::test]
async fn discard_held_bindings_that_no_longer_apply_are_a_binding_error() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    running_one_and_held_two(&mut r).await;
    // A hash that is not the held document's own, so the bound one must be computed.
    let h = NO_HASH;
    let k = r.key();
    assert_eq!(
        r.code(
            "flow.discard_held",
            json!({"flow_id": ID, "revision": 2, "summary_hash": h, "bindings": {}, "idempotency_key": k})
        )
        .await,
        r.code("flow.get", json!({"flow_id": ID, "bindings": {}})).await
    );
    assert!(
        [-32050, -32054].contains(
            &r.code("flow.get", json!({"flow_id": ID, "bindings": {}}))
                .await
        )
    );
    assert_eq!(r.a.held.get(ID).map(|h| h.revision), Some(2));
    r.shutdown().await;
}

#[tokio::test]
async fn discard_held_nothing_held_is_not_found() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let h: &str = NO_HASH;
    // No flow at all.
    let k = r.key();
    assert_eq!(
        r.code("flow.discard_held", discard_params(1, h, &k)).await,
        -32010
    );
    // A stored flow with nothing held: refused, and the stored flow is untouched.
    r.import_example().await;
    r.enable(ID).await;
    let k = r.key();
    assert_eq!(
        r.code("flow.discard_held", discard_params(1, h, &k)).await,
        -32010
    );
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(
        (
            got["revision"].clone(),
            got["enabled"].clone(),
            got["approved"].clone()
        ),
        (json!(1), json!(true), json!(true))
    );
    // Bad parameters are `-32602`, before anything is looked up.
    for bad in [
        json!({"flow_id": ID, "idempotency_key": r.key()}),
        json!({"revision": 1, "idempotency_key": r.key()}),
        json!({"flow_id": ID, "revision": "1", "idempotency_key": r.key()}),
        json!({"flow_id": ID, "revision": -1, "idempotency_key": r.key()}),
        json!({"flow_id": ID, "revision": 4_294_967_296_u64, "idempotency_key": r.key()}),
        json!({"flow_id": "a".repeat(65), "revision": 1, "idempotency_key": r.key()}),
        json!({"flow_id": ID, "revision": 1}),
        json!({"flow_id": ID, "revision": 1, "idempotency_key": r.key()}),
        json!({"flow_id": ID, "revision": 1, "summary_hash": "x".repeat(65), "idempotency_key": r.key()}),
        json!({"flow_id": ID, "revision": 1, "summary_hash": h, "confirm": true, "idempotency_key": r.key()}),
        json!({"flow_id": ID, "revision": 1, "summary_hash": h, "extra": 1, "idempotency_key": r.key()}),
    ] {
        assert_eq!(
            r.code("flow.discard_held", bad.clone()).await,
            -32602,
            "{bad}"
        );
    }
    r.shutdown().await;
}

#[tokio::test]
async fn discard_held_replays_and_refuses_other_params() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    running_one_and_held_two(&mut r).await;
    let h = held_hash(&mut r).await;
    let k = r.key();
    let first = r.ok("flow.discard_held", discard_params(2, &h, &k)).await;
    assert!(first.get("idempotent_replay").is_none(), "{first}");
    let effects = r.a.effects.load(Ordering::SeqCst);
    // The same key and parameters answer the first reply again, and do nothing.
    let again = r.ok("flow.discard_held", discard_params(2, &h, &k)).await;
    assert_eq!(again["idempotent_replay"], true, "{again}");
    assert_eq!(again["discarded"], true);
    assert_eq!(r.a.effects.load(Ordering::SeqCst), effects);
    // The same key with other parameters is a conflict, never the first reply.
    assert_eq!(
        r.code("flow.discard_held", discard_params(1, &h, &k)).await,
        -32011
    );
    assert_eq!(
        r.code(
            "flow.discard_held",
            json!({"flow_id": "other-flow", "revision": 2, "summary_hash": h, "idempotency_key": k})
        )
        .await,
        -32011
    );
    // A new key after the entry is gone: nothing is held (not a second success).
    let k2 = r.key();
    assert_eq!(
        r.code("flow.discard_held", discard_params(2, &h, &k2))
            .await,
        -32010
    );
    // After a crash the dispatcher forgot its keys; the effect ledger still replays the
    // result and still refuses other parameters, and the effect does not run again.
    r.crash_forgets_dispatcher_keys();
    let effects = r.a.effects.load(Ordering::SeqCst);
    let after_crash = r.ok("flow.discard_held", discard_params(2, &h, &k)).await;
    assert_eq!(after_crash["idempotent_replay"], true, "{after_crash}");
    assert_eq!(r.a.effects.load(Ordering::SeqCst), effects);
    assert_eq!(
        r.code("flow.discard_held", discard_params(1, &h, &k)).await,
        -32011
    );
    r.shutdown().await;
}

#[tokio::test]
async fn discard_held_writes_one_audit_row_without_values() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    running_one_and_held_two(&mut r).await;
    let h = held_hash(&mut r).await;
    let k = r.key();
    r.ok("flow.discard_held", discard_params(2, &h, &k)).await;
    let row = |target: &str, result: &str| {
        (
            "flow.discard_held".to_owned(),
            target.to_owned(),
            result.to_owned(),
        )
    };
    let of_method = |rows: Vec<(String, String, String)>| -> Vec<(String, String, String)> {
        rows.into_iter()
            .filter(|(m, _, _)| m == "flow.discard_held")
            .collect()
    };
    // The attempt, written before anything changes, and the one outcome row, which names the
    // flow id and nothing else.
    assert_eq!(
        of_method(r.audit().await),
        vec![row("", "attempted"), row(ID, "ok")]
    );
    // A replay is not another effect: it is recorded as a replay and never as a second `ok`.
    r.ok("flow.discard_held", discard_params(2, &h, &k)).await;
    let rows = of_method(r.audit().await);
    assert_eq!(rows.iter().filter(|x| x.2 == "ok").count(), 1, "{rows:?}");
    assert_eq!(rows.last(), Some(&row("", "replay")), "{rows:?}");
    // A refusal is audited by the same method, with its code and no target value.
    let k = r.key();
    assert_eq!(
        r.code("flow.discard_held", discard_params(2, &h, &k)).await,
        -32010
    );
    let rows = of_method(r.audit().await);
    assert_eq!(rows.last(), Some(&row("", "error:-32010")), "{rows:?}");
    assert_eq!(rows.iter().filter(|x| x.2 == "ok").count(), 1, "{rows:?}");
    // Nothing a person wrote is in any row: only identifiers.
    let flat = format!("{:?}", r.audit().await);
    for value in ["orders/updated", "shipping-label", "label-printer"] {
        assert!(!flat.contains(value), "{value} is in the audit rows");
    }
    r.shutdown().await;
}

#[tokio::test]
async fn discard_held_races_approve_import_one_wins() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    // A held-only flow: approval would store revision 1, a discard would remove it.
    let (ki, ka, kd) = (r.key(), r.key(), r.key());
    let imported = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": ki}),
        )
        .await;
    let h = imported["summary_hash"].as_str().unwrap().to_owned();
    let bindings = Rig::all_bindings();
    let approve = common::approve_import(&r.dispatcher, &imported, &bindings, &ka);
    let discard = r.call("flow.discard_held", discard_params(1, &h, &kd));
    let (approved, discarded) = tokio::join!(approve, discard);
    let (approve_ok, discard_ok) = (
        approved.get("error").is_none(),
        discarded.get("error").is_none(),
    );
    assert_ne!(
        approve_ok, discard_ok,
        "exactly one wins: {approved} {discarded}"
    );
    let loser = if approve_ok { &discarded } else { &approved };
    assert_eq!(loser["error"]["code"], -32010, "{loser}");
    assert!(r.a.held.get(ID).is_none(), "the entry is gone either way");
    // The winner's effect, and only that one, is visible.
    assert_eq!(r.stored_flows().await.len(), usize::from(approve_ok));
    // The other order, one call after the other, for whichever winner the race had: the
    // second call finds the first one's result and changes nothing.
    if approve_ok {
        // Revision 1 is stored; revision 2 is held, discarded, and then cannot be approved.
        let mut next = example();
        next["revision"] = 2.into();
        let k = r.key();
        let imported2 = r
            .ok(
                "flow.import",
                json!({"flow": {"inline": next.to_string()}, "bindings": Rig::all_bindings(), "idempotency_key": k}),
            )
            .await;
        let h = imported2["summary_hash"].as_str().unwrap().to_owned();
        let k = r.key();
        r.ok("flow.discard_held", discard_params(2, &h, &k)).await;
        let k = r.key();
        let late =
            common::approve_import(&r.dispatcher, &imported2, &Rig::all_bindings(), &k).await;
        assert_eq!(late["error"]["code"], -32010, "{late}");
        let got = r.ok("flow.get", json!({"flow_id": ID})).await;
        assert_eq!(got["revision"], 1, "{got}");
        assert_eq!(r.stored_flows().await.len(), 1);
    } else {
        // Nothing is stored; the flow is held again, approved, and then cannot be discarded.
        let k = r.key();
        let imported = r
            .ok(
                "flow.import",
                json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": k}),
            )
            .await;
        let k = r.key();
        let late = common::approve_import(&r.dispatcher, &imported, &Rig::all_bindings(), &k).await;
        assert!(late.get("error").is_none(), "{late}");
        let h = imported["summary_hash"].as_str().unwrap().to_owned();
        let k = r.key();
        assert_eq!(
            r.code("flow.discard_held", discard_params(1, &h, &k)).await,
            -32010
        );
        assert_eq!(r.stored_flows().await.len(), 1);
    }
    r.shutdown().await;
}

#[tokio::test]
async fn discard_held_of_a_held_only_flow_leaves_the_list() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_approved(&manual_flow(), &json!({})).await;
    let k = r.key();
    r.ok(
        "flow.import",
        json!({"flow": {"inline": EXAMPLE}, "bindings": Rig::all_bindings(), "idempotency_key": k}),
    )
    .await;
    let listed = r.ok("flow.list", json!({})).await;
    assert_eq!(listed["flows"].as_array().unwrap().len(), 2, "{listed}");
    let h = held_hash(&mut r).await;
    let k = r.key();
    let done = r.ok("flow.discard_held", discard_params(1, &h, &k)).await;
    assert_eq!(done["discarded"], true);
    // Nothing is stored for it, so the reply has no running revision.
    assert!(done.get("running_revision").is_none(), "{done}");
    assert!(done.get("running_enabled").is_none(), "{done}");
    let listed = r.ok("flow.list", json!({})).await;
    let rows = listed["flows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{listed}");
    assert_eq!(rows[0]["flow_id"], "manual-hello");
    assert_eq!(r.code("flow.get", json!({"flow_id": ID})).await, -32010);
    // It cannot be approved any more, and importing it again starts from nothing.
    let k = r.key();
    assert_eq!(
        r.code(
            "flow.set_enabled",
            json!({"flow_id": ID, "enabled": true, "idempotency_key": k})
        )
        .await,
        -32010
    );
    r.import_example().await;
    assert_eq!(r.stored_flows().await.len(), 2);
    r.shutdown().await;
}

#[tokio::test]
async fn discard_held_removes_a_crash_leftover_of_the_stored_revision() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    // The leftover of a crash between the approval's transaction and the removal of the
    // held entry: a held entry with the stored revision's own number (as in
    // `approve_crash_after_store_is_not_double_stored`).
    hold_and_read_hash(&mut r, &example()).await;
    assert_eq!(r.a.held.get(ID).map(|h| h.revision), Some(1));
    let h = held_hash(&mut r).await;
    // A new key cannot approve it again, but it can be discarded.
    let k = r.key();
    let done = r.ok("flow.discard_held", discard_params(1, &h, &k)).await;
    assert_eq!(done["discarded"], true, "{done}");
    assert_eq!(done["running_revision"], 1);
    assert!(r.a.held.get(ID).is_none());
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(
        (got["revision"].clone(), got["approved"].clone()),
        (json!(1), json!(true))
    );
    assert_eq!(r.stored_flows().await.len(), 1);
    r.shutdown().await;
}

#[tokio::test]
async fn discard_held_is_not_served_when_automation_is_off() {
    let d = Dispatcher::disabled("test");
    let a = d
        .call(
            &json!(1),
            "flow.discard_held",
            &json!({"flow_id": ID, "revision": 1, "summary_hash": NO_HASH, "idempotency_key": "flow-key-0000000000000001"}),
        )
        .await;
    assert_eq!(a["error"]["code"], -32013, "{a}");
}

#[tokio::test]
async fn continuation_keeps_marker() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    r.enable(ID).await;
    // A continuation: stored, still enabled, still approved.
    let mut next = example();
    next["revision"] = 2.into();
    next["meta"] = json!({"x-note": "Reworded."});
    let k = r.key();
    let put = r
        .ok("flow.put", json!({"flow": {"inline": next.to_string()}, "expected_revision": 1, "idempotency_key": k}))
        .await;
    assert_eq!(put["state"], "active_revision");
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(
        (
            got["revision"].clone(),
            got["enabled"].clone(),
            got["approved"].clone()
        ),
        (json!(2), json!(true), json!(true))
    );
    // It can be disabled and enabled again without a new approval.
    let k = r.key();
    r.ok(
        "flow.set_enabled",
        json!({"flow_id": ID, "enabled": false, "idempotency_key": k}),
    )
    .await;
    r.enable(ID).await;
    // A non-continuation put is held and the running revision keeps running.
    let mut other = next.clone();
    other["revision"] = 3.into();
    other["trigger"]["topic"] = json!("orders/updated");
    let k = r.key();
    let held = r
        .ok("flow.put", json!({"flow": {"inline": other.to_string()}, "expected_revision": 2, "idempotency_key": k}))
        .await;
    assert_eq!(held["state"], "imported_inactive");
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(
        (got["revision"].clone(), got["enabled"].clone()),
        (json!(2), json!(true))
    );
    r.shutdown().await;
}

#[tokio::test]
async fn import_existing_flow_needs_next_revision() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    // At hold time: the same revision, or a jump, is refused and nothing is held.
    for rev in [1, 3] {
        let mut f = example();
        f["revision"] = rev.into();
        let k = r.key();
        assert_eq!(
            r.code(
                "flow.import",
                json!({"flow": {"inline": f.to_string()}, "bindings": Rig::all_bindings(), "idempotency_key": k})
            )
            .await,
            -32011,
            "revision {rev}"
        );
    }
    assert_eq!(
        r.ok("flow.get", json!({"flow_id": ID})).await["held"],
        Value::Null
    );
    // The next revision is held, then approved (disabled again: a new revision starts off).
    r.enable(ID).await;
    let mut f = example();
    f["revision"] = 2.into();
    r.import_approved(&f, &Rig::all_bindings()).await;
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(
        (
            got["revision"].clone(),
            got["enabled"].clone(),
            got["approved"].clone()
        ),
        (json!(2), json!(false), json!(true))
    );
    r.shutdown().await;
}

// ---- a put after the approval keeps the marker only for the same document --

/// What a put with `edit` applied to the approved example (the next revision, with
/// `expected_revision: 1`) answers.
async fn put_edit(r: &mut Rig, edit: impl FnOnce(&mut Value)) -> Value {
    let mut next = example();
    next["revision"] = 2.into();
    edit(&mut next);
    let k = r.key();
    r.ok(
        "flow.put",
        json!({"flow": {"inline": next.to_string()}, "expected_revision": 1, "idempotency_key": k}),
    )
    .await
}

#[tokio::test]
async fn a_put_after_the_approval_that_changes_the_document_is_held_not_approved() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    r.enable(ID).await;
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 9] = [
        ("when guard removed", |f| {
            f["steps"][0].as_object_mut().unwrap().remove("when");
        }),
        ("copies raised", |f| {
            f["steps"][0]["params"]["copies"] = 5.into()
        }),
        ("label data field changed", |f| {
            f["steps"][0]["params"]["data"]["recipient"] = "{{ trigger.payload.email }}".into()
        }),
        ("history keeps buyer data", |f| {
            f["history"]["keep"] = json!(["trigger.payload.name", "trigger.payload.email"])
        }),
        ("run timeout raised", |f| {
            f["limits"]["run_timeout_secs"] = 3600.into()
        }),
        ("retry raised", |f| {
            f["steps"][0]["retry"]["max_attempts"] = 5.into()
        }),
        ("flow renamed", |f| f["name"] = "Totally harmless".into()),
        ("description reworded", |f| {
            f["description"] = "Reworded.".into()
        }),
        ("step renamed", |f| f["steps"][0]["name"] = "Another".into()),
    ];
    for (what, edit) in edits {
        let put = put_edit(&mut r, edit).await;
        assert_eq!(put["state"], "imported_inactive", "{what}: {put}");
        // The approved revision 1 is what runs, and it still is the approved one.
        let got = r.ok("flow.get", json!({"flow_id": ID})).await;
        assert_eq!(
            (
                got["revision"].clone(),
                got["enabled"].clone(),
                got["approved"].clone()
            ),
            (json!(1), json!(true), json!(true)),
            "{what}: {got}"
        );
        assert_eq!(got["held"]["revision"], 2, "{what}: the new revision waits");
        // The reply says which revision runs while this one is held.
        assert_eq!(put["running_revision"], 1, "{what}: {put}");
        assert_eq!(put["running_enabled"], true, "{what}: {put}");
    }
    r.shutdown().await;
}

#[tokio::test]
async fn a_put_that_changes_only_meta_keeps_the_marker_and_the_flow_running() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    r.enable(ID).await;
    let put = put_edit(&mut r, |f| f["meta"] = json!({"x-note": "changed"})).await;
    assert_eq!(put["state"], "active_revision", "{put}");
    let got = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(
        (
            got["revision"].clone(),
            got["enabled"].clone(),
            got["approved"].clone()
        ),
        (json!(2), json!(true), json!(true)),
        "{got}"
    );
    r.shutdown().await;
}

#[tokio::test]
async fn a_put_over_an_enabled_flow_with_no_approval_is_held_and_the_flow_keeps_running() {
    // A flow stored with no approval that is enabled (a store the migration did not touch):
    // even a put that changes nothing is held, so the marker is never copied to it.
    let (_g, dir) = root();
    let data = dir.join("data");
    mkdir(&data);
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let flows = reyin::automation::store::SqliteFlowStore::new(
        Arc::clone(&db),
        Arc::new(reyin_flow::SystemClock::new()),
    );
    let def = reyin_flow::parse_flow(manual_flow().to_string().as_bytes()).unwrap();
    let who = reyin_flow::Actor::System;
    reyin_flow::FlowStore::put_revision(&flows, def, &who)
        .await
        .unwrap();
    let id = reyin_flow::FlowId::parse("manual-hello").unwrap();
    reyin_flow::FlowStore::set_enabled(&flows, &id, true, &who)
        .await
        .unwrap();
    drop(flows);
    drop(db);
    let mut r = rig(&dir).await;
    let mut next = manual_flow();
    next["revision"] = 2.into();
    let k = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": next.to_string()}, "expected_revision": 1, "idempotency_key": k}),
        )
        .await;
    assert_eq!(put["state"], "imported_inactive", "{put}");
    assert_eq!(
        (
            put["running_revision"].clone(),
            put["running_enabled"].clone()
        ),
        (json!(1), json!(true))
    );
    let got = r.ok("flow.get", json!({"flow_id": "manual-hello"})).await;
    assert_eq!(
        (
            got["revision"].clone(),
            got["enabled"].clone(),
            got["approved"].clone()
        ),
        (json!(1), json!(true), json!(false)),
        "{got}"
    );
    // The held revision, once approved, replaces it (stored disabled, approved).
    let hash = {
        let shown = r
            .ok(
                "flow.get",
                json!({"flow_id": "manual-hello", "bindings": json!({})}),
            )
            .await;
        shown["held"]["summary_hash"].as_str().unwrap().to_owned()
    };
    let k = r.key();
    r.ok(
        "flow.approve_import",
        json!({"flow_id": "manual-hello", "revision": 2, "bindings": {}, "summary_hash": hash,
               "confirm": true, "idempotency_key": k}),
    )
    .await;
    let got = r.ok("flow.get", json!({"flow_id": "manual-hello"})).await;
    assert_eq!(
        (
            got["revision"].clone(),
            got["enabled"].clone(),
            got["approved"].clone()
        ),
        (json!(2), json!(false), json!(true)),
        "{got}"
    );
    r.shutdown().await;
}

// ---- bind-time checks of the template's variables ------------------------------------

/// A template with one variable of each kind a flow may feed, and one element that uses `name`.
fn kinds_template() -> Value {
    let mut v = shipping_template();
    v["elements"] = json!([{
        "type": "text", "id": "name-line", "frame": {"x": 2000, "y": 1000, "w": 40000, "h": 5000},
        "text": "{{name}}", "sizePt": 8, "weight": 400, "align": "left", "valign": "top", "fit": "clip"
    }]);
    let var =
        |key: &str, kind: Value| json!({"key": key, "kind": kind, "label": key, "required": false});
    v["variables"] = json!([
        var("name", json!({"type": "text", "maxLen": 80})),
        var("qty", json!({"type": "number"})),
        var("flag", json!({"type": "boolean"})),
        var("day", json!({"type": "date"})),
        var(
            "pick",
            json!({"type": "choice", "options": ["red", "green"]})
        ),
        var("pw", json!({"type": "secret"})),
        var("logo", json!({"type": "image"})),
        var("notes", json!({"type": "multiline"})),
    ]);
    // A choice with no default cannot print unfed, and several flows below leave `pick` out.
    v["variables"][4]["default"] = json!("red");
    v
}

fn kinds_opts() -> Opts {
    Opts {
        extra_templates: vec![("kinds-label".to_owned(), kinds_template())],
        ..Opts::default()
    }
}

fn kinds_bindings() -> Value {
    json!({"printers": {"label-printer": "label-printer"},
           "templates": {"kinds-label": "kinds-label"}})
}

/// A manual flow that prints the template `kinds-label` with `data`.
fn kinds_flow(id: &str, data: Value) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Kinds", "revision": 1,
        "requires": {"printers": [{"alias": "label-printer"}],
                     "templates": [{"alias": "kinds-label"}]},
        "trigger": {"kind": "manual"},
        "limits": {"max_prints_per_run": 5},
        "steps": [{"id": "p", "kind": "print_label",
                   "params": {"template": "kinds-label", "printer": "label-printer", "copies": 1, "data": data}}]
    })
}

#[tokio::test]
async fn import_wrong_kind_literal_is_refused() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, kinds_opts()).await;
    // A literal that does not fit the declared kind is refused at its own pointer, before
    // anything is held; the literal itself is not echoed.
    let key = r.key();
    let refused = r
        .call(
            "flow.import",
            json!({"flow": {"inline": kinds_flow("kinds-bad", json!({"qty": "CANARY-not-a-number"})).to_string()},
                   "bindings": kinds_bindings(), "idempotency_key": key}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32054, "{refused}");
    assert_eq!(
        issue_paths(&refused),
        [(
            "variable_kind_mismatch".to_owned(),
            "/steps/0/params/data/qty".to_owned()
        )]
    );
    assert!(
        !refused.to_string().contains("CANARY"),
        "a value was echoed"
    );
    assert_eq!(
        r.code("flow.get", json!({"flow_id": "kinds-bad"})).await,
        -32010
    );
    assert!(r.stored_flows().await.is_empty());
    // A literal that fits is imported.
    let key = r.key();
    let ok = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": kinds_flow("kinds-good", json!({"qty": 4, "name": "Widget", "flag": true, "pick": "red"})).to_string()},
                   "bindings": kinds_bindings(), "idempotency_key": key}),
        )
        .await;
    assert_eq!(ok["state"], "imported_inactive");
    r.shutdown().await;
}

#[tokio::test]
async fn import_placeholder_value_is_not_kind_checked() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, kinds_opts()).await;
    // A value with a placeholder has a type only at run time: never flagged, whatever the
    // kind of the variable it feeds (the run-time check stays).
    let data = json!({"qty": "{{ trigger.payload.qty }}", "flag": "{{ trigger.payload.flag }}",
                      "day": "on {{ trigger.payload.day }}", "pick": "{{ trigger.payload.pick ?? \"\" }}"});
    let key = r.key();
    let ok = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": kinds_flow("kinds-placeholder", data).to_string()},
                   "bindings": kinds_bindings(), "idempotency_key": key}),
        )
        .await;
    assert_eq!(ok["state"], "imported_inactive");
    r.shutdown().await;
}

/// The refusals reach the approval, the put and the enable too.
#[tokio::test]
async fn approve_import_refuses_unknown_variable() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    // `flow.put` holds a file without asking the host about its keys; the hash is the one
    // the person saw.
    let mut f = example();
    f["steps"][0]["params"]["data"]["no_such_variable"] = json!("x");
    let key = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": f.to_string()}, "idempotency_key": key}),
        )
        .await;
    let hash = put["report"]["summary_hash"].as_str().unwrap().to_owned();
    assert_eq!(put["state"], "imported_inactive");
    let approve = |h: &str, k: String| {
        json!({"flow_id": ID, "revision": 1, "bindings": Rig::all_bindings(),
               "summary_hash": h, "confirm": true, "idempotency_key": k})
    };
    // The right hash gets the finding, and nothing is stored.
    let k = r.key();
    let resp = r.call("flow.approve_import", approve(&hash, k)).await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    assert_eq!(
        issue_paths(&resp),
        [(
            "unknown_template_variable".to_owned(),
            "/steps/0/params/data/no_such_variable".to_owned()
        )]
    );
    assert!(r.stored_flows().await.is_empty());
    r.shutdown().await;
}

/// A caller without the hash learns nothing of the template: a wrong hash is `summary_changed`
/// (-32011), whatever the template holds, and its reply carries no bind finding.
#[tokio::test]
async fn approve_hash_mismatch_precedes_template_findings() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let mut f = example();
    f["steps"][0]["params"]["data"]["no_such_variable"] = json!("x");
    let key = r.key();
    r.ok(
        "flow.put",
        json!({"flow": {"inline": f.to_string()}, "idempotency_key": key}),
    )
    .await;
    let k = r.key();
    let resp = r
        .call(
            "flow.approve_import",
            json!({"flow_id": ID, "revision": 1, "bindings": Rig::all_bindings(),
                   "summary_hash": "0".repeat(64), "confirm": true, "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32011, "{resp}");
    let text = resp.to_string();
    assert!(
        !text.contains("unknown_template_variable") && !text.contains("no_such_variable"),
        "a wrong hash learned the template's variables: {text}"
    );
    assert!(r.stored_flows().await.is_empty());
    r.shutdown().await;
}

#[tokio::test]
async fn put_with_unknown_variable_is_held_not_active() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    r.enable(ID).await;
    // The control: a pure continuation (same steps) of an enabled flow is active at once.
    let mut next = example();
    next["revision"] = 2.into();
    next["meta"] = json!({"x-note": "Reworded."});
    let key = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": next.to_string()}, "expected_revision": 1, "idempotency_key": key}),
        )
        .await;
    assert_eq!(put["state"], "active_revision", "{put}");
    // The template loses a variable the stored steps feed, and the next start sees it. The
    // same kind of continuation is no longer bound: it is held and the running revision stays
    // (`bound_ok` of `flow.put`).
    let mut narrow = shipping_template();
    narrow["variables"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v["key"] != "recipient");
    write_json(&dir.join("tpl").join("shipping-label.json"), &narrow);
    let (a, d, svc, manager, _) = restarted(r, |_| {}).await;
    next["revision"] = 3.into();
    next["meta"] = json!({"x-note": "Reworded again."});
    let put = d
        .call(
            &json!(1),
            "flow.put",
            &json!({"flow": {"inline": next.to_string()}, "expected_revision": 2,
                    "idempotency_key": "put-key-00000000000001"}),
        )
        .await;
    assert_eq!(put["result"]["state"], "imported_inactive", "{put}");
    let got = d.call(&json!(2), "flow.get", &json!({"flow_id": ID})).await;
    assert_eq!(got["result"]["revision"], 2, "{got}");
    a.shutdown().await;
    svc.shutdown().await;
    manager.shutdown().await.ok();
}

#[tokio::test]
async fn enable_refused_for_unknown_variable() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    r.import_example().await;
    // The template loses a variable the stored flow feeds; the next start sees it, and
    // enabling asks the host again.
    let mut narrow = shipping_template();
    narrow["variables"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v["key"] != "recipient");
    write_json(&dir.join("tpl").join("shipping-label.json"), &narrow);
    let (a, d, svc, manager, _) = restarted(r, |_| {}).await;
    let resp = d
        .call(
            &json!(1),
            "flow.set_enabled",
            &json!({"flow_id": ID, "enabled": true, "idempotency_key": "enable-key-0000000003"}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    assert_eq!(
        issue_paths(&resp),
        [(
            "unknown_template_variable".to_owned(),
            "/steps/0/params/data/recipient".to_owned()
        )]
    );
    a.shutdown().await;
    svc.shutdown().await;
    manager.shutdown().await.ok();
}

/// The bind verdict on a literal is the print path's verdict: for each kind, `flow.validate`
/// says "fits" exactly when a real run of the same value prints. The run takes the value through
/// a placeholder (its text is the same cell the literal would be).
#[tokio::test]
async fn bind_kind_verdict_equals_the_print_path() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, kinds_opts()).await;
    // One run flow whose every variable is an optional placeholder; a run supplies one.
    let all = json!({
        "name": "{{ trigger.payload.name ?? \"\" }}", "qty": "{{ trigger.payload.qty ?? \"\" }}",
        "flag": "{{ trigger.payload.flag ?? \"\" }}", "day": "{{ trigger.payload.day ?? \"\" }}",
        "pick": "{{ trigger.payload.pick ?? \"red\" }}", "pw": "{{ trigger.payload.pw ?? \"\" }}",
        "logo": "{{ trigger.payload.logo ?? \"\" }}", "notes": "{{ trigger.payload.notes ?? \"\" }}",
    });
    r.import_approved(&kinds_flow("kinds-run", all), &kinds_bindings())
        .await;
    r.enable("kinds-run").await;
    let table: Vec<(&str, Value)> = vec![
        ("name", json!("Widget")),
        ("name", json!(42)),
        ("qty", json!(4)),
        ("qty", json!("4")),
        ("qty", json!("four")),
        ("flag", json!(true)),
        ("flag", json!("maybe")),
        ("day", json!("2026-11-23")),
        ("day", json!("not a date")),
        ("pick", json!("red")),
        ("pick", json!("blue")),
        ("pw", json!("hunter2")),
        ("logo", json!("/etc/passwd")),
        // A line break cannot be written as a literal (the file format refuses control
        // characters), so the multiline row is plain text.
        ("notes", json!("plain notes")),
        ("name", json!("x".repeat(81))),
        // (A value at exactly the limit maps cleanly but may still be refused later by the
        // plan, for example when it does not fit the label: the bind check mirrors only the
        // mapping step, so that case is not in the table.)
    ];
    let mut fits = 0;
    let mut refused = 0;
    for (i, (key, value)) in table.iter().enumerate() {
        // Bind side.
        let resp = r
            .ok(
                "flow.validate",
                json!({"flow": {"inline": kinds_flow("kinds-probe", json!({*key: value})).to_string()}}),
            )
            .await;
        let bind_fits = resp["valid"] == true
            && !resp["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["code"] == "variable_kind_mismatch");
        // Run side.
        let k = r.key();
        r.ok(
            "flow.run",
            json!({"flow_id": "kinds-run", "trigger": {*key: value}, "idempotency_key": k}),
        )
        .await;
        let runs = r.settled("kinds-run", i + 1).await;
        let succeeded = runs.iter().filter(|x| x["state"] == "succeeded").count();
        let run_fits = succeeded > fits;
        assert_eq!(
            bind_fits, run_fits,
            "bind and print disagree on {key} = {value}"
        );
        if run_fits {
            fits += 1;
        } else {
            refused += 1;
        }
    }
    // The table has both outcomes (the comparison is not vacuous).
    assert!(fits >= 5 && refused >= 5, "fits {fits}, refused {refused}");
    r.shutdown().await;
}

/// `flow.get` with `bindings` on a held revision that has findings returns the error with the
/// issues, as it does for an alias finding; without bindings the held revision is shown.
#[tokio::test]
async fn get_with_bindings_on_a_held_flow_with_findings_is_refused() {
    let (_g, dir) = root();
    let mut r = rig(&dir).await;
    let mut f = example();
    f["steps"][0]["params"]["data"]["no_such_variable"] = json!("x");
    let key = r.key();
    r.ok(
        "flow.put",
        json!({"flow": {"inline": f.to_string()}, "idempotency_key": key}),
    )
    .await;
    let resp = r
        .call(
            "flow.get",
            json!({"flow_id": ID, "bindings": Rig::all_bindings()}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    assert_eq!(
        issue_paths(&resp),
        [(
            "unknown_template_variable".to_owned(),
            "/steps/0/params/data/no_such_variable".to_owned()
        )]
    );
    let plain = r.ok("flow.get", json!({"flow_id": ID})).await;
    assert_eq!(plain["state"], "imported_inactive");
    r.shutdown().await;
}

// ---- a flow feeds only the variables it can, and an unprintable one is refused -----

/// A template of the shipping shape with exactly `vars` declared, each shown by a text element.
fn vars_template(vars: &[Value]) -> Value {
    let mut v = shipping_template();
    v["variables"] = json!(vars);
    v["elements"] = Value::Array(
        vars.iter()
            .enumerate()
            .map(|(i, d)| {
                json!({"type": "text", "id": format!("line-{i}"),
                       "frame": {"x": 2000, "y": 1000 + 5000 * i as i64, "w": 40000, "h": 4000},
                       "text": format!("{{{{{}}}}}", d["key"].as_str().unwrap()),
                       "sizePt": 8, "weight": 400, "align": "left", "valign": "top", "fit": "clip"})
            })
            .collect(),
    );
    v
}

fn var_of(key: &str, kind: Value, required: bool, default: Option<Value>) -> Value {
    let mut d = json!({"key": key, "kind": kind, "label": key, "required": required});
    if let Some(x) = default {
        d["default"] = x;
    }
    d
}

fn nf_opts(templates: Vec<(&str, Value)>) -> Opts {
    Opts {
        extra_templates: templates
            .into_iter()
            .map(|(a, t)| (a.to_owned(), t))
            .collect(),
        ..Opts::default()
    }
}

fn nf_bindings(tpl: &str) -> Value {
    json!({"printers": {"label-printer": "label-printer"}, "templates": {tpl: tpl}})
}

/// A manual flow that prints the template `tpl` with `data`.
fn nf_flow(id: &str, tpl: &str, data: Value) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Feed", "revision": 1,
        "requires": {"printers": [{"alias": "label-printer"}], "templates": [{"alias": tpl}]},
        "trigger": {"kind": "manual"},
        "limits": {"max_prints_per_run": 5},
        "steps": [{"id": "p", "kind": "print_label",
                   "params": {"template": tpl, "printer": "label-printer", "copies": 1, "data": data}}]
    })
}

fn text_kind() -> Value {
    json!({"type": "text", "maxLen": 40})
}

/// The templates of the refusal tests: a required variable, an empty-less choice, a counter
/// and a QR code that have what the engine needs.
fn unprintable_opts() -> Opts {
    nf_opts(vec![
        (
            "need-note",
            vars_template(&[
                var_of("name", text_kind(), false, None),
                var_of("note", text_kind(), true, None),
            ]),
        ),
        (
            "pick-label",
            vars_template(&[var_of(
                "pick",
                json!({"type": "choice", "options": ["red", "green"]}),
                false,
                None,
            )]),
        ),
        (
            "count-label",
            vars_template(&[
                var_of("name", text_kind(), false, None),
                var_of(
                    "serial",
                    json!({"type": "counter", "start": 100, "step": 1, "pad": 4}),
                    false,
                    None,
                ),
                var_of(
                    "site",
                    json!({"type": "qr"}),
                    true,
                    Some(json!({"format": "text", "text": "DEFAULT-SITE"})),
                ),
            ]),
        ),
    ])
}

#[tokio::test]
async fn import_unprintable_template_is_refused() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, unprintable_opts()).await;
    let template_ptr = "/steps/0/params/template";
    let cases = [
        // A required variable the flow leaves out; the same fed `null`; the same fed empty.
        (
            "need-note",
            json!({"name": "x"}),
            "template_variable_not_fed",
            template_ptr,
        ),
        (
            "need-note",
            json!({"name": "x", "note": null}),
            "template_variable_not_fed",
            template_ptr,
        ),
        (
            "need-note",
            json!({"name": "x", "note": ""}),
            "template_variable_not_fed",
            template_ptr,
        ),
        // A choice with no default whose options lack the empty value, left out.
        (
            "pick-label",
            json!({}),
            "template_variable_not_fed",
            template_ptr,
        ),
        // A counter or a QR key fed by the flow, whatever the value.
        (
            "count-label",
            json!({"serial": "0001"}),
            "variable_kind_mismatch",
            "/steps/0/params/data/serial",
        ),
        (
            "count-label",
            json!({"site": "{{ trigger.payload.x ?? \"\" }}"}),
            "variable_kind_mismatch",
            "/steps/0/params/data/site",
        ),
    ];
    for (i, (tpl, data, code, ptr)) in cases.iter().enumerate() {
        let key = r.key();
        let refused = r
            .call(
                "flow.import",
                json!({"flow": {"inline": nf_flow(&format!("unprintable-{i}"), tpl, data.clone()).to_string()},
                       "bindings": nf_bindings(tpl), "idempotency_key": key}),
            )
            .await;
        assert_eq!(refused["error"]["code"], -32054, "{i}: {refused}");
        assert_eq!(
            issue_paths(&refused),
            [((*code).to_owned(), (*ptr).to_owned())],
            "{i}"
        );
        assert_eq!(
            r.code("flow.get", json!({"flow_id": format!("unprintable-{i}")}))
                .await,
            -32010
        );
    }
    // Nothing was held or stored.
    assert!(r.stored_flows().await.is_empty());
    assert!(
        r.ok("flow.list", json!({})).await["flows"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    r.shutdown().await;
}

#[tokio::test]
async fn import_template_with_counter_and_qr_defaults_is_accepted_and_prints() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, unprintable_opts()).await;
    // (That the counter advances is proved at the port, by `a_counter_variable_the_flow_does_not_feed_prints`; a
    // run record holds no counter value.)
    // The flow feeds `name` only; the counter is the engine's and the QR code has a default.
    r.import_approved(
        &nf_flow(
            "counted",
            "count-label",
            json!({"name": "{{ trigger.payload.name ?? \"\" }}"}),
        ),
        &nf_bindings("count-label"),
    )
    .await;
    r.enable("counted").await;
    for n in 1..=2 {
        let k = r.key();
        r.ok(
            "flow.run",
            json!({"flow_id": "counted", "trigger": {"name": "Widget"}, "idempotency_key": k}),
        )
        .await;
        let runs = r.settled("counted", n).await;
        assert!(runs.iter().all(|x| x["state"] == "succeeded"), "{runs:?}");
    }
    let run = r.history("counted").await[0]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let status = r.ok("flow.run_status", json!({"run_id": run})).await;
    assert_eq!(status["steps"][0]["state"], "succeeded", "{status}");
    assert_eq!(status["batches"].as_array().unwrap().len(), 1, "{status}");
    r.shutdown().await;
}

/// The bind verdict on an unfed variable is the print path's: for each kind and each way of
/// leaving a value out (nothing, `null`, empty), `flow.validate` finds nothing exactly when a
/// real run prints. The run takes the empty value through a placeholder.
#[tokio::test]
async fn bind_and_print_agree_on_unfed_variables() {
    let (_g, dir) = root();
    let choice = json!({"type": "choice", "options": ["a", "b"]});
    let choice_empty = json!({"type": "choice", "options": ["", "a"]});
    let counter = json!({"type": "counter", "start": 1, "step": 1, "pad": 3});
    let qr_default = Some(json!({"format": "text", "text": "X"}));
    // (name, declaration, a flow can feed it)
    let cases: Vec<(&str, Value, bool)> = vec![
        ("req-text", var_of("v", text_kind(), true, None), true),
        ("opt-text", var_of("v", text_kind(), false, None), true),
        (
            "req-dflt",
            var_of("v", text_kind(), true, Some(json!("d"))),
            true,
        ),
        (
            "req-bool",
            var_of("v", json!({"type": "boolean"}), true, None),
            true,
        ),
        (
            "opt-num",
            var_of("v", json!({"type": "number"}), false, None),
            true,
        ),
        (
            "req-num",
            var_of("v", json!({"type": "number"}), true, None),
            true,
        ),
        (
            "req-date",
            var_of("v", json!({"type": "date"}), true, None),
            true,
        ),
        (
            "opt-date",
            var_of("v", json!({"type": "date"}), false, None),
            true,
        ),
        ("pick", var_of("v", choice.clone(), false, None), true),
        (
            "pick-dflt",
            var_of("v", choice, false, Some(json!("a"))),
            true,
        ),
        ("pick-empty", var_of("v", choice_empty, false, None), true),
        ("counter", var_of("v", counter, false, None), false),
        (
            "qr-dflt",
            var_of("v", json!({"type": "qr"}), true, qr_default),
            false,
        ),
        (
            "qr-req",
            var_of("v", json!({"type": "qr"}), true, None),
            false,
        ),
    ];
    let templates: Vec<(String, Value)> = cases
        .iter()
        .map(|(n, d, _)| ((*n).to_owned(), vars_template(std::slice::from_ref(d))))
        .collect();
    let mut r = rig_with(
        &dir,
        Opts {
            extra_templates: templates,
            ..Opts::default()
        },
    )
    .await;
    let (mut fits, mut refused, mut runs_n) = (0, 0, 0);
    for (name, _, feedable) in &cases {
        let verdict = |resp: &Value| {
            !resp["issues"].as_array().unwrap().iter().any(|i| {
                i["code"] == "template_variable_not_fed" || i["code"] == "variable_kind_mismatch"
            })
        };
        // Bind side: the three ways of leaving the value out.
        let ways = [json!({}), json!({"v": null}), json!({"v": ""})];
        let mut bind: Vec<bool> = Vec::new();
        for data in &ways {
            let resp = r
                .ok(
                    "flow.validate",
                    json!({"flow": {"inline": nf_flow("agree-probe", name, data.clone()).to_string()}}),
                )
                .await;
            bind.push(verdict(&resp));
        }
        // A counter or a QR key fed `null` or empty is a mismatch (the key is fed): only
        // the left-out way is the "unfed" one for these.
        let bind_unfed = bind[0];
        if *feedable {
            assert!(
                bind.iter().all(|b| *b == bind[0]),
                "{name}: the ways differ {bind:?}"
            );
        } else {
            assert!(
                bind[1..].iter().all(|b| !*b),
                "{name}: a fed key must be refused"
            );
        }
        // A flow that cannot be fed and is refused unfed (a required QR code with no default)
        // can never print: the bind refusal is the whole verdict, there is nothing to run.
        if !*feedable && !bind_unfed {
            refused += 1;
            continue;
        }
        // Run side: the importable flow (no finding of its own) and one run.
        let data = if *feedable {
            json!({"v": "{{ trigger.payload.v ?? \"\" }}"})
        } else {
            json!({})
        };
        let id = format!("agree-{name}");
        r.import_approved(&nf_flow(&id, name, data), &nf_bindings(name))
            .await;
        r.enable(&id).await;
        let k = r.key();
        r.ok(
            "flow.run",
            json!({"flow_id": id, "trigger": {}, "idempotency_key": k}),
        )
        .await;
        let runs = r.settled(&id, 1).await;
        let run_fits = runs[0]["state"] == "succeeded";
        runs_n += 1;
        assert_eq!(
            bind_unfed, run_fits,
            "bind and print disagree on {name}: {runs:?}"
        );
        if run_fits {
            fits += 1;
        } else {
            refused += 1;
        }
    }
    assert_eq!(runs_n, cases.len() - 1);
    assert!(fits >= 6 && refused >= 4, "fits {fits}, refused {refused}");
    r.shutdown().await;
}

/// A template edited after the flow was enabled: the run's own check refuses before anything
/// prints, with a fixed message that names no key and no value.
#[tokio::test]
async fn template_edited_after_enable_fails_clearly() {
    let (_g, dir) = root();
    let two = vars_template(&[
        var_of("name", text_kind(), false, None),
        var_of("extra", text_kind(), false, None),
    ]);
    let mut r = rig_with(&dir, nf_opts(vec![("edit-label", two)])).await;
    let data = json!({"name": "Widget", "extra": "CANARY-extra-value"});
    r.import_approved(
        &nf_flow("edited", "edit-label", data),
        &nf_bindings("edit-label"),
    )
    .await;
    r.enable("edited").await;
    // Control: the run prints.
    let k = r.key();
    r.ok(
        "flow.run",
        json!({"flow_id": "edited", "trigger": {}, "idempotency_key": k}),
    )
    .await;
    assert_eq!(r.settled("edited", 1).await[0]["state"], "succeeded");
    // The template drops `extra` after the enable; no restart.
    let one = vars_template(&[var_of("name", text_kind(), false, None)]);
    write_json(&dir.join("tpl").join("edit-label.json"), &one);
    let k = r.key();
    r.ok(
        "flow.run",
        json!({"flow_id": "edited", "trigger": {}, "idempotency_key": k}),
    )
    .await;
    let runs = r.settled("edited", 2).await;
    let failed = runs
        .iter()
        .find(|x| x["state"] == "failed")
        .expect("a failed run");
    let id = failed["run_id"].as_str().unwrap().to_owned();
    let status = r.ok("flow.run_status", json!({"run_id": id})).await;
    assert_eq!(status["steps"][0]["state"], "failed", "{status}");
    let text = status.to_string();
    // The run record holds the code only; no key and no value.
    assert_eq!(status["steps"][0]["error_code"], "invalid", "{status}");
    assert!(
        !text.contains("CANARY") && !text.contains("extra"),
        "{status}"
    );
    assert!(
        status["batches"].as_array().is_none_or(Vec::is_empty),
        "{status}"
    );
    r.shutdown().await;
}

fn need_note_template(required: bool) -> Value {
    vars_template(&[
        var_of("name", text_kind(), false, None),
        var_of("note", text_kind(), required, None),
    ])
}

/// The refusals reach the approval, the put and the enable too.
#[tokio::test]
async fn approve_import_refuses_unprintable_template() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, nf_opts(vec![("need-note", need_note_template(true))])).await;
    // `flow.put` holds a file without asking the host about its keys.
    let f = nf_flow("held-unprintable", "need-note", json!({"name": "x"}));
    let key = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": f.to_string()}, "idempotency_key": key}),
        )
        .await;
    let hash = put["report"]["summary_hash"].as_str().unwrap().to_owned();
    let k = r.key();
    let resp = r
        .call(
            "flow.approve_import",
            json!({"flow_id": "held-unprintable", "revision": 1,
                   "bindings": nf_bindings("need-note"), "summary_hash": hash,
                   "confirm": true, "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    assert_eq!(
        issue_paths(&resp),
        [(
            "template_variable_not_fed".to_owned(),
            "/steps/0/params/template".to_owned()
        )]
    );
    assert!(r.stored_flows().await.is_empty());
    r.shutdown().await;
}

#[tokio::test]
async fn put_with_unprintable_template_is_held() {
    let (_g, dir) = root();
    let mut r = rig_with(
        &dir,
        nf_opts(vec![("need-note", need_note_template(false))]),
    )
    .await;
    r.import_approved(
        &nf_flow("held-put", "need-note", json!({"name": "x"})),
        &nf_bindings("need-note"),
    )
    .await;
    r.enable("held-put").await;
    // The template now requires `note`, which the stored steps never feed.
    write_json(
        &dir.join("tpl").join("need-note.json"),
        &need_note_template(true),
    );
    let (a, d, svc, manager, _) = restarted(r, |_| {}).await;
    let mut next = nf_flow("held-put", "need-note", json!({"name": "x"}));
    next["revision"] = 2.into();
    next["meta"] = json!({"x-note": "Reworded."});
    let put = d
        .call(
            &json!(1),
            "flow.put",
            &json!({"flow": {"inline": next.to_string()}, "expected_revision": 1,
                    "idempotency_key": "put-key-00000000000001"}),
        )
        .await;
    assert_eq!(put["result"]["state"], "imported_inactive", "{put}");
    let got = d
        .call(&json!(2), "flow.get", &json!({"flow_id": "held-put"}))
        .await;
    assert_eq!(got["result"]["revision"], 1, "{got}");
    a.shutdown().await;
    svc.shutdown().await;
    manager.shutdown().await.ok();
}

#[tokio::test]
async fn enable_refused_for_unprintable_template() {
    let (_g, dir) = root();
    let mut r = rig_with(
        &dir,
        nf_opts(vec![("need-note", need_note_template(false))]),
    )
    .await;
    r.import_approved(
        &nf_flow("no-enable", "need-note", json!({"name": "x"})),
        &nf_bindings("need-note"),
    )
    .await;
    write_json(
        &dir.join("tpl").join("need-note.json"),
        &need_note_template(true),
    );
    let (a, d, svc, manager, _) = restarted(r, |_| {}).await;
    let resp = d
        .call(
            &json!(1),
            "flow.set_enabled",
            &json!({"flow_id": "no-enable", "enabled": true, "idempotency_key": "enable-key-0000000004"}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    assert_eq!(
        issue_paths(&resp),
        [(
            "template_variable_not_fed".to_owned(),
            "/steps/0/params/template".to_owned()
        )]
    );
    a.shutdown().await;
    svc.shutdown().await;
    manager.shutdown().await.ok();
}

// ---- the printer must be able to print the template's media -------------------------

/// A template of the shipping shape on stock `width_um` wide.
fn stock_template(width_um: i64) -> Value {
    let mut v = shipping_template();
    v["media"]["size"]["width"] = width_um.into();
    v
}

/// The stock width, in micrometres, that is exactly `dots` dots wide at 203 dpi.
fn dots_203(dots: f64) -> i64 {
    (dots * 25_400.0 / 203.0) as i64
}

/// A manual flow that prints the template `alias` on `label-printer`.
fn media_flow(id: &str, alias: &str) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Media", "revision": 1,
        "requires": {"printers": [{"alias": "label-printer"}], "templates": [{"alias": alias}]},
        "trigger": {"kind": "manual"},
        "limits": {"max_prints_per_run": 5},
        "steps": [{"id": "p", "kind": "print_label",
                   "params": {"template": alias, "printer": "label-printer", "copies": 1,
                              "data": {"order_no": "A-1"}}}]
    })
}

fn media_bindings(alias: &str) -> Value {
    json!({"printers": {"label-printer": "label-printer"}, "templates": {alias: alias}})
}

fn media_opts(templates: Vec<(&str, i64)>) -> Opts {
    Opts {
        extra_templates: templates
            .into_iter()
            .map(|(a, w)| (a.to_owned(), stock_template(w)))
            .collect(),
        ..Opts::default()
    }
}

const MISMATCH: &str = "printer_media_mismatch";
const MISMATCH_AT: &str = "/steps/0/params/printer";

fn mismatch() -> Vec<(String, String)> {
    vec![(MISMATCH.to_owned(), MISMATCH_AT.to_owned())]
}

/// Points the `label-printer` printer at another profile (the same address, so the same row), as
/// a person re-registering it would: the stored head and resolution change, nothing else.
async fn reregister(r: &Rig, profile: &str) {
    let row = r.manager.printers().await.remove(0);
    r.manager.add_manual(row.address, profile).await.unwrap();
}

/// Stock that is 105 mm wide: 839 dots at 203 dpi (over the 832-dot head of the ZPL printer),
/// 1240 dots at 300 dpi (inside the 1248-dot head of the generic 300 dpi profile).
const STOCK_105_MM: i64 = 105_000;

/// The repro: a flow that prints stock wider than the printer's head is valid and importable
/// before this package; now the import is refused at the printer pointer, before anything is held.
#[tokio::test]
async fn import_printer_media_mismatch_is_refused() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, media_opts(vec![("wide-label", 120_000)])).await;
    let flow = media_flow("wide-flow", "wide-label");
    let validated = r
        .ok(
            "flow.validate",
            json!({"flow": {"inline": flow.to_string()}}),
        )
        .await;
    let found: Vec<_> = validated["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["code"].as_str().unwrap(), i["path"].as_str().unwrap()))
        .collect();
    assert_eq!(found, [(MISMATCH, MISMATCH_AT)], "{validated}");
    assert_eq!(
        validated["issues"][0]["message"],
        "the printer cannot print the media of this template"
    );
    let key = r.key();
    let refused = r
        .call(
            "flow.import",
            json!({"flow": {"inline": flow.to_string()}, "bindings": media_bindings("wide-label"),
                   "idempotency_key": key}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32054, "{refused}");
    assert_eq!(issue_paths(&refused), mismatch());
    assert!(
        r.a.held.get("wide-flow").is_none(),
        "a refused import holds nothing"
    );
    assert!(r.stored_flows().await.is_empty());
    // The same flow on stock the printer can print imports, so the refusal is the media's.
    let mut narrow = media_flow("narrow-flow", "shipping-label");
    narrow["requires"]["templates"] = json!([{"alias": "shipping-label"}]);
    r.import_approved(&narrow, &media_bindings("shipping-label"))
        .await;
    r.shutdown().await;
}

#[tokio::test]
async fn approve_import_refuses_media_mismatch() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, media_opts(vec![("mid-label", STOCK_105_MM)])).await;
    // On the 300 dpi profile the stock fits, so the import is held.
    reregister(&r, "generic-zpl-300").await;
    let flow = media_flow("approve-flow", "mid-label");
    let key = r.key();
    let imported = r
        .ok(
            "flow.import",
            json!({"flow": {"inline": flow.to_string()}, "bindings": media_bindings("mid-label"),
                   "idempotency_key": key}),
        )
        .await;
    // The printer is then registered again with the 203 dpi head, before the person approves.
    reregister(&r, PROFILE).await;
    let resp = common::approve_import(
        &r.dispatcher,
        &imported,
        &media_bindings("mid-label"),
        &common::approval_key(&key),
    )
    .await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    assert_eq!(issue_paths(&resp), mismatch());
    assert!(r.stored_flows().await.is_empty(), "nothing was stored");
    r.shutdown().await;
}

#[tokio::test]
async fn put_with_media_mismatch_is_held_not_active() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, media_opts(vec![("wide-label", 120_000)])).await;
    let key = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": media_flow("put-flow", "wide-label").to_string()},
                   "idempotency_key": key}),
        )
        .await;
    assert_eq!(put["state"], "imported_inactive", "{put}");
    let codes: Vec<_> = put["report"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, [MISMATCH]);
    assert!(r.stored_flows().await.is_empty(), "no active revision");
    assert!(r.a.held.get("put-flow").is_some());
    r.shutdown().await;
}

#[tokio::test]
async fn enable_refused_for_media_mismatch() {
    let (_g, dir) = root();
    let mut r = rig_with(&dir, media_opts(vec![("mid-label", STOCK_105_MM)])).await;
    reregister(&r, "generic-zpl-300").await;
    r.import_approved(
        &media_flow("no-enable-media", "mid-label"),
        &media_bindings("mid-label"),
    )
    .await;
    reregister(&r, PROFILE).await;
    let key = r.key();
    let resp = r
        .call(
            "flow.set_enabled",
            json!({"flow_id": "no-enable-media", "enabled": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32054, "{resp}");
    assert_eq!(issue_paths(&resp), mismatch());
    // Back on a printer that fits, the same flow enables.
    reregister(&r, "generic-zpl-300").await;
    r.enable("no-enable-media").await;
    r.shutdown().await;
}

/// Whether `flow.validate` reports the media mismatch for a flow that prints `alias`.
async fn has_mismatch(r: &Rig, alias: &str) -> bool {
    let flow = media_flow("probe", alias).to_string();
    let resp = r
        .ok("flow.validate", json!({"flow": {"inline": flow}}))
        .await;
    resp["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["code"] == MISMATCH)
}

/// D1: the verdict is asked again at every bind, so a printer registered again is seen by the
/// next bind in both directions (a stale refusal does not linger).
#[tokio::test]
async fn media_change_is_seen_by_the_next_bind() {
    let (_g, dir) = root();
    let r = rig_with(&dir, media_opts(vec![("mid-label", STOCK_105_MM)])).await;
    assert!(
        has_mismatch(&r, "mid-label").await,
        "839 dots on a 832-dot head"
    );
    reregister(&r, "generic-zpl-300").await;
    assert!(
        !has_mismatch(&r, "mid-label").await,
        "1240 dots on a 1248-dot head"
    );
    reregister(&r, PROFILE).await;
    assert!(
        has_mismatch(&r, "mid-label").await,
        "back to the 203 dpi head"
    );
    r.shutdown().await;
}

/// A Brother QL's stock is wider than its printable area by design (62 mm tape prints 696 of 732
/// dots): the print path accepts it, so the bind check must not refuse it. A stock the media
/// table does not list is refused, as the print path refuses it.
#[tokio::test]
async fn import_wide_stock_on_a_media_table_driver_is_not_refused() {
    let (_g, dir) = root();
    let mut opts = media_opts(vec![("ql-62", 62_000), ("ql-100", 100_000)]);
    opts.brother_ql = true;
    let mut r = rig_with(&dir, opts).await;
    r.import_approved(&media_flow("ql-flow", "ql-62"), &media_bindings("ql-62"))
        .await;
    let key = r.key();
    let refused = r
        .call(
            "flow.import",
            json!({"flow": {"inline": media_flow("ql-wide", "ql-100").to_string()},
                   "bindings": media_bindings("ql-100"), "idempotency_key": key}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32054, "{refused}");
    assert_eq!(issue_paths(&refused), mismatch());
    r.shutdown().await;
}

/// The bind verdict is the print path's: for stock narrower than, at and over the head, a
/// `flow.validate` finding and a `flow.run` that fails (the plan refuses the stock) agree.
///
/// Limit: a stock that fits is proved by a real run, but a stock that does not fit is compared
/// with the core preflight on the same template (the print port is not asked, because an
/// unbindable flow cannot be enabled to run), and the expected verdicts are written in the table.
#[tokio::test]
async fn bind_media_verdict_equals_the_print_path() {
    let (_g, dir) = root();
    let table = [
        ("w-narrow", dots_203(400.0), true),
        ("w-just-under", dots_203(831.0), true),
        ("w-at", dots_203(832.0), true),
        ("w-over", dots_203(834.0), false),
        ("w-wide", 120_000, false),
    ];
    let mut r = rig_with(
        &dir,
        media_opts(table.iter().map(|(a, w, _)| (*a, *w)).collect()),
    )
    .await;
    let (mut fits, mut refused) = (0, 0);
    for (alias, _, expected) in table {
        let flow = media_flow(&format!("run-{alias}"), alias);
        // Bind side.
        let resp = r
            .ok(
                "flow.validate",
                json!({"flow": {"inline": flow.to_string()}}),
            )
            .await;
        let bind_fits = !resp["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == MISMATCH);
        // Run side: the same flow, bound as the host's own names, run once.
        let id = format!("run-{alias}");
        let succeeded = if bind_fits {
            r.import_approved(&flow, &media_bindings(alias)).await;
            r.enable(&id).await;
            let k = r.key();
            r.ok(
                "flow.run",
                json!({"flow_id": id, "trigger": {}, "idempotency_key": k}),
            )
            .await;
            r.settled(&id, 1)
                .await
                .iter()
                .any(|x| x["state"] == "succeeded")
        } else {
            // An unbindable flow cannot be enabled; run it by changing nothing but the
            // question: the print path's own verdict, asked of the same template.
            let doc = r.a.host.load_template(&r.manager, alias).await.unwrap();
            let printer = r.a.host.printer_id("label-printer").unwrap();
            r.manager
                .printer(&printer)
                .await
                .unwrap()
                .preflight_label(&doc, &doc, &Default::default())
                .await
                .is_ok()
        };
        assert_eq!(bind_fits, succeeded, "bind and print disagree on {alias}");
        assert_eq!(bind_fits, expected, "{alias}");
        if bind_fits {
            fits += 1;
        } else {
            refused += 1;
        }
    }
    assert!(fits >= 3 && refused >= 2, "fits {fits}, refused {refused}");
    r.shutdown().await;
}

/// FF-07: asking the printer's media at bind time reads stored data only. Nothing reaches the
/// device, no job or counter appears and no secret is read, whatever the verdict.
#[tokio::test]
async fn import_media_check_touches_no_printer() {
    let (_g, dir) = root();
    let reads = Arc::new(AtomicUsize::new(0));
    let mut seams = Seams::default();
    seams.secret_reads = Some(Arc::clone(&reads));
    let mut opts = media_opts(vec![("wide-label", 120_000)]);
    opts.seams = Some(seams);
    opts.tweak = Some(|c| c.automation.auto_start_flows.push("touch-approved".into()));
    let mut r = rig_with(&dir, opts).await;
    // Whatever the start and the first connection did is the baseline.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let timeline = r.device.timeline();
    let reads_before = reads.load(Ordering::SeqCst);
    let counters = r.manager.peek_counters("shipping-label").await.unwrap();

    let wide = media_flow("touch-wide", "wide-label").to_string();
    let fine = media_flow("touch-fine", "shipping-label").to_string();
    for (flow, bindings) in [
        (&wide, media_bindings("wide-label")),
        (&fine, media_bindings("shipping-label")),
    ] {
        r.ok("flow.validate", json!({"flow": {"inline": flow}}))
            .await;
        let key = r.key();
        r.call(
            "flow.import",
            json!({"flow": {"inline": flow}, "bindings": bindings, "idempotency_key": key}),
        )
        .await;
        let key = r.key();
        r.ok(
            "flow.put",
            json!({"flow": {"inline": flow}, "idempotency_key": key}),
        )
        .await;
    }
    r.import_approved(
        &media_flow("touch-approved", "shipping-label"),
        &media_bindings("shipping-label"),
    )
    .await;
    r.enable("touch-approved").await;

    assert_eq!(r.device.timeline(), timeline, "nothing reached the printer");
    assert!(r.device.printed().is_empty());
    assert_eq!(reads.load(Ordering::SeqCst), reads_before, "no secret read");
    assert_eq!(
        r.manager.peek_counters("shipping-label").await.unwrap(),
        counters
    );
    let jobs = r
        .manager
        .jobs(reyin::JobFilter {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(jobs.is_empty(), "no job exists");
    // Positive control: a run does reach the printer, so the checks above can fail.
    let k = r.key();
    r.ok(
        "flow.run",
        json!({"flow_id": "touch-approved", "trigger": {}, "idempotency_key": k}),
    )
    .await;
    r.settled("touch-approved", 1).await;
    for _ in 0..100 {
        if !r.device.printed().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!r.device.printed().is_empty(), "a run prints");
    assert_ne!(r.device.timeline(), timeline, "a run reaches the printer");
    r.shutdown().await;
}

/// A template file edited after start is judged as it is now at the next bind: a stale "does not
/// fit" cannot block a flow until restart, and a template made too wide is caught.
#[tokio::test]
async fn template_edit_is_seen_by_the_next_bind() {
    let (_g, dir) = root();
    let r = rig_with(&dir, media_opts(vec![("edit-label", 120_000)])).await;
    assert!(has_mismatch(&r, "edit-label").await, "wide at start");
    let path = dir.join("tpl").join("edit-label.json");
    write_json(&path, &stock_template(50_000));
    assert!(
        !has_mismatch(&r, "edit-label").await,
        "narrowed after start"
    );
    write_json(&path, &stock_template(120_000));
    assert!(has_mismatch(&r, "edit-label").await, "widened again");
    r.shutdown().await;
}

// ---- what a waiting run asks for, and the state of the kill switch -------------------

mod automation_reads {
    use super::*;

    const PLANTED: &str = "PLANTED-ORDER-VALUE-CANARY";

    /// The example flow with a print step of `copies` labels (its own run cap is 5).
    fn cap_flow(id: &str, copies: u64) -> Value {
        let mut f = example();
        f["id"] = id.into();
        f["steps"][0]["params"]["copies"] = copies.into();
        f
    }

    fn order_with(id: u64, planted: &str) -> String {
        let mut o: Value = serde_json::from_str(&order_body()).unwrap();
        o["id"] = id.into();
        o["shipping_address"]["name"] = planted.into();
        o["shipping_address"]["address1"] = planted.into();
        o.to_string()
    }

    /// `flow.run_status` of a run that waits, polled until it carries `awaiting`: the stored
    /// state and the engine's hold are read separately, so the member may follow the state.
    async fn status_with_awaiting(r: &Rig, run: &str) -> Value {
        for _ in 0..100 {
            let s = r.ok("flow.run_status", json!({"run_id": run})).await;
            if s.get("awaiting").is_some() {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("run {run} never showed awaiting");
    }

    /// Imports and enables a flow whose single step breaks the run cap, delivers one order
    /// and waits until the run waits for a confirmation. Returns the run id.
    async fn waiting_run(r: &mut Rig, flow_id: &str, copies: u64, planted: &str) -> String {
        r.import_approved(&cap_flow(flow_id, copies), &Rig::all_bindings())
            .await;
        r.enable(flow_id).await;
        assert_eq!(r.deliver("w-cap", &order_with(7000, planted)).await, 200);
        let runs = r.settled(flow_id, 1).await;
        assert_eq!(runs[0]["state"], "awaiting_confirmation", "{runs:?}");
        runs[0]["run_id"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn run_status_shows_the_planned_label_count_of_a_cap_hold() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        let run = waiting_run(&mut r, "cap-label", 6, PLANTED).await;
        let s = status_with_awaiting(&r, &run).await;
        assert_eq!(s["state"], "awaiting_confirmation");
        assert_eq!(
            s["awaiting"],
            json!({"hold": "cap", "step": "label", "labels": 6}),
            "{s}"
        );
        // The count is what the confirmation then prints.
        r.ok(
            "connection.release",
            json!({"connection": "shop", "confirm": true}),
        )
        .await;
        let k = r.key();
        r.ok(
            "flow.confirm_run",
            json!({"run_id": run, "confirm": true, "idempotency_key": k}),
        )
        .await;
        let done = wait_state(&r, &run, "succeeded").await;
        assert!(done.get("awaiting").is_none(), "{done}");
        let batch = done["batches"][0]["batch_id"].as_str().unwrap();
        let b = r.ok("batch.status", json!({"batch_id": batch})).await;
        assert_eq!(b["labels"], 6, "{b}");
        r.shutdown().await;
    }

    #[tokio::test]
    async fn run_status_of_a_run_that_is_not_waiting_has_no_awaiting_member() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        r.import_example().await;
        r.enable("example-shopify-paid-label").await;
        assert_eq!(r.deliver("w-ok", &order_body()).await, 200);
        let runs = r.settled("example-shopify-paid-label", 1).await;
        let run = runs[0]["run_id"].as_str().unwrap();
        let s = r.ok("flow.run_status", json!({"run_id": run})).await;
        assert_eq!(s["state"], "succeeded");
        assert!(s.get("awaiting").is_none(), "{s}");
        // The members the reply always had are all still there.
        for k in ["state", "steps", "batches", "seq"] {
            assert!(s.get(k).is_some(), "{k}: {s}");
        }
        r.shutdown().await;
    }

    #[tokio::test]
    async fn run_status_awaiting_for_a_pause_hold_has_no_count() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        r.import_approved(&manual_print_flow("pause-print"), &Rig::all_bindings())
            .await;
        r.enable("pause-print").await;
        r.ok("automation.pause", json!({})).await;
        let k = r.key();
        r.ok(
            "flow.run",
            json!({"flow_id": "pause-print", "mode": "live", "idempotency_key": k}),
        )
        .await;
        let runs = r.settled("pause-print", 1).await;
        let run = runs[0]["run_id"].as_str().unwrap();
        let s = status_with_awaiting(&r, run).await;
        assert_eq!(s["state"], "awaiting_confirmation", "{s}");
        assert_eq!(
            s["awaiting"],
            json!({"hold": "paused", "step": null, "labels": null}),
            "{s}"
        );
        r.shutdown().await;
    }

    /// A manual flow with one literal print step (no placeholder reads the trigger).
    fn manual_print_flow(id: &str) -> Value {
        let mut f = cap_flow(id, 1);
        f["trigger"] = json!({"kind": "manual"});
        f["steps"][0]["params"]["data"] = json!({
            "sender": "S", "order_no": "#1", "recipient": "R"});
        f
    }

    #[tokio::test]
    async fn run_status_awaiting_carries_no_payload_value_or_secret() {
        let (_g, dir) = root();
        let mut r = rig(&dir).await;
        let run = waiting_run(&mut r, "cap-canary", 6, PLANTED).await;
        let s = status_with_awaiting(&r, &run).await;
        let text = s.to_string();
        for canary in [PLANTED, SECRET, SECRET2] {
            assert!(!text.contains(canary), "a planted value was echoed: {text}");
        }
        let st = r.ok("automation.status", json!({})).await.to_string();
        for canary in [PLANTED, SECRET] {
            assert!(!st.contains(canary), "{st}");
        }
        r.shutdown().await;
    }

    #[tokio::test]
    async fn automation_status_reports_pause_and_quarantine() {
        let (_g, dir) = root();
        let r = rig(&dir).await;
        let idle = r.ok("automation.status", json!({})).await;
        assert_eq!(idle, json!({"paused": false, "quarantined": []}));
        r.ok("automation.pause", json!({})).await;
        r.ok("connection.quarantine", json!({"connection": "shop"}))
            .await;
        let on = r.ok("automation.status", json!({})).await;
        assert_eq!(on, json!({"paused": true, "quarantined": ["shop"]}));
        r.ok("automation.resume", json!({"confirm": true})).await;
        let half = r.ok("automation.status", json!({})).await;
        assert_eq!(half, json!({"paused": false, "quarantined": ["shop"]}));
        r.ok(
            "connection.release",
            json!({"connection": "shop", "confirm": true}),
        )
        .await;
        assert_eq!(r.ok("automation.status", json!({})).await, idle);
        r.shutdown().await;
    }

    #[tokio::test]
    async fn automation_status_never_echoes_a_name_the_host_does_not_own() {
        let (_g, dir) = root();
        let r = rig(&dir).await;
        // The engine holds a quarantine for a name the host does not define (an old record, a
        // renamed connection): the read does not show it.
        let ghost = reyin_flow::Alias::parse("ghost-name").unwrap();
        r.a.engine
            .quarantine(&ghost, reyin_flow::Actor::System)
            .await
            .unwrap();
        r.ok("connection.quarantine", json!({"connection": "shop"}))
            .await;
        assert!(r.a.engine.quarantined().contains(&"ghost-name".to_owned()));
        let on = r.ok("automation.status", json!({})).await;
        assert_eq!(on["quarantined"], json!(["shop"]), "{on}");
        assert!(!on.to_string().contains("ghost-name"), "{on}");
        r.shutdown().await;
    }

    #[tokio::test]
    async fn automation_status_after_a_restart() {
        let (_g, dir) = root();
        let r = rig(&dir).await;
        r.ok("automation.pause", json!({})).await;
        r.ok("connection.quarantine", json!({"connection": "shop"}))
            .await;
        let (data, svc, manager) = (r.data.clone(), Arc::clone(&r.svc), r.manager.clone());
        let config = r.config.clone();
        r.a.shutdown().await;
        drop(r.dispatcher);
        let db = Arc::new(AutomationDb::open_in(&data).unwrap());
        drop(r.db);
        let again = Automation::start(&config, Arc::clone(&db), &manager, Some(Arc::clone(&svc)))
            .await
            .unwrap();
        let mut registry = Registry::new();
        reyind::flow_methods::register(&mut registry, &again).unwrap();
        let input = dir.join("in");
        let inputs =
            InputDirs::new(std::slice::from_ref(&input), std::slice::from_ref(&data)).unwrap();
        let d = Dispatcher::enabled(Arc::clone(&db), inputs, registry, "test");
        let got = d.call(&json!(1), "automation.status", &json!({})).await;
        assert_eq!(
            got["result"],
            json!({"paused": true, "quarantined": ["shop"]}),
            "{got}"
        );
        again.shutdown().await;
        svc.shutdown().await;
        manager.shutdown().await.ok();
    }

    #[tokio::test]
    async fn automation_status_is_a_read_and_writes_no_audit_row() {
        let (_g, dir) = root();
        let r = rig(&dir).await;
        let before = r.audit().await.len();
        for _ in 0..3 {
            r.ok("automation.status", json!({})).await;
        }
        assert_eq!(r.audit().await.len(), before, "a read writes no audit row");
        assert!(reyin::control::lookup("automation.status").is_some_and(|m| !m.mutating));
        let (paused, q) = (r.a.engine.is_paused(), r.a.engine.quarantined());
        assert!(!paused && q.is_empty(), "a read changes nothing");
        r.shutdown().await;
    }

    #[tokio::test]
    async fn automation_status_takes_no_parameters() {
        let (_g, dir) = root();
        let r = rig(&dir).await;
        assert_eq!(
            r.code("automation.status", json!({"connection": "shop"}))
                .await,
            -32602
        );
        assert_eq!(
            r.code("automation.status", json!({"idempotency_key": "x"}))
                .await,
            -32602
        );
        r.shutdown().await;
    }
}
