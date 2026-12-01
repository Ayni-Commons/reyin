//! The facade control client (`reyin::control`) against a running daemon.
//!
//! The client is enabled for these tests by a dev-dependency feature, so the shipped
//! `reyind` does not link it.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default
)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use reyin::ErrorCode;
use reyin::control::{
    ControlClient, IdempotencyKey, KeyRule, METHODS, Need, UserConfirmation, lookup,
};
use reyind::config::Config;
use reyind::daemon::{self, Daemon};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;

struct Live {
    daemon: Daemon,
    _dir: tempfile::TempDir,
    data: PathBuf,
}

/// A daemon with automation on, no listener but a loopback one, and the simulator.
async fn live() -> Live {
    let dir = tempfile::tempdir().unwrap();
    let data = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = Config::default();
    config.data_dir = data.clone();
    config.ipp.bind = vec!["127.0.0.1:0".parse().unwrap()];
    config.ipp.tls.mode = "disabled".into();
    config.hub.enabled = false;
    config.automation.enabled = true;
    config.batch.enabled = true;
    config.automation.hooks.listen = "127.0.0.1:0".into();
    let daemon = daemon::start(&config, true, false).await.unwrap();
    Live {
        daemon,
        _dir: dir,
        data,
    }
}

fn flow(id: &str) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Hello", "revision": 1,
        "trigger": {"kind": "manual"},
        "steps": [{"id": "s1", "kind": "set_variable", "params": {"name": "greeting", "value": "hello"}}]
    })
}

fn key() -> IdempotencyKey {
    IdempotencyKey::generate()
}

async fn import(c: &mut ControlClient, id: &str, key: &IdempotencyKey) -> Value {
    c.mutate(
        "flow.import",
        json!({"flow": {"inline": flow(id).to_string()}, "bindings": {}}),
        key,
    )
    .await
    .unwrap()
}

/// Approve what the import showed, as a person's click would.
async fn approve(c: &mut ControlClient, imported: &Value) -> Value {
    c.mutate_confirmed(
        "flow.approve_import",
        json!({"flow_id": imported["flow_id"], "revision": imported["revision"],
               "bindings": {}, "summary_hash": imported["summary_hash"]}),
        &key(),
        UserConfirmation::from_person_action(),
    )
    .await
    .unwrap()
}

async fn enable(c: &mut ControlClient, id: &str) -> Value {
    c.mutate(
        "flow.set_enabled",
        json!({"flow_id": id, "enabled": true}),
        &key(),
    )
    .await
    .unwrap()
}

async fn flow_state(c: &mut ControlClient, id: &str) -> Value {
    let list = c.call("flow.list", json!({})).await.unwrap();
    list["flows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["flow_id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_list_set_enabled_roundtrip() {
    let l = live().await;
    let mut c = ControlClient::open(&l.data, Need::Flow).await.unwrap();
    assert!(
        c.call("flow.list", json!({})).await.unwrap()["flows"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let imported = import(&mut c, "hello-flow", &key()).await;
    approve(&mut c, &imported).await;
    assert_eq!(flow_state(&mut c, "hello-flow").await["enabled"], false);
    let on = enable(&mut c, "hello-flow").await;
    assert_eq!(on["enabled"], true);
    assert_eq!(flow_state(&mut c, "hello-flow").await["enabled"], true);
    let off = c
        .mutate(
            "flow.set_enabled",
            json!({"flow_id": "hello-flow", "enabled": false}),
            &key(),
        )
        .await
        .unwrap();
    assert_eq!(off["enabled"], false);
    let got = c
        .call("flow.get", json!({"flow_id": "hello-flow"}))
        .await
        .unwrap();
    assert_eq!(got["approved"], true);
    // The reads of the other namespaces answer too.
    c.call("connection.list", json!({})).await.unwrap();
    l.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_token_gets_the_constant_refusal() {
    let l = live().await;
    let token_path = l.data.join("control.token");
    let real = std::fs::read_to_string(&token_path).unwrap();
    // The daemon holds its token in memory: a file with another one is a wrong token.
    std::fs::write(&token_path, "0".repeat(real.trim().len())).unwrap();
    let e = ControlClient::connect(&l.data).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::EPermissionRequired);
    assert_eq!(e.message, "the daemon rejected the control token");
    // The daemon's answer to any wrong token is the same one.
    let socket = UnixStream::connect(l.daemon.socket()).await.unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    for guess in ["a", "bb", "0".repeat(64).as_str()] {
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": "auth", "params": {"token": guess}});
        write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let mut out = String::new();
        reader.read_line(&mut out).await.unwrap();
        let reply: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(reply["error"]["code"], -32001);
        assert_eq!(reply["error"]["message"], "unauthorized");
        if out.is_empty() {
            break;
        }
    }
    l.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_key_is_an_idempotent_replay() {
    let l = live().await;
    let mut c = ControlClient::open(&l.data, Need::Flow).await.unwrap();
    let k = key();
    let first = import(&mut c, "replay-flow", &k).await;
    assert!(first.get("idempotent_replay").is_none());
    let second = import(&mut c, "replay-flow", &k).await;
    assert_eq!(second["idempotent_replay"], true);
    assert_eq!(second["summary_hash"], first["summary_hash"]);
    // The same key with other parameters is a conflict, never the first answer.
    let other = c
        .mutate(
            "flow.import",
            json!({"flow": {"inline": flow("replay-other").to_string()}, "bindings": {}}),
            &k,
        )
        .await
        .unwrap_err();
    assert_eq!(other.code, ErrorCode::EUnsupportedOption, "{other}");
    l.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirm_missing_is_invalid_params() {
    let l = live().await;
    // The client never leaves `confirm` out of a confirmed call, and it refuses to send a
    // confirmed method without one: both ends of that are tested.
    let mut c = ControlClient::open(&l.data, Need::Flow).await.unwrap();
    assert!(
        c.mutate("flow.confirm_run", json!({"run_id": "run_x"}), &key())
            .await
            .is_err()
    );
    // A raw call without `confirm` is an invalid-params answer from the daemon.
    let token = std::fs::read_to_string(l.daemon.token_path()).unwrap();
    let socket = UnixStream::connect(l.daemon.socket()).await.unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let mut ask = async |request: Value| {
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut out = String::new();
        reader.read_line(&mut out).await.unwrap();
        serde_json::from_str::<Value>(&out).unwrap()
    };
    let auth = ask(
        json!({"jsonrpc": "2.0", "id": 1, "method": "auth", "params": {"token": token.trim()}}),
    )
    .await;
    assert_eq!(auth["result"]["authenticated"], true);
    let raw = ask(
        json!({"jsonrpc": "2.0", "id": 2, "method": "flow.confirm_run",
        "params": {"run_id": "run_x", "idempotency_key": "raw-key-0123456789ab"}}),
    )
    .await;
    assert_eq!(raw["error"]["code"], -32602, "{raw}");
    // Through the client the confirmation reaches the daemon as `true`: the answer is about
    // the run, not about `confirm`.
    let e = c
        .mutate_confirmed(
            "flow.confirm_run",
            json!({"run_id": "run_x"}),
            &key(),
            UserConfirmation::from_person_action(),
        )
        .await
        .unwrap_err();
    assert!(!e.message.contains("confirm"), "{e}");
    l.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dry_run_and_run_status() {
    let l = live().await;
    let mut c = ControlClient::open(&l.data, Need::Flow).await.unwrap();
    let imported = import(&mut c, "manual-hello", &key()).await;
    approve(&mut c, &imported).await;
    // A run of a disabled flow is refused; once enabled a dry run starts and ends.
    let refused = c
        .mutate(
            "flow.run",
            json!({"flow_id": "manual-hello", "mode": "dry"}),
            &key(),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::EUnsupportedOption, "{refused}");
    enable(&mut c, "manual-hello").await;
    let run = c
        .mutate(
            "flow.run",
            json!({"flow_id": "manual-hello", "mode": "dry"}),
            &key(),
        )
        .await
        .unwrap();
    let run_id = run["run_id"].as_str().unwrap().to_owned();
    let mut state = Value::Null;
    for _ in 0..100 {
        let status = c
            .call("flow.run_status", json!({"run_id": run_id}))
            .await
            .unwrap();
        state = status["state"].clone();
        if state == "succeeded" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(state, "succeeded");
    let history = c
        .call("flow.history", json!({"flow_id": "manual-hello"}))
        .await
        .unwrap();
    assert_eq!(history["runs"].as_array().unwrap().len(), 1);
    l.daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_is_held_until_approved() {
    let l = live().await;
    let mut c = ControlClient::open(&l.data, Need::Flow).await.unwrap();
    let imported = import(&mut c, "held-flow", &key()).await;
    assert_eq!(imported["state"], "imported_inactive");
    let held = flow_state(&mut c, "held-flow").await;
    assert_eq!(held["state"], "imported_inactive");
    assert_eq!(held["approved"], false);
    // Enabling a flow that was never approved is refused (the same refusal, reached through the client).
    let refused = c
        .mutate(
            "flow.set_enabled",
            json!({"flow_id": "held-flow", "enabled": true}),
            &key(),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::EUnsupportedOption, "{refused}");
    // An approval of other content than the person saw (a wrong hash) is refused.
    let wrong = c
        .mutate_confirmed(
            "flow.approve_import",
            json!({"flow_id": "held-flow", "revision": imported["revision"],
                   "bindings": {}, "summary_hash": "0".repeat(64)}),
            &key(),
            UserConfirmation::from_person_action(),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong.code, ErrorCode::EUnsupportedOption, "{wrong}");
    assert_eq!(flow_state(&mut c, "held-flow").await["approved"], false);
    approve(&mut c, &imported).await;
    assert_eq!(flow_state(&mut c, "held-flow").await["approved"], true);
    assert_eq!(enable(&mut c, "held-flow").await["enabled"], true);
    l.daemon.shutdown().await;
}

// ---- the method table against the dispatcher --------------------------------------------------

/// What a daemon source file registers: (name, mutating, idem, fields constant).
fn registered(source: &str) -> Vec<(String, bool, String, String)> {
    let mut out = Vec::new();
    // `m("name", mutating, Idem::X, FIELDS)` (flow and batch).
    for (at, _) in source.match_indices("m(\"") {
        if !source[..at].ends_with(|c: char| c.is_whitespace() || c == '(') {
            continue;
        }
        let rest = &source[at + 3..];
        let end = rest.find(')').unwrap();
        let parts: Vec<&str> = rest[..end].split(',').map(str::trim).collect();
        let name = parts[0].trim_end_matches('"');
        out.push((
            name.to_owned(),
            parts[1] == "true",
            parts[2].trim_start_matches("Idem::").to_owned(),
            parts[3].to_owned(),
        ));
    }
    // `MethodSpec { name: "..", mutating: .., idem: Idem::X, fields: FIELDS }` (hooks).
    for (at, _) in source.match_indices("MethodSpec {") {
        let rest = &source[at..];
        let body = &rest[..rest.find('}').unwrap()];
        // The closure of the flow and batch modules builds a `MethodSpec` by field shorthand.
        if !body.contains("name: \"") {
            continue;
        }
        let field = |key: &str| {
            let from = body.find(key).unwrap() + key.len();
            body[from..].split(',').next().unwrap().trim().to_owned()
        };
        out.push((
            field("name:").trim_matches('"').to_owned(),
            field("mutating:") == "true",
            field("idem:").trim_start_matches("Idem::").to_owned(),
            field("fields:"),
        ));
    }
    out
}

fn takes_confirm(source: &str, fields: &str) -> bool {
    let head = format!("const {fields}:");
    let at = source.find(&head).unwrap_or_else(|| panic!("{fields}"));
    let body = &source[at..at + source[at..].find("];").unwrap()];
    body.contains("Field::required(\"confirm\"")
}

#[test]
fn method_table_matches_the_dispatcher() {
    let sources = [
        include_str!("../src/flow_methods.rs"),
        include_str!("../src/batch_methods.rs"),
        include_str!("../src/hooks_methods.rs"),
    ];
    let mut seen = Vec::new();
    for source in sources {
        for (name, mutating, idem, fields) in registered(source) {
            let row = lookup(&name)
                .unwrap_or_else(|| panic!("{name} is registered but not in the table"));
            let key = match idem.as_str() {
                "None" => KeyRule::None,
                "Accepts" => KeyRule::Accepts,
                "Required" => KeyRule::Required,
                other => panic!("{other}"),
            };
            assert_eq!(row.mutating, mutating, "{name}");
            assert_eq!(row.key, key, "{name}");
            assert_eq!(row.confirm, takes_confirm(source, &fields), "{name}");
            seen.push(name);
        }
    }
    // Every row is registered (api.info is the dispatcher's own), and nothing twice.
    let mut table: Vec<&str> = METHODS
        .iter()
        .map(|m| m.name)
        .filter(|n| *n != "api.info")
        .collect();
    table.sort_unstable();
    seen.sort_unstable();
    assert_eq!(table, seen.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(lookup("api.info").is_some_and(|m| !m.mutating));
    assert!(
        METHODS
            .iter()
            .all(|m| !m.name.is_empty() && reyind::api::valid_method_name(m.name))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_read_in_the_table_is_served() {
    let l = live().await;
    let mut c = ControlClient::open(&l.data, Need::Flow).await.unwrap();
    for m in METHODS.iter().filter(|m| !m.mutating) {
        match c.call(m.name, json!({})).await {
            Ok(_) => {}
            Err(e) => assert!(!e.message.contains("no such method"), "{}: {e}", m.name),
        }
    }
    // The client's call timeout leaves the daemon's handler deadline room to answer first.
    assert!(
        std::time::Duration::from_secs(15) > reyind::api::HANDLER_DEADLINE,
        "the client timeout must exceed the handler deadline"
    );
    l.daemon.shutdown().await;
}

// ---- the table against the running daemon, and against the source tree -------------------------

/// A raw authenticated connection: it sends exactly the members a test names, which the
/// client never would (no key, no `confirm`).
struct Raw {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    write: tokio::net::unix::OwnedWriteHalf,
    next: u64,
}

impl Raw {
    async fn open(l: &Live) -> Self {
        let token = std::fs::read_to_string(l.daemon.token_path()).unwrap();
        let socket = UnixStream::connect(l.daemon.socket()).await.unwrap();
        let (read, write) = socket.into_split();
        let mut raw = Self {
            reader: BufReader::new(read),
            write,
            next: 1,
        };
        let auth = raw.ask("auth", json!({"token": token.trim()})).await;
        assert_eq!(auth["result"]["authenticated"], true);
        raw
    }

    async fn ask(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let mut out = String::new();
        self.reader.read_line(&mut out).await.unwrap();
        serde_json::from_str(&out).unwrap()
    }
}

/// Every mutating row, sent with one member no method has. The daemon validates before it
/// acts, so nothing runs, and its list of findings shows which members the method requires:
/// `idempotency_key` exactly for `Required` rows, `confirm` exactly for confirm rows. (An
/// empty params object would run `automation.pause`, so it is never used.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_mutating_row_is_probed_with_an_invalid_member() {
    let l = live().await;
    let mut raw = Raw::open(&l).await;
    let mut probed = 0;
    for m in METHODS.iter().filter(|m| m.mutating) {
        let reply = raw.ask(m.name, json!({"zz_probe": 1})).await;
        assert_eq!(reply["error"]["code"], -32602, "{}: {reply}", m.name);
        let issues = reply["error"]["data"]["issues"].to_string();
        assert!(issues.contains("unknown_member"), "{}: {issues}", m.name);
        assert_eq!(
            issues.contains("idempotency_key"),
            m.key == KeyRule::Required,
            "{}: {issues}",
            m.name
        );
        assert_eq!(
            issues.contains("\"confirm\""),
            m.confirm,
            "{}: {issues}",
            m.name
        );
        probed += 1;
    }
    assert_eq!(probed, METHODS.iter().filter(|m| m.mutating).count());
    // Nothing ran: no flow, no pause.
    let mut c = ControlClient::open(&l.data, Need::Flow).await.unwrap();
    assert!(
        c.call("flow.list", json!({})).await.unwrap()["flows"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    l.daemon.shutdown().await;
}

/// Only these daemon files register methods. A method registered anywhere else is invisible
/// to the table check above, so a new file fails here until the table test reads it.
#[test]
fn only_the_known_files_register_methods() {
    fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs")
                && std::fs::read_to_string(&path).unwrap().contains("Idem::")
            {
                out.push(path.file_name().unwrap().to_string_lossy().into_owned());
            }
        }
    }
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    walk(&src, &mut found);
    found.sort();
    assert_eq!(
        found,
        [
            "batch_methods.rs",
            "flow_methods.rs",
            "hooks_methods.rs",
            "mod.rs"
        ],
        "a new file names `Idem::`: add it to the table test"
    );
}
