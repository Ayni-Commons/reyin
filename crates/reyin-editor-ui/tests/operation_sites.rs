//! `operation_is_made_only_by_the_control_adapters` and `import_handles_are_made_only_by_the_host_and_fakes`
//! (risk BA-23).
//!
//! An [`Operation`](reyin_editor_ui::host::confirm::Operation) says what a native dialog is about
//! (kind, target, revision, digest) and is built **only from what the host itself read from the
//! daemon**: its constructors are crate-private, and this scan keeps them out of every screen and
//! component, so the page-facing code cannot name a run, a flow or a hash of a confirmed call. In the
//! same way the opaque ids of a review and of a flow held for review (`ReviewHandle`, `ImportId`) are
//! issued by the host's tables and by the fakes of the core crate, and by nothing else.
//!
//! The scan reads the raw text of every file under `src` of both crates, comments included.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

/// What a file may build: `Any` (the dialog file, the mint point and test files: they build every
/// kind to try the gate), or an exact list of kinds. A production file is allowed the kinds of its
/// own confirmation only: `start.rs` the start window of the plan it holds, `run.rs` the windows of
/// a batch's resolve and release, each control adapter the kinds of its own methods. A file that
/// builds another kind, or takes the kind from a variable, is a violation.
enum Allowed {
    Any,
    Kinds(&'static [&'static str]),
}

/// The table `(file, allowed kinds)` of the production files that build operations.
const PRODUCTION_SITES: &[(&str, &[&str])] = &[
    ("src/host/start.rs", &["StartBatch"]),
    ("src/host/run.rs", &["ResolveBatch", "ReleaseBatch"]),
    (
        "src/host/pack.rs",
        &["StartPack", "QueuePack", "ResumePack", "SecretTransport"],
    ),
    ("src/host/queue.rs", &["PrintQueue", "ContinueQueueGroup"]),
    ("src/host/control/answers.rs", &["ConfirmRun", "ResolveRun"]),
    (
        "src/host/control/hub.rs",
        &["ResumeAutomation", "ReleaseConnection"],
    ),
    ("src/host/control/import.rs", &["ApproveImport"]),
    // The pack library: the window of an import and the window of a delete, built from
    // the pack the host holds, never from the page.
    (
        "src/host/pack_library.rs",
        &["ImportPack", "DeletePack", "RestorePack"],
    ),
];

/// Whether `parent` declares `mod <stem>;` under `#[cfg(test)]`. Attributes may sit between the
/// gate and the declaration (an `#[allow(...)]` on the module), so this reads lines instead of
/// one exact string.
fn declares_test_module(parent: &str, stem: &str) -> bool {
    let declaration = format!("mod {stem};");
    let mut after_cfg = false;
    for line in parent.lines() {
        let trimmed = line.trim();
        if after_cfg {
            if trimmed.starts_with("#[") {
                continue;
            }
            if trimmed == declaration {
                return true;
            }
            after_cfg = false;
        }
        if trimmed == "#[cfg(test)]" {
            after_cfg = true;
        }
    }
    false
}

/// Whether `rel` is a module that only exists under `#[cfg(test)]`: its top module under
/// `src/host/` (or, inside `control/`, its module there) is declared as `#[cfg(test)] mod <name>;`
/// by its parent. A production file that is merely named `*_tests.rs` is not one.
fn is_cfg_test_module(rel: &str) -> bool {
    let Some(inside) = rel.strip_prefix("src/host/") else {
        return false;
    };
    let host = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/host");
    let declared = |parent: &str, stem: &str| {
        std::fs::read_to_string(host.join(parent))
            .is_ok_and(|text| declares_test_module(&text, stem))
    };
    let mut parts = inside.split('/');
    let first = parts.next().unwrap_or("").trim_end_matches(".rs");
    if declared("mod.rs", first) {
        return true;
    }
    if first == "control" {
        let second = parts.next().unwrap_or("").trim_end_matches(".rs");
        return declared("control.rs", second);
    }
    false
}

/// The production part of a source file: everything before its **final** inline
/// `#[cfg(test)]` module.
///
/// The inline module is normally the last item of a file, but it can sit mid-file
/// (`src/lib.rs` declares `mod inspector_tests;` between production modules). Cutting at every
/// `#[cfg(test)] mod` would hide any mint or release after it, so a cut happens only when the
/// module is the last item: its body is brace-matched and only whitespace and comments may
/// follow. Attributes may sit between the gate and `mod` (an `#[allow(...)]` on the test
/// module). A `#[cfg(test)]` on anything else (a helper `fn`, a `thread_local!`) is production
/// code behind a test gate and never cuts.
fn production_text(text: &str) -> &str {
    let mut cut = None;
    let mut offset = 0;
    let mut after_cfg = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if after_cfg {
            if trimmed.starts_with("#[") {
                offset += line.len();
                continue;
            }
            if trimmed.starts_with("mod ") {
                if let Some(end) = module_end(text, offset)
                    && only_comments_and_space(&text[end..])
                {
                    return &text[..cut.unwrap_or(offset)];
                }
                after_cfg = false;
                cut = None;
                offset += line.len();
                continue;
            }
            after_cfg = false;
            cut = None;
        }
        if trimmed == "#[cfg(test)]" {
            cut = Some(offset);
            after_cfg = true;
        }
        offset += line.len();
    }
    text
}

/// The byte just after the module item that starts at the line beginning `at` (`mod x;` or
/// `mod x { ... }`). Strings, characters and comments are skipped while brace-matching, so a
/// `}` in a test string does not end the module early.
fn module_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = at;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => return block_end(bytes, i),
            b';' => return Some(i + 1),
            b'/' if bytes.get(i + 1) == Some(&b'/') => i = skip_line(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = skip_block_comment(bytes, i)?,
            b'"' => i = skip_string(bytes, i),
            b'\'' => i = skip_char_or_lifetime(bytes, i),
            b'r' if raw_string_starts(bytes, i) => i = skip_raw_string(bytes, i),
            _ => i += 1,
        }
    }
    None
}

/// The byte just after the balanced `{ ... }` block that opens at `open`.
fn block_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = depth.checked_sub(1)?;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => i = skip_line(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = skip_block_comment(bytes, i)?,
            b'"' => i = skip_string(bytes, i),
            b'\'' => i = skip_char_or_lifetime(bytes, i),
            b'r' if raw_string_starts(bytes, i) => i = skip_raw_string(bytes, i),
            _ => i += 1,
        }
    }
    None
}

fn skip_line(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth = depth.checked_sub(1)?;
            i += 2;
            if depth == 0 {
                return Some(i);
            }
        } else {
            i += 1;
        }
    }
    None
}

fn skip_string(bytes: &[u8], mut i: usize) -> usize {
    i += 1; // the opening quote
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn raw_string_starts(bytes: &[u8], i: usize) -> bool {
    if bytes.get(i) != Some(&b'r') {
        return false;
    }
    let mut j = i + 1;
    while bytes.get(j) == Some(&b'#') {
        j += 1;
    }
    bytes.get(j) == Some(&b'"')
}

fn skip_raw_string(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    let mut hashes = 0usize;
    while bytes.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    j += 1; // the opening quote
    while j < bytes.len() {
        if bytes[j] == b'"' {
            let mut k = j + 1;
            let mut seen = 0usize;
            while seen < hashes && bytes.get(k) == Some(&b'#') {
                seen += 1;
                k += 1;
            }
            if seen == hashes {
                return k;
            }
        }
        j += 1;
    }
    bytes.len()
}

/// Skip a character literal (`'a'`, `'\\n'`, `'\\''`) but not a lifetime (`'a`, `'_`) or a
/// loop label, so a brace after a lifetime is still code.
fn skip_char_or_lifetime(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    if bytes.get(j) == Some(&b'\\') {
        j += 2;
    } else {
        j += 1;
    }
    if bytes.get(j) == Some(&b'\'') {
        j + 1
    } else {
        i + 1
    }
}

/// Whether only whitespace and line/block comments remain.
fn only_comments_and_space(mut rest: &str) -> bool {
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return true;
        }
        if let Some(after) = rest.strip_prefix("//") {
            rest = after.split_once('\n').map_or("", |(_, tail)| tail);
            continue;
        }
        if let Some(after) = rest.strip_prefix("/*") {
            let bytes = after.as_bytes();
            let mut depth = 1usize;
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if depth != 0 {
                return false;
            }
            rest = &after[i..];
            continue;
        }
        return false;
    }
}

/// Where a `ConfirmationToken` may be minted: one point per build target, with how many tokens
/// that file mints. The desktop's `src/host/origin.rs` mints from the answer a native window
/// gave; the web's `src/print/web_queue.rs` mints from the revision the browser's own confirm was
/// shown. A new owner must be named here with its own count, never covered by a loose allowance.
const MINT_POINTS: &[(&str, usize)] = &[("src/host/origin.rs", 1), ("src/print/web_queue.rs", 1)];

/// Where a release may be **called**, with the exact call form each file uses:
///
/// - `src/host/origin.rs` spends the desktop's token through the host adapter;
/// - `src/print/web_queue.rs` spends the web's token on the two contract methods;
/// - `core/src/queue.rs` is the owner's trait implementation: it forwards the contract method to
///   the owner's own method, which is the release's definition, not a call site.
///
/// Every other file must call no release and name none of these forms. The table is explicit so a
/// unit-test-only file cannot be added to a loose list and hide a real release.
const RELEASE_SITES: &[(&str, &[&str])] = &[
    (
        "src/host/origin.rs",
        &[".queue_print_all_confirmed(", ".queue_continue_group("],
    ),
    (
        "src/print/web_queue.rs",
        &[".print_all(", ".continue_group("],
    ),
    ("core/src/queue.rs", &["::print_all(", "::continue_group("]),
];

fn may_build_operations(rel: &str) -> Option<Allowed> {
    if let Some((_, kinds)) = PRODUCTION_SITES.iter().find(|(file, _)| *file == rel) {
        return Some(Allowed::Kinds(kinds));
    }
    let is_test_file = is_cfg_test_module(rel);
    if rel == "src/host/confirm.rs" || rel == "src/host/origin.rs" || is_test_file {
        return Some(Allowed::Any);
    }
    // Other files of the control adapters (they build nothing today): any of the control kinds is
    // not allowed without a table row.
    None
}

/// The files that may issue a review handle or an import id: the host's import adapter and its
/// tests, the UI test of the wizard (it asserts on the call log of the fake), and in the core crate
/// the import area with its fake.
fn may_issue_handles(rel: &str) -> bool {
    matches!(
        rel,
        "src/host/control/import.rs"
            | "src/host/control/import_tests.rs"
            | "src/screens/automation/import/tests.rs"
            | "core/src/screens/automation/import.rs"
            | "core/src/screens/automation/import_model.rs"
    )
}

/// The files that may issue a [`PackFileHandle`] or a [`PackReviewHandle`]: the host's library file
/// and its tests, and in the core crate the library area with its fake and tests.
fn may_issue_pack_handles(rel: &str) -> bool {
    matches!(
        rel,
        "src/host/pack_library.rs"
            | "src/host/pack_library_tests.rs"
            // Test files that build a review or a file to draw it.
            | "src/screens/acceptance_tests.rs"
            | "src/screens/pack/tests.rs"
            | "core/src/screens/pack/import.rs"
            | "core/src/screens/pack/fakes_library.rs"
            | "core/src/screens/fake_walk_tests.rs"
    )
}

fn all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            all_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn sources() -> Vec<(String, String)> {
    let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    for (krate, prefix) in [(ui.clone(), ""), (ui.join("../reyin-editor-core"), "core/")] {
        let mut files = Vec::new();
        all_files(&krate.join("src"), &mut files);
        for file in files {
            let rel = file
                .strip_prefix(&krate)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if let Ok(text) = std::fs::read_to_string(&file) {
                found.push((format!("{prefix}{rel}"), text));
            }
        }
    }
    found
}

/// What is wrong with the file `rel` holding `text`.
fn violations(rel: &str, text: &str) -> Vec<String> {
    let flat: String = text.split_whitespace().collect();
    let mut found = Vec::new();
    let allowed = may_build_operations(rel);
    if !matches!(allowed, Some(Allowed::Any)) {
        for name in [
            "Operation::new(",
            "Operation::target_only(",
            "Operation{kind",
        ] {
            for (at, _) in flat.match_indices(name) {
                let after = &flat[at + name.len()..];
                let kind: String = after
                    .strip_prefix("ConfirmKind::")
                    .map(|r| {
                        r.chars()
                            .take_while(|c| c.is_alphanumeric() || *c == '_')
                            .collect()
                    })
                    .unwrap_or_default();
                match &allowed {
                    Some(Allowed::Kinds(kinds)) if kinds.contains(&kind.as_str()) => {}
                    Some(Allowed::Kinds(_)) if !kind.is_empty() => {
                        found.push(format!("builds an operation of another kind ({kind})"));
                    }
                    _ => found.push(format!("builds an operation ({name})")),
                }
            }
        }
    }
    // The handles of a pack file under review are their own kind: made by the host's
    // library file, by the fakes of the core crate and by tests, and nothing else.
    let without_pack = flat
        .replace("PackReviewHandle::issue(", "")
        .replace("PackFileHandle::issue(", "");
    if !may_issue_handles(rel) {
        for name in ["ReviewHandle::issue(", "ImportId::issue("] {
            if without_pack.contains(name) {
                found.push(format!("issues {name}"));
            }
        }
    }
    if !may_issue_pack_handles(rel) {
        for name in ["PackReviewHandle::issue(", "PackFileHandle::issue("] {
            if flat.contains(name) {
                found.push(format!("issues {name}"));
            }
        }
    }
    found
}

#[test]
fn operation_is_made_only_by_the_control_adapters() {
    let all = sources();
    assert!(all.len() > 80, "the scan found only {} files", all.len());
    let problems: Vec<String> = all
        .iter()
        .flat_map(|(rel, text)| {
            violations(rel, text)
                .into_iter()
                .filter(|v| v.starts_with("builds"))
                .map(move |v| format!("{rel}: {v}"))
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    // Not vacuous: the adapters do build operations, and the scan notices a planted use.
    let answers = all
        .iter()
        .find(|(rel, _)| rel == "src/host/control/answers.rs")
        .unwrap();
    assert!(answers.1.contains("Operation::new("));
    assert!(
        !violations(
            "src/screens/automation/zz_probe.rs",
            "let _ = Operation::new(k, t, 1, h);"
        )
        .is_empty()
    );
    assert!(
        !violations(
            "src/screens/automation/zz_probe.rs",
            "let _ = Operation :: target_only (k, t);"
        )
        .is_empty()
    );
    // A file only named like a test does not get the test allowance: it must be declared under
    // `#[cfg(test)]` by its parent.
    assert!(
        !violations(
            "src/host/zz_probe_tests.rs",
            "Operation::new(ConfirmKind::ReleaseBatch, t, 1, h)"
        )
        .is_empty()
    );
    assert!(is_cfg_test_module("src/host/gate_tests.rs"));
    assert!(is_cfg_test_module("src/host/control/answers_tests.rs"));
    assert!(is_cfg_test_module("src/host/preview_tests/run_tests.rs"));
    assert!(!is_cfg_test_module("src/host/start.rs"));
    // The kind is checked, not only the file: `start.rs` building a release fails.
    assert!(
        !violations(
            "src/host/start.rs",
            "Operation::new(ConfirmKind::ReleaseBatch, t, 1, h)"
        )
        .is_empty()
    );
    assert!(
        violations(
            "src/host/start.rs",
            "Operation::new(\n ConfirmKind::StartBatch, t, 1, h)"
        )
        .is_empty()
    );
    // A kind taken from a variable is not a table row.
    assert!(!violations("src/host/run.rs", "Operation::new(kind, t, 1, h)").is_empty());
    // Every production file of the table does build operations (a moved file fails here).
    for (file, _) in PRODUCTION_SITES {
        let text = all.iter().find(|(rel, _)| rel == file);
        assert!(
            text.is_some_and(|(_, t)| t.contains("Operation::")),
            "{file} no longer builds operations: update PRODUCTION_SITES"
        );
    }
}

#[test]
fn import_handles_are_made_only_by_the_host_and_fakes() {
    let all = sources();
    let problems: Vec<String> = all
        .iter()
        .flat_map(|(rel, text)| {
            violations(rel, text)
                .into_iter()
                .filter(|v| v.starts_with("issues"))
                .map(move |v| format!("{rel}: {v}"))
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let import = all
        .iter()
        .find(|(rel, _)| rel == "src/host/control/import.rs")
        .unwrap();
    assert!(import.1.contains("ReviewHandle::issue(") && import.1.contains("ImportId::issue("));
    assert!(
        !violations(
            "src/screens/automation/zz_probe.rs",
            "ReviewHandle::issue(1)"
        )
        .is_empty()
    );
    // The pack handles: a screen cannot make one, and making one is not mistaken for
    // an import handle.
    assert!(
        !violations(
            "src/screens/pack/zz_probe.rs",
            "let h = PackReviewHandle::issue(1);"
        )
        .is_empty()
    );
    assert!(!violations("src/screens/pack/zz_probe.rs", "PackFileHandle::issue(1)").is_empty());
    assert!(violations("src/host/pack_library.rs", "PackFileHandle::issue(1)").is_empty());
}

/// The two calls of the queue that send labels are made at the contract's two mint points and
/// nowhere else: `host/origin.rs` behind a native answer (P3b) and
/// `print/web_queue.rs` behind the browser's own confirm (P4), each through the contract's
/// confirmation token. The screens call the trait of the same name, which is the page-facing ask,
/// and the tests of the host call it through the adapter. The owner's own trait implementation
/// forwards to its methods and is the only other place the release names appear.
#[test]
fn queue_releases_are_made_only_in_origin_with_the_token() {
    let all = sources();
    let mut seen = 0;
    for (rel, text) in &all {
        if rel.starts_with("src/host/") && is_cfg_test_module(rel) {
            continue;
        }
        let code = production_text(text);
        // The old sticky calls on the engine's facade live in `src/host/`; the screens' own
        // `QueueApi::queue_print_all` is the page-facing ask, not that call.
        if rel.starts_with("src/host/") {
            for old in [
                ".queue_print_all(",
                ".queue_resume_group(",
                ".queue_release_confirmed(",
                ".queue_resume_group_confirmed(",
            ] {
                assert_eq!(code.matches(old).count(), 0, "{rel} calls the old {old}");
            }
        }
        if rel.starts_with("src/host/") {
            for name in [".queue_print_all_confirmed(", ".queue_continue_group("] {
                let uses = code.matches(name).count();
                if rel == "src/host/origin.rs" {
                    seen += uses;
                } else {
                    assert_eq!(uses, 0, "{rel} calls {name}");
                }
            }
        }
        // Exactly one mint point per build target, named in `MINT_POINTS` with its count. The
        // owner never mints: a release is armed only by a token the person's own answer
        // produced, from the revision they were shown (Q1, Q15).
        match MINT_POINTS.iter().find(|(file, _)| file == rel) {
            Some((file, count)) => assert_eq!(
                code.matches("ConfirmationToken::new(").count(),
                *count,
                "{file} mints the queue token"
            ),
            None => assert_eq!(
                code.matches("ConfirmationToken::new(").count(),
                0,
                "{rel} mints the queue token"
            ),
        }
        // A release is called only at a named site, in the exact form that site uses.
        let mut named_site = false;
        for (file, needles) in RELEASE_SITES {
            if file == rel {
                named_site = true;
                for needle in *needles {
                    assert_eq!(
                        code.matches(needle).count(),
                        1,
                        "{rel} calls {needle} exactly once"
                    );
                }
            }
        }
        if named_site {
            continue;
        }
        for needle in [
            ".print_all(",
            ".continue_group(",
            "::print_all(",
            "::continue_group(",
        ] {
            assert_eq!(
                code.matches(needle).count(),
                0,
                "{rel} names the release {needle}"
            );
        }
    }
    assert_eq!(seen, 2, "origin.rs mints and spends both tokens once");
    // Every named site is a real file with the call form the table claims, and every mint point
    // is one of the release sites (a mint that spends nothing is a token handed to no one).
    for (file, needles) in RELEASE_SITES {
        let Some((_, code)) = all.iter().find(|(rel, _)| rel == file) else {
            panic!("{file} is named in RELEASE_SITES but does not exist");
        };
        let code = production_text(code);
        for needle in *needles {
            assert!(
                code.contains(needle),
                "{file} is listed for {needle} but production code does not call it"
            );
        }
        if MINT_POINTS.iter().any(|(mint, _)| mint == file) {
            continue;
        }
        assert!(
            !code.contains("ConfirmationToken::new("),
            "{file} calls a release but cannot mint the token it spends"
        );
    }
}

#[test]
fn an_unknown_queue_scope_is_refused_not_widened() {
    let all = sources();
    let origin = production_text(
        &all.iter()
            .find(|(rel, _)| rel == "src/host/origin.rs")
            .expect("the mint point")
            .1,
    );
    assert!(
        origin.contains("_ => Err(ReleaseError::UnknownScope)"),
        "contract_scope must refuse an unknown scope"
    );
    assert!(
        origin.contains("_ => Err(UnknownScope)"),
        "queue_scope_target must refuse an unknown scope"
    );
    assert!(!origin.contains("_ => reyin_model::queue::PrintScope::All"));
    assert!(!origin.contains("_ => \"all\""));
}

#[test]
fn the_test_module_cut_sees_through_an_allow_attribute() {
    // The engine's queue module is `#[cfg(test)]` + `#[allow(...)]` + `mod tests`: the cut must
    // still stop before the tests, or their tokens would look like production releases.
    let engine = "\
fn mint() -> ConfirmationToken { ConfirmationToken::new(rev) }

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    fn test_mints() { ConfirmationToken::new(QueueRevision(0)); }
}
";
    let code = production_text(engine);
    assert!(code.contains("ConfirmationToken::new(rev)"));
    assert!(!code.contains("test_mints"), "the test module was not cut");
    // A `#[cfg(test)]` on a helper is production code behind a gate: it must not cut the file.
    let helper = "\
#[cfg(test)]
thread_local! { static X: u8 = 0; }

#[cfg(test)]
fn helper() -> bool { true }

fn production() {}
";
    assert_eq!(production_text(helper), helper);
    // A parent declares a test module with an attribute between the gate and `mod`.
    assert!(declares_test_module(
        "#[cfg(test)]\n#[allow(clippy::unwrap_used)]\nmod queue_tests;\n",
        "queue_tests"
    ));
    assert!(!declares_test_module(
        "#[cfg(test)]\nmod queue_tests;\n",
        "other_tests"
    ));
    // A test module in the middle of a file must not hide production after it: the old cut
    // stopped at `src/lib.rs`'s `#[cfg(test)] mod inspector_tests;` and would miss a release
    // below it. The scan sees the release now.
    let middle = "\
#[cfg(test)]
mod inspector_tests;

fn production_calls() { queue.print_all(scope, token); }
";
    let code = production_text(middle);
    assert!(
        code.contains(".print_all("),
        "a mid-file test-module declaration hid production after it"
    );
    // The same for an inline module: a `}` inside a test string does not end it early, and the
    // release after it is still seen.
    let inline_middle = "\
#[cfg(test)]
mod tests { fn hidden() { let _ = \"}\"; } }

fn later() { queue.continue_group(&printer, token); }
";
    assert!(
        production_text(inline_middle).contains(".continue_group("),
        "a mid-file inline test module hid production after it"
    );
    // A final module may have comments after it and is still cut.
    let final_with_tail = "\
fn production() {}

#[cfg(test)]
mod tests { fn hidden() {} }

// trailing note, even one about #[cfg(test)] mod tests
";
    let code = production_text(final_with_tail);
    assert!(code.contains("fn production()"));
    assert!(
        !code.contains("hidden"),
        "a final test module with comments was not cut"
    );
}
