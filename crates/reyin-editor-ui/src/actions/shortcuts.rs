//! The one shortcut table behind the Help dialog (UI-16, UI-33). Every row says
//! how it is wired, and a test proves the wiring, so Help can never list a key
//! that does nothing. A row that does not exist in this build is not shown.

use crate::menu_bar::{Cmd, accelerator};

/// How a listed shortcut is wired.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Check {
    /// `actions::key_action(key, command, shift)` answers it, from anywhere in Design.
    Edit(&'static str, bool, bool),
    /// Like `Edit`, but the desktop system menu owns these keys (Alt+Cmd for
    /// elements), so the row is shown on the web only.
    WebEdit(&'static str, bool, bool),
    /// `view_scale::scale_key(key, true)` answers it (every screen).
    Scale(&'static str),
    /// `canvas_key_intent(key, command, alt, ..)` answers it (canvas focus).
    Canvas(&'static str, bool, bool),
    /// The web build handles it in `app_command`; the desktop one has a system menu accelerator.
    App(&'static str, Cmd),
    /// The desktop system menu accelerator only (nothing is listed on the web).
    DesktopMenu(Cmd),
    /// A pointer gesture, wired by the context menu.
    Pointer,
    /// `opens_print(key, true, false, false)` answers it (every screen).
    Print(&'static str),
    /// `canvas::text_format_key(key)` answers it (while typing in a text on the label).
    TextBox(&'static str),
}

/// One Help row.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shortcut {
    pub(crate) keys: &'static str,
    pub(crate) what: &'static str,
    pub(crate) check: Check,
}

const fn row(keys: &'static str, what: &'static str, check: Check) -> Shortcut {
    Shortcut { keys, what, check }
}

use crate::actions::Action::Copy;

/// Every shortcut that Help can show.
pub(crate) const SHORTCUTS: [Shortcut; 23] = [
    row(
        "Delete or Backspace",
        "Delete the selected element",
        Check::Edit("Delete", false, false),
    ),
    row(
        "Cmd/Ctrl + C",
        "Copy the selected element",
        Check::WebEdit("c", true, false),
    ),
    row(
        "Cmd/Ctrl + X",
        "Cut the selected element",
        Check::WebEdit("x", true, false),
    ),
    row(
        "Cmd/Ctrl + V",
        "Paste, a little to the side and on top",
        Check::WebEdit("v", true, false),
    ),
    row(
        "Alt + Cmd/Ctrl + C, X, V",
        "Copy, cut and paste an element (the desktop Edit menu)",
        Check::DesktopMenu(Cmd::Do(Copy)),
    ),
    row(
        "Cmd/Ctrl + D",
        "Duplicate the selected element",
        Check::Edit("d", true, false),
    ),
    row(
        "Cmd/Ctrl + A",
        "Select every element",
        Check::WebEdit("a", true, false),
    ),
    row("Cmd/Ctrl + Z", "Undo", Check::Edit("z", true, false)),
    row(
        "Shift + Cmd/Ctrl + Z",
        "Redo (also Cmd/Ctrl + Y)",
        Check::Edit("z", true, true),
    ),
    row(
        "Arrow keys",
        "Move the selection 0.5 mm",
        Check::Edit("ArrowLeft", false, false),
    ),
    row(
        "Shift + arrow keys",
        "Move the selection 5 mm",
        Check::Edit("ArrowLeft", false, true),
    ),
    row(
        "Alt + Space",
        "Add or remove the selected element from a multi-selection (canvas focus)",
        Check::Canvas(" ", false, true),
    ),
    row(
        "Cmd/Ctrl + B, I, U",
        "Bold, italic or underline the selected part of a text, or what is typed next (while typing on the label)",
        Check::TextBox("b"),
    ),
    row(
        "Escape",
        "Close a menu or the Welcome screen, or select nothing",
        Check::Edit("Escape", false, false),
    ),
    row(
        "Cmd/Ctrl + plus",
        "Make the whole editor bigger",
        Check::Scale("+"),
    ),
    row(
        "Cmd/Ctrl + minus",
        "Make the whole editor smaller",
        Check::Scale("-"),
    ),
    row("Cmd/Ctrl + 0", "Back to 100% scale", Check::Scale("0")),
    row(
        "Right-click",
        "Menu for an element or a layer",
        Check::Pointer,
    ),
    row(
        "Cmd/Ctrl + P",
        "Open Print; Enter then prints when the printer is remembered",
        Check::Print("p"),
    ),
    row("Cmd/Ctrl + S", "Save the label", Check::App("s", Cmd::Save)),
    row("Cmd/Ctrl + O", "Open a label", Check::App("o", Cmd::Open)),
    row(
        "Cmd/Ctrl + N",
        "Start a new label (the desktop menu)",
        Check::DesktopMenu(Cmd::New),
    ),
    row(
        "Shift + Cmd/Ctrl + H",
        "Show the Welcome screen (the desktop menu)",
        Check::DesktopMenu(Cmd::Welcome),
    ),
];

/// Whether this build wires the shortcut (used by the test, and to hide rows).
pub(crate) fn is_wired(s: &Shortcut) -> bool {
    match s.check {
        Check::Edit(key, command, shift) => {
            crate::actions::key_action(key, command, shift).is_some()
        }
        Check::WebEdit(key, command, shift) => {
            !cfg!(feature = "desktop") && crate::actions::key_action(key, command, shift).is_some()
        }
        Check::Scale(key) => crate::view_scale::scale_key(key, true).is_some(),
        Check::Canvas(key, command, alt) => {
            crate::canvas::canvas_key_intent(key, command, alt, false, false).is_some()
        }
        Check::App(key, cmd) => {
            if cfg!(feature = "desktop") {
                accelerator(cmd).is_some()
            } else {
                app_command(key, true) == Some(cmd)
            }
        }
        Check::DesktopMenu(cmd) => cfg!(feature = "desktop") && accelerator(cmd).is_some(),
        Check::Pointer => true,
        Check::Print(key) => opens_print(key, true, false, false),
        Check::TextBox(key) => crate::canvas::text_format_key(key),
    }
}

/// Whether a key press opens the Print screen: Cmd/Ctrl+P alone. With Shift or
/// Alt the key belongs to the browser or the system.
pub(crate) fn opens_print(key: &str, command: bool, shift: bool, alt: bool) -> bool {
    command && !shift && !alt && key.eq_ignore_ascii_case("p")
}

/// The rows Help shows in this build: only what is wired here.
pub(crate) fn listed() -> Vec<Shortcut> {
    SHORTCUTS.iter().copied().filter(is_wired).collect()
}

/// File shortcuts for the web build (the desktop build gets them from the
/// system menu, so acting here too would run them twice).
pub(crate) fn app_command(key: &str, command: bool) -> Option<Cmd> {
    if !command || cfg!(feature = "desktop") {
        return None;
    }
    match key.to_ascii_lowercase().as_str() {
        "s" => Some(Cmd::Save),
        "o" => Some(Cmd::Open),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_lists_exactly_the_wired_shortcuts() {
        let shown = listed();
        assert!(!shown.is_empty());
        for s in &shown {
            assert!(is_wired(s), "{} is listed but not wired", s.keys);
        }
        // The rows that are not shown in this build are the desktop-only ones.
        for s in SHORTCUTS.iter().filter(|s| !is_wired(s)) {
            assert!(
                matches!(s.check, Check::DesktopMenu(_) | Check::WebEdit(..)),
                "{} is unwired in this build and not marked desktop-only",
                s.keys
            );
        }
        let keys: Vec<_> = shown.iter().map(|s| s.keys).collect();
        for needed in [
            "Delete or Backspace",
            "Cmd/Ctrl + S",
            "Cmd/Ctrl + O",
            "Cmd/Ctrl + B, I, U",
            "Escape",
        ] {
            assert!(keys.contains(&needed), "{needed}");
        }
        let mut unique = keys.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), keys.len(), "each shortcut is listed once");
    }

    #[test]
    fn command_p_opens_print_in_every_build() {
        assert!(opens_print("p", true, false, false));
        assert!(opens_print("P", true, false, false));
        assert!(
            !opens_print("p", false, false, false),
            "typing p is not print"
        );
        assert!(
            !opens_print("p", true, true, false),
            "Shift+Cmd+P is not ours"
        );
        assert!(!opens_print("p", true, false, true));
        assert!(listed().iter().any(|s| s.keys == "Cmd/Ctrl + P"));
    }

    #[test]
    fn the_file_shortcuts_exist_on_the_web_only() {
        if cfg!(feature = "desktop") {
            assert_eq!(app_command("s", true), None);
        } else {
            assert_eq!(app_command("s", true), Some(Cmd::Save));
            assert_eq!(app_command("O", true), Some(Cmd::Open));
        }
        assert_eq!(app_command("s", false), None, "typing s is not save");
    }

    #[test]
    fn undo_redo_duplicate_have_system_menu_accelerators() {
        use crate::actions::Action::{Cut, Duplicate, Paste, Redo, Undo};
        for a in [Undo, Redo, Duplicate, Cut, Paste] {
            assert!(accelerator(Cmd::Do(a)).is_some(), "{a:?}");
        }
    }
}
