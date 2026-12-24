//! The app's own controls that used to sit in the top row (mockup P-15, option
//! A): Home at the left end of the toolbar, and Settings with the one red Print
//! button at the right end. They appear on every screen where printing is
//! possible (Design, Templates and Print), so Print is always in the same place.

use crate::Tab;
use crate::actions::Action;
use crate::menu_bar::Cmd;
use crate::toolbar_layout::{self, Item};
use crate::toolbar_menu::ToolbarMenu;
use crate::ui::icons::{ChevronLeft, Home, MoreDots, Print, Redo, Save, Settings, Stack, Undo};
use crate::ui::menu::{MenuEntry, MenuList, MenuRow};
use dioxus::prelude::*;
use reyin_editor_core::Editor;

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
/// Print is one plain button: it has no drop-down beside it. Batch job is
/// reached from the File menu, the Welcome card, "Use with data" in the
/// variables panel and, when it is turned on in Settings > Layout, its own
/// separate button on the Design toolbar.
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

/// The name the printer chip shows: the printer used last, else the default
/// printer, else "No printer". The chip only shows it; the Print screen is
/// where it is changed. The toolbar reads it again after every printer change.
pub(crate) fn print_target_name() -> String {
    let list = crate::print::prefs::known_printers();
    crate::print::prefs::last_used_key()
        .and_then(|key| list.get(&key).cloned())
        .or_else(|| list.default_printer().cloned())
        .map(|printer| printer.shown_name())
        .unwrap_or_else(|| "No printer".to_owned())
}

/// Whether Batch job can be used in this build and on this host.
#[cfg(feature = "native-api")]
fn batch_ready() -> bool {
    crate::capabilities().batch.is_ready()
}

/// What one command button or More row does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Cmd(Cmd),
    View(&'static str),
    ZoomActual,
    PrintTarget,
}

fn run(
    act: Act,
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    tab: Signal<Tab>,
    print_opened: Signal<bool>,
) {
    match act {
        Act::Cmd(cmd) => crate::menu_bar::run_cmd(cmd, editor, selected, tab, print_opened),
        Act::View(tool) => crate::palette::apply_view_tool(tool),
        Act::ZoomActual => *crate::menu_bar::ZOOM_CHOICE.write() = crate::ZOOM_ACTUAL,
        Act::PrintTarget => press_print(tab, print_opened),
    }
}

/// The command buttons an optional item puts on the bar: the DOM id, the
/// accessible name, what it does.
fn command_buttons(item: Item) -> Vec<(&'static str, &'static str, Cmd)> {
    match item {
        Item::UndoRedo => vec![
            ("toolbar-undo", "Undo", Cmd::Do(Action::Undo)),
            ("toolbar-redo", "Redo", Cmd::Do(Action::Redo)),
        ],
        Item::Save => vec![("toolbar-save", "Save", Cmd::Save)],
        Item::SaveTemplate => vec![(
            "toolbar-save-template",
            "Save as template",
            Cmd::SaveTemplate,
        )],
        #[cfg(feature = "native-api")]
        Item::Batch if batch_ready() => vec![("toolbar-batch", "Batch job", Cmd::GoBatch)],
        _ => Vec::new(),
    }
}

/// The More menu rows of one optional item.
fn more_rows(item: Item) -> Vec<(MenuEntry, Act)> {
    let view = crate::palette::view_tool_items(*crate::canvas::snap::SNAP.peek());
    if let Some(tool) = toolbar_layout::view_tool_id(item) {
        return view
            .into_iter()
            .filter(|t| t.id == tool)
            .map(|t| {
                let entry = if t.pressed {
                    MenuEntry::checked(t.label, "")
                } else {
                    MenuEntry::command(t.label, "")
                };
                (entry, Act::View(tool))
            })
            .collect();
    }
    match item {
        Item::ZoomActual => vec![(MenuEntry::command("Actual size (1:1)", ""), Act::ZoomActual)],
        Item::PrintTarget => vec![(
            MenuEntry::command("Choose the printer…", ""),
            Act::PrintTarget,
        )],
        _ => command_buttons(item)
            .into_iter()
            .map(|(_, label, cmd)| (MenuEntry::command(label, ""), Act::Cmd(cmd)))
            .collect(),
    }
}

/// The optional command buttons that are on the bar: Undo and Redo, Save, Save
/// as template, the printer chip and Batch job. Each calls the same command as
/// its menu row and takes its disabled state and reason from the menu bar.
#[component]
pub(crate) fn ToolbarActions(
    items: Vec<Item>,
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    tab: Signal<Tab>,
    print_opened: Signal<bool>,
) -> Element {
    let ctx = crate::menu_bar::context(editor, selected, tab);
    let buttons: Vec<_> = items
        .iter()
        .flat_map(|item| command_buttons(*item))
        .map(|(id, label, cmd)| {
            let on = crate::menu_bar::enabled(cmd, ctx);
            let reason = crate::menu_bar::disabled_reason(cmd, ctx);
            (id, label, cmd, on, if on { label } else { reason })
        })
        .collect();
    // Reading the change count makes the chip follow the printer without a reload.
    let chip = items.contains(&Item::PrintTarget).then(|| {
        let _ = crate::print::prefs::PRINTER_CHANGES();
        print_target_name()
    });
    rsx! {
        for (id, label, cmd, on, title) in buttons {
            button {
                key: "{id}",
                id: "{id}",
                class: "icon-button toolbar-action",
                r#type: "button",
                "aria-label": "{label}",
                title: "{title}",
                disabled: !on,
                onclick: move |_| run(Act::Cmd(cmd), editor, selected, tab, print_opened),
                match cmd {
                    Cmd::Do(Action::Undo) => rsx! { Undo {} },
                    Cmd::Do(Action::Redo) => rsx! { Redo {} },
                    Cmd::Save => rsx! { Save {} },
                    _ => rsx! { Stack {} },
                }
            }
        }
        if let Some(name) = chip {
            button {
                id: "toolbar-print-target",
                class: "toolbar-chip",
                r#type: "button",
                "aria-label": "Printer: {name}. Open Print to change it",
                title: "Printer: {name}. Open Print to change it",
                onclick: move |_| press_print(tab, print_opened),
                Print {}
                span { class: "toolbar-text", "{name}" }
            }
        }
    }
}

/// The More menu: the optional items the bar has no room for, as menu rows
/// with the same commands.
#[component]
pub(crate) fn MoreMenu(
    items: Vec<Item>,
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    tab: Signal<Tab>,
    print_opened: Signal<bool>,
) -> Element {
    // Shared with Back, which closes it before the app is left.
    let menu = ToolbarMenu::MoreTools;
    crate::toolbar_menu::use_close_when_gone(menu);
    let open = move || menu.is_open();
    let ctx = crate::menu_bar::context(editor, selected, tab);
    let rows: Vec<(MenuEntry, Act)> = items
        .iter()
        .flat_map(|item| more_rows(*item))
        .map(|(entry, act)| match act {
            Act::Cmd(cmd) if !crate::menu_bar::enabled(cmd, ctx) => (
                MenuEntry::blocked(entry.label, crate::menu_bar::disabled_reason(cmd, ctx)),
                act,
            ),
            _ => (entry, act),
        })
        .collect();
    if rows.is_empty() {
        return rsx! {};
    }
    let menu_rows: Vec<MenuRow> = rows
        .iter()
        .map(|(entry, _)| MenuRow::Entry(*entry))
        .collect();
    let acts: Vec<Act> = rows.iter().map(|(_, act)| *act).collect();
    rsx! {
        div { class: "toolbar-more",
            button {
                id: "toolbar-more",
                class: "toolbar-more-trigger",
                r#type: "button",
                "aria-haspopup": "menu",
                "aria-expanded": "{open()}",
                "aria-label": "More tools",
                title: "More tools",
                onclick: move |_| menu.toggle(),
                MoreDots {}
            }
            if open() {
                div { class: "toolbar-more-menu",
                    MenuList {
                        id: "toolbar-more-menu",
                        label: "More tools",
                        rows: menu_rows,
                        on_pick: move |index: usize| {
                            menu.close();
                            if let Some(act) = acts.get(index) {
                                run(*act, editor, selected, tab, print_opened);
                            }
                        },
                        on_close: move |_| {
                            menu.close();
                            crate::library_panel::focus_after_render("toolbar-more");
                        },
                    }
                }
                div {
                    class: "menu-backdrop",
                    onmousedown: move |e| { e.prevent_default(); menu.close(); },
                }
            }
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

    #[test]
    fn each_optional_button_runs_its_menu_command_and_batch_needs_a_ready_host() {
        let ids = |item| {
            command_buttons(item)
                .into_iter()
                .map(|(id, _, cmd)| (id, cmd))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(Item::UndoRedo),
            [
                ("toolbar-undo", Cmd::Do(Action::Undo)),
                ("toolbar-redo", Cmd::Do(Action::Redo))
            ]
        );
        assert_eq!(ids(Item::Save), [("toolbar-save", Cmd::Save)]);
        assert_eq!(
            ids(Item::SaveTemplate),
            [("toolbar-save-template", Cmd::SaveTemplate)]
        );
        // The web build has no Batch job, and a native host that is still
        // checking does not offer it either.
        #[cfg(not(feature = "native-api"))]
        assert!(ids(Item::Batch).is_empty());
        #[cfg(feature = "native-api")]
        {
            fn app() -> Element {
                use_hook(|| {
                    *crate::screens::state::CAPS.write() =
                        reyin_editor_core::screens::Capabilities::desktop_checking();
                    assert!(command_buttons(Item::Batch).is_empty());
                    *crate::screens::state::CAPS.write() =
                        reyin_editor_core::screens::Capabilities {
                            batch: reyin_editor_core::screens::Availability::Ready,
                            automation: reyin_editor_core::screens::Availability::Ready,
                        };
                    assert_eq!(command_buttons(Item::Batch)[0].2, Cmd::GoBatch);
                });
                rsx! {}
            }
            VirtualDom::new(app).rebuild_in_place();
        }
        // A More row runs the same command as the button.
        fn rows_app() -> Element {
            use_hook(|| {
                let rows = more_rows(Item::Save);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].1, Act::Cmd(Cmd::Save));
                assert_eq!(more_rows(Item::ViewGrid)[0].1, Act::View("grid"));
            });
            rsx! {}
        }
        VirtualDom::new(rows_app).rebuild_in_place();
    }

    #[test]
    fn the_buttons_keep_their_names_and_the_more_menu_says_it_is_a_menu() {
        fn app() -> Element {
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None);
            let items = vec![
                Item::UndoRedo,
                Item::Save,
                Item::SaveTemplate,
                Item::PrintTarget,
            ];
            rsx! {
                div { "data-toolbar": "compact",
                    ToolbarActions { items: items.clone(), editor, selected, tab, print_opened }
                    MoreMenu { items, editor, selected, tab, print_opened }
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        for name in ["Undo", "Redo", "Save", "Save as template"] {
            assert!(
                html.contains(&format!("aria-label=\"{name}\"")),
                "{name}: {html}"
            );
        }
        assert!(html.contains("id=\"toolbar-print-target\""), "{html}");
        assert!(html.contains("Open Print to change it"), "{html}");
        assert!(html.contains("aria-haspopup=\"menu\""), "{html}");
        assert!(html.contains("aria-label=\"More tools\""), "{html}");
    }

    /// The More menu opens and closes by the shared state that Back also closes (a menu that
    /// kept its own state would pass every other test and leave Back skipping it).
    #[test]
    fn the_more_menu_is_open_exactly_when_the_shared_state_says_so() {
        use crate::toolbar_menu::{ToolbarMenu, close_all};
        fn app() -> Element {
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None);
            rsx! { MoreMenu { items: vec![Item::Save], editor, selected, tab, print_opened } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        assert!(!dioxus_ssr::render(&dom).contains("toolbar-more-menu"));
        dom.in_runtime(|| ToolbarMenu::MoreTools.toggle());
        dom.render_immediate_to_vec();
        let open = dioxus_ssr::render(&dom);
        assert!(open.contains("class=\"toolbar-more-menu\""), "{open}");
        assert!(open.contains("aria-expanded=\"true\""), "{open}");
        // What Back does closes it, and opening another menu does too.
        dom.in_runtime(close_all);
        dom.render_immediate_to_vec();
        assert!(!dioxus_ssr::render(&dom).contains("toolbar-more-menu"));
        dom.in_runtime(|| ToolbarMenu::MoreTools.toggle());
        dom.in_runtime(|| ToolbarMenu::Fit.toggle());
        dom.render_immediate_to_vec();
        assert!(!dioxus_ssr::render(&dom).contains("toolbar-more-menu"));
    }

    #[test]
    fn the_printer_chip_follows_a_printer_change_without_a_reload() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        use crate::print::prefs;
        use crate::printer_picker::FIELD;
        fn app() -> Element {
            let tab = use_signal(|| Tab::Design);
            let print_opened = use_signal(|| false);
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None);
            rsx! { ToolbarActions { items: vec![Item::PrintTarget], editor, selected, tab, print_opened } }
        }
        // A printer this platform restores, then a nickname for it.
        let choice = if cfg!(feature = "desktop") {
            format!("n|chip-1{FIELD}usb{FIELD}1:1{FIELD}generic-tspl-203")
        } else {
            "http://127.0.0.1:8701".to_owned()
        };
        crate::storage::write_setting("print-printer-settings", "{\"version\":2,\"printers\":[]}");
        crate::storage::write_setting("print-last-printer", "");
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        assert!(dioxus_ssr::render(&dom).contains("No printer"));
        dom.in_runtime(|| assert!(prefs::save_last_printer(&choice)));
        dom.render_immediate_to_vec();
        let html = dioxus_ssr::render(&dom);
        assert!(!html.contains("No printer"), "a chosen printer: {html}");
        dom.in_runtime(|| {
            prefs::rename_printer(&prefs::printer_key(&choice), "Front desk").expect("renamed")
        });
        dom.render_immediate_to_vec();
        assert!(dioxus_ssr::render(&dom).contains("Front desk"));
        crate::storage::write_setting("print-last-printer", "");
        crate::storage::write_setting("print-printer-settings", "{\"version\":2,\"printers\":[]}");
    }
}
