//! `reyin-sim --listen` refuses a non-loopback address (CH-11, SRV-1).
//!
//! The simulator is a plaintext fake printer with no TLS; a non-loopback
//! address is refused at startup, before any socket is bound.
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn simulator(address: &str) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_reyin-sim"))
        .args(["--emulator", "zpl", "--listen", address])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn listener_refuses_non_loopback() {
    for address in [
        "0.0.0.0:0",
        "[::]:0",
        "192.0.2.1:9100",
        "[::ffff:10.0.0.1]:0",
        "[2001:db8::1]:9100",
        "localhost:0",
        "not-an-address",
    ] {
        let mut child = simulator(address);
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let status = status.unwrap_or_else(|| panic!("{address}: the listener stayed up"));
        assert!(!status.success(), "{address} was accepted");
    }
}

#[test]
fn listener_still_serves_loopback() {
    let mut child = simulator("127.0.0.1:0");
    let stdout = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert!(line.starts_with("listening on 127.0.0.1"), "{line}");
}
