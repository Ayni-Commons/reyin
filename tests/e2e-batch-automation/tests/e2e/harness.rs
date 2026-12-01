// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The harness must be able to fail: a wrong expectation, a missed delivery, a label printed
//! twice, a planted canary and a refusal that is not uniform each make a check fail.

use std::time::Duration;

use reyin_e2e_batch_automation::*;

use crate::m6::SETTLE;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn harness_cannot_pass_vacuously() {
    let w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;

    // A missed delivery: nothing was sent, so "one label" must fail.
    let missed = w
        .expect_labels_within(1, Duration::from_millis(700), Duration::ZERO)
        .await;
    assert!(
        missed.is_err(),
        "a missed delivery must fail the label check"
    );
    // The right count for nothing is zero.
    w.expect_labels(0, Duration::from_millis(200))
        .await
        .unwrap();

    // One delivery: one label. A deliberately wrong expectation (zero) must fail.
    assert_eq!(shop.deliver("v-1", &order_rev(1)).await.status(), 200);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    assert!(
        w.expect_labels_within(0, Duration::ZERO, Duration::ZERO)
            .await
            .is_err(),
        "a wrong expectation fails"
    );

    // A fake that prints the same order twice (here: two different orders, two labels) fails the
    // "once" check: the counter sees paper, not a counter of ours.
    assert_eq!(
        shop.deliver("v-2", &order_with_id(9777)).await.status(),
        200
    );
    w.settled(EXAMPLE_ID, 2).await;
    let twice = w.expect_labels(1, SETTLE).await;
    assert!(
        twice.is_err(),
        "a second label must fail \"prints once\": {twice:?}"
    );
    w.expect_labels(2, SETTLE).await.unwrap();

    // The byte scanner finds a planted canary in a file of the world, and not an absent one.
    let planted = w.root.join("planted.bin");
    std::fs::write(&planted, b"xx E2E-PLANTED-CANARY-42 yy").unwrap();
    assert_eq!(
        scan::hits(&w.root, "E2E-PLANTED-CANARY-42", &[]),
        vec![planted.clone()]
    );
    assert!(scan::hits(&w.root, "E2E-NEVER-WRITTEN-0000", &[]).is_empty());
    assert!(
        scan::hits(&w.root, "E2E-PLANTED-CANARY-42", &[planted]).is_empty(),
        "skip works"
    );
    // The log capture sees an event.
    logs::emit("E2E-HARNESS-PROBE-9");
    assert!(logs::contains("E2E-HARNESS-PROBE-9"));
    assert!(!logs::contains("E2E-HARNESS-NEVER-LOGGED"));

    // The uniform-refusal check fails on answers that differ (a 401 against a 200).
    let bad = shop
        .deliver_as(
            "shop",
            "WRONG-0123456789-abcdefghijklmnopqrstuvwxyz",
            "v-3",
            &order_rev(1),
        )
        .await;
    let good = shop.deliver("v-4", &order_rev(1)).await;
    assert_eq!(bad.status(), 401);
    assert!(
        uniform(&[bad, good]).is_err(),
        "a 401 and a 200 are not uniform"
    );
    w.finish().await;
}
