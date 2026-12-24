//! The narrow-web navigation: a right-side menu drawer opened from the header,
//! with Design and Print moved to a bottom bar. The drawer reuses the one menu
//! definition (`menu_bar::menus`), the one applicability rule
//! (`menu_bar::enabled`) and the one dispatcher (`menu_bar::run_cmd`), and it
//! uses the browser's native `<dialog>` element so modal focus containment,
//! background inertness and Escape come from the platform rather than a
//! hand-written focus trap. Desktop keeps its native system menu and the
//! left-aligned mode row at every width.

use crate::Tab;
use crate::menu_bar::{self, Cmd, Ctx, Item};
use dioxus::prelude::*;
use reyin_editor_core::Editor;

/// Whether the narrow-web menu drawer is open. The trigger's `aria-expanded`
/// and the dialog's modal state are kept in step through this signal, so a
/// close that happens in the DOM (Escape, backdrop) also updates the page.
pub(crate) static OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// The fixed ids the scripts use. They are constants, never user text.
const DIALOG_ID: &str = "mobile-menu";
const CLOSE_ID: &str = "mobile-menu-close";

/// A titled group of commands, as the drawer draws it.
pub(crate) struct Section {
    pub(crate) title: &'static str,
    pub(crate) items: Vec<Entry>,
}

/// One command in the drawer. `hint` is the shortcut, empty in the phone app (a touch screen has
/// no keys to press it with) but kept in a narrow browser window, where a keyboard may be;
/// `reason` says how to enable a greyed command (empty when it can run), a visible line instead
/// of a squeezed right-hand hint.
pub(crate) struct Entry {
    pub(crate) label: &'static str,
    pub(crate) hint: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) cmd: Cmd,
    pub(crate) enabled: bool,
    pub(crate) checked: bool,
}

/// The shortcut the drawer shows for a menu entry: none in the phone app.
fn shown_hint(hint: &'static str) -> &'static str {
    if cfg!(kind_mobile) { "" } else { hint }
}

/// The reason a greyed command gives, worded for a phone: it has no Design tab, it goes to Design.
fn phone_reason(reason: &'static str) -> &'static str {
    if reason == menu_bar::NEEDS_DESIGN {
        "Go to Design to use this."
    } else {
        reason
    }
}

/// The drawer's inventory and applicability, built from the one menu definition
/// and the one rule, so the drawer can never drift from the menu bar. Titled
/// sections replace the separators.
pub(crate) fn sections(ctx: Ctx, checks: menu_bar::Checks) -> Vec<Section> {
    menu_bar::menus_shown()
        .into_iter()
        .map(|menu| Section {
            title: menu.title,
            items: menu
                .items
                .into_iter()
                .filter_map(|item| match item {
                    Item::Sep => None,
                    Item::Entry { label, hint, cmd } => Some(Entry {
                        label,
                        hint: shown_hint(hint),
                        reason: phone_reason(menu_bar::disabled_reason(cmd, ctx)),
                        cmd,
                        enabled: menu_bar::enabled(cmd, ctx),
                        checked: menu_bar::checked(cmd, checks),
                    }),
                })
                .collect(),
        })
        .collect()
}

/// The ordering contract for a chosen command: close the drawer first (clear
/// the page state) and return the command, so the caller dispatches only after
/// the modal is gone. Pure, so the order is testable without a browser.
pub(crate) fn command_after_close(cmd: Cmd, open: &mut bool) -> Cmd {
    *open = false;
    cmd
}

/// Whether the drawer is open, for the page-level Escape guard.
pub(crate) fn is_open() -> bool {
    *OPEN.peek()
}

/// Open from the header trigger. Any wide dropdown or canvas context menu is
/// hidden first; this never changes mode, opens Print or starts discovery.
pub(crate) fn open_from_trigger() {
    *menu_bar::OPEN_MENU.write() = None;
    *crate::actions::MENU.write() = None;
    *OPEN.write() = true;
}

/// Close the drawer. Focus and the DOM close are handled by the callers, which
/// know whether a command is about to run.
pub(crate) fn dismiss() {
    *OPEN.write() = false;
}

/// Close the drawer the way its Close button does, so the trigger gets the focus back (Back
/// uses it).
pub(crate) fn close() {
    dismiss();
    web::close_and_focus_trigger();
}

/// Run a command chosen in the drawer. The drawer closes and the trigger gets
/// focus before the command runs, so a dialog the command opens (Help, Browse
/// presets) is free to take focus afterwards; nothing steals it back later.
pub(crate) fn activate(
    cmd: Cmd,
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    tab: Signal<Tab>,
    print_opened: Signal<bool>,
) {
    let mut open = OPEN.write();
    let cmd = command_after_close(cmd, &mut open);
    drop(open);
    web::close_and_focus_trigger();
    menu_bar::run_cmd(cmd, editor, selected, tab, print_opened);
}

/// The header trigger. Visible at the narrow breakpoint only (CSS); the wide
/// menu bar stays in the header for wide web.
#[component]
pub(crate) fn MobileMenuTrigger() -> Element {
    let open = OPEN();
    rsx! {
        button {
            class: "mobile-menu-trigger",
            r#type: "button",
            "aria-haspopup": "dialog",
            "aria-controls": DIALOG_ID,
            "aria-expanded": "{open}",
            onclick: move |_| open_from_trigger(),
            "Menu"
        }
    }
}

/// The right-side drawer, rendered as a sibling of the zoomed app shell so the
/// native modal and its ::backdrop are not affected by the editor's CSS zoom.
#[component]
pub(crate) fn MobileMenu(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    tab: Signal<Tab>,
    print_opened: Signal<bool>,
) -> Element {
    // Only build the command list while the drawer is open, so a closed drawer
    // does not re-run the editor reads on every keystroke or drag.
    let groups = if OPEN() {
        sections(
            menu_bar::context(editor, selected, tab),
            menu_bar::Checks::current(),
        )
    } else {
        Vec::new()
    };

    // Show or hide the native modal whenever the page state changes.
    use_effect(move || {
        if OPEN() {
            web::open_dialog();
        } else {
            web::close_dialog();
        }
    });

    // One long-lived listener owns the dialog's own close, the backdrop press and
    // the responsive breakpoint, so the page state never disagrees with the DOM.
    let mut watching = use_signal(|| false);
    use_effect(move || {
        if watching() {
            return;
        }
        watching.set(true);
        spawn(async move {
            let mut eval = document::eval(WATCH_SCRIPT);
            while let Ok(message) = eval.recv::<String>().await {
                match message.as_str() {
                    "backdrop" => {
                        dismiss();
                        web::close_and_focus_trigger();
                    }
                    "wide" if *OPEN.peek() => {
                        dismiss();
                        web::close_and_focus_wide();
                    }
                    "closed" if *OPEN.peek() => dismiss(),
                    // Crossing to narrow hides the wide menu bar; clear any open
                    // wide dropdown so its invisible backdrop cannot cover the app.
                    "narrow" => {
                        let had_menu = menu_bar::OPEN_MENU.peek().is_some();
                        *menu_bar::OPEN_MENU.write() = None;
                        *crate::actions::MENU.write() = None;
                        if had_menu {
                            web::close_and_focus_trigger();
                        }
                    }
                    _ => {}
                }
            }
        });
    });

    // Never leave the breakpoint listener behind.
    use_drop(web::teardown);

    rsx! {
        dialog {
            id: DIALOG_ID,
            class: "mobile-menu",
            "aria-labelledby": "mobile-menu-title",
            oncancel: move |e| {
                // Close through our own path so the trigger gets focus.
                e.prevent_default();
                dismiss();
                web::close_and_focus_trigger();
            },
            onkeydown: move |e| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                }
            },
            header { class: "mobile-menu-head",
                h2 { id: "mobile-menu-title", "Menu" }
                button {
                    id: CLOSE_ID,
                    class: "small",
                    r#type: "button",
                    onclick: move |_| close(),
                    "Close"
                }
            }
            nav { class: "mobile-menu-list", "aria-label": "Editor commands",
                for group in groups {
                    section { key: "{group.title}",
                        h3 { "{group.title}" }
                        for entry in group.items {
                            button {
                                key: "{entry.label}",
                                class: "mobile-menu-item",
                                r#type: "button",
                                disabled: !entry.enabled,
                                // The title is only the disabled reason; a shortcut,
                                // where one is shown, has its own visible span.
                                title: entry.reason,
                                "aria-current": "{entry.checked}",
                                onclick: move |_| activate(entry.cmd, editor, selected, tab, print_opened),
                                span { class: "mobile-menu-label",
                                    span { if entry.checked { "✓ {entry.label}" } else { "{entry.label}" } }
                                    if !entry.reason.is_empty() {
                                        span { class: "mobile-menu-note", "{entry.reason}" }
                                    }
                                }
                                if !entry.hint.is_empty() {
                                    span { class: "menu-hint", "{entry.hint}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Attach the dialog listeners and the breakpoint helper once, then stay alive
/// so the listeners keep reporting through `dioxus.send` (which is safe to call
/// from any DOM callback; the Rust side runs inside the Dioxus runtime).
const WATCH_SCRIPT: &str = r#"
const d = document.getElementById('mobile-menu');
const listeners = new AbortController();
const options = { signal: listeners.signal };
if (d) {
    d.addEventListener('pointerdown', (e) => {
        d.__reyinDownOutside = (e.target === d);
    }, options);
    d.addEventListener('pointerup', (e) => {
        if (e.target === d && d.__reyinDownOutside) {
            d.__reyinDownOutside = false;
            dioxus.send('backdrop');
        }
    }, options);
    d.addEventListener('close', () => dioxus.send('closed'), options);
}
const root = document.documentElement;
let header = root.dataset.header;
const observer = new MutationObserver(() => {
    if (root.dataset.header === header) return;
    header = root.dataset.header;
    dioxus.send(header === 'full' ? 'wide' : 'narrow');
});
observer.observe(root, { attributes: true, attributeFilter: ['data-header'] });
window.__reyinMenuCleanup = () => {
    observer.disconnect();
    listeners.abort();
};
await new Promise(() => {});
"#;

#[cfg(any(target_arch = "wasm32", kind_mobile))]
mod web {
    use super::*;

    const OPEN_SCRIPT: &str = r#"
const d = document.getElementById('mobile-menu');
if (d) {
    if (!d.open) {
        try { d.showModal(); } catch (e) { d.setAttribute('open', ''); }
    }
    const c = document.getElementById('mobile-menu-close');
    if (c) c.focus();
}
"#;

    const CLOSE_SCRIPT: &str = r#"
const d = document.getElementById('mobile-menu');
if (d && d.open) { d.close(); }
"#;

    const CLOSE_FOCUS_TRIGGER_SCRIPT: &str = r#"
const d = document.getElementById('mobile-menu');
if (d && d.open) { d.close(); }
const t = document.querySelector('.welcome .mobile-menu-trigger') || document.querySelector('.screen:not([hidden]) .mobile-menu-trigger');
if (t) t.focus();
"#;

    const CLOSE_FOCUS_WIDE_SCRIPT: &str = r#"
const d = document.getElementById('mobile-menu');
const inside = !!(d && d.contains(document.activeElement));
if (d && d.open) { d.close(); }
if (inside) {
    setTimeout(() => {
        const t = document.querySelector('.menubar .menu-title') || document.querySelector('.app');
        if (t) t.focus();
    }, 0);
}
"#;

    pub(crate) fn open_dialog() {
        let _ = document::eval(OPEN_SCRIPT);
    }

    pub(crate) fn close_dialog() {
        let _ = document::eval(CLOSE_SCRIPT);
    }

    pub(crate) fn close_and_focus_trigger() {
        let _ = document::eval(CLOSE_FOCUS_TRIGGER_SCRIPT);
    }

    pub(crate) fn close_and_focus_wide() {
        let _ = document::eval(CLOSE_FOCUS_WIDE_SCRIPT);
    }

    pub(crate) fn teardown() {
        let _ = document::eval("window.__reyinMenuCleanup?.(); delete window.__reyinMenuCleanup;");
    }
}

#[cfg(not(any(target_arch = "wasm32", kind_mobile)))]
mod web {
    pub(crate) fn open_dialog() {}
    pub(crate) fn close_dialog() {}
    pub(crate) fn close_and_focus_trigger() {}
    #[allow(dead_code)]
    pub(crate) fn close_and_focus_wide() {}
    pub(crate) fn teardown() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(design: bool, selected: bool) -> Ctx {
        Ctx {
            design,
            has_selection: selected,
            can_paste: false,
            can_modify: selected,
            at_top: false,
            at_bottom: false,
            locked: false,
            recent: false,
        }
    }

    fn enabled_for(context: Ctx, label: &str) -> Option<bool> {
        sections(context, menu_bar::Checks::default())
            .iter()
            .flat_map(|s| &s.items)
            .find(|e| e.label == label)
            .map(|e| e.enabled)
    }

    #[test]
    fn the_drawer_reuses_every_bar_command() {
        let bar = menu_bar::menus();
        let drawer = sections(ctx(true, true), menu_bar::Checks::default());
        assert_eq!(drawer.len(), bar.len());
        for (drawn, menu) in drawer.iter().zip(bar.iter()) {
            assert_eq!(drawn.title, menu.title);
            let labels: Vec<_> = menu
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Entry { label, .. } => Some(*label),
                    Item::Sep => None,
                })
                .collect();
            let drawn_labels: Vec<_> = drawn.items.iter().map(|e| e.label).collect();
            assert_eq!(drawn_labels, labels, "{}", menu.title);
        }
    }

    /// The phone app's menu shows no "Cmd/Ctrl+Z" (a touch screen has no keys) while a narrow
    /// browser window keeps its hints (a keyboard may be there), and a greyed command on the
    /// Print screen says to go to Design, not to open a tab the phone does not have. The menu
    /// bar of a wide window keeps both its hints and its words.
    #[test]
    fn the_phone_menu_has_no_keyboard_hints_and_says_go_to_design() {
        use crate::palette::Kind;
        let print = sections(ctx(false, false), menu_bar::Checks::default());
        let entries: Vec<_> = print.iter().flat_map(|s| &s.items).collect();
        if cfg!(kind_mobile) {
            assert!(
                entries.iter().all(|e| e.hint.is_empty()),
                "no shortcut is drawn in the phone app"
            );
        } else {
            let hinted = entries.iter().find(|e| !e.hint.is_empty());
            assert!(hinted.is_some(), "a browser window keeps its hints");
        }
        let reasons: Vec<_> = entries
            .iter()
            .filter(|e| !e.reason.is_empty())
            .map(|e| e.reason)
            .collect();
        assert!(
            reasons.contains(&"Go to Design to use this."),
            "{reasons:?}"
        );
        assert!(
            !reasons.iter().any(|r| r.contains("Design tab")),
            "{reasons:?}"
        );
        let bar = menu_bar::disabled_reason(Cmd::Insert(Kind::Text), ctx(false, false));
        assert_eq!(bar, "Open the Design tab to use this.");
        assert!(
            menu_bar::menus_shown()
                .iter()
                .flat_map(|m| &m.items)
                .any(|i| matches!(i, Item::Entry { hint, .. } if !hint.is_empty())),
            "the wide menu keeps its hints"
        );
    }

    #[test]
    fn the_drawer_greys_out_what_cannot_run() {
        let design = ctx(true, false);
        let with_selection = ctx(true, true);
        let print = ctx(false, false);
        // A selection-only command follows the selection...
        assert_eq!(enabled_for(design, "Delete element"), Some(false));
        assert_eq!(enabled_for(with_selection, "Delete element"), Some(true));
        // ...editing is off on the Print screen but navigation stays on...
        assert_eq!(enabled_for(print, "Delete element"), Some(false));
        assert_eq!(enabled_for(print, "Print…"), Some(true));
        assert_eq!(enabled_for(print, "Settings…"), Some(true));
    }

    #[test]
    fn the_drawer_ticks_toggles_and_explains_greyed_commands() {
        let checks = menu_bar::Checks {
            snap: true,
            zoom: 0,
            ..Default::default()
        };
        let drawer = sections(ctx(true, false), checks);
        let ticked: Vec<_> = drawer
            .iter()
            .flat_map(|s| &s.items)
            .filter(|e| e.checked)
            .map(|e| e.label)
            .collect();
        assert!(ticked.contains(&"Snap to guides and grid"));
        assert!(!ticked.contains(&"Label properties…"));
        assert!(ticked.contains(&"Zoom: fit to window"));
        for entry in drawer.iter().flat_map(|s| &s.items) {
            assert_eq!(entry.enabled, entry.reason.is_empty(), "{}", entry.label);
        }
    }

    #[test]
    fn the_shipped_dom_hooks_stay_wired() {
        // The backdrop and breakpoint rules live in the script the browser runs.
        // These invariants point at the shipped string, not at a Rust mirror, so
        // deleting or renaming a hook fails the test.
        assert_eq!(DIALOG_ID, "mobile-menu");
        assert_eq!(CLOSE_ID, "mobile-menu-close");
        for needle in [
            "getElementById('mobile-menu')",
            "pointerdown",
            "e.target === d",
            "d.__reyinDownOutside",
            "dioxus.send('backdrop')",
            "dioxus.send('closed')",
            "attributeFilter: ['data-header']",
            "header === 'full' ? 'wide' : 'narrow'",
            "observer.disconnect()",
            "await new Promise",
        ] {
            assert!(WATCH_SCRIPT.contains(needle), "watch script lost: {needle}");
        }
    }

    #[test]
    fn a_chosen_command_closes_before_it_dispatches() {
        let mut open = true;
        let dispatched = command_after_close(Cmd::Shortcuts, &mut open);
        assert!(!open, "the drawer must close before the command runs");
        assert_eq!(dispatched, Cmd::Shortcuts);
    }

    #[test]
    fn the_drawer_and_trigger_mount() {
        fn page() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            rsx! {
                MobileMenuTrigger {}
                MobileMenu { editor, selected, tab, print_opened }
            }
        }
        let mut dom = VirtualDom::new(page);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
