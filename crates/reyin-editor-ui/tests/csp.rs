//! The content security policy of the desktop page. It must not claim more than it
//! enforces: the open directives are recorded and asserted equal to what the docs say.
//!
//! The first version of this test asserted a policy the framework cannot run under (no
//! `'unsafe-eval'`, no loopback WebSocket); the framework's edit channel is
//! `ws://127.0.0.1:<random port>` and `document::eval` runs `new AsyncFunction`, so both are listed.

use reyin_editor_ui::page::{CSP, SCRIPT_SRC, csp_meta};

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
