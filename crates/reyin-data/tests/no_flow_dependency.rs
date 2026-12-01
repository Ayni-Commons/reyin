//! `reyin-data` must never depend on `reyin-flow` outside tests: the two crates are
//! checked against each other by `pack::conditions_match_flow_vectors`, which needs
//! `reyin-flow` as a dev-dependency only. A normal or build dependency would put the
//! flow language into every data reader.

#![allow(clippy::unwrap_used)]

#[test]
fn flow_is_a_dev_dependency_only() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let tree = |edges: &str| {
        let out = std::process::Command::new(&cargo)
            .args([
                "tree",
                "-p",
                "reyin-data",
                "-e",
                edges,
                "--prefix",
                "none",
                "--offline",
                "--manifest-path",
            ])
            .arg(&manifest)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let shipped = tree("normal,build");
    assert!(
        !shipped.lines().any(|l| l.starts_with("reyin-flow ")),
        "reyin-flow is a production dependency"
    );
    // The test edge exists (so the check above is meaningful).
    assert!(tree("dev").lines().any(|l| l.starts_with("reyin-flow ")));
}
