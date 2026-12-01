// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A run interrupted by a restart waits for a person; `resolve_run` retry or skip decides it.
//! The runs here are cut while waiting for a confirmation, before any print step reached the
//! printer, so this does not show that a retry of a print that had already started cannot print
//! twice. That case is the engine's crash tests, not this suite (see the README).

use std::time::Duration;

use reyin_e2e_batch_automation::*;
use serde_json::{Value, json};

use crate::m6::SETTLE;

async fn run_state(w: &World, run: &str, want: &str) -> Value {
    for _ in 0..200 {
        let s = w.ok("flow.run_status", json!({"run_id": run})).await;
        if s["state"] == want {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "run {run} never reached {want}: {}",
        w.ok("flow.run_status", json!({"run_id": run})).await
    );
}

/// Delivers an over-cap order, waits for it to wait for a confirmation, restarts the daemon and
/// returns the run (now interrupted). The cap hit quarantined the connection.
async fn interrupted_run(w: &mut World, delivery: &str, order: &str, nth: usize) -> String {
    assert_eq!(w.shop().deliver(delivery, order).await.status(), 200);
    let mut run = String::new();
    for _ in 0..300 {
        let runs = w.history(EXAMPLE_ID).await;
        if runs.len() == nth && runs[0]["state"] == "awaiting_confirmation" {
            run = runs[0]["run_id"].as_str().unwrap().to_owned();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!run.is_empty(), "the run never waited for a confirmation");
    w.await_quarantine("shop").await;
    w.restart().await;
    run_state(w, &run, "interrupted").await;
    run
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resolve_run_retry_and_skip_after_restart_wait_for_a_person() {
    let mut w = World::plain().await;
    w.import(&example_copies(5)).await;
    w.enable(EXAMPLE_ID).await;

    // Skip: the interrupted run goes on without its print step; nothing prints.
    let skip = interrupted_run(&mut w, "r-1", &order_with_id(9301), 1).await;
    w.expect_labels(0, SETTLE).await.unwrap();
    // A decision needs the confirmation and a known action; nothing changes without them.
    assert_eq!(w.mutate_code_resolve(&skip, "skip", false).await, -32602);
    assert_eq!(w.mutate_code_resolve(&skip, "abandon", true).await, -32602);
    run_state(&w, &skip, "interrupted").await;
    // The cap hit quarantined the connection (FL-65); a decision needs it released first.
    w.mutate(
        "connection.release",
        json!({"connection": "shop", "confirm": true}),
    )
    .await;
    let key = w.control.key();
    let done = w
        .ok(
            "flow.resolve_run",
            json!({"run_id": skip, "action": "skip", "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        done["batches_untouched"], true,
        "a skipped print step may have made a batch"
    );
    let s = run_state(&w, &skip, "succeeded").await;
    assert_eq!(s["steps"][0]["state"], "skipped");
    w.expect_labels(0, SETTLE).await.unwrap();
    // The same key again returns the stored answer: no second decision.
    let again = w
        .ok(
            "flow.resolve_run",
            json!({"run_id": skip, "action": "skip", "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(again["idempotent_replay"], true, "{again}");
    w.expect_labels(0, SETTLE).await.unwrap();
    assert!(w.batches().await.is_empty());

    // Retry: the run goes on from its first unfinished step. The print step is over the cap
    // again (a retry does not widen it), so a person confirms it, and the label count is exact.
    let retry = interrupted_run(&mut w, "r-2", &order_with_id(9302), 2).await;
    w.mutate(
        "connection.release",
        json!({"connection": "shop", "confirm": true}),
    )
    .await;
    let key = w.control.key();
    w.ok(
        "flow.resolve_run",
        json!({"run_id": retry, "action": "retry", "confirm": true, "idempotency_key": key}),
    )
    .await;
    run_state(&w, &retry, "awaiting_confirmation").await;
    w.expect_labels(0, SETTLE).await.unwrap();
    // The retry hit the cap again, so the connection is quarantined again. A person releases it
    // and confirms; see `World::release_and_confirm_run` for why that may take more than one try.
    w.release_and_confirm_run(&retry).await;
    run_state(&w, &retry, "succeeded").await;
    w.release_all().await;
    w.expect_labels(5, SETTLE).await.unwrap();
    // A replay of the retry (same key) and a restart add nothing: five labels, once.
    let again = w
        .ok(
            "flow.resolve_run",
            json!({"run_id": retry, "action": "retry", "confirm": true, "idempotency_key": key}),
        )
        .await;
    assert_eq!(again["idempotent_replay"], true, "{again}");
    w.restart().await;
    w.expect_labels(5, SETTLE).await.unwrap();
    w.finish().await;
}

trait Resolve {
    async fn mutate_code_resolve(&self, run: &str, action: &str, confirm: bool) -> i64;
}
impl Resolve for World {
    async fn mutate_code_resolve(&self, run: &str, action: &str, confirm: bool) -> i64 {
        self.control
            .mutate_code(
                "flow.resolve_run",
                json!({"run_id": run, "action": action, "confirm": confirm}),
            )
            .await
    }
}
