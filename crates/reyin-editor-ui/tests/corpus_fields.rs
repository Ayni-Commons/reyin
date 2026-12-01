//! `corpus_fields::every_display_text_field_has_a_corpus_call`: every `DisplayText` field of every
//! view-model type under `reyin-editor-core/src/screens/` (all of it, recursively), of the host
//! (`reyin-editor-ui/src/host/`) and of the screens (`reyin-editor-ui/src/screens/`) is named in the
//! label of an `assert_corpus_inert(` call (or `assert_raw_corpus_inert(`) somewhere in
//! `reyin-editor-ui`, or is on the reviewed [`NOT_SHOWN`] list (a field no screen draws, with the
//! reason). Test files are not scanned (their types are harness cases).
//!
//! **What this registry does not see, and what covers it.** It keys on the type
//! `DisplayText` (or an alias of it), so a field typed `String`, `Option<String>`, `Vec<String>` or
//! `&'static str` is invisible to it, and so are the opaque ids (`FlowId`, `RunId`,
//! `ConnectionName`, which print as `(..)` and are never drawn as text). Three things cover those:
//! the Debug walk of both hostile fakes (`reyin-editor-core`, `fake_walk_tests.rs`), which reads
//! every reply of every trait method and sees a `String` field by its raw seed, and whose hostile
//! run ids are drawn into attributes; the sink checks of `corpus_harness` on every mounted screen;
//! and `no_raw_html`, which forbids a raw sink. The smaller correct choice was this and not a scan of
//! every `String`, because most `String` fields are keys, slugs and codes, and a scan with a long
//! exempt list would hide the real ones.
//! The label holds the whole token `Type.field` (`FlowRow.name` is not satisfied by a label that
//! says `MyFlowRow.name`, and a comment does not count). A package that adds a field adds its
//! corpus call or this test fails; a package that adds a file to the folder is picked up by the
//! glob.
//!
//! What the scan sees, in the production code of each file (before its test module):
//!
//! * `struct Name { field: Type, .. }`: label `Name.field` for each field whose type holds
//!   `DisplayText`, whatever its shape (`Option<..>`, `Vec<..>`, a type split over lines);
//! * `struct Name(Type, ..)`: label `Name.0`, `Name.1`, ...;
//! * `enum Name { Variant(Type), Variant { f: Type } }`: label `Name.Variant`.

#![allow(clippy::unwrap_used)]

mod common;

/// The fields no screen draws, each with the reason, reviewed. A field here must exist
/// and must not also be named by a call (`the_exempt_list_is_exact`): when a screen starts to draw
/// one, it gets a call and leaves this list.
const NOT_SHOWN: &[(&str, &str)] = &[
    (
        "PickedPack.name",
        "the name of the pack file chosen in the native window: the workspace passes the handle on to open_pack_file and draws the file name of the review instead (PackReview.file_name)",
    ),
    (
        "ExportOutcome.Saved",
        "the workspace shows a fixed sentence (\"The pack file is saved where you chose.\"); the file name is not drawn",
    ),
    (
        "PackFacts.titles",
        "drawn only in a native window, never in the page; host::pack_library_tests::the_import_and_delete_windows_show_only_cleaned_lines runs it with hostile text",
    ),
    (
        "PackFacts.roles",
        "drawn only in a native window, never in the page; host::pack_library_tests::the_import_and_delete_windows_show_only_cleaned_lines runs it with hostile text",
    ),
    (
        "ApiInfo.api_version",
        "read by the availability decision only; no screen draws the daemon info since the 1401 placeholder was removed",
    ),
    (
        "ApiInfo.daemon_version",
        "as above: the probe decides from it, nothing draws it",
    ),
    (
        "ApiInfo.features",
        "as above: the probe decides from it, nothing draws it",
    ),
    (
        "FileHint.file_name",
        "offered to the native file dialog as its default name; the page never draws it",
    ),
    (
        "PlanRequest.title",
        "a request from the screen to the host; it appears only in the native start dialog (ConfirmSummary), checked by confirm::tests::the_dialog_body_keeps_its_lines_for_every_corpus_string",
    ),
    (
        "ConfirmSummary.name",
        "drawn only in a native window, never in the page; confirm::tests::the_dialog_body_keeps_its_lines_for_every_corpus_string",
    ),
    (
        "ConfirmSummary.printer_lines",
        "drawn only in a native window, never in the page; host::pack_tests::many_printer_roles_are_capped_and_counted_in_the_dialog runs it with hostile text",
    ),
    (
        "Facts.roll",
        "the host's own read of the queue before a window: it is copied into ConfirmSummary.roll and drawn only in a native window",
    ),
    (
        "Facts.titles",
        "the host's own read of the queue before a window: copied into ConfirmSummary.item_titles and drawn only in a native window",
    ),
    (
        "ConfirmSummary.item_titles",
        "drawn only in a native window, never in the page; host::queue_tests::the_dialog_lists_the_titles_and_each_printers_share and confirm::tests::the_dialog_body_keeps_its_lines_for_every_corpus_string run it with hostile text",
    ),
    (
        "ConfirmSummary.printer_shares",
        "drawn only in a native window, never in the page; the printer names are display_text and the same tests run them with hostile text",
    ),
    (
        "ConfirmSummary.roll",
        "drawn only in a native window, never in the page; host::queue_tests runs the queue's windows and confirm::tests::the_dialog_body_keeps_its_lines_for_every_corpus_string covers the body",
    ),
    (
        "ConfirmSummary.connections",
        "drawn only in a native window, never in the page; the same test",
    ),
];

use std::path::{Path, PathBuf};

/// Split `body` at the commas that are not inside `<>`, `()`, `[]` or `{}`.
fn split_top(body: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for c in body.chars() {
        match c {
            '<' | '(' | '[' | '{' => depth += 1,
            '>' | ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}

/// The text between the bracket at `open` and its match (exclusive), and the index after it.
fn bracket_body(code: &str, open: usize) -> Option<(&str, usize)> {
    let bytes = code.as_bytes();
    let mut depth = 0i32;
    for (i, b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&code[open + 1..i], i + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// The text of a chunk without its `#[..]` attributes.
fn without_attributes(chunk: &str) -> &str {
    let mut rest = chunk.trim();
    while rest.starts_with("#[") {
        rest = rest.split_once(']').map_or("", |(_, r)| r).trim_start();
    }
    rest
}

fn ident(text: &str) -> String {
    text.trim_start_matches("pub ")
        .trim_start_matches("pub(crate) ")
        .trim()
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect()
}

/// Whether `text` holds the word `word` (not just a longer identifier that contains it).
fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
            && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// The names of the type aliases in `source` that stand for text from outside (`type Label =
/// DisplayText;`, or an alias of one of those in `known`), so a field of such a type is still seen.
fn text_aliases(source: &str, known: &[String]) -> Vec<String> {
    let code = common::production_code(source);
    let mut found: Vec<String> = Vec::new();
    // `use path::DisplayText as Name;` (1406 N13).
    for (at, _) in code.match_indices("DisplayText as ") {
        let name = ident(&code[at + "DisplayText as ".len()..]);
        if !name.is_empty() && !found.contains(&name) {
            found.push(name);
        }
    }
    for (at, _) in code.match_indices("type ") {
        // A declaration: `type` starts its line (after `pub`, `pub(crate)`), so the word inside a
        // string, an associated type or a bound does not count.
        let line_start = code[..at].rfind('\n').map_or(0, |i| i + 1);
        let before = code[line_start..at].trim();
        if !(before.is_empty()
            || before == "pub"
            || before == "pub(crate)"
            || before == "pub(super)")
        {
            continue;
        }
        let name = ident(&code[at + 5..]);
        let Some(end) = code[at..].find(';').map(|i| at + i) else {
            continue;
        };
        let Some((_, target)) = code[at..end].split_once('=') else {
            continue;
        };
        let holds = has_word(target, "DisplayText")
            || known
                .iter()
                .chain(&found)
                .any(|alias| has_word(target, alias));
        if !name.is_empty() && holds {
            found.push(name);
        }
    }
    found
}

/// `Type.field`, `Type.0` and `Enum.Variant` of every text field in `source`'s production code,
/// where a text type is `DisplayText` or one of the `aliases`.
fn text_fields(source: &str, aliases: &[String]) -> Vec<String> {
    let code = common::production_code(source);
    let mut found = Vec::new();
    for keyword in ["struct", "enum"] {
        let needle = format!("{keyword} ");
        for (at, _) in code.match_indices(&needle) {
            // A declaration: the keyword starts a word.
            if code[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                continue;
            }
            let name = ident(&code[at + needle.len()..]);
            if name.is_empty() {
                continue;
            }
            let after = at + needle.len() + name.len();
            // Skip generics, then the first of `{`, `(` or `;`.
            let Some(open) = code[after..].find(['{', '(', ';']).map(|i| after + i) else {
                continue;
            };
            if code.as_bytes()[open] == b';' {
                continue;
            }
            let Some((body, _)) = bracket_body(&code, open) else {
                continue;
            };
            let tuple = code.as_bytes()[open] == b'(';
            for (index, chunk) in split_top(body).iter().enumerate() {
                let chunk = without_attributes(chunk);
                if !(chunk.contains("DisplayText") || aliases.iter().any(|a| has_word(chunk, a))) {
                    continue;
                }
                if keyword == "enum" {
                    found.push(format!("{name}.{}", ident(chunk)));
                } else if tuple {
                    found.push(format!("{name}.{index}"));
                } else if let Some((field, _)) = chunk.split_once(':') {
                    found.push(format!("{name}.{}", ident(field)));
                }
            }
        }
    }
    found
}

/// The first string literal after each `assert_corpus_inert(` or `assert_raw_corpus_inert(`, outside
/// comments.
fn labels(source: &str) -> Vec<String> {
    let code: String = source
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut found = Vec::new();
    for needle in ["assert_corpus_inert(", "assert_raw_corpus_inert("] {
        for (at, _) in code.match_indices(needle) {
            let rest = code[at + needle.len()..].trim_start();
            if let Some((label, _)) = rest.strip_prefix('"').and_then(|r| r.split_once('"')) {
                found.push(label.to_owned());
            }
        }
    }
    found
}

/// Whether some label holds `field` as a whole token.
fn named(labels: &[String], field: &str) -> bool {
    labels.iter().any(|label| {
        label
            .split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '_'))
            .any(|token| token == field)
    })
}

/// A file that is test code as a whole (`tests.rs`, `*_tests.rs`, a `tests/` folder): its types are
/// harness cases, not what a screen shows.
fn is_test_file(file: &Path) -> bool {
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name == "tests.rs"
        || name.ends_with("_tests.rs")
        || file
            .components()
            .any(|c| c.as_os_str() == "tests" || c.as_os_str() == "preview_tests")
}

fn files_of(dir: &Path) -> Vec<PathBuf> {
    common::rust_files(dir)
}

/// The scan of the real tree: every text field found, and every label of a corpus call.
fn scan() -> (Vec<String>, Vec<String>) {
    let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut views = files_of(&ui.join("../reyin-editor-core/src/screens"));
    views.extend(files_of(&ui.join("src/host")));
    views.extend(files_of(&ui.join("src/screens")));
    assert!(views.len() >= 20, "the screens folders were not found");
    views.retain(|f| !is_test_file(f));
    let sources: Vec<String> = views
        .iter()
        .map(|f| std::fs::read_to_string(f).unwrap())
        .collect();
    // An alias may be declared in one file and used in another: collect them all first.
    let mut aliases: Vec<String> = Vec::new();
    for _ in 0..3 {
        for source in &sources {
            let more = text_aliases(source, &aliases);
            aliases.extend(
                more.into_iter()
                    .filter(|a| !aliases.contains(a))
                    .collect::<Vec<_>>(),
            );
        }
    }
    let mut fields = Vec::new();
    for source in &sources {
        fields.extend(text_fields(source, &aliases));
    }
    assert!(
        fields.len() >= 8,
        "the scan found too few fields: {fields:?}"
    );
    let mut all_labels = Vec::new();
    for file in files_of(&ui.join("src"))
        .into_iter()
        .chain(files_of(&ui.join("tests")))
    {
        if file.ends_with("tests/corpus_fields.rs") {
            continue;
        }
        all_labels.extend(labels(&std::fs::read_to_string(&file).unwrap()));
    }
    (fields, all_labels)
}

/// The fields no call names and no reviewed entry excuses.
fn missing_fields<'a>(fields: &'a [String], all_labels: &[String]) -> Vec<&'a String> {
    let exempt: Vec<&str> = NOT_SHOWN.iter().map(|(field, _)| *field).collect();
    fields
        .iter()
        .filter(|f| !exempt.contains(&f.as_str()) && !named(all_labels, f))
        .collect()
}

#[test]
fn every_display_text_field_has_a_corpus_call() {
    let (fields, all_labels) = scan();
    let missing = missing_fields(&fields, &all_labels);
    assert!(
        missing.is_empty(),
        "no assert_corpus_inert call names these fields (add a call, or an entry with its reason \
         to NOT_SHOWN): {missing:?}"
    );
}

#[test]
fn the_exempt_list_is_exact() {
    let (fields, all_labels) = scan();
    for (field, reason) in NOT_SHOWN {
        assert!(!reason.trim().is_empty(), "{field} has no reason");
        assert!(
            fields.iter().any(|f| f == field),
            "{field} is on NOT_SHOWN but no such text field exists: remove it"
        );
        assert!(
            !named(&all_labels, field),
            "{field} is on NOT_SHOWN but a corpus call names it: remove it from the list"
        );
    }
    let mut names: Vec<&str> = NOT_SHOWN.iter().map(|(f, _)| *f).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), NOT_SHOWN.len(), "a field is listed twice");
}

#[test]
fn the_scanners_see_fields_and_labels() {
    let source = "pub struct Row {\n    pub name: DisplayText,\n    pub n: u32,\n    pub maybe: Option<DisplayText>,\n    pub all: Vec<DisplayText>,\n    pub split: Option<\n        DisplayText,\n    >,\n}\n\npub struct Plain {\n    pub id: u32,\n}\n#[cfg(test)]\nmod tests {\n    struct T {\n        x: DisplayText,\n    }\n}";
    assert_eq!(
        text_fields(source, &[]),
        ["Row.name", "Row.maybe", "Row.all", "Row.split"]
    );
    // A test-only helper above production code does not hide what follows it.
    let early = "#[cfg(test)]\nuse std::rc::Rc;\npub struct Late {\n    pub text: DisplayText,\n}\n#[cfg(test)]\nmod tests {\n    struct Hidden {\n        x: DisplayText,\n    }\n}";
    assert_eq!(text_fields(early, &[]), ["Late.text"]);
    // Tuple structs and enum payloads.
    let shapes = "pub struct Wrapped(pub DisplayText);\npub enum Event {\n    Quiet,\n    Said(DisplayText),\n    Told { to: u32, what: DisplayText },\n}";
    assert_eq!(
        text_fields(shapes, &[]),
        ["Wrapped.0", "Event.Said", "Event.Told"]
    );
    assert_eq!(
        labels(
            "assert_corpus_inert(\n    \"Row.name\",\n    |t| x);assert_raw_corpus_inert(\"Row.all (adapter)\", f); fn assert_corpus_inert(field: &str\n// assert_corpus_inert(\"Row.maybe\", f)"
        ),
        ["Row.name", "Row.all (adapter)"]
    );
    // Whole tokens only: another type's label does not satisfy `Row.name`.
    let given = vec!["MyRow.name".to_owned(), "Row.names (x)".to_owned()];
    assert!(!named(&given, "Row.name"));
    assert!(named(&["Row.name (delete dialog)".to_owned()], "Row.name"));
    assert!(named(&["the hub: Row.name Row.all".to_owned()], "Row.all"));
    // A type alias of the text type does not hide a field.
    let aliased = "type Label = DisplayText;\ntype Shown = Option<Label>;\npub struct S {\n    pub t: Label,\n    pub u: Shown,\n    pub n: u32,\n}";
    let aliases = text_aliases(aliased, &[]);
    assert_eq!(aliases, ["Label", "Shown"]);
    assert_eq!(text_fields(aliased, &aliases), ["S.t", "S.u"]);
    assert!(text_aliases("type Count = u32;", &[]).is_empty());
    // `use ..DisplayText as X;` is an alias too, and `type` inside a string or a bound is not a declaration.
    let renamed = "use reyin_editor_core::screens::DisplayText as Shown;\npub struct R {\n    pub t: Shown,\n}";
    let aliases = text_aliases(renamed, &[]);
    assert_eq!(aliases, ["Shown"]);
    assert_eq!(text_fields(renamed, &aliases), ["R.t"]);
    assert!(text_aliases("let s = \"type Z = DisplayText;\";", &[]).is_empty());
    // Whole words: `Labelled` is not `Label`.
    assert!(
        text_fields(
            "pub struct S {\n    pub t: Labelled,\n}",
            &["Label".to_owned()]
        )
        .is_empty()
    );
}

/// The registry covers the pack, queue and key-pack folders, and it fails when a call is
/// gone or a field is new (the two recorded mutants, run here on the real tree).
#[test]
fn the_registry_covers_the_pack_queue_and_key_screens_and_fails_on_a_mutant() {
    let (fields, labels) = scan();
    for field in [
        "PackRow.name",
        "PackRow.members",
        "GroupRow.key",
        "GroupEntry.title",
        "PackSummary.pack_name",
        "KeyPrompt.label",
        "PackRunView.title",
        "QueueItemView.title",
        "ShareView.printer_name",
        "GroupView.name",
    ] {
        assert!(
            fields.iter().any(|f| f == field),
            "the scan does not see {field}: {:?}",
            fields
                .iter()
                .filter(|f| f.contains("Pack")
                    || f.contains("Queue")
                    || f.contains("Group")
                    || f.contains("Share")
                    || f.contains("Key"))
                .collect::<Vec<_>>()
        );
    }
    assert!(missing_fields(&fields, &labels).is_empty());
    // Mutant 1: one corpus call deleted (every label that names the queue item title).
    let without: Vec<String> = labels
        .iter()
        .filter(|l| !l.contains("QueueItemView.title"))
        .cloned()
        .collect();
    let missing = missing_fields(&fields, &without);
    assert!(
        missing.iter().any(|f| f.as_str() == "QueueItemView.title"),
        "{missing:?}"
    );
    // Mutant 2: a new DisplayText field of a queue type with no call.
    let mut more = fields.clone();
    more.push("QueueItemView.brand_new".to_owned());
    assert_eq!(missing_fields(&more, &labels).len(), 1);
}
