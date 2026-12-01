//! `unconfirmed_calls::unconfirmed_mutations_are_exactly_the_documented_list` (BA-23): every
//! control call that changes state without a person's native confirmation is listed in
//! `host::control::UNCONFIRMED_MUTATIONS`, and the list holds nothing else.
//!
//! The scan reads the production code of **every** file under `src/host/` (recursively) and finds
//! every `.mutate("name"` and `.mutate_confirmed("name"` call:
//!
//! * a `.mutate(` call outside `control/session.rs` must name its method with a string literal,
//!   and the name must be in the list, and the list entry must be a mutating method of the facade's
//!   table that needs no confirmation (so it is not one of the five);
//! * a `.mutate_confirmed(` call must name one of the five methods that need a person (taken from
//!   the facade's table, `confirm: true`);
//! * the control client is named only in `control/session.rs` (`token_isolation` checks it too);
//! * every list entry is used by some call.
//!
//! Page script can fire the handler of an unconfirmed call (it needs no native dialog), which is
//! the residual of risk BA-23; the list is what each package's pull request quotes. The scan cuts a
//! file only at its test module (`#[cfg(test)]` followed by `mod`), so a test-only helper above
//! production code hides nothing.

#![cfg(feature = "native-api")]
#![allow(clippy::unwrap_used)]

mod common;

use reyin::control::METHODS;
use reyin_editor_core::screens::queue::{CONFIRMED_QUEUE_CALLS, UNCONFIRMED_QUEUE_CALLS};
use reyin_editor_ui::host::control::{ASKED_MUTATIONS, UNCONFIRMED_MUTATIONS};
use reyin_editor_ui::host::run::{ASKED_BATCH_CALLS, UNCONFIRMED_BATCH_CALLS};
use std::path::Path;

const SESSION: &str = "host/control/session.rs";

/// The control client's type name, spelled in two pieces so that this file does not name it
/// (`token_isolation` reads every file of the crate for the name).
fn client_name() -> String {
    ["Control", "Client"].concat()
}

/// One call found in a source.
#[derive(Debug, PartialEq, Eq)]
struct Call {
    /// `mutate` or `mutate_confirmed`.
    kind: &'static str,
    /// The method name, when the first argument is a string literal.
    name: Option<String>,
}

/// The string literal that is the `index`th argument (0-based) of the call whose arguments start
/// at `rest` (just after the opening parenthesis), if it is a literal.
fn literal_argument(rest: &str, index: usize) -> Option<String> {
    let mut depth = 0i32;
    let mut seen = 0;
    let mut start = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in rest.char_indices() {
        if in_string {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            ',' if depth == 0 => {
                seen += 1;
                if seen == index {
                    start = i + 1;
                }
            }
            _ => {}
        }
        if index == 0 {
            break;
        }
    }
    let argument = rest[start..].trim_start();
    argument
        .strip_prefix('"')
        .and_then(|r| r.split_once('"'))
        .map(|(n, _)| n.to_owned())
}

/// Every call of `mutate` and `mutate_confirmed` in `source`, as a method call (`x.mutate(name`)
/// or in the path form (`Session::mutate(&s, name`), with the literal name if any.
fn scan(source: &str) -> Vec<Call> {
    let mut found = Vec::new();
    for (kind, needle, name_at) in [
        ("mutate_confirmed", ".mutate_confirmed(", 0),
        ("mutate", ".mutate(", 0),
        ("mutate_confirmed", "::mutate_confirmed(", 1),
        ("mutate", "::mutate(", 1),
        ("mutate_asked", ".mutate_asked(", 0),
        ("mutate_asked", "::mutate_asked(", 1),
    ] {
        for (at, _) in source.match_indices(needle) {
            let rest = &source[at + needle.len()..];
            found.push(Call {
                kind,
                name: literal_argument(rest, name_at),
            });
        }
    }
    found
}

/// What is wrong with `files` (path below `src/`, source): the rules above, as messages. Also
/// returns the names of the unconfirmed calls used.
fn check(
    files: &[(String, String)],
    confirmed: &[&str],
    listed: &[&str],
) -> (Vec<String>, Vec<String>) {
    let mut problems = Vec::new();
    let mut used = Vec::new();
    for (file, source) in files {
        let code = common::production_code(source);
        if code.contains(&client_name()) && file != SESSION {
            problems.push(format!(
                "{file}: names the control client (only {SESSION} may)"
            ));
        }
        for call in scan(&code) {
            match (call.kind, call.name) {
                ("mutate", Some(name)) => {
                    if !listed.contains(&name.as_str()) {
                        problems.push(format!("{file}: {name} is not in UNCONFIRMED_MUTATIONS"));
                    }
                    used.push(name);
                }
                ("mutate", None) if file != SESSION => {
                    problems.push(format!(
                        "{file}: a .mutate( call must name its method with a literal"
                    ));
                }
                ("mutate_confirmed", Some(name)) => {
                    if !confirmed.contains(&name.as_str()) {
                        problems.push(format!(
                            "{file}: {name} is not a method that needs a person"
                        ));
                    }
                }
                ("mutate_confirmed", None) if file != SESSION => {
                    problems.push(format!(
                        "{file}: a .mutate_confirmed( call must name its method with a literal"
                    ));
                }
                _ => {}
            }
        }
    }
    (problems, used)
}

/// The module file that declares `rel` (below `src/`), as the paths it could have: for
/// `a/b/name.rs` and `a/b/name/mod.rs` that is `a/b.rs` or `a/b/mod.rs`.
fn parents_of(rel: &str) -> Vec<String> {
    let mut parts: Vec<&str> = rel.split('/').collect();
    let file = parts.pop().unwrap_or("");
    if file == "mod.rs" {
        parts.pop();
    }
    let Some(parent_dir) = parts.last().map(|_| parts.join("/")) else {
        return Vec::new();
    };
    vec![format!("{parent_dir}.rs"), format!("{parent_dir}/mod.rs")]
}

/// The module name of `rel`: its stem, or its folder for `mod.rs`.
fn module_name(rel: &str) -> String {
    let parts: Vec<&str> = rel.split('/').collect();
    let file = parts.last().copied().unwrap_or("");
    if file == "mod.rs" {
        parts
            .get(parts.len().saturating_sub(2))
            .copied()
            .unwrap_or("")
            .to_owned()
    } else {
        file.trim_end_matches(".rs").to_owned()
    }
}

/// Whether `rel` is a module that its **own parent** declares under `#[cfg(test)]` and whose name
/// says tests. Only such a file is exempt: a file named `tests.rs` that nothing declares for tests
/// only (or that another folder's parent declares) is production code and is scanned.
fn is_test_only_module(files: &[(String, String)], rel: &str) -> bool {
    let name = module_name(rel);
    if !(name == "tests" || name.ends_with("_tests")) {
        return false;
    }
    let declaration = format!("mod {name};");
    parents_of(rel).iter().any(|parent| {
        files
            .iter()
            .filter(|(path, _)| path == parent)
            .any(|(_, source)| {
                source.match_indices(&declaration).any(|(at, _)| {
                    source[..at]
                        .trim_end()
                        .trim_end_matches("pub(crate)")
                        .trim_end()
                        .ends_with("#[cfg(test)]")
                })
            })
    })
}

/// The scanned files: all of `src/host`, minus the modules that are declared for tests only.
fn host_files() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let all: Vec<(String, String)> = common::rust_files(&src.join("host"))
        .into_iter()
        .map(|p| {
            let rel = p
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (rel, std::fs::read_to_string(&p).unwrap())
        })
        .collect();
    all.iter()
        .filter(|(rel, _)| !is_test_only_module(&all, rel))
        .cloned()
        .collect()
}

#[test]
fn unconfirmed_mutations_are_exactly_the_documented_list() {
    let confirmed: Vec<&str> = METHODS
        .iter()
        .filter(|m| m.confirm)
        .map(|m| m.name)
        .collect();
    assert_eq!(
        confirmed,
        [
            "flow.approve_import",
            "flow.confirm_run",
            "flow.resolve_run",
            "automation.resume",
            "connection.release"
        ],
        "the facade's table of methods that need a person changed"
    );
    let files = host_files();
    assert!(
        files.len() >= 8 && files.iter().any(|(f, _)| f == SESSION),
        "the host folder was not found"
    );
    let (problems, used) = check(&files, &confirmed, UNCONFIRMED_MUTATIONS);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let confirmed_calls: usize = files
        .iter()
        .map(|(_, s)| {
            scan(&common::production_code(s))
                .iter()
                .filter(|c| c.kind == "mutate_confirmed" && c.name.is_some())
                .count()
        })
        .sum();
    assert!(
        confirmed_calls >= 2,
        "the two confirmed calls of the automations hub were not found"
    );
    let mut listed: Vec<&str> = UNCONFIRMED_MUTATIONS.to_vec();
    listed.sort_unstable();
    let mut names: Vec<&str> = used.iter().map(String::as_str).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(listed, names, "UNCONFIRMED_MUTATIONS and the calls differ");
    for name in UNCONFIRMED_MUTATIONS {
        let method = METHODS
            .iter()
            .find(|m| m.name == *name)
            .unwrap_or_else(|| panic!("{name} is not a control method"));
        assert!(
            method.mutating && !method.confirm,
            "{name} must be a mutating method that needs no confirmation"
        );
    }
    let mut unique = listed.clone();
    unique.dedup();
    assert_eq!(unique.len(), listed.len(), "a method is listed twice");
}

/// The drawer's queue actions follow the same rule as the control calls: each one that changes
/// the queue without a native window is listed, with what it changes; the two that send labels are
/// not (the host asks in a window, `operation_sites` keeps them in the mint point).
#[test]
fn the_queue_actions_that_ask_nothing_are_exactly_the_listed_ones() {
    let listed: Vec<&str> = UNCONFIRMED_QUEUE_CALLS.iter().map(|(n, _)| *n).collect();
    for name in [
        "queue_add_picture",
        "queue_note_loaded",
        "queue_move",
        "queue_remove",
        "queue_clear",
        "queue_clear_done",
        "queue_pause",
        "queue_pause_group",
        "queue_set_copies",
        "queue_resume_item",
    ] {
        assert!(
            listed.contains(&name),
            "{name} changes the queue without a window and must be listed"
        );
    }
    for (name, what) in UNCONFIRMED_QUEUE_CALLS {
        assert!(!what.is_empty(), "{name} has no description");
        assert!(
            !CONFIRMED_QUEUE_CALLS.contains(&name),
            "{name} is both confirmed and unconfirmed"
        );
    }
    for name in ["queue_print_all", "queue_continue_group"] {
        assert!(
            !listed.contains(&name),
            "{name} sends labels: the host asks in a native window"
        );
    }
    // The four P3b actions are the newest members of the list.
    for name in [
        "queue_clear_done",
        "queue_pause_group",
        "queue_set_copies",
        "queue_resume_item",
    ] {
        assert!(listed.contains(&name), "{name} missing");
    }
}

#[test]
fn the_scanner_sees_each_form() {
    let calls = scan(
        "x.mutate(\n  \"flow.delete\",\n p)\n; y.mutate_confirmed( \"automation.resume\", a); z.mutate(method, p); w.mutate(\"a.b\"",
    );
    assert_eq!(
        calls,
        [
            Call {
                kind: "mutate_confirmed",
                name: Some("automation.resume".into())
            },
            Call {
                kind: "mutate",
                name: Some("flow.delete".into())
            },
            Call {
                kind: "mutate",
                name: None
            },
            Call {
                kind: "mutate",
                name: Some("a.b".into())
            },
        ]
    );
    // `flow.put` is listed for the flow builder (the builder's save).
    assert!(UNCONFIRMED_MUTATIONS.contains(&"flow.put"));
    // A call named only in a comment is not a call: the production code the scan reads has no
    // comments, so describing `flow.put` does not count as making the call.
    let described = common::production_code(
        "// the builder calls api.mutate(\"flow.put\", p) once\nlet x = 1;\n",
    );
    assert!(scan(&described).is_empty(), "{:?}", scan(&described));
}

#[test]
fn planted_violations_are_caught() {
    let confirmed = ["automation.resume"];
    let listed = ["flow.delete"];
    let file = |name: &str, source: &str| vec![(name.to_owned(), source.to_owned())];
    // A call of an unlisted method in another host file.
    let (problems, _) = check(
        &file("host/other.rs", "api.mutate(\"flow.put\", p)"),
        &confirmed,
        &listed,
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
    // The same call below an early test-only helper (a `#[cfg(test)] use` does not end the code).
    let source = "#[cfg(test)]\nuse std::rc::Rc;\nfn f() { api.mutate(\"flow.put\", p) }\n#[cfg(test)]\nmod tests { fn t() { api.mutate(\"other\", p) } }";
    let (problems, _) = check(&file("host/control/x.rs", source), &confirmed, &listed);
    assert_eq!(problems.len(), 1, "{problems:?}");
    // A call inside a subfolder of host/control.
    let (problems, _) = check(
        &file(
            "host/control/area/y.rs",
            "s.mutate(\"automation.pause\", p)",
        ),
        &confirmed,
        &listed,
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
    // A non-literal name outside the session, and a confirmed method through `.mutate(`.
    let (problems, _) = check(
        &file(
            "host/control/z.rs",
            "s.mutate(method, p); s.mutate(\"automation.resume\", p)",
        ),
        &confirmed,
        &listed,
    );
    assert_eq!(problems.len(), 2, "{problems:?}");
    // The control client outside the session.
    let (problems, _) = check(
        &file(
            "host/other.rs",
            &format!("use reyin::control::{};", client_name()),
        ),
        &confirmed,
        &listed,
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
    // Allowed: the session forwards a non-literal name and names the client; a listed call.
    let mut ok = file(
        SESSION,
        &format!("let c: {}; client.mutate(method, p)", client_name()),
    );
    ok.extend(file(
        "host/control/hub.rs",
        "s.mutate(\"flow.delete\", p); s.mutate_confirmed(\"automation.resume\", a)",
    ));
    let (problems, used) = check(&ok, &confirmed, &listed);
    assert!(
        problems.is_empty() && used == ["flow.delete"],
        "{problems:?}"
    );
    // A confirmed call naming a method that needs no person.
    let (problems, _) = check(
        &file(
            "host/control/hub.rs",
            "s.mutate_confirmed(\"flow.delete\", p)",
        ),
        &confirmed,
        &listed,
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
    // The path form (`Session::mutate(&s, "name", ..)`), with a literal second argument.
    let ufcs = ["Session", "::mutate(&s, \"flow.put\", json!({}))"].concat();
    let (problems, _) = check(&file("host/batch.rs", &ufcs), &confirmed, &listed);
    assert_eq!(problems.len(), 1, "{problems:?}");
    let ufcs = ["Session", "::mutate(&s, method, p)"].concat();
    let (problems, _) = check(&file("host/batch.rs", &ufcs), &confirmed, &listed);
    assert_eq!(
        problems.len(),
        1,
        "a non-literal name in the path form: {problems:?}"
    );
}

#[test]
fn only_a_declared_test_module_is_exempt() {
    let src = |name: &str, text: &str| (name.to_owned(), text.to_owned());
    let files = vec![
        src(
            "host/control.rs",
            "#[cfg(test)]\nmod tests;\n#[cfg(test)]\nmod hub_tests;",
        ),
        src("host/control/tests/mod.rs", ""),
        src("host/control/hub_tests.rs", ""),
        // A production file that happens to be called tests.rs, in a folder whose parent does not
        // declare it for tests only.
        src("host/control/zz/tests.rs", "api.mutate(\"flow.put\", p)"),
        src("host/control/zz.rs", "mod tests;"),
        // Declared, but not under #[cfg(test)].
        src("host/other/tests.rs", ""),
        src("host/other.rs", "mod tests;"),
    ];
    assert!(is_test_only_module(&files, "host/control/tests/mod.rs"));
    assert!(is_test_only_module(&files, "host/control/hub_tests.rs"));
    assert!(!is_test_only_module(&files, "host/control/zz/tests.rs"));
    assert!(!is_test_only_module(&files, "host/other/tests.rs"));
    assert!(!is_test_only_module(&files, "host/control/session.rs"));
}

/// The names of the `.mutate_asked(` calls in `files`, and what is wrong with them: a call outside
/// the session must name its method with a literal, and the name must be in `listed`.
fn check_asked(files: &[(String, String)], listed: &[&str]) -> (Vec<String>, Vec<String>) {
    let mut problems = Vec::new();
    let mut used = Vec::new();
    for (file, source) in files {
        for call in scan(&common::production_code(source)) {
            if call.kind != "mutate_asked" {
                continue;
            }
            match call.name {
                Some(name) => {
                    if !listed.contains(&name.as_str()) {
                        problems.push(format!("{file}: {name} is not in ASKED_MUTATIONS"));
                    }
                    used.push(name);
                }
                None if file != SESSION => {
                    problems.push(format!(
                        "{file}: a .mutate_asked( call must name its method with a literal"
                    ));
                }
                None => {}
            }
        }
    }
    (problems, used)
}

#[test]
fn asked_mutations_are_exactly_the_documented_list() {
    let files = host_files();
    let (problems, used) = check_asked(&files, ASKED_MUTATIONS);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let mut listed: Vec<&str> = ASKED_MUTATIONS.to_vec();
    listed.sort_unstable();
    let mut names: Vec<&str> = used.iter().map(String::as_str).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(listed, names, "ASKED_MUTATIONS and the calls differ");
    // Each is a mutating method the daemon does not confirm itself (so it is neither in the
    // confirmed table nor in the unconfirmed list: it is asked about by the host).
    for name in ASKED_MUTATIONS {
        let method = METHODS
            .iter()
            .find(|m| m.name == *name)
            .unwrap_or_else(|| panic!("{name} is not a control method"));
        assert!(method.mutating && !method.confirm, "{name}");
        assert!(
            !UNCONFIRMED_MUTATIONS.contains(name),
            "{name} is in both lists"
        );
    }
    // The pairing of method and kind is in the session file.
    let session = &files.iter().find(|(f, _)| f == SESSION).unwrap().1;
    for name in ASKED_MUTATIONS {
        assert!(
            session.contains(&format!("=> Some(\"{name}\")")),
            "{name} has no kind in asked_method_of"
        );
    }
    // Planted: a call of an unlisted method, and a non-literal name outside the session.
    let file = |name: &str, source: &str| vec![(name.to_owned(), source.to_owned())];
    let (problems, _) = check_asked(
        &file(
            "host/control/x.rs",
            "s.mutate_asked(\"flow.delete\", p, &c)",
        ),
        &["batch.release"],
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
    let (problems, _) = check_asked(
        &file("host/control/x.rs", "s.mutate_asked(method, p, &c)"),
        &["batch.release"],
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
}

/// The state-changing calls of the in-process batch service.
const SERVICE_CALLS: [&str; 7] = [
    "pause",
    "resume",
    "cancel",
    "retry",
    "resolve_interrupted",
    "release",
    "delete",
];

/// The signature of the function that holds the byte at `at`: from the nearest `fn` keyword (a word
/// of its own) before it to the opening brace of its body.
fn signature_at(source: &str, at: usize) -> String {
    let before = &source[..at];
    let mut start = 0;
    for (i, _) in before.match_indices("fn ") {
        let edge = before[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        if edge {
            start = i;
        }
    }
    let head = &source[start..];
    head[..head.find('{').unwrap_or(head.len())].to_owned()
}

/// The signatures of the functions that call `.name(` in `source`.
fn calls_in(source: &str, name: &str) -> Vec<String> {
    let needle = format!(".{name}(");
    source
        .match_indices(&needle)
        .map(|(at, _)| signature_at(source, at))
        .collect()
}

/// Whether `source` (whitespace removed) calls `name` on a batch service: `service().name(` or
/// `service.name(`, the two ways the host holds one.
fn calls_on_a_service(source: &str, name: &str) -> bool {
    let flat: String = source.split_whitespace().collect();
    flat.contains(&format!("service().{name}(")) || flat.contains(&format!("service.{name}("))
}

#[test]
fn batch_service_calls_are_exactly_the_documented_lists() {
    // The calls of the editor's own batch service that change a batch live in
    // `host/run.rs` and nowhere else, each is listed (BA-23), and the two that can print a label twice
    // or start a flow's batch sit in a function that takes the native window's proof.
    let files = host_files();
    let run = common::production_code(&files.iter().find(|(f, _)| f == "host/run.rs").unwrap().1);
    let mut found: Vec<&str> = Vec::new();
    for name in SERVICE_CALLS {
        let calls = calls_in(&run, name);
        if calls.is_empty() {
            continue;
        }
        found.push(name);
        let asked = ASKED_BATCH_CALLS.contains(&name);
        for head in &calls {
            assert_eq!(
                head.contains("HostConfirmed"),
                asked,
                "{name} is {} the proof but is in `{head}`",
                if asked {
                    "asked about, so it needs"
                } else {
                    "unconfirmed, so it must not take"
                }
            );
        }
    }
    let mut listed: Vec<&str> = UNCONFIRMED_BATCH_CALLS
        .iter()
        .chain(ASKED_BATCH_CALLS)
        .copied()
        .collect();
    listed.sort_unstable();
    found.sort_unstable();
    assert_eq!(
        listed, found,
        "the lists and the calls in host/run.rs differ"
    );
    assert!(
        !listed.contains(&"delete"),
        "a batch is never deleted from here"
    );
    // No other host file calls any of them on a batch service (the widened scan: every state-changing
    // call, in every file of the host tree), and only the mint point plans for or starts a person's
    // batch.
    const ELSEWHERE: [&str; 11] = [
        "pause",
        "resume",
        "cancel",
        "retry",
        "resolve_interrupted",
        "release",
        "delete",
        "start_plan",
        "start_plan_with",
        "plan_with_origin",
        "shutdown",
    ];
    for (file, source) in &files {
        if file == "host/run.rs" {
            continue;
        }
        let code = common::production_code(source);
        for name in ELSEWHERE {
            let allowed = match name {
                "start_plan" | "start_plan_with" | "plan_with_origin" => file == "host/origin.rs",
                // The engine stops its own service when it goes.
                "shutdown" => file == "host/engine.rs",
                _ => false,
            };
            // `plan_with_origin` is also how the preview plans (unattended): only the start and the
            // preview may name it.
            let preview = name == "plan_with_origin" && file == "host/preview.rs";
            assert!(
                allowed || preview || !calls_on_a_service(&code, name),
                "{file} calls the batch service's {name}"
            );
        }
    }
    // The scan sees a planted call.
    assert!(calls_on_a_service(
        "running.service()\n    .release(&id)",
        "release"
    ));
    assert!(calls_on_a_service("service.pause(&id)", "pause"));
    assert!(!calls_on_a_service("self.preview.release(plan)", "release"));
    let planted = "pub async fn other(&self) { }\nasync fn do_release(&self, proof: HostConfirmed) { s.release(&id) }";
    assert!(calls_in(planted, "release")[0].contains("HostConfirmed"));
    let planted = "async fn pause(&self) { }\nfn quiet(&self) { s.release(&id) }";
    assert!(!calls_in(planted, "release")[0].contains("HostConfirmed"));
}
