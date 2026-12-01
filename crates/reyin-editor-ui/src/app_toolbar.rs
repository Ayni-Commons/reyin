//! The app's own controls that used to sit in the top row (mockup P-15, option
//! A): Home at the left end of the toolbar, and Settings with the one red Print
//! button at the right end. They appear on every screen where printing is
//! possible (Design, Templates and Print), so Print is always in the same place.

use crate::Tab;
use crate::ui::icons::{ChevronLeft, Home, Settings};
use dioxus::prelude::*;

const HOME_LABEL: &str = "Home";
const SETTINGS_LABEL: &str = "Settings";
/// The tooltip says what is in there, like Home's and Print's do.
const SETTINGS_TITLE: &str = "Settings: appearance, printers, language";

/// What the toolbar's Print button says.
pub(crate) fn print_label() -> &'static str {
    "Print"
}

/// Whether the toolbar shows its Print button. The Print screen has its own,
/// alone at the bottom right, so the toolbar never shows a second one there.
pub(crate) fn shows_print_button(tab: Tab) -> bool {
    tab != Tab::Print
}

/// Press the Print button: open the one-screen Print (mockup P-18). The screen
/// puts the keyboard on its own Print button when it opens.
pub(crate) fn press_print(mut tab: Signal<Tab>, mut print_opened: Signal<bool>) {
    crate::welcome::close_welcome();
    print_opened.set(true);
    tab.set(Tab::Print);
}

/// The Print screen's way back to the canvas.
#[component]
pub(crate) fn BackToDesign(tab: Signal<Tab>) -> Element {
    rsx! {
        button {
            id: "toolbar-back-design",
            class: "toolbar-back",
            r#type: "button",
            title: "Back to the Design screen",
            onclick: move |_| {
                tab.set(Tab::Design);
                crate::focus_design_tab();
            },
            ChevronLeft {}
            span { "Design" }
        }
    }
}

/// The Home button: reopens the Welcome screen.
#[component]
pub(crate) fn HomeButton(scope: &'static str) -> Element {
    rsx! {
        button {
            id: "toolbar-home-{scope}",
            class: "icon-button toolbar-home",
            r#type: "button",
            "aria-label": "{HOME_LABEL}",
            title: "Home: the Welcome screen",
            onclick: move |_| crate::welcome::open_welcome(),
            Home {}
        }
    }
}

/// Settings and Print, the right end of the toolbar. Neither ever collapses.
/// Print is one plain button: it has no drop-down beside it (Batch job is reached from the File menu, the Welcome card and
/// "Use with data" in the variables panel).
#[component]
pub(crate) fn ToolbarEnd(
    scope: &'static str,
    tab: Signal<Tab>,
    print_opened: Signal<bool>,
) -> Element {
    let show_print = shows_print_button(tab());
    rsx! {
        span { class: "toolbar-end",
            button {
                id: "toolbar-settings-{scope}",
                class: "icon-button toolbar-settings",
                r#type: "button",
                "aria-label": "{SETTINGS_LABEL}",
                title: "{SETTINGS_TITLE}",
                onclick: move |_| crate::settings::open_settings(),
                Settings {}
            }
            // The queue is beside Print on every screen, the Print screen too.
            crate::print::queue_drawer::QueueButton { scope }
            if show_print {
                button {
                    id: "toolbar-print-{scope}",
                    class: "primary print-action",
                    r#type: "button",
                    title: "Print this label",
                    onclick: move |_| press_print(tab, print_opened),
                    "{print_label()}"
                }
            }
        }
    }
}

/// The toolbar of the Templates and Print screens: Menu (narrow web) and Home on
/// the left, Settings and Print on the right. Design has its own toolbar, which
/// carries the same controls around its canvas tools.
#[component]
pub(crate) fn ScreenToolbar(
    scope: &'static str,
    tab: Signal<Tab>,
    print_opened: Signal<bool>,
) -> Element {
    rsx! {
        div { class: "canvas-toolbar screen-toolbar", role: "toolbar", "aria-label": "Reyin",
            if !cfg!(feature = "desktop") && !crate::layout::full_header_now() {
                crate::mobile_menu::MobileMenuTrigger {}
            }
            HomeButton { scope }
            if matches!(scope, "print" | "batch" | "automations") {
                BackToDesign { tab }
            }
            span { class: "canvas-toolbar-spacer" }
            ToolbarEnd { scope, tab, print_opened }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_toolbar_print_button_is_hidden_on_the_print_screen() {
        assert!(shows_print_button(Tab::Design));
        assert!(shows_print_button(Tab::Presets));
        // The Print screen has its own Print button: never two primaries.
        assert!(!shows_print_button(Tab::Print));
    }

    #[test]
    fn home_gear_and_print_are_in_the_screen_toolbar() {
        use dioxus::core::{AttributeValue, Mutation};
        fn app() -> Element {
            let tab = use_signal(|| Tab::Presets);
            let print_opened = use_signal(|| false);
            rsx! { ScreenToolbar { scope: "templates", tab, print_opened } }
        }
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec().edits;
        let labels: Vec<String> = edits
            .iter()
            .filter_map(|e| match e {
                Mutation::SetAttribute {
                    name: "aria-label",
                    value: AttributeValue::Text(t),
                    ..
                } => Some(t.clone()),
                _ => None,
            })
            .collect();
        let texts: Vec<&str> = edits
            .iter()
            .filter_map(|e| match e {
                Mutation::CreateTextNode { value, .. } => Some(value.as_str()),
                _ => None,
            })
            .collect();
        for label in ["Home", "Settings"] {
            assert!(labels.iter().any(|l| l == label), "{label} in {labels:?}");
        }
        assert!(texts.contains(&"Print"), "the Print button: {texts:?}");
    }

    #[test]
    fn print_is_a_plain_button_with_no_drop_down_beside_it() {
        fn app() -> Element {
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            // Even where Batch job is ready, the toolbar offers no menu for it.
            #[cfg(feature = "native-api")]
            use_hook(|| {
                *crate::screens::state::CAPS.write() = reyin_editor_core::screens::Capabilities {
                    batch: reyin_editor_core::screens::Availability::Ready,
                    automation: reyin_editor_core::screens::Availability::Ready,
                };
            });
            rsx! { ToolbarEnd { scope: "design", tab, print_opened } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("id=\"toolbar-print-design\""), "{html}");
        assert!(html.contains("id=\"toolbar-settings-design\""), "{html}");
        // The gear has its own class (not the Settings dialog's `settings-action`
        // row, a column that would push the icon to a corner) and says what it opens.
        assert!(
            html.contains("class=\"icon-button toolbar-settings\""),
            "{html}"
        );
        assert!(!html.contains("settings-action"), "{html}");
        assert!(
            html.contains("title=\"Settings: appearance, printers, language\""),
            "{html}"
        );
        for gone in [
            "aria-haspopup=\"menu\"",
            "print-more",
            "Batch print from data",
        ] {
            assert!(!html.contains(gone), "{gone} in {html}");
        }
    }

    #[test]
    fn home_reopens_the_welcome_screen_and_print_opens_the_print_screen() {
        fn app() -> Element {
            let mut tab = use_signal(|| Tab::Presets);
            let print_opened = use_signal(|| false);
            use_hook(|| {
                crate::welcome::close_welcome();
                crate::welcome::open_welcome();
                assert!(crate::welcome::WELCOME_OPEN());
                press_print(tab, print_opened);
                assert!(
                    !crate::welcome::WELCOME_OPEN(),
                    "Print leaves the Welcome screen"
                );
                assert_eq!(tab(), Tab::Print);
                assert!(print_opened());
                tab.set(Tab::Design);
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
