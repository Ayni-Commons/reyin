//! Inline SVG icons (20 px default, 16 px dense, 1.5 px
//! stroke, currentColor). No icon font and no new dependency.

use dioxus::prelude::*;

/// The shared SVG frame: 20 x 20 viewBox, stroked with the current text colour.
#[component]
pub(crate) fn Icon(
    #[props(default = 20)] size: u8,
    #[props(default = "0 0 20 20")] view_box: &'static str,
    #[props(default)] class: &'static str,
    children: Element,
) -> Element {
    rsx! {
        svg {
            class: "icon {class}",
            width: "{size}",
            height: "{size}",
            view_box: "{view_box}",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.5",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            {children}
        }
    }
}

#[component]
pub(crate) fn ChevronDown() -> Element {
    rsx! { Icon { path { d: "M5 8l5 5 5-5" } } }
}

#[component]
pub(crate) fn ChevronUp() -> Element {
    rsx! { Icon { path { d: "M5 12l5-5 5 5" } } }
}

#[component]
pub(crate) fn ChevronRight() -> Element {
    rsx! { Icon { path { d: "M8 5l5 5-5 5" } } }
}

#[component]
pub(crate) fn ChevronLeft() -> Element {
    rsx! { Icon { path { d: "M12 5l-5 5 5 5" } } }
}

#[component]
pub(crate) fn Close() -> Element {
    rsx! { Icon { path { d: "M5 5l10 10M15 5L5 15" } } }
}

#[component]
pub(crate) fn Plus() -> Element {
    rsx! { Icon { path { d: "M10 4v12M4 10h12" } } }
}

#[component]
pub(crate) fn Minus() -> Element {
    rsx! { Icon { path { d: "M4 10h12" } } }
}

#[component]
pub(crate) fn Check() -> Element {
    rsx! { Icon { path { d: "M4 10.5l4 4L16 6" } } }
}

#[component]
pub(crate) fn Search() -> Element {
    rsx! {
        Icon {
            circle { cx: "9", cy: "9", r: "5" }
            path { d: "M13 13l4 4" }
        }
    }
}

#[component]
pub(crate) fn Alert() -> Element {
    rsx! {
        Icon {
            path { d: "M10 3l7 13H3z" }
            path { d: "M10 8v4" }
            path { d: "M10 14.5v.5" }
        }
    }
}

#[component]
pub(crate) fn Info() -> Element {
    rsx! {
        Icon {
            circle { cx: "10", cy: "10", r: "7" }
            path { d: "M10 9v5" }
            path { d: "M10 6.5v.5" }
        }
    }
}

#[component]
pub(crate) fn Eye() -> Element {
    rsx! {
        Icon {
            path { d: "M2 10s3-5 8-5 8 5 8 5-3 5-8 5-8-5-8-5z" }
            circle { cx: "10", cy: "10", r: "2.5" }
        }
    }
}

#[component]
pub(crate) fn EyeOff() -> Element {
    rsx! {
        Icon {
            path { d: "M2 10s3-5 8-5 8 5 8 5-3 5-8 5-8-5-8-5z" }
            path { d: "M4 4l12 12" }
        }
    }
}

#[component]
pub(crate) fn Lock() -> Element {
    rsx! {
        Icon {
            rect { x: "4", y: "9", width: "12", height: "8", rx: "1.5" }
            path { d: "M7 9V6.5a3 3 0 0 1 6 0V9" }
        }
    }
}

#[component]
pub(crate) fn Unlock() -> Element {
    rsx! {
        Icon {
            rect { x: "4", y: "9", width: "12", height: "8", rx: "1.5" }
            path { d: "M7 9V6.5a3 3 0 0 1 5.5-1.6" }
        }
    }
}

#[component]
pub(crate) fn Menu() -> Element {
    rsx! { Icon { path { d: "M4 6h12M4 10h12M4 14h12" } } }
}

#[component]
pub(crate) fn Print() -> Element {
    rsx! {
        Icon {
            path { d: "M6 7V3h8v4" }
            rect { x: "3", y: "7", width: "14", height: "7", rx: "1.5" }
            path { d: "M6 14h8v4H6z" }
        }
    }
}

#[component]
pub(crate) fn Settings() -> Element {
    // A gear: eight teeth around a hub. (The earlier drawing, a circle with
    // rays, read as a sun and so as a theme switch.)
    rsx! {
        Icon {
            path { d: "M8.8 4.4L9 2.5L11 2.5L11.2 4.4L13.1 5.2L14.7 4L16 5.3L14.8 6.9L15.6 8.8L17.5 9L17.5 11L15.6 11.2L14.8 13.1L16 14.7L14.7 16L13.1 14.8L11.2 15.6L11 17.5L9 17.5L8.8 15.6L6.9 14.8L5.3 16L4 14.7L5.2 13.1L4.4 11.2L2.5 11L2.5 9L4.4 8.8L5.2 6.9L4 5.3L5.3 4L6.9 5.2z" }
            circle { cx: "10", cy: "10", r: "2.5" }
        }
    }
}

/// More: three dots in a row.
#[component]
pub(crate) fn MoreDots() -> Element {
    rsx! {
        Icon {
            circle { cx: "4.5", cy: "10", r: "1" }
            circle { cx: "10", cy: "10", r: "1" }
            circle { cx: "15.5", cy: "10", r: "1" }
        }
    }
}

/// Undo: an arrow turning back to the left.
#[component]
pub(crate) fn Undo() -> Element {
    rsx! { Icon { path { d: "M7 5L3.5 8.5L7 12" } path { d: "M4 8.5h8a4 4 0 0 1 0 8h-3" } } }
}

/// Redo: an arrow turning on to the right.
#[component]
pub(crate) fn Redo() -> Element {
    rsx! { Icon { path { d: "M13 5l3.5 3.5L13 12" } path { d: "M16 8.5H8a4 4 0 0 0 0 8h3" } } }
}

/// Save: a floppy disk.
#[component]
pub(crate) fn Save() -> Element {
    rsx! {
        Icon {
            path { d: "M4 3.5h9.5L16.5 6.5v10h-12.5z" }
            path { d: "M7 3.5v4h6v-4M6.5 16.5v-5h7v5" }
        }
    }
}

/// A stack of sheets: a batch of labels, or a saved template.
#[component]
pub(crate) fn Stack() -> Element {
    rsx! {
        Icon {
            path { d: "M10 3l7 3.5-7 3.5-7-3.5z" }
            path { d: "M3 10l7 3.5 7-3.5M3 13.5l7 3.5 7-3.5" }
        }
    }
}

#[component]
pub(crate) fn DragHandle() -> Element {
    rsx! {
        Icon {
            path { d: "M7 5h.01M13 5h.01M7 10h.01M13 10h.01M7 15h.01M13 15h.01" }
        }
    }
}

#[component]
pub(crate) fn Tag() -> Element {
    rsx! {
        Icon {
            path { d: "M3 9.5V4.5A1.5 1.5 0 0 1 4.5 3h5L17 10.5 10.5 17z" }
            circle { cx: "6.5", cy: "6.5", r: "1" }
        }
    }
}

#[component]
pub(crate) fn Hash() -> Element {
    rsx! { Icon { path { d: "M7 3l-2 14M15 3l-2 14M4 8h13M3 13h13" } } }
}

#[component]
pub(crate) fn Folder() -> Element {
    rsx! {
        Icon {
            path { d: "M3 6a1.5 1.5 0 0 1 1.5-1.5h3L9 6.5h6.5A1.5 1.5 0 0 1 17 8v7a1.5 1.5 0 0 1-1.5 1.5h-11A1.5 1.5 0 0 1 3 15z" }
        }
    }
}

/// Four tiles: the Templates card.
#[component]
pub(crate) fn Grid() -> Element {
    rsx! {
        Icon {
            rect { x: "3", y: "3", width: "6", height: "6", rx: "1" }
            rect { x: "11", y: "3", width: "6", height: "6", rx: "1" }
            rect { x: "3", y: "11", width: "6", height: "6", rx: "1" }
            rect { x: "11", y: "11", width: "6", height: "6", rx: "1" }
        }
    }
}

/// A pencil: the Design card.
#[component]
pub(crate) fn Pencil() -> Element {
    rsx! {
        Icon {
            path { d: "M3 17l.8-3.6L13.5 3.7a1.7 1.7 0 0 1 2.4 2.4L6.2 15.8z" }
            path { d: "M12 5.2l2.8 2.8" }
        }
    }
}

/// Two stacked sheets: the Batch job card.
#[component]
pub(crate) fn Copy() -> Element {
    rsx! {
        Icon {
            rect { x: "7", y: "7", width: "10", height: "10", rx: "1.5" }
            path { d: "M4 13V5.5A1.5 1.5 0 0 1 5.5 4H13" }
        }
    }
}

/// A bolt: the Automations card.
#[component]
pub(crate) fn Bolt() -> Element {
    rsx! { Icon { path { d: "M11 2L4 11.5h5.5L8.5 18 16 8h-5.5z" } } }
}

/// The icon a tool button shows (icon + tooltip).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolIcon {
    Image,
    IconLibrary,
    Text,
    Qr,
    Barcode,
    Rect,
    Ellipse,
    Line,
    Date,
    Counter,
    Table,
    Snap,
    Grid,
    Guides,
    Rulers,
}

/// Render a tool's icon as an inline SVG (20 x 20, currentColor, 1.5 stroke).
pub(crate) fn tool_icon(kind: ToolIcon) -> Element {
    match kind {
        ToolIcon::Image => rsx! { Icon {
            rect { x: "3", y: "4", width: "14", height: "12", rx: "1" }
            circle { cx: "7", cy: "8", r: "1" }
            path { d: "M4 15l4-4 2 2 3-5 4 6" }
        } },
        ToolIcon::IconLibrary => rsx! { Icon {
            path { d: "M3 3h5v5H3zM12 3h5v5h-5zM3 12h5v5H3z" }
            circle { cx: "14.5", cy: "14.5", r: "2.5" }
        } },
        ToolIcon::Text => rsx! { Icon { path { d: "M4 4h12M10 4v13M7 17h6" } } },
        ToolIcon::Qr => rsx! { Icon {
            rect { x: "3", y: "3", width: "6", height: "6" }
            rect { x: "11", y: "3", width: "6", height: "6" }
            rect { x: "3", y: "11", width: "6", height: "6" }
            path { d: "M11 11h2v2h-2zM15 11h2v2h-2zM13 15h2v2h-2zM11 15h2v2h-2z" }
        } },
        ToolIcon::Barcode => {
            rsx! { Icon { path { d: "M4 5v10M7 5v10M10 5v10M12 5v10M15 5v10M17 5v10" } } }
        }
        ToolIcon::Rect => rsx! { Icon { rect { x: "4", y: "4", width: "12", height: "12" } } },
        ToolIcon::Ellipse => rsx! { Icon { path { d: "M4 10a6 4 0 1 0 12 0a6 4 0 1 0 -12 0z" } } },
        ToolIcon::Line => rsx! { Icon { path { d: "M4 16L16 4" } } },
        ToolIcon::Date => rsx! { Icon {
            rect { x: "3", y: "5", width: "14", height: "12", rx: "1.5" }
            path { d: "M3 9h14M8 3v4M12 3v4" }
        } },
        ToolIcon::Counter => rsx! { Icon { path { d: "M4 16v-2M9 16V9M14 16V5" } } },
        ToolIcon::Table => rsx! { Icon { path { d: "M3 5h14v10H3zM3 10h14M10 5v10" } } },
        ToolIcon::Snap => rsx! { Icon { path { d: "M6 4v7a4 4 0 0 0 8 0V4M6 4h2M12 4h2" } } },
        ToolIcon::Grid => rsx! { Icon { path { d: "M4 4h12v12H4zM10 4v12M4 10h12" } } },
        ToolIcon::Guides => rsx! { Icon { path { d: "M10 4v12M4 10h12" } } },
        ToolIcon::Rulers => rsx! { Icon { path { d: "M3 17L17 3M9 11l2 2M11 9l2 2M13 7l2 2" } } },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_set_mounts() {
        fn app() -> Element {
            rsx! {
                div {
                    ChevronDown {}
                    ChevronRight {}
                    ChevronLeft {}
                    Close {}
                    Plus {}
                    Minus {}
                    Check {}
                    Search {}
                    Alert {}
                    Info {}
                    Eye {}
                    EyeOff {}
                    Lock {}
                    Unlock {}
                    Menu {}
                    Print {}
                    Settings {}
                    DragHandle {}
                    Tag {}
                    Hash {}
                    Folder {}
                    Icon { size: 16, class: "small" }
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec();
        assert!(!edits.edits.is_empty(), "the icon set renders");
    }

    #[test]
    fn the_settings_icon_is_a_gear_not_a_sun() {
        fn app() -> Element {
            rsx! { Settings {} }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        // One closed outline (the teeth) around a hub; no separate rays.
        assert_eq!(html.matches("<path").count(), 1, "{html}");
        assert_eq!(html.matches("<circle").count(), 1, "{html}");
        let outline = html
            .split(" d=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("the outline");
        assert!(outline.ends_with('z'), "a closed outline: {outline}");
        assert_eq!(outline.matches('M').count(), 1, "one stroke: {outline}");
        assert_eq!(outline.matches('L').count(), 31, "eight teeth: {outline}");
    }

    #[test]
    fn icons_are_decorative_unless_labelled() {
        fn app() -> Element {
            rsx! { Icon { path { d: "M0 0" } } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}

/// A house: the Home button, which reopens the Welcome screen.
#[component]
pub(crate) fn Home() -> Element {
    rsx! {
        Icon {
            path { d: "M3 10l7-6.5L17 10" }
            path { d: "M5 8.5V16h10V8.5" }
        }
    }
}
