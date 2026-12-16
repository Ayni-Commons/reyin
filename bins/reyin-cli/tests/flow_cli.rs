// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `reyin flow` against a real `reyind` control socket, and against a scripted fake daemon for
//! what a real one cannot be made to do (record every request, answer hostile text, report a
//! run over a print cap, lose a reply).
//!
//! The commands talk to the daemon only over its control socket. Approving a held
//! flow, confirming a run and resolving an interrupted run each need the typed answer of a
//! person on a terminal: the interactive cases run the real binary on a pseudo-terminal, the
//! refusals run it on pipes. The harness (the rig, the fake daemon, the terminal runner) is
//! the one of `automation_cli.rs`, kept as a copy so each test file stands alone.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;
use common::pty::{self, Streams};
use common::*;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// A 40-byte signing secret (the daemon asks for at least 32). It must never be printed.
const SECRET: &str = "WEBHOOK-SECRET-CANARY-0123456789-abcdefgh";
/// A value inside a trigger payload. It must never be printed by any command.
const PAYLOAD_CANARY: &str = "PAYLOAD-CANARY-5c1e88d4";
const EXAMPLE: &str =
    include_str!("../../../crates/reyin-flow/flows/examples/shopify-paid-label.reyinflow.json");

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

/// A label document with the six variables of the example flow's `print_label` step.
fn shipping_template() -> Value {
    let doc = reyin::templates::builtin::get("builtin:asset-tag").unwrap();
    let mut v = serde_json::to_value(&doc).unwrap();
    let text = |id: &str, y: i64, expr: &str| {
        json!({"type": "text", "id": id, "frame": {"x": 2000, "y": y, "w": 40000, "h": 5000},
               "text": expr, "sizePt": 8, "weight": 400, "align": "left", "valign": "top", "fit": "clip"})
    };
    v["elements"] = json!([
        text("sender-line", 1000, "{{sender}}"),
        text("order-line", 7000, "{{order_no}}"),
        text("name-line", 13000, "{{recipient}}"),
    ]);
    let var = |key: &str, required: bool| json!({"key": key, "kind": {"type": "text", "maxLen": 80}, "label": key, "required": required});
    v["variables"] = json!([
        var("sender", false),
        var("order_no", true),
        var("recipient", false),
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

// ---- the fake daemon ------------------------------------------------------------------------

enum Reply {
    Result(Value),
    Error(i64, &'static str, Value),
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

// ---- helpers -----------------------------------------------------------------------------------

/// The example flow with its connection alias changed, so a binding has a rename to report.
fn renamed_example() -> String {
    EXAMPLE.replace("\"shop\"", "\"store\"")
}

fn manual_flow() -> String {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": "manual-hello", "name": "Hello", "revision": 1,
        "trigger": {"kind": "manual"},
        "steps": [{"id": "s1", "kind": "set_variable", "params": {"name": "greeting", "value": "hello"}}]
    })
    .to_string()
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The binds of the example flow to this host's names.
const BINDS: [&str; 6] = [
    "--bind",
    "connection:shop=shop",
    "--bind",
    "printer:label-printer=label-printer",
    "--bind",
    "template:shipping-label=shipping-label",
];

/// The same binds for the renamed example (alias `store` is the host's `shop`).
const RENAME_BINDS: [&str; 6] = [
    "--bind",
    "connection:store=shop",
    "--bind",
    "printer:label-printer=label-printer",
    "--bind",
    "template:shipping-label=shipping-label",
];

fn with<'a>(head: &[&'a str], tail: &[&'a str]) -> Vec<&'a str> {
    head.iter().chain(tail).copied().collect()
}

/// The bindings the `BINDS` flags make, as the daemon takes them.
fn example_bindings() -> Value {
    json!({"connections": {"shop": "shop"}, "printers": {"label-printer": "label-printer"},
           "templates": {"shipping-label": "shipping-label"}})
}

/// The bindings the `RENAME_BINDS` flags make.
fn rename_bindings() -> Value {
    json!({"connections": {"store": "shop"}, "printers": {"label-printer": "label-printer"},
           "templates": {"shipping-label": "shipping-label"}})
}

/// A flow that needs no binding.
fn no_bindings() -> Value {
    json!({"connections": {}, "printers": {}, "templates": {}})
}

/// What `reyin flow approve` sends after the typed answer, made by the test itself (the typed
/// answer has its own tests): read the held revision with `bindings`, approve its hash with
/// `confirm`. An import only holds a flow, so a test that needs a stored one calls this.
async fn approve_held(data: &Path, id: &str, bindings: Value) -> Value {
    let (data, id) = (data.to_path_buf(), id.to_owned());
    tokio::task::spawn_blocking(move || {
        let shown = rpc(
            &data,
            "flow.get",
            json!({"flow_id": id, "bindings": bindings}),
        );
        let held = if shown["state"] == "imported_inactive" {
            &shown
        } else {
            &shown["held"]
        };
        rpc(
            &data,
            "flow.approve_import",
            json!({"flow_id": id, "revision": held["revision"], "bindings": bindings,
                   "summary_hash": held["summary_hash"], "confirm": true,
                   "idempotency_key": format!("test-approve-{id}-0123456789")}),
        )
    })
    .await
    .unwrap()
}

const HASH: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

fn held_reply(hash: &str, revision: u64) -> Value {
    json!({
        "flow": {"steps": [{"id": "label", "kind": "print_label", "name": "Print the label",
                            "when": {"op": "eq", "path": "trigger.payload.financial_status",
                                     "value": "paid"},
                            "params": {"copies": 3, "data": {"recipient": "{{ trigger.payload.email }}"}}},
                           {"id": "tell", "kind": "http_request",
                            "params": {"method": "GET", "query": {"fields": "email,phone"}}}],
                 "history": {"keep": ["trigger.payload.email"]}},
        "revision": revision, "enabled": false, "state": "imported_inactive", "approved": false,
        "summary": {
            "trigger": {"kind": "webhook", "connection": "shop", "topic": "orders/paid"},
            "printers": ["label-printer"], "templates": ["shipping-label"],
            "destinations": [{"alias": "crm", "kind": "crm", "requests": ["POST /orders"]}],
            "outbound_fields": [{"destination": "crm", "path": "trigger.payload.name"}],
            "step_kinds": {"print_label": 1}, "prints": true, "max_prints_per_run": 5,
            "print_steps": [{"step": "label", "kind": "print_label", "copies": 3}],
            "copies_total": 3,
            "notifications": [{"step": "tell", "connection": "local", "message": "label printed"}],
            "renamed_connections": [{"alias": "store", "host": "shop"}],
            "notices": ["QR-CONTENT-BUYER-CHOSEN: shown to the person"], "hash": hash
        },
        "summary_hash": hash
    })
}

const RUN: &str = "run-0123456789abcdef0123456789abcdef";

fn run_status(state: &str) -> Value {
    json!({"state": state, "seq": 5, "batches": [],
           "steps": [{"step": "label", "state": "pending", "attempts": 1, "error_code": null}]})
}

/// A fake that answers the flow methods the interactive commands use.
fn flow_fake(dir: &Path, state: &'static str) -> Fake {
    fake_with(
        dir,
        ALL,
        Arc::new(move |method, params| match method {
            "flow.get" => Reply::Result(held_reply(HASH, 2)),
            "flow.run_status" => Reply::Result(run_status(state)),
            "flow.approve_import" => Reply::Result(json!({
                "flow_id": params["flow_id"], "revision": 2, "state": "inactive",
                "enabled": false, "approved": true, "summary_hash": HASH})),
            "flow.confirm_run" | "flow.resolve_run" | "flow.cancel_run" => {
                Reply::Result(json!({"run_id": params["run_id"], "state": "queued", "seq": 6}))
            }
            "flow.delete" => Reply::Result(json!({"flow_id": params["flow_id"], "deleted": true})),
            _ => Reply::Error(-32601, "unexpected", json!({})),
        }),
    )
}

/// Type `typed` at the prompt (`to continue`); returns the exit code and the terminal text.
async fn typed_at_prompt(data: &Path, args: &[&str], typed: &str) -> (i32, String) {
    on_terminal(data, args, Streams::All, "to continue", typed).await
}

// ---- tests: no daemon --------------------------------------------------------------------------

#[tokio::test]
async fn flow_commands_use_the_control_socket_only() {
    // With no daemon every command is a transport failure (exit 5) and the data directory is
    // exactly as it was: nothing is created, not the directory, not a database, not a journal.
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", &manual_flow());
    let payload = write(work.path(), "p.json", "{}");
    let missing = tempfile::tempdir().unwrap();
    let absent = missing.path().join("never-created");
    let empty = tempfile::tempdir().unwrap();
    for target in [absent.as_path(), empty.path()] {
        for args in [
            vec!["flow", "list"],
            vec!["flow", "get", "manual-hello"],
            vec!["flow", "validate", p(&file)],
            vec!["flow", "put", p(&file)],
            vec!["flow", "import", p(&file)],
            vec!["flow", "enable", "manual-hello"],
            vec!["flow", "disable", "manual-hello"],
            vec!["flow", "export", "manual-hello"],
            vec!["flow", "delete", "manual-hello", "--yes"],
            vec!["flow", "run", "manual-hello", "--payload", p(&payload)],
            vec!["flow", "status", RUN],
            vec!["flow", "cancel", RUN],
            vec!["flow", "history", "manual-hello"],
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
        vec!["flow", "approve", "manual-hello"],
        vec!["flow", "delete", "manual-hello"],
        vec!["flow", "confirm-run", RUN],
        vec!["flow", "resolve", RUN, "retry"],
        vec!["flow", "resolve", RUN, "skip"],
    ] {
        let out = cli(empty.path(), &args).await;
        assert_exit(&out, 1);
    }
    assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn flow_import_over_32kib_refused_before_connecting() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(dir.path(), ALL, Arc::new(|_, _| Reply::Result(json!({}))));
    let work = tempfile::tempdir().unwrap();
    let at_bound = write(work.path(), "at.json", &" ".repeat(32 * 1024));
    let over = write(work.path(), "over.json", &" ".repeat(32 * 1024 + 1));
    for command in ["import", "put", "validate"] {
        let out = cli(dir.path(), &["flow", command, p(&over)]).await;
        assert_exit(&out, 1);
        assert!(
            stderr(&out).contains("nothing was sent"),
            "{}",
            stderr(&out)
        );
    }
    assert_eq!(
        *fake.connections.lock().unwrap(),
        0,
        "the daemon was contacted"
    );
    // A file at the bound goes through (the daemon judges what is in it).
    let out = cli(dir.path(), &["--json", "flow", "validate", p(&at_bound)]).await;
    assert!(
        fake.methods().contains(&"flow.validate".to_owned()),
        "{out:?}"
    );
    // A link, a directory and a missing file are refused before connecting as well.
    let before = *fake.connections.lock().unwrap();
    let link = work.path().join("link.json");
    std::os::unix::fs::symlink(&at_bound, &link).unwrap();
    for path in [link.as_path(), work.path(), &work.path().join("none.json")] {
        let out = cli(dir.path(), &["flow", "import", p(path)]).await;
        assert_exit(&out, 1);
    }
    assert_eq!(*fake.connections.lock().unwrap(), before);
}

#[tokio::test]
async fn flow_import_bind_flags_parse_and_reject_bad_alias() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(dir.path(), ALL, Arc::new(|_, _| Reply::Result(json!({}))));
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", &manual_flow());
    for bad in [
        "shop=shop",
        "connection:shop",
        "connection:Shop=shop",
        "connection:local=shop",
        "connection:shop=Bad_Name",
        "queue:shop=shop",
        "printer:p=has space",
        "template:t=",
    ] {
        let out = cli(dir.path(), &["flow", "import", p(&file), "--bind", bad]).await;
        assert_exit(&out, 1);
    }
    let out = cli(
        dir.path(),
        &[
            "flow",
            "import",
            p(&file),
            "--bind",
            "connection:shop=a",
            "--bind",
            "connection:shop=b",
        ],
    )
    .await;
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("twice"), "{}", stderr(&out));
    assert_eq!(
        *fake.connections.lock().unwrap(),
        0,
        "a bad flag reached the daemon"
    );
}

// ---- tests: import, put, validate, enable, export -----------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_import_sends_inline_and_starts_disabled() {
    // What goes over the socket: the file's text inline, the bindings, a key.
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Result(
                json!({"flow_id": "example-shopify-paid-label", "revision": 1,
                "state": "imported_inactive", "enabled": false,
                "summary": {"prints": true, "hash": HASH}, "summary_hash": HASH}),
            )
        }),
    );
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", EXAMPLE);
    let out = cli(dir.path(), &with(&["flow", "import", p(&file)], &BINDS)).await;
    assert_exit(&out, 0);
    let sent = &fake.params_of("flow.import")[0];
    assert_eq!(sent["flow"]["inline"], EXAMPLE);
    assert_eq!(sent["flow"].as_object().unwrap().len(), 1);
    assert_eq!(sent["bindings"]["connections"]["shop"], "shop");
    assert_eq!(
        sent["bindings"]["printers"]["label-printer"],
        "label-printer"
    );
    assert!(
        sent["idempotency_key"]
            .as_str()
            .unwrap()
            .starts_with("cli-")
    );
    assert!(sent.get("input_dirs").is_none());
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("held\texample-shopify-paid-label"), "{text}");
    assert!(text.contains("nothing is stored"), "{text}");
    assert!(
        text.contains("reyin flow approve example-shopify-paid-label"),
        "{text}"
    );
    assert!(!text.contains("stored disabled"), "{text}");

    // Against the real daemon: it is held, not stored, and it is listed as awaiting approval.
    let rig = rig(true).await;
    let data = rig.data();
    let out = cli(
        &data,
        &with(&["--json", "flow", "import", p(&file)], &BINDS),
    )
    .await;
    assert_exit(&out, 0);
    assert_schema("flow-import.schema.json", &json(&out));
    assert_eq!(json(&out)["enabled"], false);
    assert_eq!(json(&out)["state"], "imported_inactive");
    let list = cli(&data, &["--json", "flow", "list"]).await;
    assert_exit(&list, 0);
    assert_schema("flow-list.schema.json", &json(&list));
    let flows = json(&list)["flows"].clone();
    assert_eq!(flows[0]["flow_id"], "example-shopify-paid-label");
    assert_eq!(flows[0]["enabled"], false);
    assert_eq!(flows[0]["state"], "imported_inactive");
    assert_eq!(flows[0]["approved"], false);
    let human = cli(&data, &["flow", "list"]).await;
    let text = String::from_utf8_lossy(&human.stdout).into_owned();
    assert!(text.contains("enabled\tno"), "{text}");
    assert!(text.contains("held, awaiting approval"), "{text}");
    // Nothing is stored: there is nothing to export, and enabling is refused with the way on.
    let id = "example-shopify-paid-label";
    assert_exit(&cli(&data, &["flow", "export", id]).await, 2);
    let enable = cli(&data, &["flow", "enable", id]).await;
    assert_exit(&enable, 1);
    assert!(
        stderr(&enable).contains("approval_required"),
        "{}",
        stderr(&enable)
    );
    assert!(
        stderr(&enable).contains("reyin flow approve example-shopify-paid-label"),
        "{}",
        stderr(&enable)
    );
    // After the approval the flow is stored, still disabled, and listed as approved.
    approve_held(&data, id, example_bindings()).await;
    let list = cli(&data, &["--json", "flow", "list"]).await;
    assert_schema("flow-list.schema.json", &json(&list));
    let flows = json(&list)["flows"].clone();
    assert_eq!(
        (
            flows[0]["state"].clone(),
            flows[0]["approved"].clone(),
            flows[0]["enabled"].clone()
        ),
        (json!("active_revision"), json!(true), json!(false))
    );
    assert_exit(&cli(&data, &["flow", "enable", id]).await, 0);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_import_alias_rename_reports_renamed_connections() {
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", &renamed_example());
    let out = cli(
        &data,
        &with(&["--json", "flow", "import", p(&file)], &RENAME_BINDS),
    )
    .await;
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_schema("flow-import.schema.json", &doc);
    assert_eq!(
        doc["renamed_connections"],
        json!([{"alias": "store", "host": "shop"}])
    );
    assert_eq!(doc["summary"]["renamed_connections"][0]["host"], "shop");
    approve_held(&data, "example-shopify-paid-label", rename_bindings()).await;
    let human = cli(&data, &["flow", "get", "example-shopify-paid-label"]).await;
    assert_exit(&human, 0);
    let text = String::from_utf8_lossy(&human.stdout).into_owned();
    // The stored flow names the host's connection; the file alias is gone from the trigger.
    assert!(text.contains("connection\tshop"), "{text}");
    // A binding the host cannot honour is refused and nothing is stored (exit 1).
    let again = write(
        work.path(),
        "g.json",
        &renamed_example().replace("example-shopify", "other-shopify"),
    );
    let bad = cli(
        &data,
        &with(
            &[
                "flow",
                "import",
                p(&again),
                "--bind",
                "connection:store=nowhere",
            ],
            &RENAME_BINDS[2..],
        ),
    )
    .await;
    assert_exit(&bad, 1);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_put_outside_content_reports_held_and_names_approve() {
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", EXAMPLE);
    let out = cli(&data, &["--json", "flow", "put", p(&file)]).await;
    assert_exit(&out, 0);
    assert_schema("flow-put.schema.json", &json(&out));
    assert_eq!(json(&out)["state"], "imported_inactive");
    let human = cli(&data, &["flow", "put", p(&file)]).await;
    assert_exit(&human, 0);
    let text = String::from_utf8_lossy(&human.stdout).into_owned();
    assert!(text.contains("imported_inactive"), "{text}");
    assert!(
        text.contains("reyin flow approve example-shopify-paid-label"),
        "{text}"
    );
    assert!(text.contains("not active"), "{text}");
    // Nothing is stored or active: the only row is the held revision, not approved.
    let list = cli(&data, &["--json", "flow", "list"]).await;
    let rows = json(&list)["flows"].clone();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["state"], "imported_inactive");
    assert_eq!(rows[0]["approved"], false);
    let got = cli(
        &data,
        &["--json", "flow", "get", "example-shopify-paid-label"],
    )
    .await;
    assert_exit(&got, 0);
    assert_schema("flow-get.schema.json", &json(&got));
    assert_eq!(json(&got)["state"], "imported_inactive");
    // --expected-revision is sent as given.
    let fake_dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        fake_dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Result(json!({"flow_id": "f", "revision": 2, "state": "active_revision"}))
        }),
    );
    let out = cli(
        fake_dir.path(),
        &["flow", "put", p(&file), "--expected-revision", "1"],
    )
    .await;
    assert_exit(&out, 0);
    assert_eq!(fake.params_of("flow.put")[0]["expected_revision"], 1);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_validate_reports_issues_and_exits_nonzero_for_an_invalid_flow() {
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let good = write(work.path(), "good.json", EXAMPLE);
    let out = cli(&data, &["--json", "flow", "validate", p(&good)]).await;
    assert_exit(&out, 0);
    assert_schema("flow-validate.schema.json", &json(&out));
    assert_eq!(json(&out)["valid"], true);
    let bad = write(work.path(), "bad.json", "{\"format\": \"nope\"}");
    let out = cli(&data, &["--json", "flow", "validate", p(&bad)]).await;
    assert_exit(&out, 1);
    assert_schema("flow-validate.schema.json", &json(&out));
    assert_eq!(json(&out)["valid"], false);
    let human = cli(&data, &["flow", "validate", p(&bad)]).await;
    assert!(String::from_utf8_lossy(&human.stdout).contains("valid\tno"));
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_enable_disable_and_export_round_trip() {
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", EXAMPLE);
    assert_exit(
        &cli(&data, &with(&["flow", "import", p(&file)], &BINDS)).await,
        0,
    );
    let id = "example-shopify-paid-label";
    approve_held(&data, id, example_bindings()).await;
    let on = cli(&data, &["--json", "flow", "enable", id]).await;
    assert_exit(&on, 0);
    assert_schema("flow-enable.schema.json", &json(&on));
    assert_eq!(json(&on)["enabled"], true);
    let list = cli(&data, &["--json", "flow", "list"]).await;
    assert_eq!(json(&list)["flows"][0]["enabled"], true);
    // Export to a new file, then to stdout; the two agree and name the flow.
    let out_path = work.path().join("out.json");
    let wrote = cli(&data, &["flow", "export", id, "-o", p(&out_path)]).await;
    assert_exit(&wrote, 0);
    let exported: Value =
        serde_json::from_str(&std::fs::read_to_string(&out_path).unwrap()).unwrap();
    assert_eq!(exported["id"], id);
    let mode = std::fs::metadata(&out_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let stdout = cli(&data, &["flow", "export", id]).await;
    assert_exit(&stdout, 0);
    let from_stdout: Value = serde_json::from_slice(&stdout.stdout).unwrap();
    assert_eq!(from_stdout, exported);
    // An export never replaces a file.
    let again = cli(&data, &["flow", "export", id, "-o", p(&out_path)]).await;
    assert_exit(&again, 1);
    assert!(
        stderr(&again).contains("already exists"),
        "{}",
        stderr(&again)
    );
    // The JSON document validates and holds the requirements.
    let doc = cli(&data, &["--json", "flow", "export", id]).await;
    assert_exit(&doc, 0);
    assert_schema("flow-export.schema.json", &json(&doc));
    let off = cli(&data, &["--json", "flow", "disable", id]).await;
    assert_exit(&off, 0);
    assert_eq!(json(&off)["enabled"], false);
    let get = cli(&data, &["--json", "flow", "get", id]).await;
    assert_schema("flow-get.schema.json", &json(&get));
    let human = cli(&data, &["flow", "get", id]).await;
    let text = String::from_utf8_lossy(&human.stdout).into_owned();
    assert!(text.contains("prints\tyes"), "{text}");
    assert!(text.contains("approved\tyes"), "{text}");
    rig.daemon.shutdown().await;
}

// ---- tests: approve -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_approve_non_tty_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fake = flow_fake(dir.path(), "awaiting_confirmation");
    let data = dir.path().to_path_buf();
    // A pipe that even holds the right answer: nothing is asked, nothing is contacted.
    let data2 = data.clone();
    let out = tokio::task::spawn_blocking(move || {
        let mut child = reyin()
            .arg("--data-dir")
            .arg(&data2)
            .args(["--json", "flow", "approve", "example-shopify-paid-label"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The command may refuse and exit before it reads: a broken pipe is the expected outcome.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(b"example-shopify-paid-label\n");
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert_exit(&out, 1);
    // No flag and no variable turns a pipe into a terminal, and there is no --yes.
    for var in [
        "REYIN_ASSUME_TTY",
        "REYIN_INTERACTIVE",
        "REYIN_TTY",
        "TERM",
        "CI",
        "REYIN_YES",
    ] {
        let out = run_with_env(&data, &["flow", "approve", "f"], &[(var, Some("1"))]);
        assert_exit(&out, 1);
    }
    for flag in ["--yes", "-y"] {
        let out = run(&data, &["flow", "approve", "f", flag]);
        assert_ne!(out.status.code(), Some(0));
    }
    // Only the terminal on standard input, or only on standard output, is not enough.
    for streams in [Streams::StdinOnly, Streams::StdoutOnly] {
        let (code, _) = on_terminal(&data, &["flow", "approve", "f"], streams, "", "").await;
        assert_eq!(code, 1);
    }
    assert_eq!(
        *fake.connections.lock().unwrap(),
        0,
        "the daemon was contacted"
    );
    assert!(fake.methods().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_approve_sends_hash_of_the_shown_summary() {
    let dir = tempfile::tempdir().unwrap();
    let gets = Arc::new(Mutex::new(0_u32));
    let gets2 = Arc::clone(&gets);
    // The daemon's summary changes after the first read: the hash sent must still be the
    // hash of the summary the person saw (and the daemon, not the client, refuses a change).
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(move |method, params| match method {
            "flow.get" => {
                let mut n = gets2.lock().unwrap();
                *n += 1;
                let hash = if *n == 1 {
                    HASH
                } else {
                    "cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34"
                };
                Reply::Result(held_reply(hash, 2))
            }
            "flow.approve_import" => Reply::Result(json!({
                "flow_id": params["flow_id"], "revision": 2, "state": "inactive", "enabled": false,
                "approved": true, "summary_hash": params["summary_hash"],
                "renamed_connections": [{"alias": "store", "host": "shop"}]})),
            _ => Reply::Error(-32601, "unexpected", json!({})),
        }),
    );
    let (code, text) = typed_at_prompt(
        dir.path(),
        &with(
            &["--json", "flow", "approve", "example-shopify-paid-label"],
            &RENAME_BINDS,
        ),
        "example-shopify-paid-label\n",
    )
    .await;
    assert_eq!(code, 0, "{text}");
    let sent = &fake.params_of("flow.approve_import")[0];
    assert_eq!(sent["summary_hash"], HASH);
    assert_eq!(sent["revision"], 2);
    assert_eq!(sent["flow_id"], "example-shopify-paid-label");
    assert_eq!(
        sent["confirm"], true,
        "the daemon's confirm member is sent after the typed answer"
    );
    assert_eq!(sent["bindings"]["connections"]["store"], "shop");
    assert!(
        sent["idempotency_key"]
            .as_str()
            .unwrap()
            .starts_with("cli-")
    );
    let read = &fake.params_of("flow.get")[0];
    assert_eq!(
        read["bindings"], sent["bindings"],
        "the same bindings were read and approved"
    );
    assert_eq!(*gets.lock().unwrap(), 1, "the summary was read once");
    // The review the person typed against: the mapping, what leaves the machine, the notice
    // and the hash, all before the prompt.
    for needle in [
        "renamed-connection\tstore\tbecomes\tshop",
        "leaves-the-machine\tcrm\ttrigger.payload.name",
        "destination\tcrm",
        "prints\tyes",
        "QR-CONTENT-BUYER-CHOSEN",
        HASH,
        // The copies, the notify text and the steps in order: what the hash covers beyond the
        // capabilities.
        "print-step\tlabel\tprint_label\tcopies\t3",
        "notify\ttell\tlocal\tlabel printed",
        "step\t1\tlabel\tprint_label\tPrint the label",
        "step\t2\ttell\thttp_request\t-",
        // The whole document, so that nothing the hash covers is approved unseen: the
        // condition, a label data field, a request literal and what the history keeps.
        "document (everything the approval covers):",
        "\"path\": \"trigger.payload.financial_status\"",
        "\"recipient\": \"{{ trigger.payload.email }}\"",
        "\"fields\": \"email,phone\"",
        "\"keep\"",
    ] {
        assert!(text.contains(needle), "{needle} not in {text}");
    }
    assert!(
        text.find("step\t1\tlabel").unwrap() < text.find("step\t2\ttell").unwrap(),
        "the steps are listed in order"
    );
    let shown_at = text.find("summary-hash").unwrap();
    let prompt_at = text.find("Type the flow id").unwrap();
    assert!(shown_at < prompt_at, "the hash is shown before the prompt");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_approve_shows_the_bound_summary_then_needs_typed_flow_id() {
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", &renamed_example());
    assert_exit(&cli(&data, &["flow", "put", p(&file)]).await, 0);
    let id = "example-shopify-paid-label";
    let args = with(&["flow", "approve", id], &RENAME_BINDS);
    // A wrong answer approves nothing.
    let (code, text) = typed_at_prompt(&data, &args, "yes\n").await;
    assert_eq!(code, 1, "{text}");
    for needle in [
        "renamed-connection\tstore\tbecomes\tshop",
        "prints\tyes",
        "QR-CONTENT-BUYER-CHOSEN",
        "Type the flow id",
    ] {
        assert!(text.contains(needle), "{needle} not in {text}");
    }
    let list = cli(&data, &["--json", "flow", "list"]).await;
    assert!(
        json(&list)["flows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["state"] == "imported_inactive"),
        "a wrong answer approved"
    );
    // The flow id typed approves: stored, disabled, with the mapping reported.
    let json_args = with(&["--json", "flow", "approve", id], &RENAME_BINDS);
    let data2 = data.clone();
    let (code, text) = tokio::task::spawn_blocking(move || {
        let mut command = reyin();
        command.arg("--data-dir").arg(&data2).args(&json_args);
        let mut terminal = pty::spawn(command, Streams::All);
        let mut seen = String::new();
        assert!(terminal.read_until("to continue", &mut seen), "{seen:?}");
        terminal
            .master
            .write_all(format!("{id}\n").as_bytes())
            .unwrap();
        terminal.finish(seen)
    })
    .await
    .unwrap();
    assert_eq!(code, 0, "{text}");
    let result_line = text
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))
        .unwrap_or_else(|| panic!("{text}"));
    let doc: Value = serde_json::from_str(result_line.trim()).unwrap();
    assert_schema("flow-approve.schema.json", &doc);
    assert_eq!(
        doc["renamed_connections"],
        json!([{"alias": "store", "host": "shop"}])
    );
    let list = cli(&data, &["--json", "flow", "list"]).await;
    assert_eq!(json(&list)["flows"][0]["enabled"], false);
    // Approval is not enabling.
    let enabled = cli(&data, &["--json", "flow", "enable", id]).await;
    assert_exit(&enabled, 0);
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_approve_changed_summary_refused_nothing_approved() {
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", EXAMPLE);
    assert_exit(&cli(&data, &["flow", "put", p(&file)]).await, 0);
    let id = "example-shopify-paid-label";
    let args = with(&["flow", "approve", id], &BINDS);
    let changed = EXAMPLE.replace("\"max_prints_per_run\": 5", "\"max_prints_per_run\": 4");
    assert_ne!(changed, EXAMPLE);
    let data2 = data.clone();
    let (code, text) = tokio::task::spawn_blocking(move || {
        let mut command = reyin();
        command.arg("--data-dir").arg(&data2).args(&args);
        let mut terminal = pty::spawn(command, Streams::All);
        let mut seen = String::new();
        assert!(terminal.read_until("to continue", &mut seen), "{seen:?}");
        // While the person reads, the held revision is replaced by one that can do something
        // else (the same id and revision, a different cap).
        rpc(
            &data2,
            "flow.put",
            json!({"flow": {"inline": changed}, "idempotency_key": "test-replace-0123456789"}),
        );
        terminal
            .master
            .write_all(format!("{id}\n").as_bytes())
            .unwrap();
        terminal.finish(seen)
    })
    .await
    .unwrap();
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("summary_changed"), "{text}");
    assert!(text.contains("nothing was approved"), "{text}");
    let list = cli(&data, &["--json", "flow", "list"]).await;
    assert!(
        json(&list)["flows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["state"] == "imported_inactive"),
        "something was approved"
    );
    let held = cli(&data, &["--json", "flow", "get", id]).await;
    assert_eq!(
        json(&held)["state"],
        "imported_inactive",
        "the held revision is still held"
    );
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_approve_refuses_an_inconsistent_or_missing_held_revision() {
    // A summary whose own hash is not the hash named: refused before any prompt.
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|method, _| match method {
            "flow.get" => {
                let mut reply = held_reply(HASH, 2);
                reply["summary"]["hash"] = json!("cd".repeat(32));
                Reply::Result(reply)
            }
            _ => Reply::Result(json!({})),
        }),
    );
    let (code, text) =
        on_terminal(dir.path(), &["flow", "approve", "f"], Streams::All, "", "").await;
    assert_eq!(code, 1, "{text}");
    assert!(!text.contains("to continue"), "{text}");
    assert!(!fake.methods().contains(&"flow.approve_import".to_owned()));
    // A flow with no held revision: nothing to approve.
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Result(json!({"state": "active_revision", "held": null, "revision": 1}))
        }),
    );
    let (code, text) =
        on_terminal(dir.path(), &["flow", "approve", "f"], Streams::All, "", "").await;
    assert_eq!(code, 1, "{text}");
    assert!(!fake.methods().contains(&"flow.approve_import".to_owned()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_terminal_input_is_not_taken_as_the_answer() {
    for (args, typed, method, state) in [
        (
            vec!["flow", "approve", "shop-flow"],
            "shop-flow\n",
            "flow.approve_import",
            "awaiting_confirmation",
        ),
        (
            vec!["flow", "delete", "shop-flow"],
            "shop-flow\n",
            "flow.delete",
            "awaiting_confirmation",
        ),
        (
            vec!["flow", "confirm-run", RUN],
            "run-0123456789abcdef0123456789abcdef\n",
            "flow.confirm_run",
            "awaiting_confirmation",
        ),
        (
            vec!["flow", "resolve", RUN, "skip"],
            "run-0123456789abcdef0123456789abcdef\n",
            "flow.resolve_run",
            "interrupted",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let delay = std::time::Duration::from_millis(1500);
        let fake = Fake::start(
            dir.path(),
            Arc::new(move |m: &str, params: &Value| match m {
                "api.info" => {
                    std::thread::sleep(delay);
                    Reply::Result(info(ALL))
                }
                "flow.get" => Reply::Result(held_reply(HASH, 2)),
                "flow.run_status" => Reply::Result(run_status(state)),
                _ => {
                    Reply::Result(json!({"run_id": params["run_id"], "state": "queued", "seq": 1}))
                }
            }),
        );
        let data = dir.path().to_path_buf();
        let (run_args, typed) = (args.clone(), typed.to_owned());
        let (code, text) = tokio::task::spawn_blocking(move || {
            let mut command = reyin();
            command.arg("--data-dir").arg(&data).args(&run_args);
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
        assert_eq!(code, 1, "{args:?}: {text}");
        assert!(
            !fake.methods().contains(&method.to_owned()),
            "{args:?}: the queued answer was taken: {:?}",
            fake.methods()
        );
    }
}

// ---- tests: delete ------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_delete_needs_typed_confirmation_or_yes() {
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", &manual_flow());
    let id = "manual-hello";
    assert_exit(&cli(&data, &["flow", "import", p(&file)]).await, 0);
    // A pipe without --yes: refused, nothing deleted.
    let out = cli(&data, &["flow", "delete", id]).await;
    assert_exit(&out, 1);
    assert_eq!(flow_count(&data).await, 1);
    // A terminal, the wrong text: declined.
    let (code, text) = typed_at_prompt(&data, &["flow", "delete", id], "delete\n").await;
    assert_eq!(code, 1, "{text}");
    assert_eq!(flow_count(&data).await, 1);
    // A terminal, the flow id: deleted.
    let (code, text) = typed_at_prompt(&data, &["flow", "delete", id], &format!("{id}\n")).await;
    assert_eq!(code, 0, "{text}");
    assert_eq!(flow_count(&data).await, 0);
    // A script: --yes deletes without a terminal; the result validates.
    assert_exit(&cli(&data, &["flow", "import", p(&file)]).await, 0);
    let out = cli(&data, &["--json", "flow", "delete", id, "--yes"]).await;
    assert_exit(&out, 0);
    assert_schema("flow-delete.schema.json", &json(&out));
    assert_eq!(flow_count(&data).await, 0);
    rig.daemon.shutdown().await;
}

/// Flows that are stored (a held import is listed too, as `imported_inactive`).
async fn stored_count(data: &Path) -> usize {
    json(&cli(data, &["--json", "flow", "list"]).await)["flows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["state"] == "active_revision")
        .count()
}

async fn flow_count(data: &Path) -> usize {
    json(&cli(data, &["--json", "flow", "list"]).await)["flows"]
        .as_array()
        .unwrap()
        .len()
}

// ---- tests: runs --------------------------------------------------------------------------------

#[tokio::test]
async fn flow_run_defaults_to_dry_and_live_needs_the_flag() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| Reply::Result(json!({"run_id": RUN, "state": "queued", "seq": 0}))),
    );
    let work = tempfile::tempdir().unwrap();
    let payload = write(work.path(), "p.json", "{\"a\": 1}");
    assert_exit(&cli(dir.path(), &["flow", "run", "manual-hello"]).await, 0);
    assert_exit(
        &cli(dir.path(), &["flow", "run", "manual-hello", "--dry"]).await,
        0,
    );
    assert_exit(
        &cli(
            dir.path(),
            &[
                "flow",
                "run",
                "manual-hello",
                "--live",
                "--payload",
                p(&payload),
            ],
        )
        .await,
        0,
    );
    let sent = fake.params_of("flow.run");
    assert_eq!(sent[0]["mode"], "dry");
    assert_eq!(sent[1]["mode"], "dry");
    assert_eq!(sent[2]["mode"], "live");
    assert_eq!(sent[2]["trigger"], json!({"a": 1}));
    assert!(sent[0].get("trigger").is_none());
    for s in &sent {
        assert!(s["idempotency_key"].as_str().unwrap().len() >= 16);
    }
    let human = cli(dir.path(), &["flow", "run", "manual-hello"]).await;
    assert!(
        stderr(&human).contains("nothing is sent to a printer"),
        "{}",
        stderr(&human)
    );
    assert!(String::from_utf8_lossy(&human.stdout).contains("mode\tdry"));
    // --dry and --live together are refused before any contact.
    let before = fake.methods().len();
    let out = cli(
        dir.path(),
        &["flow", "run", "manual-hello", "--dry", "--live"],
    )
    .await;
    assert_ne!(out.status.code(), Some(0));
    assert_eq!(fake.methods().len(), before);
    // A payload that is over 16 KiB, not JSON, or not an object never reaches the daemon.
    let over = write(
        work.path(),
        "over.json",
        &format!("{{\"a\": \"{}\"}}", "x".repeat(16 * 1024)),
    );
    let array = write(work.path(), "array.json", "[1]");
    let junk = write(work.path(), "junk.json", "not json");
    for file in [&over, &array, &junk] {
        let out = cli(
            dir.path(),
            &["flow", "run", "manual-hello", "--payload", p(file)],
        )
        .await;
        assert_exit(&out, 1);
    }
    assert_eq!(fake.methods().len(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_run_status_and_history_against_a_real_daemon() {
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", &manual_flow());
    assert_exit(&cli(&data, &["flow", "import", p(&file)]).await, 0);
    approve_held(&data, "manual-hello", no_bindings()).await;
    // A run of a disabled flow is refused (-32052, exit 1).
    assert_exit(&cli(&data, &["flow", "run", "manual-hello"]).await, 1);
    assert_exit(&cli(&data, &["flow", "enable", "manual-hello"]).await, 0);
    let payload = write(
        work.path(),
        "p.json",
        &json!({"customer": PAYLOAD_CANARY, "n": 1}).to_string(),
    );
    let run = cli(
        &data,
        &[
            "--json",
            "flow",
            "run",
            "manual-hello",
            "--live",
            "--payload",
            p(&payload),
        ],
    )
    .await;
    assert_exit(&run, 0);
    assert_schema("flow-run.schema.json", &json(&run));
    let run_id = json(&run)["run_id"].as_str().unwrap().to_owned();
    // The run settles; status answers, and again with its seq it says "unchanged".
    let mut settled = Value::Null;
    for _ in 0..50 {
        let st = cli(&data, &["--json", "flow", "status", &run_id]).await;
        assert_exit(&st, 0);
        assert_schema("flow-status.schema.json", &json(&st));
        if json(&st)["state"] == "succeeded" {
            settled = json(&st);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(settled["state"], "succeeded");
    let seq = settled["seq"].as_i64().unwrap().to_string();
    let unchanged = cli(
        &data,
        &["--json", "flow", "status", &run_id, "--since-seq", &seq],
    )
    .await;
    assert_exit(&unchanged, 0);
    assert_schema("flow-status.schema.json", &json(&unchanged));
    assert_eq!(json(&unchanged)["changed"], false);
    let text = cli(&data, &["flow", "status", &run_id]).await;
    assert!(String::from_utf8_lossy(&text.stdout).contains("step\ts1\t"));
    // History lists the run and prints no payload value, in either mode.
    let hist = cli(&data, &["--json", "flow", "history", "manual-hello"]).await;
    assert_exit(&hist, 0);
    assert_schema("flow-history.schema.json", &json(&hist));
    assert_eq!(json(&hist)["runs"][0]["run_id"], run_id);
    let hist_text = cli(
        &data,
        &["flow", "history", "manual-hello", "--state", "succeeded"],
    )
    .await;
    assert_exit(&hist_text, 0);
    assert!(String::from_utf8_lossy(&hist_text.stdout).contains(&run_id));
    for out in [&run, &hist, &hist_text, &text, &unchanged] {
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !all.contains(PAYLOAD_CANARY),
            "a payload value was printed: {all}"
        );
        assert!(!all.contains(SECRET), "a secret was printed: {all}");
    }
    // An unknown run is not found (exit 2).
    assert_exit(&cli(&data, &["flow", "status", "run-nothere"]).await, 2);
    rig.daemon.shutdown().await;
}

#[tokio::test]
async fn flow_status_polls_with_since_seq() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, params| match params["since_seq"].as_i64() {
            Some(n) => Reply::Result(json!({"changed": false, "seq": n})),
            None => Reply::Result(run_status("running")),
        }),
    );
    let out = cli(dir.path(), &["flow", "status", RUN, "--since-seq", "7"]).await;
    assert_exit(&out, 0);
    assert_eq!(fake.params_of("flow.run_status")[0]["since_seq"], 7);
    assert!(String::from_utf8_lossy(&out.stdout).contains("unchanged\tseq\t7"));
    let out = cli(dir.path(), &["flow", "status", RUN]).await;
    assert_exit(&out, 0);
    assert!(
        fake.params_of("flow.run_status")[1]
            .get("since_seq")
            .is_none()
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("state\trunning") && text.contains("step\tlabel\tpending"),
        "{text}"
    );
    let negative = cli(dir.path(), &["flow", "status", RUN, "--since-seq", "-1"]).await;
    assert_ne!(negative.status.code(), Some(0));
    assert_exit(&cli(dir.path(), &["flow", "status", "Not A Run"]).await, 1);
}

#[tokio::test]
async fn flow_history_never_prints_payload() {
    // A reply that carries more than the client knows: the extras are not shown.
    let dir = tempfile::tempdir().unwrap();
    let _fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Result(json!({
                "runs": [
                    {"run_id": RUN, "state": "failed", "trigger_kind": "event", "started_at": 5,
                     "ended_at": 6, "error_code": "step_failed", "excerpt": null,
                     "payload": PAYLOAD_CANARY, "trigger": {"customer": PAYLOAD_CANARY}},
                    {"run_id": "run-2", "state": "succeeded", "trigger_kind": "manual",
                     "started_at": 7, "ended_at": 8, "excerpt": {"name": "a\u{1b}[2Jb"}}
                ],
                "next_cursor": "2", "body": PAYLOAD_CANARY}))
        }),
    );
    for args in [
        vec!["flow", "history", "f"],
        vec!["--json", "flow", "history", "f"],
    ] {
        let out = cli(dir.path(), &args).await;
        assert_exit(&out, 0);
        let all = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(!all.contains(PAYLOAD_CANARY), "{args:?}: {all}");
        assert!(!all.contains('\u{1b}'), "{args:?}: {all:?}");
        if args[0] == "--json" {
            assert_schema("flow-history.schema.json", &json(&out));
        } else {
            // The daemon returned an excerpt for the second row only: only that row shows one.
            let lines: Vec<&str> = all.lines().collect();
            assert!(!lines[0].contains("excerpt"), "{all}");
            assert!(lines[1].contains("excerpt"), "{all}");
        }
    }
    for bad in [
        ["--state", "Bad State"],
        ["--limit", "101"],
        ["--cursor", "abc"],
    ] {
        let out = cli(dir.path(), &["flow", "history", "f", bad[0], bad[1]]).await;
        assert_exit(&out, 1);
    }
}

/// `reyin flow history ID | head` ends quietly when the reader goes away: no panic, exit 0,
/// in the human and the `--json` output alike.
#[tokio::test]
async fn flow_history_on_a_closed_pipe_does_not_panic() {
    let dir = tempfile::tempdir().unwrap();
    let rows: Vec<Value> = (0..200)
        .map(|n| {
            json!({"run_id": format!("run-{n}"), "state": "succeeded", "trigger_kind": "manual",
                   "started_at": 7, "ended_at": 8})
        })
        .collect();
    let _fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(move |_, _| Reply::Result(json!({"runs": rows}))),
    );
    for json_output in [false, true] {
        let data = dir.path().to_path_buf();
        let out = tokio::task::spawn_blocking(move || {
            let mut command = reyin();
            command.arg("--data-dir").arg(&data);
            if json_output {
                command.arg("--json");
            }
            let mut child = command
                .args(["flow", "history", "f"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            // The reader closes at once, as `head` does after its lines.
            drop(child.stdout.take());
            child.wait_with_output().unwrap()
        })
        .await
        .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "json {json_output}: {err}");
        assert_exit(&out, 0);
    }
}

/// A failed run says why on a `failure` line, with the fixed sentence of its code.
#[tokio::test]
async fn flow_status_shows_the_failure_sentence() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            let mut status = run_status("failed");
            status["failure"] = json!({"code": "print_disabled", "message":
                "batch printing is off: set [batch] enabled = true in the daemon configuration"});
            Reply::Result(status)
        }),
    );
    let out = cli(dir.path(), &["flow", "status", RUN]).await;
    assert_exit(&out, 0);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("failure\tprint_disabled\tbatch printing is off: set [batch] enabled = true"),
        "{text}"
    );
}

// ---- tests: confirm-run and resolve -------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_confirm_run_non_tty_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fake = flow_fake(dir.path(), "awaiting_confirmation");
    let data = dir.path().to_path_buf();
    let data2 = data.clone();
    let out = tokio::task::spawn_blocking(move || {
        let mut child = reyin()
            .arg("--data-dir")
            .arg(&data2)
            .args(["--json", "flow", "confirm-run", RUN])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{RUN}\n").as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert_exit(&out, 1);
    for flag in ["--yes", "-y"] {
        assert_ne!(
            run(&data, &["flow", "confirm-run", RUN, flag])
                .status
                .code(),
            Some(0)
        );
    }
    assert_eq!(
        *fake.connections.lock().unwrap(),
        0,
        "the daemon was contacted"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_confirm_run_interactive_confirms_over_cap_run() {
    let dir = tempfile::tempdir().unwrap();
    let fake = flow_fake(dir.path(), "awaiting_confirmation");
    // The wrong text: nothing is sent.
    let (code, text) = typed_at_prompt(dir.path(), &["flow", "confirm-run", RUN], "ok\n").await;
    assert_eq!(code, 1, "{text}");
    assert!(!fake.methods().contains(&"flow.confirm_run".to_owned()));
    assert!(text.contains("over a print cap"), "{text}");
    // The run id typed: confirmed, after the prompt and not before.
    let data = dir.path().to_path_buf();
    let log = Arc::clone(&fake.log);
    let (code, text) = tokio::task::spawn_blocking(move || {
        let mut command = reyin();
        command
            .arg("--data-dir")
            .arg(&data)
            .args(["--json", "flow", "confirm-run", RUN]);
        let mut terminal = pty::spawn(command, Streams::All);
        let mut seen = String::new();
        assert!(terminal.read_until("to continue", &mut seen), "{seen:?}");
        assert!(
            !log.lock()
                .unwrap()
                .iter()
                .any(|(m, _)| m == "flow.confirm_run"),
            "confirmed before the answer"
        );
        terminal
            .master
            .write_all(format!("{RUN}\n").as_bytes())
            .unwrap();
        terminal.finish(seen)
    })
    .await
    .unwrap();
    assert_eq!(code, 0, "{text}");
    let sent = &fake.params_of("flow.confirm_run")[0];
    assert_eq!(sent["run_id"], RUN);
    assert_eq!(
        sent["confirm"], true,
        "the daemon's confirm member is sent after the typed answer"
    );
    assert!(
        sent["idempotency_key"]
            .as_str()
            .unwrap()
            .starts_with("cli-")
    );
    // A run that is not waiting is not asked about at all.
    let dir = tempfile::tempdir().unwrap();
    let fake = flow_fake(dir.path(), "running");
    let (code, text) = on_terminal(
        dir.path(),
        &["flow", "confirm-run", RUN],
        Streams::All,
        "",
        "",
    )
    .await;
    assert_eq!(code, 1, "{text}");
    assert!(!text.contains("to continue"), "{text}");
    assert!(!fake.methods().contains(&"flow.confirm_run".to_owned()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_resolve_non_tty_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fake = flow_fake(dir.path(), "interrupted");
    for action in ["retry", "skip"] {
        let out = cli(dir.path(), &["flow", "resolve", RUN, action]).await;
        assert_exit(&out, 1);
    }
    for flag in ["--yes", "-y"] {
        assert_ne!(
            run(dir.path(), &["flow", "resolve", RUN, "retry", flag])
                .status
                .code(),
            Some(0)
        );
    }
    assert_ne!(
        run(dir.path(), &["flow", "resolve", RUN, "maybe"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        *fake.connections.lock().unwrap(),
        0,
        "the daemon was contacted"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_resolve_retry_warns_label_can_print_twice() {
    let dir = tempfile::tempdir().unwrap();
    let fake = flow_fake(dir.path(), "interrupted");
    let (code, text) =
        typed_at_prompt(dir.path(), &["flow", "resolve", RUN, "retry"], "no\n").await;
    assert_eq!(code, 1, "{text}");
    let warning_at = text.find("print twice").unwrap_or_else(|| panic!("{text}"));
    assert!(
        warning_at < text.find("to continue").unwrap(),
        "the warning comes before the prompt"
    );
    assert!(!fake.methods().contains(&"flow.resolve_run".to_owned()));
    let (code, text) = typed_at_prompt(dir.path(), &["flow", "resolve", RUN, "skip"], "no\n").await;
    assert_eq!(code, 1);
    assert!(
        !text.contains("print twice"),
        "skip does not carry the retry warning: {text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_resolve_skip_sets_confirm_only_after_typed() {
    let dir = tempfile::tempdir().unwrap();
    let fake = flow_fake(dir.path(), "interrupted");
    // Not typed (or typed wrong): the daemon never sees the call, so no `confirm` member.
    let (code, _) = typed_at_prompt(dir.path(), &["flow", "resolve", RUN, "skip"], "skip\n").await;
    assert_eq!(code, 1);
    assert!(fake.params_of("flow.resolve_run").is_empty());
    // Typed: the call carries the confirmation, the action and a key.
    let (code, text) = typed_at_prompt(
        dir.path(),
        &["--json", "flow", "resolve", RUN, "skip"],
        &format!("{RUN}\n"),
    )
    .await;
    assert_eq!(code, 0, "{text}");
    let sent = &fake.params_of("flow.resolve_run")[0];
    assert_eq!(sent["confirm"], true);
    assert_eq!(sent["action"], "skip");
    assert_eq!(sent["run_id"], RUN);
    assert!(
        sent["idempotency_key"]
            .as_str()
            .unwrap()
            .starts_with("cli-")
    );
    // The other mutating run commands never carry the member.
    assert_exit(&cli(dir.path(), &["flow", "cancel", RUN]).await, 0);
    assert!(
        fake.params_of("flow.cancel_run")[0]
            .get("confirm")
            .is_none()
    );
    // confirm-run is for a run that waits over a cap, not for an interrupted one.
    let (code, text) = on_terminal(
        dir.path(),
        &["flow", "confirm-run", RUN],
        Streams::All,
        "",
        "",
    )
    .await;
    assert_eq!(code, 1, "{text}");
    assert!(fake.params_of("flow.confirm_run").is_empty());
}

// ---- tests: keys, errors, hostile text ----------------------------------------------------------

#[tokio::test]
async fn every_mutating_flow_call_carries_a_key_and_a_given_key_is_used_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|_, _| {
            Reply::Result(json!({"flow_id": "f", "revision": 1, "enabled": true,
            "run_id": RUN, "state": "queued", "seq": 0, "deleted": true}))
        }),
    );
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", &manual_flow());
    for args in [
        vec!["flow", "put", p(&file)],
        vec!["flow", "import", p(&file)],
        vec!["flow", "enable", "f"],
        vec!["flow", "disable", "f"],
        vec!["flow", "delete", "f", "--yes"],
        vec!["flow", "run", "f"],
        vec!["flow", "cancel", RUN],
    ] {
        assert_exit(&cli(dir.path(), &args).await, 0);
        let mut again = args.clone();
        again.extend(["--idempotency-key", "my-own-key-0123456789"]);
        assert_exit(&cli(dir.path(), &again).await, 0);
    }
    for method in [
        "flow.put",
        "flow.import",
        "flow.set_enabled",
        "flow.delete",
        "flow.run",
        "flow.cancel_run",
    ] {
        let sent = fake.params_of(method);
        assert!(sent.len() >= 2, "{method}");
        assert!(
            sent.iter()
                .any(|p| p["idempotency_key"] == "my-own-key-0123456789"),
            "{method}"
        );
        assert!(
            sent.iter()
                .any(|p| p["idempotency_key"].as_str().unwrap().starts_with("cli-")),
            "{method}"
        );
    }
    let bad = cli(
        dir.path(),
        &["flow", "enable", "f", "--idempotency-key", "short"],
    )
    .await;
    assert_exit(&bad, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_reply_names_the_key_to_repeat_the_flow_change_with() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = fake_with(dir.path(), ALL, Arc::new(|_, _| Reply::Close));
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", &manual_flow());
    let out = cli(dir.path(), &["flow", "import", p(&file)]).await;
    assert_exit(&out, 5);
    assert!(
        stderr(&out).contains("--idempotency-key cli-"),
        "{}",
        stderr(&out)
    );
    let out = cli(dir.path(), &["flow", "delete", "f", "--yes"]).await;
    assert_exit(&out, 5);
    assert!(
        stderr(&out).contains("--idempotency-key cli-"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test]
async fn the_error_classes_of_the_flow_methods() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|method, _| match method {
            "flow.get" => Reply::Error(-32010, "not found", json!({})),
            "flow.run" => Reply::Error(-32052, "flow is disabled", json!({"detail": "disabled"})),
            "flow.history" => Reply::Error(-32011, "conflict", json!({})),
            "flow.run_status" => Reply::Error(
                -32054,
                "bindings refused",
                json!({"issues": [
                {"path": "bindings.connections", "message": "binding_missing"}]}),
            ),
            "flow.list" => Reply::Error(-32013, "automation disabled", json!({})),
            _ => Reply::Result(json!({})),
        }),
    );
    assert_exit(&cli(dir.path(), &["flow", "get", "f"]).await, 2);
    let out = cli(dir.path(), &["flow", "run", "f"]).await;
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("disabled"));
    assert_exit(&cli(dir.path(), &["flow", "history", "f"]).await, 1);
    let out = cli(dir.path(), &["flow", "status", RUN]).await;
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("bindings.connections"),
        "{}",
        stderr(&out)
    );
    assert_exit(&cli(dir.path(), &["flow", "list"]).await, 1);
    // A daemon without the flow feature or with automation off is named before any method.
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(dir.path(), &[], Arc::new(|_, _| Reply::Result(json!({}))));
    let out = cli(dir.path(), &["flow", "list"]).await;
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("not enabled"), "{}", stderr(&out));
    assert!(!fake.methods().contains(&"flow.list".to_owned()));
}

#[tokio::test]
async fn daemon_text_in_flow_output_is_cleaned_and_a_flow_is_shown_whole() {
    let long = "x".repeat(2000);
    let long2 = long.clone();
    let dir = tempfile::tempdir().unwrap();
    let _fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(move |method, _| match method {
            "flow.list" => Reply::Result(
                json!({"flows": [{"flow_id": "f", "name": "bad\u{1b}[2J\u{202e}name",
                "revision": 1, "enabled": false, "updated_at": 0, "triggers": [{"kind": "manual"}],
                "held": false}], "next_cursor": null}),
            ),
            "flow.get" => {
                let mut reply = held_reply(HASH, 1);
                reply["state"] = json!("active_revision");
                reply["flow"] = json!({"text": long2, "bidi": "a\u{202e}b"});
                reply["held"] = Value::Null;
                Reply::Result(reply)
            }
            "flow.export" => Reply::Result(json!({"flow": {"text": long2, "bidi": "a\u{202e}b"},
                "requirements": {"connections": [], "printers": [], "templates": []}})),
            _ => Reply::Result(json!({})),
        }),
    );
    for args in [vec!["flow", "list"], vec!["--json", "flow", "list"]] {
        let out = cli(dir.path(), &args).await;
        assert_exit(&out, 0);
        let all = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            !all.contains('\u{1b}') && !all.contains('\u{202e}'),
            "{all:?}"
        );
    }
    // `--json` of a flow keeps a long string whole (a flow is at most 32 KiB). `get` is
    // display-cleaned; `export` is faithful to what the daemon stored (on a pipe).
    let out = cli(dir.path(), &["--json", "flow", "get", "f"]).await;
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["flow"]["text"].as_str().unwrap().len(), 2000);
    assert!(!doc["flow"]["bidi"].as_str().unwrap().contains('\u{202e}'));
    let out = cli(dir.path(), &["--json", "flow", "export", "f"]).await;
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["flow"]["text"].as_str().unwrap().len(), 2000);
    assert_eq!(
        doc["flow"]["bidi"], "a\u{202e}b",
        "an export is not rewritten"
    );
}

// ---- tests: standard error, long fields, held summary, early checks) ----------

/// Run a command on a terminal whose standard error is a pipe (so nothing it prints for the
/// person is visible) and type `typed` blind, after the command has had time to prompt.
async fn blind_stderr(data: &Path, args: &[&str], typed: &str) -> (i32, String) {
    let data = data.to_path_buf();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let typed = typed.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut command = reyin();
        command.arg("--data-dir").arg(&data).args(&args);
        let mut terminal = pty::spawn(command, Streams::NoStderr);
        std::thread::sleep(std::time::Duration::from_millis(900));
        // The command may already be gone; a failed write is part of the refusal.
        let _ = terminal.master.write_all(typed.as_bytes());
        terminal.finish(String::new())
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_commands_that_show_a_review_need_standard_error_on_a_terminal_too() {
    // Real daemon: a held flow, then an approval with standard error hidden and the id typed
    // blind. The review would not have been seen, so nothing may be approved.
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", EXAMPLE);
    assert_exit(&cli(&data, &["flow", "put", p(&file)]).await, 0);
    let id = "example-shopify-paid-label";
    let (code, _) = blind_stderr(
        &data,
        &with(&["flow", "approve", id], &BINDS),
        &format!("{id}\n"),
    )
    .await;
    assert_eq!(code, 1);
    assert_eq!(stored_count(&data).await, 0, "a flow was approved unseen");
    let held = cli(&data, &["--json", "flow", "get", id]).await;
    assert_eq!(json(&held)["state"], "imported_inactive");
    rig.daemon.shutdown().await;

    // The other commands that print their evidence on standard error.
    let dir = tempfile::tempdir().unwrap();
    let fake = flow_fake(dir.path(), "awaiting_confirmation");
    let cases: [(Vec<&str>, String, &str); 3] = [
        (
            vec!["flow", "confirm-run", RUN],
            format!("{RUN}\n"),
            "flow.confirm_run",
        ),
        (
            vec!["flow", "delete", "shop-flow"],
            "shop-flow\n".to_owned(),
            "flow.delete",
        ),
        (
            vec!["flow", "approve", "shop-flow"],
            "shop-flow\n".to_owned(),
            "flow.approve_import",
        ),
    ];
    for (args, typed, method) in cases {
        let (code, _) = blind_stderr(dir.path(), &args, &typed).await;
        assert_eq!(code, 1, "{args:?}");
        assert!(!fake.methods().contains(&method.to_owned()), "{args:?}");
    }
    let dir = tempfile::tempdir().unwrap();
    let fake = flow_fake(dir.path(), "interrupted");
    let (code, _) = blind_stderr(
        dir.path(),
        &["flow", "resolve", RUN, "retry"],
        &format!("{RUN}\n"),
    )
    .await;
    assert_eq!(code, 1);
    assert!(fake.params_of("flow.resolve_run").is_empty());
    // A script with --yes needs no terminal at all for delete.
    assert_exit(
        &cli(dir.path(), &["flow", "delete", "shop-flow", "--yes"]).await,
        0,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_approve_review_shows_long_fields_whole() {
    // A request path of 400 characters: the review shows all of it, tail included (the hash
    // covers the whole summary, so the review must too).
    let tail = "SECRET-TAIL-0123456789";
    let long = format!("POST /{}/{tail}", "a".repeat(400));
    let dir = tempfile::tempdir().unwrap();
    let long2 = long.clone();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(move |method, params| match method {
            "flow.get" => {
                let mut reply = held_reply(HASH, 2);
                reply["summary"]["destinations"][0]["requests"] = json!([long2]);
                Reply::Result(reply)
            }
            "flow.approve_import" => Reply::Result(json!({
                "flow_id": params["flow_id"], "revision": 2, "state": "inactive",
                "enabled": false, "approved": true, "summary_hash": HASH})),
            _ => Reply::Error(-32601, "unexpected", json!({})),
        }),
    );
    let (code, text) = typed_at_prompt(dir.path(), &["flow", "approve", "f"], "f\n").await;
    assert_eq!(code, 0, "{text}");
    // The terminal may wrap the line; the whole request is still on the screen.
    let flat: String = text.replace(['\r', '\n'], "");
    assert!(flat.contains(&long), "the review was cut: {text}");
    assert!(!flat.contains("..."), "{text}");
    assert!(fake.methods().contains(&"flow.approve_import".to_owned()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_get_with_bind_shows_the_held_summary_of_an_update() {
    let rig = rig(true).await;
    let data = rig.data();
    let work = tempfile::tempdir().unwrap();
    let file = write(work.path(), "f.json", EXAMPLE);
    assert_exit(
        &cli(&data, &with(&["flow", "import", p(&file)], &BINDS)).await,
        0,
    );
    approve_held(&data, "example-shopify-paid-label", example_bindings()).await;
    // An update that is not a continuation (no --expected-revision) is held while the first
    // revision stays stored.
    let update = write(
        work.path(),
        "u.json",
        &EXAMPLE.replace("\"revision\": 1,", "\"revision\": 2,"),
    );
    let put = cli(&data, &["--json", "flow", "put", p(&update)]).await;
    assert_exit(&put, 0);
    assert_eq!(json(&put)["state"], "imported_inactive");
    assert_schema("flow-put.schema.json", &json(&put));
    // The reply says which revision is stored while this one is held.
    assert_eq!(json(&put)["running_revision"], 1);
    assert_eq!(json(&put)["running_enabled"], false);
    let human = cli(&data, &["flow", "put", p(&update)]).await;
    let shown = String::from_utf8_lossy(&human.stdout).into_owned();
    assert!(shown.contains("stored\trevision\t1"), "{shown}");
    let id = "example-shopify-paid-label";
    let got = cli(&data, &with(&["--json", "flow", "get", id], &BINDS)).await;
    assert_exit(&got, 0);
    let held_hash = json(&got)["held"]["summary_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    let human = cli(&data, &with(&["flow", "get", id], &BINDS)).await;
    assert_exit(&human, 0);
    let text = String::from_utf8_lossy(&human.stdout).into_owned();
    assert!(text.contains("held\trevision\t2"), "{text}");
    assert!(
        text.contains(&format!("held\tsummary-hash\t{held_hash}")),
        "{text}"
    );
    assert!(text.contains("held\tprints\tyes"), "{text}");
    rig.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_and_resolve_check_before_asking() {
    // An unknown flow: not found (exit 2) before any prompt.
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_with(
        dir.path(),
        ALL,
        Arc::new(|method, _| match method {
            "flow.get" => Reply::Error(-32010, "not found", json!({})),
            "flow.run_status" => Reply::Result(run_status("running")),
            _ => Reply::Result(json!({})),
        }),
    );
    let (code, text) = on_terminal(
        dir.path(),
        &["flow", "delete", "nothere"],
        Streams::All,
        "",
        "",
    )
    .await;
    assert_eq!(code, 2, "{text}");
    assert!(!text.contains("to continue"), "{text}");
    assert!(!fake.methods().contains(&"flow.delete".to_owned()));
    // A run that is not interrupted is not asked about at all.
    let (code, text) = on_terminal(
        dir.path(),
        &["flow", "resolve", RUN, "skip"],
        Streams::All,
        "",
        "",
    )
    .await;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("not interrupted"), "{text}");
    assert!(!text.contains("to continue"), "{text}");
    assert!(fake.params_of("flow.resolve_run").is_empty());
    // The delete prompt says a held revision goes with it.
    let dir = tempfile::tempdir().unwrap();
    let _fake = flow_fake(dir.path(), "interrupted");
    let (code, text) = typed_at_prompt(dir.path(), &["flow", "delete", "f"], "no\n").await;
    assert_eq!(code, 1);
    assert!(text.contains("held, unapproved revision"), "{text}");
}

#[tokio::test]
async fn flow_enable_names_the_way_back_for_each_kind_of_refusal() {
    // A held revision: review and approve it. A stored revision that was never approved and has
    // nothing held (a flow from before approval was recorded): export, raise the revision,
    // import, approve; `flow get --bind` and `flow approve` would both fail for it.
    for (detail, must, must_not) in [
        (
            "approval_required: this revision is held until it is approved",
            "reyin flow get example-shopify-paid-label --bind",
            "reyin flow export",
        ),
        (
            "approval_required: a newer revision is held until it is approved",
            "reyin flow approve example-shopify-paid-label --bind",
            "reyin flow export",
        ),
        (
            "approval_required: this revision was never approved",
            "reyin flow export example-shopify-paid-label -o FILE",
            "reyin flow get",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let _fake = fake_with(
            dir.path(),
            ALL,
            Arc::new(move |_, _| Reply::Error(-32011, "conflict", json!({"detail": detail}))),
        );
        let out = cli(
            dir.path(),
            &["flow", "enable", "example-shopify-paid-label"],
        )
        .await;
        assert_exit(&out, 1);
        let err = stderr(&out);
        assert!(err.contains(detail), "{err}");
        assert!(err.contains(must), "{detail}: {err}");
        assert!(!err.contains(must_not), "{detail}: {err}");
    }
}
