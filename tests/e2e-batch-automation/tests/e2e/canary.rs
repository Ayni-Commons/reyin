// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A secret, a row value and a body appear in no answer, no log, no database and
//! no journal. Every scan has a positive control that proves the scan can see such a value.

use reyin_e2e_batch_automation::platform::{lists_with, orders_list};
use reyin_e2e_batch_automation::*;
use serde_json::json;

use crate::m6::SETTLE;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn canary_never_in_outputs_logs_database_or_journal() {
    // The platform lists no orders for the poll (with the API credential) and takes any notice.
    let lists = lists_with(POLL_SECRET, orders_list(&[]));
    let handler: Handler = std::sync::Arc::new(move |i, req: &str| {
        if req.starts_with("POST ") {
            platform::json_ok("{}")
        } else {
            lists(i, req)
        }
    });
    let mut w = World::start(Options {
        platform: Some(handler),
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;
    let notify = json!({
        "format": "reyin-flow", "format_version": 1, "id": "tell", "name": "Tell", "revision": 1,
        "requires": {"connections": [{"alias": "chat", "kind": "notify-webhook"}]},
        "trigger": {"kind": "manual"},
        "steps": [{"id": "tell", "kind": "notify", "params": {"connection": "chat", "message": "done", "level": "info"}}]
    });
    w.import_with(&notify, json!({"connections": {"chat": "chat"}}))
        .await;
    w.enable("tell").await;

    // The buyer body carries a field no flow reads and no mapping names.
    let body = order_with_note(BUYER_CANARY);
    assert_eq!(shop.deliver("c-1", &body).await.status(), 200);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    // Failed deliveries too: a wrong signature, an unknown name, a body that is not JSON.
    assert_eq!(
        shop.deliver_as(
            "shop",
            "WRONG-0123456789-abcdefghijklmnopqrstuvwxyz",
            "c-2",
            &body
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        shop.deliver_as("ghost", SECRET, "c-3", &body)
            .await
            .status(),
        401
    );
    // A validly signed body that is not JSON is recorded and dropped; it prints nothing.
    let _ = shop.deliver("c-4", "this is not json").await;
    w.drained().await;
    w.expect_labels(1, SETTLE).await.unwrap();
    let s = w.run_flow("tell", "live", json!({})).await;
    assert_eq!(s["state"], "succeeded", "{s}");
    // A rejected batch input with the canary in a cell (a row value must not reach the answer).
    let rejected = w
        .control
        .call("batch.read", json!({"source": {"inline": format!("a,b\n{BUYER_CANARY},1\n")}, "options": {"format": "csv"}}))
        .await;
    let runs = w.history(EXAMPLE_ID).await;
    let run = runs[0]["run_id"].as_str().unwrap().to_owned();

    // Every answer of the control API, and the debug text of what the harness holds.
    let mut answers = w.answers().await;
    for (m, p) in [
        ("flow.get", json!({"flow_id": EXAMPLE_ID})),
        ("flow.history", json!({"flow_id": EXAMPLE_ID})),
        ("flow.run_status", json!({"run_id": run})),
        ("hooks.deliveries", json!({"connection": "shop"})),
    ] {
        answers.push_str(&w.control.call(m, p).await.to_string());
    }
    answers.push_str(&rejected.to_string());
    answers.push_str(&format!("{:?}", w.automation()));
    answers.push_str(&format!("{:?}", w.config().automation));
    let canaries = [SECRET, POLL_SECRET, BUYER_CANARY, CHAT_TOKEN];
    for needle in canaries {
        assert!(
            !answers.contains(needle),
            "{needle} appeared in an answer or a Debug text"
        );
    }
    // The daemon's log: every byte it wrote.
    logs::emit("E2E-LOG-PROBE-0001");
    assert!(
        logs::contains("E2E-LOG-PROBE-0001"),
        "positive control: the log capture sees an event"
    );
    for needle in canaries {
        assert!(
            !logs::contains(needle),
            "{needle} appeared in the daemon log"
        );
    }

    // Every file of the world, after a clean stop (the database is closed and checkpointed):
    // the secrets appear only in their own files, the buyer value and the token nowhere.
    let root = w.root.clone();
    let secrets_dir = w.data.join("secrets");
    w.stop().await;
    let skip = vec![secrets_dir.clone(), root.join("tpl")];
    let files = scan::files(&root, &skip);
    assert!(files.len() > 3, "the scan walked {} file(s)", files.len());
    for needle in canaries {
        let hits = scan::hits(&root, needle, &skip);
        assert!(hits.is_empty(), "{needle} is in {hits:?}");
    }
    // Positive controls: the scan sees the secret in its own file, and sees a value the database
    // does keep (the order name the flow's history keeps), so it reads the database files.
    assert!(
        !scan::hits(&secrets_dir, SECRET, &[]).is_empty(),
        "the scan can see the secret in its file"
    );
    assert!(
        !scan::hits(&w.data, "#SYN-9001", &skip).is_empty(),
        "the scan can see a value the database keeps"
    );
    w.finish().await;
}
