// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `notify` flow step of the daemon, over a real engine, a real `automation.db`
//! and a TLS server on loopback that stands in for the chat service. No real network: the
//! client trusts the test certificate through the start seam (never reachable from a
//! configuration), and a stub resolver answers loopback.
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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reyin::Manager;
use reyin::automation::store::AutomationDb;
use reyin::sim::{Emulator, SimDevice, SimProvider};
use reyin_flow::{BoxFuture, RunStore as _};
use reyin_hooks::client::{GuardedClient, RedirectPolicy};
use reyin_hooks::egress::{AllowEntry, Resolver};
use reyind::api::{Dispatcher, InputDirs, Registry};
use reyind::automation::Automation;
use reyind::batch_service::{BatchService, Settings};
use reyind::config::{Config, ConnectionSection, NotifyWebhookSection};
use reyind::pollers::Seams;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

mod common;

const PROFILE: &str = "zebra-zd421-203";
/// The webhook signing secret: it must never be sent to the platform.
const SECRET: &str = "WEBHOOK-SECRET-CANARY-0123456789-abcdefghijkl";
/// The platform API credential: a canary that may appear only in the request header.
const POLL_SECRET: &str = "API-TOKEN-CANARY-9876543210-zyxwvutsrqpo";
const HOST: &str = "teststore.myshopify.com";
const CHAT_HOST: &str = "hooks.chat.example";
/// The token inside the configured webhook URL: it must never be shown or sent in a message.
const CHAT_TOKEN: &str = "NOTIFYTOKEN-CANARY-0123456789";
fn chat_url() -> String {
    format!("https://{CHAT_HOST}/services/T0123/{CHAT_TOKEN}")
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

    /// The body of request `i`.
    fn body(&self, i: usize) -> String {
        self.head(i)
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_owned())
            .unwrap_or_default()
    }

    fn target(&self, i: usize) -> String {
        self.head(i).split_whitespace().nth(1).unwrap().to_owned()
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
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        // The body too: `Content-Length` bytes after the head.
                        let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                        let want = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= pos + 4 + want {
                            break;
                        }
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

fn seams(cert: &rcgen::CertifiedKey, port: u16) -> Seams {
    let der = cert.cert.der().clone();
    let mut s = Seams::default();
    s.port = Some(port);
    s.client = Some(Box::new(move |mut policy, c| {
        // What the daemon builds, before this test adds its loopback exception: no global allow
        // list; the notify connection has exactly its host, no local exception, no redirect
        // and no credential slot.
        assert!(policy.global_allow.is_empty(), "no global allow list");
        let chat = policy
            .connections
            .iter()
            .find(|c| c.id.as_str() == "chat")
            .expect("the notify connection is in the policy");
        assert_eq!(
            chat.allow,
            vec![
                AllowEntry::host(CHAT_HOST)
                    .unwrap()
                    .with_ports(&[port])
                    .unwrap()
            ]
        );
        assert!(chat.local_exceptions.is_empty(), "no local exception");
        assert_eq!(chat.redirects, RedirectPolicy::Off);
        assert!(chat.auth.is_none(), "no credential slot");
        for conn in &mut policy.connections {
            conn.local_exceptions = vec!["127.0.0.0/16".parse().unwrap()];
        }
        GuardedClient::with_test_roots(policy, c, Arc::new(Stub), vec![der]).map_err(Box::new)
    }));
    s
}

// ---- the rig ---------------------------------------------------------------------------------------

struct Rig {
    dispatcher: Dispatcher,
    a: Arc<Automation>,
    svc: Arc<BatchService>,
    manager: Manager,
    #[allow(dead_code)]
    db: Arc<AutomationDb>,
    platform: Platform,
    data: PathBuf,
    config: Config,
    counter: u64,
}

fn write_secret(dir: &Path, name: &str, value: &str) {
    let f = dir.join(name);
    std::fs::write(&f, format!("{value}\n")).unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// `shop` has an outbound host and its own API credential; `hookonly` only receives webhooks.
async fn rig(root: &Path, handler: Handler) -> Rig {
    let data = root.join("data");
    mkdir(&data);
    let secrets = data.join("secrets");
    mkdir(&secrets);
    write_secret(&secrets, "shop-secret", SECRET);
    write_secret(&secrets, "shop-poll-secret", POLL_SECRET);
    write_secret(
        &secrets,
        "hookonly-secret",
        "HOOKONLY-SECRET-0123456789-abcdefgh",
    );
    let cert =
        rcgen::generate_simple_self_signed(vec![HOST.to_owned(), CHAT_HOST.to_owned()]).unwrap();
    let platform = serve(&cert, handler).await;

    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, PROFILE, "flow");
    provider.add(device);
    let manager = Manager::builder()
        .data_dir(&data)
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
        .build()
        .await
        .unwrap();

    let mut config = Config::default();
    config.data_dir = data.clone();
    config.automation.enabled = true;
    config.automation.hooks.listen = "127.0.0.1:0".into();
    let mut c = ConnectionSection::default();
    c.name = "shop".into();
    c.preset = "shopify".into();
    c.secret = "file:shop-secret".into();
    c.shop = Some("teststore".into());
    c.api_version = Some("2024-10".into());
    c.poll_secret = Some("file:shop-poll-secret".into());
    c.export_fields = vec!["trigger.payload.order".into()];
    config.automation.connections.push(c);
    let mut h = ConnectionSection::default();
    h.name = "hookonly".into();
    h.preset = "shopify".into();
    h.secret = "file:hookonly-secret".into();
    h.export_fields = vec!["trigger.payload.order".into()];
    config.automation.connections.push(h);
    let mut n = NotifyWebhookSection::default();
    n.name = "chat".into();
    n.url = chat_url();
    n.export_fields = vec!["trigger.payload.order".into()];
    config.automation.notify_webhooks.push(n);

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
        seams(&cert, platform.port),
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

    fn key(&mut self) -> String {
        self.counter += 1;
        format!("notify-key-{:016}", self.counter)
    }

    async fn shutdown(self) {
        self.a.shutdown().await;
        self.svc.shutdown().await;
        self.manager.shutdown().await.ok();
    }

    /// `flow.import` with every required alias bound to the host connection of the same name.
    async fn import_raw(&mut self, flow: &Value) -> Value {
        let key = self.key();
        let mut bindings = serde_json::Map::new();
        for c in flow["requires"]["connections"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let alias = c["alias"].as_str().unwrap();
            bindings.insert(alias.to_owned(), json!(alias));
        }
        let bindings = json!({"connections": bindings});
        let resp = self
            .call(
                "flow.import",
                json!({"flow": {"inline": flow.to_string()},
                       "bindings": bindings,
                       "idempotency_key": key}),
            )
            .await;
        // An import only holds the flow: approve what it showed so the flow is stored.
        if resp.get("error").is_none() {
            let done = common::approve_import(
                &self.dispatcher,
                &resp["result"],
                &bindings,
                &common::approval_key(&key),
            )
            .await;
            assert!(done.get("error").is_none(), "approve: {done}");
        }
        resp
    }

    async fn import(&mut self, flow: &Value) {
        let r = self.import_raw(flow).await;
        assert!(r.get("error").is_none(), "{r}");
    }

    async fn enable(&mut self, flow: &str) {
        let key = self.key();
        self.ok(
            "flow.set_enabled",
            json!({"flow_id": flow, "enabled": true, "idempotency_key": key}),
        )
        .await;
    }

    /// Starts a run and waits for its end. Returns the run as the store holds it.
    async fn run(&mut self, flow: &str, mode: &str, payload: Value) -> reyin_flow::RunInfo {
        let key = self.key();
        let started = self
            .ok(
                "flow.run",
                json!({"flow_id": flow, "mode": mode, "trigger": payload, "idempotency_key": key}),
            )
            .await;
        let id = reyin_flow::RunId::parse(started["run_id"].as_str().unwrap()).unwrap();
        for _ in 0..600 {
            let info = self.a.runs.get_run(&id).await.unwrap().unwrap();
            if !matches!(
                info.state,
                reyin_flow::RunState::Queued | reyin_flow::RunState::Running
            ) {
                return info;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the run did not end");
    }
}

/// A manual flow with one `notify` step to `connection` (`local` or `chat`).
fn notify_flow(id: &str, connection: &str, message: &str) -> Value {
    let requires = if connection == "local" {
        json!({})
    } else {
        json!({"connections": [{"alias": connection, "kind": "notify-webhook"}]})
    };
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Tell", "revision": 1,
        "requires": requires,
        "trigger": {"kind": "manual"},
        "steps": [{"id": "tell", "kind": "notify", "params": {
            "connection": connection, "message": message, "level": "warn"
        }}]
    })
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

async fn rig_ok(dir: &Path) -> Rig {
    rig(dir, Arc::new(|_, _| json_ok("{\"ok\":true}"))).await
}

fn audit_rows(r: &Rig, flow: &str) -> Vec<reyin_flow::AuditEvent> {
    let filter = reyin_flow::AuditFilter::new().flow(reyin_flow::FlowId::parse(flow).unwrap());
    futures_block(r.a.runs.list_audit(&filter))
}

fn futures_block<T>(f: BoxFuture<'_, Result<T, reyin_flow::StoreError>>) -> T {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f)).unwrap()
}

// ---- local: no network ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn notify_local_sends_no_network_traffic() {
    let (_g, dir) = root();
    let mut r = rig_ok(&dir).await;
    r.import(&notify_flow("tell", "local", "{{ trigger.payload.order }}"))
        .await;
    r.enable("tell").await;
    let info = r
        .run("tell", "live", json!({"order": "PERSONAL-CANARY-4417"}))
        .await;
    assert_eq!(
        info.state,
        reyin_flow::RunState::Succeeded,
        "{:?}",
        info.failure
    );
    assert_eq!(r.platform.count(), 0, "a local notice opens no connection");
    let rows = audit_rows(&r, "tell");
    let notice: Vec<_> = rows
        .iter()
        .filter(|a| a.kind == reyin_flow::AuditKind::LocalNotice)
        .collect();
    assert_eq!(notice.len(), 1);
    assert_eq!(notice[0].detail, Some("warn"));
    assert_eq!(r.a.status_json()["local_notices"], 1);
    // The text is nowhere: not in a row, a status, a Debug or a file.
    let seen = format!("{rows:?}{}{:?}", r.a.status_json(), r.a);
    assert!(!seen.contains("PERSONAL-CANARY"));
    let mut hits = Vec::new();
    scan(
        &r.data,
        b"PERSONAL-CANARY",
        Path::new("/nonexistent"),
        &mut hits,
    );
    assert!(hits.is_empty(), "the notice text reached a file: {hits:?}");
    // A dry run records nothing and sends nothing.
    let info = r.run("tell", "dry", json!({"order": "x"})).await;
    assert_eq!(info.state, reyin_flow::RunState::Succeeded);
    assert_eq!(r.a.status_json()["local_notices"], 1);
    assert_eq!(r.platform.count(), 0);
    r.shutdown().await;
}

// ---- the webhook -----------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn notify_webhook_uses_guarded_client() {
    let (_g, dir) = root();
    let mut r = rig_ok(&dir).await;
    r.import(&notify_flow(
        "tell",
        "chat",
        "order {{ trigger.payload.order }} paid",
    ))
    .await;
    r.enable("tell").await;
    let info = r.run("tell", "live", json!({"order": "1001"})).await;
    assert_eq!(
        info.state,
        reyin_flow::RunState::Succeeded,
        "{:?}",
        info.failure
    );
    assert_eq!(r.platform.count(), 1);
    assert_eq!(
        r.platform.target(0),
        format!("/services/T0123/{CHAT_TOKEN}")
    );
    let head = r.platform.head(0).to_ascii_lowercase();
    assert!(head.starts_with("post "));
    assert!(head.contains(&format!("host: {CHAT_HOST}:{}", r.platform.port)));
    assert!(head.contains("idempotency-key:"));
    assert!(head.contains("content-type: application/json"));
    // No credential of any connection travels with a notice.
    assert!(!head.contains(&POLL_SECRET.to_ascii_lowercase()));
    let body: Value = serde_json::from_str(&r.platform.body(0)).unwrap();
    assert_eq!(body, json!({"level": "warn", "message": "order 1001 paid"}));
    // The configured URL is shown nowhere.
    let seen = [
        r.ok("hooks.status", json!({})).await.to_string(),
        r.ok("connection.list", json!({})).await.to_string(),
        r.a.status_json().to_string(),
        format!("{:?}{:?}", r.a, r.config),
        format!("{:?}", r.a.notify),
        format!("{info:?}"),
    ];
    for s in &seen {
        assert!(!s.contains(CHAT_TOKEN), "{s}");
        assert!(!s.contains(CHAT_HOST), "{s}");
    }
    // A dry run sends nothing and does not show the path.
    let info = r.run("tell", "dry", json!({"order": "2"})).await;
    assert_eq!(info.state, reyin_flow::RunState::Succeeded);
    assert_eq!(r.platform.count(), 1);
    assert!(!format!("{info:?}").contains(CHAT_TOKEN));
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn notify_message_capped_at_1_kib() {
    let (_g, dir) = root();
    let mut r = rig_ok(&dir).await;
    r.import(&notify_flow("tell", "chat", "{{ trigger.payload.order }}"))
        .await;
    r.enable("tell").await;
    // 600 two-byte characters: 1200 bytes, cut on a character boundary.
    let long = "é".repeat(600);
    let info = r.run("tell", "live", json!({"order": long})).await;
    assert_eq!(
        info.state,
        reyin_flow::RunState::Succeeded,
        "{:?}",
        info.failure
    );
    let body: Value = serde_json::from_str(&r.platform.body(0)).unwrap();
    let message = body["message"].as_str().unwrap();
    assert_eq!(message.len(), 1024);
    assert!(message.chars().all(|c| c == 'é'));
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn notify_message_secret_canary_scrubbed() {
    let (_g, dir) = root();
    let mut r = rig_ok(&dir).await;
    r.import(&notify_flow("tell", "chat", "{{ trigger.payload.order }}"))
        .await;
    r.enable("tell").await;
    let text = format!("a {SECRET} b {POLL_SECRET} c {CHAT_TOKEN} d");
    let info = r.run("tell", "live", json!({"order": text})).await;
    assert_eq!(
        info.state,
        reyin_flow::RunState::Succeeded,
        "{:?}",
        info.failure
    );
    let sent = r.platform.body(0);
    for canary in [SECRET, POLL_SECRET, CHAT_TOKEN] {
        assert!(!sent.contains(canary), "{sent}");
    }
    // Positive control: the text did go, with the secrets elided.
    assert!(
        sent.contains("a <secret> b <secret> c <secret> d"),
        "{sent}"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn notify_failure_is_not_retried_beyond_three() {
    let (_g, dir) = root();
    // A rate limit is a definite "not done": retried, but never more than three attempts.
    let mut r = rig(
        &dir,
        Arc::new(|_, _| reply("429 Too Many Requests", &[], b"")),
    )
    .await;
    let mut f = notify_flow("tell", "chat", "x");
    f["steps"][0]["retry"] = json!({"max_attempts": 5, "initial_ms": 100, "max_ms": 100});
    r.import(&f).await;
    r.enable("tell").await;
    let info = r.run("tell", "live", json!({})).await;
    assert_eq!(info.state, reyin_flow::RunState::Failed);
    assert!(r.platform.count() <= 5);
    let mut g = notify_flow("tell3", "chat", "x");
    g["steps"][0]["retry"] = json!({"max_attempts": 3, "initial_ms": 100, "max_ms": 100});
    r.import(&g).await;
    r.enable("tell3").await;
    let before = r.platform.count();
    let info = r.run("tell3", "live", json!({})).await;
    assert_eq!(info.state, reyin_flow::RunState::Failed);
    assert_eq!(r.platform.count() - before, 3);
    assert_eq!(info.steps[0].attempts.len(), 3);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn notify_server_error_is_an_unknown_outcome_for_a_person() {
    let (_g, dir) = root();
    let mut r = rig(
        &dir,
        Arc::new(|_, _| reply("503 Service Unavailable", &[], b"")),
    )
    .await;
    r.import(&notify_flow("tell", "chat", "x")).await;
    r.enable("tell").await;
    let info = r.run("tell", "live", json!({})).await;
    // Not idempotent: the message may have arrived, so it is not sent again.
    assert_eq!(info.state, reyin_flow::RunState::Interrupted);
    assert_eq!(r.platform.count(), 1);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn notify_redirect_is_not_followed() {
    let (_g, dir) = root();
    let mut r = rig(
        &dir,
        Arc::new(|_, _| reply("302 Found", &[("Location", "https://evil.example/x")], b"")),
    )
    .await;
    r.import(&notify_flow("tell", "chat", "x")).await;
    r.enable("tell").await;
    let info = r.run("tell", "live", json!({})).await;
    assert_ne!(info.state, reyin_flow::RunState::Succeeded);
    assert_eq!(r.platform.count(), 1);
    r.shutdown().await;
}

// ---- what the daemon accepts ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn notify_kind_is_accepted_only_for_local_or_a_notify_connection() {
    let (_g, dir) = root();
    let mut r = rig_ok(&dir).await;
    for flow in [
        notify_flow("a", "local", "x"),
        notify_flow("b", "chat", "x"),
    ] {
        let v = r
            .ok(
                "flow.validate",
                json!({"flow": {"inline": flow.to_string()}}),
            )
            .await;
        assert_eq!(v["runnable"], true, "{v}");
    }
    // A notify connection is not a platform connection: a notify step to `shop` is refused,
    // and an alias declared as `notify-webhook` cannot be bound to a platform connection.
    let mut bad = notify_flow("c", "chat", "x");
    let key = r.key();
    let resp = r
        .call(
            "flow.import",
            json!({"flow": {"inline": bad.to_string()},
                   "bindings": {"connections": {"chat": "shop"}}, "idempotency_key": key}),
        )
        .await;
    assert!(resp.get("error").is_some(), "{resp}");
    bad["steps"][0]["params"]["level"] = json!("loud");
    let v = r
        .ok(
            "flow.validate",
            json!({"flow": {"inline": bad.to_string()}}),
        )
        .await;
    assert_eq!(v["valid"], false, "{v}");
    // A notify connection takes no inbound delivery and has no route.
    assert_eq!(r.platform.count(), 0);
    r.shutdown().await;
}
