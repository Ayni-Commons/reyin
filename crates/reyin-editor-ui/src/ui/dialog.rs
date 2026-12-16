//! Dialog host and dialog primitive. Dialogs are
//! native dialog elements mounted in a host outside the zoomed shell, so
//! geometry, backdrop and focus containment are not scaled by the editor zoom.
//! Escape closes through the native cancel event; focus returns to whatever
//! opened the dialog because the opener still holds its own focus.
//!
//! Every dialog has the same header (`DialogHead`): the title, optional header
//! actions and the Close button. The header is also the handle that moves the
//! dialog: `dialog_drag.js` follows the pointer and
//! keeps the header in view, and a dialog that opens again starts centred. The
//! Welcome dialog is not a native dialog element and uses the same header.

use super::icons::Close;
use dioxus::prelude::*;

/// One fixed host layer for every dialog. Mount it once, outside the app shell.
#[component]
pub(crate) fn DialogHost(#[props(default)] children: Element) -> Element {
    rsx! {
        div { id: "dialog-host", class: "dialog-host", {children} }
    }
}

/// The script that lets a dialog be moved by its header. It installs itself once
/// for the page, so running it again does nothing.
pub(crate) const DRAG_SCRIPT: &str = include_str!("dialog_drag.js");

/// What the Close button of every dialog is called.
pub(crate) const CLOSE_LABEL: &str = "Close";

/// The header every dialog shares: the title, optional actions and the Close
/// button, in that order. It is the handle that moves the dialog: the closest
/// ancestor marked `data-dialog-root` follows the pointer. Presses on a control
/// inside the header never start a move.
#[component]
pub(crate) fn DialogHead(
    /// The id of the title, which the dialog names in `aria-labelledby`.
    title_id: String,
    title: String,
    on_close: EventHandler<()>,
    #[props(default)] actions: Option<Element>,
) -> Element {
    rsx! {
        header { class: "dialog-head", "data-dialog-drag": "true",
            h2 { id: "{title_id}", tabindex: "-1", "{title}" }
            {actions}
            button {
                class: "icon-button dialog-close",
                r#type: "button",
                "aria-label": CLOSE_LABEL,
                title: CLOSE_LABEL,
                onclick: move |_| on_close.call(()),
                Close {}
            }
        }
    }
}

/// A modal dialog with a title, a scrolling body and an optional footer.
/// The title receives focus on open, or the control named by `focus_id` (a
/// dialog whose purpose is one field should start there).
#[component]
pub(crate) fn Dialog(
    id: &'static str,
    title: String,
    on_close: EventHandler<()>,
    /// The static id of the control that takes focus on open (the title when empty).
    #[props(default)]
    focus_id: Option<&'static str>,
    #[props(default)] class: &'static str,
    #[props(default)] header_actions: Option<Element>,
    #[props(default)] footer: Option<Element>,
    children: Element,
) -> Element {
    let head_id = format!("{id}-title");
    let focus_id = focus_id
        .map(str::to_string)
        .unwrap_or_else(|| head_id.clone());
    use_effect(move || {
        let script = format!(
            "const d = document.getElementById('{id}');
if (d && !d.open) {{
  const openers = window.__reyinDialogOpeners ??= new Map();
  openers.set(d.id, document.activeElement);
  try {{ d.showModal(); }} catch (e) {{ d.setAttribute('open', ''); }}
  document.getElementById('{focus_id}')?.focus();
}}
{DRAG_SCRIPT}"
        );
        let _ = document::eval(&script);
    });
    // Keep each dialog's opener so a nested interaction (saving from the
    // template browser, for example) cannot overwrite the parent's return target.
    use_drop(move || {
        let script = format!(
            "const d = document.getElementById('{id}');
if (d && d.open) d.close();
const openers = window.__reyinDialogOpeners;
const opener = openers?.get('{id}');
openers?.delete('{id}');
if (opener?.isConnected) opener.focus();"
        );
        let _ = document::eval(&script);
    });
    rsx! {
        dialog {
            id: "{id}",
            class: "dialog {class}",
            "aria-labelledby": "{head_id}",
            "data-dialog-root": "true",
            oncancel: move |e| {
                e.prevent_default();
                on_close.call(());
            },
            DialogHead {
                title_id: head_id.clone(),
                title,
                on_close: move |_| on_close.call(()),
                actions: header_actions,
            }
            div { class: "dialog-body", {children} }
            if let Some(footer) = footer {
                footer { class: "dialog-foot", {footer} }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dialog_host_and_dialog_mount() {
        fn app() -> Element {
            let mut open = use_signal(|| true);
            rsx! {
                DialogHost {
                    if open() {
                        Dialog {
                            id: "settings-dialog",
                            title: "Settings",
                            on_close: move |_| open.set(false),
                            footer: rsx! {
                                button { r#type: "button", onclick: move |_| open.set(false), "Done" }
                            },
                            p { "Body" }
                        }
                    }
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn every_dialog_has_the_shared_header_with_close_and_can_be_moved_by_it() {
        fn app() -> Element {
            rsx! {
                Dialog {
                    id: "settings-dialog",
                    title: "Settings",
                    on_close: move |_| {},
                    header_actions: rsx! { button { r#type: "button", "Extra" } },
                    p { "Body" }
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        // The dialog is what moves; its header is the handle.
        assert!(html.contains("data-dialog-root=\"true\""), "{html}");
        let head = html
            .split("<header")
            .nth(1)
            .and_then(|rest| rest.split("</header>").next())
            .expect("a header");
        assert!(head.contains("data-dialog-drag=\"true\""), "{head}");
        // Title, then the actions, then Close: the same place in every dialog.
        let title = head.find("Settings").expect("title");
        let extra = head.find("Extra").expect("actions");
        let close = head.find("aria-label=\"Close\"").expect("close");
        assert!(title < extra && extra < close, "{head}");
        assert!(head.contains("icon-button dialog-close"), "{head}");
    }

    /// The geometry of `dialog_drag.js`, line for line (its section "Geometry").
    /// Cargo cannot run the page script, so these tests exercise this mirror:
    /// they prove the rules, and the script must be kept the same by hand.
    mod geometry {
        pub(super) const KEEP: f64 = 96.0;

        #[derive(Clone, Copy)]
        pub(super) struct Rect {
            pub left: f64,
            pub top: f64,
            pub width: f64,
            pub height: f64,
        }

        impl Rect {
            pub(super) fn right(self) -> f64 {
                self.left + self.width
            }
            pub(super) fn bottom(self) -> f64 {
                self.top + self.height
            }
        }

        pub(super) fn fills(size: Rect, area: Rect) -> bool {
            size.width >= area.right() - area.left - 1.0
                && size.height >= area.bottom() - area.top - 1.0
        }

        /// `at` is the present offset and the zoom of the dialog.
        pub(super) fn clamp_offset(
            head: Rect,
            area: Rect,
            at: (f64, f64, f64),
            x: f64,
            y: f64,
        ) -> (f64, f64) {
            let (at_x, at_y, scale) = at;
            let keep = KEEP.min(head.width);
            let left = head.left + (x - at_x) * scale;
            let top = head.top + (y - at_y) * scale;
            let low_left = area.left + keep - head.width;
            let high_left = low_left.max(area.right() - keep);
            let low_top = area.top;
            let high_top = low_top.max(area.bottom() - head.height);
            let next_left = low_left.max(left.min(high_left));
            let next_top = low_top.max(top.min(high_top));
            (x + (next_left - left) / scale, y + (next_top - top) / scale)
        }

        pub(super) fn inside(rect: Rect, area: Rect) -> bool {
            rect.left >= area.left - 1.0
                && rect.top >= area.top - 1.0
                && rect.right() <= area.right() + 1.0
                && rect.bottom() <= area.bottom() + 1.0
        }
    }

    #[test]
    fn a_moved_header_always_stays_within_reach() {
        use geometry::{KEEP, Rect, clamp_offset};
        let window = Rect {
            left: 0.0,
            top: 0.0,
            width: 1280.0,
            height: 800.0,
        };
        // A centred 880 px dialog: its header starts at (200, 80), 56 px tall.
        let head = Rect {
            left: 200.0,
            top: 80.0,
            width: 880.0,
            height: 56.0,
        };
        let still = (0.0, 0.0, 1.0);
        // A move that fits is not changed.
        assert_eq!(clamp_offset(head, window, still, 50.0, 30.0), (50.0, 30.0));
        // Whatever is asked, the header stays fully in view vertically and
        // KEEP pixels of it stay in view horizontally.
        for (x, y) in [
            (-5000.0, -5000.0),
            (5000.0, 5000.0),
            (-5000.0, 5000.0),
            (5000.0, -5000.0),
            (0.0, 900.0),
            (1200.0, 0.0),
        ] {
            let (nx, ny) = clamp_offset(head, window, still, x, y);
            let left = head.left + nx;
            let top = head.top + ny;
            assert!(
                top >= 0.0 && top + head.height <= 800.0,
                "({x},{y}) top {top}"
            );
            assert!(
                left + head.width >= KEEP && left <= 1280.0 - KEEP,
                "({x},{y}) left {left}"
            );
        }
        // Far left: exactly KEEP pixels of the header remain.
        let (nx, _) = clamp_offset(head, window, still, -5000.0, 0.0);
        assert_eq!(head.left + nx + head.width, KEEP);
        // From a place it already has, the same rule holds: the header is
        // measured where it is now, at the present offset.
        let moved = Rect {
            left: 500.0,
            top: 300.0,
            ..head
        };
        let at = (300.0, 220.0, 1.0);
        assert_eq!(
            clamp_offset(moved, window, at, 320.0, 230.0),
            (320.0, 230.0)
        );
        let (_, ny) = clamp_offset(moved, window, at, 300.0, 9000.0);
        assert_eq!(moved.top + (ny - at.1), 800.0 - head.height);
        // Zoomed to 150%: one unit of offset is 1.5 pixels on screen.
        let (nx, ny) = clamp_offset(head, window, (0.0, 0.0, 1.5), 9000.0, 9000.0);
        assert!((head.left + nx * 1.5 - (1280.0 - KEEP)).abs() < 1e-6);
        assert!((head.top + ny * 1.5 - (800.0 - head.height)).abs() < 1e-6);
        // Welcome is held inside its own area, below a 40 px menu strip.
        let page = Rect {
            left: 0.0,
            top: 40.0,
            width: 1280.0,
            height: 760.0,
        };
        let (_, ny) = clamp_offset(head, page, still, 0.0, -5000.0);
        assert_eq!(head.top + ny, 40.0);
        // A header narrower than KEEP stays wholly in view; an area shorter
        // than the header pins it to the top instead of crossing over.
        let small = Rect {
            left: 600.0,
            top: 80.0,
            width: 60.0,
            height: 56.0,
        };
        let (nx, _) = clamp_offset(small, window, still, -5000.0, 0.0);
        assert_eq!(small.left + nx, 0.0);
        let slit = Rect {
            left: 0.0,
            top: 0.0,
            width: 1280.0,
            height: 30.0,
        };
        let (_, ny) = clamp_offset(head, slit, still, 0.0, 400.0);
        assert_eq!(head.top + ny, 0.0);
    }

    #[test]
    fn a_dialog_that_fills_its_area_does_not_move_and_off_screen_focus_is_seen() {
        use geometry::{Rect, fills, inside};
        let window = Rect {
            left: 0.0,
            top: 0.0,
            width: 800.0,
            height: 600.0,
        };
        // The narrow layouts: the dialog is the whole area (to the pixel).
        assert!(fills(window, window));
        assert!(fills(
            Rect {
                width: 799.5,
                height: 599.5,
                ..window
            },
            window
        ));
        // Full width alone is not enough: it can still move up and down.
        assert!(!fills(
            Rect {
                height: 400.0,
                ..window
            },
            window
        ));
        assert!(!fills(
            Rect {
                width: 736.0,
                height: 492.0,
                ..window
            },
            window
        ));
        // A footer button of a dialog moved down past the edge is not inside;
        // one wholly on screen is, with a pixel of slack.
        let button = Rect {
            left: 600.0,
            top: 560.0,
            width: 80.0,
            height: 32.0,
        };
        assert!(inside(button, window));
        assert!(inside(
            Rect {
                top: 568.5,
                ..button
            },
            window
        ));
        assert!(!inside(
            Rect {
                top: 590.0,
                ..button
            },
            window
        ));
        assert!(!inside(
            Rect {
                left: 760.0,
                ..button
            },
            window
        ));
        assert!(!inside(
            Rect {
                left: -40.0,
                ..button
            },
            window
        ));
    }

    #[test]
    fn the_move_script_matches_the_tested_geometry_and_keeps_its_guards() {
        // The mirror above is only worth its tests while the script says the
        // same thing: these are the lines of its geometry, as written.
        for line in [
            "return size.width >= box.right - box.left - 1 && size.height >= box.bottom - box.top - 1;",
            "const keep = Math.min(KEEP, head.width);",
            "const left = head.left + (x - at.x) * at.scale;",
            "const top = head.top + (y - at.y) * at.scale;",
            "const lowLeft = box.left + keep - head.width;",
            "const highLeft = Math.max(lowLeft, box.right - keep);",
            "const lowTop = box.top;",
            "const highTop = Math.max(lowTop, box.bottom - head.height);",
            "const nextLeft = Math.max(lowLeft, Math.min(left, highLeft));",
            "const nextTop = Math.max(lowTop, Math.min(top, highTop));",
            "return [x + (nextLeft - left) / at.scale, y + (nextTop - top) / at.scale];",
            "return rect.left >= box.left - 1 && rect.top >= box.top - 1",
            "&& rect.right <= box.right + 1 && rect.bottom <= box.bottom + 1;",
            "const KEEP = 96;",
        ] {
            assert!(DRAG_SCRIPT.contains(line), "{line}");
        }
        assert_eq!(geometry::KEEP, 96.0);
        // A press on a control in the header is that control's, never a move.
        assert!(DRAG_SCRIPT.contains("target.closest(CONTROLS)"));
        // Only keyboard focus brings a moved dialog back: a click must not
        // make its own target jump away.
        assert!(DRAG_SCRIPT.contains("!event.target.matches(':focus-visible')) return;"));
        // The place lives on the element only, so a dialog that opens again is
        // centred: nothing is written to storage.
        assert!(!DRAG_SCRIPT.contains("Storage"));
    }

    /// S21: a finger moves a dialog like a mouse does. The script no longer skips
    /// touch pointers, and the header tells the browser not to take the touch for
    /// a scroll.
    #[test]
    fn a_dialog_can_be_dragged_by_touch() {
        assert!(!DRAG_SCRIPT.contains("pointerType"), "touch is not skipped");
        assert!(DRAG_SCRIPT.contains("!event.isPrimary || event.button !== 0"));
        let css = include_str!("../styles/shell.css");
        let rule = css
            .lines()
            .find(|line| line.starts_with(".dialog-head[data-dialog-drag] {"))
            .expect("the header rule");
        assert!(rule.contains("touch-action:none"), "{rule}");
    }
}
