//! `reyin-server --serve ADDR` refuses a non-loopback address (CH-11, SRV-1).
//!
//! The demo server speaks plaintext HTTP and offers no TLS, so it binds only a
//! literal loopback address, like `reyin serve` does.
#![allow(clippy::unwrap_used)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn demo(address: &str) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_reyin-server"))
        .args(["--serve", address])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn demo_refuses_non_loopback() {
    for address in [
        "0.0.0.0:0",
        "[::]:0",
        "192.0.2.1:8080",
        "[::ffff:10.0.0.1]:0",
        "[2001:db8::1]:8080",
        "localhost:0",
    ] {
        let mut child = demo(address);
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
        let status = status.unwrap_or_else(|| panic!("{address}: the demo server stayed up"));
        assert!(!status.success(), "{address} was accepted");
    }
}

#[test]
fn demo_still_serves_loopback() {
    for address in ["127.0.0.1:0", "[::1]:0"] {
        let mut child = demo(address);
        std::thread::sleep(Duration::from_millis(500));
        let running = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(running, "{address} must start");
    }
}
