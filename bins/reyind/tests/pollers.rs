// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The pollers, `hooks.poll_now` and the schedule runner of the daemon, over a real
//! engine, a real `automation.db`, the printer emulator and a TLS server on loopback that
//! stands in for the platform. No real network: the client trusts the test certificate through
//! the start seam (never reachable from a configuration), and a stub resolver answers loopback.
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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use hmac::{Hmac, Mac};
use reyin::Manager;
use reyin::automation::store::{AutomationDb, SqliteCursorStore};
use reyin::sim::{Emulator, SimDevice, SimProvider};
use reyin_flow::testing::ManualClock;
use reyin_flow::{BoxFuture, Clock, Timestamp};
use reyin_hooks::ConnectionId;
use reyin_hooks::client::{GuardedClient, RedirectPolicy};
use reyin_hooks::egress::{AllowEntry, Resolver};
use reyin_hooks::poll::CursorStore as _;
use reyind::api::{Dispatcher, InputDirs, Registry};
use reyind::automation::Automation;
use reyind::batch_service::{BatchService, Settings};
use reyind::config::{Config, ConnectionSection};
use reyind::pollers::Seams;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

mod common;

const PROFILE: &str = "zebra-zd421-203";
/// The connection's secret: the webhook signing secret and the platform credential (one secret
/// per connection, HK-S1). A canary: it must appear only in the request header of the poll.
const SECRET: &str = "POLL-SECRET-CANARY-0123456789-abcdefghijkl";
/// The platform API credential of a connection with its own `poll_secret`: another value than
/// the webhook secret (they differ on Shopify and WooCommerce).
const POLL_SECRET: &str = "API-TOKEN-CANARY-9876543210-zyxwvutsrqpo";
const HOST: &str = "teststore.myshopify.com";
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

fn shipping_template() -> Value {
    let doc = reyin::templates::builtin::get("builtin:asset-tag").unwrap();
    let mut v = serde_json::to_value(&doc).unwrap();
    let text = |id: &str, y: i64, expr: &str| {
        json!({"type": "text", "id": id, "frame": {"x": 2000, "y": y, "w": 40000, "h": 5000},
               "text": expr, "sizePt": 8, "weight": 400, "align": "left", "valign": "top", "fit": "clip"})
    };
    v["elements"] = json!([
        text("order-line", 1000, "{{order_name}}"),
        text("name-line", 7000, "{{recipient}}"),
        text(
            "addr-line",
            13000,
            "{{address1}} {{city}} {{postal_code}} {{country}}"
        ),
    ]);
    let var = |key: &str, required: bool| json!({"key": key, "kind": {"type": "text", "maxLen": 80}, "label": key, "required": required});
    v["variables"] = json!([
        var("order_name", true),
        var("recipient", false),
        var("address1", false),
        var("city", false),
        var("postal_code", false),
        var("country", false),
    ]);
    v["media"]["size"]["width"] = 50_000.into();
    v
}

// ---- the platform: a TLS server on loopback ------------------------------------------------------

type Handler = Arc<dyn Fn(usize, &str) -> Vec<u8> + Send + Sync>;

struct Platform {
    port: u16,
    heads: Arc<Mutex<Vec<String>>>,
    count: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Platform {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Platform {
    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn head(&self, i: usize) -> String {
        self.heads.lock().unwrap()[i].clone()
    }

    /// The request target of request `i`, with `%3A` decoded.
    fn target(&self, i: usize) -> String {
        self.head(i)
            .split_whitespace()
            .nth(1)
            .unwrap()
            .replace("%3A", ":")
            .replace("%3a", ":")
    }
}

fn reply(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (n, v) in headers {
        out.push_str(&format!("{n}: {v}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut b = out.into_bytes();
    b.extend_from_slice(body);
    b
}

fn json_ok(body: &str) -> Vec<u8> {
    reply(
        "200 OK",
        &[("Content-Type", "application/json")],
        body.as_bytes(),
    )
}

async fn serve(cert: &rcgen::CertifiedKey, handler: Handler) -> Platform {
    let config = reyin_channel::tls::server_config(
        vec![cert.cert.der().clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der())),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heads = Arc::new(Mutex::new(Vec::new()));
    let count = Arc::new(AtomicUsize::new(0));
    let (h2, c2) = (heads.clone(), count.clone());
    let task = tokio::spawn(async move {
        let acceptor = TlsAcceptor::from(config);
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let (acceptor, handler, heads, count) =
                (acceptor.clone(), handler.clone(), h2.clone(), c2.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = tls.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let index = {
                    let mut h = heads.lock().unwrap();
                    h.push(head.clone());
                    h.len() - 1
                };
                let out = handler(index, &head);
                count.fetch_add(1, Ordering::SeqCst);
                let _ = tls.write_all(&out).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    Platform {
        port,
        heads,
        count,
        task,
    }
}

/// Every host name resolves to loopback (the egress guard still vets the address against the
/// connection's local exception, which only the test seam adds).
struct Stub;
impl Resolver for Stub {
    fn resolve<'a>(&'a self, _host: &'a str) -> BoxFuture<'a, std::io::Result<Vec<IpAddr>>> {
        Box::pin(async { Ok(vec!["127.0.0.1".parse().unwrap()]) })
    }
}

fn order_json() -> String {
    let v: Value = serde_json::from_str(ORDER).unwrap();
    serde_json::to_string(&v["payload"]).unwrap()
}

/// RFC 3339 UTC text of Unix seconds (civil-from-days, no time crate).
fn rfc3339(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn now_secs() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// The fixture order, updated at `secs`.
fn order_at(secs: i64) -> String {
    let mut v: Value = serde_json::from_str(&order_json()).unwrap();
    v["updated_at"] = rfc3339(secs).into();
    v.to_string()
}

fn orders_list(orders: &[String]) -> String {
    format!(r#"{{"orders":[{}]}}"#, orders.join(","))
}

/// A platform that checks the credential header and lists `body`.
fn lists(body: String) -> Handler {
    lists_with(SECRET, body)
}

/// A platform that accepts only `token` in the credential header.
fn lists_with(token: &'static str, body: String) -> Handler {
    Arc::new(move |_, head: &str| {
        let ok = head.to_ascii_lowercase().contains(&format!(
            "x-shopify-access-token: {}",
            token.to_ascii_lowercase()
        ));
        if ok {
            json_ok(&body)
        } else {
            reply("401 Unauthorized", &[], b"")
        }
    })
}

// ---- the rig ---------------------------------------------------------------------------------------

struct Opts {
    /// The connection polls (`shop` and `api_version` are set).
    poll: bool,
    /// The secret file exists.
    secret: bool,
    /// The connection sets `poll_secret` (its own platform credential).
    poll_secret: bool,
    /// The `poll_secret` file exists.
    poll_secret_file: bool,
    min_interval_secs: u64,
    handler: Handler,
    schedule_clock: Option<Arc<dyn Clock>>,
}

impl Opts {
    fn polling(handler: Handler) -> Self {
        Self {
            poll: true,
            secret: true,
            poll_secret: false,
            poll_secret_file: true,
            min_interval_secs: 5,
            handler,
            schedule_clock: None,
        }
    }
}

struct Rig {
    dispatcher: Dispatcher,
    a: Arc<Automation>,
    svc: Arc<BatchService>,
    manager: Manager,
    db: Arc<AutomationDb>,
    platform: Platform,
    cert: rcgen::CertifiedKey,
    data: PathBuf,
    config: Config,
    counter: u64,
}

fn seams(cert: &rcgen::CertifiedKey, port: u16, clock: Option<Arc<dyn Clock>>) -> Seams {
    let der = cert.cert.der().clone();
    let mut s = Seams::default();
    s.port = Some(port);
    s.schedule_clock = clock;
    s.client = Some(Box::new(move |mut policy, c| {
        // What the daemon builds, before this test adds its loopback exception: one connection
        // with exactly one allow entry (the host), no local exception, redirects off, and no
        // global allow list.
        assert!(policy.global_allow.is_empty(), "no global allow list");
        assert_eq!(policy.connections.len(), 1);
        let built = &policy.connections[0];
        assert_eq!(
            built.allow,
            vec![AllowEntry::host(HOST).unwrap().with_ports(&[port]).unwrap()]
        );
        assert!(built.local_exceptions.is_empty(), "no local exception");
        assert_eq!(built.redirects, RedirectPolicy::Off);
        for conn in &mut policy.connections {
            conn.local_exceptions = vec!["127.0.0.0/16".parse().unwrap()];
        }
        GuardedClient::with_test_roots(policy, c, Arc::new(Stub), vec![der]).map_err(Box::new)
    }));
    s
}

async fn rig(root: &Path, opts: Opts) -> Rig {
    let data = root.join("data");
    mkdir(&data);
    let secrets = data.join("secrets");
    mkdir(&secrets);
    if opts.secret {
        let f = secrets.join("shop-secret");
        std::fs::write(&f, format!("{SECRET}\n")).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    if opts.poll_secret && opts.poll_secret_file {
        let f = secrets.join("shop-poll-secret");
        std::fs::write(&f, format!("{POLL_SECRET}\n")).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let cert = rcgen::generate_simple_self_signed(vec![HOST.to_owned(), "evil.example".to_owned()])
        .unwrap();
    let platform = serve(&cert, opts.handler.clone()).await;

    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, PROFILE, "flow");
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

    let mut config = Config::default();
    config.data_dir = data.clone();
    config.automation.enabled = true;
    config.automation.hooks.listen = "127.0.0.1:0".into();
    config.automation.egress.poll_now_min_interval_secs = opts.min_interval_secs;
    config
        .automation
        .printers
        .insert("label-printer".into(), info.id.0.clone());
    let tpl_dir = root.join("tpl");
    mkdir(&tpl_dir);
    let path = tpl_dir.join("shipping-label.json");
    std::fs::write(&path, serde_json::to_vec(&shipping_template()).unwrap()).unwrap();
    config
        .automation
        .templates
        .insert("shipping-label".into(), format!("file:{}", path.display()));
    let mut c = ConnectionSection::default();
    c.name = "shop".into();
    c.preset = "shopify".into();
    c.secret = "file:shop-secret".into();
    if opts.poll {
        c.shop = Some("teststore".into());
        c.api_version = Some("2024-10".into());
        if opts.poll_secret {
            c.poll_secret = Some("file:shop-poll-secret".into());
        }
    }
    config.automation.connections.push(c);

    let svc = BatchService::start(
        manager.clone(),
        Settings {
            config: reyin_batch::BatchConfig::default(),
            data_dir: data.clone(),
            tick: Duration::from_millis(50),
        },
    )
    .await
    .unwrap();
    let db = Arc::new(AutomationDb::open_in(&data).unwrap());
    let a = Automation::start_with(
        &config,
        Arc::clone(&db),
        &manager,
        Some(Arc::clone(&svc)),
        seams(&cert, platform.port, opts.schedule_clock),
    )
    .await
    .unwrap();
    let mut registry = Registry::new();
    reyind::batch_methods::register(&mut registry, Arc::clone(&svc)).unwrap();
    reyind::flow_methods::register(&mut registry, &a).unwrap();
    reyind::hooks_methods::register(&mut registry, &a).unwrap();
    let input = root.join("in");
    mkdir(&input);
    let inputs = InputDirs::new(std::slice::from_ref(&input), std::slice::from_ref(&data)).unwrap();
    let dispatcher = Dispatcher::enabled(Arc::clone(&db), inputs, registry, "test");
    Rig {
        dispatcher,
        a,
        svc,
        manager,
        db,
        platform,
        cert,
        data,
        config,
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
        format!("poll-key-{:016}", self.counter)
    }

    async fn shutdown(self) {
        self.a.shutdown().await;
        self.svc.shutdown().await;
        self.manager.shutdown().await.ok();
    }

    /// Imports `flow` and approves what the import showed: the flow is stored, disabled.
    async fn import_with(&mut self, flow: &Value, bindings: Value) {
        let key = self.key();
        let imported = self
            .ok(
                "flow.import",
                json!({"flow": {"inline": flow.to_string()},
                       "bindings": bindings,
                       "idempotency_key": key}),
            )
            .await;
        let done = common::approve_import(
            &self.dispatcher,
            &imported,
            &bindings,
            &common::approval_key(&key),
        )
        .await;
        assert!(done.get("error").is_none(), "approve: {done}");
    }

    async fn import(&mut self, flow: &Value) {
        self.import_with(
            flow,
            json!({"connections": {"shop": "shop"},
                   "printers": {"label-printer": "label-printer"},
                   "templates": {"shipping-label": "shipping-label"}}),
        )
        .await;
    }

    /// A flow that needs no connection, printer or template.
    async fn import_plain(&mut self, flow: &Value) {
        self.import_with(flow, json!({})).await;
    }

    async fn enable(&mut self, flow: &str) {
        let key = self.key();
        self.ok(
            "flow.set_enabled",
            json!({"flow_id": flow, "enabled": true, "idempotency_key": key}),
        )
        .await;
    }

    async fn disable(&mut self, flow: &str) {
        let key = self.key();
        self.ok(
            "flow.set_enabled",
            json!({"flow_id": flow, "enabled": false, "idempotency_key": key}),
        )
        .await;
    }

    async fn history(&self, flow: &str) -> Vec<Value> {
        self.ok("flow.history", json!({"flow_id": flow})).await["runs"]
            .as_array()
            .unwrap()
            .clone()
    }

    async fn settled(&self, flow: &str, n: usize) -> Vec<Value> {
        for _ in 0..300 {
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

    async fn drained(&self) {
        use reyin_hooks::inbound::DeliveryStore as _;
        for _ in 0..200 {
            if self.a.deliveries.pending(10).await.unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the hand-off left a delivery pending");
    }

    async fn polling(&self) -> Vec<Value> {
        self.ok("hooks.status", json!({})).await["connections"][0]["polling"]
            .as_array()
            .unwrap()
            .clone()
    }

    async fn batches(&self) -> usize {
        self.ok("batch.list", json!({})).await["batches"]
            .as_array()
            .unwrap()
            .len()
    }

    async fn webhook(&self, id: &str, body: &str) -> u16 {
        let addr = self.a.hooks_addr().expect("listener");
        status_of(&send(addr, &shopify_request(body, id)).await)
    }
}

async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..750 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn example() -> Value {
    serde_json::from_str(EXAMPLE).unwrap()
}

fn poll_flow(id: &str, every: u32, resource: &str) -> Value {
    let mut f = example();
    f["id"] = id.into();
    f["trigger"] = json!({"kind": "poll", "connection": "shop", "resource": resource,
        "every_secs": every, "business_key": "trigger.payload.id",
        "version_key": "trigger.payload.updated_at"});
    f
}

fn schedule_flow(id: &str, every: u32) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Tick", "revision": 1,
        "trigger": {"kind": "schedule", "every_secs": every},
        "steps": [{"id": "s1", "kind": "set_variable", "params": {"name": "x", "value": "1"}}]
    })
}

fn sign(body: &[u8]) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(SECRET.as_bytes()).unwrap();
    m.update(body);
    base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
}

fn shopify_request(body: &str, id: &str) -> Vec<u8> {
    let s = sign(body.as_bytes());
    let mut out = format!(
        "POST /hooks/shop HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         X-Shopify-Hmac-Sha256: {s}\r\nX-Shopify-Webhook-Id: {id}\r\nX-Shopify-Topic: orders/paid\r\n\
         Content-Length: {}\r\n\r\n",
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

const EXAMPLE_ID: &str = "example-shopify-paid-label";

// ---- enabling: a poll flow needs a poll source -------------------------------------------------------

#[tokio::test]
async fn poll_and_schedule_flows_enable_only_with_a_running_source() {
    // No connection polls: a poll flow imports (disabled) but cannot be enabled; the answer
    // says why. A schedule flow always has a runner.
    let (_g, dir) = root();
    let mut off = rig(
        &dir,
        Opts {
            poll: false,
            ..Opts::polling(lists(orders_list(&[])))
        },
    )
    .await;
    let flow = poll_flow("polled", 60, "orders");
    let v = off
        .ok(
            "flow.validate",
            json!({"flow": {"inline": flow.to_string()}}),
        )
        .await;
    assert_eq!(v["runnable"], false, "{v}");
    off.import(&flow).await;
    let k = off.key();
    let resp = off
        .call(
            "flow.set_enabled",
            json!({"flow_id": "polled", "enabled": true, "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32050, "{resp}");
    assert_eq!(
        resp["error"]["data"]["issues"][0]["code"],
        "poll_source_not_configured"
    );
    off.import_plain(&schedule_flow("ticks", 60)).await;
    off.enable("ticks").await;
    eventually("the schedule runner", || off.a.pollers.counts().1 == 1).await;
    assert_eq!(
        off.platform.count(),
        0,
        "a connection without a host never polls"
    );
    off.shutdown().await;

    // A polling connection: the poll flow enables and a poller runs; another resource is refused.
    let (_g, dir) = root();
    let mut on = rig(&dir, Opts::polling(lists(orders_list(&[])))).await;
    on.import(&poll_flow("polled", 60, "orders")).await;
    on.enable("polled").await;
    eventually("the poller runs", || on.platform.count() >= 1).await;
    let rows = on.polling().await;
    assert_eq!(rows[0]["role"], "poll", "{rows:?}");
    on.import(&poll_flow("other", 60, "products")).await;
    let k = on.key();
    let resp = on
        .call(
            "flow.set_enabled",
            json!({"flow_id": "other", "enabled": true, "idempotency_key": k}),
        )
        .await;
    assert_eq!(
        resp["error"]["data"]["issues"][0]["code"], "poll_resource_not_supported",
        "{resp}"
    );
    // A step that names a connection with no outbound destination is still refused (positive
    // control: this one passed).
    let mut notify = schedule_flow("with-notify", 60);
    notify["steps"] = json!([{"id": "s1", "kind": "http_request",
        "params": {"connection": "nowhere", "method": "GET", "path": "/"}}]);
    let k = on.key();
    let resp = on
        .call(
            "flow.import",
            json!({"flow": {"inline": notify.to_string()}, "bindings": {}, "idempotency_key": k}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32050, "{resp}");
    on.shutdown().await;
}

// ---- one order, two ways ----------------------------------------------------------------------------------

#[tokio::test]
async fn poll_item_prints_once_with_webhook_duplicate() {
    // The shipped example is a webhook flow with a reconcile poll: the polled order arrives
    // first, the signed delivery of the same order (same business key and version) after it.
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(lists(orders_list(&[order_json()])))).await;
    r.import(&example()).await;
    r.enable(EXAMPLE_ID).await;
    let runs = r.settled(EXAMPLE_ID, 1).await;
    assert_eq!(runs[0]["state"], "succeeded", "{runs:?}");
    assert_eq!(r.batches().await, 1);
    assert_eq!(r.webhook("w-1", &order_json()).await, 200);
    r.drained().await;
    // The same order by webhook is a duplicate: no second run, no second batch.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.history(EXAMPLE_ID).await.len(), 1);
    assert_eq!(r.batches().await, 1, "one order, one print");
    r.shutdown().await;
}

#[tokio::test]
async fn newer_webhook_after_the_poll_is_a_second_run_and_an_older_one_is_not() {
    // The engine reads the RFC 3339 `updated_at` as the version for the poll item and
    // for the webhook alike. The polled order has `2023-11-14T22:13:20Z`; the same order
    // updated one second later is a real update (a second run), and an older update (a new body,
    // so only the version can stop it) is not.
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(lists(orders_list(&[order_json()])))).await;
    r.import(&example()).await;
    r.enable(EXAMPLE_ID).await;
    r.settled(EXAMPLE_ID, 1).await;
    let at = |ts: &str| {
        let mut v: Value = serde_json::from_str(&order_json()).unwrap();
        v["updated_at"] = ts.into();
        v.to_string()
    };
    assert_eq!(r.webhook("w-older", &at("2023-11-14T22:13:19Z")).await, 200);
    r.drained().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        r.history(EXAMPLE_ID).await.len(),
        1,
        "an older update is stale"
    );
    assert_eq!(r.webhook("w-newer", &at("2023-11-14T22:13:21Z")).await, 200);
    let runs = r.settled(EXAMPLE_ID, 2).await;
    assert_eq!(runs.len(), 2, "{runs:?}");
    r.shutdown().await;
}

#[tokio::test]
async fn webhook_first_then_poll_item_prints_once() {
    let served = Arc::new(AtomicBool::new(false));
    let s2 = Arc::clone(&served);
    let body = orders_list(&[order_json()]);
    let handler: Handler = Arc::new(move |_, _| {
        if s2.load(Ordering::SeqCst) {
            json_ok(&body)
        } else {
            json_ok(&orders_list(&[]))
        }
    });
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(handler)).await;
    r.import(&example()).await;
    r.enable(EXAMPLE_ID).await;
    eventually("the first poll", || r.platform.count() >= 1).await;
    assert_eq!(r.webhook("w-1", &order_json()).await, 200);
    let runs = r.settled(EXAMPLE_ID, 1).await;
    assert_eq!(runs[0]["state"], "succeeded");
    // Now the platform lists the order: the poll item is the duplicate.
    served.store(true, Ordering::SeqCst);
    let k = r.key();
    let n = r.platform.count();
    r.ok(
        "hooks.poll_now",
        json!({"connection": "shop", "topic": "orders/paid", "idempotency_key": k}),
    )
    .await;
    eventually("the second poll", || r.platform.count() > n).await;
    r.drained().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.history(EXAMPLE_ID).await.len(), 1);
    assert_eq!(r.batches().await, 1, "one order, one print");
    r.shutdown().await;
}

// ---- the cursor ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn poll_cursor_commits_only_after_accept_and_survives_restart() {
    // The platform fails the first request: the run fails and nothing is committed; the retry
    // after the backoff lists the order, accepts it and commits.
    // Newer than the start cursor (now) and inside the clock skew the poller allows.
    let stamp = now_secs() + 30;
    let fail_first: Handler = {
        let ok = lists(orders_list(&[order_at(stamp)]));
        Arc::new(move |i, head: &str| {
            if i == 0 {
                reply("500 Internal Server Error", &[], b"")
            } else {
                ok(i, head)
            }
        })
    };
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(fail_first)).await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the first request", || r.platform.count() >= 1).await;
    let store = SqliteCursorStore::new(Arc::clone(&r.db));
    let (conn, name) = (
        ConnectionId::parse("shop").unwrap(),
        reyind::pollers::poll_trigger_name("orders").unwrap(),
    );
    assert!(
        store.load(&conn, &name).await.unwrap().is_none(),
        "a failed run commits nothing"
    );
    eventually("the retry commits", || {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(store.load(&conn, &name))
        })
        .unwrap()
        .is_some()
    })
    .await;
    let c = store.load(&conn, &name).await.unwrap().unwrap();
    assert_eq!(c.as_str(), rfc3339(stamp));
    // The first request asked from about now (the first run starts now, less the overlap).
    let first = r.platform.target(0);
    assert!(first.contains("updated_at_min=20"), "{first}");
    assert!(!first.contains("updated_at_min=2023"), "{first}");

    // A restart resumes at the stored cursor, not at the clock: from the order's time less
    // the overlap of five minutes.
    let before = r.platform.count();
    r.a.shutdown().await;
    let again = Automation::start_with(
        &r.config,
        Arc::clone(&r.db),
        &r.manager,
        Some(Arc::clone(&r.svc)),
        seams(&r.cert, r.platform.port, None),
    )
    .await
    .unwrap();
    eventually("the poll after the restart", || r.platform.count() > before).await;
    let resumed = r.platform.target(before);
    assert!(
        resumed.contains(&format!("updated_at_min={}", rfc3339(stamp - 300))),
        "{resumed}"
    );
    again.shutdown().await;
    r.svc.shutdown().await;
    r.manager.shutdown().await.ok();
}

// ---- the host ----------------------------------------------------------------------------------------------

#[tokio::test]
async fn poll_uses_only_preset_host() {
    // The same server also answers to another name (its certificate names both), so a hop to
    // that name would connect and be recorded. The platform answers the first request with a
    // redirect to the other name and the next with a `Link` header that names it: no request
    // ever carries the other name, because the client refuses before a socket opens.
    let (_g, dir) = root();
    let port = Arc::new(std::sync::atomic::AtomicU16::new(0));
    let p2 = Arc::clone(&port);
    let body = orders_list(&[order_json()]);
    let handler: Handler = Arc::new(move |i, _| {
        let op = p2.load(Ordering::SeqCst);
        match i {
            0 => reply(
                "302 Found",
                &[("Location", &format!("https://evil.example:{op}/steal"))],
                b"",
            ),
            1 => reply(
                "200 OK",
                &[
                    ("Content-Type", "application/json"),
                    (
                        "Link",
                        &format!("<https://evil.example:{op}/next>; rel=\"next\""),
                    ),
                ],
                body.as_bytes(),
            ),
            _ => reply("500 Internal Server Error", &[], b""),
        }
    });
    let mut r = rig(&dir, Opts::polling(handler)).await;
    port.store(r.platform.port, Ordering::SeqCst);
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    // Positive control: the daemon did poll its own host (and was refused or failed).
    eventually("two requests to the preset host", || {
        r.platform.count() >= 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    for i in 0..r.platform.count() {
        let head = r.platform.head(i).to_ascii_lowercase();
        assert!(
            !head.contains("evil.example"),
            "a request reached another host: {head}"
        );
    }
    let rows = r.polling().await;
    assert_ne!(rows[0]["consecutive_failures"], 0, "{rows:?}");
    r.shutdown().await;
}

#[tokio::test]
async fn proxy_variables_are_ignored() {
    // Proxy variables point at a recording listener; the client has no proxy member, so the
    // poll goes straight to its host and the listener sees nothing.
    let rec = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rec_port = rec.local_addr().unwrap().port();
    let seen = Arc::new(AtomicUsize::new(0));
    let s2 = Arc::clone(&seen);
    let task = tokio::spawn(async move {
        while rec.accept().await.is_ok() {
            s2.fetch_add(1, Ordering::SeqCst);
        }
    });
    for var in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        // SAFETY: a test process; nothing reads these variables here (the point of the test is
        // that the client does not).
        unsafe { std::env::set_var(var, format!("http://127.0.0.1:{rec_port}")) };
    }
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(lists(orders_list(&[])))).await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the poll", || r.platform.count() >= 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(seen.load(Ordering::SeqCst), 0, "a proxy was contacted");
    for var in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        // SAFETY: as above.
        unsafe { std::env::remove_var(var) };
    }
    task.abort();
    r.shutdown().await;
}

// ---- the secret ----------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn poll_does_not_start_without_secret() {
    let (_g, dir) = root();
    let mut r = rig(
        &dir,
        Opts {
            secret: false,
            ..Opts::polling(lists(orders_list(&[])))
        },
    )
    .await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    // No secret: nothing connects, the status says why and poll_now is unavailable.
    eventually("the status names the reason", || {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(r.polling()))
            .first()
            .is_some_and(|p| p["reason"] == "secret_missing")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.platform.count(), 0, "no request without a secret");
    assert_eq!(
        r.code(
            "hooks.poll_now",
            json!({"connection": "shop", "topic": "orders"})
        )
        .await,
        -32070
    );
    // Positive control: with the secret in place the poller starts by itself.
    let f = r.data.join("secrets").join("shop-secret");
    std::fs::write(&f, format!("{SECRET}\n")).unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    eventually("the poller starts", || r.platform.count() >= 1).await;
    r.shutdown().await;
}

fn scan(dir: &Path, needle: &[u8], skip: &Path, hits: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.starts_with(skip) {
            continue;
        }
        if p.is_dir() {
            scan(&p, needle, skip, hits);
        } else if let Ok(bytes) = std::fs::read(&p)
            && bytes.windows(needle.len()).any(|w| w == needle)
        {
            hits.push(p);
        }
    }
}

#[tokio::test]
async fn poll_credentials_never_in_status_audit_or_files() {
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(lists(orders_list(&[order_json()])))).await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the poll", || r.platform.count() >= 1).await;
    // Positive control: the credential reached the platform, in the preset's header only.
    let head = r.platform.head(0).to_ascii_lowercase();
    assert!(head.contains(&format!(
        "x-shopify-access-token: {}",
        SECRET.to_ascii_lowercase()
    )));
    assert!(!r.platform.target(0).contains(SECRET), "never in the URL");
    let st = r.ok("hooks.status", json!({})).await;
    assert_eq!(
        st["connections"][0]["credential"], "shared",
        "no poll_secret: the shared secret"
    );
    r.settled("polled", 1).await;
    let key = r.key();
    r.ok(
        "hooks.poll_now",
        json!({"connection": "shop", "topic": "orders", "idempotency_key": key}),
    )
    .await;
    let mut seen = vec![
        r.ok("hooks.status", json!({})).await.to_string(),
        r.ok("connection.get", json!({"connection": "shop"}))
            .await
            .to_string(),
        r.a.status_json().to_string(),
        format!("{:?}", r.a),
        format!("{:?}", r.config),
    ];
    for row in r.db.audit_list(0, 1000).unwrap() {
        seen.push(format!("{} {} {}", row.method, row.target, row.result));
    }
    for s in &seen {
        assert!(
            !s.contains(SECRET),
            "a secret value reached a reply, status or audit row"
        );
        assert!(!s.contains("myshopify.com"), "a host reached a status: {s}");
    }
    let mut hits = Vec::new();
    scan(
        &r.data,
        SECRET.as_bytes(),
        &r.data.join("secrets"),
        &mut hits,
    );
    assert!(hits.is_empty(), "the secret reached a file: {hits:?}");
    r.shutdown().await;
}

// ---- poll_now ---------------------------------------------------------------------------------------------------

#[tokio::test]
async fn poll_now_is_deduped_rate_limited_and_coalesced() {
    // Every request fails, so the poller is in its backoff after the first run and a request
    // waits there: the calls below land inside that wait.
    let handler: Handler = Arc::new(|_, _| reply("500 Internal Server Error", &[], b""));
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(handler)).await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the first run fails", || r.platform.count() >= 1).await;
    let before = r.effects();
    let k1 = r.key();
    let p = json!({"connection": "shop", "topic": "orders", "idempotency_key": k1});
    let first = r.ok("hooks.poll_now", p.clone()).await;
    assert_eq!(first["started"], true);
    let id = first["poll_id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("poll_"));
    // The same key again is the same answer and no second effect (deduped).
    let replay = r.ok("hooks.poll_now", p).await;
    assert_eq!(replay["poll_id"], id.as_str());
    assert_eq!(replay["idempotent_replay"], true);
    assert_eq!(r.effects(), before + 1, "the key ran its effect once");
    // A crash forgets the dispatcher's keys; the retry meets the daemon's own ledger and the
    // effect still does not run again.
    r.db.transaction(|tx| {
        tx.sqlite().execute_batch("DELETE FROM api_idempotency")?;
        Ok(())
    })
    .unwrap();
    let after_crash = r
        .ok(
            "hooks.poll_now",
            json!({"connection": "shop", "topic": "orders", "idempotency_key": k1}),
        )
        .await;
    assert_eq!(after_crash["poll_id"], id.as_str());
    assert_eq!(
        r.effects(),
        before + 1,
        "the ledger replayed the first answer"
    );
    // A new key while the run is still waiting joins it (coalesced: one run, one id).
    let k2 = r.key();
    let joined = r
        .ok(
            "hooks.poll_now",
            json!({"connection": "shop", "topic": "orders", "idempotency_key": k2}),
        )
        .await;
    assert_eq!(
        joined["poll_id"],
        id.as_str(),
        "coalesced into the waiting run"
    );
    // The run starts (the backoff ends); a fresh request inside the connection's minimum
    // interval is refused with the retry hint.
    let n = r.platform.count();
    eventually("the requested run", || r.platform.count() > n).await;
    let k3 = r.key();
    let refused = r
        .call(
            "hooks.poll_now",
            json!({"connection": "shop", "topic": "orders", "idempotency_key": k3}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32051, "{refused}");
    // Unknown names are not found.
    assert_eq!(
        r.code(
            "hooks.poll_now",
            json!({"connection": "nope", "topic": "orders"})
        )
        .await,
        -32010
    );
    assert_eq!(
        r.code(
            "hooks.poll_now",
            json!({"connection": "shop", "topic": "other"})
        )
        .await,
        -32010
    );
    r.shutdown().await;
}

impl Rig {
    fn effects(&self) -> usize {
        self.a.effects.load(Ordering::SeqCst)
    }
}

// ---- the engine's switches --------------------------------------------------------------------------------------

#[tokio::test]
async fn pollers_stop_with_the_kill_switch_and_the_quarantine() {
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(lists(orders_list(&[])))).await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the poll", || r.platform.count() >= 1).await;
    assert_eq!(r.a.pollers.counts().0, 1);

    // The kill switch stops the poller at once and poll_now is unavailable.
    let k = r.key();
    r.ok("automation.pause", json!({"idempotency_key": k}))
        .await;
    assert_eq!(r.a.pollers.counts().0, 0, "paused: no poller runs");
    assert_eq!(
        r.code(
            "hooks.poll_now",
            json!({"connection": "shop", "topic": "orders"})
        )
        .await,
        -32070
    );
    let rows = r.polling().await;
    assert_eq!(rows[0]["reason"], "engine_paused", "{rows:?}");
    let k = r.key();
    r.ok(
        "automation.resume",
        json!({"confirm": true, "idempotency_key": k}),
    )
    .await;
    assert_eq!(r.a.pollers.counts().0, 1, "resumed: the poller runs again");

    // A quarantine of the connection does the same, and the release starts it again.
    let k = r.key();
    r.ok(
        "connection.quarantine",
        json!({"connection": "shop", "idempotency_key": k}),
    )
    .await;
    assert_eq!(r.a.pollers.counts().0, 0);
    let rows = r.polling().await;
    assert_eq!(rows[0]["reason"], "quarantined", "{rows:?}");
    let k = r.key();
    r.ok(
        "connection.release",
        json!({"connection": "shop", "confirm": true, "idempotency_key": k}),
    )
    .await;
    assert_eq!(r.a.pollers.counts().0, 1);

    // Disabling the flow stops it too.
    r.disable("polled").await;
    eventually("the poller stops with its flow", || {
        r.a.pollers.counts().0 == 0
    })
    .await;
    r.shutdown().await;
}

// ---- the schedule ----------------------------------------------------------------------------------------------

#[tokio::test]
async fn schedule_flow_fires_on_the_grid_and_stops_with_the_flow() {
    // 2023-11-14T22:14:00Z is on the 60 s grid.
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_699_999_980_000)));
    let (_g, dir) = root();
    let mut r = rig(
        &dir,
        Opts {
            schedule_clock: Some(Arc::clone(&clock) as Arc<dyn Clock>),
            ..Opts::polling(lists(orders_list(&[])))
        },
    )
    .await;
    r.import_plain(&schedule_flow("ticks", 60)).await;
    r.enable("ticks").await;
    eventually("the schedule runner", || r.a.pollers.counts().1 == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        r.history("ticks").await.is_empty(),
        "nothing before the first instant"
    );
    // Past the next grid instant: one tick, one run.
    for _ in 0..20 {
        clock.advance(Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let runs = r.settled("ticks", 1).await;
    assert_eq!(runs[0]["state"], "succeeded", "{runs:?}");
    r.disable("ticks").await;
    eventually("the runner stops with its flow", || {
        r.a.pollers.counts().1 == 0
    })
    .await;
    r.shutdown().await;
}

// ---- the configuration -------------------------------------------------------------------------------------------

fn section(f: impl FnOnce(&mut ConnectionSection)) -> reyind::config::AutomationSection {
    let mut s = reyind::config::AutomationSection::default();
    let mut c = ConnectionSection::default();
    c.name = "shop".into();
    c.preset = "shopify".into();
    c.secret = "file:shop-secret".into();
    f(&mut c);
    s.connections.push(c);
    s
}

#[test]
fn polling_keys_and_egress_limits_fail_closed() {
    let check = |f: fn(&mut ConnectionSection)| reyind::automation::validate_config(&section(f));
    // No shop and no host: a webhook-only connection (the shipped behaviour).
    assert!(check(|_| {}).is_ok());
    // A good polling connection.
    assert!(
        check(|c| {
            c.shop = Some("teststore".into());
            c.api_version = Some("2024-10".into());
        })
        .is_ok()
    );
    // Every wrong value is refused at the start, with a sentence that does not echo it.
    let bad: [fn(&mut ConnectionSection); 7] = [
        |c| c.shop = Some("Test.Store".into()),
        |c| {
            c.shop = Some("a".into());
            c.host = Some("shop.example.com".into());
        },
        |c| c.host = Some("shop.example.com".into()),
        |c| c.shop = Some("teststore".into()),
        |c| {
            c.shop = Some("teststore".into());
            c.api_version = Some("../x".into());
        },
        |c| {
            c.shop = Some("teststore".into());
            c.api_version = Some("2024-10".into());
            c.api_user = Some("ck".into());
        },
        |c| c.api_version = Some("2024-10".into()),
    ];
    for (i, f) in bad.iter().enumerate() {
        let e = reyind::automation::validate_config(&section(*f)).unwrap_err();
        assert!(!e.contains("Test.Store") && !e.contains("../x"), "{i}: {e}");
    }
    // WooCommerce: the owner's own host, Basic credential with a user, no api version.
    let woo = |f: fn(&mut ConnectionSection)| {
        reyind::automation::validate_config(&section(|c| {
            c.preset = "woocommerce".into();
            f(c);
        }))
    };
    assert!(
        woo(|c| {
            c.host = Some("store.example.com".into());
            c.api_user = Some("ck_user".into());
        })
        .is_ok()
    );
    assert!(
        woo(|c| c.host = Some("store.example.com".into())).is_err(),
        "needs api_user"
    );
    for bad_host in [
        "127.0.0.1",
        "10.0.0.1.2",
        "localhost",
        "x",
        "*.example.com",
        "Store.Example.com",
        "a..b",
    ] {
        let mut s = section(|c| {
            c.preset = "woocommerce".into();
            c.api_user = Some("u".into());
        });
        s.connections[0].host = Some(bad_host.to_owned());
        assert!(
            reyind::automation::validate_config(&s).is_err(),
            "{bad_host}"
        );
    }
    // The platform credential has its own locator: it must parse and differ from every other.
    let mut s = section(|c| {
        c.shop = Some("teststore".into());
        c.api_version = Some("2024-10".into());
        c.poll_secret = Some("file:shop-poll-secret".into());
    });
    assert!(reyind::automation::validate_config(&s).is_ok());
    assert_eq!(
        reyind::automation::env_secret_names(&s),
        Vec::<String>::new()
    );
    s.connections[0].poll_secret = Some("env:SHOP_API".into());
    assert_eq!(
        reyind::automation::env_secret_names(&s),
        vec!["SHOP_API".to_owned()]
    );
    s.connections[0].poll_secret = Some("nonsense".into());
    assert!(reyind::automation::validate_config(&s).is_err());
    s.connections[0].poll_secret = Some("file:shop-secret".into());
    assert!(
        reyind::automation::validate_config(&s).is_err(),
        "the same locator twice"
    );
    // The limits are bounded.
    let mut s = section(|_| {});
    s.egress.total_timeout_secs = 0;
    assert!(reyind::automation::validate_config(&s).is_err());
    let mut s = section(|_| {});
    s.egress.fetch_per_minute = 121;
    assert!(reyind::automation::validate_config(&s).is_err());
    let mut s = section(|_| {});
    s.egress.host_rate = f64::NAN;
    assert!(reyind::automation::validate_config(&s).is_err());
    assert!(reyind::automation::validate_config(&section(|_| {})).is_ok());
}

// ---- restart with a pending poll row ----------------------------------------------------------------------------

/// A polled item that was still `pending` when the daemon stopped (a busy or paused hand-off
/// keeps rows pending by design) must reach its flow at the next start: the event kind comes
/// from the topics the shaper knows, so they must be bound before the first hand-off pass.
#[tokio::test(flavor = "multi_thread")]
async fn pending_poll_row_is_handed_off_after_restart() {
    use reyin_hooks::inbound::{
        AcceptContext, DeliveryFilter, DeliveryKind, DeliveryState, DeliveryStore as _,
        InboundDelivery,
    };
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(lists(orders_list(&[])))).await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the poller runs", || r.platform.count() >= 1).await;
    r.a.shutdown().await;

    // One polled order is left pending (as the poller writes it).
    let body = order_at(now_secs() + 30);
    let now = std::time::SystemTime::now();
    let digest: [u8; 32] = <sha2::Sha256 as sha2::Digest>::digest(body.as_bytes()).into();
    let mut d = InboundDelivery::pending(
        "dlv_restart0001".to_owned(),
        ConnectionId::parse("shop").unwrap(),
        reyin_hooks::Topic::parse("orders").unwrap(),
        "shop:poll:9001:restart".to_owned(),
        now,
        Some(bytes::Bytes::from(body.clone())),
        digest,
    );
    d.kind = DeliveryKind::Signed;
    let store = reyin::automation::store::SqliteDeliveryStore::new(Arc::clone(&r.db));
    store
        .accept(
            d,
            AcceptContext {
                now,
                dedupe_ttl: Duration::from_secs(3600),
                max_pending: 100,
                max_pending_per_connection: 100,
            },
        )
        .await
        .unwrap();

    let again = Automation::start_with(
        &r.config,
        Arc::clone(&r.db),
        &r.manager,
        Some(Arc::clone(&r.svc)),
        seams(&r.cert, r.platform.port, None),
    )
    .await
    .unwrap();
    let filter = DeliveryFilter::new(ConnectionId::parse("shop").unwrap());
    for _ in 0..300 {
        let rows = again.deliveries.list(&filter).await.unwrap();
        if rows.iter().all(|x| x.state != DeliveryState::Pending) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let rows = again.deliveries.list(&filter).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].state,
        DeliveryState::HandedOff,
        "a pending poll row must not be dropped as no_flow at the start"
    );
    again.shutdown().await;
    r.svc.shutdown().await;
    r.manager.shutdown().await.ok();
}

// ---- the platform credential -------------------------------------------------------------------------------------

#[tokio::test]
async fn separate_poll_secret_is_the_credential() {
    // Shopify and WooCommerce use two values: the key that signs webhooks and the API
    // credential. The connection's own `poll_secret` is sent to the platform; the webhook secret
    // never is, and each value is only where it belongs.
    let (_g, dir) = root();
    let mut r = rig(
        &dir,
        Opts {
            poll_secret: true,
            ..Opts::polling(lists_with(POLL_SECRET, orders_list(&[])))
        },
    )
    .await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the poll", || r.platform.count() >= 1).await;
    let head = r.platform.head(0).to_ascii_lowercase();
    assert!(
        head.contains(&POLL_SECRET.to_ascii_lowercase()),
        "the API credential is sent"
    );
    assert!(
        !head.contains(&SECRET.to_ascii_lowercase()),
        "the webhook secret is not"
    );
    // The webhook still verifies with its own secret.
    assert_eq!(r.webhook("w-1", &order_json()).await, 200);
    let status = r.ok("hooks.status", json!({})).await;
    assert_eq!(
        status["connections"][0]["credential"], "separate",
        "{status}"
    );
    let mut seen = vec![
        status.to_string(),
        r.a.status_json().to_string(),
        format!("{:?}", r.config),
    ];
    for row in r.db.audit_list(0, 1000).unwrap() {
        seen.push(format!("{} {} {}", row.method, row.target, row.result));
    }
    for s in &seen {
        assert!(
            !s.contains(POLL_SECRET) && !s.contains(SECRET),
            "a secret value reached a status or audit row"
        );
    }
    let mut hits = Vec::new();
    scan(
        &r.data,
        POLL_SECRET.as_bytes(),
        &r.data.join("secrets"),
        &mut hits,
    );
    scan(
        &r.data,
        SECRET.as_bytes(),
        &r.data.join("secrets"),
        &mut hits,
    );
    assert!(hits.is_empty(), "a secret reached a file: {hits:?}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn poll_secret_missing_does_not_fall_back_to_the_webhook_secret() {
    let (_g, dir) = root();
    let mut r = rig(
        &dir,
        Opts {
            poll_secret: true,
            poll_secret_file: false,
            ..Opts::polling(lists(orders_list(&[])))
        },
    )
    .await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the status names the reason", || {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(r.polling()))
            .first()
            .is_some_and(|p| p["reason"] == "secret_missing")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        r.platform.count(),
        0,
        "the webhook secret is not sent as the credential"
    );
    r.shutdown().await;
}

#[test]
fn own_secrets_answer_only_for_their_own_name() {
    // The wrapper is paired with the store of another connection on purpose: that store would
    // answer for the foreign name, so only the wrapper's own check refuses it.
    use reyin_flow::SecretRef;
    use reyin_hooks::secrets::{
        CatalogSecrets, FileSecrets, SecretSetStore as _, SecretStoreError,
    };
    let (_g, dir) = root();
    let secrets = dir.join("secrets");
    mkdir(&secrets);
    for n in ["a-file", "b-file"] {
        let f = secrets.join(n);
        std::fs::write(&f, "SOME-SECRET-VALUE-0123456789-abcdefghijklmnop\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut b = CatalogSecrets::builder();
    b.secret_from_config("a-secret", "a", "file:a-file")
        .unwrap();
    b.secret_from_config("b-secret", "b", "file:b-file")
        .unwrap();
    let cat = b
        .files(FileSecrets::open(&secrets).unwrap())
        .build()
        .unwrap();
    let (a_ref, b_ref) = (
        SecretRef::parse("a-secret").unwrap(),
        SecretRef::parse("b-secret").unwrap(),
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(async {
        // Store of `b`, wrapper named for `a`.
        let wrong = reyind::pollers::OwnSecrets::new(
            a_ref.clone(),
            cat.for_connection(ConnectionId::parse("b").unwrap()),
        );
        assert!(matches!(
            wrong.get_set(&b_ref).await,
            Err(SecretStoreError::NotFound)
        ));
        assert!(!wrong.exists(&b_ref).await.unwrap());
        // Positive control: the right pairing answers for its own name.
        let right = reyind::pollers::OwnSecrets::new(
            b_ref.clone(),
            cat.for_connection(ConnectionId::parse("b").unwrap()),
        );
        assert!(right.exists(&b_ref).await.unwrap());
        assert!(right.get_set(&b_ref).await.is_ok());
    });
}

// ---- the kill switch inside the window, and a topic both ways ------------------------------------------------------

#[tokio::test]
async fn poll_now_checks_the_engine_before_the_pollers_sync() {
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(lists(orders_list(&[])))).await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the poll", || r.platform.count() >= 1).await;
    let n = r.platform.count();
    // The engine is paused but the pollers have not looked yet (no sync): a request in that
    // window is refused, and no platform call follows.
    r.a.engine
        .pause_all(reyin_flow::Actor::System)
        .await
        .unwrap();
    assert_eq!(
        r.code(
            "hooks.poll_now",
            json!({"connection": "shop", "topic": "orders"})
        )
        .await,
        -32070
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.platform.count(), n);
    r.shutdown().await;
}

#[tokio::test]
async fn a_poll_resource_equal_to_a_webhook_topic_is_reported_not_polled() {
    // The poll flow's resource is also the topic of an enabled webhook flow of the same
    // connection: marking it `poll` would stop that webhook flow matching, so it does not poll.
    let (_g, dir) = root();
    let mut r = rig(&dir, Opts::polling(lists(orders_list(&[])))).await;
    let mut hook = example();
    hook["id"] = "same-topic".into();
    hook["trigger"]["topic"] = "orders".into();
    hook["trigger"]
        .as_object_mut()
        .unwrap()
        .remove("reconcile_secs");
    r.import(&hook).await;
    r.enable("same-topic").await;
    r.import(&poll_flow("polled", 60, "orders")).await;
    r.enable("polled").await;
    eventually("the reason is reported", || {
        r.a.pollers
            .status("shop")
            .iter()
            .any(|p| p["reason"] == "topic_collision")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(r.platform.count(), 0, "a colliding poll flow does not poll");
    r.shutdown().await;
}
