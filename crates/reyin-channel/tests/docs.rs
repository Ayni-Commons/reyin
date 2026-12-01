//! The public channel registry states what the policy needs it to state (DOC-1, CH-3, CH-14, CH-15).

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn registry() -> Option<String> {
    let text = std::fs::read_to_string(root().join("docs/security/channels.md")).ok();
    // inside the development tree a missing registry is a failure, not a skip; a source
    // snapshot leaves the security documents out
    let in_repository = root().join("Cargo.lock").is_file()
        && root().join("crates/reyin-channel").is_dir()
        && root().join("docs/security").is_dir();
    assert!(
        text.is_some() || !in_repository,
        "docs/security/channels.md is missing"
    );
    text
}

fn section<'a>(text: &'a str, heading: &str) -> &'a str {
    let start = text
        .find(heading)
        .unwrap_or_else(|| panic!("missing {heading}"));
    let rest = &text[start + heading.len()..];
    rest.split("\n## ").next().unwrap()
}

/// CH-15: the registry lists every channel that exists today (network deployment section 2a).
#[test]
fn channels_registry_lists_every_channel() {
    let Some(text) = registry() else { return };
    for id in [
        "control-socket",
        "hub-admin-socket",
        "control-client",
        "ipp-listener",
        "ipp-tls-server",
        "sync-hub-listener",
        "sync-client",
        "jwks-fetch",
        "relay-client",
        "printer-link",
        "demo-server",
        "channel-tls-builder",
        "channel-pin-verifier",
    ] {
        assert!(
            text.lines().any(|l| l.starts_with(&format!("| {id} |"))),
            "registry row {id} missing"
        );
    }
}

/// CH-3: the loopback exposure is stated.
#[test]
fn loopback_exposure_stated() {
    let Some(text) = registry() else { return };
    let section = section(&text, "## Exposure: plaintext loopback TCP (class L-TCP)");
    for needle in [
        "no peer identity",
        "any local user or process",
        "8631",
        "8633",
    ] {
        assert!(
            section.contains(needle),
            "loopback section lacks {needle:?}"
        );
    }
    let ipp = std::fs::read_to_string(root().join("crates/reyin-ipp/src/lib.rs")).unwrap();
    assert!(ipp.contains("# Channel exposure (class L-TCP)"));
}

/// Section 6b.4: the printer-link exposure is stated in the registry and the crate docs.
#[test]
fn class_p_exposure_stated() {
    let Some(text) = registry() else { return };
    let section = section(&text, "## Exposure: printer link (class P)");
    for needle in [
        "no authentication, no encryption and no integrity",
        "9100",
        "LPD",
        "ipps",
    ] {
        assert!(section.contains(needle), "class P section lacks {needle:?}");
    }
    let tcp =
        std::fs::read_to_string(root().join("crates/reyin-transport-tcp/src/lib.rs")).unwrap();
    assert!(tcp.contains("# Channel exposure (class P)"));
}

/// CH-9: the Windows equivalent is described and marked as designed only.
#[test]
fn windows_equivalent_stated() {
    let Some(text) = registry() else { return };
    let section = section(&text, "## The Windows equivalent of class L");
    assert!(section.contains("FILE_FLAG_FIRST_PIPE_INSTANCE"));
    assert!(section.contains("designed only"));
}

/// Licence exceptions: exactly the reviewed ones. A new exception needs a new decision.
#[test]
fn license_exceptions_are_exactly_the_reviewed_ones() {
    let Ok(deny) = std::fs::read_to_string(root().join("deny.toml")) else {
        assert!(!root().join("Cargo.lock").is_file(), "deny.toml is missing");
        return;
    };
    let mut crates: Vec<&str> = deny
        .lines()
        .filter(|line| line.trim_start().starts_with("crate = "))
        .map(|line| line.split('"').nth(1).unwrap())
        .collect();
    crates.sort_unstable();
    assert_eq!(crates, ["libfuzzer-sys", "webpki-roots"]);
    assert!(root().join("LICENSES/CDLA-Permissive-2.0.txt").is_file());
}

/// The bundled roots never fall behind the release that fixed RUSTSEC-2026-0381 (1.0.10).
#[test]
fn bundled_roots_are_not_older_than_the_reviewed_floor() {
    let Ok(lock) = std::fs::read_to_string(root().join("Cargo.lock")) else {
        return;
    };
    let mut found = false;
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if line == "name = \"webpki-roots\"" {
            let version = lines
                .next()
                .unwrap()
                .trim_start_matches("version = ")
                .trim_matches('"');
            if let Some(patch) = version.strip_prefix("1.0.") {
                found = true;
                assert!(
                    patch.parse::<u32>().unwrap() >= 10,
                    "webpki-roots {version} is too old"
                );
            }
        }
    }
    assert!(found, "no webpki-roots 1.0.x in Cargo.lock");
}
