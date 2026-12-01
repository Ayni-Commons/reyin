//! Shared fixtures of the inbound listener tests: no network beyond loopback.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use hmac::{Hmac, Mac};
use reyin_flow::{BoxFuture, Clock, SecretError, SecretRef, SecretStore, SecretValue, SystemClock};
use reyin_hooks::inbound::{
    DeliveryStore, InboundConfig, InboundListener, Listen, MemoryStore, PathToken, RouteConfig,
};
use reyin_hooks::preset::Presets;
use reyin_hooks::secrets::{SecretSet, SecretSetStore, SecretStoreError};
use reyin_hooks::types::ConnectionId;
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

pub const SHOP_SECRET: &[u8] = b"a-shopify-client-secret";
pub const HINT_TOKEN: &str = "hintTOKEN0123456789abc_";

/// Secrets in memory that count their reads.
#[derive(Default)]
pub struct Secrets {
    map: Mutex<HashMap<String, Vec<Vec<u8>>>>,
    pub reads: AtomicUsize,
    /// Decoy reads: the store work done for a name nobody owns.
    pub decoys: AtomicUsize,
}

impl Secrets {
    pub fn with(name: &str, value: &[u8]) -> Arc<Self> {
        let s = Self::default();
        s.map
            .lock()
            .unwrap()
            .insert(name.to_owned(), vec![value.to_vec()]);
        Arc::new(s)
    }
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
    /// Store reads of any kind: a real read or a decoy.
    pub fn store_work(&self) -> usize {
        self.reads.load(Ordering::SeqCst) + self.decoys.load(Ordering::SeqCst)
    }
}

impl SecretStore for Secrets {
    fn get<'a>(&'a self, _: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>> {
        Box::pin(async { Err(SecretError::NotFound) })
    }
}

impl SecretSetStore for Secrets {
    fn get_set<'a>(
        &'a self,
        r: &'a SecretRef,
    ) -> BoxFuture<'a, Result<SecretSet, SecretStoreError>> {
        Box::pin(async move {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let g = self.map.lock().unwrap();
            let vals = g.get(r.as_str()).ok_or(SecretStoreError::NotFound)?;
            SecretSet::new(
                vals.iter()
                    .map(|v| SecretValue::from_slice(v).unwrap())
                    .collect(),
            )
        })
    }
    fn exists<'a>(&'a self, r: &'a SecretRef) -> BoxFuture<'a, Result<bool, SecretStoreError>> {
        Box::pin(async move { Ok(self.map.lock().unwrap().contains_key(r.as_str())) })
    }
    fn decoy_read<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.decoys.fetch_add(1, Ordering::SeqCst);
        })
    }
}

pub fn conn(s: &str) -> ConnectionId {
    ConnectionId::parse(s).unwrap()
}

/// Loopback, port 0, a Shopify route `shop` and a hint route `hintconn`.
pub fn base_config() -> InboundConfig {
    let presets = Presets::builtin().unwrap();
    let mut c = InboundConfig::default();
    c.listen = Listen::Tcp("127.0.0.1:0".parse().unwrap());
    c.routes = vec![
        RouteConfig::from_preset(
            conn("shop"),
            presets.get("shopify").unwrap(),
            SecretRef::parse("shop-secret").unwrap(),
        )
        .unwrap(),
        RouteConfig::hint(conn("hintconn"), PathToken::parse(HINT_TOKEN).unwrap()),
    ];
    c
}

pub struct Running {
    pub addr: SocketAddr,
    pub listener: Arc<InboundListener>,
    stop: Option<oneshot::Sender<()>>,
    pub task: Option<tokio::task::JoinHandle<()>>,
}

impl Running {
    pub async fn stop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(t) = self.task.take() {
            t.await.unwrap();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

pub async fn start_with(
    cfg: InboundConfig,
    secrets: Arc<Secrets>,
    store: Arc<dyn DeliveryStore>,
    clock: Arc<dyn Clock>,
) -> Running {
    let l = Arc::new(
        InboundListener::bind(cfg, secrets, store, clock)
            .await
            .expect("bind"),
    );
    let addr = l.local_addr().unwrap();
    let (tx, rx) = oneshot::channel::<()>();
    let l2 = Arc::clone(&l);
    let task = tokio::spawn(async move {
        l2.serve(async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    Running {
        addr,
        listener: l,
        stop: Some(tx),
        task: Some(task),
    }
}

pub async fn start(cfg: InboundConfig) -> (Running, Arc<MemoryStore>, Arc<Secrets>) {
    let store = Arc::new(MemoryStore::new());
    let secrets = Secrets::with("shop-secret", SHOP_SECRET);
    let r = start_with(
        cfg,
        Arc::clone(&secrets),
        store.clone(),
        Arc::new(SystemClock::new()),
    )
    .await;
    (r, store, secrets)
}

pub fn sig(secret: &[u8], body: &[u8]) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret).unwrap();
    m.update(body);
    base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
}

/// Raw bytes of a request. `Host` is `127.0.0.1` unless given.
pub fn req(method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("{method} {path} HTTP/1.1\r\n").into_bytes();
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        out.extend_from_slice(b"Host: 127.0.0.1\r\n");
    }
    for (k, v) in headers {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    if !headers.iter().any(|(k, _)| {
        k.eq_ignore_ascii_case("content-length") || k.eq_ignore_ascii_case("transfer-encoding")
    }) && method == "POST"
    {
        out.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

pub fn shopify(path: &str, body: &[u8], secret: &[u8], id: &str, topic: &str) -> Vec<u8> {
    let s = sig(secret, body);
    req(
        "POST",
        path,
        &[
            ("Content-Type", "application/json"),
            ("X-Shopify-Hmac-Sha256", &s),
            ("X-Shopify-Webhook-Id", id),
            ("X-Shopify-Topic", topic),
        ],
        body,
    )
}

pub fn good(body: &[u8]) -> Vec<u8> {
    shopify("/hooks/shop", body, SHOP_SECRET, "w1", "orders/paid")
}

/// Writes `bytes` (ignoring a write error after an early reply) and reads until close.
pub async fn raw(addr: SocketAddr, bytes: &[u8]) -> Vec<u8> {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let _ = s.write_all(bytes).await;
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out)).await;
    out
}

pub fn status(resp: &[u8]) -> u16 {
    let text = String::from_utf8_lossy(resp);
    text.split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

pub fn header(resp: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(resp);
    let head = text.split("\r\n\r\n").next()?;
    head.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
    })
}

pub fn body_of(resp: &[u8]) -> Vec<u8> {
    let pos = resp.windows(4).position(|w| w == b"\r\n\r\n");
    pos.map(|p| resp[p + 4..].to_vec()).unwrap_or_default()
}

pub fn delivery_id_of(resp: &[u8]) -> String {
    let b = String::from_utf8(body_of(resp)).unwrap();
    let v: serde_json::Value = serde_json::from_str(&b).unwrap();
    v["delivery_id"].as_str().unwrap().to_owned()
}

pub async fn pending_len(store: &MemoryStore) -> usize {
    store.pending(10_000).await.unwrap().len()
}
