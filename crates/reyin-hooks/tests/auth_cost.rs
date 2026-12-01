//! WH-13: a failed authentication costs the same work whether the connection name
//! exists or not, so response time says nothing about which names are configured. The work
//! is two MACs over the body, real and dummy together (a secret set holds one or two values),
//! and the probe counts the dummy ones. Alone in its binary: the counter is process-wide.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use reyin_hooks::probe::dummy_macs;

const CT: (&str, &str) = ("Content-Type", "application/json");

/// The counter is process-wide: the tests of this file take turns.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn dummies_for(addr: std::net::SocketAddr, bytes: &[u8]) -> u64 {
    let before = dummy_macs();
    let resp = raw(addr, bytes).await;
    assert_eq!(status(&resp), 401, "{}", String::from_utf8_lossy(&resp));
    dummy_macs() - before
}

#[tokio::test]
async fn every_authentication_failure_costs_two_macs() {
    let _turn = TURN.lock().await;
    let mut cfg = base_config();
    cfg.limits.source_burst = 10_000;
    cfg.limits.route_burst = 10_000;
    cfg.limits.route_rate_per_min = 10_000;
    cfg.limits.auth_fail_threshold = 10_000;
    let (r, _store, _) = start(cfg).await;
    let body = br#"{"id":1}"#;

    // A name that is not configured: two dummy MACs.
    let ghost = shopify("/hooks/ghost", body, SHOP_SECRET, "i", "orders/paid");
    assert_eq!(dummies_for(r.addr, &ghost).await, 2, "unknown name");

    // A configured name, wrong signature: one real MAC (one secret value) and one dummy.
    let wrong = shopify(
        "/hooks/shop",
        body,
        b"another-secret-value",
        "i",
        "orders/paid",
    );
    assert_eq!(dummies_for(r.addr, &wrong).await, 1, "wrong signature");

    // A configured name, no signature header: refused before any MAC, so two dummies.
    let none = req(
        "POST",
        "/hooks/shop",
        &[CT, ("X-Shopify-Topic", "orders/paid")],
        body,
    );
    assert_eq!(dummies_for(r.addr, &none).await, 2, "missing signature");

    // A configured name with a garbled signature value.
    let garbled = req(
        "POST",
        "/hooks/shop",
        &[
            CT,
            ("X-Shopify-Topic", "orders/paid"),
            ("X-Shopify-Hmac-Sha256", "!!not-base64!!"),
        ],
        body,
    );
    assert_eq!(dummies_for(r.addr, &garbled).await, 2, "garbled signature");

    // A hint route reached without its token is answered like an unknown name.
    let bare = req("POST", "/hooks/hintconn", &[CT], body);
    assert_eq!(
        dummies_for(r.addr, &bare).await,
        2,
        "hint route without token"
    );

    // A good delivery computes no dummy.
    let before = dummy_macs();
    let ok = raw(
        r.addr,
        &shopify("/hooks/shop", body, SHOP_SECRET, "i", "orders/paid"),
    )
    .await;
    assert_eq!(status(&ok), 200);
    assert_eq!(dummy_macs(), before);
}

// The response to an unknown name and to a configured one is the same bytes, and neither
// answers 429 before the signature is checked (a bare path is never charged by name).
#[tokio::test]
async fn no_429_before_authentication_on_a_bare_path() {
    let _turn = TURN.lock().await;
    let mut cfg = base_config();
    cfg.limits.route_burst = 2;
    cfg.limits.route_rate_per_min = 1;
    cfg.limits.source_burst = 10_000;
    cfg.limits.auth_fail_threshold = 10_000;
    let (r, _store, _) = start(cfg).await;
    let mut known = Vec::new();
    let mut unknown = Vec::new();
    for i in 0..8 {
        let id = format!("{i}");
        known.push(
            raw(
                r.addr,
                &shopify("/hooks/shop", b"{}", b"another-secret-value", &id, "t"),
            )
            .await,
        );
        unknown.push(
            raw(
                r.addr,
                &shopify("/hooks/ghost", b"{}", b"another-secret-value", &id, "t"),
            )
            .await,
        );
    }
    for resp in known.iter().chain(unknown.iter()) {
        assert_eq!(status(resp), 401);
    }
    assert_eq!(known[0], unknown[0], "byte-equal answers");
}

// P-L3: a known name reads its secret before the MACs; an unknown name must do the
// same store work, so a small body on loopback shows no file-read timing difference. The cache
// reads once per refresh interval for a known name, and the decoy once per interval too.
#[tokio::test]
async fn known_and_unknown_name_do_equal_file_work() {
    let _turn = TURN.lock().await;
    let body = br#"{"id":1}"#;
    let mut work = Vec::new();
    for (path, secret) in [
        ("/hooks/ghost", SHOP_SECRET),
        ("/hooks/shop", b"another-secret-value".as_slice()),
    ] {
        let mut cfg = base_config();
        cfg.limits.source_burst = 10_000;
        cfg.limits.route_burst = 10_000;
        cfg.limits.route_rate_per_min = 10_000;
        cfg.limits.auth_fail_threshold = 10_000;
        let (r, _store, secrets) = start(cfg).await;
        assert_eq!(secrets.store_work(), 0, "{path}: nothing before a request");
        for i in 0..4 {
            let bytes = shopify(path, body, secret, &format!("i{i}"), "orders/paid");
            assert_eq!(status(&raw(r.addr, &bytes).await), 401, "{path}");
        }
        work.push(secrets.store_work());
    }
    assert_eq!(
        work,
        vec![1, 1],
        "one store read per interval, known or not"
    );
}
