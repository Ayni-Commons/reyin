//! Actual App with verification-only palette controls; no production theme change.
use dioxus::prelude::*;
use reyin_editor_ui::App;
const CSS: &str = concat!(
    include_str!("../src/styles/tokens.css"),
    include_str!("../src/styles/shell.css"),
    include_str!("../src/styles/canvas.css"),
    include_str!("../src/styles/inspector.css"),
    include_str!("../src/styles/library.css"),
    include_str!("../src/styles/print.css"),
);
fn palette(dark: bool) -> String {
    let source = CSS
        .lines()
        .nth(usize::from(dark))
        .expect("production palette line");
    let values = source
        .split(":root {")
        .nth(1)
        .expect("production root")
        .split('}')
        .next()
        .expect("palette variables");
    format!(":root {{{values}}}")
}
#[component]
fn Preview() -> Element {
    let mut dark = use_signal(|| false);
    rsx! {
        App {}
        style { "{palette(dark())}" }
        aside { aria_label: "Preview controls", style: "position:fixed;bottom:8px;right:8px;z-index:9999;padding:8px;background:var(--surface-panel);color:var(--text-primary);border:1px solid var(--border-subtle);border-radius:8px;font-size:12px;max-width:300px",
            "Test wrapper — forced palette "
            button { r#type: "button", aria_pressed: !dark(), onclick: move |_| dark.set(false), "Light" }
            button { r#type: "button", aria_pressed: dark(), onclick: move |_| dark.set(true), "Dark" }
        }
    }
}
fn main() {
    dioxus::launch(Preview);
}
