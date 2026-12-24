//! Which of the Design toolbar's small menus is open: Panels, More tools or Fit. One owner for the
//! three, so the phone's Back button can close whichever is open before it leaves the app, and so
//! opening one closes another.

use dioxus::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolbarMenu {
    Panels,
    MoreTools,
    Fit,
}

static OPEN: GlobalSignal<Option<ToolbarMenu>> = Signal::global(|| None);

impl ToolbarMenu {
    /// Reactive: a component that reads it draws again when the menu opens or closes.
    pub(crate) fn is_open(self) -> bool {
        OPEN() == Some(self)
    }

    /// The button of the menu: closed opens it (and closes any other), open closes it.
    pub(crate) fn toggle(self) {
        let next = after_toggle(*OPEN.peek(), self);
        *OPEN.write() = next;
    }

    pub(crate) fn close(self) {
        if *OPEN.peek() == Some(self) {
            *OPEN.write() = None;
        }
    }
}

/// Closes `menu` when its component is taken off the page (a rotation or a resize that drops it
/// from the toolbar) or when the Design screen is left (its toolbar stays mounted, only hidden). An
/// open state that outlived the menu would count as the top layer for Back, which would then close
/// nothing anyone can see.
pub(crate) fn use_close_when_gone(menu: ToolbarMenu) {
    use_drop(move || menu.close());
    use_effect(move || {
        if !crate::menu_bar::DESIGN_OPEN() {
            menu.close();
        }
    });
}

const FIT_TRIGGER_ID: &str = "zoom-menu-trigger";

/// The Fit menu of the layouts without a docked rail: the zoom level on the button, the zoom
/// controls (`children`) in the menu.
#[component]
pub(crate) fn FitMenu(label: String, children: Element) -> Element {
    use_close_when_gone(ToolbarMenu::Fit);
    rsx! {
        details {
            class: "zoom-menu",
            open: ToolbarMenu::Fit.is_open(),
            onkeydown: move |e| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                    ToolbarMenu::Fit.close();
                }
            },
            summary {
                id: "{FIT_TRIGGER_ID}",
                title: "Zoom",
                onclick: move |e| {
                    // The browser would flip `open` itself after this press, and undo the change
                    // the shared state has just made: the state alone opens and closes the menu.
                    e.prevent_default();
                    ToolbarMenu::Fit.toggle();
                },
                "{label}"
            }
            div {
                class: "zoom-menu-body",
                // Pressing a zoom button closes the menu.
                onclick: move |_| ToolbarMenu::Fit.close(),
                {children}
            }
        }
    }
}

/// Whether any of the three is open now (for Back; does not subscribe).
pub(crate) fn any_open() -> bool {
    OPEN.peek().is_some()
}

/// Closes whichever is open.
pub(crate) fn close_all() {
    *OPEN.write() = None;
}

fn after_toggle(open: Option<ToolbarMenu>, pressed: ToolbarMenu) -> Option<ToolbarMenu> {
    (open != Some(pressed)).then_some(pressed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_opens_its_menu_closes_another_and_closes_itself() {
        use ToolbarMenu::{Fit, MoreTools, Panels};
        assert_eq!(after_toggle(None, Fit), Some(Fit));
        assert_eq!(after_toggle(Some(Fit), Fit), None);
        assert_eq!(after_toggle(Some(Panels), MoreTools), Some(MoreTools));
    }

    #[test]
    fn the_shared_state_opens_and_closes_one_menu_at_a_time() {
        fn page() -> Element {
            use_hook(|| {
                close_all();
                ToolbarMenu::Fit.toggle();
                assert!(any_open() && ToolbarMenu::Fit.is_open());
                ToolbarMenu::Panels.toggle();
                assert!(ToolbarMenu::Panels.is_open() && !ToolbarMenu::Fit.is_open());
                // Closing a menu that is not the open one changes nothing.
                ToolbarMenu::Fit.close();
                assert!(ToolbarMenu::Panels.is_open());
                close_all();
                assert!(!any_open());
            });
            rsx! {}
        }
        let mut dom = VirtualDom::new(page);
        dom.rebuild_in_place();
    }

    static DRAWN: GlobalSignal<bool> = Signal::global(|| true);

    fn drawn_page() -> VirtualDom {
        fn page() -> Element {
            rsx! { if DRAWN() { FitMenu { label: "Fit", "zoom controls" } } }
        }
        let mut dom = VirtualDom::new(page);
        dom.rebuild_in_place();
        dom
    }

    /// One press opens the menu and the next closes it. The browser's own toggle is off, or it
    /// would undo each change and the first press would seem to do nothing.
    #[test]
    fn each_press_of_fit_changes_the_menu_once() {
        use crate::inspector_tests::{click_event, element_id, install_test_converter};
        install_test_converter();
        fn page() -> Element {
            rsx! { FitMenu { label: "Fit", "zoom controls" } }
        }
        let mut dom = VirtualDom::new(page);
        let trigger = element_id(&dom.rebuild_to_vec(), FIT_TRIGGER_ID);
        for open in [true, false] {
            let press = click_event();
            dom.runtime().handle_event("click", press.clone(), trigger);
            dom.render_immediate_to_vec();
            assert_eq!(dom.in_runtime(|| ToolbarMenu::Fit.is_open()), open);
            assert!(!press.default_action_enabled(), "the browser flips it too");
        }
    }

    /// Fit open, then the layout drops the Fit menu (a docked layout draws no such menu): the
    /// open state goes with it, so Back is not spent on a menu nobody can see.
    #[test]
    fn a_menu_the_layout_drops_does_not_stay_open() {
        let mut dom = drawn_page();
        dom.in_runtime(|| ToolbarMenu::Fit.toggle());
        assert!(dom.in_runtime(any_open));
        dom.in_runtime(|| *DRAWN.write() = false);
        dom.render_immediate_to_vec();
        assert!(
            !dom.in_runtime(any_open),
            "Back would close a menu that is not there"
        );
    }

    /// The Design toolbar stays mounted, hidden, while Print is shown: an open menu must not wait
    /// there for the next Back (a screen reader's click on the Print tab sends no pointer event
    /// that would close it).
    #[test]
    fn leaving_the_design_screen_closes_the_open_menu() {
        let mut dom = drawn_page();
        dom.in_runtime(|| ToolbarMenu::Fit.toggle());
        // The open menu is drawn first, as on a screen: effects wait while a redraw is due.
        dom.render_immediate_to_vec();
        assert!(dom.in_runtime(any_open));
        dom.in_runtime(|| *crate::menu_bar::DESIGN_OPEN.write() = false);
        dom.process_events();
        assert!(!dom.in_runtime(any_open));
    }
}
