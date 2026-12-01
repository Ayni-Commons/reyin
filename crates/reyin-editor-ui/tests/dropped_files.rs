//! A dropped file is never read.
//!
//! The path of a dropped file comes from the page, and a script in the page can replay a `drop`
//! for any path. So:
//!
//! * `dropped_path_is_only_a_dialog_hint`: nothing under `src/screens/` opens a file or names
//!   `std::fs`, the path of a dropped file is used in exactly two places (to build the hint of
//!   the open dialog: the batch data step and the flow import wizard), and `read_data` takes no
//!   path;
//! * `file_handles_are_made_only_by_the_picker_and_fakes`: a `FileHandle` is made in
//!   `src/host/pick.rs` (the answer of the native dialog) and in the fakes, a `TableHandle` in
//!   `src/host/data.rs` (after a read) and in the fakes; test code may make either.
//!
//! Both read the raw text of the sources, comments included, and stop at the first `#[cfg(test)]` of a
//! file (the test module comes last in every file of both crates).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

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

/// The code of a file before its test module.
fn code_of(source: &str) -> &str {
    source.split("#[cfg(test)]").next().unwrap_or(source)
}

fn ui() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn core() -> PathBuf {
    ui().join("../reyin-editor-core")
}

fn relative(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/")
}

/// What opens or reads a file.
const FILE_ACCESS: [&str; 9] = [
    "std::fs",
    "tokio::fs",
    "fs::read",
    "fs::File",
    "File::open",
    "File::create",
    "OpenOptions",
    "read_to_string",
    "read_to_end",
];

/// The violations in the screen sources `files` (name, text).
fn screen_violations(files: &[(String, String)]) -> Vec<String> {
    let mut found = Vec::new();
    for (name, source) in files {
        let code = code_of(source);
        for needle in FILE_ACCESS {
            if code.contains(needle) {
                found.push(format!("{name}: names `{needle}`"));
            }
        }
        for (n, line) in code.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            // The path of a dropped file: only the hint of the dialog is made from it.
            if line.contains(".path") && !line.contains("FileHint::from_dropped(") {
                found.push(format!("{name}:{}: uses a path: {}", n + 1, line.trim()));
            }
        }
    }
    found
}

#[test]
fn dropped_path_is_only_a_dialog_hint() {
    let root = ui();
    let mut files = Vec::new();
    rust_files(&root.join("src/screens"), &mut files);
    assert!(files.len() >= 8, "found {} screen sources", files.len());
    let sources: Vec<(String, String)> = files
        .iter()
        // The test modules and their helpers are not shipped code.
        .filter(|f| !f.ends_with("tests.rs"))
        .map(|f| (relative(&root, f), std::fs::read_to_string(f).unwrap()))
        .collect();
    let found = screen_violations(&sources);
    assert!(found.is_empty(), "{found:#?}");
    // The two uses of a dropped path are there: the batch controller and the flow import wizard.
    let uses: usize = sources
        .iter()
        .map(|(_, s)| code_of(s).matches("from_dropped(").count())
        .sum();
    assert_eq!(uses, 2, "uses of a dropped path in the screens");
    for name in [
        "src/screens/batch/stepper.rs",
        "src/screens/automation/import/mod.rs",
    ] {
        let source = sources.iter().find(|(n, _)| n == name).expect("the source");
        assert!(
            source.1.contains("FileHint::from_dropped(&d.path)"),
            "{name}"
        );
    }
    // The window's drop handler gives the flow route the path and the reported size only.
    let lib = std::fs::read_to_string(root.join("src/lib.rs")).unwrap();
    // `lib.rs` has test modules before its end, so the whole source is searched.
    let on_drop = lib.split("fn on_drop(").nth(1).expect("on_drop");
    let on_drop = on_drop.split("\n}\n").next().unwrap();
    assert!(
        on_drop.contains(".map(|f| (f.path(), f.size()))"),
        "{on_drop}"
    );
    for needle in FILE_ACCESS {
        assert!(!on_drop.contains(needle), "on_drop names `{needle}`");
    }
    // `read_data` takes a handle, never a path.
    let api = std::fs::read_to_string(core().join("src/screens/api.rs")).unwrap();
    let at = api.find("async fn read_data(").expect("read_data");
    let signature = &api[at..at + api[at..].find(';').unwrap()];
    assert!(
        signature.contains("FileHandle")
            && !signature.contains("Path")
            && !signature.contains("&str"),
        "{signature}"
    );
    // And the hint the dialog gets is the one place the host sees a dropped path: it opens nothing.
    let pick = std::fs::read_to_string(root.join("src/host/pick.rs")).unwrap();
    let pick_code = code_of(&pick);
    let native = pick_code
        .split("pub struct NativeFilePicker")
        .nth(1)
        .expect("native picker");
    let native = native.split("pub struct NoDialog").next().unwrap();
    assert!(native.contains("set_directory") && native.contains("set_file_name"));
    assert!(
        !native.contains("fs::") && !native.contains("File::"),
        "{native}"
    );
}

#[test]
fn the_scan_catches_a_planted_read_of_a_dropped_path() {
    let plant = |code: &str| screen_violations(&[("src/screens/x.rs".to_owned(), code.to_owned())]);
    assert!(plant("fn a() { let t = std::fs::read_to_string(&d.path); }").len() >= 2);
    assert!(!plant("fn a() { let f = File::open(p); }").is_empty());
    assert!(!plant("fn a() { read(&file.path) }").is_empty());
    assert!(plant("fn a() { FileHint::from_dropped(&d.path) }").is_empty());
    // Anything after the test module is not shipped code.
    assert!(
        plant("fn a() {}\n#[cfg(test)]\nmod t { fn b() { std::fs::read(\"x\"); } }").is_empty()
    );
}

/// The files outside `allowed` that make a handle with `needle`, in their code before the tests.
fn makers(root: &Path, needle: &str, allowed: &[&str]) -> Vec<String> {
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    files
        .iter()
        .filter_map(|f| {
            let name = relative(root, f);
            // A whole file of tests (`mod tests;`, `*_tests.rs`) is test code.
            if name.ends_with("/tests.rs") || name.ends_with("_tests.rs") {
                return None;
            }
            let source = std::fs::read_to_string(f).unwrap();
            // `PackFileHandle` (a pack file under review) is its own handle type: its
            // makers are listed in `operation_sites.rs`.
            let code = code_of(&source).replace("PackFileHandle::issue(", "");
            (code.contains(needle) && !allowed.contains(&name.as_str())).then_some(name)
        })
        .collect()
}

#[test]
fn file_handles_are_made_only_by_the_picker_and_fakes() {
    // The editor UI: the picker makes file handles, the data store makes table handles.
    let ui = ui();
    assert_eq!(
        makers(&ui, "FileHandle::issue(", &["src/host/pick.rs"]),
        Vec::<String>::new()
    );
    assert_eq!(
        makers(&ui, "TableHandle::issue(", &["src/host/data.rs"]),
        Vec::<String>::new()
    );
    // The view-model crate: the definitions and the fakes.
    let core = core();
    // The import area's fake answers the flow-file dialog with a handle.
    let allowed = [
        "src/screens/api.rs",
        "src/screens/fakes.rs",
        "src/screens/automation/import.rs",
        // The walk of the hostile fakes calls them with a handle (test code only).
        "src/screens/fake_walk_tests.rs",
    ];
    assert_eq!(
        makers(&core, "FileHandle::issue(", &allowed),
        Vec::<String>::new()
    );
    assert_eq!(
        makers(&core, "TableHandle::issue(", &allowed),
        Vec::<String>::new()
    );
    // The makers are really there (the scan looks at the right files).
    let pick = std::fs::read_to_string(ui.join("src/host/pick.rs")).unwrap();
    assert!(code_of(&pick).contains("FileHandle::issue("));
    let data = std::fs::read_to_string(ui.join("src/host/data.rs")).unwrap();
    assert!(code_of(&data).contains("TableHandle::issue("));
}
