// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end harness for batch and automation. Test support only.
//!
//! The harness starts the daemon's own parts from outside the daemon crate: the print engine
//! over a `SimDevice` the test keeps a handle to, the batch service, the automation module
//! (flow engine, hand-off, webhook listener, pollers), the control API dispatcher and the real
//! control socket (`reyind::rpc::ControlServer`) with a token. Tests then talk to it only the
//! way a client would: JSON lines on the Unix socket with `auth` first, signed deliveries on the
//! real TCP listener, and a TLS fake platform on loopback. Every label that reaches the printer
//! is counted on the emulator, so "prints once" is a fact about paper, not about a counter.
//!
//! Why the parts and not `reyind::daemon::start`: that function builds its own simulator
//! (no handle to count pages) and its production egress client (no way to trust the fake
//! platform). The wiring in [`World`] is the same as `daemon::build_dispatcher` and is held
//! to it by `e2e::harness_wiring_matches_the_daemon` (same method list as a daemon that
//! `daemon::start` builds). Scenarios that need only the listener and the configuration
//! (`tls_listener...`, `defaults_are_closed`) do use `daemon::start`.
//!
//! The suite never touches hardware, a real network (loopback only) or a real secret. Unix only.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default,
    clippy::missing_panics_doc,
    missing_docs
)]

pub mod logs;
pub mod platform;
pub mod scan;
pub mod shop;
pub mod world;

pub use platform::{Handler, Platform};
pub use shop::Shop;
pub use world::{Options, World};

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

/// The webhook signing secret of the `shop` connection (a canary).
pub const SECRET: &str = "E2E-WEBHOOK-SECRET-CANARY-0123456789-abcdefghijkl";
/// The platform API credential of the `shop` connection (a canary, another value).
pub const POLL_SECRET: &str = "E2E-API-TOKEN-CANARY-9876543210-zyxwvutsrqpo";
/// A value no flow reads and no mapping names; it must be in no output, log or file.
pub const BUYER_CANARY: &str = "E2E-UNMAPPED-BUYER-CANARY-5521";
/// The token inside the configured notice webhook URL (a canary).
pub const CHAT_TOKEN: &str = "E2E-NOTIFYTOKEN-CANARY-0123456789";
pub const PROFILE: &str = "zebra-zd421-203";
pub const HOST: &str = "teststore.myshopify.com";
pub const CHAT_HOST: &str = "hooks.chat.example";
pub const EXAMPLE_ID: &str = "example-shopify-paid-label";

const EXAMPLE: &str =
    include_str!("../../../crates/reyin-flow/flows/examples/shopify-paid-label.reyinflow.json");
const ORDER: &str =
    include_str!("../../../crates/reyin-flow/flows/fixtures/shopify-order-paid.synthetic.json");

/// The shipped Shopify example flow.
pub fn example() -> Value {
    serde_json::from_str(EXAMPLE).unwrap()
}

/// The example with its version read from the integer `revision` of the payload.
pub fn example_versioned() -> Value {
    let mut f = example();
    f["trigger"]["version_key"] = "trigger.payload.revision".into();
    f
}

/// The example, with each print asking for `copies` labels (the per-event ceiling is 4).
pub fn example_copies(copies: u64) -> Value {
    let mut f = example();
    f["steps"][0]["params"]["copies"] = copies.into();
    f
}

/// The raw order a platform would send (the payload of the synthetic fixture).
pub fn order_body() -> String {
    let v: Value = serde_json::from_str(ORDER).unwrap();
    serde_json::to_string(&v["payload"]).unwrap()
}

/// The order with another id (a different order, so a different business key).
pub fn order_with_id(id: u64) -> String {
    let mut v: Value = serde_json::from_str(&order_body()).unwrap();
    v["id"] = id.into();
    v.to_string()
}

/// The order at an integer `revision` (the version the versioned example flow reads).
pub fn order_rev(revision: u64) -> String {
    let mut v: Value = serde_json::from_str(&order_body()).unwrap();
    v["revision"] = revision.into();
    v.to_string()
}

/// The order (same id) at another `updated_at` (an RFC 3339 string, as Shopify sends it).
pub fn order_updated(updated_at: &str) -> String {
    let mut v: Value = serde_json::from_str(&order_body()).unwrap();
    v["updated_at"] = updated_at.into();
    v.to_string()
}

/// The order with an extra field no flow reads.
pub fn order_with_note(note: &str) -> String {
    let mut v: Value = serde_json::from_str(&order_body()).unwrap();
    v["note"] = note.into();
    v.to_string()
}

pub fn mkdir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

pub fn write_secret(dir: &Path, name: &str, value: &str) {
    let f = dir.join(name);
    std::fs::write(&f, format!("{value}\n")).unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// The label template of the example flow's `print_label` step.
pub fn shipping_template() -> Value {
    let doc = reyin::templates::builtin::get("builtin:asset-tag").unwrap();
    let mut v = serde_json::to_value(&doc).unwrap();
    let text = |id: &str, y: i64, expr: &str| {
        json!({"type": "text", "id": id, "frame": {"x": 2000, "y": y, "w": 40000, "h": 5000},
               "text": expr, "sizePt": 8, "weight": 400, "align": "left", "valign": "top", "fit": "clip"})
    };
    v["elements"] = json!([
        text("order-line", 1000, "{{order_name}}"),
        text("name-line", 7000, "{{recipient}}"),
        text(
            "addr-line",
            13000,
            "{{address1}} {{city}} {{postal_code}} {{country}}"
        ),
    ]);
    let var = |key: &str, required: bool| json!({"key": key, "kind": {"type": "text", "maxLen": 80}, "label": key, "required": required});
    v["variables"] = json!([
        var("order_name", true),
        var("recipient", false),
        var("address1", false),
        var("city", false),
        var("postal_code", false),
        var("country", false),
    ]);
    v["media"]["size"]["width"] = 50_000.into();
    v
}

/// Polls `f` until it is true, or panics after `secs` seconds. Only for positive facts the
/// scenario waits for; negative facts use [`stays`].
pub async fn eventually(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < end {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// Checks that `cond` holds on every poll for `span`. A negative property: a positive control
/// in the same scenario proves the rig can make the event happen.
pub async fn stays(span: Duration, what: &str, mut cond: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + span;
    while std::time::Instant::now() < end {
        assert!(cond(), "{what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Whether every answer is the same bytes (the uniform refusal of the listener).
pub fn uniform(answers: &[shop::Answer]) -> Result<(), String> {
    let Some(first) = answers.first() else {
        return Err("no answers".into());
    };
    match answers.iter().position(|a| a.0 != first.0) {
        None => Ok(()),
        Some(i) => Err(format!("answer {i} differs from answer 0")),
    }
}
