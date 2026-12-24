//! The Welcome screen (mockup P-14, layout V1): six cards in a 3 x 2 grid shown
//! at startup unless the user turned it off. Open, Templates, Design and Print
//! do what their menu commands do; Batch job and Automations are in the desktop app, so
//! the browser shows them dimmed with the tag "In the desktop app" and no behaviour (a desktop
//! build that lacks one says "Coming soon").
//!
//! The card table and the routing are plain data (`CARDS`, `route`) so tests can
//! prove every card does the right thing; the component only draws them.

use crate::Tab;
use crate::menu_bar::{self, Cmd};
use crate::ui::icons::{Bolt, Copy, Folder, Grid, Pencil, Print};
use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_editor_core::screens::Capabilities;

/// The remembered choice (default: shown). "0" means hidden at startup.
const STARTUP_SETTING: &str = "welcome-startup";

/// Whether the screen opens at startup (the stored choice, default yes).
pub(crate) fn load_show_at_startup() -> bool {
    crate::storage::read_setting(STARTUP_SETTING).as_deref() != Some("0")
}

/// Remember the startup choice and show it in the checkbox.
pub(crate) fn set_show_at_startup(show: bool) {
    crate::storage::write_setting(STARTUP_SETTING, if show { "1" } else { "0" });
    *SHOW_AT_STARTUP.write() = show;
}

/// Whether the screen shows at startup (the footer checkbox is its opposite).
pub(crate) static SHOW_AT_STARTUP: GlobalSignal<bool> = Signal::global(load_show_at_startup);
/// Whether the screen is showing now. It starts as the startup choice.
/// A capture page never opens it.
pub(crate) static WELCOME_OPEN: GlobalSignal<bool> = Signal::global(opens_at_startup);

/// Whether the screen opens when the app starts: the stored choice, never on a capture page.
fn opens_at_startup() -> bool {
    !crate::capture_mode() && load_show_at_startup()
}

/// Show the screen (Help > Welcome, File > Home).
pub(crate) fn open_welcome() {
    *WELCOME_OPEN.write() = true;
}

/// Hide the screen; the canvas is under it.
pub(crate) fn close_welcome() {
    if *WELCOME_OPEN.peek() {
        *WELCOME_OPEN.write() = false;
    }
}

/// The six cards, in grid order (3 x 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Card {
    Open,
    Templates,
    Design,
    Batch,
    Automations,
    Print,
}

/// What activating a card does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Route {
    /// Run this menu command.
    Run(Cmd),
    /// Close the screen and land on the Design canvas.
    Design,
    /// Not built yet: nothing happens.
    Soon,
}

/// The card's route in the web build. Batch job and Automations never do anything.
#[cfg(test)]
pub(crate) fn route(card: Card) -> Route {
    route_for(card, &Capabilities::web())
}

/// The card's route when the build has `capabilities`: Batch job and Automations open their
/// workspaces when the build has them (their availability is explained there), and stay
/// "coming soon" otherwise, so the web build's Welcome screen does not change.
pub(crate) fn route_for(card: Card, capabilities: &Capabilities) -> Route {
    #[cfg(feature = "native-api")]
    {
        use reyin_editor_core::screens::Surface;
        match card {
            Card::Batch if capabilities.has(Surface::Batch) => return Route::Run(Cmd::GoBatch),
            Card::Automations if capabilities.has(Surface::Automations) => {
                return Route::Run(Cmd::GoAutomations);
            }
            _ => {}
        }
    }
    let _ = capabilities;
    match card {
        Card::Open => Route::Run(Cmd::Open),
        Card::Templates => Route::Run(Cmd::GoPresets),
        Card::Design => Route::Design,
        Card::Print => Route::Run(Cmd::GoPrint),
        Card::Batch | Card::Automations => Route::Soon,
    }
}

/// What a card shows.
pub(crate) struct CardInfo {
    pub(crate) card: Card,
    pub(crate) title: &'static str,
    pub(crate) blurb: &'static str,
    /// The shortcut, only when this build wires it (empty otherwise).
    pub(crate) hint: &'static str,
}

/// A shortcut hint that exists only in the desktop build (its system menu owns it).
const fn desktop_only(hint: &'static str) -> &'static str {
    if cfg!(feature = "desktop") { hint } else { "" }
}

/// A shortcut hint that a phone or tablet has no key for (the mobile app, iOS and Android, shows
/// none).
const fn keyboard_only(hint: &'static str) -> &'static str {
    if cfg!(kind_mobile) { "" } else { hint }
}

/// Where the Open card says the file comes from: the mobile app (iOS and Android) opens it
/// through the system file picker.
const OPEN_BLURB: &str = if cfg!(kind_mobile) {
    "Open a label file from Files or another app."
} else {
    "Open a label file from your computer."
};

/// Every card, in grid order. Hints are listed only where the key really works.
pub(crate) const CARDS: [CardInfo; 6] = [
    CardInfo {
        card: Card::Open,
        title: "Open",
        blurb: OPEN_BLURB,
        hint: keyboard_only(cmd_hint!("", "+O")),
    },
    CardInfo {
        card: Card::Templates,
        title: "Templates",
        blurb: "Start from a ready-made label, filtered for your printer.",
        // Cmd/Ctrl+N starts a new label now, so this card must not advertise it.
        hint: "",
    },
    CardInfo {
        card: Card::Design,
        title: "Design",
        blurb: "Draw a label on the canvas. Close this screen to start here.",
        hint: keyboard_only("Esc"),
    },
    CardInfo {
        card: Card::Batch,
        title: "Batch job",
        blurb: "Print many labels from a spreadsheet.",
        hint: "",
    },
    CardInfo {
        card: Card::Automations,
        title: "Automations",
        blurb: "Print labels by itself when something happens, like a paid order.",
        hint: "",
    },
    CardInfo {
        card: Card::Print,
        title: "Print",
        blurb: "Pick a printer and print the label you have open.",
        hint: desktop_only(cmd_hint!("", "+P")),
    },
];

/// Whether a card can be used in the web build.
#[cfg(test)]
pub(crate) fn enabled(card: Card) -> bool {
    enabled_for(card, &Capabilities::web())
}

/// Whether a card can be used when the build has `capabilities`.
pub(crate) fn enabled_for(card: Card, capabilities: &Capabilities) -> bool {
    route_for(card, capabilities) != Route::Soon
}

/// What a card says when the build has `capabilities`. The Automations card describes flows
/// (mockup P-30) in every build: the web build used to describe counters and dates, which are
/// in the Label data menu there.
pub(crate) fn blurb_for(info: &CardInfo, _capabilities: &Capabilities) -> &'static str {
    info.blurb
}

/// What a card that this build cannot open says, as the short tag on the card. The web build
/// does not have these two workspaces but the desktop app does, so it says where they are; a
/// desktop build that lacks one of them has nothing to point to and keeps "Coming soon".
pub(crate) const fn unavailable_tag() -> &'static str {
    if cfg!(feature = "native-api") {
        "Coming soon"
    } else {
        "In the desktop app"
    }
}

/// The text of the link to the Download page of the Reyin site (a literal in the markup, so the
/// URL is never data).
pub(crate) const DESKTOP_DOWNLOAD_LINK: &str = "Download the desktop app";

/// Whether the Welcome screen points to the desktop app: the browser build only. The phone app
/// is not the browser, but it has no desktop app to point to either, so it says nothing.
pub(crate) const fn has_desktop_note() -> bool {
    cfg!(all(not(feature = "native-api"), not(feature = "mobile")))
}

/// The card's accessible name when it cannot be opened: the title and the tag, in lower case.
pub(crate) fn unavailable_label(title: &str) -> String {
    format!("{title}, {}", unavailable_tag().to_lowercase())
}

/// Whether running this menu command leaves the Welcome screen. Opening a
/// dialog (Settings, Help) or changing the view does not.
pub(crate) fn leaves_welcome(cmd: Cmd) -> bool {
    matches!(
        cmd,
        Cmd::New
            | Cmd::BrowsePresets
            | Cmd::GoPresets
            | Cmd::GoPrint
            | Cmd::PrintTest
            | Cmd::EditVariables
            | Cmd::Rename
            | Cmd::Insert(_)
    ) || leaves_welcome_native(cmd)
}

/// The workspace commands of the native build.
fn leaves_welcome_native(cmd: Cmd) -> bool {
    #[cfg(feature = "native-api")]
    {
        matches!(cmd, Cmd::GoBatch | Cmd::GoAutomations)
    }
    #[cfg(not(feature = "native-api"))]
    {
        let _ = cmd;
        false
    }
}

/// Whether this command must wait while the screen is open: it would change the
/// label or view hidden behind it (Undo, Delete, Zoom, guides, panels...).
pub(crate) fn blocked_while_open(cmd: Cmd) -> bool {
    matches!(
        cmd,
        Cmd::Do(_)
            | Cmd::Zoom(_)
            | Cmd::ToggleSnap
            | Cmd::ToggleGrid
            | Cmd::ToggleGuides
            | Cmd::ToggleRulers
            | Cmd::AddGuideH
            | Cmd::AddGuideV
            | Cmd::ResetLayout
            | Cmd::OpenLabelProperties
            | Cmd::ExpandAll
            | Cmd::CollapseAll
            | Cmd::FollowPrinter
    )
}

/// Where arrow keys, Home and End move the focus from `index`, given the number
/// of grid columns (3, 2 or 1). It never wraps; `None` when the key is not a
/// grid key.
pub(crate) fn neighbor(index: usize, key: &str, cols: usize, count: usize) -> Option<usize> {
    let cols = cols.max(1);
    let last = count.checked_sub(1)?;
    let index = index.min(last);
    Some(match key {
        "ArrowRight" => (index + 1).min(last),
        "ArrowLeft" => index.saturating_sub(1),
        "ArrowDown" if index + cols <= last => index + cols,
        "ArrowDown" => index,
        "ArrowUp" => index.checked_sub(cols).unwrap_or(index),
        "Home" => 0,
        "End" => last,
        _ => return None,
    })
}

fn card_id(index: usize) -> String {
    format!("welcome-card-{index}")
}

fn card_icon(card: Card) -> Element {
    match card {
        Card::Open => rsx! { Folder {} },
        Card::Templates => rsx! { Grid {} },
        Card::Design => rsx! { Pencil {} },
        Card::Batch => rsx! { Copy {} },
        Card::Automations => rsx! { Bolt {} },
        Card::Print => rsx! { Print {} },
    }
}

/// Run when the welcome closes: lift the inert mark, then (after the screen has rendered) wait
/// (every 25 ms, at most 40 times)
/// until the new screen's heading exists and holds the focus; with no heading, the app root.
const FOCUS_AFTER_CLOSE: &str = "document.querySelectorAll('main.page > .screen').forEach((el) => el.removeAttribute('inert')); let tries = 0; const focusHeading = () => { const h = [...document.querySelectorAll('main.page h1')].find((x) => !x.closest('.welcome')); if (h) { h.tabIndex = -1; h.focus(); } if (!(h && document.activeElement === h) && ++tries < 40) { setTimeout(focusHeading, 25); } else if (!h) { document.querySelector('.app')?.focus(); } }; setTimeout(focusHeading, 50);";

/// Make the page behind the screen unreachable (no Tab stops, hidden from
/// screen readers) while it is open, and give the first card the focus.
pub(crate) fn use_underlay() {
    let mut was_open = use_signal(|| false);
    use_effect(move || {
        let open = WELCOME_OPEN();
        let was = *was_open.peek();
        was_open.set(open);
        // After closing, the focused card is gone: move the focus to the heading of the
        // screen that opens, which has a name and is announced (A5-02). It sits inside
        // the app, so keyboard shortcuts keep working.
        // Opening also installs the script that moves a dialog by its header.
        let opened;
        let js = if open {
            opened = format!(
                "setTimeout(() => {{ document.querySelectorAll('main.page > .screen').forEach((el) => el.setAttribute('inert', '')); document.getElementById('welcome-card-0')?.focus(); }}, 0);\n{}",
                crate::ui::dialog::DRAG_SCRIPT
            );
            opened.as_str()
        } else if was {
            FOCUS_AFTER_CLOSE
        } else {
            "setTimeout(() => document.querySelectorAll('main.page > .screen').forEach((el) => el.removeAttribute('inert')), 0)"
        };
        let _ = document::eval(js);
    });
}

/// Whether Escape closes the screen: it is open and nothing above it (Settings,
/// Help, a menu, the template browser) is, because those take the key first.
pub(crate) fn escape_closes(above_open: bool) -> bool {
    *WELCOME_OPEN.peek() && !above_open
}

/// Close the screen and land on the canvas (the header's Close, Esc, Design card).
pub(crate) fn go_design(mut tab: Signal<Tab>) {
    tab.set(Tab::Design);
    close_welcome();
}

/// The Welcome dialog. Mount it inside the page; it sits over the screens, which
/// stay visible behind a dimmed backdrop, and leaves the header alone.
#[component]
pub(crate) fn WelcomeScreen(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    tab: Signal<Tab>,
    print_opened: Signal<bool>,
) -> Element {
    if !WELCOME_OPEN() {
        return rsx! {};
    }
    let show = SHOW_AT_STARTUP();
    let capabilities = crate::capabilities();
    let mut pressed_on_backdrop = use_signal(|| false);
    rsx! {
        // A dialog over the workspace: the canvas stays
        // visible behind a dimmed backdrop, and a click on the backdrop closes it.
        section {
            class: "welcome",
            // Not aria-modal: the menu bar above stays reachable; only the screens
            // behind are inert (`use_underlay`).
            role: "dialog",
            "aria-labelledby": "welcome-title",
            // The panel can be moved by its header, inside this area only.
            "data-dialog-bounds": "true",
            // The backdrop closes like the Close button, and only for a press that
            // began on the backdrop: a drag out of the panel must not close it.
            onmousedown: move |_| pressed_on_backdrop.set(true),
            onclick: move |_| {
                if pressed_on_backdrop() {
                    pressed_on_backdrop.set(false);
                    go_design(tab);
                }
            },
            div {
                class: "welcome-panel",
                "data-dialog-root": "true",
                onmousedown: move |e| {
                    e.stop_propagation();
                    pressed_on_backdrop.set(false);
                },
                onclick: move |e| e.stop_propagation(),
                // The header every dialog has: title and Close in the same place,
                // with the same label and keys as Settings.
                crate::ui::dialog::DialogHead {
                    title_id: "welcome-title",
                    title: "Welcome to Reyin",
                    on_close: move |_| go_design(tab),
                }
                div { class: "welcome-body",
                    p { class: "welcome-hello", "What do you want to do?" }
                    div {
                        id: "welcome-grid",
                        class: "welcome-grid",
                        role: "group",
                        "aria-label": "Start",
                        onkeydown: move |e| {
                            let key = e.key().to_string();
                            if !matches!(
                                key.as_str(),
                                "ArrowRight" | "ArrowLeft" | "ArrowUp" | "ArrowDown" | "Home" | "End"
                            ) {
                                return;
                            }
                            // Arrow keys move between cards, never the selection behind.
                            e.prevent_default();
                            e.stop_propagation();
                            spawn(async move {
                                let js = r#"
    const grid = document.getElementById('welcome-grid');
    const cards = Array.from(grid.querySelectorAll('.welcome-card'));
    const cols = getComputedStyle(grid).gridTemplateColumns.split(' ').length;
    return [cards.indexOf(document.activeElement), cols];
    "#;
                                let Ok(value) = document::eval(js).await else { return };
                                let Some(pair) = value.as_array() else { return };
                                let at = pair.first().and_then(|v| v.as_i64()).unwrap_or(0).max(0) as usize;
                                let cols = pair.get(1).and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                                if let Some(to) = neighbor(at, &key, cols, CARDS.len()) {
                                    let _ = document::eval(&format!(
                                        "document.getElementById('{}')?.focus()",
                                        card_id(to)
                                    ));
                                }
                            });
                        },
                        for (index, info) in CARDS.iter().enumerate() {
                            {
                                let card = info.card;
                                let on = enabled_for(card, &capabilities);
                                let blurb = blurb_for(info, &capabilities);
                                let class = match (card, on) {
                                    (_, false) => "welcome-card off",
                                    (Card::Design, _) => "welcome-card go",
                                    _ => "welcome-card",
                                };
                                let label = if on {
                                    info.title.to_string()
                                } else {
                                    unavailable_label(info.title)
                                };
                                rsx! {
                                    button {
                                        key: "{info.title}",
                                        id: card_id(index),
                                        class,
                                        r#type: "button",
                                        "aria-label": "{label}",
                                        "aria-describedby": "{card_id(index)}-blurb",
                                        "aria-disabled": if on { "false" } else { "true" },
                                        onclick: move |_| match route_for(card, &capabilities) {
                                            Route::Run(cmd) => {
                                                menu_bar::run_cmd(cmd, editor, selected, tab, print_opened)
                                            }
                                            Route::Design => go_design(tab),
                                            Route::Soon => {}
                                        },
                                        span { class: "welcome-icon", {card_icon(card)} }
                                        span { class: "welcome-title",
                                            "{info.title}"
                                            if !on {
                                                span { class: "welcome-soon", "{unavailable_tag()}" }
                                            }
                                        }
                                        span { id: "{card_id(index)}-blurb", class: "welcome-blurb", "{blurb}" }
                                        if !info.hint.is_empty() {
                                            span { class: "welcome-key", kbd { "{info.hint}" } }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if has_desktop_note() {
                        p { class: "welcome-desktop",
                            "Batch job and Automations are in the desktop app. "
                            a {
                                class: "welcome-link",
                                href: "https://reyin.net/download/",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                "{DESKTOP_DOWNLOAD_LINK}"
                            }
                        }
                    }
                    div { class: "welcome-foot",
                        label { class: "welcome-check",
                            input {
                                r#type: "checkbox",
                                checked: !show,
                                onchange: move |e| set_show_at_startup(!e.checked()),
                            }
                            span { "Don't show this screen at startup" }
                        }
                        span { class: "welcome-hint", "You can open it again from Help or Home." }
                        if !cfg!(feature = "desktop") && !crate::layout::full_header_now() {
                            crate::mobile_menu::MobileMenuTrigger {}
                        }
                        button {
                            class: "welcome-settings",
                            r#type: "button",
                            onclick: move |_| *menu_bar::HELP.write() = Some("shortcuts"),
                            "Help"
                        }
                        button {
                            class: "welcome-settings",
                            r#type: "button",
                            onclick: move |_| crate::settings::open_settings(),
                            "Settings"
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A5-02: the focus script waits (bounded) for the heading instead of a fixed delay.
    #[test]
    fn the_focus_after_close_retries_until_the_heading_exists() {
        assert!(FOCUS_AFTER_CLOSE.contains("setTimeout(focusHeading, 25)"));
        assert!(FOCUS_AFTER_CLOSE.contains("++tries < 40"));
        assert!(FOCUS_AFTER_CLOSE.contains("h.focus()"));
        assert!(FOCUS_AFTER_CLOSE.contains("querySelector('.app')?.focus()"));
    }

    /// MO-3b: the mobile app (iOS and Android) shows phone words, not a computer's: no key hints,
    /// no "your computer", no browser-origin note for the print server.
    #[cfg(kind_mobile)]
    #[test]
    fn the_mobile_app_uses_phone_words() {
        for card in &CARDS {
            assert!(card.hint.is_empty(), "{}: {}", card.title, card.hint);
            assert!(!card.blurb.contains("computer"), "{}", card.blurb);
        }
        let server = crate::print::discovery::SERVER_NOTE;
        assert!(
            !server.contains("allow-origin") && !server.contains("page"),
            "{server}"
        );
    }

    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_capture_page_never_opens_the_welcome_screen() {
        use crate::capture::{Capture, set_for_test};
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::storage::write_setting(STARTUP_SETTING, "1");
        assert!(opens_at_startup());
        set_for_test(Some(Capture {
            demo: None,
            theme: None,
        }));
        assert!(!opens_at_startup(), "capture mode starts with it closed");
        set_for_test(None);
        crate::storage::write_setting(STARTUP_SETTING, "");
    }

    #[test]
    fn six_cards_in_the_mockup_order() {
        let titles: Vec<_> = CARDS.iter().map(|c| c.title).collect();
        assert_eq!(
            titles,
            [
                "Open",
                "Templates",
                "Design",
                "Batch job",
                "Automations",
                "Print"
            ]
        );
    }

    #[test]
    fn no_card_claims_the_new_label_shortcut() {
        let templates = CARDS
            .iter()
            .find(|c| c.card == Card::Templates)
            .expect("Templates");
        assert_eq!(templates.hint, "", "Cmd/Ctrl+N starts a new label now");
        for card in &CARDS {
            assert_ne!(card.hint, "Cmd/Ctrl+N", "{}", card.title);
        }
    }

    #[test]
    fn each_card_routes_to_the_right_action() {
        assert_eq!(route(Card::Open), Route::Run(Cmd::Open));
        assert_eq!(route(Card::Templates), Route::Run(Cmd::GoPresets));
        assert_eq!(route(Card::Design), Route::Design);
        assert_eq!(route(Card::Print), Route::Run(Cmd::GoPrint));
    }

    #[test]
    fn unbuilt_cards_do_nothing() {
        for card in [Card::Batch, Card::Automations] {
            assert_eq!(route(card), Route::Soon);
            assert!(!enabled(card));
        }
        for card in [Card::Open, Card::Templates, Card::Design, Card::Print] {
            assert!(enabled(card));
        }
    }

    #[test]
    fn file_pickers_and_dialogs_keep_welcome_until_a_label_opens() {
        for info in &CARDS {
            if let Route::Run(cmd) = route(info.card) {
                assert_eq!(leaves_welcome(cmd), cmd != Cmd::Open, "{}", info.title);
            }
        }
        for cmd in [
            Cmd::Save,
            Cmd::OpenSettings,
            Cmd::Shortcuts,
            Cmd::About,
            Cmd::Welcome,
        ] {
            assert!(!leaves_welcome(cmd));
        }
    }

    #[test]
    fn editing_and_view_commands_wait_while_the_screen_is_open() {
        use crate::actions::Action;
        for cmd in [
            Cmd::Do(Action::Undo),
            Cmd::Do(Action::Delete),
            Cmd::Zoom(100),
            Cmd::ToggleGuides,
            Cmd::AddGuideH,
            Cmd::ResetLayout,
        ] {
            assert!(blocked_while_open(cmd), "{cmd:?}");
        }
        for cmd in [
            Cmd::Open,
            Cmd::GoPrint,
            Cmd::OpenSettings,
            Cmd::Welcome,
            Cmd::About,
        ] {
            assert!(!blocked_while_open(cmd), "{cmd:?}");
        }
    }

    #[test]
    fn arrows_move_between_cards_without_wrapping() {
        // Three columns, two rows.
        assert_eq!(neighbor(0, "ArrowRight", 3, 6), Some(1));
        assert_eq!(neighbor(2, "ArrowRight", 3, 6), Some(3));
        assert_eq!(neighbor(5, "ArrowRight", 3, 6), Some(5));
        assert_eq!(neighbor(0, "ArrowLeft", 3, 6), Some(0));
        assert_eq!(neighbor(1, "ArrowDown", 3, 6), Some(4));
        assert_eq!(neighbor(4, "ArrowDown", 3, 6), Some(4));
        assert_eq!(neighbor(4, "ArrowUp", 3, 6), Some(1));
        assert_eq!(neighbor(1, "ArrowUp", 3, 6), Some(1));
        // Two columns and one column.
        assert_eq!(neighbor(1, "ArrowDown", 2, 6), Some(3));
        assert_eq!(neighbor(2, "ArrowDown", 1, 6), Some(3));
        assert_eq!(neighbor(3, "Home", 3, 6), Some(0));
        assert_eq!(neighbor(3, "End", 3, 6), Some(5));
        assert_eq!(neighbor(3, "a", 3, 6), None);
    }

    #[test]
    fn shown_at_startup_by_default_and_remembered() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            // Nothing stored yet: shown.
            crate::storage::write_setting(STARTUP_SETTING, " ");
            assert!(load_show_at_startup());
            set_show_at_startup(false);
            assert!(!load_show_at_startup());
            assert!(!SHOW_AT_STARTUP());
            assert_eq!(
                crate::storage::read_setting(STARTUP_SETTING).as_deref(),
                Some("0")
            );
            set_show_at_startup(true);
            assert!(load_show_at_startup());
            assert!(SHOW_AT_STARTUP());
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn open_and_close_follow_the_signal() {
        fn app() -> Element {
            open_welcome();
            assert!(WELCOME_OPEN());
            close_welcome();
            assert!(!WELCOME_OPEN());
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_screen_draws_six_named_cards_and_the_footer() {
        use dioxus::core::{AttributeValue, Mutation};
        fn app() -> Element {
            let editor = use_signal(crate::initial_editor);
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            use_hook(open_welcome);
            rsx! { WelcomeScreen { editor, selected, tab, print_opened } }
        }
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec().edits;
        // A dialog over the workspace, not a full screen.
        {
            let html = dioxus_ssr::render(&dom);
            assert!(
                html.contains("role=\"dialog\""),
                "the welcome is a dialog: {html}"
            );
            // The browser build says where the two desktop-only cards live, in the markup.
            #[cfg(not(any(feature = "native-api", feature = "mobile")))]
            {
                assert_eq!(
                    html.matches(">In the desktop app</span>").count(),
                    2,
                    "one tag on Batch job and one on Automations: {html}"
                );
                assert!(
                    html.contains("Batch job and Automations are in the desktop app. "),
                    "the note: {html}"
                );
                assert!(
                    html.contains("href=\"https://reyin.net/download/\"")
                        && html.contains("rel=\"noopener noreferrer\"")
                        && html.contains(">Download the desktop app</a>"),
                    "the download link: {html}"
                );
            }
            // The shared dialog header: the title, then Close, and the header
            // is the handle that moves the panel inside the welcome area.
            let head = html
                .split("<header")
                .nth(1)
                .and_then(|rest| rest.split("</header>").next())
                .expect("the shared dialog header");
            assert!(
                head.contains("class=\"dialog-head\"") && head.contains("data-dialog-drag"),
                "{head}"
            );
            // One control is named Close: the header's (the footer has none).
            assert_eq!(html.matches(">Close<").count(), 0, "{html}");
            assert_eq!(html.matches("aria-label=\"Close\"").count(), 1, "{html}");
            for kept in [">Help<", ">Settings<"] {
                assert!(html.contains(kept), "{kept} in {html}");
            }
            let title = head.find("Welcome to Reyin").expect("title");
            let close = head.find("aria-label=\"Close\"").expect("close");
            assert!(title < close && head.contains("dialog-close"), "{head}");
            assert!(
                html.contains("data-dialog-bounds") && html.contains("data-dialog-root"),
                "{html}"
            );
            let css = include_str!("styles/welcome.css");
            let backdrop = css
                .lines()
                .find(|line| line.starts_with(".welcome {"))
                .expect("the backdrop rule");
            assert!(
                backdrop.contains("background:var(--scrim-strong)")
                    && backdrop.contains("place-items:center"),
                "the backdrop dims the workspace and centres the panel: {backdrop}"
            );
        }
        let labels: Vec<String> = edits
            .iter()
            .filter_map(|edit| match edit {
                Mutation::SetAttribute {
                    name: "aria-label",
                    value: AttributeValue::Text(text),
                    ..
                } => Some(text.clone()),
                _ => None,
            })
            .collect();
        for name in [
            "Open",
            "Templates",
            "Design",
            if cfg!(feature = "native-api") {
                "Batch job, coming soon"
            } else {
                "Batch job, in the desktop app"
            },
            if cfg!(feature = "native-api") {
                "Automations, coming soon"
            } else {
                "Automations, in the desktop app"
            },
            "Print",
        ] {
            assert!(labels.iter().any(|l| l == name), "{name} in {labels:?}");
        }
    }

    #[test]
    fn escape_closes_only_when_nothing_is_above_it() {
        fn app() -> Element {
            open_welcome();
            assert!(escape_closes(false));
            assert!(!escape_closes(true));
            close_welcome();
            assert!(!escape_closes(false));
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn help_welcome_and_file_home_open_the_screen() {
        for (menu, label) in [("Help", "Welcome"), ("File", "Home")] {
            let found = menu_bar::menus().into_iter().any(|m| {
                m.title == menu
                    && m.items.iter().any(|i| {
                        matches!(i, menu_bar::Item::Entry { label: l, cmd: Cmd::Welcome, .. } if *l == label)
                    })
            });
            assert!(found, "{menu} > {label}");
        }
        fn app() -> Element {
            let editor = use_signal(crate::initial_editor);
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            use_hook(|| {
                close_welcome();
                menu_bar::run_cmd(Cmd::Welcome, editor, selected, tab, print_opened);
                assert!(WELCOME_OPEN(), "the Welcome entry opens the screen");
                // A card command closes it again and does what the menu does.
                menu_bar::run_cmd(Cmd::GoPresets, editor, selected, tab, print_opened);
                assert!(!WELCOME_OPEN());
                assert_eq!(tab(), Tab::Presets);
                open_welcome();
                go_design(tab);
                assert!(!WELCOME_OPEN());
                assert_eq!(tab(), Tab::Design);
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[cfg(feature = "native-api")]
    #[test]
    fn the_batch_and_automation_cards_open_their_workspaces_when_the_build_has_them() {
        use reyin_editor_core::screens::{Availability, Capabilities};
        let web = Capabilities::web();
        assert_eq!(route_for(Card::Batch, &web), Route::Soon);
        assert_eq!(route_for(Card::Automations, &web), Route::Soon);
        for state in [
            Availability::Ready,
            Availability::Checking,
            Availability::DaemonNotRunning,
        ] {
            let caps = Capabilities {
                batch: state,
                automation: state,
            };
            assert_eq!(
                route_for(Card::Batch, &caps),
                Route::Run(Cmd::GoBatch),
                "{state:?}"
            );
            assert_eq!(
                route_for(Card::Automations, &caps),
                Route::Run(Cmd::GoAutomations)
            );
            assert!(enabled_for(Card::Batch, &caps));
        }
        // A build with batch only keeps the Automations card "coming soon" and its old blurb.
        let batch_only = Capabilities {
            batch: Availability::Ready,
            automation: Availability::NotInThisBuild,
        };
        assert_eq!(route_for(Card::Automations, &batch_only), Route::Soon);
        let automations = CARDS
            .iter()
            .find(|c| c.card == Card::Automations)
            .expect("card");
        assert_eq!(blurb_for(automations, &batch_only), automations.blurb);
        let ready = Capabilities {
            batch: Availability::Ready,
            automation: Availability::Ready,
        };
        assert!(blurb_for(automations, &ready).contains("paid order"));
        // The other cards do not change.
        for card in [Card::Open, Card::Templates, Card::Design, Card::Print] {
            assert_eq!(route_for(card, &ready), route_for(card, &web));
        }
    }

    /// A card the browser cannot open says where it is, in the tag and for a screen reader.
    #[cfg(not(feature = "native-api"))]
    #[test]
    fn a_card_the_browser_cannot_open_says_it_is_in_the_desktop_app() {
        assert_eq!(unavailable_tag(), "In the desktop app");
        assert_eq!(
            unavailable_label("Batch job"),
            "Batch job, in the desktop app"
        );
        assert_eq!(
            unavailable_label("Automations"),
            "Automations, in the desktop app"
        );
        let web = Capabilities::web();
        for card in [Card::Batch, Card::Automations] {
            assert!(!enabled_for(card, &web), "{card:?} stays closed");
        }
    }

    /// The Automations card describes flows, not the counters and dates of the Label data menu.
    #[test]
    fn the_automations_card_describes_flows_in_every_build() {
        let card = CARDS
            .iter()
            .find(|c| c.card == Card::Automations)
            .expect("card");
        assert_eq!(
            blurb_for(card, &Capabilities::web()),
            "Print labels by itself when something happens, like a paid order."
        );
        assert!(!card.blurb.contains("Counters"));
    }

    /// The note and the link are drawn only where the browser build is.
    #[test]
    fn the_desktop_note_is_for_the_browser_build_only() {
        assert_eq!(DESKTOP_DOWNLOAD_LINK, "Download the desktop app");
        assert_eq!(
            has_desktop_note(),
            !cfg!(any(feature = "native-api", feature = "mobile"))
        );
    }

    /// The notice that names where automations run no longer offers a hosted service.
    #[test]
    fn the_public_notice_does_not_offer_reyin_cloud() {
        assert_eq!(
            crate::PUBLIC_AUTOMATIONS_NOTICE,
            "Automations run in the Reyin desktop app, not in the browser."
        );
        assert!(!crate::PUBLIC_AUTOMATIONS_NOTICE.contains("Cloud"));
    }
}
