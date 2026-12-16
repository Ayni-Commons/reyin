//! The page covers the whole screen of a phone or tablet (`viewport-fit=cover`), so what sits at an
//! edge must keep clear of the notch and the home indicator with `env(safe-area-inset-*)`. A desktop
//! browser reports 0 for every inset, so the web build looks the same.

const INDEX: &str = include_str!("../index.html");
const SHELL: &str = include_str!("../src/styles/shell.css");
const PRINT: &str = include_str!("../src/styles/print.css");

/// The text of the rule whose selector starts with `selector` (up to its closing brace).
fn rule<'a>(css: &'a str, selector: &str) -> &'a str {
    let start = css
        .find(&format!("\n{selector} {{"))
        .unwrap_or_else(|| panic!("no rule for {selector}"));
    let end = css[start..].find('}').expect("closed rule");
    &css[start..start + end]
}

#[test]
fn the_page_asks_to_cover_the_whole_screen() {
    let viewport = INDEX
        .lines()
        .find(|line| line.contains("name=\"viewport\""))
        .expect("a viewport meta element");
    assert!(viewport.contains("viewport-fit=cover"), "{viewport}");
}

#[test]
fn the_root_the_sheets_and_the_setup_screen_keep_clear_of_the_edges() {
    for (css, selector) in [
        (SHELL, ".app"),
        (SHELL, ".sheet"),
        (SHELL, ".sheet-rail"),
        (PRINT, "dialog.setup-screen"),
    ] {
        let body = rule(css, selector);
        for edge in ["top", "bottom"] {
            assert!(
                body.contains(&format!("safe-area-inset-{edge}")),
                "{selector} must pad for the {edge} inset: {body}"
            );
        }
    }
}

#[test]
fn the_mobile_app_serves_a_page_that_covers_the_screen() {
    let index = reyin_editor_ui::page::mobile_index();
    // One viewport element only: a second would compete with it.
    assert_eq!(index.matches("name=\"viewport\"").count(), 1, "{index}");
    assert!(index.contains("viewport-fit=cover"), "{index}");
    // The framework inserts the head and the module loader at these markers and renders into `main`.
    for marker in ["</head>", "</body>", "id=\"main\""] {
        assert!(index.contains(marker), "{marker} missing: {index}");
    }
    // The policy and the scripts of `mobile_head` still go into this page.
    assert!(
        index.find("</head>").is_some()
            && reyin_editor_ui::page::mobile_head().contains("Content-Security-Policy")
    );
}

const WELCOME: &str = include_str!("../src/styles/welcome.css");
const WORKSPACE: &str = include_str!("../src/styles/workspace.css");

#[test]
fn the_welcome_backdrop_on_a_touch_screen_reaches_every_edge() {
    // The backdrop is fixed to the screen on a touch device (the padded app root would otherwise
    // leave an uncovered edge) and pads for the insets itself, so the dialog stays clear of them.
    let start = WELCOME
        .find("@media (pointer:coarse)")
        .expect("a touch rule");
    let touch = &WELCOME[start..];
    assert!(touch.contains("position:fixed"), "{touch}");
    for edge in ["top", "right", "bottom", "left"] {
        assert!(
            touch.contains(&format!("safe-area-inset-{edge}")),
            "{edge}: {touch}"
        );
    }
}

#[test]
fn the_welcome_footer_sticks_only_on_a_touch_screen() {
    let touch = &WELCOME[WELCOME
        .find("@media (pointer:coarse)")
        .expect("a touch rule")..];
    let start = touch
        .find(r#"[data-layout="wide"]) .welcome-foot"#)
        .expect("a sticky footer rule inside the touch media query");
    let foot = &touch[start..start + touch[start..].find('}').expect("a closed rule")];
    assert!(foot.contains("position:sticky"), "{foot}");
    // Not outside the media query: a desktop browser keeps the footer in the scrolling body.
    let before = &WELCOME[..WELCOME
        .find("@media (pointer:coarse)")
        .expect("a touch rule")];
    assert!(!before.contains("position:sticky"), "{before}");
}

#[test]
fn the_welcome_backdrop_starts_below_the_top_bar() {
    // The backdrop leaves the 52 px top bar reachable; the bar's height is set in shell.css.
    let topbar = rule(SHELL, ".topbar");
    assert!(topbar.contains("height:52px"), "{topbar}");
    assert!(WELCOME.contains("env(safe-area-inset-top) + 52px"));
}

#[test]
fn the_tools_sheet_shows_when_the_rail_scrolls() {
    let start = WORKSPACE
        .find("A scroll cue for the Tools sheet")
        .expect("the scroll cue");
    let cue = &WORKSPACE[start..];
    assert!(cue.contains(".rail-sheet .rail.grouped-rail"), "{cue}");
    let height = WORKSPACE
        .lines()
        .find(|l| l.starts_with(".rail-sheet .rail.grouped-rail { max-height"))
        .expect("the sheet rail height");
    assert!(height.contains("safe-area-inset-bottom"), "{height}");
    assert!(
        cue.contains("no-repeat local") && cue.contains("no-repeat scroll"),
        "{cue}"
    );
}
