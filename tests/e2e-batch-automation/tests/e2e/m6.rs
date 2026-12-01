// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! M6: the shipped Shopify example, end to end. Every "once" is counted on the emulator.

use std::time::Duration;

use reyin_e2e_batch_automation::*;
use serde_json::json;

pub const SETTLE: Duration = Duration::from_millis(600);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_signed_delivery_prints_once() {
    let w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import(&example_versioned()).await;
    // Imports start disabled: a delivery for a disabled flow prints nothing.
    assert_eq!(
        shop.deliver("w-disabled", &order_with_id(9000))
            .await
            .status(),
        200
    );
    w.drained().await;
    w.expect_labels(0, SETTLE).await.unwrap();
    w.enable(EXAMPLE_ID).await;

    assert_eq!(shop.deliver("w-1", &order_rev(5)).await.status(), 200);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();

    // The same delivery again is a duplicate. For Shopify the key is the digest of the verified
    // body (the id header is not signed, so it is never keyed): a resend under a new id header is
    // the same delivery. The version guard would also stop these, so the proof is at the listener,
    // in the counters of `hooks.status` and in the rows: a duplicate is counted as one, makes no
    // new row, and a dedupe that stopped working would count them as accepted.
    let (accepted, duplicate) = counters(&w).await;
    let rows = w.deliveries().await.len();
    assert_eq!(shop.deliver("w-1", &order_rev(5)).await.status(), 200);
    assert_eq!(
        shop.deliver("w-1-retry-with-another-id", &order_rev(5))
            .await
            .status(),
        200
    );
    w.drained().await;
    assert_eq!(
        counters(&w).await,
        (accepted, duplicate + 2),
        "two duplicates, none accepted"
    );
    assert_eq!(w.deliveries().await.len(), rows, "a duplicate makes no row");
    assert_eq!(w.history(EXAMPLE_ID).await.len(), 1);
    w.expect_labels(1, SETTLE).await.unwrap();

    // `older_version_ignored`: the same order at an older version (a new delivery id) makes no run.
    assert_eq!(shop.deliver("w-older", &order_rev(4)).await.status(), 200);
    w.drained().await;
    assert_eq!(
        w.history(EXAMPLE_ID).await.len(),
        1,
        "an older version makes no run"
    );
    w.expect_labels(1, SETTLE).await.unwrap();

    // `echo_platform_loop_stops`: a platform that re-fires the same order at the same version on
    // every write (a fresh delivery id each time, another byte in the body each time so that
    // only the key and version can stop it) leaves the run count where it was.
    for i in 0..5 {
        let mut v: serde_json::Value = serde_json::from_str(&order_rev(5)).unwrap();
        v["echo"] = i.into();
        assert_eq!(
            shop.deliver(&format!("w-echo-{i}"), &v.to_string())
                .await
                .status(),
            200
        );
    }
    w.drained().await;
    assert_eq!(w.history(EXAMPLE_ID).await.len(), 1, "an echo makes no run");
    w.expect_labels(1, SETTLE).await.unwrap();

    // Positive control for the two checks above: a strictly newer version is a run and a label.
    assert_eq!(shop.deliver("w-newer", &order_rev(6)).await.status(), 200);
    w.settled(EXAMPLE_ID, 2).await;
    w.expect_labels(2, SETTLE).await.unwrap();
    w.finish().await;
}

/// Product finding D-1 (fixed): the shipped example reads its version from
/// `trigger.payload.updated_at`, which Shopify sends as an RFC 3339 string. The engine reads it as
/// UTC seconds, so a newer `updated_at` is a second run and label, and an older or equal one (a
/// new body, so a new delivery digest, so only the version can stop it) makes none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn example_updated_at_string_is_a_version() {
    let w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import_example().await;
    w.enable(EXAMPLE_ID).await;
    // The fixture's `updated_at` is 2023-11-14T22:13:20Z.
    assert_eq!(shop.deliver("w-1", &order_body()).await.status(), 200);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    // One second newer: a real update, a second run and a second label.
    assert_eq!(
        shop.deliver("w-newer", &order_updated("2023-11-14T22:13:21Z"))
            .await
            .status(),
        200
    );
    w.settled(EXAMPLE_ID, 2).await;
    w.expect_labels(2, SETTLE).await.unwrap();
    // An older time, and the newest instant spelled with another offset, each as a new body
    // under a new delivery id: stale, no run, no label.
    for (id, ts) in [
        ("w-old", "2023-11-14T22:13:20Z"),
        ("w-older", "2023-11-14T22:13:19Z"),
        ("w-same-offset", "2023-11-15T00:13:21+02:00"),
    ] {
        assert_eq!(
            shop.deliver(id, &order_updated(ts)).await.status(),
            200,
            "{id}"
        );
    }
    w.drained().await;
    assert_eq!(
        w.history(EXAMPLE_ID).await.len(),
        2,
        "an old or equal updated_at makes no run"
    );
    w.expect_labels(2, SETTLE).await.unwrap();
    w.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_over_cap_run_waits_for_confirm_run() {
    // Without `auto_start`: even a confirmed run only queues a batch that a person releases.
    let w = World::plain().await;
    let shop = w.shop();
    w.import(&example_copies(5)).await;
    w.enable(EXAMPLE_ID).await;
    assert_eq!(shop.deliver("w-big", &order_body()).await.status(), 200);
    let runs = loop_until_state(&w, "awaiting_confirmation").await;
    let run = runs[0]["run_id"].as_str().unwrap().to_owned();
    // Five labels are over the per-event ceiling of four: nothing printed, nothing queued.
    w.expect_labels(0, SETTLE).await.unwrap();
    assert!(
        w.batches().await.is_empty(),
        "no batch exists before the confirmation"
    );
    // A confirmation needs a key; with one, the run goes on and queues its batch.
    assert_eq!(
        w.code("flow.confirm_run", json!({"run_id": run})).await,
        -32602
    );
    // The cap hit quarantined the connection (FL-65): a person releases it, then confirms.
    w.release_and_confirm_run(&run).await;
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(0, SETTLE).await.unwrap();
    w.release_all().await;
    w.expect_labels(5, SETTLE).await.unwrap();
    w.finish().await;
}

/// `(accepted, duplicate)` of the connection `shop` in `hooks.status`.
async fn counters(w: &World) -> (u64, u64) {
    let st = w.ok("hooks.status", json!({})).await;
    let c = &st["connections"][0];
    (
        c["accepted"].as_u64().unwrap(),
        c["duplicate"].as_u64().unwrap(),
    )
}

/// Waits until the flow's only run is in `state`.
pub async fn loop_until_state(w: &World, state: &str) -> Vec<serde_json::Value> {
    for _ in 0..300 {
        let runs = w.history(EXAMPLE_ID).await;
        if runs.len() == 1 && runs[0]["state"] == state {
            return runs;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "the run never reached {state}: {:?}",
        w.history(EXAMPLE_ID).await
    );
}
