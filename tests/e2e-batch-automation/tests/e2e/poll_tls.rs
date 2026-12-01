// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The reconcile poll against the fake platform, and the TLS listener.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reyin_e2e_batch_automation::platform::{json_ok, lists_with, orders_list};
use reyin_e2e_batch_automation::*;
use serde_json::json;

use crate::m6::SETTLE;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn poll_and_webhook_item_prints_once() {
    // Poll first, webhook second: the polled order runs, the signed delivery of the same order
    // (same business key and version) is the duplicate.
    let handler = lists_with(POLL_SECRET, orders_list(&[order_rev(1)]));
    let w = World::start(Options {
        platform: Some(handler),
        auto_start: true,
        ..Options::default()
    })
    .await;
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    // Positive control: the poll reached the platform, with the API credential only.
    let p = w.platform.as_ref().unwrap();
    assert!(p.count() >= 1);
    assert!(
        p.head(0)
            .to_ascii_lowercase()
            .contains(&POLL_SECRET.to_ascii_lowercase())
    );
    assert!(
        !p.head(0).contains(SECRET),
        "the webhook secret never goes to the platform"
    );
    assert_eq!(w.shop().deliver("wh-1", &order_rev(1)).await.status(), 200);
    w.drained().await;
    assert_eq!(w.history(EXAMPLE_ID).await.len(), 1, "one order, one run");
    w.expect_labels(1, SETTLE).await.unwrap();
    w.finish().await;

    // Webhook first, poll second (`hooks.poll_now` over the socket).
    let served = Arc::new(AtomicBool::new(false));
    let s2 = Arc::clone(&served);
    let body = orders_list(&[order_rev(1)]);
    let handler: Handler = Arc::new(move |_, _| {
        if s2.load(Ordering::SeqCst) {
            json_ok(&body)
        } else {
            json_ok(&orders_list(&[]))
        }
    });
    let w = World::start(Options {
        platform: Some(handler),
        auto_start: true,
        ..Options::default()
    })
    .await;
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;
    eventually("the first poll", 20, || {
        w.platform.as_ref().unwrap().count() >= 1
    })
    .await;
    assert_eq!(w.shop().deliver("wh-1", &order_rev(1)).await.status(), 200);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    served.store(true, Ordering::SeqCst);
    let n = w.platform.as_ref().unwrap().count();
    w.mutate(
        "hooks.poll_now",
        json!({"connection": "shop", "topic": "orders/paid"}),
    )
    .await;
    eventually("the second poll", 20, || {
        w.platform.as_ref().unwrap().count() > n
    })
    .await;
    w.drained().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(w.history(EXAMPLE_ID).await.len(), 1, "one order, one run");
    w.expect_labels(1, SETTLE).await.unwrap();
    w.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_listener_starts_and_refuses_plaintext_and_tls12() {
    let w = World::start(Options {
        tls: true,
        auto_start: true,
        ..Options::default()
    })
    .await;
    let st = w.ok("hooks.status", json!({})).await;
    assert_eq!(
        st["listener"]["tls"],
        json!(true),
        "hooks.status tells the truth: {st}"
    );
    let shop = w.shop();
    // TLS 1.3 works end to end: a signed delivery over TLS prints once.
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;
    assert_eq!(shop.deliver("t-1", &order_rev(1)).await.status(), 200);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    // Plaintext on the TLS port: closed without a reply, and nothing prints.
    let plain = Shop {
        connector: None,
        ..shop.clone()
    };
    let req = shop::request("shop", &order_rev(2), "t-plain", SECRET, "127.0.0.1");
    assert!(
        plain.send(&req).await.0.is_empty(),
        "plaintext gets no reply"
    );
    assert!(
        plain
            .send(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .0
            .is_empty()
    );
    // A hand-written TLS 1.2 ClientHello gets no ServerHello (only an alert or a close).
    let reply = raw(shop.addr, &tls12_client_hello()).await;
    assert_ne!(
        reply.first(),
        Some(&0x16),
        "a TLS 1.2 ClientHello must not get a ServerHello"
    );
    w.drained().await;
    assert_eq!(
        w.history(EXAMPLE_ID).await.len(),
        1,
        "neither refused attempt made a run"
    );
    w.expect_labels(1, SETTLE).await.unwrap();
    // The refusals were counted, not hidden.
    let st = w.ok("hooks.status", json!({})).await;
    assert!(st["tls_handshake_failures"].as_u64().unwrap() >= 1, "{st}");
    w.finish().await;
}

/// A TLS 1.2 ClientHello (no `supported_versions`; ECDSA P-256 suite; the groups and signature
/// algorithms the throwaway certificate needs). A server that allowed TLS 1.2 would answer it
/// with a ServerHello.
fn tls12_client_hello() -> Vec<u8> {
    let mut hello = vec![0x03, 0x03];
    hello.extend_from_slice(&[7u8; 32]);
    hello.push(0);
    hello.extend_from_slice(&[0x00, 0x02, 0xc0, 0x2b]);
    hello.extend_from_slice(&[0x01, 0x00]);
    hello.extend_from_slice(&[0x00, 0x10]);
    hello.extend_from_slice(&[0x00, 0x0a, 0x00, 0x04, 0x00, 0x02, 0x00, 0x17]);
    hello.extend_from_slice(&[0x00, 0x0d, 0x00, 0x04, 0x00, 0x02, 0x04, 0x03]);
    let mut handshake = vec![0x01, 0x00, 0x00, u8::try_from(hello.len()).unwrap()];
    handshake.extend_from_slice(&hello);
    let mut record = vec![
        0x16,
        0x03,
        0x01,
        0x00,
        u8::try_from(handshake.len()).unwrap(),
    ];
    record.extend_from_slice(&handshake);
    record
}

async fn raw(addr: std::net::SocketAddr, bytes: &[u8]) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let _ = s.write_all(bytes).await;
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    out
}
