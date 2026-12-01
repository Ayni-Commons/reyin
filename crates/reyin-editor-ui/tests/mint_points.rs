//! `mint_points::one_site_for_confirmation_and_person_start` (BAT-78): the calls and
//! types that turn a person's confirmation into authority appear in exactly one file,
//! `src/host/origin.rs` (the one mint point), and an answer of a native dialog is made in exactly one
//! other, `src/host/confirm.rs`. Page script can fire any click handler, so nothing else in either UI
//! crate may name the person-start or confirmation types and constructors, under any alias.
//!
//! The scan reads the raw text of **every file** (whatever its extension) under `src`, `tests`,
//! `examples` and `benches` of both crates, and `build.rs`, comments included. It bans the type and
//! constructor *names*, not only call sites: an alias still has to name the type, and a
//! `use ... as ...` is a line that contains it. It also bans `include!` in any spelling (`include !(`,
//! `include!{`) and a `path =` argument in any attribute (`#[path = ..]`, `#[cfg_attr(.., path = ..)]`),
//! matched on whitespace-free text, so code cannot be pulled in from a file the scan would not read.
//! This file is the one exempt file.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

/// Names that make or accept authority. Only `src/host/origin.rs` may hold them. `LocalUser` also
/// covers `LocalUserStart` and `LocalUserProof`.
const MINT_NAMES: [&str; 10] = [
    "LocalUser",
    "UserConfirmation",
    "reyin_local_origin",
    "reyin_core",
    "cli_start",
    "from_start",
    "editor_start",
    "from_person_action",
    "local_user(",
    // The typed plan origin: made from a person-start in one function of the mint point.
    "typed_plan_origin",
];
/// The type of a native answer: it may be named only by the mint point and the dialog file.
const ANSWER_NAME: &str = "NativeAnswer";

const ORIGIN: &str = "src/host/origin.rs";
const CONFIRM: &str = "src/host/confirm.rs";
const EXEMPT: &str = "tests/mint_points.rs";

fn all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == "target" || name.to_string_lossy().starts_with('.') {
            continue;
        }
        if path.is_dir() {
            all_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// The source with all whitespace removed, so `include !(x)` and `path = "x"` have one shape.
fn compact(source: &str) -> String {
    source.split_whitespace().collect()
}

/// Whether `flat` (whitespace-free) pulls code in from another file: `include!` in any spelling, or
/// a `path` argument (`#[path=`, `cfg_attr(..,path=`): the character before `path=` is `[`, `(` or `,`.
fn pulls_code_in(flat: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    if flat.contains("include!") {
        found.push("include!");
    }
    let at_argument = flat
        .match_indices("path=")
        .any(|(at, _)| flat[..at].ends_with(['[', '(', ',']));
    if at_argument {
        found.push("path =");
    }
    found
}

/// What is wrong with the file `rel` (relative to its crate) holding `source`.
fn violations(rel: &str, source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let flat = compact(source);
    if rel != ORIGIN {
        for name in MINT_NAMES {
            if source.contains(name) || flat.contains(name) {
                found.push(format!("names {name}"));
            }
        }
    }
    if rel != ORIGIN && rel != CONFIRM && flat.contains(ANSWER_NAME) {
        found.push(format!("names {ANSWER_NAME}"));
    }
    for what in pulls_code_in(&flat) {
        found.push(format!("uses {what}"));
    }
    found
}

fn crates() -> [PathBuf; 2] {
    let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    [ui.clone(), ui.join("../reyin-editor-core")]
}

/// The files a crate's scan reads: everything under its source directories, and `build.rs`.
fn scanned_files(krate: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in ["src", "tests", "examples", "benches"] {
        all_files(&krate.join(dir), &mut files);
    }
    let build = krate.join("build.rs");
    if build.exists() {
        files.push(build);
    }
    files
}

#[test]
fn one_site_for_confirmation_and_person_start() {
    let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut problems = Vec::new();
    let mut scanned = 0;
    let mut not_rust = 0;
    for krate in crates() {
        for file in scanned_files(&krate) {
            let rel = file
                .strip_prefix(&krate)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let is_ui = krate == ui;
            if is_ui && rel == EXEMPT {
                continue;
            }
            // A file that is not text cannot hold code.
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            // Only the UI crate has a mint point; in the core crate every file is "elsewhere".
            let rel_for_rules = if is_ui {
                rel.clone()
            } else {
                format!("core/{rel}")
            };
            let found = violations(&rel_for_rules, &text);
            problems.extend(
                found
                    .into_iter()
                    .map(|f| format!("{}: {f}", file.display())),
            );
            scanned += 1;
            if !rel.ends_with(".rs") {
                not_rust += 1;
            }
        }
    }
    assert!(scanned > 80, "the scan found only {scanned} files");
    assert!(
        not_rust > 5,
        "the scan reads files of every extension ({not_rust} found)"
    );
    assert!(
        problems.is_empty(),
        "authority is built, or code is pulled in, outside the mint point:\n{}",
        problems.join("\n")
    );
    // Not vacuous: the mint point and the dialog file really hold what they are allowed to.
    let origin = std::fs::read_to_string(ui.join(ORIGIN)).unwrap();
    for name in [
        "LocalUserStart",
        "editor_start",
        "from_start",
        "from_person_action",
    ] {
        assert!(
            origin.contains(name),
            "{name} is not in {ORIGIN}: the scan looks in the wrong place"
        );
    }
    // The typed plan origin is asked for in exactly two functions of the production code of the
    // mint point: the typed start (it also needs the native answer and the built-in key backup
    // set) and the preview origin of the entry form's plan (no authority; its one caller is the
    // host's plan call, scan `start_pack_typed_has_one_caller_and_the_typed_origin_two_sites`).
    let production = origin.split("#[cfg(test)]").next().unwrap();
    assert_eq!(
        production.matches(".typed_plan_origin()").count(),
        2,
        "the typed origin is made in exactly two places of {ORIGIN}"
    );
    for owner in [
        "pub fn start_pack_typed<",
        "pub(super) fn preview_entry_origin(",
    ] {
        let at = production.find(owner).expect("owner function");
        let body = &production[at..];
        let end = body.find("\n}\n").expect("end of the function");
        assert!(
            body[..end].contains(".typed_plan_origin()"),
            "{owner} no longer asks for the typed origin"
        );
    }
    let confirm = std::fs::read_to_string(ui.join(CONFIRM)).unwrap();
    assert!(
        confirm.contains("NativeAnswer {"),
        "{CONFIRM} no longer makes an answer"
    );
}

#[test]
fn the_scan_catches_a_planted_aliased_mint() {
    // A probe: aliased imports and different constructors.
    let aliased = "use reyin_core::LocalUserStart as Start;\n\
        use reyin_local_origin::LocalUserProof as Proof;\n\
        fn f() { LocalUser::from_start(Start::new(Proof::cli_start())); }";
    let found = violations("src/screens/zz_probe.rs", aliased);
    for name in [
        "LocalUser",
        "reyin_core",
        "reyin_local_origin",
        "cli_start",
        "from_start",
    ] {
        assert!(
            found.iter().any(|f| f.contains(name)),
            "{name} missed in {found:?}"
        );
    }
    // The typed origin may not be made by a screen, whatever the receiver is called.
    assert!(!violations("src/screens/x.rs", "let o = u.typed_plan_origin();").is_empty());
    assert!(!violations("tests/x.rs", "user . typed_plan_origin ()").is_empty());
    assert!(violations(ORIGIN, "user.typed_plan_origin()").is_empty());
    // An aliased confirmation, a forged answer and code pulled in from elsewhere.
    assert!(
        !violations(
            "src/screens/x.rs",
            "use reyin::control::UserConfirmation as U;"
        )
        .is_empty()
    );
    assert!(!violations("src/screens/x.rs", "let a = NativeAnswer { kind };").is_empty());
    assert!(!violations("src/host/control.rs", "let a = NativeAnswer { kind };").is_empty());
    assert!(!violations("src/screens/x.rs", "include!(\"../../other/mint.rs\");").is_empty());
    assert!(!violations("src/screens/x.rs", "#[path = \"../x.rs\"] mod x;").is_empty());
    // The three probes of the verification: a path inside cfg_attr, the brace form and a space
    // before the bang, each pulling in a file the scan would not read as Rust.
    for probe in [
        "#[cfg_attr(not(any()), path = \"zz_payload.txt\")] mod payload;",
        "include!{\"zz_inc2.txt\"}",
        "include !(\"zz_inc3.txt\");",
        "#[ path\n = \"x.txt\" ] mod x;",
    ] {
        assert!(
            !violations("src/screens/x.rs", probe).is_empty(),
            "{probe} not caught"
        );
    }
    // Ordinary text is not mistaken for them.
    assert!(
        violations(
            "src/screens/x.rs",
            "let path = dir.join(\"a\"); println!(\"{p}\", p = path);"
        )
        .is_empty()
    );
    assert!(violations("src/screens/x.rs", "include_str!(\"x.css\")").is_empty());
    // The two allowed files stay allowed for what they own, and nothing else is.
    assert!(
        violations(
            ORIGIN,
            "LocalUserStart::new(LocalUserProof::editor_start()); NativeAnswer"
        )
        .is_empty()
    );
    assert!(violations(CONFIRM, "NativeAnswer { kind }").is_empty());
    assert!(!violations(CONFIRM, "LocalUserStart").is_empty());
    assert!(violations("src/screens/state.rs", "fn open_batch_screen() {}").is_empty());
}
