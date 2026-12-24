//! The browser build's feature set did not move when the `mobile` feature arrived.
//!
//! For the two browser feature sets (`web`, the default, and `wasm-public`) on
//! `wasm32-unknown-unknown`, `cargo tree` lists every package of the build with the features it
//! is compiled with. The listing must equal the recorded one in `tests/golden/`, and it must
//! hold none of the packages only the mobile build brings. The listing names versions as well
//! as features, so any lock update that touches a browser dependency (a routine `cargo update`
//! included) fails here until it is re-recorded with
//! `REYIN_BLESS=1 cargo test -p reyin-editor-ui --test web_build_unchanged` and the golden
//! diff is reviewed.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

/// Packages only the mobile build may bring; none is in a browser build.
const MOBILE_ONLY: [&str; 9] = [
    "dioxus-desktop",
    "tao",
    "wry",
    "hyper",
    "hyper-util",
    "reyin-channel",
    "reyin-mobile-host",
    "reyin-transport-ble",
    "reyin-transport-tcp",
];

/// `cargo tree` for one feature set, as sorted unique `name version [features]` lines.
/// Local paths are dropped so the listing is the same in every checkout.
fn listing(features: &str) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let out = Command::new(cargo)
        // No colour whatever CARGO_TERM_COLOR says: a coloured ` (*)` mark would not be trimmed.
        .args([
            "tree",
            "--offline",
            "--locked",
            "--color",
            "never",
            "--prefix",
            "none",
        ])
        .args(["-e", "normal", "-f", "{p} [{f}]"])
        .args(["-p", "reyin-editor-ui", "--no-default-features"])
        .args(["--features", features])
        .args(["--target", "wasm32-unknown-unknown"])
        .arg("--manifest-path")
        .arg(manifest)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: BTreeSet<String> = text.lines().filter_map(normalise).collect();
    lines.into_iter().map(|l| l + "\n").collect()
}

/// `name v1.2.3 (/abs/path) [a,b] (*)` becomes `name v1.2.3 [a,b]`; a Windows path
/// (`(C:\\...)`) is dropped the same way.
fn normalise(line: &str) -> Option<String> {
    let line = line.trim().trim_end_matches(" (*)");
    if line.is_empty() {
        return None;
    }
    let mut out = line.to_owned();
    let path_start = out.find(" (/").or_else(|| {
        out.match_indices(" (").map(|(i, _)| i).find(|&i| {
            let b = out.as_bytes();
            b.get(i + 2).is_some_and(u8::is_ascii_alphabetic)
                && b.get(i + 3) == Some(&b':')
                && b.get(i + 4) == Some(&b'\\')
        })
    });
    if let Some(start) = path_start {
        let end = out[start..].find(')').map(|e| start + e + 1)?;
        out.replace_range(start..end, "");
    }
    Some(out)
}

fn check(features: &str, golden: &str) {
    let current = listing(features);
    let names: Vec<&str> = current
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert!(
        names.contains(&"reyin-editor-core"),
        "the listing looks wrong: {current}"
    );
    for banned in MOBILE_ONLY {
        assert!(
            !names.contains(&banned),
            "{banned} is in the {features} graph"
        );
    }
    let own = current
        .lines()
        .find(|l| l.starts_with("reyin-editor-ui "))
        .unwrap();
    assert!(!own.contains("mobile"), "{own}");
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(golden);
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::write(&path, &current).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("missing {golden}: {e}; run with REYIN_BLESS=1"));
    assert_eq!(
        current, want,
        "the {features} build's packages or features changed; review, then REYIN_BLESS=1"
    );
}

#[test]
fn the_web_build_graph_is_unchanged() {
    check("web", "web_build_graph.txt");
}

#[test]
fn the_public_web_build_graph_is_unchanged() {
    check("wasm-public", "wasm_public_build_graph.txt");
}

#[test]
fn paths_are_dropped_from_a_line() {
    assert_eq!(
        normalise("reyin-model v0.1.0 (/x/crates/reyin-model) [default] (*)").as_deref(),
        Some("reyin-model v0.1.0 [default]")
    );
    assert_eq!(
        normalise("url v2.5.4 [default,std]").as_deref(),
        Some("url v2.5.4 [default,std]")
    );
    assert_eq!(normalise("   "), None);
}
