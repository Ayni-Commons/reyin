//! `token_isolation::control_types_stay_in_host`: the control client, its token and the daemon's
//! feature needs are named only under `src/host/` (in practice `host/control.rs`). The screens and
//! the view-model see `ApiInfo` and `ApiError` only, so no page-reachable code holds or can reach
//! the token. It reads raw text, comments included.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

const HOST_ONLY: [&str; 4] = ["ControlClient", "ControlToken", "control.token", "Need::"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn named(source: &str) -> Vec<&'static str> {
    HOST_ONLY
        .into_iter()
        .filter(|t| source.contains(t))
        .collect()
}

#[test]
fn control_types_stay_in_host() {
    let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut in_host = false;
    let mut problems = Vec::new();
    for krate in [ui.clone(), ui.join("../reyin-editor-core")] {
        let mut files = Vec::new();
        rust_files(&krate.join("src"), &mut files);
        rust_files(&krate.join("tests"), &mut files);
        for file in files {
            let rel = file
                .strip_prefix(&krate)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if krate == ui && rel == "tests/token_isolation.rs" {
                continue;
            }
            let found = named(&std::fs::read_to_string(&file).expect("read"));
            if found.is_empty() {
                continue;
            }
            if krate == ui && rel.starts_with("src/host/") {
                in_host = true;
            } else {
                problems.push(format!("{}: {found:?}", file.display()));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "the control client or token is named outside host/:\n{}",
        problems.join("\n")
    );
    assert!(
        in_host,
        "nothing under src/host/ names the client: the scan is looking in the wrong place"
    );
}

#[test]
fn the_scanner_sees_each_name() {
    for name in HOST_ONLY {
        assert_eq!(named(&format!("use x::{name};")), [name]);
    }
}

/// The one file that may name the control client: the session, through which every call goes.
const CLIENT_FILE: &str = "src/host/control/session.rs";

/// Whether `source` of the file `rel` (below the crate) names the control client outside its file.
fn names_client_elsewhere(rel: &str, source: &str) -> bool {
    rel != CLIENT_FILE && source.contains("ControlClient")
}

#[test]
fn the_control_client_is_named_only_in_the_session() {
    let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&ui.join("src"), &mut files);
    rust_files(&ui.join("tests"), &mut files);
    let mut named_in_session = false;
    let mut problems = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&ui)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel == "tests/token_isolation.rs" {
            continue;
        }
        let source = std::fs::read_to_string(&file).unwrap();
        named_in_session |= rel == CLIENT_FILE && source.contains("ControlClient");
        if names_client_elsewhere(&rel, &source) {
            problems.push(rel);
        }
    }
    assert!(
        named_in_session,
        "the session no longer names the client: the scan looks in the wrong place"
    );
    assert!(
        problems.is_empty(),
        "ControlClient is named outside {CLIENT_FILE}: {problems:?}"
    );
}

#[test]
fn a_client_in_another_host_file_is_caught() {
    assert!(names_client_elsewhere(
        "src/host/other.rs",
        "use reyin::control::ControlClient;"
    ));
    assert!(names_client_elsewhere(
        "src/host/control/hub.rs",
        "fn f(c: &mut ControlClient)"
    ));
    assert!(!names_client_elsewhere(
        CLIENT_FILE,
        "ControlClient::connect(dir)"
    ));
}
