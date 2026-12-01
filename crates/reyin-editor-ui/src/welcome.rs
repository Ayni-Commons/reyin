//! The Welcome screen (mockup P-14, layout V1): six cards in a 3 x 2 grid shown
//! at startup unless the user turned it off. Open, Templates, Design and Print
//! do what their menu commands do; Batch job and Automations are not built yet
//! and are shown dimmed with "Coming soon" and no behaviour at all.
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
pub(crate) static WELCOME_OPEN: GlobalSignal<bool> = Signal::global(load_show_at_startup);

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

/// Every card, in grid order. Hints are listed only where the key really works.
pub(crate) const CARDS: [CardInfo; 6] = [
    CardInfo {
        card: Card::Open,
        title: "Open",
        blurb: "Open a label file from your computer.",
        hint: "Cmd/Ctrl+O",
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
        hint: "Esc",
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
        blurb: "Counters, dates and rules that fill labels for you.",
        hint: "",
    },
    CardInfo {
        card: Card::Print,
        title: "Print",
        blurb: "Pick a printer and print the label you have open.",
        hint: desktop_only("Cmd/Ctrl+P"),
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

/// What a card says when the build has `capabilities`: the Automations card of a build that has
/// automation describes flows (mockup P-30), not counters and dates.
pub(crate) fn blurb_for(info: &CardInfo, capabilities: &Capabilities) -> &'static str {
    #[cfg(all(feature = "wasm-public", not(feature = "native-api")))]
    if info.card == Card::Automations {
        return crate::PUBLIC_AUTOMATIONS_NOTICE;
    }
    if info.card == Card::Automations && enabled_for(Card::Automations, capabilities) {
        "Print labels by itself when something happens, like a paid order."
    } else {
        info.blurb
    }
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

/// Make the page behind the screen unreachable (no Tab stops, hidden from
/// screen readers) while it is open, and give the first card the focus.
pub(crate) fn use_underlay() {
    let mut was_open = use_signal(|| false);
    use_effect(move || {
        let open = WELCOME_OPEN();
        let was = *was_open.peek();
        was_open.set(open);
        // After closing, the focused card is gone: hand the focus back to the app
        // so keyboard shortcuts keep working.
        // Opening also installs the script that moves a dialog by its header.
        let opened;
        let js = if open {
            opened = format!(
                "setTimeout(() => {{ document.querySelectorAll('main.page > .screen').forEach((el) => el.setAttribute('inert', '')); document.getElementById('welcome-card-0')?.focus(); }}, 0);\n{}",
                crate::ui::dialog::DRAG_SCRIPT
            );
            opened.as_str()
        } else if was {
            "setTimeout(() => { document.querySelectorAll('main.page > .screen').forEach((el) => el.removeAttribute('inert')); document.querySelector('.app')?.focus(); }, 0)"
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
                                let unavailable = cfg!(all(feature = "wasm-public", not(feature = "native-api")))
                                    && card == Card::Automations;
                                let label = if on {
                                    info.title.to_string()
                                } else if unavailable {
                                    "Automations unavailable".to_string()
                                } else {
                                    format!("{}, coming soon", info.title)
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
                                                span { class: "welcome-soon", if unavailable { "Unavailable" } else { "Coming soon" } }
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
        #[cfg(all(feature = "wasm-public", not(feature = "native-api")))]
        {
            let html = dioxus_ssr::render(&dom);
            assert!(html.contains(">Unavailable</span>"));
            assert!(html.contains(crate::PUBLIC_AUTOMATIONS_NOTICE));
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
            "Batch job, coming soon",
            if cfg!(all(feature = "wasm-public", not(feature = "native-api"))) {
                "Automations unavailable"
            } else {
                "Automations, coming soon"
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
}
