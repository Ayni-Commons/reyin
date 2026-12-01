//! `reyin automation` and `reyin hooks` against a real `reyind` control socket, and against a
//! scripted fake daemon for what a real one cannot be made to do (record every request,
//! answer hostile text, lack a feature).
//!
//! The commands talk to the daemon only over its control socket. The confirmation
//! the daemon asks for (`confirm: true` on `automation.resume` and `connection.release`) comes
//! only from a typed answer on a terminal: the interactive cases run the real binary on a
//! pseudo-terminal, the refusals run it on pipes.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;
use common::pty::{self, Streams};
use common::*;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

/// A 40-byte signing secret (the daemon asks for at least 32). It must never be printed.
const SECRET: &str = "WEBHOOK-SECRET-CANARY-0123456789-abcdefgh";
/// A value inside a delivery body. It must never be printed by any command.
const BODY_CANARY: &str = "BODY-CANARY-7f3a91c2";
const EXAMPLE: &str =
    include_str!("../../../crates/reyin-flow/flows/examples/shopify-paid-label.reyinflow.json");
const ORDER: &str =
    include_str!("../../../crates/reyin-flow/flows/fixtures/shopify-order-paid.synthetic.json");

// ---- the real daemon ------------------------------------------------------------------------

struct Rig {
    dir: tempfile::TempDir,
    daemon: reyind::daemon::Daemon,
}

impl Rig {
    fn data(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }
}

async fn rig(automation: bool) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let mut config = reyind::config::Config {
        data_dir: data.clone(),
        ipp: reyind::config::IppSection {
            bind: vec!["127.0.0.1:0".parse().unwrap()],
            tls: reyind::config::TlsSection {
                mode: "disabled".to_string(),
                cert: None,
                key: None,
            },
            ..Default::default()
        },
        control: reyind::config::ControlSection {
            socket: Some(data.join("reyind.sock")),
            require_token: true,
            ..Default::default()
        },
        ..Default::default()
    };
    if automation {
        let secrets = data.join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o700)).unwrap();
        let file = secrets.join("whsec-file");
        std::fs::write(&file, format!("{SECRET}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        config.automation.enabled = true;
        // The aliases the example flow names: a printer of this daemon and a label document.
        let tpl = std::fs::canonicalize(&data).unwrap().join("tpl");
        std::fs::create_dir_all(&tpl).unwrap();
        std::fs::write(
            tpl.join("shipping-label.json"),
            shipping_template().to_string(),
        )
        .unwrap();
        config
            .automation
            .printers
            .insert("label-printer".into(), SIM_PRINTER.to_owned());
        config.automation.templates.insert(
            "shipping-label".into(),
            format!("file:{}", tpl.join("shipping-label.json").display()),
        );
        config.automation.hooks.listen = "127.0.0.1:0".into();
        config
            .automation
            .connections
            .push(reyind::config::ConnectionSection {
                name: "shop".into(),
                preset: "shopify".into(),
                secret: "file:whsec-file".into(),
                ..Default::default()
            });
    }
    let daemon = reyind::daemon::start(&config, true, false)
        .await
        .expect("daemon start");
    Rig { dir, daemon }
}

/// Run the real binary on pipes (never a terminal) off the async threads.
async fn cli(data: &Path, args: &[&str]) -> Output {
    let data = data.to_path_buf();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        reyin()
            .arg("--data-dir")
            .arg(&data)
            .args(&refs)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

/// Run the real binary on a pseudo-terminal. `typed` is sent when the prompt shows
/// `wait_for` (or at once when it is empty); returns the exit code and the terminal text.
async fn on_terminal(
    data: &Path,
    args: &[&str],
    streams: Streams,
    wait_for: &str,
    typed: &str,
) -> (i32, String) {
    let data = data.to_path_buf();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let wait_for = wait_for.to_owned();
    let typed = typed.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut command = reyin();
        command.arg("--data-dir").arg(&data).args(&args);
        let mut terminal = pty::spawn(command, streams);
        let mut seen = String::new();
        if !wait_for.is_empty() {
            assert!(
                terminal.read_until(&wait_for, &mut seen),
                "no prompt {wait_for:?} in {seen:?}"
            );
        }
        if !typed.is_empty() {
            terminal.master.write_all(typed.as_bytes()).unwrap();
        }
        terminal.finish(seen)
    })
    .await
    .unwrap()
}

fn no_canary(output: &Output) {
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!all.contains(SECRET), "the secret was printed: {all}");
    assert!(!all.contains(BODY_CANARY), "a body was printed: {all}");
}

fn sign(body: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(body);
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

/// Send one signed Shopify delivery to the listener; returns the HTTP status.
fn deliver(addr: &str, id: &str) -> u16 {
    // A fresh order number per delivery id, so no two deliveries are the same order.
    let n: u64 = id.bytes().map(u64::from).sum::<u64>() * 7919;
    let mut order: Value = serde_json::from_str(ORDER).unwrap();
    let mut order = order["payload"].take();
    order["id"] = json!(n);
    order["note"] = json!(BODY_CANARY);
    let body = order.to_string();
    let request = format!(
        "POST /hooks/shop HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         X-Shopify-Hmac-Sha256: {}\r\nX-Shopify-Webhook-Id: {id}\r\nX-Shopify-Topic: orders/paid\r\n\
         Content-Length: {}\r\n\r\n{body}",
        sign(body.as_bytes()),
        body.len()
    );
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out);
    String::from_utf8_lossy(&out)
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// A label document with the six variables of the example flow's `print_label` step.
fn shipping_template() -> Value {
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

/// One control-socket call made by the test itself (the CLI has no flow commands yet).
fn rpc(data: &Path, method: &str, params: Value) -> Value {
    use std::os::unix::net::UnixStream;
    let token = std::fs::read_to_string(data.join("control.token")).unwrap_or_default();
    let stream = UnixStream::connect(data.join("reyind.sock")).unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut ask = |id: u64, method: &str, params: Value| -> Value {
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(writer, "{line}").unwrap();
        let mut reply = String::new();
        reader.read_line(&mut reply).unwrap();
        serde_json::from_str(&reply).unwrap()
    };
    let auth = ask(1, "auth", json!({"token": token.trim()}));
    assert_eq!(auth["result"]["authenticated"], true, "{auth}");
    let reply = ask(2, method, params);
    assert!(reply.get("error").is_none(), "{method}: {reply}");
    reply["result"].clone()
}

/// The example flow imported and enabled, then automation paused: a delivery of `shop` then
/// stays `pending` (without a matching flow the hand-off drops it at once). Returns the
/// address of the listener.
async fn hold(data: &Path) -> String {
    let data2 = data.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let bindings = json!({"connections": {"shop": "shop"},
                              "printers": {"label-printer": "label-printer"},
                              "templates": {"shipping-label": "shipping-label"}});
        let imported = rpc(
            &data2,
            "flow.import",
            json!({"flow": {"inline": EXAMPLE},
                   "bindings": bindings,
                   "idempotency_key": "test-import-0123456789"}),
        );
        // An import only holds the flow; the approval stores it (the test is the person).
        rpc(
            &data2,
            "flow.approve_import",
            json!({"flow_id": imported["flow_id"], "revision": imported["revision"],
                   "bindings": bindings, "summary_hash": imported["summary_hash"],
                   "confirm": true, "idempotency_key": "test-approve-0123456789"}),
        );
        rpc(
            &data2,
            "flow.set_enabled",
            json!({"flow_id": "example-shopify-paid-label", "enabled": true,
                   "idempotency_key": "test-enable-0123456789"}),
        );
    })
    .await
    .unwrap();
    assert_exit(&cli(data, &["automation", "pause"]).await, 0);
    listener_addr(data).await
}

async fn listener_addr(data: &Path) -> String {
    let out = cli(data, &["--json", "hooks", "status"]).await;
    assert_exit(&out, 0);
    json(&out)["listener"]["bind"].as_str().unwrap().to_owned()
}

async fn pending_rows(data: &Path) -> Vec<Value> {
    let out = cli(
        data,
        &[
            "--json",
            "hooks",
            "deliveries",
            "shop",
            "--state",
            "pending",
        ],
    )
    .await;
    assert_exit(&out, 0);
    json(&out)["deliveries"].as_array().unwrap().clone()
}

// ---- the fake daemon ------------------------------------------------------------------------

enum Reply {
    Result(Value),
    Error(i64, &'static str, Value),
    /// The bytes as they are (a hostile or broken answer); the id is not added.
    Raw(Vec<u8>),
    /// Close the connection without answering (a reply lost after the request was written).
    Close,
}

type Handler = dyn Fn(&str, &Value) -> Reply + Send + Sync;

/// A scripted control socket: every request is recorded; `auth` always succeeds.
struct Fake {
    log: Arc<Mutex<Vec<(String, Value)>>>,
    connections: Arc<Mutex<u32>>,
}

impl Fake {
    fn start(dir: &Path, handler: Arc<Handler>) -> Self {
        let listener = UnixListener::bind(dir.join("reyind.sock")).unwrap();
        let log: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let connections: Arc<Mutex<u32>> = Arc::default();
        let (log2, connections2) = (Arc::clone(&log), Arc::clone(&connections));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                *connections2.lock().unwrap() += 1;
                let (log, handler) = (Arc::clone(&log2), Arc::clone(&handler));
                std::thread::spawn(move || {
                    let mut writer = stream.try_clone().unwrap();
                    for line in BufReader::new(stream).lines() {
                        let Ok(line) = line else { break };
                        let request: Value = serde_json::from_str(&line).unwrap();
                        let (id, method) = (
                            request["id"].clone(),
                            request["method"].as_str().unwrap().to_owned(),
                        );
                        let params = request["params"].clone();
                        log.lock().unwrap().push((method.clone(), params.clone()));
                        let reply = if method == "auth" {
                            Reply::Result(json!({"authenticated": true}))
                        } else {
                            handler(&method, &params)
                        };
                        let bytes = match reply {
                            Reply::Result(r) => {
                                format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "result": r}))
                                    .into_bytes()
                            }
                            Reply::Error(code, message, data) => format!(
                                "{}\n",
                                json!({"jsonrpc": "2.0", "id": id, "error":
                                    {"code": code, "message": message, "data": data}})
                            )
                            .into_bytes(),
                            Reply::Raw(b) => b,
                            Reply::Close => break,
                        };
                        if writer.write_all(&bytes).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        Self { log, connections }
    }

    fn methods(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }

    fn params_of(&self, method: &str) -> Vec<Value> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }
}

fn info(features: &[&str]) -> Value {
    json!({"api_version": "1.0", "daemon_version": "t", "features": features,
           "limits": {}, "deprecated": [], "legacy_methods": []})
}

fn fake_with(dir: &Path, features: &'static [&'static str], rest: Arc<Handler>) -> Fake {
    Fake::start(
        dir,
        Arc::new(move |method: &str, params: &Value| {
            if method == "api.info" {
                Reply::Result(info(features))
            } else {
                rest(method, params)
            }
        }),
    )
}

const ALL: &[&str] = &["batch", "flow", "hooks"];

// ---- tests: no daemon ------------------------------------------------------------------------

#[tokio::test]
async fn automation_commands_use_the_control_socket_only() {
    // With no daemon every command is a transport failure (exit 5) and the data directory is
    // exactly as it was: nothing is created, not the directory, not a database, not a journal.
    let missing = tempfile::tempdir().unwrap();
    let absent = missing.path().join("never-created");
    let empty = tempfile::tempdir().unwrap();
    for target in [absent.as_path(), empty.path()] {
        for args in [
            vec!["automation", "pause"],
            vec!["automation", "status"],
            vec!["hooks", "status"],
            vec!["hooks", "check-secret", "shop"],
            vec!["hooks", "deliveries", "shop"],
            vec!["hooks", "purge", "--yes"],
            vec!["hooks", "poll", "shop", "orders/paid"],
            vec!["hooks", "quarantine", "shop"],
            vec!["hooks", "connections"],
        ] {
            let out = cli(target, &args).await;
            assert_exit(&out, 5);
            assert!(
                stderr(&out).contains("cannot connect"),
                "{args:?}: {}",
                stderr(&out)
            );
        }
    }
    assert!(!absent.exists(), "the data directory was created");
    assert_eq!(
        std::fs::read_dir(empty.path()).unwrap().count(),
        0,
        "a file was created"
    );
    // The terminal commands need a terminal before they contact anything.
    for args in [
        vec!["automation", "resume"],
        vec!["hooks", "release", "shop"],
        vec!["hooks", "purge"],
    ] {
        let out = cli(empty.path(), &args).await;
        assert_exit(&out, 1);
    }
    assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0);
}

// ---- tests: automation -----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automation_pause_needs_no_confirmation() {
    let rig = rig(true).await;
    let data = rig.data();
    let out = cli(&data, &["--json", "automation", "pause"]).await;
    assert_exit(&out, 0);
    assert_schema("automation-change.schema.json", &json(&out));
    assert_eq!(json(&out)["paused"], true);
    let status = cli(&data, &["--json", "automation", "status"]).await;
    assert_exit(&status, 0);
    assert_schema("automation-status.schema.json", &json(&status));
    assert_eq!(json(&status)["paused"], true);
    let human = cli(&data, &["automation", "status"]).await;
    assert!(String::from_utf8_lossy(&human.stdout).contains("paused\tyes"));
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automation_resume_non_tty_refused() {
    let rig = rig(true).await;
    let data = rig.data();
    assert_exit(&cli(&data, &["automation", "pause"]).await, 0);
    // A pipe that even holds the right answer: nothing asks, nothing resumes.
    let data2 = data.clone();
    let out = tokio::task::spawn_blocking(move || {
        let mut child = reyin()
            .arg("--data-dir")
            .arg(&data2)
            .args(["--json", "automation", "resume"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The command may refuse and exit before it reads: a broken pipe is the expected outcome.
        let _ = child.stdin.take().unwrap().write_all(b"RESUME\n");
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert_exit(&out, 1);
    // No environment variable and no flag turns a pipe into a terminal.
    for var in [
        "REYIN_ASSUME_TTY",
        "REYIN_INTERACTIVE",
        "REYIN_TTY",
        "TERM",
        "CI",
        "REYIN_YES",
    ] {
        let out = run_with_env(&data, &["automation", "resume"], &[(var, Some("1"))]);
        assert_exit(&out, 1);
    }
    let status = cli(&data, &["--json", "automation", "status"]).await;
    assert_eq!(json(&status)["paused"], true, "the daemon stayed paused");
    // One stream on a terminal is still not enough, and a typed answer waiting there is
    // never read.
    for streams in [Streams::StdinOnly, Streams::StdoutOnly] {
        let (code, text) =
            on_terminal(&data, &["automation", "resume"], streams, "", "RESUME\n").await;
        assert_eq!(code, 1, "{text}");
        assert!(!text.contains("Type RESUME"), "a prompt was shown: {text}");
    }
    let status = cli(&data, &["--json", "automation", "status"]).await;
    assert_eq!(json(&status)["paused"], true);
    rig.daemon.shutdown().await;
}

#[test]
fn automation_resume_never_sends_confirm_without_a_terminal() {
    // The scripted daemon records every request: the refused commands send no `confirm`
    // member (and `resume` and `release` send no request at all).
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Result(json!({"paused": false, "connection": "shop", "quarantined": false}))
        }),
    );
    for args in [
        vec!["automation", "resume"],
        vec!["hooks", "release", "shop"],
        vec![
            "automation",
            "resume",
            "--idempotency-key",
            "k-0123456789abcdef",
        ],
    ] {
        let out = run(dir.path(), &args);
        assert_exit(&out, 1);
    }
    let log = fake.log.lock().unwrap();
    assert!(
        log.iter().all(|(_, p)| p.get("confirm").is_none()),
        "{log:?}"
    );
    assert!(
        log.iter()
            .all(|(m, _)| m != "automation.resume" && m != "connection.release"),
        "{log:?}"
    );
    assert_eq!(
        *fake.connections.lock().unwrap(),
        0,
        "the daemon was not contacted"
    );
}

#[test]
fn automation_resume_yes_flag_does_not_exist() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["automation", "resume", "--yes"],
        vec!["hooks", "release", "shop", "--yes"],
        vec!["automation", "resume", "-y"],
    ] {
        let out = run(dir.path(), &args);
        assert_exit(&out, 1);
        assert!(
            stderr(&out).contains("unexpected argument"),
            "{}",
            stderr(&out)
        );
    }
    // ... and the help names no such flag for them.
    for args in [
        ["automation", "resume", "--help"],
        ["hooks", "release", "--help"],
    ] {
        let out = run(dir.path(), &args);
        assert!(!String::from_utf8_lossy(&out.stdout).contains("--yes"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automation_resume_interactive_confirm_resumes() {
    let rig = rig(true).await;
    let data = rig.data();
    assert_exit(&cli(&data, &["automation", "pause"]).await, 0);
    // A wrong answer changes nothing.
    let (code, text) = on_terminal(
        &data,
        &["automation", "resume"],
        Streams::All,
        "Type RESUME",
        "yes\n",
    )
    .await;
    assert_eq!(code, 1, "{text}");
    let status = cli(&data, &["--json", "automation", "status"]).await;
    assert_eq!(json(&status)["paused"], true);
    // The typed word resumes.
    let (code, text) = on_terminal(
        &data,
        &["automation", "resume"],
        Streams::All,
        "Type RESUME",
        "RESUME\n",
    )
    .await;
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("resumed"), "{text}");
    let status = cli(&data, &["--json", "automation", "status"]).await;
    assert_eq!(json(&status)["paused"], false);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automation_resume_confirmation_reaches_the_daemon_as_confirm_true() {
    // On a terminal the typed answer sends `confirm: true` and a generated key, once.
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| Reply::Result(json!({"paused": false}))),
    );
    let (code, text) = on_terminal(
        dir.path(),
        &["automation", "resume"],
        Streams::All,
        "Type RESUME",
        "RESUME\n",
    )
    .await;
    assert_eq!(code, 0, "{text}");
    let sent = fake.params_of("automation.resume");
    assert_eq!(sent.len(), 1, "{:?}", fake.methods());
    assert_eq!(sent[0]["confirm"], true);
    assert!(
        sent[0]["idempotency_key"]
            .as_str()
            .unwrap()
            .starts_with("cli-")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automation_disabled_reports_clear_message() {
    let rig = rig(false).await;
    let data = rig.data();
    for args in [
        vec!["automation", "pause"],
        vec!["automation", "status"],
        vec!["hooks", "status"],
    ] {
        let out = cli(&data, &args).await;
        assert_exit(&out, 1);
        assert!(stderr(&out).contains("not enabled"), "{}", stderr(&out));
    }
    let out = cli(&data, &["--json", "automation", "pause"]).await;
    assert_exit(&out, 1);
    assert_schema("error.schema.json", &json(&out));
    // The daemon's own answer, `-32013`, maps to the same class.
    let dir = tempfile::tempdir().unwrap();
    let _fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Error(
                -32013,
                "automation disabled",
                json!({"detail": "automation is not enabled", "issues": []}),
            )
        }),
    );
    let out = run(dir.path(), &["automation", "pause"]);
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("automation is not enabled"));
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_token_exit_class() {
    let rig = rig(true).await;
    let data = rig.data();
    std::fs::write(data.join("control.token"), "not-the-token").unwrap();
    for args in [vec!["automation", "status"], vec!["hooks", "status"]] {
        let out = cli(&data, &args).await;
        assert_exit(&out, 5);
    }
    rig.daemon.shutdown().await;
}

#[test]
fn feature_missing_checked_via_api_info() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        &["batch", "flow"],
        Arc::new(|_, _| Reply::Result(json!({}))),
    );
    let out = run(dir.path(), &["hooks", "status"]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("does not offer the hooks methods"),
        "{}",
        stderr(&out)
    );
    assert_eq!(
        fake.methods(),
        vec!["auth", "api.info"],
        "no hooks call was made"
    );
    // A daemon without the namespaces at all (api.info unknown) is named too.
    let dir = tempfile::tempdir().unwrap();
    let _old = Fake::start(
        dir.path(),
        Arc::new(|_, _| Reply::Error(-32601, "method not found", Value::Null)),
    );
    let out = run(dir.path(), &["automation", "status"]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("does not serve the automation API"),
        "{}",
        stderr(&out)
    );
}

// ---- tests: hooks ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_status_and_connections_show_no_secret() {
    let rig = rig(true).await;
    let data = rig.data();
    for args in [
        vec!["hooks", "status"],
        vec!["--json", "hooks", "status"],
        vec!["hooks", "connections"],
        vec!["--json", "hooks", "connections"],
        vec!["hooks", "connections", "shop"],
        vec!["--json", "hooks", "connections", "shop"],
    ] {
        let out = cli(&data, &args).await;
        assert_exit(&out, 0);
        no_canary(&out);
    }
    let status = cli(&data, &["--json", "hooks", "status"]).await;
    assert_schema("hooks-status.schema.json", &json(&status));
    assert_eq!(json(&status)["connections"][0]["connection"], "shop");
    let list = cli(&data, &["--json", "hooks", "connections"]).await;
    assert_schema("hooks-connections.schema.json", &json(&list));
    let one = cli(&data, &["--json", "hooks", "connections", "shop"]).await;
    assert_schema("hooks-connection.schema.json", &json(&one));
    let human = cli(&data, &["hooks", "connections"]).await;
    assert!(String::from_utf8_lossy(&human.stdout).starts_with("shop\tshopify"));
    // An unknown name is "not found" (exit 2); a bad name never reaches the daemon (exit 1).
    assert_exit(&cli(&data, &["hooks", "connections", "nope"]).await, 2);
    assert_exit(&cli(&data, &["hooks", "connections", "Not Valid"]).await, 1);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_check_secret_prints_a_count_only() {
    let rig = rig(true).await;
    let data = rig.data();
    let out = cli(&data, &["--json", "hooks", "check-secret", "shop"]).await;
    assert_exit(&out, 0);
    assert_schema("hooks-check-secret.schema.json", &json(&out));
    assert_eq!(json(&out)["values"], 1);
    no_canary(&out);
    let human = cli(&data, &["hooks", "check-secret", "shop"]).await;
    assert_exit(&human, 0);
    let text = String::from_utf8_lossy(&human.stdout).into_owned();
    assert!(text.contains("1 value(s)"), "{text}");
    no_canary(&human);
    assert_exit(&cli(&data, &["hooks", "check-secret", "nope"]).await, 2);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_quarantine_release_roundtrip() {
    let rig = rig(true).await;
    let data = rig.data();
    let out = cli(&data, &["--json", "hooks", "quarantine", "shop"]).await;
    assert_exit(&out, 0);
    assert_schema("hooks-connection-state.schema.json", &json(&out));
    assert_eq!(json(&out)["quarantined"], true);
    let one = cli(&data, &["--json", "hooks", "connections", "shop"]).await;
    assert_eq!(json(&one)["quarantined"], true);
    // Unknown connection on quarantine: not found.
    assert_exit(&cli(&data, &["hooks", "quarantine", "nope"]).await, 2);
    // Release without a terminal is refused and the connection stays quarantined.
    let out = cli(&data, &["hooks", "release", "shop"]).await;
    assert_exit(&out, 1);
    let one = cli(&data, &["--json", "hooks", "connections", "shop"]).await;
    assert_eq!(json(&one)["quarantined"], true);
    // A wrong answer on a terminal changes nothing.
    let (code, text) = on_terminal(
        &data,
        &["hooks", "release", "shop"],
        Streams::All,
        "Type RELEASE shop",
        "RELEASE\n",
    )
    .await;
    assert_eq!(code, 1, "{text}");
    let one = cli(&data, &["--json", "hooks", "connections", "shop"]).await;
    assert_eq!(json(&one)["quarantined"], true);
    // The typed text releases it.
    let (code, text) = on_terminal(
        &data,
        &["hooks", "release", "shop"],
        Streams::All,
        "Type RELEASE shop",
        "RELEASE shop\n",
    )
    .await;
    assert_eq!(code, 0, "{text}");
    let one = cli(&data, &["--json", "hooks", "connections", "shop"]).await;
    assert_eq!(json(&one)["quarantined"], false);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_release_unknown_connection_exit_2() {
    let rig = rig(true).await;
    let data = rig.data();
    // On a terminal the unknown name is found out before anything is asked.
    let (code, text) =
        on_terminal(&data, &["hooks", "release", "nope"], Streams::All, "", "").await;
    assert_eq!(code, 2, "{text}");
    assert!(!text.contains("Type RELEASE"), "{text}");
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_release_non_tty_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| Reply::Result(json!({"connection": "shop", "quarantined": false}))),
    );
    let out = run(dir.path(), &["--json", "hooks", "release", "shop"]);
    assert_exit(&out, 1);
    assert_schema("error.schema.json", &json(&out));
    assert!(fake.methods().is_empty(), "{:?}", fake.methods());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_deliveries_lists_no_body_or_header() {
    let rig = rig(true).await;
    let data = rig.data();
    let addr = hold(&data).await;
    assert_eq!(deliver(&addr, "delivery-0001"), 200);
    let rows = pending_rows(&data).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    for args in [
        vec!["hooks", "deliveries", "shop"],
        vec!["--json", "hooks", "deliveries", "shop"],
        vec![
            "hooks",
            "deliveries",
            "shop",
            "--topic",
            "orders/paid",
            "--limit",
            "5",
        ],
        vec![
            "--json",
            "hooks",
            "deliveries",
            "shop",
            "--state",
            "pending",
            "--state",
            "done",
        ],
        vec!["hooks", "status"],
        vec!["--json", "hooks", "status"],
    ] {
        let out = cli(&data, &args).await;
        assert_exit(&out, 0);
        no_canary(&out);
    }
    let out = cli(&data, &["--json", "hooks", "deliveries", "shop"]).await;
    let doc = json(&out);
    assert_schema("hooks-deliveries.schema.json", &doc);
    assert_eq!(doc["deliveries"][0]["state"], "pending");
    // The human listing carries the id, the topic, the state and the size only.
    let human = cli(&data, &["hooks", "deliveries", "shop"]).await;
    let text = String::from_utf8_lossy(&human.stdout).into_owned();
    assert!(
        text.contains("orders/paid") && text.contains("pending"),
        "{text}"
    );
    // Unknown connection and bad paging are refused before or by the daemon.
    assert_exit(&cli(&data, &["hooks", "deliveries", "nope"]).await, 2);
    assert_exit(
        &cli(&data, &["hooks", "deliveries", "shop", "--limit", "101"]).await,
        1,
    );
    assert_exit(
        &cli(&data, &["hooks", "deliveries", "shop", "--cursor", "x1"]).await,
        1,
    );
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_purge_non_tty_needs_yes() {
    let rig = rig(true).await;
    let data = rig.data();
    let addr = hold(&data).await;
    assert_eq!(deliver(&addr, "delivery-0002"), 200);
    let out = cli(&data, &["hooks", "purge"]).await;
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("--yes"), "{}", stderr(&out));
    assert_eq!(pending_rows(&data).await.len(), 1, "nothing was purged");
    // A mixed terminal is not a terminal.
    let (code, text) = on_terminal(
        &data,
        &["hooks", "purge"],
        Streams::StdinOnly,
        "",
        "PURGE ALL\n",
    )
    .await;
    assert_eq!(code, 1, "{text}");
    assert_eq!(pending_rows(&data).await.len(), 1);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_purge_prompt_says_pending_will_not_print() {
    let rig = rig(true).await;
    let data = rig.data();
    let addr = hold(&data).await;
    assert_eq!(deliver(&addr, "delivery-0003"), 200);
    assert_eq!(deliver(&addr, "delivery-0004"), 200);
    // Declined: the prompt names the count, a wrong answer purges nothing.
    let (code, text) = on_terminal(
        &data,
        &["hooks", "purge", "shop"],
        Streams::All,
        "Type PURGE shop",
        "no\n",
    )
    .await;
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("2 pending deliveries become dropped_operator and will not print"),
        "{text}"
    );
    assert!(!text.contains(BODY_CANARY));
    assert_eq!(
        pending_rows(&data).await.len(),
        2,
        "declined changes nothing"
    );
    // Typed: both pending deliveries are dropped, and the answer says so.
    let (code, text) = on_terminal(
        &data,
        &["hooks", "purge", "shop"],
        Streams::All,
        "Type PURGE shop",
        "PURGE shop\n",
    )
    .await;
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("2 pending deliveries were dropped"), "{text}");
    assert!(pending_rows(&data).await.is_empty());
    let out = cli(
        &data,
        &[
            "--json",
            "hooks",
            "deliveries",
            "shop",
            "--state",
            "dropped_operator",
        ],
    )
    .await;
    assert_eq!(json(&out)["deliveries"].as_array().unwrap().len(), 2);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_purge_yes_flag_purges() {
    let rig = rig(true).await;
    let data = rig.data();
    let addr = hold(&data).await;
    assert_eq!(deliver(&addr, "delivery-0005"), 200);
    let out = cli(&data, &["--json", "hooks", "purge", "--yes"]).await;
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_schema("hooks-purge.schema.json", &doc);
    assert_eq!(doc["dropped"], 1);
    no_canary(&out);
    assert!(pending_rows(&data).await.is_empty());
    // On a real terminal `--yes` still asks nothing.
    assert_eq!(deliver(&addr, "delivery-0006"), 200);
    let (code, text) = on_terminal(&data, &["hooks", "purge", "--yes"], Streams::All, "", "").await;
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("Type PURGE"), "{text}");
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_purge_declined_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|method, _| match method {
            "hooks.status" => Reply::Result(json!({"connections": [{"connection": "shop"}]})),
            "hooks.deliveries" => Reply::Result(json!({
                "deliveries": [{"delivery_id": "d", "topic": "t", "received_at": 1,
                                "state": "pending", "body_bytes": 1, "body_sha256": "ab"}],
                "next_cursor": null})),
            _ => Reply::Result(json!({"purged": 1, "dropped": 1})),
        }),
    );
    let (code, text) = on_terminal(
        dir.path(),
        &["hooks", "purge"],
        Streams::All,
        "Type PURGE ALL",
        "\n",
    )
    .await;
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("1 pending deliveries become dropped_operator"),
        "{text}"
    );
    assert!(
        !fake.methods().contains(&"hooks.purge".to_owned()),
        "{:?}",
        fake.methods()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutation_key_generated_and_retry_with_flag_replays_once() {
    // Every mutating command sends a key: generated when none is given, the given one
    // otherwise; two runs without a flag use two different keys.
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Result(json!({"paused": true, "started": true, "poll_id": "p",
                                              "connection": "shop", "quarantined": true,
                                              "purged": 0, "dropped": 0}))
        }),
    );
    for _ in 0..2 {
        for args in [
            vec!["automation", "pause"],
            vec!["hooks", "quarantine", "shop"],
            vec!["hooks", "poll", "shop", "orders/paid"],
            vec!["hooks", "purge", "--yes"],
        ] {
            assert_exit(&run(dir.path(), &args), 0);
        }
    }
    for method in [
        "automation.pause",
        "connection.quarantine",
        "hooks.poll_now",
        "hooks.purge",
    ] {
        let keys: Vec<String> = fake
            .params_of(method)
            .iter()
            .map(|p| p["idempotency_key"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(keys.len(), 2, "{method}");
        assert_ne!(keys[0], keys[1], "{method}");
        for key in &keys {
            assert!((16..=128).contains(&key.len()), "{key}");
            assert!(
                key.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b)),
                "{key}"
            );
        }
    }
    // A scripted purge sends no cutoff taken from the clock: a retry with the same key is the
    // same request (a cutoff that moves with the second is an idempotency mismatch).
    assert!(
        fake.params_of("hooks.purge")
            .iter()
            .all(|p| p.get("before").is_none()),
        "{:?}",
        fake.params_of("hooks.purge")
    );
    // The given key is sent as it is; a key outside the grammar is refused before connecting.
    assert_exit(
        &run(
            dir.path(),
            &[
                "hooks",
                "purge",
                "--yes",
                "--idempotency-key",
                "retry-key-0123456789",
            ],
        ),
        0,
    );
    assert_eq!(
        fake.params_of("hooks.purge").last().unwrap()["idempotency_key"],
        "retry-key-0123456789"
    );
    let before = fake.methods().len();
    assert_exit(
        &run(
            dir.path(),
            &["hooks", "purge", "--yes", "--idempotency-key", "short"],
        ),
        1,
    );
    assert_eq!(fake.methods().len(), before, "a bad key reached the daemon");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_purge_with_the_same_key_acts_once() {
    let rig = rig(true).await;
    let data = rig.data();
    let addr = hold(&data).await;
    assert_eq!(deliver(&addr, "delivery-0007"), 200);
    let key = "retry-purge-0123456789";
    let first = cli(
        &data,
        &[
            "--json",
            "hooks",
            "purge",
            "--yes",
            "--idempotency-key",
            key,
        ],
    )
    .await;
    assert_exit(&first, 0);
    assert_eq!(json(&first)["dropped"], 1);
    // A second delivery arrives; the retry with the same key replays the first answer and
    // does not touch it.
    assert_eq!(deliver(&addr, "delivery-0008"), 200);
    let again = cli(
        &data,
        &[
            "--json",
            "hooks",
            "purge",
            "--yes",
            "--idempotency-key",
            key,
        ],
    )
    .await;
    assert_exit(&again, 0);
    let mut replayed = json(&again);
    assert_eq!(replayed["idempotent_replay"], true);
    assert_schema("hooks-purge.schema.json", &replayed);
    replayed
        .as_object_mut()
        .unwrap()
        .remove("idempotent_replay");
    assert_eq!(replayed, json(&first));
    assert_eq!(pending_rows(&data).await.len(), 1, "the retry acted again");
    // A new key acts.
    let other = cli(&data, &["--json", "hooks", "purge", "--yes"]).await;
    assert_eq!(json(&other)["dropped"], 1);
    assert!(pending_rows(&data).await.is_empty());
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_poll_now_starts() {
    // The real daemon has no poller for a connection without a shop: the answer is a class,
    // not a crash.
    let rig = rig(true).await;
    let data = rig.data();
    let out = cli(&data, &["hooks", "poll", "shop", "orders/paid"]).await;
    assert!(matches!(out.status.code(), Some(2 | 5)), "{out:?}");
    assert_exit(
        &cli(&data, &["hooks", "poll", "nope", "orders/paid"]).await,
        2,
    );
    rig.daemon.shutdown().await;
    // The scripted daemon starts one.
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Result(json!({"started": true, "poll_id": "p1", "connection": "shop"}))
        }),
    );
    let out = run(
        dir.path(),
        &["--json", "hooks", "poll", "shop", "orders/paid"],
    );
    assert_exit(&out, 0);
    assert_schema("hooks-poll.schema.json", &json(&out));
    let sent = fake.params_of("hooks.poll_now");
    assert_eq!(sent[0]["connection"], "shop");
    assert_eq!(sent[0]["topic"], "orders/paid");
}

// ---- tests: hostile answers, schemas ---------------------------------------------------------

#[test]
fn replies_are_bounded_matched_and_cleaned() {
    // Too large.
    let dir = tempfile::tempdir().unwrap();
    let _f = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            let mut line = vec![b'a'; 2 * 1024 * 1024];
            line.push(b'\n');
            Reply::Raw(line)
        }),
    );
    let out = run(dir.path(), &["automation", "pause"]);
    assert_exit(&out, 10);
    assert!(stderr(&out).contains("too large"), "{}", stderr(&out));
    // An answer to another request.
    let dir = tempfile::tempdir().unwrap();
    let _f = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Raw(b"{\"jsonrpc\":\"2.0\",\"id\":999,\"result\":{\"paused\":true}}\n".to_vec())
        }),
    );
    let out = run(dir.path(), &["automation", "pause"]);
    assert_exit(&out, 10);
    // Terminal control sequences in an error and in a result are written out, not sent.
    let dir = tempfile::tempdir().unwrap();
    let _f = fake_with(
        dir.path(),
        ALL,
        Arc::new(|method, _| match method {
            "automation.pause" => Reply::Error(
                -32011,
                "conflict\u{1b}[2J",
                json!({"detail": "x\u{1b}]0;title\u{7}"}),
            ),
            _ => Reply::Result(
                json!({"connections": [{"connection": "a\u{1b}[31m", "preset": "p",
                  "secret_present": true, "flows": 0}], "next_cursor": null}),
            ),
        }),
    );
    let out = run(dir.path(), &["automation", "pause"]);
    assert_exit(&out, 1);
    assert!(!stderr(&out).contains('\u{1b}'), "{:?}", stderr(&out));
    let out = run(dir.path(), &["hooks", "connections"]);
    assert!(!String::from_utf8_lossy(&out.stdout).contains('\u{1b}'));
    let out = run(dir.path(), &["--json", "hooks", "connections"]);
    assert!(!String::from_utf8_lossy(&out.stdout).contains('\u{1b}'));
}

#[test]
fn a_listing_never_prints_a_body_or_header_a_daemon_sends() {
    // Even if a daemon put one in a row, the client keeps only the metadata fields.
    let dir = tempfile::tempdir().unwrap();
    let _f = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Result(json!({"deliveries": [{
                "delivery_id": "d1", "topic": "orders/paid", "received_at": 5,
                "state": "pending", "body_bytes": 9, "body_sha256": "ab",
                "body": BODY_CANARY, "headers": {"authorization": SECRET}}],
                "next_cursor": null}))
        }),
    );
    for args in [
        vec!["hooks", "deliveries", "shop"],
        vec!["--json", "hooks", "deliveries", "shop"],
    ] {
        let out = run(dir.path(), &args);
        assert_exit(&out, 0);
        no_canary(&out);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn json_outputs_validate_against_schemas() {
    let rig = rig(true).await;
    let data = rig.data();
    let value = |out: &Output| json(out);
    let out = cli(&data, &["--json", "automation", "status"]).await;
    assert_schema("automation-status.schema.json", &value(&out));
    let out = cli(&data, &["--json", "automation", "pause"]).await;
    assert_schema("automation-change.schema.json", &value(&out));
    let out = cli(&data, &["--json", "hooks", "status"]).await;
    assert_schema("hooks-status.schema.json", &value(&out));
    let out = cli(&data, &["--json", "hooks", "check-secret", "shop"]).await;
    assert_schema("hooks-check-secret.schema.json", &value(&out));
    let out = cli(&data, &["--json", "hooks", "deliveries", "shop"]).await;
    assert_schema("hooks-deliveries.schema.json", &value(&out));
    let out = cli(&data, &["--json", "hooks", "connections"]).await;
    assert_schema("hooks-connections.schema.json", &value(&out));
    let out = cli(&data, &["--json", "hooks", "connections", "shop"]).await;
    assert_schema("hooks-connection.schema.json", &value(&out));
    let out = cli(&data, &["--json", "hooks", "quarantine", "shop"]).await;
    assert_schema("hooks-connection-state.schema.json", &value(&out));
    let out = cli(&data, &["--json", "hooks", "purge", "--yes"]).await;
    assert_schema("hooks-purge.schema.json", &value(&out));
    // Errors keep the error schema.
    let out = cli(&data, &["--json", "hooks", "connections", "nope"]).await;
    assert_exit(&out, 2);
    assert_schema("error.schema.json", &value(&out));
    rig.daemon.shutdown().await;
}

/// The existing daemon suite stays what it was: the extracted client keeps `reyin daemon`
/// behaviour (the full suite is `daemon_rpc.rs`; this is the cheap cross-check that the shared
/// client still serves it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_status_still_works_through_the_shared_client() {
    let rig = rig(true).await;
    let out = cli(&rig.data(), &["--json", "daemon", "status"]).await;
    assert_exit(&out, 0);
    assert_schema("daemon.schema.json", &json(&out));
    rig.daemon.shutdown().await;
}

// ---- further cases -------------------------------------

/// A scripted daemon whose `api.info` answers after `delay`: time for a test to put input on
/// the terminal before the command shows its prompt.
fn slow_fake(dir: &Path, delay: std::time::Duration) -> Fake {
    Fake::start(
        dir,
        Arc::new(move |method: &str, _params: &Value| {
            if method == "api.info" {
                std::thread::sleep(delay);
                Reply::Result(info(ALL))
            } else {
                Reply::Result(json!({"paused": false, "connection": "shop", "quarantined": false}))
            }
        }),
    )
}

/// An answer that is already waiting on the terminal when the prompt appears (text pasted
/// after the command line) is thrown away: it is not the person's reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_terminal_input_is_not_taken_as_the_answer() {
    for (args, typed, method) in [
        (
            vec!["automation", "resume"],
            "RESUME\n",
            "automation.resume",
        ),
        (
            vec!["hooks", "release", "shop"],
            "RELEASE shop\n",
            "connection.release",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let fake = slow_fake(dir.path(), std::time::Duration::from_millis(1500));
        let data = dir.path().to_path_buf();
        let (args, typed) = (args.clone(), typed.to_owned());
        let (code, text) = tokio::task::spawn_blocking(move || {
            let mut command = reyin();
            command.arg("--data-dir").arg(&data).args(&args);
            let mut terminal = pty::spawn(command, Streams::All);
            // The answer goes in before the command has shown any prompt.
            terminal.master.write_all(typed.as_bytes()).unwrap();
            let mut seen = String::new();
            assert!(terminal.read_until("to continue", &mut seen), "{seen:?}");
            // The person then types nothing useful: an empty line.
            terminal.master.write_all(b"\n").unwrap();
            terminal.finish(seen)
        })
        .await
        .unwrap();
        assert_eq!(code, 1, "{text}");
        assert!(
            !fake.methods().contains(&method.to_owned()),
            "the queued answer was taken: {:?}",
            fake.methods()
        );
    }
}

#[test]
fn a_symlinked_control_socket_or_token_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let real = tempfile::tempdir().unwrap();
    let fake = fake_with(
        real.path(),
        ALL,
        Arc::new(|_, _| Reply::Result(json!({"paused": true}))),
    );
    std::os::unix::fs::symlink(
        real.path().join("reyind.sock"),
        dir.path().join("reyind.sock"),
    )
    .unwrap();
    let out = run(dir.path(), &["automation", "pause"]);
    assert_exit(&out, 5);
    assert!(stderr(&out).contains("symbolic link"), "{}", stderr(&out));
    assert_eq!(
        *fake.connections.lock().unwrap(),
        0,
        "the socket behind the link was used"
    );
    // A token that is a link is not read (the daemon would answer unauthorized).
    let plain = tempfile::tempdir().unwrap();
    let fake = fake_with(
        plain.path(),
        ALL,
        Arc::new(|_, _| Reply::Result(json!({"paused": true}))),
    );
    let secret = real.path().join("token-target");
    std::fs::write(&secret, "TOKEN-VALUE").unwrap();
    std::os::unix::fs::symlink(&secret, plain.path().join("control.token")).unwrap();
    assert_exit(&run(plain.path(), &["automation", "pause"]), 0);
    let auth = fake.params_of("auth");
    assert_eq!(auth[0]["token"], "", "a linked token was read: {auth:?}");
}

#[test]
fn a_lost_reply_names_the_key_to_repeat_the_change_with() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|method, _| match method {
            "hooks.purge" | "automation.pause" | "hooks.quarantine" => Reply::Close,
            "connection.quarantine" => Reply::Close,
            _ => Reply::Error(-32011, "conflict", json!({"detail": "state"})),
        }),
    );
    // A change whose reply never came: the generated key is in the error (text and JSON).
    let out = run(dir.path(), &["hooks", "purge", "--yes"]);
    assert_exit(&out, 5);
    let text = stderr(&out);
    let key = text
        .split("--idempotency-key ")
        .nth(1)
        .unwrap_or_else(|| panic!("{text}"))
        .trim()
        .to_owned();
    assert!(key.starts_with("cli-"), "{key}");
    let out = run(dir.path(), &["--json", "hooks", "quarantine", "shop"]);
    assert_exit(&out, 5);
    assert!(
        json(&out)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--idempotency-key cli-")
    );
    // A given key is named as it is.
    let out = run(
        dir.path(),
        &[
            "automation",
            "pause",
            "--idempotency-key",
            "my-own-key-0123456789",
        ],
    );
    assert!(
        stderr(&out).contains("--idempotency-key my-own-key-0123456789"),
        "{}",
        stderr(&out)
    );
    // A definite answer (a conflict) and a read carry no such advice.
    let out = run(dir.path(), &["hooks", "poll", "shop", "orders/paid"]);
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("conflict"), "{}", stderr(&out));
    assert!(!stderr(&out).contains("outcome may be unknown"));
    let out = run(dir.path(), &["hooks", "status"]);
    assert!(
        !stderr(&out).contains("--idempotency-key"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interactive_purge_prints_the_cutoff_to_repeat_it_with() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|method, _| match method {
            "hooks.status" => Reply::Result(json!({"connections": []})),
            _ => Reply::Result(json!({"purged": 0, "dropped": 0})),
        }),
    );
    let (code, text) = on_terminal(
        dir.path(),
        &["hooks", "purge"],
        Streams::All,
        "Type PURGE ALL",
        "PURGE ALL\n",
    )
    .await;
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("to repeat this purge, pass --before "),
        "{text}"
    );
    // With the cutoff given there is nothing to add.
    let (code, text) = on_terminal(
        dir.path(),
        &["hooks", "purge", "--before", "100"],
        Streams::All,
        "Type PURGE ALL",
        "PURGE ALL\n",
    )
    .await;
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("to repeat this purge"), "{text}");
}

#[test]
fn connections_with_a_name_refuses_paging_flags() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(dir.path(), ALL, Arc::new(|_, _| Reply::Result(json!({}))));
    assert_exit(
        &run(
            dir.path(),
            &["hooks", "connections", "shop", "--limit", "5"],
        ),
        1,
    );
    assert_exit(
        &run(
            dir.path(),
            &["hooks", "connections", "shop", "--cursor", "1"],
        ),
        1,
    );
    assert!(!fake.methods().contains(&"connection.get".to_owned()));
}
