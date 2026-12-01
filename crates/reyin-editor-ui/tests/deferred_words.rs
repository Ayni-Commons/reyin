//! `deferred_words::no_golden_shows_a_deferred_word` and `no_screen_text_says_a_deferred_word`:
//! no screen shows a word of the UI plan's section 6 ("Deferred: must not appear as available") or
//! one of the controls and facts this build cannot offer because no call carries them (next run,
//! labels today, the "turn on automation" switch, secret entry, a connection test, a keychain).
//!
//! Two scans: every golden HTML of a screen, and every string literal in the production code of
//! the screens (`reyin-editor-ui/src/screens` and `reyin-editor-core/src/screens`), so a notice, a
//! help text or a state that has no golden is covered too. A package that really builds one of the
//! features removes its phrase from the list in the same change.
//!
//! Stated limit: a phrase split over several literals (`concat!`, `join`, a `format!` of pieces) is
//! not seen by the literal scan; only the rendered goldens would catch it, and only for the states
//! that have one.
//!
//! Matching is on whole words, case-insensitively, after every character that is not a letter
//! or a digit (an underscore counts as a letter, so `for_each` is the code and "for each" is
//! ordinary English) became a space.

#![allow(clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};

/// The deferred words and phrases.
const DEFERRED: &[&str] = &[
    // UI plan section 6, one entry for each item it lists (FFI and bindings are not screen words).
    "Cron",
    "Test mode",
    "keychain",
    "secret entry",
    "for_each",
    "on_failure",
    "auto-disable",
    "fuzzy",
    "synonym",
    "staged upload",
    "wait: printed",
    "request-response",
    "connection editing",
    "scoped tokens",
    "outbound proxy",
    "streaming read",
    "propose variables",
    // Not in any call of the control API: hidden, never a placeholder.
    "Turn on automation",
    "Save secret",
    "Test connection",
    // Not in any call (the connections screen is read only): the mockup P-26 draws these.
    "Replace secret",
    "Remove secret",
    "New secret",
    "Cannot store",
    "Next run",
    "Labels today",
    "Cannot read this flow",
    "Import flow",
    "New flow",
    // Not built (the inbound endpoints screen is read only): the mockup P-27 draws these.
    // Copy address needs a clipboard write and a clipboard port; "Delete them now" is `hooks.purge`
    // (drops the orders that wait, so they never print) and a check-now button is `hooks.poll_now`;
    // there is no call that opens the system's date and time settings or reads a shop's bookmark
    // or "orders seen"; replacing a secret is secret writing, which this version does not have.
    "Copy address",
    "Delete them now",
    "Date and time settings",
    "Check now",
    "Poll now",
    "Orders seen",
    "Replace the secret",
    // Not built (run history and dry run): the mockup P-28 draws these. A live run and
    // "run again" would need a call the screen does not make (a dry run is the only run it starts),
    // and the daemon keeps no row for a repeat that was ignored and no daily-limit run state.
    "Run again",
    "Run live",
    "Duplicate ignored",
    "Stopped: daily limit",
];

fn words(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    format!(
        " {} ",
        spaced.split_whitespace().collect::<Vec<_>>().join(" ")
    )
}

/// The deferred phrases found in `text`.
fn found(text: &str) -> Vec<&'static str> {
    let page = words(text);
    DEFERRED
        .iter()
        .copied()
        .filter(|phrase| page.contains(&words(phrase)))
        .collect()
}

fn goldens() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/screens");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("golden folder")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "html"))
        .collect();
    files.sort();
    files
}

#[test]
fn no_golden_shows_a_deferred_word() {
    let files = goldens();
    assert!(files.len() >= 20, "found {} goldens", files.len());
    let mut problems = Vec::new();
    for file in files {
        let hits = found(&std::fs::read_to_string(&file).unwrap());
        if !hits.is_empty() {
            problems.push(format!(
                "{}: {hits:?}",
                file.file_name().unwrap().to_string_lossy()
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "deferred words on a screen:\n{}",
        problems.join("\n")
    );
}

/// The deferred phrases in the string literals of the production code of `source`.
fn in_literals(source: &str) -> Vec<(&'static str, String)> {
    let mut hits = Vec::new();
    for literal in common::string_literals(&common::production_code(source)) {
        for phrase in found(&literal) {
            hits.push((phrase, literal.clone()));
        }
    }
    hits
}

#[test]
fn no_screen_text_says_a_deferred_word() {
    let ui = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut scanned = 0;
    let mut problems = Vec::new();
    for dir in [
        ui.join("src/screens"),
        ui.join("../reyin-editor-core/src/screens"),
    ] {
        for file in common::rust_files(&dir) {
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            // A file that is only tests has no production code to read.
            if name == "tests.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            scanned += 1;
            for (phrase, literal) in in_literals(&std::fs::read_to_string(&file).unwrap()) {
                problems.push(format!("{}: {phrase:?} in {literal:?}", file.display()));
            }
        }
    }
    assert!(scanned >= 20, "scanned only {scanned} sources");
    assert!(
        problems.is_empty(),
        "deferred words in screen text:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_matcher_sees_whole_words_only() {
    assert_eq!(found("<p>A Cron job</p>"), ["Cron"]);
    assert_eq!(found("<p>Turn on automation</p>"), ["Turn on automation"]);
    assert_eq!(found("<p>Next run: 09:00</p>"), ["Next run"]);
    assert_eq!(found("<p>wait: printed</p>"), ["wait: printed"]);
    // Every item of section 6 has a phrase.
    for text in [
        "Add synonym hints",
        "A staged upload",
        "Request-response ingress",
        "Connection editing",
        "Propose variables from file",
        "Enter a secret entry",
        "Replace secret",
        "Remove secret",
        "A new secret",
        "Cannot store",
        "Copy address",
        "Delete them now",
        "Open date and time settings",
        "A check now button",
        "Poll now",
        "3 orders seen",
        "Replace the secret\u{2026}",
        "Make a new secret\u{2026}",
    ] {
        assert!(!found(text).is_empty(), "{text}");
    }
    // Whole words: a micron is not a cron, and "How to turn automation on" is another sentence.
    assert!(found("<p>0.4 microns, How to turn automation on</p>").is_empty());
    assert_eq!(found("<code>for_each</code>"), ["for_each"]);
    assert!(found("<p>a label for each paid order</p>").is_empty());
}

#[test]
fn planted_text_is_caught_in_a_literal_and_not_in_a_comment_or_a_test() {
    let source = "// Next run is a comment\nfn f() -> &'static str { \"Next run: soon\" }\n#[cfg(test)]\nuse std::rc::Rc;\nfn g() -> &'static str { \"Run a Cron job\" }\n#[cfg(test)]\nmod tests { fn t() { let _ = \"Test mode\"; } }";
    let hits = in_literals(source);
    let phrases: Vec<&str> = hits.iter().map(|(p, _)| *p).collect();
    assert_eq!(phrases, ["Next run", "Cron"], "{hits:?}");
    // A quote in a trailing comment does not hide the literals after it, and a comment that
    // mentions the test module does not hide the code below it.
    let tricky = "let x = 1; // say \"hi\nfn g() -> &'static str { \"Next run\" }\n// #[cfg(test)] mod tests\nfn h() -> &'static str { \"Cron\" }";
    let phrases: Vec<&str> = in_literals(tricky).iter().map(|(p, _)| *p).collect();
    assert_eq!(phrases, ["Next run", "Cron"]);
}
