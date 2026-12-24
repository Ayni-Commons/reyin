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
fn the_welcome_backdrop_covers_the_top_bar_and_the_status_bar() {
    // Starting the backdrop below a fixed height cut the real toolbar (which wraps into rows on a
    // phone) in half and left a strip of the page above the dimmed area. The Welcome screen has its
    // own Menu, Help and Settings buttons, so nothing behind it needs to stay reachable.
    let touch = &WELCOME[WELCOME
        .find("@media (pointer:coarse)")
        .expect("a touch rule")..];
    let start = touch.find("  .welcome {").expect("the backdrop rule");
    let backdrop = &touch[start..start + touch[start..].find('}').expect("a closed rule")];
    assert!(backdrop.contains("top:0"), "{backdrop}");
    assert!(!backdrop.contains("52px"), "{backdrop}");
    // The dialog itself still keeps clear of the top inset.
    assert!(backdrop.contains("safe-area-inset-top"), "{backdrop}");
    assert!(
        touch.contains(r#"[data-layout="compact"]) .welcome { padding:env(safe-area-inset-top)"#),
        "{touch}"
    );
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

#[test]
fn the_pinned_print_footer_sits_flush_with_the_bottom_of_the_scroll_box() {
    // A sticky `bottom` is measured from the scroll box's content edge, so a page with padding left a
    // strip below the pinned footer where the scrolling content showed. The footer therefore
    // pulls down by exactly the padding of the page it sits in (the Welcome footer does the same).
    let page = &SHELL[SHELL
        .find(r#"[data-layout="compact"]) .app .page {"#)
        .expect("the phone page rule")..];
    let padding = page[page.find("padding:").expect("a padding")..]
        .split(';')
        .next()
        .and_then(|p| p.strip_prefix("padding:"))
        .expect("the padding value");
    let footer = |selector: &str| {
        let start = PRINT.find(selector).expect("a footer rule");
        let body = &PRINT[start..start + PRINT[start..].find('}').expect("closed")];
        body.split("bottom:")
            .nth(1)
            .expect("a bottom")
            .split(';')
            .next()
            .expect("a value")
            .trim()
            .to_string()
    };
    assert_eq!(
        footer(r#"[data-layout="compact"]) .print-one-bottom {"#),
        format!("calc(-1 * {padding})")
    );
    // Between 820 and 900 px the page keeps the wide padding.
    assert_eq!(
        footer("  .print-one-bottom { position:sticky;"),
        "calc(-1 * var(--page-pad))"
    );
}

#[test]
fn the_dock_arrow_has_its_own_gutter_on_a_touch_screen() {
    // The arrow sits on the canvas's right edge; the label, centred and fitted to the canvas, ran
    // under it. On a touch screen the stage keeps a gutter as wide as the arrow, so the canvas
    // (and the fit zoom) never reach it. A desktop window is left as it was.
    let arrow = rule(WORKSPACE, ".right-dock-toggle");
    let width = arrow
        .split("min-width:")
        .nth(1)
        .and_then(|v| v.split(';').next())
        .expect("the arrow's width");
    let start = WORKSPACE
        .find("@media (pointer:coarse)")
        .expect("a touch rule");
    let touch = &WORKSPACE[start..start + WORKSPACE[start..].find("\n}").expect("closed")];
    assert!(
        touch.contains(&format!(
            ".canvas-stage:has(> .right-dock-toggle) {{ padding-right:{width};"
        )),
        "{touch}"
    );
}

const HOST: &str = include_str!("../../../packaging/android/ReyinHost/Host.kt");
const TOKENS: &str = include_str!("../src/styles/tokens.css");

#[test]
fn the_android_host_keeps_the_page_clear_of_the_bars_and_the_keyboard() {
    // The page cannot see the keyboard, so the host shrinks the web view's own layout: the content
    // frame takes the system bars, the cutout and the keyboard as padding and consumes the insets.
    for part in [
        "Type.systemBars()",
        "Type.displayCutout()",
        "Type.ime()",
        "setPadding(",
        "WindowInsetsCompat.CONSUMED",
        "isAppearanceLightStatusBars = light",
        "isAppearanceLightNavigationBars = light",
    ] {
        assert!(HOST.contains(part), "Host.kt lacks {part}");
    }
    // Nothing about the sizes goes to the page: no script, no JavaScript interface, no page load.
    for never in [
        "evaluateJavascript",
        "addJavascriptInterface",
        "loadUrl",
        "postWebMessage",
    ] {
        assert!(!HOST.contains(never), "Host.kt must not use {never}");
    }
}

#[test]
fn the_bars_follow_the_colour_the_page_reports_and_pick_icons_that_read_on_it() {
    // The page's theme can be dark on a light phone (the app's own Dark) or follow a dark phone,
    // so the host paints the bars with the page's own colour. A light colour gets dark icons and
    // a dark colour light ones; a value that is not a colour is ignored.
    for part in [
        "\"bars\" ->",
        "fun paint(",
        "barColourFrom(rgb) ?: return",
        "val light = lightBackground(colour)",
    ] {
        assert!(HOST.contains(part), "Host.kt lacks {part}");
    }
    // What a colour is and what reads on it is plain Kotlin with JVM tests (`BarColour.kt`); the
    // host must apply the colour at the start and again on each report, or the bars stay as they were.
    assert_eq!(
        HOST.matches("apply(shown)").count(),
        2,
        "the bars are painted at the start and on each report"
    );
}

#[test]
fn the_bars_watch_waits_for_the_content_frame_by_itself() {
    // The first request comes at launch, before the window has its content frame. Waiting for "the
    // next request" would leave the page under the bars until the person opened or saved something,
    // so the watch polls the main looper (as the page guard does) until the frame is there.
    let from_bars = &HOST[HOST
        .find("private object SystemBars")
        .expect("the SystemBars object")..];
    let bars = &from_bars[..from_bars
        .find("private object Alert")
        .expect("the next object")];
    assert!(bars.contains("postDelayed"), "no retry: {bars}");
    assert!(
        !bars.contains("next request"),
        "the watch must not wait for another request: {bars}"
    );
    // It stops only when the activity is gone, and then the flag is cleared for the next activity.
    assert!(bars.contains("watching.set(false)"), "{bars}");
}

#[test]
fn the_bars_are_painted_in_the_paper_colour_of_the_page() {
    // The padding shows the window background; it is the page's paper colour so the bars and the
    // page read as one surface, with dark icons on it whichever theme the page draws.
    let paper = TOKENS
        .lines()
        .find_map(|l| l.trim().strip_prefix("--p-paper:"))
        .map(|v| {
            v.trim()
                .trim_end_matches(';')
                .trim_start_matches('#')
                .to_ascii_uppercase()
        })
        .expect("--p-paper in tokens.css");
    let host = HOST
        .lines()
        .find_map(|l| l.split("const val PAPER = 0xFF").nth(1))
        .map(|v| v.split('.').next().unwrap_or("").to_ascii_uppercase())
        .expect("PAPER in Host.kt");
    assert_eq!(host, paper);
}
