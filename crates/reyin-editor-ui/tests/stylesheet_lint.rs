//! Stylesheet hygiene: components use tokens only.
//!
//! Fails on a `var(--x)` that nothing defines, on a literal colour, and on a
//! literal font size outside `tokens.css`. No build script, no dependency.

use std::collections::HashSet;

const TOKENS: &str = include_str!("../src/styles/tokens.css");
/// Every stylesheet of `src/styles/` except the tokens: read from the folder, so a package that
/// adds a stylesheet adds no line here (and two packages never conflict on a list).
fn components() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/styles");
    let mut found: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("styles folder")
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "css"))
        .filter(|e| e.file_name() != "tokens.css")
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (
                name,
                std::fs::read_to_string(e.path()).expect("read stylesheet"),
            )
        })
        .collect();
    found.sort();
    assert!(
        found.len() >= 8,
        "expected the component stylesheets, found {}",
        found.len()
    );
    found
}

fn strip_comments(css: &str) -> String {
    let mut out = String::new();
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start..].find("*/") {
            Some(end) => rest = &rest[start + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn defined(css: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for part in strip_comments(css).split(['{', ';', '}']) {
        if let Some((name, _)) = part.split_once(':') {
            let name = name.trim();
            if name.starts_with("--") {
                set.insert(name.to_string());
            }
        }
    }
    set
}

fn is_hex_colour(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().any(|(i, &b)| {
        b == b'#'
            && bytes[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_hexdigit())
                .count()
                >= 3
    })
}

#[test]
fn every_variable_in_use_is_defined() {
    let mut known = defined(TOKENS);
    for (_, css) in components() {
        known.extend(defined(&css));
    }
    for (file, css) in components() {
        let css = strip_comments(&css);
        let mut rest = css.as_str();
        while let Some(at) = rest.find("var(") {
            rest = &rest[at + 4..];
            let end = rest.find([',', ')']).expect("closed var()");
            let name = rest[..end].trim();
            let has_fallback = rest.as_bytes()[end] == b',';
            assert!(
                known.contains(name) || has_fallback,
                "{file}: {name} is used but never defined"
            );
        }
    }
}

#[test]
fn components_use_no_literal_colours() {
    for (file, css) in components() {
        for declaration in strip_comments(&css).split([';', '{', '}']) {
            let lower = declaration.to_ascii_lowercase();
            assert!(
                !is_hex_colour(&lower)
                    && !lower.contains("rgb(")
                    && !lower.contains("rgba(")
                    && !lower.contains("hsl("),
                "{file}: literal colour in `{}`; use a token",
                declaration.trim()
            );
        }
    }
}

#[test]
fn components_use_no_literal_font_sizes() {
    for (file, css) in components() {
        for declaration in strip_comments(&css).split([';', '{', '}']) {
            let Some((property, value)) = declaration.split_once(':') else {
                continue;
            };
            let property = property.trim();
            if property == "font-size" {
                assert!(
                    !value.contains("px") && !value.contains("rem"),
                    "{file}: literal font-size `{}`",
                    value.trim()
                );
            } else if property == "font" {
                // font: weight size/line-height family. The size is the first
                // length before any slash.
                let size = value
                    .split_whitespace()
                    .find(|word| word.contains("px") || word.starts_with("var(--text-"));
                if let Some(word) = size {
                    let size = word.split('/').next().unwrap_or(word);
                    assert!(
                        !size.ends_with("px"),
                        "{file}: literal font size in `font:{}`",
                        value.trim()
                    );
                }
            }
        }
    }
}

// ---- Narrow layout of the screens -------------------------------------------------------

/// The screen sheets that carry no narrow-window rule, each with the reason (reviewed). A sheet of
/// `screens::CSS` that is not here must have an `@media (max-width` rule or a rule keyed on the
/// shell's `data-layout` attribute (narrow or compact).
const NO_NARROW_RULE: &[(&str, &str)] = &[
    (
        "screens.css",
        "one flex column with wrapping text (overflow-wrap); no fixed-width column",
    ),
    (
        "answers.css",
        "one flex column; its rows and steps wrap (flex-wrap) and every box has min-width 0",
    ),
    (
        "batch-template.css",
        "a single column of cards whose head wraps (flex-wrap); no fixed-width column",
    ),
];

/// The file names `screens::CSS` includes, read from its source.
fn screen_sheet_names() -> Vec<String> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = std::fs::read_to_string(dir.join("src/screens/mod.rs")).expect("screens/mod.rs");
    let list = &source[source.find("pub(crate) const CSS").expect("CSS list")..];
    let list = &list[..list.find(");").expect("end of the list")];
    list.split("include_str!(\"../styles/")
        .skip(1)
        .map(|part| part.split('"').next().expect("a file name").to_owned())
        .collect()
}

fn has_narrow_rule(css: &str) -> bool {
    let css = strip_comments(css);
    css.contains("@media (max-width")
        || css.contains("[data-layout=\"narrow\"")
        || css.contains("[data-layout=\"compact\"")
}

/// The web build draws the shared print-queue list (`screens::queue::QueueSection`), whose
/// classes live in `queue.css`. `screens::CSS` is native-only, so the web style must name the
/// sheet itself; a drawer with no styles is not a drawer.
#[test]
fn the_web_style_includes_the_queue_sheet() {
    let source = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
    )
    .expect("lib.rs");
    let web = &source[source
        .find("const WEB_QUEUE_CSS")
        .expect("the web queue stylesheet")..];
    assert!(
        web[..web.find(';').expect("the end of the const")]
            .contains("include_str!(\"styles/queue.css\")"),
        "the web style must include queue.css"
    );
    let queue = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/styles/queue.css"),
    )
    .expect("queue.css");
    assert!(queue.contains(".cq-"), "queue.css lost its queue classes");
}

#[test]
fn every_screen_sheet_names_its_narrow_rule() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/styles");
    let names = screen_sheet_names();
    assert!(
        names.len() >= 10,
        "the screen sheets were not found: {names:?}"
    );
    for name in &names {
        let css = std::fs::read_to_string(dir.join(name)).expect("a screen sheet");
        let exempt = NO_NARROW_RULE.iter().find(|(file, _)| file == name);
        match (has_narrow_rule(&css), exempt) {
            (true, None) | (false, Some(_)) => {}
            (false, None) => panic!(
                "{name} has no narrow-window rule: add an @media (max-width ..) rule, or a reviewed \
                 entry with its reason to NO_NARROW_RULE"
            ),
            (true, Some(_)) => panic!("{name} has a narrow rule: remove it from NO_NARROW_RULE"),
        }
    }
    for (file, reason) in NO_NARROW_RULE {
        assert!(
            names.iter().any(|n| n == file),
            "{file} is not a screen sheet"
        );
        assert!(!reason.is_empty());
    }
    // Planted: a sheet with a width rule passes, one without fails, a comment does not count.
    assert!(has_narrow_rule("@media (max-width: 640px) { .a { x: y } }"));
    assert!(has_narrow_rule(
        ":root:is([data-layout=\"narrow\"]) .a { x: y }"
    ));
    assert!(!has_narrow_rule(".a { display: flex }"));
    assert!(!has_narrow_rule(
        "/* @media (max-width: 1px) */ .a { x: y }"
    ));
}

/// iOS Safari zooms the page when a text box under 16 px takes focus. This is a stylesheet lint, not a measured computed size.
/// On touch devices the shell must size every text box, list and text area at 16 px or more.
#[test]
fn touch_inputs_are_at_least_sixteen_pixels() {
    let tokens = strip_comments(TOKENS);
    let size = tokens
        .split([';', '{', '}'])
        .find_map(|d| {
            let (name, value) = d.split_once(':')?;
            (name.trim() == "--text-input-touch").then(|| value.trim().to_string())
        })
        .expect("--text-input-touch is defined");
    let pixels: f32 = size
        .strip_suffix("px")
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("--text-input-touch must be in px, got `{size}`"));
    assert!(pixels >= 16.0, "--text-input-touch is {pixels} px");

    let shell = strip_comments(include_str!("../src/styles/shell.css"));
    let at = shell
        .find("@media (pointer:coarse)")
        .expect("a coarse-pointer block in shell.css");
    let block = &shell[at..];
    let end = block.find("}\n}").expect("the block closes") + 3;
    let block = &block[..end];
    for kind in [
        "input:not(",
        "select",
        "textarea",
        "font-size:var(--text-input-touch)",
    ] {
        assert!(block.contains(kind), "coarse block lacks `{kind}`: {block}");
    }
    assert!(
        block.contains("!important"),
        "the touch size must win over per-screen control sizes"
    );
}

/// Pinch zoom stays available: a viewport that forbids it would trade a layout bug for an
/// accessibility one.
#[test]
fn viewport_keeps_pinch_zoom() {
    let page = include_str!("../index.html");
    let tag = page
        .lines()
        .find(|l| l.contains("name=\"viewport\""))
        .expect("viewport meta tag");
    for banned in ["maximum-scale", "user-scalable", "minimum-scale"] {
        assert!(
            !tag.contains(banned),
            "viewport must not set {banned}: {tag}"
        );
    }
}

/// S26: lines drawn as backgrounds (ruler ticks, guides, the gauge) keep their own
/// system colours under forced colours, and a chosen option gets an outline. The block
/// sits in the last sheet of the editor's list and its colours are `!important`, so the
/// more specific rules of canvas.css and inspector.css cannot override it.
#[test]
fn drawn_lines_survive_forced_colours() {
    let lib = include_str!("../src/lib.rs");
    let list = lib
        .split_once("const CSS: &str = concat!(")
        .expect("the CSS list")
        .1
        .split_once(");")
        .expect("end of the list")
        .0;
    let last = list
        .lines()
        .filter_map(|l| l.split_once("styles/")?.1.split('"').next())
        .next_back()
        .expect("a last sheet");
    let css = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/styles")
            .join(last),
    )
    .expect("the last sheet");
    let (_, block) = css
        .split_once("@media (forced-colors: active)")
        .unwrap_or_else(|| panic!("no forced-colors block in {last}, the last sheet"));
    for selector in [
        ".ruler-tick",
        ".canvas-guide",
        ".canvas-snap-guide",
        ".insp-gauge",
        ".chip.on",
    ] {
        assert!(
            block.contains(selector),
            "{selector} has no forced-colors rule"
        );
    }
    assert!(block.contains("forced-color-adjust:none"));
    assert!(block.contains("CanvasText") && block.contains("Highlight"));
    assert!(
        block.contains("Highlight !important"),
        "colours must win the cascade"
    );
    // No other sheet repeats the block, which would reopen the order question.
    for (file, other) in components() {
        assert!(
            file == last || !other.contains("@media (forced-colors: active)"),
            "{file} has its own forced-colors block"
        );
    }
}
