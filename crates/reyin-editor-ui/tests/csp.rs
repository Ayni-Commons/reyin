//! The content security policy of the desktop page. It must not claim more than it
//! enforces: the open directives are recorded and asserted equal to what the docs say.
//!
//! The first version of this test asserted a policy the framework cannot run under (no
//! `'unsafe-eval'`, no loopback WebSocket); the framework's edit channel is
//! `ws://127.0.0.1:<random port>` and `document::eval` runs `new AsyncFunction`, so both are listed.

use reyin_editor_ui::page::{
    CSP, INPUT_ECHO_GUARD, SCRIPT_SRC, TOUCH_FOCUS, csp_meta, mobile_head,
};

fn directive(name: &str) -> Option<&'static str> {
    CSP.split(';')
        .map(str::trim)
        .find_map(|d| d.strip_prefix(name))
        .map(str::trim)
}

#[test]
fn policy_is_strict() {
    // No bare wildcard source; the one port wildcard is the loopback edit channel.
    for source in CSP.split([';', ' ']).filter(|s| s.contains('*')) {
        assert_eq!(source, "ws://127.0.0.1:*", "unexpected wildcard {source}");
    }
    assert_eq!(directive("default-src"), Some("'none'"));
    for name in ["object-src", "frame-src", "base-uri", "form-action"] {
        assert_eq!(directive(name), Some("'none'"), "{name}");
    }
    assert_eq!(directive("img-src"), Some("data:"));
    // `connect-src` names the app's own scheme and the loopback edit channel, nothing external.
    let connect = directive("connect-src").expect("connect-src");
    for source in connect.split_whitespace() {
        assert!(
            matches!(
                source,
                "'self'"
                    | "dioxus:"
                    | "http://dioxus.index.html"
                    | "https://dioxus.index.html"
                    | "ws://127.0.0.1:*"
            ),
            "unexpected connect-src source {source}"
        );
    }
    assert!(
        connect.contains("ws://127.0.0.1:*"),
        "the framework's edit WebSocket must be allowed or the page stays empty"
    );
}

#[test]
fn open_directives_are_recorded_and_documented() {
    // `script-src` is the one open directive: inline (the framework's loader) and eval (its
    // `document::eval`). Nothing else may carry either keyword.
    assert_eq!(directive("script-src"), Some(SCRIPT_SRC));
    assert_eq!(SCRIPT_SRC, "'unsafe-inline' 'unsafe-eval'");
    assert_eq!(CSP.matches("'unsafe-eval'").count(), 1);
    assert_eq!(directive("style-src"), Some("'unsafe-inline'"));
    let docs = include_str!("../src/page.rs");
    assert!(
        docs.contains("What it does not block"),
        "the docs must say what the policy does not block"
    );
    for open in ["Inline script", "`eval`", "navigation", "IPC"] {
        assert!(docs.contains(open), "the docs do not mention {open}");
    }
}

#[test]
fn the_meta_element_carries_exactly_one_well_formed_policy() {
    let meta = csp_meta();
    assert_eq!(meta.matches("Content-Security-Policy").count(), 1);
    assert!(meta.starts_with("<meta ") && meta.ends_with('>'));
    // The policy sits inside a double-quoted attribute: it must not hold a double quote or `>`.
    assert!(!CSP.contains(['"', '>', '<']));
    assert_eq!(meta.matches('"').count(), 4);
}

#[test]
fn the_mobile_head_is_the_policy_then_two_fixed_scripts() {
    let head = mobile_head();
    assert!(head.starts_with(&csp_meta()), "the policy comes first");
    let scripts = head.strip_prefix(&csp_meta()).expect("policy first");
    assert_eq!(
        scripts,
        format!("<script>{INPUT_ECHO_GUARD}</script><script>{TOUCH_FOCUS}</script>")
    );
    for text in [INPUT_ECHO_GUARD, TOUCH_FOCUS] {
        // One script element each: the text can neither end it early nor open another.
        assert!(!text.to_ascii_lowercase().contains("<script"));
        assert!(!text.to_ascii_lowercase().contains("</script"));
        // Nor can it switch the HTML parser into its escaped-comment state inside the element.
        assert!(!text.contains("<!--"));
    }
    // Inline script is what `script-src 'unsafe-inline'` already allows; nothing new is opened.
    assert!(SCRIPT_SRC.contains("'unsafe-inline'"));
}

/// MO-3b: fast typing in the mobile app (seen on iOS) lost characters. `input_echo_guard_check.js` replays fast typing in
/// the app's event and edit order (synchronous events, edits a little later): without the guard
/// the replay must lose characters, with it every character must be kept. Node runs the replay;
/// without node the check is skipped (a Rust test cannot run JavaScript itself), as for the
/// capture pre-paint script, unless `REQUIRE_NODE` or `CI` is set: then a missing node fails.
#[test]
fn the_echo_guard_keeps_every_typed_character() {
    let node = std::process::Command::new("node").arg("--version").output();
    if !node.as_ref().is_ok_and(|out| out.status.success()) {
        let required = ["REQUIRE_NODE", "CI"]
            .iter()
            .any(|name| std::env::var_os(name).is_some());
        assert!(
            !required,
            "node is required for the typing replay but is not installed"
        );
        eprintln!("node is not installed: the typing replay is not run");
        return;
    }
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let out = std::process::Command::new("node")
        .arg(src.join("input_echo_guard_check.js"))
        .arg(src.join("input_echo_guard.js"))
        .output()
        .expect("node runs");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The keyboard of the phone app: a text box in a drawer is scrolled above it, and the page is put
/// back to its top when the box loses the focus. `touch_focus_check.js` replays it with no browser;
/// without node the check is skipped, as for the typing replay, unless `REQUIRE_NODE` or `CI` is set.
#[test]
fn a_text_box_in_a_drawer_is_scrolled_above_the_keyboard() {
    let node = std::process::Command::new("node").arg("--version").output();
    if !node.as_ref().is_ok_and(|out| out.status.success()) {
        let required = ["REQUIRE_NODE", "CI"]
            .iter()
            .any(|name| std::env::var_os(name).is_some());
        assert!(
            !required,
            "node is required for the keyboard replay but is not installed"
        );
        eprintln!("node is not installed: the keyboard replay is not run");
        return;
    }
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let out = std::process::Command::new("node")
        .arg(src.join("touch_focus_check.js"))
        .arg(src.join("touch_focus.js"))
        .output()
        .expect("node runs");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// MO-5L (L1): a tap must not leave a focus ring, and the keyboard must keep it. The script marks
/// the root by the last input; the style sheet hides the ring only after a touch, on elements that
/// are not text boxes, and the script puts the marker back to "keys" on any key press.
#[test]
fn the_focus_ring_hides_after_a_touch_only() {
    assert!(TOUCH_FOCUS.contains("pointerdown") && TOUCH_FOCUS.contains("\"touch\""));
    assert!(TOUCH_FOCUS.contains("keydown") && TOUCH_FOCUS.contains("\"keys\""));
    let css = include_str!("../src/styles/shell.css");
    let rule = css
        .lines()
        .find(|l| l.contains("data-input=\"touch\"") && l.contains(":focus-visible"))
        .expect("the touch rule");
    assert!(rule.contains(":focus-visible") && rule.contains("outline:none"));
    assert!(
        rule.contains("not(input, textarea, select"),
        "text boxes keep their ring"
    );
    // The base ring stays for everyone else, and nothing else removes it by `data-input`.
    assert!(css.contains(":focus-visible { outline:var(--focus-ring-width)"));
    // The one other use: the hover border is skipped after a touch, since a phone keeps a tapped
    // button hovered (MO5-L1).
    assert_eq!(css.matches("data-input=").count(), 2);
    assert!(css.contains(":root:not([data-input=\"touch\"]) button:hover { border-color:"));
}

/// RL4C-N1: the menu-close handler, the toast rules and the touch wording are in the sources, so a
/// revert fails here. The mouse switch on `pointermove` keeps hover for a trackpad.
#[test]
fn the_ios_lows_stay_in_the_sources() {
    assert!(TOUCH_FOCUS.contains(".design-panels-menu, .toolbar-more, .zoom-menu"));
    assert!(
        TOUCH_FOCUS.contains("trigger.click()")
            && TOUCH_FOCUS.contains("menus[i].contains(e.target)")
    );
    assert!(TOUCH_FOCUS.contains("\"pointermove\"") && TOUCH_FOCUS.contains("\"mouse\""));
    let css = include_str!("../src/styles/shell.css");
    assert!(css.contains(
        ":is([data-layout=\"medium\"],[data-layout=\"wide\"]) .toast-region { left:auto; right:"
    ));
    assert!(css.contains(
        ":has(.screen:not([hidden]) .print-one-bottom) .toast-region { bottom:calc(var(--print-bar-h)"
    ));
    assert!(css.contains("--print-bar-h:"));
    let shell = include_str!("../src/shell.rs");
    assert!(shell.contains("cfg!(kind_mobile)") && shell.contains("Tap one to preview it."));
    let variables = include_str!("../src/variables.rs");
    assert!(
        variables.contains("cfg!(kind_mobile)")
            && variables.contains("tap outside the box to update the label.")
    );
    assert!(variables.contains("Use Insert variable in a text's panel"));
}
