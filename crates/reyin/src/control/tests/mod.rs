//! Tests of the control client against a fake server on a socket in a temporary directory.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reyin_model::ErrorCode;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixListener;

#[cfg(unix)]
mod service;

use super::client::{CALL_TIMEOUT, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, Probe, check_info};
use super::error::{clean, map_error};
use super::*;

/// A made-up token that must never show up anywhere but in the `auth` line.
const CANARY: &str = "canary0123456789abcdefcanary0123456789abcdef";

enum Reply {
    Result(Value),
    Err(i64, &'static str),
    WrongId,
    Raw(Vec<u8>),
    Close,
    Hang,
}

type Script = Arc<dyn Fn(&Value) -> Reply + Send + Sync>;

struct Fake {
    _dir: tempfile::TempDir,
    path: PathBuf,
    /// Every line the server received, as text.
    lines: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn requests(&self) -> Vec<Value> {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn methods(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|r| r["method"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn private_dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, path)
}

fn write_token(dir: &Path, text: &str, mode: u32) {
    let file = dir.join("control.token");
    std::fs::write(&file, text).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn info_reply() -> Value {
    json!({"api_version": "1.0", "daemon_version": "t", "features": ["batch", "flow", "hooks"]})
}

/// A fake daemon that accepts `CANARY` and answers every other request with `script`.
fn fake_with(script: impl Fn(&Value) -> Reply + Send + Sync + 'static) -> Fake {
    let (dir, path) = private_dir();
    write_token(&path, &format!("{CANARY}\n"), 0o600);
    let listener = UnixListener::bind(path.join("reyind.sock")).unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let script: Script = Arc::new(script);
    let seen = Arc::clone(&lines);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (read, mut write) = stream.into_split();
            let script = Arc::clone(&script);
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let mut reader = BufReader::new(read);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let request: Value = serde_json::from_str(&line).unwrap();
                    // The token is recorded as the word `TOKEN`, so no test log holds it.
                    seen.lock()
                        .unwrap()
                        .push(line.trim_end().replace(CANARY, "TOKEN"));
                    let id = request["id"].clone();
                    let reply = if request["method"] == "auth" {
                        if request["params"]["token"] == CANARY {
                            Reply::Result(json!({"authenticated": true}))
                        } else {
                            Reply::Err(-32001, "unauthorized")
                        }
                    } else {
                        script(&request)
                    };
                    let bytes = match reply {
                        Reply::Result(v) => {
                            format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "result": v}))
                                .into_bytes()
                        }
                        Reply::Err(code, message) => format!(
                            "{}\n",
                            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
                        )
                        .into_bytes(),
                        Reply::WrongId => {
                            format!("{}\n", json!({"jsonrpc": "2.0", "id": 9999, "result": {}}))
                                .into_bytes()
                        }
                        Reply::Raw(bytes) => bytes,
                        Reply::Close => return,
                        Reply::Hang => {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            return;
                        }
                    };
                    if write.write_all(&bytes).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    Fake {
        _dir: dir,
        path,
        lines,
    }
}

fn fake() -> Fake {
    fake_with(|request| match request["method"].as_str().unwrap() {
        "api.info" => Reply::Result(info_reply()),
        _ => Reply::Result(json!({"ok": true})),
    })
}

fn key() -> IdempotencyKey {
    IdempotencyKey::parse("test-key-0123456789").unwrap()
}

fn code(error: &reyin_model::Error) -> ErrorCode {
    error.code
}

#[tokio::test]
async fn connects_authenticates_and_reads_api_info() {
    let f = fake();
    let mut client = ControlClient::open(&f.path, Need::Flow).await.unwrap();
    let info = client.call("api.info", json!({})).await.unwrap();
    assert_eq!(info["api_version"], "1.0");
    assert_eq!(f.methods(), ["auth", "api.info", "api.info"]);
    // The token went in the first line and nowhere else.
    let lines = f.lines.lock().unwrap().clone();
    assert!(lines[0].contains("\"token\":\"TOKEN\""));
    assert!(lines[1..].iter().all(|l| !l.contains("TOKEN")));
}

#[test]
fn api_info_version_and_feature_checked() {
    let ok = json!({"api_version": "1.3", "features": ["flow"]});
    assert!(check_info(&ok, Need::Flow).is_ok());
    assert!(check_info(&ok, Need::Hooks).is_err());
    assert!(check_info(&ok, Need::Batch).is_err());
    let old = json!({"api_version": "2.0", "features": ["flow"]});
    assert!(check_info(&old, Need::Flow).is_err());
    let none = json!({"api_version": "1.0", "features": []});
    let e = check_info(&none, Need::Flow).unwrap_err();
    assert!(e.message.contains("not enabled"), "{e}");
    assert!(check_info(&json!({}), Need::Flow).is_err());
    assert!(check_info(&json!({"api_version": "1.0", "features": [3]}), Need::Flow).is_err());
}

#[tokio::test]
async fn reply_over_cap_refused() {
    // One byte over the cap, then a newline.
    let f = fake_with(|r| {
        if r["method"] == "flow.list" {
            let mut big = vec![b'a'; MAX_REPLY_BYTES + 1];
            big.push(b'\n');
            Reply::Raw(big)
        } else {
            Reply::Result(json!({}))
        }
    });
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    let e = client.call("flow.list", json!({})).await.unwrap_err();
    assert!(e.message.contains("too large"), "{e}");
    // The stream is in an unknown state: the client serves nothing more.
    let again = client.call("api.info", json!({})).await.unwrap_err();
    assert!(again.message.contains("no longer usable"), "{again}");
}

#[tokio::test]
async fn reply_for_another_id_refused() {
    let f = fake_with(|_| Reply::WrongId);
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    let e = client.call("flow.list", json!({})).await.unwrap_err();
    assert!(e.message.contains("does not answer"), "{e}");
    assert!(client.call("flow.list", json!({})).await.is_err());
}

#[tokio::test]
async fn request_over_64k_refused_before_send() {
    let f = fake();
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    let huge = json!({"flow_id": "a".repeat(70_000)});
    let e = client.call("flow.get", huge).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::EUnsupportedOption);
    assert!(e.message.contains("64 KiB"), "{e}");
    // Nothing was sent, and the connection still works.
    client.call("api.info", json!({})).await.unwrap();
    assert_eq!(f.methods(), ["auth", "api.info"]);
}

#[tokio::test]
async fn limits_are_exact() {
    // A reply of exactly 1 MiB (newline not counted) is accepted.
    let f = fake_with(|r| {
        let id = r["id"].as_u64().unwrap();
        let base = format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"x\":\"\"}}}}");
        let pad = "a".repeat(MAX_REPLY_BYTES - base.len());
        let mut line =
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"x\":\"{pad}\"}}}}")
                .into_bytes();
        assert_eq!(line.len(), MAX_REPLY_BYTES);
        line.push(b'\n');
        Reply::Raw(line)
    });
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    let reply = client.call("flow.list", json!({})).await.unwrap();
    assert!(reply["x"].as_str().unwrap().len() > MAX_REPLY_BYTES - 64);

    // A request line of exactly 64 KiB (newline counted) is sent; one byte more is refused.
    let f = fake();
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    let size = |n: usize| {
        let request = json!({"jsonrpc": "2.0", "id": 2, "method": "flow.get",
                             "params": {"flow_id": "a".repeat(n)}});
        serde_json::to_vec(&request).unwrap().len() + 1
    };
    let fit = MAX_REQUEST_BYTES - size(0);
    assert_eq!(size(fit), MAX_REQUEST_BYTES);
    client
        .call("flow.get", json!({"flow_id": "a".repeat(fit)}))
        .await
        .unwrap();
    let e = client
        .call("flow.get", json!({"flow_id": "a".repeat(fit + 1)}))
        .await
        .unwrap_err();
    assert!(e.message.contains("64 KiB"), "{e}");
    assert_eq!(f.methods(), ["auth", "flow.get"]);
    assert_eq!(f.lines.lock().unwrap()[1].len() + 1, MAX_REQUEST_BYTES);
}

#[tokio::test]
async fn socket_symlink_refused() {
    let f = fake();
    let (_d, other) = private_dir();
    write_token(&other, CANARY, 0o600);
    std::os::unix::fs::symlink(f.path.join("reyind.sock"), other.join("reyind.sock")).unwrap();
    let e = ControlClient::connect(&other).await.unwrap_err();
    assert!(e.message.contains("link"), "{e}");
    assert!(f.lines.lock().unwrap().is_empty(), "the server saw bytes");
    // A regular file in place of the socket is refused too.
    let (_d2, third) = private_dir();
    write_token(&third, CANARY, 0o600);
    std::fs::write(third.join("reyind.sock"), "").unwrap();
    assert!(ControlClient::connect(&third).await.is_err());
}

#[tokio::test]
async fn token_symlink_refused() {
    let f = fake();
    std::fs::rename(f.path.join("control.token"), f.path.join("real")).unwrap();
    std::os::unix::fs::symlink(f.path.join("real"), f.path.join("control.token")).unwrap();
    let e = ControlClient::connect(&f.path).await.unwrap_err();
    assert!(e.message.contains("not a regular file"), "{e}");
    assert!(f.lines.lock().unwrap().is_empty());
}

#[tokio::test]
async fn token_fifo_refused_without_blocking() {
    let f = fake();
    let token = f.path.join("control.token");
    std::fs::remove_file(&token).unwrap();
    // `mkfifo` is run as a program: `libc::mkfifo` is an unsafe call and this crate forbids
    // unsafe code.
    let made = std::process::Command::new("mkfifo")
        .arg("-m")
        .arg("600")
        .arg(&token)
        .status()
        .unwrap();
    assert!(made.success());
    // A reader that blocks on the FIFO would hang here: the call runs under a timeout.
    let path = f.path.clone();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        ControlClient::connect(&path),
    )
    .await
    .expect("connect blocked on a FIFO");
    let e = outcome.unwrap_err();
    assert!(e.message.contains("not a regular file"), "{e}");
    // The open itself is non-blocking too (a FIFO swapped in after the lstat cannot hang it).
    assert!(crate::control::token::read_token(&token, euid()).is_err());
    assert!(f.lines.lock().unwrap().is_empty());
}

#[tokio::test]
async fn token_oversized_refused() {
    let f = fake();
    write_token(&f.path, &"a".repeat(1025), 0o600);
    let e = ControlClient::connect(&f.path).await.unwrap_err();
    assert!(e.message.contains("larger than 1 KiB"), "{e}");
    assert!(f.lines.lock().unwrap().is_empty());
    // Exactly 1 KiB is read (and then refused by the daemon as a wrong token).
    write_token(&f.path, &"a".repeat(1024), 0o600);
    let e = ControlClient::connect(&f.path).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::EPermissionRequired);
}

#[tokio::test]
async fn token_group_readable_refused() {
    let f = fake();
    for mode in [0o640, 0o604, 0o660, 0o644] {
        write_token(&f.path, CANARY, mode);
        let e = ControlClient::connect(&f.path).await.unwrap_err();
        assert!(e.message.contains("group or other"), "{mode:o}: {e}");
    }
    assert!(f.lines.lock().unwrap().is_empty());
}

#[tokio::test]
async fn token_missing_empty_or_odd_refused() {
    let f = fake();
    std::fs::remove_file(f.path.join("control.token")).unwrap();
    assert!(ControlClient::connect(&f.path).await.is_err());
    for text in [
        "",
        "  \n",
        "has space",
        "quote\"x",
        "back\\slash",
        "uml\u{e4}ut",
    ] {
        write_token(&f.path, text, 0o600);
        assert!(ControlClient::connect(&f.path).await.is_err(), "{text:?}");
    }
    assert!(f.lines.lock().unwrap().is_empty());
}

fn euid() -> u32 {
    super::token::current_euid()
}

#[tokio::test]
async fn server_uid_must_match_process_user() {
    let f = fake();
    // The server claims another user: the token is not sent.
    let e = ControlClient::connect_inner(
        &f.path,
        Probe {
            server_uid: Some(euid().wrapping_add(1)),
            ..Probe::default()
        },
    )
    .await
    .unwrap_err();
    assert!(e.message.contains("not run by the user"), "{e}");
    assert!(
        f.lines.lock().unwrap().is_empty(),
        "the server received a line"
    );
    // The same user works.
    ControlClient::connect_inner(&f.path, Probe::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn token_owner_must_match_process_user() {
    let f = fake();
    let token = f.path.join("control.token");
    let other = euid().wrapping_add(1);
    let e = super::token::read_token(&token, other).unwrap_err();
    assert!(e.message.contains("does not belong to the user"), "{e}");
    assert!(super::token::read_token(&token, euid()).is_ok());
    assert!(f.lines.lock().unwrap().is_empty());
}

#[tokio::test]
async fn data_dir_checks() {
    let f = fake();
    let me = euid();
    // Owned by another user (as far as the check knows): refused, before any connection.
    let e = ControlClient::connect_inner(
        &f.path,
        Probe {
            euid: Some(me.wrapping_add(1)),
            ..Probe::default()
        },
    )
    .await
    .unwrap_err();
    assert!(e.message.contains("does not belong"), "{e}");
    // Group or other writable.
    for mode in [0o770, 0o707, 0o777, 0o720] {
        std::fs::set_permissions(&f.path, std::fs::Permissions::from_mode(mode)).unwrap();
        let e = ControlClient::connect(&f.path).await.unwrap_err();
        assert!(e.message.contains("can write"), "{mode:o}: {e}");
    }
    std::fs::set_permissions(&f.path, std::fs::Permissions::from_mode(0o750)).unwrap();
    ControlClient::connect(&f.path).await.unwrap();
    std::fs::set_permissions(&f.path, std::fs::Permissions::from_mode(0o700)).unwrap();
    // A link to the directory is not followed.
    let (_d, holder) = private_dir();
    let link = holder.join("link");
    std::os::unix::fs::symlink(&f.path, &link).unwrap();
    let e = ControlClient::connect(&link).await.unwrap_err();
    assert!(e.message.contains("not a directory"), "{e}");
    // A file, and a missing path.
    assert!(
        ControlClient::connect(&f.path.join("control.token"))
            .await
            .is_err()
    );
    assert!(ControlClient::connect(&f.path.join("nope")).await.is_err());
}

#[tokio::test]
async fn one_deadline_covers_write_and_read() {
    // The server reads the request and never answers.
    let f = fake_with(|_| Reply::Hang);
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    client.set_deadline(Duration::from_millis(300));
    let started = std::time::Instant::now();
    let e = client.call("flow.list", json!({})).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::ETransportTimeout);
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
    // After a timeout the client serves nothing more.
    assert!(
        client
            .call("flow.list", json!({}))
            .await
            .unwrap_err()
            .message
            .contains("no longer usable")
    );
}

#[tokio::test]
async fn unknown_and_legacy_method_refused() {
    let f = fake();
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    for name in [
        "status",
        "printers",
        "add_manual",
        "forget",
        "pair",
        "share",
        "jobs",
        "auth",
        "flow.nope",
        "admin.shutdown",
        "",
        "flow.list\n{\"x\":1}",
        "\u{1b}[31mflow.list",
    ] {
        let e = client.call(name, json!({})).await.unwrap_err();
        assert_eq!(code(&e), ErrorCode::EUnsupportedOption, "{name:?}");
        assert!(!e.message.contains('\u{1b}') && !e.message.contains('\n'));
        assert!(client.mutate(name, json!({}), &key()).await.is_err());
    }
    assert_eq!(f.methods(), ["auth"]);
}

#[tokio::test]
async fn mutation_needs_idempotency_key() {
    for m in METHODS {
        assert_eq!(m.mutating, m.key != KeyRule::None, "{}", m.name);
    }
    let f = fake();
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    // A read goes through `call`, a mutation through `mutate`, and not the other way round.
    assert!(
        client
            .call("flow.set_enabled", json!({"flow_id": "a", "enabled": true}))
            .await
            .is_err()
    );
    assert!(client.mutate("flow.list", json!({}), &key()).await.is_err());
    client
        .mutate(
            "flow.set_enabled",
            json!({"flow_id": "a", "enabled": true}),
            &key(),
        )
        .await
        .unwrap();
    let sent = f.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1]["params"]["idempotency_key"], key().as_str());
    assert!(sent[1]["params"].get("confirm").is_none());
}

/// `flow.discard_held` only removes unapproved held content: a keyed write that asks for no
/// confirmation (CA-34), so it goes through `mutate`, never `mutate_confirmed`.
#[tokio::test]
async fn discard_held_is_a_keyed_write_without_confirmation() {
    let info = lookup("flow.discard_held").expect("in the table");
    assert!(info.mutating && !info.confirm);
    assert_eq!(info.key, KeyRule::Required);
    assert_eq!(
        METHODS
            .iter()
            .filter(|m| m.name == "flow.discard_held")
            .count(),
        1
    );
    let f = fake();
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    // A read call, a confirmed call and a caller-set `confirm` are refused before sending.
    let params = json!({"flow_id": "a", "revision": 2, "summary_hash": "h"});
    assert!(
        client
            .call("flow.discard_held", params.clone())
            .await
            .is_err()
    );
    let e = client
        .mutate_confirmed(
            "flow.discard_held",
            params.clone(),
            &key(),
            UserConfirmation::from_person_action(),
        )
        .await
        .unwrap_err();
    assert!(e.message.contains("does not take"), "{e}");
    assert!(
        client
            .mutate(
                "flow.discard_held",
                json!({"flow_id": "a", "revision": 2, "summary_hash": "h", "confirm": true}),
                &key()
            )
            .await
            .is_err()
    );
    assert_eq!(f.methods(), ["auth"]);
    client
        .mutate("flow.discard_held", params, &key())
        .await
        .unwrap();
    let sent = f.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1]["method"], "flow.discard_held");
    assert_eq!(sent[1]["params"]["idempotency_key"], key().as_str());
    assert_eq!(sent[1]["params"]["revision"], 2);
    assert!(sent[1]["params"].get("confirm").is_none());
}

#[test]
fn idempotency_key_grammar() {
    for ok in [
        "a".repeat(16),
        "a".repeat(128),
        "Az09._:-Az09._:-".to_owned(),
    ] {
        assert!(IdempotencyKey::parse(&ok).is_ok(), "{ok}");
    }
    for bad in [
        "a".repeat(15),
        "a".repeat(129),
        "has space 0123456789".to_owned(),
        "slash/0123456789ab".to_owned(),
        "umlaut\u{e4}0123456789".to_owned(),
        "line\nbreak0123456789".to_owned(),
        String::new(),
    ] {
        assert!(IdempotencyKey::parse(&bad).is_err(), "{bad:?}");
    }
    let a = IdempotencyKey::generate();
    let b = IdempotencyKey::generate();
    assert_ne!(a, b);
    assert!(a.as_str().starts_with("fac-") && a.as_str().len() == 30);
    assert!(IdempotencyKey::parse(a.as_str()).is_ok());
}

#[tokio::test]
async fn unknown_outcome_error_names_the_key() {
    // The socket closes with no answer: the outcome is unknown.
    let f = fake_with(|_| Reply::Close);
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    let e = client
        .mutate(
            "flow.set_enabled",
            json!({"flow_id": "a", "enabled": true}),
            &key(),
        )
        .await
        .unwrap_err();
    assert!(
        e.message
            .contains("repeat it with the same idempotency key test-key-0123456789")
    );
    // A busy daemon is an unknown outcome too; a plain refusal is not.
    let f = fake_with(|r| match r["params"]["flow_id"].as_str() {
        Some("busy") => Reply::Err(-32016, "busy"),
        _ => Reply::Err(-32010, "no such flow"),
    });
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    let busy = client
        .mutate("flow.delete", json!({"flow_id": "busy"}), &key())
        .await
        .unwrap_err();
    assert_eq!(code(&busy), ErrorCode::ETransportBusy);
    assert!(busy.message.contains("same idempotency key"), "{busy}");
    let gone = client
        .mutate("flow.delete", json!({"flow_id": "x"}), &key())
        .await
        .unwrap_err();
    assert!(!gone.message.contains("idempotency"), "{gone}");
}

#[tokio::test]
async fn confirm_in_params_refused() {
    let f = fake();
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    for params in [
        json!({"run_id": "r", "confirm": true}),
        json!({"run_id": "r", "confirm": false}),
        json!({"run_id": "r", "idempotency_key": "x"}),
    ] {
        assert!(
            client
                .call("flow.run_status", params.clone())
                .await
                .is_err()
        );
        assert!(
            client
                .mutate("flow.cancel_run", params.clone(), &key())
                .await
                .is_err()
        );
        assert!(
            client
                .mutate_confirmed(
                    "flow.confirm_run",
                    params,
                    &key(),
                    UserConfirmation::from_person_action()
                )
                .await
                .is_err()
        );
    }
    assert!(client.call("flow.list", json!([1])).await.is_err());
    assert_eq!(f.methods(), ["auth"]);
}

#[tokio::test]
async fn confirm_methods_need_confirmation() {
    let confirm: Vec<&str> = METHODS
        .iter()
        .filter(|m| m.confirm)
        .map(|m| m.name)
        .collect();
    assert_eq!(
        confirm,
        [
            "flow.approve_import",
            "flow.confirm_run",
            "flow.resolve_run",
            "automation.resume",
            "connection.release"
        ]
    );
    let f = fake();
    let mut client = ControlClient::connect(&f.path).await.unwrap();
    for name in &confirm {
        let e = client.mutate(name, json!({}), &key()).await.unwrap_err();
        assert!(e.message.contains("mutate_confirmed"), "{name}: {e}");
    }
    // A method with no confirmation does not take one.
    let e = client
        .mutate_confirmed(
            "flow.set_enabled",
            json!({}),
            &key(),
            UserConfirmation::from_person_action(),
        )
        .await
        .unwrap_err();
    assert!(e.message.contains("does not take"), "{e}");
    assert_eq!(f.methods(), ["auth"]);
    // The confirmed path sends `confirm: true` and the key.
    client
        .mutate_confirmed(
            "flow.confirm_run",
            json!({"run_id": "run_x"}),
            &key(),
            UserConfirmation::from_person_action(),
        )
        .await
        .unwrap();
    let sent = &f.requests()[1];
    assert_eq!(sent["params"]["confirm"], true);
    assert_eq!(sent["params"]["idempotency_key"], key().as_str());
}

#[test]
fn error_map_codes() {
    let class = |code: i64| map_error(&json!({"code": code, "message": "m"})).code;
    assert_eq!(class(-32001), ErrorCode::EPermissionRequired);
    for c in [-32002, -32010] {
        assert_eq!(class(c), ErrorCode::EPrinterNotFound, "{c}");
    }
    for c in [
        -32601, -32004, -32602, -32600, -32700, -32011, -32013, -32014, -32050, -32052, -32053,
        -32054, -32030, -32031, -32032, -32033, -32071,
    ] {
        assert_eq!(class(c), ErrorCode::EUnsupportedOption, "{c}");
    }
    for c in [-32012, -32015, -32016, -32017, -32051, -32070] {
        assert_eq!(class(c), ErrorCode::ETransportBusy, "{c}");
    }
    for c in [-32603, 0, 1, -1] {
        assert_eq!(class(c), ErrorCode::EInternal, "{c}");
    }
    assert_eq!(map_error(&json!("junk")).code, ErrorCode::EInternal);
    let e = map_error(&json!({"code": -32051, "message": "m",
        "data": {"detail": "d", "retry_after_ms": 30, "issues": [{"path": "/a", "message": "bad"}]}}));
    assert!(
        e.message.contains("(d)")
            && e.message.contains("/a: bad")
            && e.message.contains("retry in 30 ms")
    );
}

#[test]
fn error_text_is_cut_and_cleaned() {
    let hostile = format!("\u{1b}[31mred\u{7}\u{202e}{}", "x".repeat(5000));
    let e = map_error(&json!({"code": -32602, "message": hostile,
        "data": {"detail": "line\nbreak"}}));
    assert!(e.message.chars().count() <= 240 + 3, "{}", e.message.len());
    assert!(!e.message.chars().any(|c| c.is_control() || c == '\u{202e}'));
    assert!(e.message.contains("\\u{1b}") && e.message.ends_with("..."));
    assert_eq!(clean("short", 240), "short");
}

/// Collects the fields of every `tracing` event.
struct Capture(Arc<Mutex<String>>);

struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut out = self.0.lock().unwrap();
        out.push_str(event.metadata().target());
        out.push(' ');
        event.record(&mut Fields(&mut out));
        out.push('\n');
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// The process-wide buffer of `tracing` events. A scoped subscriber is not reliable here: the
/// other tests run the same callsites on other threads with no subscriber, and a callsite
/// that is first reached there caches "never". One global subscriber, installed once, sees
/// every event of every test, which is stricter (no event of any test may carry the token).
fn captured_events() -> Arc<Mutex<String>> {
    static EVENTS: std::sync::OnceLock<Arc<Mutex<String>>> = std::sync::OnceLock::new();
    Arc::clone(EVENTS.get_or_init(|| {
        let events = Arc::new(Mutex::new(String::new()));
        tracing::subscriber::set_global_default(Capture(Arc::clone(&events)))
            .expect("no other global subscriber in the unit tests");
        events
    }))
}

#[tokio::test]
async fn token_never_in_debug_error_or_trace() {
    let events = captured_events();
    let mut seen = String::new();

    // The daemon refuses the token (the file holds a different one).
    let f = fake();
    let wrong = "wrong0123456789wrong0123456789";
    write_token(&f.path, wrong, 0o600);
    let e = ControlClient::connect(&f.path).await.unwrap_err();
    write!(seen, "{e} {e:?} {} ", e.message).unwrap();

    // A working client: Debug of the client, calls, errors and a refused request.
    write_token(&f.path, CANARY, 0o600);
    let mut client = ControlClient::open(&f.path, Need::Flow).await.unwrap();
    write!(seen, "{client:?} ").unwrap();
    client.call("flow.list", json!({"limit": 5})).await.unwrap();
    let e = client.call("status", json!({})).await.unwrap_err();
    write!(seen, "{e} {e:?} ").unwrap();
    let e = client
        .mutate(
            "flow.set_enabled",
            json!({"flow_id": "a", "enabled": true, "confirm": 1}),
            &key(),
        )
        .await
        .unwrap_err();
    write!(seen, "{e} {e:?} ").unwrap();

    // The token type itself.
    let token = super::token::read_token(&f.path.join("control.token"), euid()).unwrap();
    write!(seen, "{token:?} {token:#?} ").unwrap();

    // Nothing from a call (a params value, a result body) is traced either.
    let _ = client
        .call("flow.get", json!({"flow_id": "PARAMCANARY"}))
        .await;
    let traced = events.lock().unwrap().clone();
    assert!(traced.contains("control call"), "no events were captured");
    for text in [&seen, &traced] {
        assert!(!text.contains(CANARY) && !text.contains(wrong), "{text}");
        assert!(!text.contains("PARAMCANARY"), "{text}");
    }
    assert!(!format!("{token:?}").contains(&token.as_str()[..8]));
}

#[test]
fn client_holds_no_token_after_connect() {
    // The struct of the client has no field that could hold the token.
    let source = include_str!("../client.rs");
    let start = source.find("pub struct ControlClient").unwrap();
    let body = &source[start..source[start..].find("\n}\n").unwrap() + start];
    let lower = body.to_ascii_lowercase();
    assert!(
        !lower.contains("token") && !lower.contains("string") && !lower.contains("vec<"),
        "{body}"
    );
    // The token is only ever a local of `connect_inner`/`authenticate`, which drop it.
    assert!(source.contains("drop(token);"));
}

#[test]
fn timeout_exceeds_handler_deadline() {
    // The daemon's handler deadline is 10 seconds (checked against it in the live tests).
    assert!(CALL_TIMEOUT > std::time::Duration::from_secs(10));
}

#[test]
fn surface_has_no_endpoint_param() {
    const FORBIDDEN: &[&str] = &[
        "url", "uri", "host", "addr", "address", "bind", "listen", "endpoint", "relay", "hub",
        "socket", "port",
    ];
    let mut signatures = 0;
    for source in [
        include_str!("../client.rs"),
        include_str!("../mod.rs"),
        include_str!("../token.rs"),
        include_str!("../methods.rs"),
    ] {
        for (at, _) in source.match_indices("pub ") {
            let mut rest = &source[at + 4..];
            while let Some(stripped) = ["const ", "unsafe ", "async ", "extern "]
                .iter()
                .find_map(|w| rest.strip_prefix(w))
            {
                rest = stripped;
            }
            if !rest.starts_with("fn ") {
                continue;
            }
            let end = source[at..].find(['{', ';']).unwrap() + at;
            let signature = &source[at..end];
            signatures += 1;
            for word in signature.split(|c: char| !c.is_ascii_alphanumeric()) {
                let word = word.to_ascii_lowercase();
                assert!(!FORBIDDEN.contains(&word.as_str()), "{signature}");
            }
            // The only `Path` a public function takes is the data directory, or, for the
            // explicit service-user mode (CA-31), the control directory of exactly these
            // functions: never a socket name, and no other function may take a path.
            if signature.contains("Path") {
                let service = [
                    "connect_service",
                    "open_service_with",
                    "authenticated_service_stream",
                ]
                .iter()
                .any(|name| signature.contains(&format!("fn {name}(")));
                assert!(
                    signature.contains("data_dir: &Path")
                        || (service && signature.contains("control_dir: &Path")),
                    "{signature}"
                );
            }
        }
    }
    assert!(signatures >= 10, "the scan found {signatures} signatures");
}
