//! The polling trigger against a local TLS server standing in for the platform (HK-P1 to HK-P8,
//! HK-E24, HK-E25): no real network.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reyin_flow::testing::ManualClock;
use reyin_flow::{BoxFuture, Clock, SystemClock, Timestamp};
use reyin_hooks::client::{ConnectionEgress, EgressPolicy, GuardedClient};
use reyin_hooks::egress::{AllowEntry, Resolver};
use reyin_hooks::fetch_limit::{FetchDenied, FetchGate};
use reyin_hooks::inbound::{DeliveryStore, MemoryStore};
use reyin_hooks::poll::{
    CursorStore, HintHandle, Jitter, MemoryCursorStorage, MemoryCursorStore, PollConfig,
    PollConfigError, PollEndpoint, PollError, PollErrorKind, PollState, Poller, PresetPollSource,
};
use reyin_hooks::preset::Presets;
use reyin_hooks::{ConnectionId, Topic, TriggerName};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

const START_MS: i64 = 1_700_000_000_000; // 2023-11-14T22:13:20Z

type Handler = Arc<dyn Fn(usize, &str) -> Vec<u8> + Send + Sync>;

struct Server {
    port: u16,
    heads: Arc<Mutex<Vec<String>>>,
    count: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
    /// The request target of request `i`, percent-decoded for `:`.
    fn target(&self, i: usize) -> String {
        let h = self.heads.lock().unwrap()[i].clone();
        h.split_whitespace()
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

fn json(body: &str) -> Vec<u8> {
    reply(
        "200 OK",
        &[("Content-Type", "application/json")],
        body.as_bytes(),
    )
}

fn json_link(body: &str, link: &str) -> Vec<u8> {
    reply(
        "200 OK",
        &[("Content-Type", "application/json"), ("Link", link)],
        body.as_bytes(),
    )
}

async fn serve(cert: &rcgen::CertifiedKey, handler: Handler) -> Server {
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
    Server {
        port,
        heads,
        count,
        task,
    }
}

struct Stub;
impl Resolver for Stub {
    fn resolve<'a>(&'a self, _host: &'a str) -> BoxFuture<'a, std::io::Result<Vec<IpAddr>>> {
        Box::pin(async { Ok(vec!["127.0.0.1".parse().unwrap()]) })
    }
}

fn conn() -> ConnectionId {
    ConnectionId::parse("shop").unwrap()
}

struct Rig {
    server: Server,
    client: Arc<GuardedClient>,
    clock: Arc<ManualClock>,
    store: Arc<MemoryStore>,
    cursors: MemoryCursorStorage,
}

async fn rig(handler: Handler) -> Rig {
    let cert = rcgen::generate_simple_self_signed(vec!["shop.example".to_owned()]).unwrap();
    let server = serve(&cert, handler).await;
    let mut egress = ConnectionEgress::new(conn());
    egress.allow = vec![
        AllowEntry::host("shop.example")
            .unwrap()
            .with_ports(&[server.port])
            .unwrap(),
    ];
    egress.local_exceptions = vec!["127.0.0.0/16".parse().unwrap()];
    let mut policy = EgressPolicy::default();
    policy.connections.push(egress);
    // The client keeps its own real clock: its rate buckets must refill while the poller's
    // clock is driven by hand.
    let client = GuardedClient::with_test_roots(
        policy,
        Arc::new(SystemClock::new()),
        Arc::new(Stub),
        vec![cert.cert.der().clone()],
    )
    .unwrap();
    Rig {
        server,
        client: Arc::new(client),
        clock: Arc::new(ManualClock::new(Timestamp::from_millis(START_MS))),
        store: Arc::new(MemoryStore::new()),
        cursors: MemoryCursorStorage::new(),
    }
}

fn shopify_source(port: u16) -> Arc<PresetPollSource> {
    let presets = Presets::builtin().unwrap();
    let poll = presets.get("shopify").unwrap().poll().unwrap().clone();
    let endpoint = PollEndpoint::new("shop.example", Some(port), Some("2024-10")).unwrap();
    Arc::new(PresetPollSource::new(conn(), endpoint, poll).unwrap())
}

fn woo_source(port: u16) -> Arc<PresetPollSource> {
    let presets = Presets::builtin().unwrap();
    let poll = presets.get("woocommerce").unwrap().poll().unwrap().clone();
    let endpoint = PollEndpoint::new("shop.example", Some(port), None).unwrap();
    Arc::new(PresetPollSource::new(conn(), endpoint, poll).unwrap())
}

fn base_config() -> PollConfig {
    PollConfig::poll(
        conn(),
        TriggerName::parse("orders").unwrap(),
        Topic::parse("orders/paid").unwrap(),
        900,
    )
    .unwrap()
    .with_initial_lookback(Duration::from_secs(3600))
    .unwrap()
}

fn hint_config(floor: u32, coalesce: u32) -> PollConfig {
    PollConfig::hint_floor(
        conn(),
        TriggerName::parse("orders").unwrap(),
        Topic::parse("orders/paid").unwrap(),
        floor,
        coalesce,
    )
    .unwrap()
}

struct NoJitter;
impl Jitter for NoJitter {
    fn permille(&self) -> u32 {
        0
    }
}

fn poller(r: &Rig, source: Arc<PresetPollSource>, cfg: PollConfig) -> Poller {
    poller_gate(r, source, cfg, FetchGate::new(120))
}

fn poller_gate(r: &Rig, source: Arc<PresetPollSource>, cfg: PollConfig, gate: FetchGate) -> Poller {
    Poller::new(
        cfg,
        source,
        r.store.clone(),
        Arc::new(r.cursors.open()),
        r.client.clone(),
        r.clock.clone(),
        gate,
    )
    .with_jitter(Arc::new(NoJitter))
}

fn order(id: u64, ts: &str) -> String {
    format!(r##"{{"id":{id},"name":"#{id}","updated_at":"{ts}","email":"a@example.test"}}"##)
}

fn orders(items: &[String]) -> String {
    format!(r#"{{"orders":[{}]}}"#, items.join(","))
}

fn fixed(body: String) -> Handler {
    Arc::new(move |_, _| json(&body))
}

async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..600 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for: {what}");
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

fn cursor_text(r: &Rig) -> Option<String> {
    futures_lite_block(
        r.cursors
            .open()
            .load(&conn(), &TriggerName::parse("orders").unwrap()),
    )
    .map(|c| c.as_str().to_owned())
}

fn futures_lite_block<T>(
    f: BoxFuture<'_, Result<Option<T>, reyin_hooks::inbound::StoreError>>,
) -> Option<T> {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f)).unwrap()
}

// ---- one run ------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn cursor_commit_after_accept() {
    let body = orders(&[
        order(1, "2023-11-14T22:00:00Z"),
        order(2, "2023-11-14T22:05:00Z"),
    ]);
    let r = rig(fixed(body)).await;
    let p = poller(&r, shopify_source(r.server.port), base_config());
    let out = p.poll_once().await.unwrap();
    assert_eq!((out.items_new, out.items_duplicate, out.pages), (2, 0, 1));
    assert_eq!(r.store.pending_count().await.unwrap(), 2);
    assert_eq!(cursor_text(&r).as_deref(), Some("2023-11-14T22:05:00Z"));
    // First run, no cursor: starts one hour (the lookback) before now, less the overlap.
    let t = r.server.target(0);
    assert!(t.starts_with("/admin/api/2024-10/orders.json?"), "{t}");
    assert!(t.contains("updated_at_min=2023-11-14T21:08:20Z"), "{t}");
    assert!(t.contains("limit=50"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_between_accept_and_commit() {
    let body = orders(&[
        order(1, "2023-11-14T22:00:00Z"),
        order(2, "2023-11-14T22:05:00Z"),
    ]);
    let r = rig(fixed(body)).await;
    let p = poller(&r, shopify_source(r.server.port), base_config());
    r.cursors.fail_next_commits(1);
    assert!(matches!(p.poll_once().await, Err(PollError::Store(_))));
    assert_eq!(
        r.store.pending_count().await.unwrap(),
        2,
        "accepted before the commit"
    );
    assert_eq!(cursor_text(&r), None);
    // The next run lists them again and the dedupe table absorbs them: at-least-once.
    let out = p.poll_once().await.unwrap();
    assert_eq!((out.items_new, out.items_duplicate), (0, 2));
    assert_eq!(cursor_text(&r).as_deref(), Some("2023-11-14T22:05:00Z"));
    assert_eq!(r.store.pending_count().await.unwrap(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn overlap_window_dedupes() {
    let body = orders(&[
        order(1, "2023-11-14T22:00:00Z"),
        order(2, "2023-11-14T22:05:00Z"),
    ]);
    let r = rig(fixed(body)).await;
    let p = poller(&r, shopify_source(r.server.port), base_config());
    p.poll_once().await.unwrap();
    let out = p.poll_once().await.unwrap();
    assert_eq!((out.items_new, out.items_duplicate), (0, 2));
    // The second run lists from the cursor minus the overlap (5 minutes).
    let t = r.server.target(1);
    assert!(t.contains("updated_at_min=2023-11-14T22:00:00Z"), "{t}");
    // A new version of an order is a new key.
    assert_eq!(r.store.pending_count().await.unwrap(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn new_version_of_an_order_is_a_new_row() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let h: Handler = Arc::new(move |_, _| {
        let v = n2.fetch_add(1, Ordering::SeqCst);
        let ts = if v == 0 {
            "2023-11-14T22:00:00Z"
        } else {
            "2023-11-14T22:30:00Z"
        };
        json(&orders(&[order(1, ts)]))
    });
    let r = rig(h).await;
    let p = poller(&r, shopify_source(r.server.port), base_config());
    assert_eq!(p.poll_once().await.unwrap().items_new, 1);
    assert_eq!(p.poll_once().await.unwrap().items_new, 1);
    assert_eq!(r.store.pending_count().await.unwrap(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn page_and_item_caps() {
    let link = |port: u16| {
        format!(
            r#"<https://shop.example:{port}/admin/api/2024-10/orders.json?page_info=NEXT1&limit=50>; rel="next""#
        )
    };
    // Every page has two items and a next page.
    let port = Arc::new(AtomicUsize::new(0));
    let p2 = port.clone();
    let h: Handler = Arc::new(move |i, _| {
        let a = order(10 + 2 * i as u64, "2023-11-14T22:00:00Z");
        let b = order(11 + 2 * i as u64, "2023-11-14T22:01:00Z");
        json_link(&orders(&[a, b]), &link(p2.load(Ordering::SeqCst) as u16))
    });
    let r = rig(h).await;
    port.store(r.server.port as usize, Ordering::SeqCst);
    let cfg = base_config().with_caps(2, 5000).unwrap();
    let out = poller(&r, shopify_source(r.server.port), cfg)
        .poll_once()
        .await
        .unwrap();
    assert_eq!((out.pages, out.items_new, out.truncated), (2, 4, true));
    // Not oldest first: the cursor stays, so nothing can be skipped.
    assert_eq!(out.cursor, None);
    assert_eq!(
        cursor_text(&r).as_deref(),
        Some("2023-11-14T21:13:20Z"),
        "only the start is remembered"
    );

    let r = rig({
        let port = port.clone();
        Arc::new(move |i, _| {
            let a = order(10 + 2 * i as u64, "2023-11-14T22:00:00Z");
            let b = order(11 + 2 * i as u64, "2023-11-14T22:01:00Z");
            json_link(&orders(&[a, b]), &link(port.load(Ordering::SeqCst) as u16))
        })
    })
    .await;
    port.store(r.server.port as usize, Ordering::SeqCst);
    let cfg = base_config().with_caps(100, 3).unwrap();
    let out = poller(&r, shopify_source(r.server.port), cfg)
        .poll_once()
        .await
        .unwrap();
    assert_eq!((out.items_new, out.truncated), (3, true));
    assert_eq!(r.store.pending_count().await.unwrap(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn link_header_follows_and_drops_the_lower_bound() {
    let port = Arc::new(AtomicUsize::new(0));
    let p2 = port.clone();
    let h: Handler = Arc::new(move |i, _| {
        let p = p2.load(Ordering::SeqCst);
        if i == 0 {
            let l = format!(
                r#"<https://shop.example:{p}/admin/api/2024-10/orders.json?page_info=TOK_2-x&limit=50>; rel="next""#
            );
            json_link(&orders(&[order(1, "2023-11-14T22:00:00Z")]), &l)
        } else {
            json(&orders(&[order(2, "2023-11-14T22:02:00Z")]))
        }
    });
    let r = rig(h).await;
    port.store(r.server.port as usize, Ordering::SeqCst);
    let out = poller(&r, shopify_source(r.server.port), base_config())
        .poll_once()
        .await
        .unwrap();
    assert_eq!((out.pages, out.items_new, out.truncated), (2, 2, false));
    assert_eq!(cursor_text(&r).as_deref(), Some("2023-11-14T22:02:00Z"));
    let t = r.server.target(1);
    assert!(
        t.contains("page_info=TOK_2-x") && !t.contains("updated_at_min"),
        "{t}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn link_header_host_checked() {
    let bad_links = [
        "https://evil.example:{p}/admin/api/2024-10/orders.json?page_info=T",
        "https://shop.example:1/admin/api/2024-10/orders.json?page_info=T",
        "http://shop.example:{p}/admin/api/2024-10/orders.json?page_info=T",
        "https://user:pw@shop.example:{p}/admin/api/2024-10/orders.json?page_info=T",
        "https://shop.example:{p}/admin/api/2024-10/other.json?page_info=T",
        "https://shop.example:{p}/admin/api/2024-10/orders.json?page_info=T#frag",
        "https://shop.example:{p}/admin/api/2024-10/orders.json?page_info=a%2Fb",
        "https://shop.example:{p}/admin/api/2024-10/orders.json?page_info=a<b",
        "not a url",
    ];
    for bad in bad_links {
        let port = Arc::new(AtomicUsize::new(0));
        let p2 = port.clone();
        let shown = bad;
        let bad = bad.to_owned();
        let h: Handler = Arc::new(move |_, _| {
            let l = format!(
                r#"<{}>; rel="next""#,
                bad.replace("{p}", &p2.load(Ordering::SeqCst).to_string())
            );
            json_link(&orders(&[order(1, "2023-11-14T22:00:00Z")]), &l)
        });
        let r = rig(h).await;
        port.store(r.server.port as usize, Ordering::SeqCst);
        let e = poller(&r, shopify_source(r.server.port), base_config())
            .poll_once()
            .await
            .unwrap_err();
        assert_eq!(e, PollError::Decode, "{shown:?}");
        assert_eq!(
            r.server.count(),
            1,
            "the foreign target was never requested"
        );
        assert_eq!(cursor_text(&r), None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pagination_styles() {
    // Page pagination (WooCommerce): `page` and `per_page`; a short page ends it.
    let h: Handler = Arc::new(|i, _| {
        let items: Vec<String> = if i == 0 {
            vec![
                r#"{"id":1,"status":"processing","total":"1.00","date_modified_gmt":"2023-11-14T22:00:00"}"#.into(),
                r#"{"id":2,"status":"processing","total":"2.00","date_modified_gmt":"2023-11-14T22:01:00"}"#.into(),
            ]
        } else {
            vec![r#"{"id":3,"status":"processing","total":"3.00","date_modified_gmt":"2023-11-14T22:02:00"}"#.into()]
        };
        json(&format!("[{}]", items.join(",")))
    });
    let r = rig(h).await;
    let cfg = base_config().with_page_size(2);
    let out = poller(&r, woo_source(r.server.port), cfg)
        .poll_once()
        .await
        .unwrap();
    assert_eq!((out.pages, out.items_new), (2, 3));
    assert_eq!(cursor_text(&r).as_deref(), Some("2023-11-14T22:02:00Z"));
    let (a, b) = (r.server.target(0), r.server.target(1));
    assert!(
        a.starts_with("/wp-json/wc/v3/orders?") && a.contains("per_page=2"),
        "{a}"
    );
    assert!(b.contains("page=2") && b.contains("per_page=2"), "{b}");
}

#[tokio::test(flavor = "multi_thread")]
async fn error_does_not_advance_cursor() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let h: Handler = Arc::new(move |_, _| {
        if n2.fetch_add(1, Ordering::SeqCst) == 0 {
            json(&orders(&[order(1, "2023-11-14T22:00:00Z")]))
        } else {
            reply("503 Service Unavailable", &[("Retry-After", "7")], b"")
        }
    });
    let r = rig(h).await;
    let p = poller(&r, shopify_source(r.server.port), base_config());
    p.poll_once().await.unwrap();
    let before = cursor_text(&r);
    let e = p.poll_once().await.unwrap_err();
    assert_eq!(e.kind(), PollErrorKind::Http);
    assert_eq!(e.retry_after(), Some(Duration::from_secs(7)));
    assert_eq!(cursor_text(&r), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn rejected_credential_is_its_own_error() {
    for status in ["401 Unauthorized", "403 Forbidden"] {
        let r = rig(Arc::new(move |_, _| reply(status, &[], b""))).await;
        let e = poller(&r, shopify_source(r.server.port), base_config())
            .poll_once()
            .await
            .unwrap_err();
        assert_eq!(e, PollError::CredentialRejected, "{status}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_responses_fail_closed() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "wrong type",
            reply(
                "200 OK",
                &[("Content-Type", "application/json")],
                b"not json",
            ),
        ),
        (
            "html",
            reply(
                "200 OK",
                &[("Content-Type", "text/plain")],
                br#"{"orders":[]}"#,
            ),
        ),
        ("no list", json(r#"{"orders":"x"}"#)),
        ("root array", json("[]")),
        (
            "too many items",
            json(&orders(
                &(0..1001)
                    .map(|i| order(i, "2023-11-14T22:00:00Z"))
                    .collect::<Vec<_>>(),
            )),
        ),
        (
            "too large",
            reply(
                "200 OK",
                &[("Content-Type", "application/json")],
                &vec![b' '; (1 << 20) + 10],
            ),
        ),
    ];
    for (name, bytes) in cases {
        let b = bytes.clone();
        let r = rig(Arc::new(move |_, _| b.clone())).await;
        let e = poller(&r, shopify_source(r.server.port), base_config())
            .poll_once()
            .await;
        assert!(e.is_err(), "{name}");
        assert_eq!(cursor_text(&r), None, "{name}");
        assert_eq!(r.store.pending_count().await.unwrap(), 0, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_items_are_skipped_and_counted() {
    let items = [
        order(1, "2023-11-14T22:00:00Z"),
        // a version far in the future would push the cursor past real items
        order(2, "2030-01-01T00:00:00Z"),
        order(3, "yesterday"),
        r#"{"updated_at":"2023-11-14T22:00:00Z"}"#.to_owned(),
        r#"{"id":"a b","updated_at":"2023-11-14T22:00:00Z"}"#.to_owned(),
        r#"{"id":{"x":1},"updated_at":"2023-11-14T22:00:00Z"}"#.to_owned(),
        "42".to_owned(),
    ];
    let body = format!(r#"{{"orders":[{}]}}"#, items.join(","));
    let r = rig(fixed(body)).await;
    let out = poller(&r, shopify_source(r.server.port), base_config())
        .poll_once()
        .await
        .unwrap();
    assert_eq!((out.items_new, out.items_rejected), (1, 6));
    assert_eq!(cursor_text(&r).as_deref(), Some("2023-11-14T22:00:00Z"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_stored_cursor_is_replaced_not_trusted() {
    let r = rig(fixed(orders(&[order(1, "2023-11-14T22:00:00Z")]))).await;
    // Valid text, not a time: the source refuses it and starts from a bounded look-back.
    r.cursors
        .open()
        .commit(
            &conn(),
            &TriggerName::parse("orders").unwrap(),
            reyin_hooks::poll::Cursor::parse("garbage").unwrap(),
        )
        .await
        .unwrap();
    let out = poller(&r, shopify_source(r.server.port), base_config())
        .poll_once()
        .await
        .unwrap();
    assert_eq!(out.items_new, 1);
    let t = r.server.target(0);
    assert!(t.contains("updated_at_min=2023-11-07T22:08:20Z"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_rate_limit_holds_the_call_back() {
    let r = rig(fixed(orders(&[order(1, "2023-11-14T22:00:00Z")]))).await;
    let gate = FetchGate::new(1);
    let p = poller_gate(
        &r,
        shopify_source(r.server.port),
        base_config(),
        gate.clone(),
    );
    p.poll_once().await.unwrap();
    let e = p.poll_once().await.unwrap_err();
    assert!(
        matches!(e, PollError::Throttled(FetchDenied::RateLimited { .. })),
        "{e:?}"
    );
    assert_eq!(r.server.count(), 1, "no call left while limited");
    assert_eq!(gate.counters().fetch_rate_limited, 1);
    r.clock.advance(Duration::from_secs(61));
    p.poll_once().await.unwrap();
    assert_eq!(r.server.count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn guarded_client_refuses_a_host_that_is_not_allowed() {
    // The endpoint names a host the connection does not allow: the client refuses the call.
    let r = rig(fixed(orders(&[]))).await;
    let presets = Presets::builtin().unwrap();
    let poll = presets.get("shopify").unwrap().poll().unwrap().clone();
    let endpoint =
        PollEndpoint::new("other.example", Some(r.server.port), Some("2024-10")).unwrap();
    let src = Arc::new(PresetPollSource::new(conn(), endpoint, poll).unwrap());
    let e = poller(&r, src, base_config())
        .poll_once()
        .await
        .unwrap_err();
    assert_eq!(e.kind(), PollErrorKind::Policy);
    assert_eq!(r.server.count(), 0);
}

#[test]
fn endpoint_and_version_are_validated() {
    for host in ["", "a/b", "a b", "a:1", "a?b"] {
        assert_eq!(
            PollEndpoint::new(host, None, None).unwrap_err(),
            PollConfigError::Endpoint,
            "{host}"
        );
    }
    for v in ["", "..", "a/b", "2024 10"] {
        assert_eq!(
            PollEndpoint::new("a.example", None, Some(v)).unwrap_err(),
            PollConfigError::Endpoint,
            "{v}"
        );
    }
    // A path with `{api_version}` needs a version.
    let poll = Presets::builtin()
        .unwrap()
        .get("shopify")
        .unwrap()
        .poll()
        .unwrap()
        .clone();
    let ep = PollEndpoint::new("a.example", None, None).unwrap();
    assert!(PresetPollSource::new(conn(), ep, poll).is_err());
}

// ---- the loop ------------------------------------------------------------------------------------

struct Running {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .unwrap()
            .unwrap();
    }
}

fn start(p: Poller) -> Running {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(p.run(async {
        let _ = rx.await;
    }));
    Running {
        stop: Some(tx),
        task,
    }
}

fn quiet() -> Handler {
    fixed(orders(&[]))
}

#[tokio::test(flavor = "multi_thread")]
async fn floor_runs_without_hints() {
    let r = rig(quiet()).await;
    let p = poller(&r, shopify_source(r.server.port), hint_config(300, 15));
    let run = start(p);
    eventually("first poll", || r.server.count() == 1).await;
    r.clock.advance(Duration::from_secs(299));
    settle().await;
    assert_eq!(r.server.count(), 1);
    r.clock.advance(Duration::from_secs(1));
    eventually("floor poll", || r.server.count() == 2).await;
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn hints_do_not_reset_floor() {
    let r = rig(quiet()).await;
    let p = poller(&r, shopify_source(r.server.port), hint_config(300, 15));
    let hint = p.control().hint().clone();
    let run = start(p);
    eventually("first poll", || r.server.count() == 1).await;
    r.clock.advance(Duration::from_secs(100));
    hint.mark();
    eventually("hint poll", || r.server.count() == 2).await;
    // The floor is still 300 s after the start, not 300 s after the hint.
    r.clock.advance(Duration::from_secs(199));
    settle().await;
    assert_eq!(r.server.count(), 2);
    r.clock.advance(Duration::from_secs(1));
    eventually("floor poll at 300", || r.server.count() == 3).await;
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn flood_collapses_to_one_fetch() {
    let r = rig(quiet()).await;
    let p = poller(&r, shopify_source(r.server.port), hint_config(3600, 15));
    let hint = p.control().hint().clone();
    let run = start(p);
    eventually("first poll", || r.server.count() == 1).await;
    r.clock.advance(Duration::from_secs(20));
    for _ in 0..500 {
        hint.mark();
    }
    eventually("one fetch for the flood", || r.server.count() == 2).await;
    settle().await;
    assert_eq!(r.server.count(), 2, "a flood of hints costs one fetch");
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dirty_flag_fires_once_per_interval() {
    let r = rig(quiet()).await;
    let p = poller(&r, shopify_source(r.server.port), hint_config(3600, 15));
    let hint = p.control().hint().clone();
    let run = start(p);
    eventually("first poll", || r.server.count() == 1).await;
    // A hint right after a fetch waits for the interval.
    r.clock.advance(Duration::from_secs(1));
    hint.mark();
    hint.mark();
    settle().await;
    assert_eq!(r.server.count(), 1);
    r.clock.advance(Duration::from_secs(13));
    settle().await;
    assert_eq!(r.server.count(), 1, "14 s after the fetch: still waiting");
    r.clock.advance(Duration::from_secs(1));
    eventually("fires at 15 s", || r.server.count() == 2).await;
    settle().await;
    assert_eq!(r.server.count(), 2);
    assert!(!hint.is_dirty());
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_uses_cursor_not_hint_id() {
    // A hint cannot name what is fetched: it carries nothing (`mark` takes no argument), and the
    // request is always the list path with the cursor.
    let r = rig(fixed(orders(&[order(1, "2023-11-14T22:00:00Z")]))).await;
    let p = poller(&r, shopify_source(r.server.port), hint_config(3600, 15));
    let hint = p.control().hint().clone();
    let run = start(p);
    eventually("first poll", || r.server.count() == 1).await;
    r.clock.advance(Duration::from_secs(20));
    hint.mark();
    eventually("hint poll", || r.server.count() == 2).await;
    for i in 0..2 {
        let t = r.server.target(i);
        assert!(t.starts_with("/admin/api/2024-10/orders.json?"), "{t}");
        assert!(t.contains("updated_at_min="), "{t}");
    }
    assert!(
        r.server
            .target(1)
            .contains("updated_at_min=2023-11-14T22:08:20Z"),
        "from the cursor (the start, now) minus the overlap"
    );
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_back_off_and_never_spin() {
    let r = rig(Arc::new(|_, _| {
        reply("500 Internal Server Error", &[], b"")
    }))
    .await;
    let p = poller(&r, shopify_source(r.server.port), base_config());
    let control = p.control();
    let run = start(p);
    // The server has a request before the poller has counted its failure and set the next time from
    // the clock: wait for the count before the clock moves.
    let counted = |n| {
        let control = control.clone();
        async move {
            eventually("a counted failure", || {
                control.health().consecutive_failures >= n
            })
            .await;
        }
    };
    eventually("first failure", || r.server.count() == 1).await;
    counted(1).await;
    settle().await;
    assert_eq!(
        r.server.count(),
        1,
        "no retry before the backoff has passed"
    );
    assert_eq!(control.health().state, PollState::Backoff);
    r.clock.advance(Duration::from_secs(1));
    eventually("second try", || r.server.count() == 2).await;
    counted(2).await;
    settle().await; // the next time is set just after the count
    // The backoff doubled: 1 s is no longer enough.
    r.clock.advance(Duration::from_secs(1));
    settle().await;
    assert_eq!(r.server.count(), 2);
    r.clock.advance(Duration::from_secs(1));
    eventually("third try", || r.server.count() == 3).await;
    counted(3).await;
    assert_eq!(control.health().last_error, Some(PollErrorKind::Http));
    // The poller is never terminal: a long outage and then a good answer recovers.
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn transient_errors_recover() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let h: Handler = Arc::new(move |_, _| {
        if n2.fetch_add(1, Ordering::SeqCst) < 2 {
            reply("502 Bad Gateway", &[], b"")
        } else {
            json(&orders(&[order(1, "2023-11-14T22:00:00Z")]))
        }
    });
    let r = rig(h).await;
    let p = poller(&r, shopify_source(r.server.port), base_config());
    let control = p.control();
    let run = start(p);
    eventually("first failure", || r.server.count() == 1).await;
    r.clock.advance(Duration::from_secs(1));
    eventually("second failure", || r.server.count() == 2).await;
    r.clock.advance(Duration::from_secs(2));
    eventually("recovered", || control.health().last_success.is_some()).await;
    let h = control.health();
    assert_eq!(
        (h.state, h.consecutive_failures, h.last_error),
        (PollState::Idle, 0, None)
    );
    assert_eq!(r.store.pending_count().await.unwrap(), 1);
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn credential_rejected_pauses() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let h: Handler = Arc::new(move |_, _| {
        if n2.fetch_add(1, Ordering::SeqCst) == 0 {
            reply("401 Unauthorized", &[], b"")
        } else {
            json(&orders(&[]))
        }
    });
    let r = rig(h).await;
    let p = poller(&r, shopify_source(r.server.port), hint_config(300, 15));
    let control = p.control();
    let run = start(p);
    eventually("paused", || control.health().state == PollState::Paused).await;
    assert_eq!(
        control.health().last_error,
        Some(PollErrorKind::CredentialRejected)
    );
    // Neither time nor hints restart a paused trigger.
    r.clock.advance(Duration::from_secs(3600));
    control.hint().mark();
    settle().await;
    assert_eq!(r.server.count(), 1);
    control.resume();
    eventually("resumed", || r.server.count() == 2).await;
    eventually("healthy", || control.health().state == PollState::Idle).await;
    run.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_stops_a_waiting_poller() {
    let r = rig(quiet()).await;
    let run = start(poller(&r, shopify_source(r.server.port), base_config()));
    eventually("first poll", || r.server.count() == 1).await;
    run.stop().await;
}

#[test]
fn hint_handle_takes_no_data() {
    // `mark` has no parameter: no part of a hint body can reach a fetch or a flow (HK-E25).
    let h = HintHandle::new();
    let f: fn(&HintHandle) = HintHandle::mark;
    f(&h);
    assert!(h.is_dirty());
}

#[allow(dead_code)]
fn _types(_: HashMap<u8, u8>, _: MemoryCursorStore, _: &dyn Clock) {}

// ---- webhook and poll give one print (HK-P7) --------------------------------------------------

use reyin_flow::{
    Delivery, DeliveryOutcome, EventSource, FlowError, FlowId, TriggerEvent, TriggerKind,
    TriggerSink,
};
use reyin_hooks::flow_glue::{EventShaper, FieldMap};
use reyin_hooks::inbound::HandOff;
use reyin_hooks::poll::HintRouter;
use reyin_hooks::testkit::{ctx, delivery};

/// The claim guard of the engine for a flow that declares `business_key: trigger.payload.order_id`
/// and a version key: the first event of a key and version is `Accepted` (a run, a print), a
/// later one with the same or an older version is `Stale`. The real guard is
/// `RunStore::begin_run_claiming`; this double stands in for it, and
/// `guard: false` is the control that shows two prints when it is missing.
struct ClaimingSink {
    guard: bool,
    version_field: &'static str,
    events: Mutex<Vec<TriggerEvent>>,
    applied: Mutex<HashMap<String, u64>>,
    outcomes: Mutex<Vec<DeliveryOutcome>>,
}

impl ClaimingSink {
    fn new(guard: bool, version_field: &'static str) -> Self {
        Self {
            guard,
            version_field,
            events: Mutex::default(),
            applied: Mutex::default(),
            outcomes: Mutex::default(),
        }
    }

    fn count(&self, o: DeliveryOutcome) -> usize {
        self.outcomes
            .lock()
            .unwrap()
            .iter()
            .filter(|x| **x == o)
            .count()
    }

    fn key_of(&self, e: &TriggerEvent) -> Option<(String, u64)> {
        let key = e.payload.get("order_id")?.as_u64()?.to_string();
        let version = e.payload.get(self.version_field)?.as_u64()?;
        Some((key, version))
    }
}

impl TriggerSink for ClaimingSink {
    fn deliver<'a>(
        &'a self,
        event: TriggerEvent,
    ) -> BoxFuture<'a, Result<Vec<Delivery>, FlowError>> {
        Box::pin(async move {
            let outcome = match self.key_of(&event) {
                None => DeliveryOutcome::Disabled,
                Some((k, v)) => {
                    let mut applied = self.applied.lock().unwrap();
                    if self.guard && applied.get(&k).is_some_and(|old| *old >= v) {
                        DeliveryOutcome::Stale
                    } else {
                        applied.insert(k, v);
                        DeliveryOutcome::Accepted
                    }
                }
            };
            self.outcomes.lock().unwrap().push(outcome);
            self.events.lock().unwrap().push(event);
            Ok(vec![Delivery::new(
                FlowId::parse("print-orders").unwrap(),
                1,
                outcome,
                Timestamp::from_millis(0),
            )])
        })
    }
}

fn shaper_for(preset: &str) -> Arc<EventShaper> {
    let presets = Presets::builtin().unwrap();
    let shaper = EventShaper::new(Arc::new(HintRouter::new()));
    shaper
        .bind(
            &conn(),
            FieldMap::from_preset(presets.get(preset).unwrap()),
            [],
        )
        .unwrap();
    Arc::new(shaper)
}

fn reconcile_config() -> PollConfig {
    PollConfig::reconcile(
        conn(),
        TriggerName::parse("orders").unwrap(),
        Topic::parse("orders/paid").unwrap(),
        300,
    )
    .unwrap()
    .with_initial_lookback(Duration::from_secs(3600))
    .unwrap()
}

/// One order by webhook and by poll, through the hand-off, into the claim guard.
async fn feed_both(
    r: &Rig,
    source: Arc<PresetPollSource>,
    body: &str,
    sink: &Arc<ClaimingSink>,
    shaper: Arc<EventShaper>,
    poll_first: bool,
) {
    let webhook = delivery("shop", "digest:abc", "w1", body.as_bytes(), 0);
    if !poll_first {
        r.store.accept(webhook.clone(), ctx(0, 100)).await.unwrap();
    }
    let out = poller(r, source, reconcile_config())
        .poll_once()
        .await
        .unwrap();
    assert_eq!(
        out.items_new, 1,
        "different listener keys: the flow decides, not the store"
    );
    if poll_first {
        r.store.accept(webhook, ctx(1, 100)).await.unwrap();
    }
    let h = HandOff::new(r.store.clone(), sink.clone(), r.clock.clone()).with_shaper(shaper);
    assert_eq!(h.run_once().await.unwrap().handed_off, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn webhook_and_poll_print_once() {
    for poll_first in [false, true] {
        let item = order(1001, "2023-11-14T22:00:00Z");
        let r = rig(fixed(orders(std::slice::from_ref(&item)))).await;
        let sink = Arc::new(ClaimingSink::new(true, "updated_at"));
        feed_both(
            &r,
            shopify_source(r.server.port),
            &item,
            &sink,
            shaper_for("shopify"),
            poll_first,
        )
        .await;

        let events = sink.events.lock().unwrap().clone();
        assert_eq!(events.len(), 2);
        let keys: Vec<_> = events.iter().map(|e| sink.key_of(e).unwrap()).collect();
        assert_eq!(keys[0], keys[1], "one business key and one version");
        assert_eq!((keys[0].0.as_str(), keys[0].1), ("1001", 1_699_999_200));
        assert!(
            events.iter().all(
                |e| e.kind == TriggerKind::Webhook && e.topic.as_deref() == Some("orders/paid")
            )
        );
        assert!(
            events
                .iter()
                .all(|e| matches!(&e.source, EventSource::Connection(a) if a.as_str() == "shop"))
        );
        assert!(events.iter().all(|e| e.untrusted_values));
        assert!(
            events
                .iter()
                .all(|e| e.payload.get("order_name").is_some() && e.payload.get("id").is_none())
        );
        assert_eq!(events[0].payload, events[1].payload);
        // One print: exactly one accepted claim, the other event is stale.
        assert_eq!(sink.count(DeliveryOutcome::Accepted), 1);
        assert_eq!(sink.count(DeliveryOutcome::Stale), 1);
        assert_eq!(sink.applied.lock().unwrap().len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_guard_the_same_two_events_print_twice() {
    // The control of `webhook_and_poll_print_once`: the assertions there fail without the guard.
    let item = order(1001, "2023-11-14T22:00:00Z");
    let r = rig(fixed(orders(std::slice::from_ref(&item)))).await;
    let sink = Arc::new(ClaimingSink::new(false, "updated_at"));
    feed_both(
        &r,
        shopify_source(r.server.port),
        &item,
        &sink,
        shaper_for("shopify"),
        false,
    )
    .await;
    assert_eq!(sink.count(DeliveryOutcome::Accepted), 2);
    assert_eq!(sink.count(DeliveryOutcome::Stale), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn woocommerce_webhook_and_poll_print_once_with_ordered_versions() {
    // `date_modified_gmt` has no offset: the glue reads it as UTC and the flow gets an integer.
    let woo = |id: u64, ts: &str| {
        format!(r#"{{"id":{id},"status":"processing","total":"1.00","date_modified_gmt":"{ts}"}}"#)
    };
    let item = woo(55, "2023-11-14T22:00:00");
    let r = rig(fixed(format!("[{item}]"))).await;
    let sink = Arc::new(ClaimingSink::new(true, "modified"));
    feed_both(
        &r,
        woo_source(r.server.port),
        &item,
        &sink,
        shaper_for("woocommerce"),
        false,
    )
    .await;
    let events = sink.events.lock().unwrap().clone();
    assert_eq!(events[0].payload["modified"], 1_699_999_200);
    assert_eq!(events[0].payload, events[1].payload);
    assert_eq!(sink.count(DeliveryOutcome::Accepted), 1);
    assert_eq!(sink.count(DeliveryOutcome::Stale), 1);
    // An older update that arrives later is stale: RR-11 ordering works for WooCommerce.
    let old = woo(55, "2023-11-14T21:00:00");
    r.store
        .accept(
            delivery("shop", "digest:old", "w9", old.as_bytes(), 5),
            ctx(5, 100),
        )
        .await
        .unwrap();
    HandOff::new(r.store.clone(), sink.clone(), r.clock.clone())
        .with_shaper(shaper_for("woocommerce"))
        .run_once()
        .await
        .unwrap();
    assert_eq!(sink.count(DeliveryOutcome::Accepted), 1);
    assert_eq!(sink.count(DeliveryOutcome::Stale), 2);
    // A newer one runs.
    let newer = woo(55, "2023-11-14T23:00:00");
    r.store
        .accept(
            delivery("shop", "digest:new", "w10", newer.as_bytes(), 6),
            ctx(6, 100),
        )
        .await
        .unwrap();
    HandOff::new(r.store.clone(), sink.clone(), r.clock.clone())
        .with_shaper(shaper_for("woocommerce"))
        .run_once()
        .await
        .unwrap();
    assert_eq!(sink.count(DeliveryOutcome::Accepted), 2);
}

// ---- cursor semantics -----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn newest_first_pages_still_advance_the_cursor() {
    // Page 1 has the newest item, the last page only items older than the cursor (overlap).
    let port = Arc::new(AtomicUsize::new(0));
    let p2 = port.clone();
    let h: Handler = Arc::new(move |i, _| {
        if i == 0 {
            let p = p2.load(Ordering::SeqCst);
            let l = format!(
                r#"<https://shop.example:{p}/admin/api/2024-10/orders.json?page_info=N2&limit=50>; rel="next""#
            );
            json_link(&orders(&[order(1, "2023-11-14T22:10:00Z")]), &l)
        } else {
            json(&orders(&[order(2, "2023-11-14T21:10:00Z")]))
        }
    });
    let r = rig(h).await;
    port.store(r.server.port as usize, Ordering::SeqCst);
    let out = poller(&r, shopify_source(r.server.port), base_config())
        .poll_once()
        .await
        .unwrap();
    assert_eq!((out.pages, out.items_new), (2, 2));
    assert_eq!(cursor_text(&r).as_deref(), Some("2023-11-14T22:10:00Z"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_dated_ahead_cannot_move_the_cursor_into_the_future() {
    for ts in ["2023-11-15T21:13:20Z", "2023-11-14T23:13:20Z"] {
        // 23 h and 1 h ahead of the poller's clock (22:13:20).
        let r = rig(fixed(orders(&[order(1, ts)]))).await;
        let out = poller(&r, shopify_source(r.server.port), base_config())
            .poll_once()
            .await
            .unwrap();
        assert_eq!(
            (out.items_new, out.items_rejected),
            (1, 0),
            "the item itself is kept"
        );
        // The cursor stops at now plus the 60 s skew.
        assert_eq!(
            cursor_text(&r).as_deref(),
            Some("2023-11-14T22:14:20Z"),
            "{ts}"
        );
    }
    // A real order updated a little later is still listed by the next run.
    let r = rig(fixed(orders(&[order(1, "2023-11-15T21:13:20Z")]))).await;
    let p = poller(&r, shopify_source(r.server.port), base_config());
    p.poll_once().await.unwrap();
    p.poll_once().await.unwrap();
    assert!(
        r.server
            .target(1)
            .contains("updated_at_min=2023-11-14T22:09:20Z"),
        "{}",
        r.server.target(1)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn caps_hit_keep_the_cursor_and_the_oldest_backlog_is_not_reached() {
    // A newest-first backlog of five pages with caps of two pages: the run lists the newest
    // four items, leaves the cursor at its start and never reaches the oldest pages.
    let port = Arc::new(AtomicUsize::new(0));
    let p2 = port.clone();
    let h: Handler = Arc::new(move |i, _| {
        let p = p2.load(Ordering::SeqCst);
        let l = format!(
            r#"<https://shop.example:{p}/admin/api/2024-10/orders.json?page_info=N{}&limit=50>; rel="next""#,
            i % 2
        );
        let a = order(100 - 2 * (i % 2) as u64, "2023-11-14T22:00:00Z");
        let b = order(99 - 2 * (i % 2) as u64, "2023-11-14T21:59:00Z");
        json_link(&orders(&[a, b]), &l)
    });
    let r = rig(h).await;
    port.store(r.server.port as usize, Ordering::SeqCst);
    let cfg = base_config().with_caps(2, 5000).unwrap();
    let p = poller(&r, shopify_source(r.server.port), cfg);
    let out = p.poll_once().await.unwrap();
    assert_eq!(
        (out.pages, out.items_new, out.truncated, out.cursor),
        (2, 4, true, None)
    );
    assert_eq!(
        cursor_text(&r).as_deref(),
        Some("2023-11-14T21:13:20Z"),
        "only the start"
    );
    assert_eq!(r.server.count(), 2, "the third page was not asked for");
    // The next run starts from the same cursor: the same newest pages, absorbed by dedupe.
    let out = p.poll_once().await.unwrap();
    assert_eq!(
        (out.items_new, out.items_duplicate, out.truncated),
        (0, 4, true)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hint_during_an_outage_is_tried_again_after_the_backoff() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let h: Handler = Arc::new(move |_, _| {
        // First poll fine, then two failures, then fine.
        match n2.fetch_add(1, Ordering::SeqCst) {
            1 => reply("503 Service Unavailable", &[], b""),
            _ => json(&orders(&[])),
        }
    });
    let r = rig(h).await;
    let p = poller(&r, shopify_source(r.server.port), hint_config(3600, 15));
    let hint = p.control().hint().clone();
    let run = start(p);
    eventually("first poll", || r.server.count() == 1).await;
    r.clock.advance(Duration::from_secs(20));
    hint.mark();
    eventually("hint poll fails", || r.server.count() == 2).await;
    eventually("hint kept", || hint.is_dirty()).await;
    // The backoff (1 s) has passed by then; the coalescing interval (15 s) is what holds it.
    r.clock.advance(Duration::from_secs(15));
    eventually("hint tried again", || r.server.count() == 3).await;
    assert!(!hint.is_dirty());
    run.stop().await;
}

#[test]
fn page_pagination_needs_a_page_parameter() {
    let mut poll = Presets::builtin()
        .unwrap()
        .get("woocommerce")
        .unwrap()
        .poll()
        .unwrap()
        .clone();
    poll.page_param = None;
    let ep = PollEndpoint::new("a.example", None, None).unwrap();
    assert!(PresetPollSource::new(conn(), ep, poll).is_err());
}

/// The host's `hooks.poll_now`: a requested run starts without the clock moving and
/// two requests before it starts are one run.
#[tokio::test(flavor = "multi_thread")]
async fn request_now_runs_once_and_coalesces() {
    let r = rig(quiet()).await;
    let p = poller(&r, shopify_source(r.server.port), base_config());
    let control = p.control();
    let run = start(p);
    eventually("first poll", || r.server.count() == 1).await;
    settle().await;
    // The clock has not moved: nothing is due.
    assert_eq!(r.server.count(), 1);
    assert!(!control.now_pending());
    assert!(control.request_now(), "a new request");
    assert!(!control.request_now(), "a second request joins the first");
    eventually("the requested poll", || r.server.count() == 2).await;
    settle().await;
    assert_eq!(r.server.count(), 2, "two requests, one run");
    assert!(!control.now_pending(), "the run answered the request");
    run.stop().await;
}
