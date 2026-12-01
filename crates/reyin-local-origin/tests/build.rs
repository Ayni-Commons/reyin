//! `build::local_origin_only_allowed_dependents`: the workspace dependency rule that makes
//! the local-origin proof unforgeable. It reads `cargo metadata --no-deps`, which lists every
//! declared dependency (normal, build, dev and target-specific, optional or not) of every
//! workspace member, so it does not depend on which cargo features are enabled.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::process::Command;

/// The only workspace packages that may name the crate directly.
const ALLOWED: [&str; 3] = ["reyin-core", "reyin-cli", "reyin-editor-ui"];
/// Packages that must never depend on it, named so a failure is explicit.
const FORBIDDEN: [&str; 6] = [
    "reyind",
    "reyin-flow",
    "reyin-hooks",
    "reyin-batch",
    "reyin",
    "reyin-ffi",
];
const CRATE: &str = "reyin-local-origin";

#[test]
fn local_origin_only_allowed_dependents() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let out = Command::new(cargo)
        .args([
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--offline",
        ])
        .arg("--manifest-path")
        .arg(&manifest)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let packages = meta["packages"].as_array().unwrap();
    let mut dependents = BTreeSet::new();
    let mut seen_self = false;
    for p in packages {
        let name = p["name"].as_str().unwrap();
        seen_self |= name == CRATE;
        let hit = p["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"].as_str() == Some(CRATE));
        if hit {
            dependents.insert(name.to_string());
        }
    }
    assert!(seen_self, "{CRATE} is not a workspace member");
    for d in &dependents {
        assert!(
            ALLOWED.contains(&d.as_str()),
            "{d} depends on {CRATE}; only {ALLOWED:?} may (CORE-9)"
        );
    }
    for f in FORBIDDEN {
        assert!(!dependents.contains(f), "{f} must not depend on {CRATE}");
    }
    // The type lives in core: the crate is not dead weight.
    assert!(
        dependents.contains("reyin-core"),
        "reyin-core must depend on {CRATE}: it owns the token type"
    );
}
