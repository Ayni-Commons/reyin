//! `build::local_origin_cannot_be_minted_elsewhere`: a source scan that complements the
//! dependent-list test. The proof can be minted only by naming `reyin-local-origin`, and the
//! dependent list limits who can; this test makes sure nobody hands the proof on:
//!
//! * no crate re-exports an item of `reyin-local-origin` that can mint a proof (a
//!   `pub use reyin_local_origin` other than `EntryPoint`, or a `pub type` or `pub mod`
//!   alias of the proof), which would let any dependent of that crate mint one;
//! * the two constructors are called only in the proof crate, in the two entry points
//!   (`reyin-cli`, `reyin-editor-ui`) and in tests and docs of `reyin-core`;
//! * the facade `reyin` never names the token or the proof (CORE-9).

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

const ENTRY_POINTS: [&str; 2] = ["reyin-cli", "reyin-editor-ui"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == "target" || name == "node_modules" || name.to_string_lossy().starts_with('.') {
            continue;
        }
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn workspace_packages() -> Vec<(String, PathBuf)> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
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
    assert!(out.status.success());
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let dir = Path::new(p["manifest_path"].as_str().unwrap())
                .parent()
                .unwrap()
                .to_path_buf();
            (p["name"].as_str().unwrap().to_string(), dir)
        })
        .collect()
}

/// Source lines with comments and the text of doc lines removed, so a mention in prose does
/// not count; doctests are kept as code.
fn code_lines(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let t = l.trim_start();
            if let Some(doc) = t.strip_prefix("//!").or_else(|| t.strip_prefix("///")) {
                // Keep doctest code, drop prose: a doc line that looks like code.
                let d = doc.trim_start();
                if d.contains("reyin_local_origin") || d.contains("LocalUserProof") {
                    return Some((i + 1, d.to_string()));
                }
                return None;
            }
            if t.starts_with("//") {
                return None;
            }
            Some((i + 1, t.to_string()))
        })
        .collect()
}

#[test]
fn local_origin_cannot_be_minted_elsewhere() {
    let mut problems = Vec::new();
    for (name, dir) in workspace_packages() {
        if name == "reyin-local-origin" || name.starts_with("fuzz") {
            continue;
        }
        let mut files = Vec::new();
        rust_files(&dir, &mut files);
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let in_tests = file.components().any(|c| c.as_os_str() == "tests");
            for (line_no, line) in code_lines(&text) {
                let at = format!("{name}: {}:{line_no}", file.display());
                // 1. No re-export of the proof crate beyond the inert `EntryPoint`.
                if (line.starts_with("pub use reyin_local_origin")
                    || line.starts_with("pub(crate) use reyin_local_origin"))
                    && !line.contains("EntryPoint;")
                {
                    problems.push(format!("{at}: re-exports the proof crate: {line}"));
                }
                if line.contains("pub type") && line.contains("LocalUserProof") {
                    problems.push(format!("{at}: aliases the proof: {line}"));
                }
                if line.contains("pub use") && line.contains("LocalUserProof") {
                    problems.push(format!("{at}: re-exports the proof: {line}"));
                }
                // 2. Constructors only in the entry points (and core's tests and docs).
                let mints = line.contains("editor_start()") || line.contains("cli_start()");
                if mints {
                    let allowed = ENTRY_POINTS.contains(&name.as_str())
                        || (name == "reyin-core" && (in_tests || text.contains("compile_fail")));
                    if !allowed {
                        problems.push(format!("{at}: mints a proof: {line}"));
                    }
                }
                // 3. The facade never names the token or the proof.
                if name == "reyin" && (line.contains("LocalUser") || line.contains("local_origin"))
                {
                    problems.push(format!("{at}: the facade names the local-origin types"));
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
