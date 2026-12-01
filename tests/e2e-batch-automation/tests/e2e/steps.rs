// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `http_request` and `notify` steps reach only the destination their connection binds.

use reyin_e2e_batch_automation::platform::echo;
use reyin_e2e_batch_automation::*;
use serde_json::{Value, json};

fn fetch_flow(id: &str, alias: &str) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Fetch", "revision": 1,
        "requires": {"connections": [{"alias": alias, "kind": "shopify"}]},
        "trigger": {"kind": "manual"},
        "steps": [{"id": "call", "kind": "http_request", "params": {
            "connection": alias, "method": "GET",
            "path": "/admin/api/2024-10/orders/{{ trigger.payload.order }}",
            "query": {"status": "{{ trigger.payload.order }}"}
        }}]
    })
}

fn notify_flow(id: &str, alias: &str, message: &str) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Tell", "revision": 1,
        "requires": {"connections": [{"alias": alias, "kind": "notify-webhook"}]},
        "trigger": {"kind": "manual"},
        "steps": [{"id": "tell", "kind": "notify", "params": {
            "connection": alias, "message": message, "level": "warn"
        }}]
    })
}

fn conn(alias: &str) -> Value {
    json!({"connections": {alias: alias}})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_request_and_notify_steps_reach_only_their_bound_destination() {
    let w = World::start(Options {
        platform: Some(echo()),
        ..Options::default()
    })
    .await;
    let p = w.platform.as_ref().unwrap();

    // http_request: the host, port and credential are the connection's; a delivery value is one
    // encoded piece of the path and of one query value.
    w.import_with(&fetch_flow("fetch", "shop"), conn("shop"))
        .await;
    w.enable("fetch").await;
    let s = w.run_flow("fetch", "live", json!({"order": "a b&c"})).await;
    assert_eq!(s["state"], "succeeded", "{s}");
    assert_eq!(p.count(), 1);
    assert_eq!(
        p.target(0),
        "/admin/api/2024-10/orders/a%20b%26c?status=a%20b%26c"
    );
    let head = p.head(0).to_ascii_lowercase();
    assert!(head.contains(&format!("host: {HOST}:{}", p.port)));
    assert!(head.contains(&format!(
        "x-shopify-access-token: {}",
        POLL_SECRET.to_ascii_lowercase()
    )));
    assert!(
        !head.contains(&SECRET.to_ascii_lowercase()),
        "the webhook secret went nowhere"
    );

    // Values that would reach another path or endpoint stop the step before a socket opens.
    for hostile in [
        "../../admin",
        "..",
        "a/b",
        "x?y=1",
        "x#f",
        "u:p@evil.example",
        "%2e%2e",
        "a\\b",
    ] {
        let s = w.run_flow("fetch", "live", json!({"order": hostile})).await;
        assert_eq!(s["state"], "failed", "{hostile}: {s}");
    }
    assert_eq!(p.count(), 1, "nothing else reached the platform");

    // A dry run sends nothing.
    let s = w.run_flow("fetch", "dry", json!({"order": "7"})).await;
    assert_eq!(s["state"], "succeeded", "{s}");
    assert_eq!(p.count(), 1);

    // notify: the destination is the configured webhook; the token inside its URL travels only in
    // the path, never in the message, and no credential of any connection goes with a notice.
    w.import_with(
        &notify_flow("tell", "chat", "order {{ trigger.payload.order }} paid"),
        conn("chat"),
    )
    .await;
    w.enable("tell").await;
    let s = w.run_flow("tell", "live", json!({"order": "1001"})).await;
    assert_eq!(s["state"], "succeeded", "{s}");
    assert_eq!(p.count(), 2);
    assert_eq!(p.target(1), format!("/services/T0123/{CHAT_TOKEN}"));
    let head = p.head(1).to_ascii_lowercase();
    assert!(head.starts_with("post "));
    assert!(head.contains(&format!("host: {CHAT_HOST}:{}", p.port)));
    assert!(
        !head.contains(&POLL_SECRET.to_ascii_lowercase())
            && !head.contains(&SECRET.to_ascii_lowercase())
    );
    let body: Value = serde_json::from_str(&p.body(1)).unwrap();
    assert_eq!(body, json!({"level": "warn", "message": "order 1001 paid"}));
    let s = w.run_flow("tell", "dry", json!({"order": "2"})).await;
    assert_eq!(s["state"], "succeeded", "{s}");
    assert_eq!(p.count(), 2, "a dry run sends no notice");

    // A destination that is not configured is not reachable by name: the flow is refused or
    // inert, and nothing reaches the platform. (The platform count is the proof.)
    let before = p.count();
    for (alias, kind_flow) in [
        ("evil", notify_flow("tell-evil", "evil", "hi")),
        ("evil", fetch_flow("fetch-evil", "evil")),
    ] {
        let r = w
            .control
            .call(
                "flow.import",
                json!({"flow": {"inline": kind_flow.to_string()}, "bindings": conn(alias),
                       "idempotency_key": w.control.key()}),
            )
            .await;
        let id = kind_flow["id"].as_str().unwrap();
        if r.get("error").is_none() {
            // Imported but inert: it cannot be enabled, so it cannot run.
            assert_eq!(r["result"]["enabled"], false, "{r}");
            let en = w
                .control
                .call(
                    "flow.set_enabled",
                    json!({"flow_id": id, "enabled": true, "idempotency_key": w.control.key()}),
                )
                .await;
            assert!(
                en.get("error").is_some(),
                "an unbound destination cannot be enabled: {en}"
            );
        }
    }
    assert_eq!(p.count(), before, "no unbound destination was reached");
    w.finish().await;
}
