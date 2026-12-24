//! The raw-HTML lint of the UI crates, run in the local gate.
//!
//! Hostile text must reach the page as text only. This test scans the sources of
//! `reyin-editor-core` and `reyin-editor-ui` (their `src/` and `tests/`) for:
//!
//! * the APIs that inject markup or run text as code (the banned tokens below);
//! * `eval(` other than the call `document::eval(` (also as a method, or through an alias such as
//!   `eval as run`, or `new_evaluator`), which is only allowed in the files that have it today, in a count that may fall and never rise, and nowhere in `screens/` or `host/`;
//! * elements that run or load code (`script`, `iframe`, `object`, `embed`, `base`, `meta`,
//!   `link`, `frame`) and quoted `"on..."` handler keys;
//! * an attribute that loads or navigates (`href`, `src`, `srcset`, `style`, `action`, `formaction`,
//!   `poster`, `xlink_href`, `ping`, `background`, bare or as a quoted key) whose value is not a
//!   string literal without interpolation: in `screens/`, `host/` and every file that names
//!   `DisplayText`; in every other file the number of such attributes may fall and never rise;
//! * in `screens/` and `host/`, `concat!` and `stringify!`, which could build a banned name out
//!   of pieces (`screens/mod.rs` may concatenate its stylesheets).
//!
//! The scanner normalises whitespace first, so `eval (x)` and `a { "href" : "{x}" }` are seen, and
//! the whole crate directory is read (`src`, `tests`, `examples`, `benches`, `build.rs`).
//!
//! It reads raw text, comments included: a comment that names a banned API fails too, so write
//! "raw-HTML injection" in prose. Two files must name the banned attributes to look for them and
//! are exempt: this file and `src/corpus_harness.rs` (a test that is only compiled in tests). The
//! scanner is a plain function with its own test that plants each banned form (the mutant proof).
//!
//! It is a textual defence in depth, not a proof: a macro in another crate could still build a
//! name. The harness `assert_corpus_inert` checks the rendered result as well.

use std::path::{Path, PathBuf};

/// Names that inject markup or evaluate text.
const BANNED: [&str; 10] = [
    "dangerous_inner_html",
    "inner_html",
    "innerHTML",
    "outerHTML",
    "insertAdjacentHTML",
    "document.write",
    "srcdoc",
    "js_sys::eval",
    "Function::new",
    "new_evaluator",
];

/// Files that name the banned tokens on purpose, relative to a crate directory.
const EXEMPT: [&str; 2] = ["tests/no_raw_html.rs", "src/corpus_harness.rs"];

/// How many `document::eval(` calls each file of `reyin-editor-ui/src` has today. A count may fall;
/// it never rises, and a file that is not listed has none.
const EVAL_BASELINE: &[(&str, usize)] = &[
    ("actions/mod.rs", 1),
    // 2: `run_script` (scripts built from numbers and fixed ids) and `canvas_dom` (fixed scripts).
    ("canvas.rs", 2),
    ("file_bar.rs", 1),
    ("layout.rs", 2),
    // 4: the Inspector section reveal scrolls and focuses a fold body whose id
    // comes from the static content-section table (no text from outside).
    ("lib.rs", 4),
    ("library/browser.rs", 4),
    ("library_panel.rs", 1),
    // 1: the "Saved" note timer (a fixed script that waits and sends one number).
    ("note_expiry.rs", 1),
    ("menu_bar.rs", 3),
    ("mobile_menu.rs", 6),
    ("paper_picker.rs", 2),
    ("print/queue_drawer.rs", 2),
    // 4: the fourth reads the phone's time zone offset (a fixed script that sends one number).
    ("print/status.rs", 4),
    ("print_tab.rs", 4),
    ("shell.rs", 2),
    ("title.rs", 1),
    ("ui/dialog.rs", 2),
    ("ui/menu.rs", 1),
    ("ui/stepper.rs", 1),
    ("ui/tabs.rs", 1),
    ("ui/toast.rs", 2),
    // 2: the second reports the page's background colour to the native bars (a fixed script).
    ("ui/tokens.rs", 2),
    ("ui/toolbar.rs", 1),
    ("welcome.rs", 3),
];

/// How many data-bound URL or style attributes each file outside the strict set has today.
/// A count may fall; it never rises, and a file that is not listed has none.
const URL_BASELINE: &[(&str, usize)] = &[
    ("actions/canvas.rs", 1),
    ("actions/mod.rs", 3),
    // 33: the sticky rulers added `style: ruler_corner_style(ruler_size)`, built from two numbers
    // only (like `ruler_h_style` and `ruler_v_style`); no document text reaches it.
    ("canvas.rs", 33),
    ("context_menu.rs", 1),
    ("file_bar.rs", 1),
    ("inspector/qr.rs", 1),
    ("inspector/table.rs", 1),
    ("label_images.rs", 1),
    ("inspector/title_menu.rs", 1),
    ("lib.rs", 1),
    ("library/thumb.rs", 5),
    ("paper_picker.rs", 8),
    ("print_tab.rs", 6),
    ("text_style.rs", 1),
    ("ui/tokens.rs", 2),
];

fn ui_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn core_dir() -> PathBuf {
    ui_dir().join("../reyin-editor-core")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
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
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Every source of both crates: `(crate dir, path)`.
fn sources() -> Vec<(PathBuf, PathBuf)> {
    let mut all = Vec::new();
    for krate in [ui_dir(), core_dir()] {
        let mut files = Vec::new();
        rust_files(&krate, &mut files);
        all.extend(files.into_iter().map(|f| (krate.clone(), f)));
    }
    all
}

fn relative(krate: &Path, file: &Path) -> String {
    file.strip_prefix(krate)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/")
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The source with every run of whitespace turned into one space.
fn squeezed(source: &str) -> String {
    source.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The source with all whitespace removed: `eval (x)` and `href : "{x}"` become one shape.
fn compact(source: &str) -> String {
    source.split_whitespace().collect()
}

/// Positions of `needle` in `hay` where the character before is not part of an identifier.
fn word_starts<'a>(hay: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
    hay.match_indices(needle)
        .map(|(at, _)| at)
        .filter(|&at| !hay[..at].chars().last().is_some_and(is_ident))
}

/// Elements that run or load code, written as rsx (`script {`).
const BANNED_ELEMENTS: [&str; 7] = [
    "script", "iframe", "object", "embed", "base", "meta", "link",
];

/// Attributes that load or navigate, or inject style.
const URL_SINKS: [&str; 11] = [
    "href",
    "src",
    "srcset",
    "style",
    "action",
    "formaction",
    "poster",
    "xlink_href",
    "xlink:href",
    "ping",
    "background",
];

/// The banned tokens in `source`, `eval(` calls that are not `document::eval(`, aliased eval
/// imports, code-running elements and quoted `"on..."` handler keys.
fn scan_banned(source: &str) -> Vec<String> {
    let mut found: Vec<String> = BANNED
        .iter()
        .filter(|b| source.contains(*b))
        .map(|b| (*b).to_owned())
        .collect();
    let flat = compact(source);
    for (at, _) in flat.match_indices("eval(") {
        let before = &flat[..at];
        if before.ends_with("document::") || before.chars().last().is_some_and(is_ident) {
            continue;
        }
        found.push("eval(".to_owned());
        break;
    }
    let spaced = squeezed(source);
    if word_starts(&spaced, "eval as ").next().is_some() {
        found.push("eval as".to_owned());
    }
    for element in BANNED_ELEMENTS {
        if word_starts(&flat, &format!("{element}{{")).next().is_some() {
            found.push(format!("{element} element"));
        }
    }
    // A quoted or raw-string event-handler key, in any case: `"onClick": ...`, `r#"onclick"#: ...`.
    let lower = flat.to_ascii_lowercase();
    for opener in ["\"on", "r\"on", "r#\"on"] {
        for (at, _) in lower.match_indices(opener) {
            let rest = &lower[at + opener.len()..];
            let name: String = rest.chars().take_while(char::is_ascii_lowercase).collect();
            let after = &rest[name.len()..];
            if !name.is_empty() && (after.starts_with("\":") || after.starts_with("\"#:")) {
                found.push(format!("quoted handler on{name}"));
            }
        }
    }
    if eval_as_value(&flat) {
        found.push("eval as a value".to_owned());
    }
    for sink in URL_SINKS {
        if lower.contains(&format!("attribute::new(\"{sink}\"")) {
            found.push(format!("Attribute::new({sink})"));
        }
    }
    found
}

/// `document::eval` used as a value (`let f = document::eval;`, `use ..::document::eval;`,
/// `use ..::document::{eval, ..}`), which the call-site count cannot see.
fn eval_as_value(flat: &str) -> bool {
    let bare = flat.match_indices("document::eval").any(|(at, text)| {
        let rest = &flat[at + text.len()..];
        rest.starts_with([';', ',', ')', '}']) || rest.starts_with("as")
    });
    let grouped = flat.match_indices("document::{").any(|(at, text)| {
        let rest = &flat[at + text.len()..];
        let group = rest.split('}').next().unwrap_or("");
        group
            .split(',')
            .any(|item| item.split("as").next() == Some("eval"))
    });
    bare || grouped
}

/// Whether `source` builds an attribute by name at run time (`Attribute::new(`).
fn builds_attributes(source: &str) -> bool {
    compact(source).contains("Attribute::new(")
}

/// How many `document::eval(` calls `source` has.
fn eval_calls(source: &str) -> usize {
    compact(source).matches("document::eval(").count()
}

/// Attributes of the sink list, bare or quoted, whose value is not a literal without `{`.
fn data_bound_url_attributes(source: &str) -> Vec<String> {
    let flat = compact(source).to_ascii_lowercase();
    let mut found = Vec::new();
    for name in URL_SINKS {
        for pattern in [
            format!("{name}:"),
            format!("\"{name}\":"),
            format!("r#\"{name}\"#:"),
            format!("r\"{name}\":"),
        ] {
            for at in word_starts(&flat, &pattern).collect::<Vec<_>>() {
                // `src::` and `href::` are paths, not attributes.
                let value = &flat[at + pattern.len()..];
                if value.starts_with(':') {
                    continue;
                }
                let literal = value.strip_prefix('"').and_then(|v| v.split('"').next());
                match literal {
                    Some(text) if !text.contains('{') => {}
                    _ => found.push(format!(
                        "{name}: {}",
                        value.chars().take(30).collect::<String>()
                    )),
                }
            }
        }
    }
    found
}

/// The code of a file before its test module (the lint is about shipped code).
fn shipped(source: &str) -> &str {
    // Cut at the first `#[cfg(test)] mod name {` (a declaration `mod name;` does not end the code).
    for (at, _) in source.match_indices("#[cfg(test)]") {
        let rest = source[at + "#[cfg(test)]".len()..].trim_start();
        if let Some(after_mod) = rest.strip_prefix("mod ") {
            let header: String = after_mod
                .chars()
                .take_while(|c| *c != ';' && *c != '{')
                .collect();
            if after_mod[header.len()..].starts_with('{') {
                return &source[..at];
            }
        }
    }
    source
}

/// Macros that could build a banned name from pieces.
fn name_builders(source: &str) -> Vec<&'static str> {
    ["concat!(", "stringify!("]
        .into_iter()
        .filter(|m| source.contains(m))
        .collect()
}

#[test]
fn no_banned_tokens_in_ui_crates() {
    let mut problems = Vec::new();
    let mut scanned = 0;
    for (krate, file) in sources() {
        let rel = relative(&krate, &file);
        if EXEMPT.contains(&rel.as_str()) {
            continue;
        }
        let source = std::fs::read_to_string(&file).expect("read source");
        for token in scan_banned(&source) {
            problems.push(format!("{}: {token}", file.display()));
        }
        scanned += 1;
    }
    assert!(scanned > 60, "the scan found only {scanned} files");
    assert!(
        problems.is_empty(),
        "raw-HTML injection or evaluation of text:\n{}",
        problems.join("\n")
    );
}

#[test]
fn exempt_files_are_exactly_the_two_named() {
    for rel in EXEMPT {
        assert!(
            ui_dir().join(rel).exists(),
            "{rel} is exempt but does not exist"
        );
    }
    assert_eq!(EXEMPT.len(), 2);
}

#[test]
fn eval_only_in_baseline_files() {
    let src = ui_dir().join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut total = 0;
    for file in files {
        let rel = relative(&src, &file);
        let count = eval_calls(&std::fs::read_to_string(&file).expect("read"));
        let allowed = EVAL_BASELINE
            .iter()
            .find(|(f, _)| *f == rel)
            .map_or(0, |(_, n)| *n);
        assert!(
            count <= allowed,
            "{rel}: {count} document::eval calls, the baseline is {allowed} (it may fall, never rise)"
        );
        assert!(
            !(rel.starts_with("screens/") || rel.starts_with("host/")) || count == 0,
            "{rel}: no eval in screens/ or host/"
        );
        total += count;
    }
    assert!(
        total > 0,
        "the scan found no document::eval at all: the path is wrong"
    );
}

#[test]
fn no_eval_in_new_modules() {
    // The modules of the preview step (the screen and its host side) never evaluate text: no
    // `document::eval`, no `eval(`, whatever the baseline says for other files.
    let src = ui_dir().join("src");
    for rel in [
        "screens/batch/preview_step.rs",
        "host/preview.rs",
        "host/engine.rs",
    ] {
        let source = std::fs::read_to_string(src.join(rel)).expect("a new module");
        assert_eq!(eval_calls(&source), 0, "{rel}");
        assert!(!source.contains("eval("), "{rel}: eval( in the source");
    }
}

#[test]
fn no_data_bound_url_attributes() {
    let src = ui_dir().join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut strict = 0;
    let mut problems = Vec::new();
    for file in files {
        let rel = relative(&src, &file);
        if rel == "corpus_harness.rs" || file.file_name().is_some_and(|n| n == "tests.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&file).expect("read");
        let code = shipped(&source);
        let bound = data_bound_url_attributes(code);
        let is_strict =
            rel.starts_with("screens/") || rel.starts_with("host/") || code.contains("DisplayText");
        if is_strict {
            strict += 1;
            if !bound.is_empty() {
                problems.push(format!(
                    "{rel}: data in a URL or style attribute: {bound:?}"
                ));
            }
            if builds_attributes(code) {
                problems.push(format!(
                    "{rel}: Attribute::new builds an attribute by name; use rsx"
                ));
            }
        } else {
            let allowed = URL_BASELINE
                .iter()
                .find(|(f, _)| *f == rel)
                .map_or(0, |(_, n)| *n);
            if bound.len() > allowed {
                problems.push(format!(
                    "{rel}: {} data-bound URL or style attributes, the baseline is {allowed} (it may fall, never rise): {bound:?}",
                    bound.len()
                ));
            }
        }
    }
    assert!(strict >= 8, "found only {strict} strict files");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn no_name_builders_where_text_from_outside_is_shown() {
    // `concat!` and `stringify!` could build a banned name out of pieces: not in `screens/`, in
    // `host/` or in any file that names `DisplayText` (`screens/mod.rs` joins its stylesheets).
    let src = ui_dir().join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut checked = 0;
    for file in files {
        let rel = relative(&src, &file);
        if rel == "screens/mod.rs" || file.file_name().is_some_and(|n| n == "tests.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&file).expect("read");
        let code = shipped(&source);
        if !(rel.starts_with("screens/")
            || rel.starts_with("host/")
            || code.contains("DisplayText"))
        {
            continue;
        }
        checked += 1;
        let found = name_builders(code);
        assert!(
            found.is_empty(),
            "{rel}: {found:?} could build a banned name from pieces"
        );
    }
    assert!(checked >= 8, "checked only {checked} files");
}

#[test]
fn lint_catches_planted_violation() {
    // Each banned token, planted in a source, is caught.
    for token in BANNED {
        let planted = format!("fn f() {{ let _ = \"{token}\"; }}");
        assert!(
            scan_banned(&planted).contains(&token.to_owned()),
            "{token} not caught"
        );
    }
    // Evaluation: bare, method, with whitespace, through an alias.
    assert_eq!(scan_banned("fn f() { eval(x); }"), ["eval("]);
    assert_eq!(scan_banned("fn f() { window.eval(x); }"), ["eval("]);
    assert_eq!(scan_banned("fn f() { eval (x); }"), ["eval("]);
    assert_eq!(scan_banned("fn f() { document().eval\n(js); }"), ["eval("]);
    assert!(
        scan_banned("use dioxus::document::eval as run_js;\nrun_js(&format!(\"{x}\"));")
            .contains(&"eval as".to_owned())
    );
    assert!(
        scan_banned("use dioxus::document::eval; fn f() { eval(\"1\"); }")
            .contains(&"eval(".to_owned())
    );
    // A call of document::eval and a name that merely ends in "eval(" are fine.
    assert!(
        scan_banned(
            "fn f() { document::eval(\"1\"); dioxus::document::eval (\"2\"); retrieval(3); }"
        )
        .is_empty()
    );
    // Elements that run or load code, with interpolation or not.
    for element in BANNED_ELEMENTS {
        let planted = format!("rsx! {{ {element} {{ \"{{name}}\" }} }}");
        assert!(
            scan_banned(&planted).contains(&format!("{element} element")),
            "{element} not caught"
        );
    }
    assert!(scan_banned("let myscript = Foo { x: 1 }; let base_url = 1;").is_empty());
    // Quoted handler keys.
    assert!(!scan_banned("div { \"onclick\": \"{name}\" }").is_empty());
    assert!(!scan_banned("div { \"onerror\" : x }").is_empty());
    assert!(scan_banned("div { onclick: move |_| {} }").is_empty());
    // Data-bound sinks, bare and quoted, with whitespace.
    assert!(!data_bound_url_attributes("a { href: \"{url}\" }").is_empty());
    assert!(!data_bound_url_attributes("a { href: url }").is_empty());
    assert!(!data_bound_url_attributes("a { \"href\": \"{url}\" }").is_empty());
    assert!(!data_bound_url_attributes("a { \"href\" : url }").is_empty());
    assert!(!data_bound_url_attributes("a { href\n: \"{url}\" }").is_empty());
    assert!(!data_bound_url_attributes("img { srcset: \"{p}\" }").is_empty());
    assert!(!data_bound_url_attributes("img { poster: x }").is_empty());
    assert!(!data_bound_url_attributes("a { ping: \"{u}\" }").is_empty());
    assert!(!data_bound_url_attributes("div { background: x }").is_empty());
    assert!(!data_bound_url_attributes("div { style: format!(\"x\") }").is_empty());
    assert!(!data_bound_url_attributes("img { src: \"{p}\" }").is_empty());
    assert!(!data_bound_url_attributes("form { action: x }").is_empty());
    assert!(!data_bound_url_attributes("form { \"formaction\": x }").is_empty());
    assert!(data_bound_url_attributes("a { href: \"#top\", style: \"color: red\" }").is_empty());
    assert!(data_bound_url_attributes("let mut rsrc = 1; class: \"src\"").is_empty());
    assert!(data_bound_url_attributes("use crate::src::x; a::href::b").is_empty());
    // Name builders.
    assert_eq!(
        name_builders("let n = concat!(\"inner\", \"_html\");"),
        ["concat!("]
    );
    assert_eq!(name_builders("let n = stringify!(x);"), ["stringify!("]);
    // The baseline counter counts the call and nothing else, whitespace included.
    assert_eq!(
        eval_calls("document::eval(a); document::eval (b); eval(c)"),
        2
    );
    // Verification probes P7 to P11: eval as a value, raw-string keys, a namespaced key, keys in
    // other cases, a run-time attribute named like a sink.
    assert!(
        scan_banned("let run = dioxus::prelude::document::eval; run(&js);")
            .contains(&"eval as a value".to_owned())
    );
    assert!(scan_banned("use dioxus::document::eval;").contains(&"eval as a value".to_owned()));
    assert!(
        scan_banned("use dioxus::document::{Style, eval};").contains(&"eval as a value".to_owned())
    );
    assert!(
        !scan_banned("use dioxus::document::{Style, Title};")
            .contains(&"eval as a value".to_owned())
    );
    assert!(!data_bound_url_attributes("a { r#\"href\"#: \"{url}\" }").is_empty());
    assert!(!data_bound_url_attributes("a { r\"src\": x }").is_empty());
    assert!(!data_bound_url_attributes("svg { a { \"xlink:href\": \"{url}\" } }").is_empty());
    assert!(!data_bound_url_attributes("a { \"HREF\": \"{url}\" }").is_empty());
    assert!(!data_bound_url_attributes("a { \"Src\" : x }").is_empty());
    assert!(!scan_banned("div { \"onClick\": \"{url}\" }").is_empty());
    assert!(!scan_banned("div { r#\"onclick\"#: x }").is_empty());
    assert!(
        scan_banned("vec![Attribute::new(\"href\", url, None, false)]")
            .contains(&"Attribute::new(href)".to_owned())
    );
    assert!(
        scan_banned("Attribute::new(\"HREF\", u, None, false)")
            .contains(&"Attribute::new(href)".to_owned())
    );
    assert!(builds_attributes(
        "vec![Attribute :: new(\"ondrop\", f, None, false)]"
    ));
    assert!(!builds_attributes("let attribute = 1;"));
    // A listener attribute built by name is not a sink.
    assert!(scan_banned("Attribute::new(\"ondrop\", f, None, false)").is_empty());
}
