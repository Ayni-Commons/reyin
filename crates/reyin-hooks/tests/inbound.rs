//! The inbound listener over real loopback sockets: routes, the uniform 401, the
//! durable accept, hints, limits and hostile input. No network beyond loopback.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use reyin_flow::testing::ManualClock;
use reyin_flow::{BoxFuture, Timestamp};
use reyin_hooks::inbound::{
    AcceptContext, Accepted, DeliveryKind, DeliveryState, DeliveryStore, Exposure, InboundDelivery,
    MemoryStore, RejectClass, StoreError, StoredDelivery,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use common::*;

const CT: (&str, &str) = ("Content-Type", "application/json");

fn rejected(r: &Running, c: &str, class: RejectClass) -> u64 {
    r.listener
        .status()
        .connections
        .get(&conn(c))
        .and_then(|s| s.rejected.get(&class).copied())
        .unwrap_or(0)
}

fn open_limits(cfg: &mut reyin_hooks::inbound::InboundConfig) {
    cfg.limits.route_burst = 10_000;
    cfg.limits.route_rate_per_min = 10_000;
    cfg.limits.source_burst = 10_000;
}

// ---- routes (HK-I1, WH-12) -------------------------------------------------------------------

#[tokio::test]
async fn routes_closed() {
    let (r, store, _) = start(base_config()).await;
    for path in [
        "/",
        "/control",
        "/hooks",
        "/hooks/",
        "/hooks/shop/",
        "/hooks/Shop",
        "/ipp/print",
        "/hooks/shop/a/b",
        "/hooks/shop?x=1",
        "/healthz/x",
        "/hooks/%73hop",
    ] {
        let resp = raw(r.addr, &req("POST", path, &[CT], b"{}")).await;
        assert_eq!(status(&resp), 404, "{path}");
    }
    let resp = raw(r.addr, &req("GET", "/hooks/shop", &[], b"")).await;
    assert_eq!(status(&resp), 405);
    assert_eq!(header(&resp, "allow").as_deref(), Some("POST"));
    let resp = raw(r.addr, &req("GET", "/healthz", &[], b"")).await;
    assert_eq!(status(&resp), 200);
    assert!(body_of(&resp).is_empty());
    let resp = raw(r.addr, &req("POST", "/healthz", &[], b"")).await;
    assert_eq!(status(&resp), 405);
    assert_eq!(pending_len(&store).await, 0);
}

#[tokio::test]
async fn reply_carries_delivery_id_only() {
    let (r, store, _) = start(base_config()).await;
    let resp = raw(r.addr, &good(br#"{"id":1}"#)).await;
    assert_eq!(status(&resp), 200);
    assert_eq!(
        header(&resp, "content-type").as_deref(),
        Some("application/json")
    );
    let body = String::from_utf8(body_of(&resp)).unwrap();
    let id = delivery_id_of(&resp);
    assert_eq!(body, format!("{{\"delivery_id\":\"{id}\"}}"));
    assert!(id.starts_with("dlv_") && id.len() == 36);
    assert_eq!(pending_len(&store).await, 1);
}

#[tokio::test]
async fn duplicate_replies_200_once_enqueued() {
    let (r, store, _) = start(base_config()).await;
    let a = raw(
        r.addr,
        &shopify(
            "/hooks/shop",
            b"{\"id\":1}",
            SHOP_SECRET,
            "A",
            "orders/paid",
        ),
    )
    .await;
    // Same body, fresh unsigned ids: one digest key (DD-3).
    let b = raw(
        r.addr,
        &shopify(
            "/hooks/shop",
            b"{\"id\":1}",
            SHOP_SECRET,
            "B",
            "orders/paid",
        ),
    )
    .await;
    let c = raw(
        r.addr,
        &shopify(
            "/hooks/shop",
            b"{\"id\":1}",
            SHOP_SECRET,
            "A",
            "orders/paid",
        ),
    )
    .await;
    for x in [&a, &b, &c] {
        assert_eq!(status(x), 200);
    }
    assert_eq!(delivery_id_of(&a), delivery_id_of(&b));
    assert_eq!(delivery_id_of(&a), delivery_id_of(&c));
    assert_eq!(pending_len(&store).await, 1);
    let s = r.listener.status();
    let st = &s.connections[&conn("shop")];
    assert_eq!((st.accepted, st.duplicate), (1, 2));
    // A different body is a different delivery.
    let d = raw(r.addr, &good(b"{\"id\":2}")).await;
    assert_ne!(delivery_id_of(&d), delivery_id_of(&a));
    assert_eq!(pending_len(&store).await, 2);
}

#[tokio::test]
async fn topic_from_verified_header_and_row_contents() {
    let (r, store, _) = start(base_config()).await;
    let body = br#"{"id":7}"#;
    let resp = raw(
        r.addr,
        &shopify("/hooks/shop", body, SHOP_SECRET, "w9", "orders/cancelled"),
    )
    .await;
    assert_eq!(status(&resp), 200);
    let rows = store.pending(10).await.unwrap();
    let d = &rows[0].delivery;
    assert_eq!(d.topic.as_str(), "orders/cancelled");
    assert_eq!(d.upstream_id.as_deref(), Some("w9"));
    assert_eq!(d.body.as_deref(), Some(&body[..]));
    assert_eq!(d.state, DeliveryState::Pending);
    assert_eq!(d.kind, DeliveryKind::Signed);
    // Signature and credential headers are not kept.
    assert!(
        d.headers
            .iter()
            .all(|(k, _)| !k.contains("hmac") && !k.contains("signature"))
    );
    assert!(
        d.headers
            .iter()
            .any(|(k, v)| k == "x-shopify-topic" && v == "orders/cancelled")
    );
    assert!(d.dedupe_key.starts_with("shop:digest:"));
    // A preset topic header is required: without it the delivery is a 401.
    let s = sig(SHOP_SECRET, body);
    let no_topic = req(
        "POST",
        "/hooks/shop",
        &[CT, ("X-Shopify-Hmac-Sha256", &s)],
        body,
    );
    assert_eq!(status(&raw(r.addr, &no_topic).await), 401);
}

// ---- hygiene and order (HK-I4, HK-I5, HK-I12) ------------------------------------------------

#[tokio::test]
async fn origin_and_host_hygiene() {
    let (r, store, secrets) = start(base_config()).await;
    let s = sig(SHOP_SECRET, b"{}");
    let with_origin = req(
        "POST",
        "/hooks/shop",
        &[
            ("Origin", "http://evil.example"),
            CT,
            ("X-Shopify-Hmac-Sha256", &s),
            ("X-Shopify-Topic", "t"),
        ],
        b"{}",
    );
    assert_eq!(status(&raw(r.addr, &with_origin).await), 403);
    let wrong_host = req(
        "POST",
        "/hooks/shop",
        &[
            ("Host", "evil.example"),
            CT,
            ("X-Shopify-Hmac-Sha256", &s),
            ("X-Shopify-Topic", "t"),
        ],
        b"{}",
    );
    assert_eq!(status(&raw(r.addr, &wrong_host).await), 403);
    // HTTP/1.0 without Host.
    let no_host = b"POST /hooks/shop HTTP/1.0\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{}";
    assert_eq!(status(&raw(r.addr, no_host).await), 403);
    // `localhost` with any port is a loopback name of the default list.
    let ok = req(
        "POST",
        "/hooks/shop",
        &[
            ("Host", "localhost:8633"),
            CT,
            ("X-Shopify-Hmac-Sha256", &s),
            ("X-Shopify-Topic", "t"),
        ],
        b"{}",
    );
    assert_eq!(status(&raw(r.addr, &ok).await), 200);
    assert_eq!(rejected(&r, "shop", RejectClass::Hygiene), 0);
    assert_eq!(
        r.listener.status().unmatched_rejected[&RejectClass::Hygiene],
        3
    );
    assert_eq!(pending_len(&store).await, 1);
    assert_eq!(secrets.reads(), 1);
}

#[tokio::test]
async fn check_order_later_stages_not_reached() {
    let (r, store, secrets) = start(base_config()).await;
    let body = b"{}";
    let s = sig(SHOP_SECRET, body);
    // Each request is turned away by an early stage, so neither the secret store nor the
    // delivery store is touched.
    let cases: Vec<(Vec<u8>, u16)> = vec![
        (req("GET", "/hooks/shop", &[], b""), 405),
        (req("POST", "/nope", &[], b""), 404),
        (
            req("POST", "/hooks/shop", &[("Origin", "x"), CT], body),
            403,
        ),
        (
            req(
                "POST",
                "/hooks/shop",
                &[
                    ("Content-Type", "text/plain"),
                    ("X-Shopify-Hmac-Sha256", &s),
                ],
                body,
            ),
            415,
        ),
        (
            req(
                "POST",
                "/hooks/shop",
                &[
                    CT,
                    ("Content-Encoding", "gzip"),
                    ("X-Shopify-Hmac-Sha256", &s),
                ],
                body,
            ),
            415,
        ),
        (
            req(
                "POST",
                "/hooks/shop",
                &[CT, ("Content-Length", "2000000")],
                b"",
            ),
            413,
        ),
        (
            req("POST", "/hooks/shop/wrongwrongwrongwrongwrong", &[CT], body),
            404,
        ),
    ];
    for (bytes, want) in cases {
        assert_eq!(status(&raw(r.addr, &bytes).await), want);
    }
    assert_eq!(
        secrets.reads(),
        0,
        "no secret read before the authentication stages"
    );
    assert_eq!(pending_len(&store).await, 0);
    // A bad signature reaches the secret store once, never the delivery store.
    let bad = shopify("/hooks/shop", body, b"another-secret-value", "x", "t");
    assert_eq!(status(&raw(r.addr, &bad).await), 401);
    assert_eq!(secrets.reads(), 1);
    assert_eq!(pending_len(&store).await, 0);
}

#[tokio::test]
async fn unauthenticated_flood_reads_store_once_per_refresh() {
    let mut cfg = base_config();
    open_limits(&mut cfg);
    let (r, _store, secrets) = start(cfg).await;
    for i in 0..30 {
        let bad = shopify(
            "/hooks/shop",
            b"{}",
            b"another-secret-value",
            &format!("{i}"),
            "t",
        );
        assert_eq!(status(&raw(r.addr, &bad).await), 401);
    }
    assert_eq!(secrets.reads(), 1);
}

// ---- uniform 401 (WH-13) ---------------------------------------------------------------------

#[tokio::test]
async fn failures_indistinguishable() {
    let mut cfg = base_config();
    // A route whose secret does not exist in the store.
    let presets = reyin_hooks::preset::Presets::builtin().unwrap();
    cfg.routes.push(
        reyin_hooks::inbound::RouteConfig::from_preset(
            conn("nosecret"),
            presets.get("shopify").unwrap(),
            reyin_flow::SecretRef::parse("missing-secret").unwrap(),
        )
        .unwrap(),
    );
    open_limits(&mut cfg);
    let (r, store, _) = start(cfg).await;
    let body = br#"{"id":1}"#;
    let good_sig = sig(SHOP_SECRET, body);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "unknown connection",
            shopify("/hooks/ghost", body, SHOP_SECRET, "i", "t"),
        ),
        (
            "bad signature",
            shopify("/hooks/shop", body, b"another-secret-value", "i", "t"),
        ),
        ("tampered body", {
            let mut v = shopify("/hooks/shop", body, SHOP_SECRET, "i", "t");
            let n = v.len();
            v[n - 2] = b'9';
            v
        }),
        (
            "no signature header",
            req("POST", "/hooks/shop", &[CT, ("X-Shopify-Topic", "t")], body),
        ),
        (
            "empty signature",
            req(
                "POST",
                "/hooks/shop",
                &[CT, ("X-Shopify-Hmac-Sha256", ""), ("X-Shopify-Topic", "t")],
                body,
            ),
        ),
        (
            "malformed signature",
            req(
                "POST",
                "/hooks/shop",
                &[
                    CT,
                    ("X-Shopify-Hmac-Sha256", "!!!"),
                    ("X-Shopify-Topic", "t"),
                ],
                body,
            ),
        ),
        (
            "duplicate signature header",
            req(
                "POST",
                "/hooks/shop",
                &[
                    CT,
                    ("X-Shopify-Hmac-Sha256", &good_sig),
                    ("X-Shopify-Hmac-Sha256", &good_sig),
                    ("X-Shopify-Topic", "t"),
                ],
                body,
            ),
        ),
        (
            "no secret set",
            shopify("/hooks/nosecret", body, SHOP_SECRET, "i", "t"),
        ),
        (
            "missing topic",
            req(
                "POST",
                "/hooks/shop",
                &[CT, ("X-Shopify-Hmac-Sha256", &good_sig)],
                body,
            ),
        ),
        (
            "hint route without token",
            req("POST", "/hooks/hintconn", &[CT], body),
        ),
        (
            "unknown connection, longest name",
            shopify(
                &format!("/hooks/{}", "g".repeat(64)),
                body,
                SHOP_SECRET,
                "i",
                "t",
            ),
        ),
    ];
    let mut first: Option<Vec<u8>> = None;
    for (name, bytes) in cases {
        let resp = raw(r.addr, &bytes).await;
        assert_eq!(status(&resp), 401, "{name}");
        assert!(body_of(&resp).is_empty(), "{name}");
        match &first {
            None => first = Some(resp),
            Some(f) => assert_eq!(&resp, f, "{name}: the full response bytes differ"),
        }
    }
    // The reply has no Date header and no detail.
    let text = String::from_utf8(first.unwrap()).unwrap();
    assert!(!text.to_ascii_lowercase().contains("date:"));
    assert!(text.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
    assert_eq!(pending_len(&store).await, 0);
    // The cause is only counted, as one class.
    assert!(rejected(&r, "shop", RejectClass::Auth) >= 7);
}

#[tokio::test]
async fn wrong_token_uniform_404() {
    let (r, store, _) = start(base_config()).await;
    let outside = raw(r.addr, &req("POST", "/nothing/here", &[CT], b"{}")).await;
    let wrong = raw(
        r.addr,
        &req(
            "POST",
            "/hooks/hintconn/WRONGtoken0123456789abcdef",
            &[CT],
            b"{}",
        ),
    )
    .await;
    let unknown = raw(
        r.addr,
        &req(
            "POST",
            "/hooks/ghost/WRONGtoken0123456789abcdef",
            &[CT],
            b"{}",
        ),
    )
    .await;
    let signed_with_token = raw(
        r.addr,
        &req("POST", &format!("/hooks/shop/{HINT_TOKEN}"), &[CT], b"{}"),
    )
    .await;
    let right_token_wrong_conn = raw(
        r.addr,
        &req("POST", &format!("/hooks/ghost/{HINT_TOKEN}"), &[CT], b"{}"),
    )
    .await;
    for x in [
        &wrong,
        &unknown,
        &signed_with_token,
        &right_token_wrong_conn,
    ] {
        assert_eq!(x, &outside);
    }
    assert_eq!(status(&outside), 404);
    assert_eq!(pending_len(&store).await, 0);
}

#[test]
fn token_compare_constant_time_structural_check() {
    // The comparison is over SHA-256 digests with a constant-time crate; no `==` on the token.
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/inbound/config.rs"
    ))
    .unwrap();
    let start = src.find("pub(crate) fn matches").unwrap();
    let body = &src[start..src[start..].find("\n    }\n").unwrap() + start];
    assert!(body.contains("ct_eq"), "{body}");
    assert!(!body.contains("=="), "{body}");
    assert!(src.contains("use subtle::ConstantTimeEq"));
}

// ---- hints (WH-18, HK-S12, HK-I13) -----------------------------------------------------------

#[tokio::test]
async fn hint_body_not_stored_and_reply_independent_of_body() {
    let (r, store, secrets) = start(base_config()).await;
    let path = format!("/hooks/hintconn/{HINT_TOKEN}");
    let bodies: [&[u8]; 4] = [
        br#"{"order":1}"#,
        b"not json at all \xff\xfe",
        b"",
        br#"{"x":"HINT-BODY-MARKER"}"#,
    ];
    let mut shapes = Vec::new();
    for b in bodies {
        let resp = raw(r.addr, &req("POST", &path, &[CT], b)).await;
        assert_eq!(status(&resp), 200);
        let id = delivery_id_of(&resp);
        shapes.push(
            String::from_utf8(resp)
                .unwrap()
                .replace(&id, "ID")
                .replace("\r\n\r\n", "|"),
        );
    }
    assert!(shapes.windows(2).all(|w| w[0] == w[1]), "{shapes:?}");
    let rows = store.pending(10).await.unwrap();
    assert_eq!(rows.len(), 4, "every hint is its own delivery");
    for row in &rows {
        let d = &row.delivery;
        assert_eq!(d.kind, DeliveryKind::Hint);
        assert!(d.body.is_none(), "hint_body_not_stored");
        assert_eq!(d.topic.as_str(), "event");
        // The token never keys dedupe and is not in the row.
        assert!(!d.dedupe_key.contains(HINT_TOKEN));
        assert!(!format!("{d:?}{:?}", d.headers).contains(HINT_TOKEN));
    }
    // A hint needs no secret.
    assert_eq!(secrets.reads(), 0);
    // The size limit still applies, to the declared length before any body is read. The body is
    // not sent: the server answers and closes with it unread, which resets the connection, and
    // on Windows a reset throws away the 413 the client has not read yet.
    let too_long = (1024 * 1024 + 1).to_string();
    let resp = raw(
        r.addr,
        &req("POST", &path, &[CT, ("Content-Length", &too_long)], b""),
    )
    .await;
    assert_eq!(status(&resp), 413);
}

/// A sender that pushes a whole oversized body must still read the 413. Known gap on Windows:
/// the listener closes with the body unread, the close resets the connection, and Windows then
/// drops the reply the sender has not read; the body is still refused unread.
#[tokio::test]
#[cfg_attr(
    windows,
    ignore = "known gap: a reset after an early 413 drops the reply on Windows"
)]
async fn an_oversized_body_sent_whole_still_reads_413() {
    let (r, _store, _secrets) = start(base_config()).await;
    let path = format!("/hooks/hintconn/{HINT_TOKEN}");
    let big = vec![b'a'; 1024 * 1024 + 1];
    let resp = raw(r.addr, &req("POST", &path, &[CT], &big)).await;
    assert_eq!(status(&resp), 413);
}

#[tokio::test]
async fn route_rate_limit_429_independent_of_existence() {
    let mut cfg = base_config();
    cfg.limits.route_burst = 3;
    cfg.limits.route_rate_per_min = 1;
    cfg.limits.read_deadline = Duration::from_millis(400);
    cfg.limits.first_byte_deadline = Duration::from_millis(200);
    let (r, store, _) = start(cfg).await;
    // A hint route and a name that is not configured are charged alike, before the body.
    for name in ["hintconn", "ghost"] {
        let mut seq = Vec::new();
        for _ in 0..5 {
            // The body is promised and never sent: a 429 is answered without reading it.
            let bytes = req(
                "POST",
                &format!("/hooks/{name}/{HINT_TOKEN}"),
                &[CT, ("Content-Length", "100")],
                b"",
            );
            let mut s = TcpStream::connect(r.addr).await.unwrap();
            s.write_all(&bytes).await.unwrap();
            let mut buf = vec![0_u8; 1024];
            let n = tokio::time::timeout(Duration::from_secs(2), s.read(&mut buf))
                .await
                .map(|x| x.unwrap_or(0))
                .unwrap_or(0);
            let resp = &buf[..n];
            seq.push(status(resp));
            if status(resp) == 429 {
                assert!(header(resp, "retry-after").is_some());
            }
        }
        // Three pass the limit (they wait for the body), two are limited at once.
        assert_eq!(
            seq.iter().filter(|s| **s == 429).count(),
            2,
            "{name}: {seq:?}"
        );
    }
    assert_eq!(pending_len(&store).await, 0);
}

#[tokio::test]
async fn unsigned_flood_does_not_lock_out_a_signed_sender() {
    // HK-I8: the route budget is spent by verified deliveries only.
    let mut cfg = base_config();
    cfg.limits.route_burst = 3;
    cfg.limits.route_rate_per_min = 1;
    cfg.limits.source_burst = 10_000;
    let (r, store, _) = start(cfg).await;
    for i in 0..40 {
        let bad = shopify(
            "/hooks/shop",
            b"{}",
            b"another-secret-value",
            &format!("{i}"),
            "t",
        );
        assert_eq!(status(&raw(r.addr, &bad).await), 401, "request {i}");
        // Unsigned and without a body, at the same rate.
        let none = req("POST", "/hooks/shop", &[CT, ("Content-Length", "2")], b"{}");
        assert_eq!(status(&raw(r.addr, &none).await), 401);
    }
    assert_eq!(status(&raw(r.addr, &good(b"{\"a\":1}")).await), 200);
    assert_eq!(rejected(&r, "shop", RejectClass::RateLimited), 0);
    // Verified deliveries do spend the budget: three pass, then 429.
    assert_eq!(status(&raw(r.addr, &good(b"{\"a\":2}")).await), 200);
    assert_eq!(status(&raw(r.addr, &good(b"{\"a\":3}")).await), 200);
    let limited = raw(r.addr, &good(b"{\"a\":4}")).await;
    assert_eq!(status(&limited), 429);
    assert!(header(&limited, "retry-after").is_some());
    assert_eq!(pending_len(&store).await, 3);
}

// ---- durable accept (HK-I7) ------------------------------------------------------------------

#[tokio::test]
async fn store_failure_replies_503_then_redelivery_is_new() {
    let (r, store, _) = start(base_config()).await;
    store.fail_next_accepts(1);
    let resp = raw(r.addr, &good(b"{\"a\":1}")).await;
    assert_eq!(status(&resp), 503);
    assert_eq!(header(&resp, "retry-after").as_deref(), Some("30"));
    assert!(body_of(&resp).is_empty());
    assert_eq!(pending_len(&store).await, 0);
    let resp = raw(r.addr, &good(b"{\"a\":1}")).await;
    assert_eq!(status(&resp), 200);
    assert_eq!(pending_len(&store).await, 1);
}

#[tokio::test]
async fn queue_full_503_before_row_but_duplicate_still_200() {
    let mut cfg = base_config();
    cfg.limits.max_pending = 1;
    let (r, store, _) = start(cfg).await;
    assert_eq!(status(&raw(r.addr, &good(b"{\"a\":1}")).await), 200);
    let full = raw(r.addr, &good(b"{\"a\":2}")).await;
    assert_eq!(status(&full), 503);
    assert!(header(&full, "retry-after").is_some());
    assert_eq!(pending_len(&store).await, 1);
    assert_eq!(status(&raw(r.addr, &good(b"{\"a\":1}")).await), 200);
}

/// A store whose accept waits until released, so a shutdown can arrive mid-request.
struct Slow {
    inner: MemoryStore,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl DeliveryStore for Slow {
    fn accept<'a>(
        &'a self,
        d: InboundDelivery,
        c: AcceptContext,
    ) -> BoxFuture<'a, Result<Accepted, StoreError>> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            self.inner.accept(d, c).await
        })
    }
    fn pending<'a>(&'a self, n: usize) -> BoxFuture<'a, Result<Vec<StoredDelivery>, StoreError>> {
        self.inner.pending(n)
    }
    fn mark_handed_off<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), StoreError>> {
        self.inner.mark_handed_off(row)
    }
}

#[tokio::test]
async fn graceful_shutdown_keeps_accepted() {
    let slow = Arc::new(Slow {
        inner: MemoryStore::new(),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let secrets = Secrets::with("shop-secret", SHOP_SECRET);
    let mut r = start_with(
        base_config(),
        secrets,
        slow.clone(),
        Arc::new(reyin_flow::SystemClock::new()),
    )
    .await;
    let addr = r.addr;
    let client = tokio::spawn(async move { raw(addr, &good(b"{\"a\":1}")).await });
    slow.entered.notified().await;
    tokio::join!(r.stop(), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        slow.release.notify_one();
    });
    let resp = client.await.unwrap();
    assert_eq!(status(&resp), 200, "the accepted delivery was answered");
    assert_eq!(slow.inner.pending(10).await.unwrap().len(), 1);
    // The listener no longer accepts.
    drop(r);
    let again = TcpStream::connect(addr).await;
    assert!(again.is_err(), "the socket is closed after the shutdown");
}

// ---- limits (HK-I6, WH-14) -------------------------------------------------------------------

#[tokio::test]
async fn exactly_cap_accepted_and_one_over_refused_with_and_without_length() {
    let mut cfg = base_config();
    cfg.limits.max_body_bytes = 4096;
    let (r, store, _) = start(cfg).await;
    let mk = |n: usize, fill: u8| {
        let mut b = br#"{"pad":""#.to_vec();
        b.resize(n - 2, fill);
        b.extend_from_slice(b"\"}");
        b
    };
    let at = mk(4096, b'a');
    assert_eq!(at.len(), 4096);
    assert_eq!(status(&raw(r.addr, &good(&at)).await), 200);
    let over = mk(4097, b'a');
    assert_eq!(status(&raw(r.addr, &good(&over)).await), 413);
    // Chunked, with no Content-Length: at the cap and one over.
    let chunked = |body: &[u8]| {
        let s = sig(SHOP_SECRET, body);
        let mut v = req(
            "POST",
            "/hooks/shop",
            &[
                CT,
                ("Transfer-Encoding", "chunked"),
                ("X-Shopify-Hmac-Sha256", &s),
                ("X-Shopify-Topic", "t"),
            ],
            b"",
        );
        for part in body.chunks(1000) {
            v.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
            v.extend_from_slice(part);
            v.extend_from_slice(b"\r\n");
        }
        v.extend_from_slice(b"0\r\n\r\n");
        v
    };
    assert_eq!(status(&raw(r.addr, &chunked(&mk(4096, b'b'))).await), 200);
    assert_eq!(status(&raw(r.addr, &chunked(&mk(4097, b'b'))).await), 413);
    assert_eq!(pending_len(&store).await, 2);
}

#[tokio::test]
async fn header_limits() {
    let mut cfg = base_config();
    open_limits(&mut cfg);
    let (r, _store, _) = start(cfg).await;
    // A header block over 16 KiB.
    let long = "a".repeat(20_000);
    let resp = raw(
        r.addr,
        &req("POST", "/hooks/shop", &[CT, ("X-Big", &long)], b"{}"),
    )
    .await;
    assert!(matches!(status(&resp), 431 | 400), "{}", status(&resp));
    // 100 headers (limit 64).
    let many: Vec<(String, String)> = (0..100)
        .map(|i| (format!("X-H{i}"), "v".to_owned()))
        .collect();
    let mut hs: Vec<(&str, &str)> = vec![CT];
    hs.extend(many.iter().map(|(a, b)| (a.as_str(), b.as_str())));
    let resp = raw(r.addr, &req("POST", "/hooks/shop", &hs, b"{}")).await;
    assert!(matches!(status(&resp), 431 | 400), "{}", status(&resp));
    // A request line over the block limit.
    let path = format!("/hooks/{}", "a".repeat(20_000));
    let resp = raw(r.addr, &req("POST", &path, &[CT], b"{}")).await;
    assert!(
        matches!(status(&resp), 431 | 414 | 400),
        "{}",
        status(&resp)
    );
    // A large signature header within the block is simply a failed verification.
    let sigh = "A".repeat(9_000);
    let resp = raw(
        r.addr,
        &req(
            "POST",
            "/hooks/shop",
            &[
                CT,
                ("X-Shopify-Hmac-Sha256", &sigh),
                ("X-Shopify-Topic", "t"),
            ],
            b"{}",
        ),
    )
    .await;
    assert_eq!(status(&resp), 401);
}

#[tokio::test]
async fn bad_request_flood_does_not_block_valid_delivery() {
    let (r, store, _) = start(base_config()).await;
    let mut tasks = Vec::new();
    for i in 0..60_u8 {
        let addr = r.addr;
        tasks.push(tokio::spawn(async move {
            let junk: Vec<u8> = (0..200_u8).map(|j| i.wrapping_add(j) | 0x80).collect();
            raw(addr, &junk).await
        }));
    }
    for t in tasks {
        let resp = t.await.unwrap();
        assert!(resp.is_empty() || status(&resp) == 400, "{}", status(&resp));
    }
    assert_eq!(status(&raw(r.addr, &good(b"{\"ok\":1}")).await), 200);
    assert_eq!(pending_len(&store).await, 1);
}

#[tokio::test]
async fn slowloris_deadlines() {
    let mut cfg = base_config();
    cfg.limits.read_deadline = Duration::from_millis(800);
    cfg.limits.first_byte_deadline = Duration::from_millis(300);
    let (r, store, _) = start(cfg).await;
    // A header block that never completes is closed by the header deadline.
    let mut s = TcpStream::connect(r.addr).await.unwrap();
    s.write_all(b"POST /hooks/shop HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Slow: ")
        .await
        .unwrap();
    let mut out = Vec::new();
    let t0 = std::time::Instant::now();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "closed by the deadline"
    );
    assert!(!out.starts_with(b"HTTP/1.1 200"));
    // A connection that sends nothing at all.
    let mut idle = TcpStream::connect(r.addr).await.unwrap();
    let t0 = std::time::Instant::now();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), idle.read_to_end(&mut buf)).await;
    assert!(t0.elapsed() < Duration::from_secs(3));
    // A body that trickles: 408.
    let mut s = TcpStream::connect(r.addr).await.unwrap();
    s.write_all(&req(
        "POST",
        "/hooks/shop",
        &[CT, ("Content-Length", "50")],
        b"{",
    ))
    .await
    .unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    assert_eq!(status(&out), 408);
    assert_eq!(pending_len(&store).await, 0);
    // The listener still works.
    assert_eq!(status(&raw(r.addr, &good(b"{}")).await), 200);
}

#[tokio::test]
async fn connection_cap_closes_without_reply() {
    let mut cfg = base_config();
    cfg.limits.max_connections = 2;
    let (r, _store, _) = start(cfg).await;
    let _a = TcpStream::connect(r.addr).await.unwrap();
    let _b = TcpStream::connect(r.addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut c = TcpStream::connect(r.addr).await.unwrap();
    let mut buf = [0_u8; 16];
    let n = tokio::time::timeout(Duration::from_secs(2), c.read(&mut buf))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n, 0, "closed without a reply");
    assert!(r.listener.status().connections_refused >= 1);
}

// ---- sources, tunnel and penalty (HK-I6, HK-I8) ---------------------------------------------

fn tunnel_config() -> reyin_hooks::inbound::InboundConfig {
    let mut cfg = base_config();
    cfg.exposure = Exposure::Tunnel;
    cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    cfg.source_ip_header = Some("x-forwarded-for".to_owned());
    cfg.allowed_hosts = vec!["127.0.0.1".to_owned()];
    cfg.limits.auth_fail_threshold = 3;
    open_limits(&mut cfg);
    cfg
}

fn bad_from(ip: &str) -> Vec<u8> {
    let s = sig(b"another-secret-value", b"{}");
    req(
        "POST",
        "/hooks/shop",
        &[
            CT,
            ("X-Shopify-Hmac-Sha256", &s),
            ("X-Shopify-Topic", "t"),
            ("X-Forwarded-For", ip),
        ],
        b"{}",
    )
}

fn good_from(ip: &str, body: &[u8]) -> Vec<u8> {
    let s = sig(SHOP_SECRET, body);
    req(
        "POST",
        "/hooks/shop",
        &[
            CT,
            ("X-Shopify-Hmac-Sha256", &s),
            ("X-Shopify-Topic", "t"),
            ("X-Forwarded-For", ip),
        ],
        body,
    )
}

#[tokio::test]
async fn auth_fail_penalty_per_source_then_expires() {
    let clock = ManualClock::new(Timestamp::from_millis(1_700_000_000_000));
    let store = Arc::new(MemoryStore::new());
    let r = start_with(
        tunnel_config(),
        Secrets::with("shop-secret", SHOP_SECRET),
        store.clone(),
        Arc::new(clock.clone()),
    )
    .await;
    for _ in 0..3 {
        assert_eq!(status(&raw(r.addr, &bad_from("203.0.113.9")).await), 401);
    }
    // The penalised source gets 429 even with a valid delivery.
    let resp = raw(r.addr, &good_from("203.0.113.9", b"{\"a\":1}")).await;
    assert_eq!(status(&resp), 429);
    assert!(header(&resp, "retry-after").is_some());
    // Another source is not affected (the source comes from a trusted proxy's header).
    assert_eq!(
        status(&raw(r.addr, &good_from("203.0.113.10", b"{\"a\":2}")).await),
        200
    );
    // A forged left-hand entry does not help: the right-most untrusted address is used.
    assert_eq!(
        status(
            &raw(
                r.addr,
                &good_from("198.51.100.1, 203.0.113.9", b"{\"a\":3}")
            )
            .await
        ),
        429
    );
    clock.advance(Duration::from_secs(301));
    assert_eq!(
        status(&raw(r.addr, &good_from("203.0.113.9", b"{\"a\":4}")).await),
        200
    );
    assert_eq!(pending_len(&store).await, 2);
}

#[tokio::test]
async fn local_exposure_has_no_per_source_penalty() {
    let mut cfg = base_config();
    cfg.limits.auth_fail_threshold = 3;
    open_limits(&mut cfg);
    let (r, store, _) = start(cfg).await;
    for _ in 0..8 {
        assert_eq!(status(&raw(r.addr, &bad_from("203.0.113.9")).await), 401);
    }
    assert_eq!(status(&raw(r.addr, &good(b"{\"a\":1}")).await), 200);
    assert_eq!(pending_len(&store).await, 1);
}

#[tokio::test]
async fn unknowable_source_disables_penalty() {
    let (r, store, _) = start(tunnel_config()).await;
    // The proxy sends no source header: no source, so no penalty and no per-source limit.
    let s = sig(b"another-secret-value", b"{}");
    let bad = req(
        "POST",
        "/hooks/shop",
        &[CT, ("X-Shopify-Hmac-Sha256", &s), ("X-Shopify-Topic", "t")],
        b"{}",
    );
    for _ in 0..8 {
        assert_eq!(status(&raw(r.addr, &bad).await), 401);
    }
    let s = sig(SHOP_SECRET, b"{\"a\":1}");
    let ok = req(
        "POST",
        "/hooks/shop",
        &[CT, ("X-Shopify-Hmac-Sha256", &s), ("X-Shopify-Topic", "t")],
        b"{\"a\":1}",
    );
    assert_eq!(status(&raw(r.addr, &ok).await), 200);
    assert_eq!(pending_len(&store).await, 1);
}

#[tokio::test]
async fn source_rate_limit_429() {
    let mut cfg = tunnel_config();
    cfg.limits.source_rate_per_sec = 1;
    cfg.limits.source_burst = 2;
    let clock = ManualClock::new(Timestamp::from_millis(1_700_000_000_000));
    let store = Arc::new(MemoryStore::new());
    let r = start_with(
        cfg,
        Secrets::with("shop-secret", SHOP_SECRET),
        store,
        Arc::new(clock.clone()),
    )
    .await;
    let mut seq = Vec::new();
    for i in 0..4 {
        let b = format!("{{\"i\":{i}}}");
        seq.push(status(
            &raw(r.addr, &good_from("203.0.113.9", b.as_bytes())).await,
        ));
    }
    assert_eq!(seq, [200, 200, 429, 429]);
    clock.advance(Duration::from_secs(2));
    assert_eq!(
        status(&raw(r.addr, &good_from("203.0.113.9", b"{\"i\":9}")).await),
        200
    );
}

// ---- hostile input ---------------------------------------------------------------------------

#[tokio::test]
async fn smuggling_and_framing() {
    let (r, store, _) = start(base_config()).await;
    let body = br#"{"a":1}"#;
    let s = sig(SHOP_SECRET, body);
    let base = |extra: &[(&'static str, &'static str)]| {
        let mut h: Vec<(&str, &str)> = vec![
            CT,
            ("X-Shopify-Hmac-Sha256", s.as_str()),
            ("X-Shopify-Topic", "t"),
        ];
        h.extend_from_slice(extra);
        h
    };
    // Two Content-Length headers that disagree are refused (equal ones are one value).
    let r1 = raw(
        r.addr,
        &req(
            "POST",
            "/hooks/shop",
            &base(&[("Content-Length", "7"), ("Content-Length", "8")]),
            body,
        ),
    )
    .await;
    assert_eq!(status(&r1), 400);
    // Content-Length and Transfer-Encoding together, followed by a second request.
    let smuggled = {
        let second = good(b"{\"smuggled\":1}");
        let mut v = format!("POST /hooks/shop HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nX-Shopify-Hmac-Sha256: {s}\r\nX-Shopify-Topic: t\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n").into_bytes();
        v.extend_from_slice(&second);
        v
    };
    let r2 = raw(r.addr, &smuggled).await;
    assert!(
        String::from_utf8_lossy(&r2).matches("HTTP/1.1 ").count() <= 1,
        "one request per connection"
    );
    // Two pipelined requests: only the first is served.
    let mut piped = good(b"{\"p\":1}");
    piped.extend_from_slice(&good(b"{\"p\":2}"));
    let r3 = raw(r.addr, &piped).await;
    assert_eq!(String::from_utf8_lossy(&r3).matches("HTTP/1.1 ").count(), 1);
    let rows = store.pending(10).await.unwrap();
    for needle in [&b"{\"smuggled\":1}"[..], &b"{\"p\":2}"[..]] {
        assert!(
            rows.iter()
                .all(|d| d.delivery.body.as_deref() != Some(needle))
        );
    }
    // Content-Encoding other than identity: 415, before verification.
    let r4 = raw(
        r.addr,
        &req(
            "POST",
            "/hooks/shop",
            &base(&[("Content-Encoding", "gzip")]),
            body,
        ),
    )
    .await;
    assert_eq!(status(&r4), 415);
    let r5 = raw(
        r.addr,
        &req(
            "POST",
            "/hooks/shop",
            &base(&[("Content-Encoding", "identity")]),
            body,
        ),
    )
    .await;
    assert_eq!(status(&r5), 200);
    // Absolute-form target and obsolete line folding.
    let abs = b"POST http://127.0.0.1/hooks/shop HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n";
    assert!(matches!(status(&raw(r.addr, abs).await), 400 | 404));
    let fold = b"POST /hooks/shop HTTP/1.1\r\nHost: 127.0.0.1\r\nX-A: b\r\n c\r\nContent-Length: 0\r\n\r\n";
    let rf = raw(r.addr, fold).await;
    assert!(rf.is_empty() || status(&rf) == 400);
    let bad =
        b"POST /hooks/shop HTTP/1.1\r\nHost: 127.0.0.1\r\nX A: b\r\nContent-Length: 0\r\n\r\n";
    let rb = raw(r.addr, bad).await;
    assert!(rb.is_empty() || status(&rb) == 400);
}

// ---- retention through the listener (DD-2, WH-10) --------------------------------------------

#[tokio::test]
async fn dedupe_ttl_through_the_listener() {
    let clock = ManualClock::new(Timestamp::from_millis(1_700_000_000_000));
    let store = Arc::new(MemoryStore::new());
    let r = start_with(
        base_config(),
        Secrets::with("shop-secret", SHOP_SECRET),
        store.clone(),
        Arc::new(clock.clone()),
    )
    .await;
    let a = raw(r.addr, &good(b"{\"a\":1}")).await;
    let b = raw(r.addr, &good(b"{\"a\":1}")).await;
    assert_eq!(delivery_id_of(&a), delivery_id_of(&b));
    clock.advance(Duration::from_secs(7 * 24 * 3600 + 1));
    let c = raw(r.addr, &good(b"{\"a\":1}")).await;
    assert_eq!(status(&c), 200);
    assert_ne!(
        delivery_id_of(&c),
        delivery_id_of(&a),
        "DD-2: new again after the TTL"
    );
}
