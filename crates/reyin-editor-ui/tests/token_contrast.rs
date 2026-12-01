//! WCAG contrast checks for the Ink & Paper tokens.
//!
//! Reads the token CSS, resolves semantic aliases to primitive hex values and
//! checks the declared text and UI-boundary pairs. No build script and no new
//! dependency: this is a normal integration test.

use std::collections::HashMap;

const TOKENS: &str = include_str!("../src/styles/tokens.css");

fn block(source: &str, opener: &str) -> String {
    let start = source.find(opener).expect("token block exists") + opener.len();
    let mut depth = 1usize;
    let mut end = start;
    for (offset, ch) in source[start..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = start + offset;
                    break;
                }
            }
            _ => {}
        }
    }
    source[start..end].to_string()
}

fn declarations(source: &str) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    for declaration in source.split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.starts_with("--") {
            vars.insert(name.to_string(), value.trim().to_string());
        }
    }
    vars
}

fn resolve(
    name: &str,
    vars: &HashMap<String, String>,
    primitives: &HashMap<String, String>,
) -> String {
    let Some(value) = vars.get(name) else {
        panic!("missing token {name}");
    };
    let value = value.trim();
    if let Some(inner) = value.strip_prefix("var(").and_then(|v| v.strip_suffix(')')) {
        let inner = inner.split(',').next().unwrap_or(inner).trim();
        return resolve(inner, vars, primitives);
    }
    if value.starts_with('#') {
        return value.to_string();
    }
    if let Some(primitive) = primitives.get(value) {
        return primitive.clone();
    }
    panic!("token {name} has unresolved value {value}");
}

fn rgb(hex: &str) -> (f64, f64, f64) {
    let h = hex.trim_start_matches('#');
    assert_eq!(h.len(), 6, "expected six-digit hex, got {hex}");
    let channel = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).expect("hex") as f64 / 255.0;
    (channel(0), channel(2), channel(4))
}

fn luminance(hex: &str) -> f64 {
    let linear = |c: f64| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = rgb(hex);
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn contrast(a: &str, b: &str) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

struct Palette {
    vars: HashMap<String, String>,
    primitives: HashMap<String, String>,
}

impl Palette {
    fn color(&self, token: &str) -> String {
        resolve(token, &self.vars, &self.primitives)
    }
}

fn palettes() -> (Palette, Palette) {
    let root = block(TOKENS, ":root {");
    let dark = block(TOKENS, "[data-theme=\"dark\"] {");
    let primitives = declarations(&root);
    let light = Palette {
        vars: declarations(&root),
        primitives: primitives.clone(),
    };
    let mut dark_vars = declarations(&root);
    dark_vars.extend(declarations(&dark));
    let dark = Palette {
        vars: dark_vars,
        primitives,
    };
    (light, dark)
}

fn assert_pairs(palette: &Palette, theme: &str) {
    let text_pairs = [
        ("--text-primary", "--surface-page"),
        ("--text-primary", "--surface-panel"),
        ("--text-secondary", "--surface-page"),
        ("--text-secondary", "--surface-panel"),
        ("--text-on-accent", "--action-primary"),
        ("--status-success", "--surface-page"),
        ("--status-danger", "--surface-page"),
        ("--status-warning", "--surface-page"),
        // Selected and raised surfaces now carry text (rail/tool/theme labels,
        // toast action) and must meet the same text threshold.
        ("--text-primary", "--surface-selected"),
        ("--text-primary", "--surface-raised"),
        // The batch and automation shells put their notes on the quiet surface.
        ("--text-primary", "--surface-quiet"),
        ("--text-secondary", "--surface-raised"),
        ("--text-on-accent", "--status-success"),
        ("--status-success", "--surface-raised"),
        ("--status-danger", "--surface-raised"),
        ("--status-warning", "--surface-raised"),
    ];
    for (fg, bg) in text_pairs {
        let c = contrast(&palette.color(fg), &palette.color(bg));
        assert!(
            c >= 4.5,
            "{theme}: {fg} on {bg} is {c:.2}:1, expected at least 4.5:1"
        );
    }

    let boundary_pairs = [
        ("--border-control", "--surface-panel"),
        ("--border-control", "--surface-raised"),
        ("--focus-ring", "--surface-panel"),
        ("--focus-ring", "--surface-selected"),
    ];
    for (fg, bg) in boundary_pairs {
        let c = contrast(&palette.color(fg), &palette.color(bg));
        assert!(
            c >= 3.0,
            "{theme}: {fg} on {bg} is {c:.2}:1, expected at least 3:1"
        );
    }
}

#[test]
fn light_and_dark_text_pairs_meet_wcag() {
    let (light, dark) = palettes();
    assert_pairs(&light, "light");
    assert_pairs(&dark, "dark");
}

/// The accent is a border/fill role, never text on a selected surface (the
/// measured ratio there is 4.22:1 light / 4.31:1 dark, below the text
/// threshold). Selected labels use --text-primary; this guard keeps that true
/// in the CSS files.
#[test]
fn the_accent_is_not_used_as_text_on_a_selected_surface() {
    let files = [
        include_str!("../src/styles/shell.css"),
        include_str!("../src/styles/inspector.css"),
        include_str!("../src/styles/library.css"),
        include_str!("../src/styles/print.css"),
    ];
    // A border-color is not a text colour; only a standalone color declaration
    // counts (the character before "color:" must not be '-', e.g. border-color).
    fn accent_is_text(line: &str) -> bool {
        let needle = "color:var(--action-primary)";
        let mut from = 0;
        while let Some(pos) = line[from..].find(needle) {
            let at = from + pos;
            if !line[..at].trim_end().ends_with('-') {
                return true;
            }
            from = at + needle.len();
        }
        false
    }
    for css in files {
        for line in css.lines() {
            if line.contains("--surface-selected") {
                assert!(
                    !accent_is_text(line),
                    "selected surfaces must use text-primary for text: {line}"
                );
            }
        }
    }
}

#[test]
fn canvas_stays_light() {
    let (light, dark) = palettes();
    assert_eq!(light.color("--canvas-surface"), "#FFFFFF");
    assert_eq!(dark.color("--canvas-surface"), "#FFFFFF");
    assert_eq!(light.color("--canvas-ink"), "#20241F");
    assert_eq!(dark.color("--canvas-ink"), "#20241F");
}

// ---- Dark styles ----------------------------------------------------------
// Graphite is the default dark palette; Midnight, Warm charcoal and Ink green
// are optional overrides keyed by data-dark-style. Every style must keep the
// The design palette checks these ratios (text 4.5:1, non-text 3:1), so a later edit cannot
// break contrast. The explicit and the prefers-color-scheme blocks must agree.

const STYLES: [(&str, Option<&str>); 4] = [
    ("graphite", None),
    ("midnight", Some("midnight")),
    ("charcoal", Some("charcoal")),
    ("ink", Some("ink")),
];

fn style_palette(attr: Option<&str>) -> Palette {
    let root = block(TOKENS, ":root {");
    let primitives = declarations(&root);
    let mut vars = declarations(&root);
    vars.extend(declarations(&block(TOKENS, "[data-theme=\"dark\"] {")));
    if let Some(attr) = attr {
        let opener = format!("[data-theme=\"dark\"][data-dark-style=\"{attr}\"] {{");
        vars.extend(declarations(&block(TOKENS, &opener)));
    }
    Palette { vars, primitives }
}

#[test]
fn every_dark_style_meets_the_design_hub_contrast_checks() {
    // (foreground, background, minimum): the CHECKS list of the palette tool.
    let checks = [
        ("--text-primary", "--surface-panel", 4.5),
        ("--text-primary", "--surface-page", 4.5),
        ("--text-primary", "--surface-raised", 4.5),
        ("--text-secondary", "--surface-panel", 4.5),
        ("--text-secondary", "--surface-workspace", 4.5),
        ("--text-secondary", "--surface-raised", 4.5),
        ("--text-on-accent", "--action-primary", 4.5),
        ("--text-on-accent", "--action-primary-hover", 4.5),
        ("--action-primary", "--surface-panel", 3.0),
        ("--focus-ring", "--surface-panel", 3.0),
        ("--border-control", "--surface-panel", 3.0),
        ("--status-success", "--surface-panel", 4.5),
        ("--status-danger", "--surface-panel", 4.5),
        ("--status-warning", "--surface-panel", 4.5),
        ("--text-primary", "--surface-selected", 4.5),
    ];
    for (name, attr) in STYLES {
        let palette = style_palette(attr);
        for (fg, bg, min) in checks {
            let c = contrast(&palette.color(fg), &palette.color(bg));
            assert!(
                c >= min,
                "{name}: {fg} on {bg} is {c:.2}:1, expected at least {min}:1"
            );
        }
        assert_pairs(&palette, name);
        assert_eq!(
            palette.color("--canvas-surface"),
            "#FFFFFF",
            "{name}: canvas stays white"
        );
    }
}

#[test]
fn media_query_blocks_match_the_explicit_dark_blocks() {
    let normalise = |text: &str| {
        let mut vars: Vec<_> = declarations(text).into_iter().collect();
        vars.sort();
        vars
    };
    let media = block(TOKENS, "@media (prefers-color-scheme: dark) {");
    assert_eq!(
        normalise(&block(TOKENS, "[data-theme=\"dark\"] {")),
        normalise(&block(&media, ":root:not([data-theme=\"light\"]) {")),
        "graphite"
    );
    for (name, attr) in STYLES {
        let Some(attr) = attr else { continue };
        let explicit = block(
            TOKENS,
            &format!("[data-theme=\"dark\"][data-dark-style=\"{attr}\"] {{"),
        );
        let media_block = block(
            TOKENS,
            &format!(":root:not([data-theme=\"light\"])[data-dark-style=\"{attr}\"] {{"),
        );
        assert_eq!(normalise(&explicit), normalise(&media_block), "{name}");
    }
}

#[test]
fn graphite_is_the_default_dark_and_ink_keeps_the_old_values() {
    let graphite = style_palette(None);
    assert_eq!(graphite.color("--surface-page"), "#16171A");
    assert_eq!(
        style_palette(Some("ink")).color("--surface-page"),
        "#20241F"
    );
}

// ---- The screens -------------------------------------------------------------------------

/// The stylesheets of the Batch and Automations screens: the files `screens::CSS` includes, read
/// from its source so a package that adds a sheet there is checked without a line here.
fn screen_sheets() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = std::fs::read_to_string(dir.join("src/screens/mod.rs")).expect("screens/mod.rs");
    let list = &source[source.find("pub(crate) const CSS").expect("CSS list")..];
    let list = &list[..list.find(");").expect("end of the list")];
    let mut sheets = Vec::new();
    for part in list.split("include_str!(\"../styles/").skip(1) {
        let name = part.split('"').next().expect("a file name");
        let css = std::fs::read_to_string(dir.join("src/styles").join(name)).expect("a sheet");
        sheets.push((name.to_owned(), css));
    }
    sheets
}

/// The `(selector, [(property, value)])` rules of `css`, at any depth of `@media`, comments out.
fn rules(css: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut clean = String::new();
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        clean.push_str(&rest[..start]);
        rest = rest[start..]
            .find("*/")
            .map_or("", |end| &rest[start + end + 2..]);
    }
    clean.push_str(rest);
    let mut found = Vec::new();
    let mut head = String::new();
    let mut body = String::new();
    let mut inside = false;
    for c in clean.chars() {
        match c {
            // An `@media (..) {` opener starts a block of rules, not a rule.
            '{' if !inside && head.trim_start().starts_with('@') => head.clear(),
            '{' if !inside => inside = true,
            '{' => {} // rules do not nest in these sheets
            '}' if inside => {
                inside = false;
                let declarations = body
                    .split(';')
                    .filter_map(|d| d.split_once(':'))
                    .map(|(p, v)| (p.trim().to_owned(), v.trim().to_owned()))
                    .collect();
                let selector = head.trim().to_owned();
                found.push((selector, declarations));
                head.clear();
                body.clear();
            }
            '}' => head.clear(), // the closing brace of an @media block
            c if inside => body.push(c),
            c => head.push(c),
        }
    }
    found
}

/// The token a `color:` or `background:` value names, if it is exactly one `var(--x)`.
fn token_of(value: &str) -> Option<String> {
    let inner = value.trim().strip_prefix("var(")?.strip_suffix(')')?;
    let name = inner.split(',').next()?.trim();
    name.starts_with("--").then(|| name.to_owned())
}

/// Every text colour of `css` against the background it is set with, or against every surface a
/// screen sits on when the rule sets none. What fails, as `file selector: fg on bg is n:1`.
fn screen_contrast_failures(file: &str, css: &str, palette: &Palette) -> Vec<String> {
    // The surfaces a screen sits on. `--surface-quiet` is a card or note background a rule names
    // itself (it is checked then); a rule that names none is not assumed to sit on it, because
    // `--text-secondary` on `--surface-quiet` is 4.40:1 in the light theme (a token pair, reported
    // to the owner of the tokens, not a screen rule).
    const SURFACES: [&str; 3] = ["--surface-page", "--surface-panel", "--surface-raised"];
    let mut failures = Vec::new();
    for (selector, declarations) in rules(css) {
        let value = |name: &str| {
            declarations
                .iter()
                .rev()
                .find(|(p, _)| p == name)
                .map(|(_, v)| v.as_str())
        };
        let Some(fg) = value("color").and_then(token_of) else {
            continue;
        };
        let background = value("background")
            .or_else(|| value("background-color"))
            .and_then(token_of);
        let against: Vec<String> = match background {
            Some(bg) => vec![bg],
            None => SURFACES.iter().map(|s| (*s).to_owned()).collect(),
        };
        for bg in against {
            let c = contrast(&palette.color(&fg), &palette.color(&bg));
            if c < 4.5 {
                failures.push(format!("{file} {selector}: {fg} on {bg} is {c:.2}:1"));
            }
        }
    }
    failures
}

#[test]
fn screen_text_pairs_meet_wcag_in_both_themes() {
    let sheets = screen_sheets();
    assert!(sheets.len() >= 10, "the screen sheets were not found");
    let (light, dark) = palettes();
    let mut failures = Vec::new();
    for (theme, palette) in [("light", &light), ("dark", &dark)] {
        for (file, css) in &sheets {
            for failure in screen_contrast_failures(file, css, palette) {
                failures.push(format!("{theme}: {failure}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The text tokens and the surface tokens the screen sheets use (`color` and `background` set to one
/// token), so every text token is checked on every surface a screen puts under text.
fn screen_tokens(css: &str) -> (Vec<String>, Vec<String>) {
    let mut text = Vec::new();
    let mut surfaces = Vec::new();
    for (_, declarations) in rules(css) {
        for (property, value) in &declarations {
            let Some(token) = token_of(value) else {
                continue;
            };
            let list = match property.as_str() {
                "color" if token.starts_with("--text-") || token.starts_with("--status-") => {
                    &mut text
                }
                "background" | "background-color" if token.starts_with("--surface-") => {
                    &mut surfaces
                }
                _ => continue,
            };
            if !list.contains(&token) {
                list.push(token);
            }
        }
    }
    (text, surfaces)
}

#[test]
fn every_text_token_the_screens_use_meets_aa_on_every_surface_they_use() {
    // Beyond each rule's own pair: a note may be placed in any card, so `--text-secondary` is
    // checked on `--surface-quiet` too (it was 4.40:1 in the light theme before it was fixed).
    let mut text = Vec::new();
    let mut surfaces = vec!["--surface-page".to_owned(), "--surface-panel".to_owned()];
    for (_, css) in screen_sheets() {
        let (t, s) = screen_tokens(&css);
        for token in t {
            if !text.contains(&token) {
                text.push(token);
            }
        }
        for token in s {
            if !surfaces.contains(&token) {
                surfaces.push(token);
            }
        }
    }
    assert!(
        text.len() >= 2 && surfaces.len() >= 3,
        "{text:?} {surfaces:?}"
    );
    let (light, dark) = palettes();
    let mut failures = Vec::new();
    for (theme, palette) in [("light", &light), ("dark", &dark)] {
        for fg in &text {
            for bg in &surfaces {
                let c = contrast(&palette.color(fg), &palette.color(bg));
                if c < 4.5 {
                    failures.push(format!("{theme}: {fg} on {bg} is {c:.2}:1"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_screen_contrast_scan_sees_a_planted_low_contrast_pair() {
    let (light, _) = palettes();
    // A rule with its own background, and one that sets none (checked on every surface).
    let own = ".x { color: var(--border-subtle); background: var(--surface-panel); }";
    assert_eq!(screen_contrast_failures("t.css", own, &light).len(), 1);
    let none = "@media (max-width: 640px) { .y { color: var(--border-subtle); } }";
    assert!(!screen_contrast_failures("t.css", none, &light).is_empty());
    let fine = ".z { color: var(--text-primary); background: var(--surface-panel); border-color: var(--border-subtle); }";
    assert!(screen_contrast_failures("t.css", fine, &light).is_empty());
    assert_eq!(rules(none)[0].0, ".y");
}

// ---- Popups and native option lists ---------------------------------------------------------------
// A popup that inherits the page behind it makes its option labels unreadable
// (transparent dropdowns). The popup list must paint an opaque surface token and its text, and the
// native <select> list must name both colours so the OS cannot inherit a transparent popup.

/// Every component stylesheet (the tokens excluded), read from the folder.
fn component_sheets() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/styles");
    let mut found: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("styles folder")
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "css"))
        .filter(|e| e.file_name() != "tokens.css")
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let css = std::fs::read_to_string(e.path()).expect("read stylesheet");
            (name, css)
        })
        .collect();
    found.sort();
    assert!(found.len() >= 8, "expected the component stylesheets");
    found
}

/// The surfaces the editor draws as popups. Each must paint both an opaque surface and its
/// text colour; the native option list is included.
const REQUIRED_POPUP_SURFACES: [&str; 6] = [
    ".menu-list",
    "option",
    ".context-menu",
    ".zoom-menu-body",
    ".paper-menu-body",
    ".mobile-menu",
];

/// Wrappers that only place a popup. They may paint nothing, but never a transparent or literal
/// background that would replace the list surface.
const PLACEMENT_ONLY_POPUPS: [&str; 2] = [".dropdown", ".insp-title-menu-pop"];

/// What a popup rule gets wrong. Empty when the rule keeps the invariant.
fn popup_rule_failures(
    file: &str,
    selector: &str,
    declarations: &[(String, String)],
) -> Vec<String> {
    let value = |name: &str| {
        declarations
            .iter()
            .rev()
            .find(|(p, _)| p == name)
            .map(|(_, v)| v.as_str())
    };
    let mut failures = Vec::new();
    let required = REQUIRED_POPUP_SURFACES.contains(&selector);
    let background = value("background").or_else(|| value("background-color"));
    match background.and_then(token_of) {
        Some(token) if token.starts_with("--surface-") => {}
        Some(token) => failures.push(format!(
            "{file} {selector}: background {token} is not a surface token"
        )),
        None if background.is_some() && background != Some("none") => failures.push(format!(
            "{file} {selector}: transparent or literal background `{}`",
            background.unwrap_or_default()
        )),
        None if required => failures.push(format!(
            "{file} {selector}: no opaque surface, so the page shows through"
        )),
        None => {}
    }
    if required {
        match value("color").and_then(token_of) {
            Some(token) if token.starts_with("--text-") => {}
            Some(token) => failures.push(format!(
                "{file} {selector}: text colour {token} is not a text token"
            )),
            None => failures.push(format!(
                "{file} {selector}: no text colour, so the text is inherited"
            )),
        }
    }
    if selector == ".menu-list" {
        if value("max-height").is_none() {
            failures.push(format!(
                "{file} {selector}: no max-height, so a tall menu is clipped by its container"
            ));
        }
        if !value("overflow-y").is_some_and(|overflow| overflow == "auto" || overflow == "scroll") {
            failures.push(format!(
                "{file} {selector}: no scrolling, so a tall menu cannot reach its last rows"
            ));
        }
    }
    if selector == ".menu-item" {
        if let Some(color) = value("color")
            && !token_of(color).is_some_and(|token| token.starts_with("--text-"))
        {
            failures.push(format!(
                "{file} {selector}: text colour `{color}` is not a text token"
            ));
        }
        if let Some(opacity) = value("opacity")
            && !opacity.parse::<f64>().is_ok_and(|value| value >= 1.0)
        {
            failures.push(format!(
                "{file} {selector}: opacity {opacity} fades the option text"
            ));
        }
        if value("outline").is_some_and(|outline| outline.contains("none") || outline == "0") {
            failures.push(format!(
                "{file} {selector}: removes the keyboard focus ring"
            ));
        }
    }
    failures
}

/// The failures of a whole stylesheet: one per popup rule that breaks the invariant.
fn popup_failures(file: &str, css: &str) -> Vec<String> {
    let mut failures = Vec::new();
    for (selector, declarations) in rules(css) {
        if REQUIRED_POPUP_SURFACES.contains(&selector.as_str())
            || PLACEMENT_ONLY_POPUPS.contains(&selector.as_str())
            || selector == ".menu-item"
        {
            failures.extend(popup_rule_failures(file, &selector, &declarations));
        }
    }
    failures
}

#[test]
fn menu_and_option_popups_paint_an_opaque_readable_surface() {
    let sheets = component_sheets();
    let mut failures = Vec::new();
    // The last rule for each required selector wins, like the cascade.
    let mut painted: Vec<(String, String, String)> = Vec::new();
    for (file, css) in &sheets {
        failures.extend(popup_failures(file, css));
        for (selector, declarations) in rules(css) {
            if !REQUIRED_POPUP_SURFACES.contains(&selector.as_str()) {
                continue;
            }
            let value = |name: &str| {
                declarations
                    .iter()
                    .rev()
                    .find(|(p, _)| p == name)
                    .map(|(_, v)| v.as_str())
                    .unwrap_or_default()
            };
            let pair = (
                selector.clone(),
                value("background").to_string(),
                value("color").to_string(),
            );
            painted.retain(|(s, _, _)| s != &selector);
            painted.push(pair);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(
        painted.len() >= REQUIRED_POPUP_SURFACES.len(),
        "some popup surfaces have no rule: {painted:?}"
    );

    // Every required popup surface names a surface and a text token, and the pair meets AA in
    // light and in every dark style.
    let (light, _) = palettes();
    let mut themes = vec![("light", light)];
    for (name, attr) in STYLES {
        themes.push((name, style_palette(attr)));
    }
    for selector in REQUIRED_POPUP_SURFACES {
        let (_, background, color) = painted
            .iter()
            .find(|(s, _, _)| s == selector)
            .unwrap_or_else(|| panic!("{selector} has no surface rule"));
        let background = token_of(background)
            .unwrap_or_else(|| panic!("{selector} background is not one token"));
        let color = token_of(color).unwrap_or_else(|| panic!("{selector} colour is not one token"));
        for (theme, palette) in &themes {
            let c = contrast(&palette.color(&color), &palette.color(&background));
            assert!(
                c >= 4.5,
                "{theme}: {selector} text {color} on {background} is {c:.2}:1"
            );
        }
    }

    // The keyboard focus ring stays visible on menu items: the global rule uses the ring token.
    let shell = include_str!("../src/styles/shell.css");
    let focus = rules(shell)
        .into_iter()
        .find(|(selector, _)| selector == ":focus-visible")
        .expect("the global :focus-visible ring");
    let outline = focus
        .1
        .iter()
        .find(|(property, _)| property == "outline")
        .map(|(_, value)| value.as_str())
        .expect("the outline declaration");
    assert!(
        outline.contains("var(--focus-ring)"),
        "the focus ring must use the token: {outline}"
    );

    // Planted cases: each way a popup can become unreadable is caught, and the valid shape passes.
    assert!(!popup_failures(
        "planted.css",
        ".menu-list { background: transparent; color: var(--text-primary); max-height: 70vh; overflow-y: auto; }"
    )
    .is_empty());
    assert!(
        !popup_failures(
            "planted.css",
            ".menu-list { background: var(--surface-panel); color: var(--text-primary); }"
        )
        .is_empty()
    );
    assert!(
        !popup_failures(
            "planted.css",
            ".context-menu { background: var(--surface-panel); }"
        )
        .is_empty()
    );
    assert!(!popup_failures("planted.css", ".menu-item { outline: none; }").is_empty());
    assert!(!popup_failures("planted.css", ".menu-item { color: transparent; }").is_empty());
    assert!(!popup_failures("planted.css", ".menu-item { opacity: 0.2; }").is_empty());
    assert!(!popup_failures("planted.css", ".dropdown { background: transparent; }").is_empty());
    assert!(popup_failures(
        "ok.css",
        ".menu-list { background: var(--surface-panel); color: var(--text-primary); max-height: 70vh; overflow-y: auto; } .menu-item { color: var(--text-primary); opacity: 1; }"
    )
    .is_empty());
}
