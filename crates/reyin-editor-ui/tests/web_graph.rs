//! The web build's dependency graph has none of the native packages (MD-44): no facade, no core,
//! no local-origin proof, no batch engine, no native dialog or browser opener. It runs
//! `cargo tree` for the web feature set. `tokio` is in the graph through `reyin-model` (as on main,
//! with the `sync` feature only); the test pins that, so a new `tokio` edge with `rt` or `net`
//! shows up. `reyin-editor-core` alone must not name any of them either.

#![allow(clippy::unwrap_used)]

use std::process::Command;

/// Packages that must not be in the web graph.
const ABSENT: [&str; 8] = [
    "reyin",
    "reyin-core",
    "reyin-local-origin",
    "reyin-batch",
    "reyin-flow",
    "reyin-hooks",
    "rfd",
    "webbrowser",
];

fn tree(args: &[&str]) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let out = Command::new(cargo)
        .args(["tree", "--offline", "--prefix", "none", "-e", "normal"])
        .args(args)
        .arg("--manifest-path")
        .arg(manifest)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn packages(listing: &str) -> Vec<&str> {
    listing
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect()
}

#[test]
fn the_web_graph_has_none_of_the_native_packages() {
    for feature in ["web", "wasm-public"] {
        let web = tree(&[
            "-p",
            "reyin-editor-ui",
            "--no-default-features",
            "--features",
            feature,
            "--target",
            "wasm32-unknown-unknown",
        ]);
        let names = packages(&web);
        assert!(
            names.contains(&"reyin-editor-core"),
            "the listing looks wrong: {web}"
        );
        for banned in ABSENT {
            assert!(
                !names.contains(&banned),
                "{banned} is in the {feature} graph"
            );
        }
    }
    let core = tree(&["-p", "reyin-editor-core"]);
    let names = packages(&core);
    for banned in ABSENT {
        assert!(!names.contains(&banned), "{banned} is in the core graph");
    }
}

#[test]
fn tokio_in_the_web_graph_is_only_the_sync_feature_of_the_model() {
    let listing = tree(&[
        "-p",
        "reyin-editor-ui",
        "--no-default-features",
        "--features",
        "web",
        "-i",
        "tokio",
        "-f",
        "{p} [{f}]",
    ]);
    let first = listing.lines().next().unwrap();
    assert!(first.starts_with("tokio "), "{first}");
    assert!(
        first.ends_with("[sync]"),
        "tokio has more than `sync` in the web graph: {first}"
    );
}
