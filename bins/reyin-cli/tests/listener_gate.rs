//! The fake-printer listener of `reyin sim --listen` and the foreground
//! hub refuse a non-loopback address (CH-11, SRV-1).
//!
//! The listeners speak plaintext and offer no TLS, so a non-loopback address
//! is refused at startup with a non-zero exit and no listener left bound.
#![allow(clippy::unwrap_used)]

mod common;
use common::*;

use std::process::Stdio;
use std::time::{Duration, Instant};

/// Wait for the child to exit on its own; a listener that stays up is a failure.
fn exits_by_itself(mut child: std::process::Child) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

#[test]
fn sim_listener_refuses_non_loopback() {
    let dir = tempfile::tempdir().unwrap();
    for address in [
        "0.0.0.0:0",
        "[::]:0",
        "192.0.2.1:9100",
        "[::ffff:10.0.0.1]:0",
        "[2001:db8::1]:9100",
    ] {
        let child = reyin()
            .args(["--json", "sim", "--emulator", "zpl", "--listen", address])
            .arg("--data-dir")
            .arg(dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let status = exits_by_itself(child).unwrap_or_else(|| {
            panic!("the listener on {address} stayed up (plaintext, non-loopback)")
        });
        assert!(!status.success(), "{address} was accepted");
    }
}

#[test]
fn sim_listener_names_are_refused() {
    // a name is never resolved to decide: only a literal address passes
    let dir = tempfile::tempdir().unwrap();
    let child = reyin()
        .args([
            "--json",
            "sim",
            "--emulator",
            "zpl",
            "--listen",
            "localhost:0",
        ])
        .arg("--data-dir")
        .arg(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = exits_by_itself(child).expect("a name must be refused at startup");
    assert!(!status.success());
}

#[test]
fn sim_listener_still_serves_loopback() {
    let dir = tempfile::tempdir().unwrap();
    for address in ["127.0.0.1:0", "[::1]:0"] {
        let child = spawn_server(
            dir.path(),
            &["--json", "sim", "--emulator", "zpl", "--listen", address],
        );
        let value = first_line_then_kill(child);
        assert!(value["listening"].as_str().is_some(), "{address}");
    }
}
