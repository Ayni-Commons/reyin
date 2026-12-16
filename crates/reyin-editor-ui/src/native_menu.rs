//! The menu bar in the operating system's own menu (macOS top bar, or the
//! window menu on Windows and Linux). Built from the same data as the web menu
//! bar (`menu_bar::menus`); a chosen item comes back as a [`Cmd`] through
//! [`cmd_for`].

use crate::menu_bar::{self, Checks, Cmd, Ctx, Item};
use dioxus::desktop::muda::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use std::cell::RefCell;

thread_local! {
    /// What the items were last greyed for, so `refresh` only works when it changed.
    static LAST: RefCell<Option<(Ctx, Checks)>> = const { RefCell::new(None) };
    /// The items that show a check mark, to tick them as the editor changes.
    static CHECKS: RefCell<Vec<(Cmd, CheckMenuItem)>> = const { RefCell::new(Vec::new()) };
    /// Every custom item with what it does, to grey items out as the editor changes.
    static ITEMS: RefCell<Vec<(Cmd, MenuItem)>> = const { RefCell::new(Vec::new()) };
}

const ID_PREFIX: &str = "reyin:";

fn id_of(menu: usize, item: usize) -> String {
    format!("{ID_PREFIX}{menu}:{item}")
}

/// The command for a menu event id (`None` for the system's own items).
pub(crate) fn cmd_for(id: &str) -> Option<Cmd> {
    let rest = id.strip_prefix(ID_PREFIX)?;
    if rest == "about" {
        return Some(Cmd::About);
    }
    if rest == "settings" {
        return Some(Cmd::OpenSettings);
    }
    let (m, i) = rest.split_once(':')?;
    let (m, i): (usize, usize) = (m.parse().ok()?, i.parse().ok()?);
    match menu_bar::menus_shown().get(m)?.items.get(i)? {
        Item::Entry { cmd, .. } => Some(*cmd),
        Item::Sep => None,
    }
}

/// The whole menu: the app menu, then every menu of `menu_bar::menus`, then Window.
pub(crate) fn build() -> Menu {
    let menu = Menu::new();
    let mut registry: Vec<(Cmd, MenuItem)> = Vec::new();
    let mut checks: Vec<(Cmd, CheckMenuItem)> = Vec::new();

    // First submenu = the application menu on macOS (named after the app).
    let app = Submenu::new("reyin", true);
    let about = MenuItem::with_id(format!("{ID_PREFIX}about"), "About reyin", true, None);
    registry.push((Cmd::About, about.clone()));
    let _ = app.append(&about);
    // The one Settings entry in the system menu (Cmd+, on macOS); it is also in File.
    let settings = MenuItem::with_id(
        format!("{ID_PREFIX}settings"),
        "Settings…",
        true,
        "CmdOrCtrl+,".parse().ok(),
    );
    registry.push((Cmd::OpenSettings, settings.clone()));
    let _ = app.append(&settings);
    let _ = app.append(&PredefinedMenuItem::separator());
    #[cfg(target_os = "macos")]
    {
        let _ = app.append(&PredefinedMenuItem::services(None));
        let _ = app.append(&PredefinedMenuItem::separator());
    }
    let _ = app.append_items(&[
        &PredefinedMenuItem::hide(None),
        &PredefinedMenuItem::hide_others(None),
        &PredefinedMenuItem::show_all(None),
        &PredefinedMenuItem::separator(),
    ]);
    // Not the system's own Quit: it ends the process without asking about unsaved changes.
    let _ = app.append(&MenuItem::with_id(
        crate::close_guard::QUIT_ID,
        "Quit reyin",
        true,
        "CmdOrCtrl+Q".parse().ok(),
    ));
    let _ = menu.append(&app);

    for (m, data) in menu_bar::menus_shown().iter().enumerate() {
        let sub = Submenu::new(data.title, true);
        let mut native_clipboard_added = false;
        for (i, item) in data.items.iter().enumerate() {
            match item {
                Item::Sep => {
                    let _ = sub.append(&PredefinedMenuItem::separator());
                }
                Item::Entry { label, cmd, .. } => {
                    // Text fields keep the system's own Cut, Copy, Paste and Select All
                    // (they must work in every input); the element versions follow.
                    if data.title == "Edit"
                        && !native_clipboard_added
                        && matches!(cmd, Cmd::Do(crate::actions::Action::Cut))
                    {
                        native_clipboard_added = true;
                        let _ = sub.append_items(&[
                            &PredefinedMenuItem::cut(None),
                            &PredefinedMenuItem::copy(None),
                            &PredefinedMenuItem::paste(None),
                            &PredefinedMenuItem::select_all(None),
                            &PredefinedMenuItem::separator(),
                        ]);
                    }
                    let accel = menu_bar::accelerator(*cmd).and_then(|a| a.parse().ok());
                    // Toggles and zoom choices show a check mark, as on the web.
                    if menu_bar::checkable(*cmd) {
                        let entry = CheckMenuItem::with_id(id_of(m, i), *label, true, false, accel);
                        checks.push((*cmd, entry.clone()));
                        let _ = sub.append(&entry);
                    } else {
                        let entry = MenuItem::with_id(id_of(m, i), *label, true, accel);
                        registry.push((*cmd, entry.clone()));
                        let _ = sub.append(&entry);
                    }
                }
            }
        }
        let _ = menu.append(&sub);
    }

    let window = Submenu::new("Window", true);
    let _ = window.append_items(&[
        &PredefinedMenuItem::minimize(None),
        &PredefinedMenuItem::maximize(None),
        &PredefinedMenuItem::fullscreen(None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::close_window(None),
    ]);
    let _ = menu.append(&window);

    ITEMS.with(|items| *items.borrow_mut() = registry);
    CHECKS.with(|items| *items.borrow_mut() = checks);
    menu
}

/// Put every check mark back to the editor's real state. The system ticks an item
/// by itself when it is clicked; a choice that did not change anything (the zoom
/// that is already on) must not stay unticked, so this runs after each command.
pub(crate) fn resync_checks(checks: Checks) {
    CHECKS.with(|items| {
        for (cmd, item) in items.borrow().iter() {
            item.set_checked(menu_bar::checked(*cmd, checks));
        }
    });
}

/// Grey out the items that cannot run now and tick the ones that are on. The
/// system menu has no tooltips, so the reason a web item gives lives in its title
/// only; the item is simply greyed here.
pub(crate) fn refresh(ctx: Ctx, checks: Checks) {
    if LAST.with(|l| l.borrow().is_some_and(|last| last == (ctx, checks))) {
        return;
    }
    LAST.with(|l| *l.borrow_mut() = Some((ctx, checks)));
    ITEMS.with(|items| {
        for (cmd, item) in items.borrow().iter() {
            item.set_enabled(menu_bar::enabled(*cmd, ctx));
        }
    });
    CHECKS.with(|items| {
        for (cmd, item) in items.borrow().iter() {
            item.set_enabled(menu_bar::enabled(*cmd, ctx));
            item.set_checked(menu_bar::checked(*cmd, checks));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_back_to_their_commands() {
        for (m, menu) in menu_bar::menus().iter().enumerate() {
            for (i, item) in menu.items.iter().enumerate() {
                if let Item::Entry { cmd, .. } = item {
                    assert_eq!(cmd_for(&id_of(m, i)), Some(*cmd), "{} #{i}", menu.title);
                }
            }
        }
        assert_eq!(cmd_for("reyin:about"), Some(Cmd::About));
        assert_eq!(cmd_for("reyin:settings"), Some(Cmd::OpenSettings));
        assert_eq!(cmd_for("something-else"), None);
        assert_eq!(cmd_for("reyin:99:0"), None);
    }

    #[test]
    fn every_accelerator_parses() {
        for menu in menu_bar::menus() {
            for item in menu.items {
                if let Item::Entry { cmd, .. } = item
                    && let Some(a) = menu_bar::accelerator(cmd)
                {
                    assert!(
                        a.parse::<dioxus::desktop::muda::accelerator::Accelerator>()
                            .is_ok(),
                        "{a}"
                    );
                }
            }
        }
    }
}
