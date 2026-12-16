//! The web build must look exactly as it did before the batch and automation screens
//! existed (MD-44): the same menus and the same Welcome cards. The text below is the
//! recorded shape of both, rendered through the functions the app uses (`menus_shown`,
//! `enabled_for`) with the web capabilities; a change that adds an entry to the web build fails here.
//! Regenerate with `REYIN_BLESS=1 cargo test -p reyin-editor-ui web_build_unchanged` and
//! review the diff.

use crate::menu_bar::{self, Item};
use crate::welcome;
use reyin_editor_core::screens::Capabilities;

const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/golden/web_menus_welcome.txt"
);

fn render() -> String {
    let mut out = String::new();
    for menu in menu_bar::menus_shown() {
        out.push_str(&format!("menu {}\n", menu.title));
        for item in &menu.items {
            match item {
                Item::Sep => out.push_str("  ---\n"),
                Item::Entry { label, hint, .. } => {
                    out.push_str(&format!("  {label} [{hint}]\n"));
                }
            }
        }
    }
    out.push_str("welcome\n");
    for info in welcome::CARDS.iter() {
        out.push_str(&format!(
            "  {} | {} | {} | enabled={}\n",
            info.title,
            info.blurb,
            info.hint,
            welcome::enabled_for(info.card, &Capabilities::web())
        ));
    }
    out
}

#[test]
fn menus_and_welcome_golden() {
    // The shortcut hints differ in the desktop build, and the mobile app (iOS and Android) uses
    // phone words on the Welcome cards (`welcome::the_mobile_app_uses_phone_words`); this golden
    // is the web build's.
    if cfg!(any(
        feature = "desktop",
        feature = "wasm-public",
        feature = "native-api",
        kind_mobile
    )) {
        return;
    }
    let text = render();
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::write(GOLDEN, &text).expect("write golden");
        return;
    }
    let want = std::fs::read_to_string(GOLDEN)
        .unwrap_or_else(|e| panic!("missing golden: {e}; run with REYIN_BLESS=1"));
    assert_eq!(text, want, "the web menus or Welcome cards changed");
}

#[cfg(all(feature = "wasm-public", not(feature = "native-api")))]
#[test]
fn the_public_editor_guides_people_to_automation_without_exposing_a_route() {
    use reyin_editor_core::screens::Surface;

    let menus = menu_bar::menus_shown();
    assert!(!menus.iter().any(|menu| menu.title == "Automations"));
    assert!(menus.iter().any(|menu| menu.title == "Label data"));
    let caps = Capabilities::web();
    assert!(!caps.has(Surface::Automations));
    assert!(!welcome::enabled_for(welcome::Card::Automations, &caps));
    let card = welcome::CARDS
        .iter()
        .find(|info| info.card == welcome::Card::Automations)
        .expect("Automations guidance card");
    assert!(welcome::blurb_for(card, &caps).contains("something happens"));
    assert!(crate::PUBLIC_AUTOMATIONS_NOTICE.contains("desktop app"));
    assert!(!crate::PUBLIC_AUTOMATIONS_NOTICE.contains("Cloud"));
}

/// The web page registers no drag-and-drop listener: that wiring exists only in the native build.
#[cfg(not(feature = "native-api"))]
#[test]
fn the_web_page_has_no_drop_listeners() {
    // A signal needs a runtime: build the listeners in a mounted component.
    fn case() -> dioxus::prelude::Element {
        use dioxus::prelude::*;
        let tab = use_signal(|| crate::Tab::Design);
        assert!(crate::drop_attributes(tab).is_empty());
        assert!(crate::drag_leave_attributes().is_empty());
        rsx! { span { "mounted" } }
    }
    let mut dom = dioxus::prelude::VirtualDom::new(case);
    dom.rebuild_in_place();
    assert!(dioxus_ssr::render(&dom).contains("mounted"));
}
