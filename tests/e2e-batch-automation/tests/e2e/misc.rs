// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Closed defaults and the wiring guard, over `reyind::daemon::start` itself.

use std::path::Path;

use reyin_e2e_batch_automation::world::Control;
use reyin_e2e_batch_automation::*;
use reyind::config::Config;
use serde_json::json;

fn daemon_config(dir: &Path) -> Config {
    let mut c = Config::default();
    c.data_dir = dir.to_path_buf();
    c.ipp.bind = vec!["127.0.0.1:0".parse().unwrap()];
    c.ipp.tls.mode = "disabled".into();
    c.hub.enabled = false;
    c.control.socket = Some(dir.join("control.sock"));
    c
}

fn private_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let p = std::fs::canonicalize(t.path()).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
    (t, p)
}

/// One connection `shop` with its secret file, so the listener has something to serve.
fn with_shop(dir: &Path, cfg: &mut Config) {
    let secrets = dir.join("secrets");
    mkdir(&secrets);
    write_secret(&secrets, "shop-secret", SECRET);
    let mut c = reyind::config::ConnectionSection::default();
    c.name = "shop".into();
    c.preset = "shopify".into();
    c.secret = "file:shop-secret".into();
    cfg.automation.connections.push(c);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn defaults_are_closed() {
    // The defaults of the configuration itself.
    let d = Config::default();
    assert!(!d.automation.enabled, "automation is off by default");
    assert!(!d.batch.enabled, "the batch methods are off by default");
    assert!(!d.batch.auto_resume, "a restart never resumes by itself");
    assert!(
        d.automation.input_dirs.is_empty(),
        "no input directory by default"
    );
    assert!(
        d.control.require_token,
        "the control socket needs its token by default"
    );
    let listen: std::net::SocketAddr = d.automation.hooks.listen.parse().unwrap();
    assert!(
        listen.ip().is_loopback(),
        "the webhook listener is loopback by default"
    );
    assert!(!d.automation.hooks.allow_non_loopback);
    assert!(d.automation.hooks.tls.is_none());

    // A daemon with the defaults: only `api.info` answers; every namespace says "off" (-32013),
    // and no webhook listener is open.
    let (_t, dir) = private_dir();
    let daemon = reyind::daemon::start(&daemon_config(&dir), true, false)
        .await
        .unwrap();
    let c = Control::new(daemon.socket(), daemon.token_path());
    let info = c.ok("api.info", json!({})).await;
    assert_eq!(info["features"], json!([]), "{info}");
    for m in [
        "flow.list",
        "hooks.status",
        "batch.list",
        "connection.list",
        "automation.pause",
    ] {
        assert_eq!(c.code(m, json!({})).await, -32013, "{m}");
    }
    assert!(
        daemon
            .listening_set()
            .iter()
            .all(|l| l.registry_id != "webhook-listener"),
        "no webhook listener while automation is off"
    );
    daemon.shutdown().await;

    // Automation on, nothing else changed: the listener is loopback, an import starts disabled,
    // and a path input is refused because `input_dirs` is empty.
    let (_t, dir) = private_dir();
    let mut cfg = daemon_config(&dir);
    cfg.automation.enabled = true;
    cfg.automation.hooks.listen = "127.0.0.1:0".into();
    with_shop(&dir, &mut cfg);
    let daemon = reyind::daemon::start(&cfg, true, false).await.unwrap();
    let c = Control::new(daemon.socket(), daemon.token_path());
    let addr = daemon.automation().unwrap().hooks_addr().unwrap();
    assert!(addr.ip().is_loopback());
    let flow = json!({"format": "reyin-flow", "format_version": 1, "id": "closed-one", "name": "x", "revision": 1,
                      "trigger": {"kind": "manual"},
                      "steps": [{"id": "s1", "kind": "set_variable", "params": {"name": "a", "value": "b"}}]});
    let imported = c
        .mutate(
            "flow.import",
            json!({"flow": {"inline": flow.to_string()}, "bindings": {}}),
        )
        .await;
    assert_eq!(
        imported["enabled"], false,
        "an import starts disabled: {imported}"
    );
    // ... and it only holds the flow: nothing is stored until a person approves it.
    assert_eq!(imported["state"], "imported_inactive", "{imported}");
    let got = c.ok("flow.get", json!({"flow_id": "closed-one"})).await;
    assert_eq!(got["enabled"], false);
    assert_eq!(got["state"], "imported_inactive", "{got}");
    assert_eq!(
        c.mutate_code(
            "flow.set_enabled",
            json!({"flow_id": "closed-one", "enabled": true})
        )
        .await,
        -32011,
        "a held flow cannot be enabled"
    );
    for path in ["/etc/hosts", "relative.json", "../../etc/hosts"] {
        let r = c
            .call("flow.validate", json!({"flow": {"path": path}}))
            .await;
        assert!(
            r.get("error").is_some(),
            "a path input is refused with no input directory: {path} {r}"
        );
        assert!(
            !r.to_string().contains("localhost"),
            "no content of the file in the answer: {r}"
        );
    }
    daemon.shutdown().await;

    // A listener beyond loopback without TLS refuses to start, with or without the allowance.
    for allow in [false, true] {
        let (_t, dir) = private_dir();
        let mut cfg = daemon_config(&dir);
        cfg.automation.enabled = true;
        cfg.automation.hooks.listen = "0.0.0.0:0".into();
        cfg.automation.hooks.allow_non_loopback = allow;
        with_shop(&dir, &mut cfg);
        assert!(
            reyind::daemon::start(&cfg, true, false).await.is_err(),
            "a non-loopback listener without TLS must not start (allow = {allow})"
        );
    }
}

/// The TLS requirement of the bind check is the only gate: every other condition of a
/// non-loopback listener is met (`allow_non_loopback`, `exposure = "direct"`, an allowed host), and
/// only the certificate is missing. The daemon must refuse, and say why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn non_loopback_listener_needs_tls_even_when_every_other_gate_is_met() {
    let (_t, dir) = private_dir();
    let mut cfg = daemon_config(&dir);
    cfg.automation.enabled = true;
    cfg.automation.hooks.listen = "0.0.0.0:0".into();
    cfg.automation.hooks.allow_non_loopback = true;
    cfg.automation.hooks.exposure = "direct".into();
    cfg.automation.hooks.allowed_hosts = vec!["localhost".into()];
    with_shop(&dir, &mut cfg);
    let err = reyind::daemon::start(&cfg, true, false)
        .await
        .err()
        .expect("must refuse to start");
    let text = err.to_string();
    assert!(
        text.contains("needs [automation.hooks.tls]"),
        "the refusal names the TLS requirement: {text}"
    );
}

/// The daemon as `daemon::start` builds it, observed through the socket only: a signed delivery
/// makes a run, the run queues a batch, and the daemon's own simulator takes exactly one job
/// that confirms one label. This is weaker proof than the emulator count of the other scenarios
/// (the daemon's simulator is internal, so the journal is the evidence), but it is the daemon's
/// own wiring: a daemon that built the automation module without the batch service, or without
/// the printer alias, fails here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_start_signed_delivery_reaches_exactly_one_printed_job() {
    let (_t, dir) = private_dir();
    // The simulator printer's id is stable; read it from a first start with the defaults.
    let first = reyind::daemon::start(&daemon_config(&dir), true, false)
        .await
        .unwrap();
    let printers = Control::new(first.socket(), first.token_path())
        .ok("printers", json!(null))
        .await;
    let printer = printers[0]["id"].as_str().unwrap().to_owned();
    first.shutdown().await;

    let mut cfg = daemon_config(&dir);
    cfg.automation.enabled = true;
    cfg.batch.enabled = true;
    cfg.automation.hooks.listen = "127.0.0.1:0".into();
    cfg.automation
        .printers
        .insert("label-printer".into(), printer);
    let tpl = dir.join("tpl");
    mkdir(&tpl);
    let tpl_file = tpl.join("shipping-label.json");
    std::fs::write(&tpl_file, serde_json::to_vec(&shipping_template()).unwrap()).unwrap();
    cfg.automation.templates.insert(
        "shipping-label".into(),
        format!("file:{}", tpl_file.display()),
    );
    cfg.automation.auto_start_flows = vec![EXAMPLE_ID.into()];
    with_shop(&dir, &mut cfg);
    let daemon = reyind::daemon::start(&cfg, true, false).await.unwrap();
    let c = Control::new(daemon.socket(), daemon.token_path());
    c.import_approved(&example_versioned(), World::bindings())
        .await;
    c.mutate(
        "flow.set_enabled",
        json!({"flow_id": EXAMPLE_ID, "enabled": true}),
    )
    .await;
    let addr = daemon.automation().unwrap().hooks_addr().unwrap();
    let shop = Shop {
        addr: std::net::SocketAddr::from(([127, 0, 0, 1], addr.port())),
        secret: SECRET.into(),
        connector: None,
    };
    assert_eq!(shop.deliver("d-1", &order_rev(1)).await.status(), 200);
    // A repeat of the same delivery is a duplicate.
    assert_eq!(shop.deliver("d-1", &order_rev(1)).await.status(), 200);

    let confirmed = |jobs: &serde_json::Value| -> u64 {
        jobs.as_array()
            .unwrap()
            .iter()
            .map(|j| j["labels_confirmed"].as_u64().unwrap_or(0))
            .sum()
    };
    let mut jobs = json!([]);
    for _ in 0..400 {
        jobs = c.ok("jobs", json!(null)).await;
        if confirmed(&jobs) >= 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        confirmed(&jobs),
        1,
        "the daemon's printer confirmed one label: {jobs}"
    );
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let jobs = c.ok("jobs", json!(null)).await;
    assert_eq!(
        confirmed(&jobs),
        1,
        "still one label after the duplicate: {jobs}"
    );
    assert_eq!(jobs.as_array().unwrap().len(), 1, "one job: {jobs}");
    let runs = c.ok("flow.history", json!({"flow_id": EXAMPLE_ID})).await;
    assert_eq!(runs["runs"].as_array().unwrap().len(), 1, "{runs}");
    assert_eq!(runs["runs"][0]["state"], "succeeded", "{runs}");
    daemon.shutdown().await;
}

/// The harness composes the daemon from its public parts (see the crate docs). This keeps that
/// wiring honest: a daemon started by `daemon::start` and the harness answer `api.info` the same
/// way, method list and limits included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn harness_wiring_matches_the_daemon() {
    let w = World::plain().await;
    let ours = w.ok("api.info", json!({})).await;
    let (_t, dir) = private_dir();
    let mut cfg = daemon_config(&dir);
    cfg.automation.enabled = true;
    cfg.batch.enabled = true;
    cfg.automation.hooks.listen = "127.0.0.1:0".into();
    let daemon = reyind::daemon::start(&cfg, true, false).await.unwrap();
    let c = Control::new(daemon.socket(), daemon.token_path());
    let theirs = c.ok("api.info", json!({})).await;
    daemon.shutdown().await;
    // `path_inputs_enabled` follows the input directories, which the harness (like the default)
    // leaves empty on both sides.
    assert_eq!(
        ours, theirs,
        "the harness and the daemon disagree on api.info"
    );
    assert_eq!(
        ours["features"],
        json!(["batch", "flow", "hooks"]),
        "{ours}"
    );
    w.finish().await;
}
