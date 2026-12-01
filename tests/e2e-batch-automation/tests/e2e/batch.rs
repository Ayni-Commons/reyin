// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! M3 and M4 shape: a batch over the control socket, a fault in the printer, a daemon restart,
//! and the label count on the emulator never above rows times copies.

use std::time::Duration;

use reyin::sim::Fault;
use reyin_data::{ColumnBinding, ColumnMapping, ColumnRef, MappingPreset};
use reyin_e2e_batch_automation::*;
use serde_json::{Value, json};

use crate::m6::SETTLE;

fn csv(rows: usize) -> String {
    let mut s = String::from("asset_id,owner\n");
    for i in 1..=rows {
        s.push_str(&format!("NB-2026-{i:03},owner {i}\n"));
    }
    s
}

fn mapping_json() -> String {
    let doc = reyin::templates::builtin::get("builtin:asset-tag").unwrap();
    let mut preset = MappingPreset::new("e2e", "e2e");
    preset.mapping = ColumnMapping::new(
        doc.variables
            .iter()
            .map(|v| ColumnBinding::new(v.key.clone(), ColumnRef::ByHeader(v.key.clone())))
            .collect(),
    );
    String::from_utf8(preset.to_bytes()).unwrap()
}

async fn ready(w: &World, what: &str, res: &Value) -> String {
    let (field, id) = if what == "table" {
        ("table_id", "table_id")
    } else {
        ("plan_id", "plan_id")
    };
    for _ in 0..500 {
        let st = w.ok("batch.status", json!({field: res[id]})).await;
        if st["state"] == "ready" {
            return res[id].as_str().unwrap().to_owned();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{what} never ready");
}

/// Reads, plans and starts a batch of `rows` rows with `copies` copies each; returns its id.
async fn start_batch(w: &World, rows: usize, copies: u32) -> String {
    let read = w
        .ok(
            "batch.read",
            json!({"source": {"inline": csv(rows)}, "options": {"format": "csv"}}),
        )
        .await;
    let table = ready(w, "table", &read).await;
    let planned = w
        .ok(
            "batch.plan",
            json!({"table_id": table, "template": "builtin:asset-tag", "mapping": {"inline": mapping_json()},
                   "printer": w.printer, "options": {"copies": copies, "chunk_size": 2}}),
        )
        .await;
    let plan = ready(w, "plan", &planned).await;
    let started = w
        .mutate(
            "batch.start",
            json!({"plan_id": plan, "start_mode": "immediate"}),
        )
        .await;
    started["batch_id"].as_str().unwrap().to_owned()
}

async fn batch_state(w: &World, batch: &str) -> Value {
    w.ok("batch.status", json!({"batch_id": batch})).await
}

/// Waits (bounded) until the batch status satisfies `cond`; panics with the last status.
async fn wait_batch(w: &World, batch: &str, what: &str, cond: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..400 {
        let st = batch_state(w, batch).await;
        if cond(&st) {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "timed out waiting for {what}: {}",
        batch_state(w, batch).await
    );
}

/// Polls (bounded) until the batch has ended, resuming it whenever it is seen paused. A resume
/// that loses a race with the daemon (the batch already running or finished) is an error the
/// daemon reports and this ignores.
async fn drive_to_end(w: &World, batch: &str) -> Value {
    for _ in 0..400 {
        let st = batch_state(w, batch).await;
        match st["state"].as_str() {
            Some("completed" | "completed_with_failures") => return st,
            Some("paused") => {
                let _ = w
                    .control
                    .call(
                        "batch.resume",
                        json!({"batch_id": batch, "idempotency_key": w.control.key()}),
                    )
                    .await;
            }
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the batch never ended: {}", batch_state(w, batch).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_over_socket_restart_resumes_without_double_print() {
    let mut w = World::start(Options {
        faults: vec![Fault::PaperOutAfterLabels(3)],
        ..Options::default()
    })
    .await;
    let batch = start_batch(&w, 6, 1).await;
    eventually("three labels printed", 30, || w.labels() >= 3).await;
    w.expect_labels(3, SETTLE).await.unwrap();
    // The printer ran out of paper: the batch is paused for the printer, not failed or lost.
    let st = batch_state(&w, &batch).await;
    assert_eq!(st["state"], "paused", "{st}");
    assert_eq!(st["counts"]["printed"], 3, "{st}");
    // A restart finds it paused, and a restart never resumes by itself. The printer had taken a
    // label into its buffer when the paper ran out; with the paper back it prints that label,
    // so the paper shows four while the journal confirmed three.
    w.restart().await;
    w.device.reload_media();
    stays(
        Duration::from_millis(800),
        "a restart does not resume a batch",
        || w.labels() <= 4,
    )
    .await;
    assert_eq!(
        w.labels(),
        4,
        "the buffered label printed once the paper was back"
    );
    let st = batch_state(&w, &batch).await;
    assert_eq!(st["state"], "paused", "{st}");
    assert_eq!(st["pause_reason"], "restart", "{st}");
    // A person resumes. The label whose fate is unknown is not sent again blindly: the batch
    // stops again with that row `interrupted` and nothing more on the paper.
    w.mutate("batch.resume", json!({"batch_id": batch})).await;
    let held = wait_batch(&w, &batch, "an interrupted row", |st| {
        st["counts"]["interrupted"] == 1
    })
    .await;
    assert_eq!(held["state"], "paused", "{held}");
    w.expect_labels(4, SETTLE).await.unwrap();
    // The person looks at the paper (the label is there) and skips that row; the rest prints.
    w.mutate("batch.resolve", json!({"batch_id": batch, "from": "skip"}))
        .await;
    // Whether the resolve alone restarts the batch depends on timing under load, so the person
    // resumes only a batch that is still paused, and a resume that arrives after the batch moved
    // on is refused by the daemon and ignored here. The assertion is on the final state.
    let done = drive_to_end(&w, &batch).await;
    // Six rows, six labels: the buffered one counted once, never printed a second time. The row
    // the person skipped stays on record as interrupted, so the batch ends "with failures".
    w.expect_labels(6, SETTLE).await.unwrap();
    assert_eq!(done["state"], "completed_with_failures", "{done}");
    assert_eq!(done["counts"]["printed"], 5, "{done}");
    assert_eq!(done["counts"]["interrupted"], 1, "{done}");
    // Another restart changes nothing.
    w.restart().await;
    w.expect_labels(6, SETTLE).await.unwrap();
    w.finish().await;
}
