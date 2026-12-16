//! The content security policy of the desktop page, and what it does not do.
//!
//! The desktop editor is a web page in a webview. The defence against hostile text is
//! **escaping** ([`reyin_editor_core::screens::text`]), the lint (`tests/no_raw_html.rs`), the corpus
//! harness and the rule that no engine text reaches a markup, script, URL or evaluation sink. The
//! policy below is a small extra layer, and it is much weaker than its name suggests.
//!
//! **What the policy blocks.** Objects, frames, base-URI changes and form submissions; any
//! external image, font, media, worker or stylesheet (`default-src 'none'`, images only from `data:`);
//! and network requests to anything but the app's own custom scheme and the loopback edit channel.
//!
//! **What it does not block.**
//!
//! * *Inline script and `javascript:` URLs, inline event-handler attributes.* The framework's page
//!   loader is two inline `<script type="module">` blocks that it inserts per run, with a per-run
//!   edit-channel path and key (dioxus-desktop 0.7.10, `protocol.rs`). A nonce or a hash cannot cover
//!   them, and `script-src 'self'` would stop the page from starting, so `script-src` allows
//!   `'unsafe-inline'`.
//! * *`eval` and `new Function`.* The framework runs every `document::eval` script as
//!   `new AsyncFunction(...)` inside the page (`query.rs`), so `script-src` must allow
//!   `'unsafe-eval'` or all of the editor's focus, dialog and menu helpers fail. An evaluation of
//!   data is then guarded only by the lint and by the counted baseline of `document::eval` calls.
//! * *Top-level navigation* and opening a link in the system browser.
//! * *The webview's IPC channel* (`user_event`, `browser_open`): script that runs can send those
//!   messages whatever the policy says.
//!
//! `connect-src` lists the custom scheme of the three platforms and `ws://127.0.0.1:*`, because the
//! framework delivers every edit over a WebSocket to a random loopback port (`edits.rs`,
//! `native.ts`); without it the page stays empty. `frame-ancestors` is not set: a policy delivered in a
//! `<meta>` element ignores it.
//!
//! The policy was reasoned from the framework sources and a headless-Chrome probe of the exact string
//! by the reviewer; that the app starts and responds under it in WebKit (macOS) and WebView2
//! (Windows) is a hand-run lab item.
//!
//! The web build does not use this policy (MD-44): it is served as before.

/// The policy, one directive per `;`.
pub const CSP: &str = "default-src 'none'; \
script-src 'unsafe-inline' 'unsafe-eval'; \
style-src 'unsafe-inline'; \
img-src data:; \
connect-src 'self' dioxus: http://dioxus.index.html https://dioxus.index.html ws://127.0.0.1:*; \
object-src 'none'; \
frame-src 'none'; \
base-uri 'none'; \
form-action 'none'";

/// The `script-src` value, recorded so the test and the docs say the same thing.
pub const SCRIPT_SRC: &str = "'unsafe-inline' 'unsafe-eval'";

/// The `<meta>` element that carries the policy. The desktop host passes it to `with_custom_head`,
/// which the framework inserts before `</head>`, ahead of its module loader.
#[must_use]
pub fn csp_meta() -> String {
    format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{CSP}\">")
}

/// The page script of the mobile app (iOS and Android builds) that keeps every typed character in
/// text fields: the framework there delivers each render's edits after the next keystroke may already be in the field, and
/// an edit carrying an older text would overwrite it (MO-3b). The script and its reasons are in
/// `input_echo_guard.js`; `input_echo_guard_check.js` replays fast typing against it.
pub const INPUT_ECHO_GUARD: &str = include_str!("input_echo_guard.js");

/// The page script of the mobile app that records whether the last input was a touch or a key, so
/// the style sheet hides the focus ring after a touch and keeps it for the keyboard (MO-5L). The
/// script and its reasons are in `touch_focus.js`; the rule is in `styles/shell.css`.
pub const TOUCH_FOCUS: &str = include_str!("touch_focus.js");

/// What the mobile app (iOS and Android builds) puts in its page head: the same policy as the desktop, then the echo guard
/// and the touch-focus script, all ahead of the framework's loader. Both scripts are fixed scripts of this
/// program; no text from a label or a file reaches them.
#[must_use]
pub fn mobile_head() -> String {
    format!(
        "{}<script>{INPUT_ECHO_GUARD}</script><script>{TOUCH_FOCUS}</script>",
        csp_meta()
    )
}

/// The page of the mobile app (iOS and Android builds). The framework's own default page carries a
/// viewport meta element without `viewport-fit=cover`, and a second one added to the head would
/// compete with it, so the app serves its own page: the same shape as the framework's (a `main` root
/// element, the head and body markers it inserts into) with one viewport element that covers the
/// whole screen. The safe-area paddings of the style sheets then keep content clear of the notch and
/// the home indicator (their insets are 0 until the page covers the screen).
#[must_use]
pub fn mobile_index() -> String {
    "<!DOCTYPE html>\n<html>\n    <head>\n        <title>reyin</title>\n        <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no, viewport-fit=cover\">\n    </head>\n    <body>\n        <div id=\"main\"></div>\n    </body>\n</html>\n".to_string()
}
