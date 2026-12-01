// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `http_request` flow step of the daemon, over a real engine, a real
//! `automation.db` and a TLS server on loopback that stands in for the platform. No real
//! network: the client trusts the test certificate through the start seam (never reachable from
//! a configuration), and a stub resolver answers loopback.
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
use reyin_flow::{Actor, BoxFuture, RunStore as _};
use reyin_hooks::client::{GuardedClient, RedirectPolicy};
use reyin_hooks::egress::{AllowEntry, Resolver};
use reyind::api::{Dispatcher, InputDirs, Registry};
use reyind::automation::Automation;
use reyind::batch_service::{BatchService, Settings};
use reyind::config::{Config, ConnectionSection};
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

/// A platform that answers with a JSON body that holds everything it was sent.
fn echo() -> Handler {
    Arc::new(|_, head: &str| json_ok(&json!({"ok": true, "echo": head}).to_string()))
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

fn seams(cert: &rcgen::CertifiedKey, port: u16) -> Seams {
    let der = cert.cert.der().clone();
    let mut s = Seams::default();
    s.port = Some(port);
    s.client = Some(Box::new(move |mut policy, c| {
        // What the daemon builds, before this test adds its loopback exception: one connection
        // (the one with an outbound host) with exactly one allow entry, no local exception,
        // redirects off, and no global allow list.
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

// ---- the rig ---------------------------------------------------------------------------------------

struct Rig {
    dispatcher: Dispatcher,
    a: Arc<Automation>,
    svc: Arc<BatchService>,
    manager: Manager,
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
    let cert = rcgen::generate_simple_self_signed(vec![HOST.to_owned()]).unwrap();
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
        format!("http-key-{:016}", self.counter)
    }

    async fn shutdown(self) {
        self.a.shutdown().await;
        self.svc.shutdown().await;
        self.manager.shutdown().await.ok();
    }

    /// `flow.import` with the connection alias bound to `host_name`, and, when the import is
    /// accepted, the approval of what it showed (an import only holds the flow). Returns the
    /// import reply.
    async fn import_as(&mut self, flow: &Value, host_name: &str) -> Value {
        let key = self.key();
        let alias = flow["requires"]["connections"][0]["alias"]
            .as_str()
            .unwrap()
            .to_owned();
        let bindings = json!({"connections": {alias: host_name}});
        let resp = self
            .call(
                "flow.import",
                json!({"flow": {"inline": flow.to_string()},
                       "bindings": bindings,
                       "idempotency_key": key}),
            )
            .await;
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
        let r = self.import_as(flow, "shop").await;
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

fn fetch_flow(id: &str, alias: &str) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Fetch", "revision": 1,
        "requires": {"connections": [{"alias": alias, "kind": "shopify"}]},
        "trigger": {"kind": "manual"},
        "steps": [{"id": "call", "kind": "http_request", "params": {
            "connection": alias, "method": "GET",
            "path": "/admin/api/2024-10/orders/{{ trigger.payload.order }}",
            "query": {"status": "{{ trigger.payload.order }}"}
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

// ---- the destination comes only from the connection -----------------------------------------------------

#[tokio::test]
async fn http_request_destination_comes_only_from_the_connection() {
    let (_g, dir) = root();
    let mut r = rig(&dir, echo()).await;
    r.import(&fetch_flow("fetch", "shop")).await;
    r.enable("fetch").await;

    // A delivery value is one encoded piece of the path and of one query value.
    let info = r.run("fetch", "live", json!({"order": "a b&c"})).await;
    assert_eq!(
        info.state,
        reyin_flow::RunState::Succeeded,
        "{:?}",
        info.failure
    );
    assert_eq!(r.platform.count(), 1);
    assert_eq!(
        r.platform.target(0),
        "/admin/api/2024-10/orders/a%20b%26c?status=a%20b%26c"
    );
    let head = r.platform.head(0).to_ascii_lowercase();
    // The host and port are the connection's: the request line, `Host` and the connection that
    // was opened (the only one the platform saw).
    assert!(head.contains(&format!("host: {HOST}:{}", r.platform.port)));
    // Positive control: the API credential went to the preset's slot, and the webhook secret
    // went nowhere.
    assert!(head.contains(&format!(
        "x-shopify-access-token: {}",
        POLL_SECRET.to_ascii_lowercase()
    )));
    assert!(!head.contains(&SECRET.to_ascii_lowercase()));

    // Values that would reach another path or another endpoint stop the step before a socket
    // opens: dot segments, encoded slashes, a query or fragment start, user information.
    for hostile in [
        "../../admin",
        "..",
        "a/b",
        "x?y=1",
        "x#f",
        "u:p@evil.example",
        "%2e%2e",
        "a\\b",
    ] {
        let info = r.run("fetch", "live", json!({"order": hostile})).await;
        assert_eq!(info.state, reyin_flow::RunState::Failed, "{hostile}");
    }
    assert_eq!(r.platform.count(), 1, "nothing else reached the platform");
    r.shutdown().await;
}

#[tokio::test]
async fn http_request_secret_goes_only_to_the_auth_slot() {
    let (_g, dir) = root();
    let mut r = rig(&dir, echo()).await;
    r.import(&fetch_flow("fetch", "shop")).await;
    r.enable("fetch").await;
    // The platform echoes the request, credential included, into its answer.
    let info = r.run("fetch", "live", json!({"order": "1001"})).await;
    assert_eq!(info.state, reyin_flow::RunState::Succeeded);
    assert!(
        r.platform
            .head(0)
            .to_ascii_lowercase()
            .contains(&POLL_SECRET.to_ascii_lowercase())
    );
    let excerpt = info.steps[0].output_excerpt.clone().unwrap().to_string();
    assert!(
        !excerpt.contains(POLL_SECRET),
        "the echo reached the run: {excerpt}"
    );
    let mut seen = vec![
        format!("{info:?}"),
        r.ok("hooks.status", json!({})).await.to_string(),
        r.ok("connection.get", json!({"connection": "shop"}))
            .await
            .to_string(),
        r.ok("flow.history", json!({"flow_id": "fetch"}))
            .await
            .to_string(),
        r.a.status_json().to_string(),
        format!("{:?}", r.a),
        format!("{:?}", r.config),
        format!("{:?}", r.a.http),
    ];
    for row in r.db.audit_list(0, 1000).unwrap() {
        seen.push(format!("{} {} {}", row.method, row.target, row.result));
    }
    for s in &seen {
        for canary in [POLL_SECRET, SECRET] {
            assert!(
                !s.contains(canary),
                "a secret reached a reply, status or audit row"
            );
        }
        assert!(!s.contains("myshopify.com"), "a host reached a reply: {s}");
    }
    for canary in [POLL_SECRET, SECRET] {
        let mut hits = Vec::new();
        scan(
            &r.data,
            canary.as_bytes(),
            &r.data.join("secrets"),
            &mut hits,
        );
        assert!(hits.is_empty(), "a secret reached a file: {hits:?}");
    }
    r.shutdown().await;
}

// ---- failures, redirects, attempts -----------------------------------------------------------------------

#[tokio::test]
async fn http_request_redirect_is_not_followed_and_one_attempt_is_made() {
    let (_g, dir) = root();
    let mut r = rig(
        &dir,
        Arc::new(|_, _| reply("302 Found", &[("Location", "https://evil.example/x")], b"")),
    )
    .await;
    r.import(&fetch_flow("fetch", "shop")).await;
    r.enable("fetch").await;
    let info = r.run("fetch", "live", json!({"order": "1"})).await;
    assert_eq!(info.state, reyin_flow::RunState::Failed);
    // A refused redirect is permanent: exactly one request, and no request to the other host
    // (the stub resolver would have sent it to this very server).
    assert_eq!(r.platform.count(), 1);
    assert_eq!(info.steps[0].attempts.len(), 1);
    r.shutdown().await;
}

#[tokio::test]
async fn step_against_failing_server_sees_exactly_max_attempts_requests() {
    let (_g, dir) = root();
    let mut r = rig(
        &dir,
        Arc::new(|_, _| reply("503 Service Unavailable", &[], b"")),
    )
    .await;
    let mut f = fetch_flow("fetch", "shop");
    f["steps"][0]["idempotent"] = true.into();
    f["steps"][0]["retry"] = json!({"max_attempts": 3, "initial_ms": 100, "max_ms": 100});
    r.import(&f).await;
    r.enable("fetch").await;
    let info = r.run("fetch", "live", json!({"order": "1"})).await;
    assert_eq!(info.state, reyin_flow::RunState::Failed);
    assert_eq!(
        r.platform.count(),
        3,
        "one request per attempt, no hidden retry"
    );
    assert_eq!(info.steps[0].attempts.len(), 3);

    // A step that is not marked idempotent is not repeated after an unknown outcome: it stops
    // for a person after one request.
    let mut g = fetch_flow("fetch-once", "shop");
    g["steps"][0]["retry"] = json!({"max_attempts": 3, "initial_ms": 100, "max_ms": 100});
    r.import(&g).await;
    r.enable("fetch-once").await;
    let before = r.platform.count();
    let info = r.run("fetch-once", "live", json!({"order": "1"})).await;
    assert_eq!(info.state, reyin_flow::RunState::Interrupted);
    assert_eq!(r.platform.count(), before + 1);
    r.shutdown().await;
}

// ---- dry run --------------------------------------------------------------------------------------------------

#[tokio::test]
async fn dry_run_sends_nothing() {
    let (_g, dir) = root();
    let mut r = rig(&dir, echo()).await;
    r.import(&fetch_flow("fetch", "shop")).await;
    r.enable("fetch").await;
    let info = r.run("fetch", "dry", json!({"order": "7"})).await;
    assert_eq!(
        info.state,
        reyin_flow::RunState::Succeeded,
        "{:?}",
        info.failure
    );
    assert_eq!(r.platform.count(), 0, "a dry run opens no connection");
    let shown = info.steps[0].output_excerpt.clone().unwrap();
    // The history keeps the shape of an output, never its values: the request is there, the
    // credential is not.
    assert!(shown["dry_run"].is_string() && shown["request"].is_object());
    assert!(shown["request"]["target"].is_string() && shown["request"]["host"].is_string());
    assert!(!shown.to_string().contains(POLL_SECRET));
    r.shutdown().await;
}

// ---- the validators: the kind is accepted only with a connection binding ----------------------------------

#[tokio::test]
async fn step_kind_http_request_enabled_only_with_connection_binding() {
    let (_g, dir) = root();
    let mut r = rig(&dir, echo()).await;

    // validate: runnable with a connection that has an outbound host; not with one that has
    // none, and not with one the host does not have.
    for (alias, bound, runnable) in [
        ("shop", true, true),
        ("hookonly", true, false),
        ("nope", false, false),
    ] {
        let f = fetch_flow("fetch", alias);
        let v = r
            .ok("flow.validate", json!({"flow": {"inline": f.to_string()}}))
            .await;
        assert_eq!(
            (v["bound"].clone(), v["runnable"].clone()),
            (json!(bound), json!(runnable)),
            "{alias}: {v}"
        );
    }

    // import: bound to a connection with no outbound host, or to one that does not exist:
    // refused, nothing stored.
    for host in ["hookonly", "nope"] {
        let resp = r.import_as(&fetch_flow("refused", "shop"), host).await;
        assert!(
            resp["error"]["code"] == -32050 || resp["error"]["code"] == -32054,
            "{host}: {resp}"
        );
    }
    let listed = r.ok("flow.list", json!({})).await.to_string();
    assert!(!listed.contains("refused"));
    let resp = r
        .import_as(&fetch_flow("refused", "hookonly"), "hookonly")
        .await;
    assert_eq!(resp["error"]["code"], -32050, "{resp}");
    assert_eq!(
        resp["error"]["data"]["issues"][0]["code"], "param_connection_not_bound",
        "{resp}"
    );
    assert_eq!(
        resp["error"]["data"]["issues"][0]["path"],
        "/steps/0/params/connection"
    );

    // import with a rename to the connection that has a host: accepted and enableable.
    r.import_as(&fetch_flow("renamed", "store"), "shop").await["result"]["flow_id"]
        .as_str()
        .expect("imported");
    r.enable("renamed").await;

    // Header names and the like are refused at import, bound or not.
    let mut bad = fetch_flow("badheader", "shop");
    bad["steps"][0]["params"]["headers"] = json!({"Authorization": "x"});
    let resp = r.import_as(&bad, "shop").await;
    assert!(resp.get("error").is_some(), "{resp}");

    // put has no bindings: a connection with no outbound host is refused at once, and a
    // held revision for the connection that has one is approved.
    let key = r.key();
    let resp = r
        .call(
            "flow.put",
            json!({"flow": {"inline": fetch_flow("held-hook", "hookonly").to_string()}, "idempotency_key": key}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32050, "{resp}");
    let key = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": fetch_flow("held-shop", "shop").to_string()}, "idempotency_key": key}),
        )
        .await;
    assert_eq!(put["state"], "imported_inactive", "{put}");
    let key = r.key();
    let resp = r
        .call(
            "flow.approve_import",
            json!({"flow_id": "held-shop", "revision": 1,
                   "summary_hash": put["report"]["summary_hash"],
                   "bindings": {"connections": {"shop": "shop"}}, "confirm": true,
                   "idempotency_key": key}),
        )
        .await;
    assert!(resp.get("error").is_none(), "{resp}");
    // Approval with a rename to a connection that has no outbound host is refused after the
    // binding (the hash is the one of the renamed flow, so this reaches the step check).
    let key = r.key();
    r.ok(
        "flow.put",
        json!({"flow": {"inline": fetch_flow("held-two", "shop").to_string()}, "idempotency_key": key}),
    )
    .await;
    let def = reyin_flow::parse_flow_checked(fetch_flow("held-two", "shop").to_string().as_bytes())
        .unwrap()
        .def;
    let map = std::collections::BTreeMap::from([("shop".to_owned(), "hookonly".to_owned())]);
    let (renamed, renames) = reyin_flow::rename_connections(&def, &map).unwrap();
    let hash = reyin_flow::CapabilitySummary::with_renames(&renamed, &renames).hash_hex();
    let key = r.key();
    let bound = r
        .call(
            "flow.approve_import",
            json!({"flow_id": "held-two", "revision": 1, "summary_hash": hash,
                   "bindings": {"connections": {"shop": "hookonly"}}, "confirm": true,
                   "idempotency_key": key}),
        )
        .await;
    assert_eq!(bound["error"]["code"], -32050, "{bound}");
    assert_eq!(
        bound["error"]["data"]["issues"][0]["code"], "param_connection_not_bound",
        "{bound}"
    );

    // enable: a stored revision that names a connection with no outbound host stays off.
    let parsed =
        reyin_flow::parse_flow_checked(fetch_flow("legacy", "hookonly").to_string().as_bytes())
            .unwrap();
    // Approved, so that the host check (the one under test) is what refuses the enable.
    r.a.flows
        .put_approved_revision(&parsed.def, &"a".repeat(64), &Actor::System)
        .unwrap();
    let key = r.key();
    let resp = r
        .call(
            "flow.set_enabled",
            json!({"flow_id": "legacy", "enabled": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32050, "{resp}");
    r.shutdown().await;
}

// ---- an answer that cannot be used is an unknown outcome for a POST ------------------------------------------

#[tokio::test]
async fn http_request_post_answered_with_an_unusable_answer_stops_for_a_person() {
    let (_g, dir) = root();
    let mut r = rig(
        &dir,
        Arc::new(|_, _| reply("303 See Other", &[("Location", "/done")], b"")),
    )
    .await;
    let mut post = fetch_flow("post", "shop");
    post["steps"][0]["params"]["method"] = "POST".into();
    post["steps"][0]["params"]["body"] = json!({"a": 1});
    r.import(&post).await;
    r.enable("post").await;
    let info = r.run("post", "live", json!({"order": "1"})).await;
    // The service may have created the thing: the run stops for a person, one request, and the
    // audit says a decision is needed. It is not `Failed` as if the request had been refused.
    assert_eq!(
        info.state,
        reyin_flow::RunState::Interrupted,
        "{:?}",
        info.failure
    );
    assert_eq!(r.platform.count(), 1);
    assert_eq!(info.steps[0].attempts.len(), 1);
    // The same answer to a GET is a plain failure.
    r.import(&fetch_flow("get", "shop")).await;
    r.enable("get").await;
    let info = r.run("get", "live", json!({"order": "1"})).await;
    assert_eq!(info.state, reyin_flow::RunState::Failed);
    r.shutdown().await;
}

#[tokio::test]
async fn validate_reports_the_template_in_a_json_string_body() {
    let (_g, dir) = root();
    let mut r = rig(&dir, echo()).await;
    let mut f = fetch_flow("form", "shop");
    f["steps"][0]["params"]["method"] = "POST".into();
    f["steps"][0]["params"]["body"] = "note={{ trigger.payload.order }}".into();
    f["steps"][0]["params"]["headers"] =
        json!({"Content-Type": "application/x-www-form-urlencoded"});
    let v = r
        .ok("flow.validate", json!({"flow": {"inline": f.to_string()}}))
        .await;
    assert_eq!(v["runnable"], false, "{v}");
    assert!(v.to_string().contains("param_body_template_unsafe"), "{v}");
    // Import and put refuse it as well (the hostile value would reach the wire as fields).
    let resp = r.import_as(&f, "shop").await;
    assert_eq!(resp["error"]["code"], -32050, "{resp}");
    assert_eq!(
        resp["error"]["data"]["issues"][0]["code"],
        "param_body_template_unsafe"
    );
    let key = r.key();
    let resp = r
        .call(
            "flow.put",
            json!({"flow": {"inline": f.to_string()}, "idempotency_key": key}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32050, "{resp}");
    // An object body carries the same value as one JSON value.
    f["steps"][0]["params"]["body"] = json!({"note": "{{ trigger.payload.order }}"});
    r.import(&f).await;
    r.enable("form").await;
    let info = r
        .run("form", "live", json!({"order": "hi&status=cancelled"}))
        .await;
    assert_eq!(
        info.state,
        reyin_flow::RunState::Succeeded,
        "{:?}",
        info.failure
    );
    r.shutdown().await;
}

// ---- a put that changes a request literal is held, the approved request runs --------

#[tokio::test]
async fn a_put_that_changes_a_request_literal_is_held_and_the_approved_request_is_sent() {
    let (_g, dir) = root();
    let mut r = rig(&dir, echo()).await;
    let mut base = fetch_flow("fetch", "shop");
    base["steps"][0]["params"]["query"] = json!({"status": "open"});
    r.import(&base).await;
    r.enable("fetch").await;
    // The author's "revision 2" asks the platform for more: another literal in the query.
    let mut next = base.clone();
    next["revision"] = 2.into();
    next["steps"][0]["params"]["query"] = json!({"status": "any", "fields": "email,phone"});
    let key = r.key();
    let put = r
        .ok(
            "flow.put",
            json!({"flow": {"inline": next.to_string()}, "expected_revision": 1, "idempotency_key": key}),
        )
        .await;
    assert_eq!(put["state"], "imported_inactive", "{put}");
    assert_eq!(put["running_revision"], 1, "{put}");
    // The revision that runs is the approved one: its request is the one that goes out.
    let info = r.run("fetch", "live", json!({"order": "1"})).await;
    assert_eq!(info.state, reyin_flow::RunState::Succeeded);
    let target = r.platform.target(0);
    assert!(target.contains("status=open"), "{target}");
    assert!(
        !target.contains("fields") && !target.contains("email"),
        "{target}"
    );
    r.shutdown().await;
}
