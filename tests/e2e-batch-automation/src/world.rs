// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The world of one scenario: a temporary data directory, a printer emulator the scenario holds
//! a handle to, an optional fake platform, and a running daemon (restartable on the same data
//! directory and the same emulator).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use reyin::Manager;
use reyin::automation::store::AutomationDb;
use reyin::sim::{Emulator, Fault, SimDevice, SimProvider};
use reyind::api::{Dispatcher, Registry};
use reyind::automation::Automation;
use reyind::batch_service::{BatchService, Settings};
use reyind::config::{Config, ConnectionSection, NotifyWebhookSection};
use reyind::rpc::{ControlServer, ControlState};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::platform::{Handler, Platform};
use crate::shop::Shop;
use crate::{
    CHAT_HOST, CHAT_TOKEN, EXAMPLE_ID, HOST, POLL_SECRET, PROFILE, SECRET, mkdir,
    shipping_template, write_secret,
};

/// What a scenario asks of its world.
#[derive(Clone)]
pub struct Options {
    /// A fake platform answers with this handler; `shop` then polls it, `chat` is a notice webhook.
    pub platform: Option<Handler>,
    /// The webhook listener serves TLS 1.3 (throwaway identity, loopback).
    pub tls: bool,
    /// The example flow starts its batches by itself.
    pub auto_start: bool,
    /// How often the batch service drives its batches (milliseconds).
    pub tick_ms: u64,
    pub faults: Vec<Fault>,
    /// A second connection `shop2` with its own secret (for the misdirected-delivery cases).
    pub second_connection: bool,
    pub tweak: Option<fn(&mut Config)>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            platform: None,
            tls: false,
            auto_start: false,
            tick_ms: 50,
            faults: Vec::new(),
            second_connection: false,
            tweak: None,
        }
    }
}

/// The second connection's secret (a canary).
pub const SECRET2: &str = "E2E-SECOND-SECRET-CANARY-0123456789-qwertyuiopas";

/// A line-delimited JSON-RPC client of the control socket. One connection per call, `auth` first.
#[derive(Clone)]
pub struct Control {
    pub socket: PathBuf,
    pub token: PathBuf,
    next: Arc<AtomicU64>,
}

const MAX_LINE: usize = 1024 * 1024;

async fn read_line(r: &mut BufReader<tokio::net::unix::OwnedReadHalf>) -> Value {
    let mut line = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(30), async {
        let mut total = 0;
        loop {
            let chunk = r.fill_buf().await.unwrap();
            if chunk.is_empty() {
                return total;
            }
            let (take, done) = match chunk.iter().position(|b| *b == b'\n') {
                Some(i) => (i + 1, true),
                None => (chunk.len(), false),
            };
            line.extend_from_slice(&chunk[..take]);
            r.consume(take);
            total += take;
            assert!(total <= MAX_LINE, "an answer line is over the 1 MiB bound");
            if done {
                return total;
            }
        }
    })
    .await
    .expect("the daemon answered in time");
    assert!(n > 0, "the daemon closed the connection");
    serde_json::from_slice(&line).expect("an answer is one JSON line")
}

impl Control {
    pub fn new(socket: &Path, token: &Path) -> Self {
        Self {
            socket: socket.to_path_buf(),
            token: token.to_path_buf(),
            next: Arc::new(AtomicU64::new(1)),
        }
    }

    /// A fresh idempotency key (16 to 128 characters of `[A-Za-z0-9._:-]`).
    pub fn key(&self) -> String {
        format!("e2e-key-{:016}", self.next.fetch_add(1, Ordering::SeqCst))
    }

    /// The full JSON-RPC answer of one call.
    pub async fn call(&self, method: &str, params: Value) -> Value {
        let stream = UnixStream::connect(&self.socket)
            .await
            .expect("control socket");
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        if let Ok(token) = std::fs::read_to_string(&self.token) {
            let auth = json!({"jsonrpc": "2.0", "id": 1, "method": "auth", "params": {"token": token.trim()}});
            write
                .write_all(format!("{auth}\n").as_bytes())
                .await
                .unwrap();
            let a = read_line(&mut reader).await;
            assert_eq!(a["result"]["authenticated"], true, "auth: {a}");
        }
        let req = json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": params});
        write
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        read_line(&mut reader).await
    }

    /// The `result` of a call that must succeed.
    pub async fn ok(&self, method: &str, params: Value) -> Value {
        let r = self.call(method, params).await;
        assert!(r.get("error").is_none(), "{method}: {r}");
        r["result"].clone()
    }

    /// The error code of a call that must fail.
    pub async fn code(&self, method: &str, params: Value) -> i64 {
        let r = self.call(method, params).await;
        r["error"]["code"]
            .as_i64()
            .unwrap_or_else(|| panic!("{method} did not fail: {r}"))
    }

    /// A mutating call with a fresh idempotency key; the `result` must succeed.
    pub async fn mutate(&self, method: &str, mut params: Value) -> Value {
        params["idempotency_key"] = self.key().into();
        self.ok(method, params).await
    }

    /// `flow.import`, `flow.get` with the same bindings and `flow.approve_import` with
    /// `confirm: true`: a flow is imported the way a person does it. An import only holds the
    /// flow (`imported_inactive`); the approval stores it, disabled. Returns the approval reply.
    pub async fn import_approved(&self, flow: &Value, bindings: Value) -> Value {
        let held = self
            .mutate(
                "flow.import",
                json!({"flow": {"inline": flow.to_string()}, "bindings": bindings}),
            )
            .await;
        let id = held["flow_id"].as_str().unwrap().to_owned();
        let shown = self
            .ok("flow.get", json!({"flow_id": id, "bindings": bindings}))
            .await;
        let h = if shown["state"] == "imported_inactive" {
            &shown
        } else {
            &shown["held"]
        };
        self.mutate(
            "flow.approve_import",
            json!({"flow_id": id, "revision": h["revision"], "bindings": bindings,
                   "summary_hash": h["summary_hash"], "confirm": true}),
        )
        .await
    }

    /// A mutating call with a fresh idempotency key; the error code it must fail with.
    pub async fn mutate_code(&self, method: &str, mut params: Value) -> i64 {
        params["idempotency_key"] = self.key().into();
        self.code(method, params).await
    }
}

/// The running parts of a daemon.
pub struct Node {
    pub automation: Arc<Automation>,
    pub batches: Arc<BatchService>,
    manager: Manager,
    control: tokio::task::JoinHandle<()>,
    socket: PathBuf,
    token: PathBuf,
}

pub struct World {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub data: PathBuf,
    pub device: SimDevice,
    pub printer: String,
    pub platform: Option<Platform>,
    pub opts: Options,
    pub control: Control,
    pub node: Option<Node>,
    cert: Option<rcgen::CertifiedKey>,
}

fn throwaway_root() -> (tempfile::TempDir, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::set_permissions(&canonical, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, canonical)
}

impl World {
    pub async fn start(opts: Options) -> World {
        crate::logs::init();
        let (dir, root) = throwaway_root();
        let data = root.join("data");
        mkdir(&data);
        let secrets = data.join("secrets");
        mkdir(&secrets);
        write_secret(&secrets, "shop-secret", SECRET);
        write_secret(&secrets, "shop-poll-secret", POLL_SECRET);
        write_secret(&secrets, "shop2-secret", SECRET2);
        let (cert, platform) = if let Some(h) = &opts.platform {
            let cert =
                rcgen::generate_simple_self_signed(vec![HOST.to_owned(), CHAT_HOST.to_owned()])
                    .unwrap();
            let p = crate::platform::serve(&cert, h.clone()).await;
            (Some(cert), Some(p))
        } else {
            (None, None)
        };
        let device = SimDevice::new(Emulator::Zpl, PROFILE, "e2e").with_faults(opts.faults.clone());
        let control = Control::new(&data.join("reyind.sock"), &data.join("control.token"));
        let mut w = World {
            dir,
            root,
            data,
            device,
            printer: String::new(),
            platform,
            opts,
            control,
            node: None,
            cert,
        };
        w.boot().await;
        w
    }

    pub async fn plain() -> World {
        Self::start(Options::default()).await
    }

    /// The configuration of this world (the same on every restart).
    pub fn config(&self) -> Config {
        let mut config = Config::default();
        config.data_dir = self.data.clone();
        config.automation.enabled = true;
        config.batch.enabled = true;
        config.automation.hooks.listen = "127.0.0.1:0".into();
        config.automation.hooks.sweep_interval_secs = 600;
        config
            .automation
            .printers
            .insert("label-printer".into(), self.printer.clone());
        let tpl = self.root.join("tpl");
        mkdir(&tpl);
        let path = tpl.join("shipping-label.json");
        std::fs::write(&path, serde_json::to_vec(&shipping_template()).unwrap()).unwrap();
        config
            .automation
            .templates
            .insert("shipping-label".into(), format!("file:{}", path.display()));
        let mut c = ConnectionSection::default();
        c.name = "shop".into();
        c.preset = "shopify".into();
        c.secret = "file:shop-secret".into();
        c.export_fields = vec!["trigger.payload.order".into()];
        if self.opts.platform.is_some() {
            c.shop = Some("teststore".into());
            c.api_version = Some("2024-10".into());
            c.poll_secret = Some("file:shop-poll-secret".into());
            let mut n = NotifyWebhookSection::default();
            n.name = "chat".into();
            n.url = format!("https://{CHAT_HOST}/services/T0123/{CHAT_TOKEN}");
            n.export_fields = vec!["trigger.payload.order".into()];
            config.automation.notify_webhooks.push(n);
        }
        config.automation.connections.push(c);
        if self.opts.second_connection {
            let mut c2 = ConnectionSection::default();
            c2.name = "shop2".into();
            c2.preset = "shopify".into();
            c2.secret = "file:shop2-secret".into();
            config.automation.connections.push(c2);
        }
        if self.opts.auto_start {
            config.automation.auto_start_flows = vec![EXAMPLE_ID.into()];
        }
        if self.opts.tls {
            let dir = self.root.join("tls");
            mkdir(&dir);
            if !dir.join("cert.pem").exists() {
                let params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
                let key = rcgen::KeyPair::generate().unwrap();
                let cert = params.self_signed(&key).unwrap();
                std::fs::write(dir.join("cert.pem"), cert.pem()).unwrap();
                std::fs::write(dir.join("key.pem"), key.serialize_pem()).unwrap();
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    dir.join("key.pem"),
                    std::fs::Permissions::from_mode(0o600),
                )
                .unwrap();
            }
            config.automation.hooks.tls = Some(reyind::config::HooksTlsSection {
                cert: dir.join("cert.pem"),
                key: dir.join("key.pem"),
            });
        }
        if let Some(f) = self.opts.tweak {
            f(&mut config);
        }
        config
    }

    async fn boot(&mut self) {
        let provider = SimProvider::new();
        provider.add(self.device.clone());
        let manager = Manager::builder()
            .data_dir(&self.data)
            .driver(Arc::new(reyin_driver_zpl::ZplDriver))
            .transport(Arc::new(provider))
            .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
            .build()
            .await
            .unwrap();
        let address = reyin_model::transport::DeviceAddress {
            kind: reyin_model::transport::TransportKind::Sim,
            address: self.device.address(),
        };
        self.printer = manager.add_manual(address, PROFILE).await.unwrap().id.0;
        let config = self.config();

        // The same wiring as `reyind::daemon::build_dispatcher` (held to it by a scenario).
        let svc = BatchService::start(
            manager.clone(),
            Settings {
                config: reyind::daemon::batch_config(&config.batch),
                data_dir: self.data.clone(),
                tick: Duration::from_millis(self.opts.tick_ms),
            },
        )
        .await
        .unwrap();
        let db = Arc::new(AutomationDb::open_in(&self.data).unwrap());
        let seams = match (&self.cert, &self.platform) {
            (Some(c), Some(p)) => crate::platform::seams(c, p.port),
            _ => reyind::pollers::Seams::default(),
        };
        let automation = Automation::start_with(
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
        reyind::flow_methods::register(&mut registry, &automation).unwrap();
        reyind::hooks_methods::register(&mut registry, &automation).unwrap();
        let inputs = reyind::config::input_dirs(&config).unwrap();
        let api = Dispatcher::enabled(db, inputs, registry, env!("CARGO_PKG_VERSION"));

        // The real control socket with a token, as the daemon serves it.
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).unwrap();
        let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let token_path = reyind::config::control_token(&config);
        std::fs::write(&token_path, &token).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let socket = reyind::config::control_socket(&config);
        let state = Arc::new(ControlState {
            manager: manager.clone(),
            ipp: tokio::sync::Mutex::new(None),
            hub_addrs: Vec::new(),
            mode: "print-server",
            data_dir: self.data.clone(),
            version: env!("CARGO_PKG_VERSION"),
            api,
            batches: Some(Arc::clone(&svc)),
            automation: Some(Arc::clone(&automation)),
        });
        let server = ControlServer {
            socket: socket.clone(),
            token: Some(token),
            state,
            service: None,
        };
        let listener = server.bind().await.unwrap();
        let control = tokio::spawn(async move {
            let _ = server.serve_on(listener).await;
        });
        self.control = Control::new(&socket, &token_path);
        self.node = Some(Node {
            automation,
            batches: svc,
            manager,
            control,
            socket,
            token: token_path,
        });
    }

    /// An orderly stop, in the daemon's order: socket, flow engine and listener, batches, engine.
    pub async fn stop(&mut self) {
        let Some(node) = self.node.take() else { return };
        node.control.abort();
        let _ = node.control.await;
        node.automation.shutdown().await;
        node.batches.shutdown().await;
        let _ = node.manager.shutdown().await;
        let _ = std::fs::remove_file(&node.socket);
        let _ = std::fs::remove_file(&node.token);
    }

    /// Stop and start again on the same data directory and the same emulator.
    pub async fn restart(&mut self) {
        self.stop().await;
        self.boot().await;
    }

    pub fn automation(&self) -> &Arc<Automation> {
        &self.node.as_ref().expect("running").automation
    }

    /// The fake shop client of the listener (TLS when the world serves it).
    pub fn shop(&self) -> Shop {
        let addr = self
            .automation()
            .hooks_addr()
            .expect("the webhook listener runs");
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], addr.port()));
        let connector = self.opts.tls.then(|| {
            use rustls::pki_types::{CertificateDer, pem::PemObject as _};
            let cert =
                CertificateDer::from_pem_file(self.root.join("tls").join("cert.pem")).unwrap();
            tokio_rustls::TlsConnector::from(
                reyin_channel::tls::client_config(reyin_channel::Trust::Roots(vec![cert])).unwrap(),
            )
        });
        Shop {
            addr,
            secret: SECRET.into(),
            connector,
        }
    }

    // ---- control API shortcuts ----

    pub async fn ok(&self, method: &str, params: Value) -> Value {
        self.control.ok(method, params).await
    }
    pub async fn code(&self, method: &str, params: Value) -> i64 {
        self.control.code(method, params).await
    }
    pub async fn mutate(&self, method: &str, params: Value) -> Value {
        self.control.mutate(method, params).await
    }

    pub fn bindings() -> Value {
        json!({
            "connections": {"shop": "shop"},
            "printers": {"label-printer": "label-printer"},
            "templates": {"shipping-label": "shipping-label"},
        })
    }

    /// Imports a flow with every alias bound to the same name.
    pub async fn import(&self, flow: &Value) -> Value {
        self.import_with(flow, Self::bindings()).await
    }

    /// Imports a flow with `bindings` and approves what was held (see
    /// [`Control::import_approved`]); the flow ends stored and disabled.
    pub async fn import_with(&self, flow: &Value, bindings: Value) -> Value {
        self.control.import_approved(flow, bindings).await
    }

    /// Starts a run with `flow.run` and waits for it to end; returns its `flow.run_status`.
    pub async fn run_flow(&self, flow: &str, mode: &str, trigger: Value) -> Value {
        let started = self
            .mutate(
                "flow.run",
                json!({"flow_id": flow, "mode": mode, "trigger": trigger}),
            )
            .await;
        let id = started["run_id"].as_str().unwrap().to_owned();
        for _ in 0..300 {
            let s = self.ok("flow.run_status", json!({"run_id": id})).await;
            if !matches!(s["state"].as_str(), Some("queued" | "running")) {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the run {id} did not end");
    }

    pub async fn import_example(&self) -> Value {
        self.import(&crate::example()).await
    }

    pub async fn enable(&self, flow: &str) {
        self.mutate(
            "flow.set_enabled",
            json!({"flow_id": flow, "enabled": true}),
        )
        .await;
    }

    pub async fn history(&self, flow: &str) -> Vec<Value> {
        self.ok("flow.history", json!({"flow_id": flow})).await["runs"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Waits until the flow has `n` runs and none is queued or running.
    pub async fn settled(&self, flow: &str, n: usize) -> Vec<Value> {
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

    /// Waits until no delivery is pending (the hand-off took every row).
    pub async fn drained(&self) {
        use reyin_hooks::inbound::DeliveryStore as _;
        for _ in 0..200 {
            if self
                .automation()
                .deliveries
                .pending(10)
                .await
                .unwrap()
                .is_empty()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the hand-off left a delivery pending");
    }

    pub async fn pending_deliveries(&self) -> usize {
        use reyin_hooks::inbound::DeliveryStore as _;
        self.automation()
            .deliveries
            .pending(100)
            .await
            .unwrap()
            .len()
    }

    // ---- the emulator: the count of labels that reached the printer ----

    /// Labels the emulator printed, across restarts (the emulator outlives the daemon).
    pub fn labels(&self) -> usize {
        self.device.printed().len()
    }

    /// Waits for exactly `n` labels, then checks that no more arrive for `settle`.
    pub async fn expect_labels(&self, n: usize, settle: Duration) -> Result<(), String> {
        self.expect_labels_within(n, Duration::from_secs(20), settle)
            .await
    }

    /// [`World::expect_labels`] with the time to wait for the labels to arrive.
    pub async fn expect_labels_within(
        &self,
        n: usize,
        wait: Duration,
        settle: Duration,
    ) -> Result<(), String> {
        let end = std::time::Instant::now() + wait;
        while self.labels() < n && std::time::Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(settle).await;
        match self.labels() {
            x if x == n => Ok(()),
            x => Err(format!("expected {n} label(s) on the emulator, found {x}")),
        }
    }

    /// Waits (bounded) until the connection is quarantined. A cap hit shows the run as waiting
    /// for a confirmation a moment before the quarantine is applied, so a release sent in
    /// between would be undone by it.
    pub async fn await_quarantine(&self, connection: &str) {
        for _ in 0..400 {
            let c = self
                .ok("connection.get", json!({"connection": connection}))
                .await;
            if c["quarantined"] == true {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the connection {connection} was never quarantined");
    }

    /// A person releases the quarantined connection and confirms the run that waits. The release
    /// wakes the waiting run, which can hit the cap again and quarantine the connection once more
    /// before the confirmation arrives; the daemon then refuses the confirmation (`-32011`,
    /// "quarantined"), and the person releases again. Bounded; every refusal is the documented one.
    pub async fn release_and_confirm_run(&self, run: &str) {
        self.await_quarantine("shop").await;
        for _ in 0..20 {
            self.mutate(
                "connection.release",
                json!({"connection": "shop", "confirm": true}),
            )
            .await;
            let r = self
                .control
                .call(
                    "flow.confirm_run",
                    json!({"run_id": run, "confirm": true, "idempotency_key": self.control.key()}),
                )
                .await;
            if r.get("error").is_none() {
                return;
            }
            assert_eq!(
                r["error"]["code"], -32011,
                "only the quarantine may refuse a confirmation: {r}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the run {run} could not be confirmed");
    }

    pub async fn batches(&self) -> Vec<Value> {
        self.ok("batch.list", json!({})).await["batches"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Releases every pending batch (a person starts what the flow queued).
    pub async fn release_all(&self) {
        for b in self.batches().await {
            if b["state"] == "pending" {
                self.mutate("batch.release", json!({"batch_id": b["batch_id"]}))
                    .await;
            }
        }
    }

    /// Everything a client can read about the daemon, as one string (for the canary scans).
    pub async fn answers(&self) -> String {
        let mut all = Vec::new();
        for (m, p) in [
            ("api.info", json!({})),
            ("status", Value::Null),
            ("jobs", Value::Null),
            ("printers", Value::Null),
            ("connection.list", json!({})),
            ("hooks.status", json!({})),
            ("flow.list", json!({})),
            ("batch.list", json!({})),
        ] {
            all.push(self.control.call(m, p).await.to_string());
        }
        all.push(
            self.control
                .call("connection.get", json!({"connection": "shop"}))
                .await
                .to_string(),
        );
        all.push(
            self.control
                .call("hooks.check_secret", json!({"connection": "shop"}))
                .await
                .to_string(),
        );
        all.join("\n")
    }

    /// The names of every state the user can see a delivery in, for the connection `shop`.
    pub async fn deliveries(&self) -> Vec<Value> {
        self.ok("hooks.deliveries", json!({"connection": "shop"}))
            .await["deliveries"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// Stops the daemon and removes the world.
    pub async fn finish(mut self) {
        self.stop().await;
    }
}
