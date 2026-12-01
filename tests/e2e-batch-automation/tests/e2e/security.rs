// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Refusals and the kill switches: nothing prints that a person did not allow.

use std::time::Duration;

use reyin_e2e_batch_automation::world::SECRET2;
use reyin_e2e_batch_automation::*;
use serde_json::json;

use crate::m6::SETTLE;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsigned_and_misdirected_deliveries_print_nothing() {
    let w = World::start(Options {
        auto_start: true,
        second_connection: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;
    let body = order_rev(1);

    // Every refusal is the same bytes: a wrong signature, no signature, a signature of the other
    // connection's secret on this connection's route, an unknown connection name, a body that
    // is not JSON under a valid signature of an unknown name.
    let no_sig = request_without_signature("shop", &body);
    let answers = vec![
        shop.deliver_as(
            "shop",
            "WRONG-SECRET-0123456789-abcdefghijklmnopqrstuv",
            "u1",
            &body,
        )
        .await,
        shop.send(&no_sig).await,
        shop.deliver_as("shop", SECRET2, "u2", &body).await,
        shop.deliver_as("ghost", SECRET, "u3", &body).await,
        shop.deliver_as("shop2", SECRET, "u4", &body).await,
    ];
    for a in &answers {
        assert_eq!(a.status(), 401);
    }
    uniform(&answers).unwrap();
    w.expect_labels(0, SETTLE).await.unwrap();
    assert!(w.history(EXAMPLE_ID).await.is_empty());

    // A delivery that is validly signed for the other connection reaches no flow: that
    // connection has none bound, so nothing prints (the misdirection fails closed).
    assert_eq!(
        shop.deliver_as("shop2", SECRET2, "m1", &body)
            .await
            .status(),
        200
    );
    w.drained().await;
    assert!(w.history(EXAMPLE_ID).await.is_empty());
    w.expect_labels(0, SETTLE).await.unwrap();

    // Positive control: the right signature on the right route prints once.
    assert_eq!(shop.deliver("ok-1", &body).await.status(), 200);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    w.finish().await;
}

fn request_without_signature(name: &str, body: &str) -> Vec<u8> {
    let mut out = format!(
        "POST /hooks/{name} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         X-Shopify-Webhook-Id: nosig\r\nX-Shopify-Topic: orders/paid\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_stops_printing_and_records_deliveries() {
    let w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;
    // Pausing needs no confirmation (the kill switch is easy to use).
    w.ok("automation.pause", json!({})).await;
    assert_eq!(
        shop.deliver("p-1", &order_rev(1)).await.status(),
        200,
        "a paused delivery is recorded"
    );
    stays(
        Duration::from_millis(800),
        "nothing prints while paused",
        || w.labels() == 0,
    )
    .await;
    assert!(
        w.history(EXAMPLE_ID).await.is_empty(),
        "no run starts while paused"
    );
    assert_eq!(
        w.pending_deliveries().await,
        1,
        "the delivery stays pending, its body kept"
    );
    // Resume is a person's act: without the confirmation nothing changes.
    assert_eq!(w.code("automation.resume", json!({})).await, -32602);
    assert_eq!(
        w.code("automation.resume", json!({"confirm": false})).await,
        -32602
    );
    stays(Duration::from_millis(300), "still paused", || {
        w.labels() == 0
    })
    .await;
    // A pause survives a restart (a restart never starts printing again by itself).
    let mut w = w;
    w.restart().await;
    stays(
        Duration::from_millis(500),
        "still paused after the restart",
        || w.labels() == 0,
    )
    .await;
    // The positive control: the confirmed resume prints the recorded delivery once.
    w.ok("automation.resume", json!({"confirm": true})).await;
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    w.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quarantine_release_roundtrip() {
    let w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;
    let q = w
        .mutate("connection.quarantine", json!({"connection": "shop"}))
        .await;
    assert_eq!(q["quarantined"], true);
    assert_eq!(
        shop.deliver("q-1", &order_rev(1)).await.status(),
        200,
        "recorded"
    );
    w.drained().await;
    assert!(
        w.history(EXAMPLE_ID).await.is_empty(),
        "a quarantined connection prints nothing"
    );
    w.expect_labels(0, SETTLE).await.unwrap();
    // The delivery was recorded as dropped (quarantined), and is not replayed by the release.
    let states: Vec<_> = w
        .deliveries()
        .await
        .iter()
        .map(|d| d["state"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(states, vec!["dropped_quarantined"]);
    // Release needs the confirmation, and a known connection.
    assert_eq!(
        w.code("connection.release", json!({"connection": "shop"}))
            .await,
        -32602
    );
    assert_eq!(
        w.code(
            "connection.release",
            json!({"connection": "ghost", "confirm": true})
        )
        .await,
        -32010
    );
    w.mutate(
        "connection.release",
        json!({"connection": "shop", "confirm": true}),
    )
    .await;
    w.drained().await;
    w.expect_labels(0, SETTLE).await.unwrap();
    // A new order after the release prints once.
    assert_eq!(
        shop.deliver("q-2", &order_with_id(9100)).await.status(),
        200
    );
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    w.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn purge_drops_pending_and_clears_bodies() {
    const BODY_CANARY: &str = "E2E-PURGE-BODY-CANARY-7731";
    let mut w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;
    w.ok("automation.pause", json!({})).await;
    assert_eq!(
        shop.deliver("pg-1", &order_with_note(BODY_CANARY))
            .await
            .status(),
        200
    );
    assert_eq!(w.pending_deliveries().await, 1);
    // Positive control: while the row is pending, its body is in the data directory.
    assert!(
        !scan::hits(&w.data, BODY_CANARY, &[w.data.join("secrets")]).is_empty(),
        "the scan can see a held body"
    );
    // A purge needs a key; with one, the pending row is dropped and its body cleared.
    assert_eq!(
        w.code("hooks.purge", json!({"connection": "shop"})).await,
        -32602
    );
    w.mutate("hooks.purge", json!({"connection": "shop"})).await;
    assert_eq!(w.pending_deliveries().await, 0);
    let states: Vec<_> = w
        .deliveries()
        .await
        .iter()
        .map(|d| d["state"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(states, vec!["dropped_operator"]);
    // The purged delivery never prints, after a resume or a restart.
    w.ok("automation.resume", json!({"confirm": true})).await;
    w.restart().await;
    w.drained().await;
    stays(
        Duration::from_millis(800),
        "a purged delivery does not print",
        || w.labels() == 0,
    )
    .await;
    assert!(w.history(EXAMPLE_ID).await.is_empty());
    // Positive control for "never prints": a new order after the purge prints once.
    assert_eq!(
        w.shop()
            .deliver("pg-2", &order_with_id(9200))
            .await
            .status(),
        200
    );
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    // The body is in no file of the data directory (the files are read after a clean stop).
    let data = w.data.clone();
    w.stop().await;
    let hits = scan::hits(&data, BODY_CANARY, &[data.join("secrets")]);
    assert!(hits.is_empty(), "a purged body is still in {hits:?}");
    w.finish().await;
}
