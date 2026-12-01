//! Named toolbar sections share extra width without shrinking the controls.
//!
//! A divider between two sections moves spacing from one to the other. A
//! pointer drag is drawn by `toolbar_dividers.js` on the page itself, once per
//! frame, and reaches this module once, when it ends: the sizes are not written
//! (and the toolbar not drawn again) for every pointer event, which made the
//! divider lag behind the pointer. Arrow keys, Home and End resize from the
//! keyboard as before; a double-click on a divider restores the default sizes.
use dioxus::prelude::*;

const SETTING: &str = "design-toolbar-section-sizes-v1";
const DEFAULT: [u8; 4] = [25; 4];
const MIN: u8 = 5;

fn parse(saved: &str) -> [u8; 4] {
    let sizes: Vec<_> = saved
        .split(',')
        .filter_map(|value| value.parse::<u8>().ok())
        .collect();
    let Ok(sizes) = <[u8; 4]>::try_from(sizes) else {
        return DEFAULT;
    };
    if sizes.iter().all(|size| *size >= MIN)
        && sizes.iter().map(|size| u16::from(*size)).sum::<u16>() == 100
    {
        sizes
    } else {
        DEFAULT
    }
}

static SIZES: GlobalSignal<[u8; 4]> =
    Signal::global(|| parse(&crate::storage::read_setting(SETTING).unwrap_or_default()));

fn update(mut sizes: [u8; 4], boundary: usize, left: u8) -> [u8; 4] {
    let total = sizes[boundary] + sizes[boundary + 1];
    let left = left.clamp(MIN, total - MIN);
    sizes[boundary] = left;
    sizes[boundary + 1] = total - left;
    sizes
}

fn persist() {
    let sizes = SIZES();
    crate::storage::write_setting(SETTING, &sizes.map(|size| size.to_string()).join(","));
}

pub(crate) fn reset() {
    *SIZES.write() = DEFAULT;
    persist();
}

/// The sizes after a message of the divider script: `reset`, or
/// `<divider>,<space>` for the space the section left of that divider has when
/// a drag ends. Anything else changes nothing.
fn after_message(sizes: [u8; 4], message: &str) -> Option<[u8; 4]> {
    if message == "reset" {
        return Some(DEFAULT);
    }
    let (boundary, left) = message.split_once(',')?;
    let boundary: usize = boundary.parse().ok()?;
    if boundary + 1 >= sizes.len() {
        return None;
    }
    // A float or a huge number is still a place on the toolbar: clamp it.
    let left = left.parse::<f64>().ok().filter(|v| v.is_finite())?;
    Some(update(
        sizes,
        boundary,
        left.round().clamp(0.0, 255.0) as u8,
    ))
}

#[component]
pub(crate) fn ToolbarSections(
    canvas: Element,
    label: Element,
    zoom: Element,
    output: Element,
) -> Element {
    let sizes = SIZES();
    let names = [
        "Canvas tools",
        "Label & paper",
        "Zoom & panels",
        "Settings and print",
    ];
    rsx! {
        div {
            id: "design-toolbar-layout", class: "design-toolbar-sections",
            onmounted: move |_| {
                let mut events = crate::library_panel::watch_toolbar_dividers("design-toolbar-layout");
                spawn(async move {
                    while let Ok(message) = events.recv::<String>().await {
                        if let Some(next) = after_message(*SIZES.peek(), &message) {
                            *SIZES.write() = next;
                            persist();
                        }
                    }
                });
            },
            for (index, (name, body)) in names.into_iter().zip([canvas, label, zoom, output]).enumerate() {
                div {
                    class: if index == 3 { "design-toolbar-section toolbar-output" } else { "design-toolbar-section" }, role: "group", "aria-label": "{name}",
                    "data-section-space": "{sizes[index]}",
                    if index < names.len() - 1 {
                        span { class: "design-toolbar-caption", "aria-hidden": "true", "{name}" }
                    }
                    div { class: "design-toolbar-controls", {body} }
                    if index < names.len() - 1 {
                        {
                            let left = sizes[index];
                            let max = left + sizes[index + 1] - MIN;
                            let id = format!("toolbar-divider-{index}");
                            rsx! {
                                div {
                                    id: "{id}", class: "toolbar-divider resize-divider",
                                    role: "separator", tabindex: "0",
                                    "aria-orientation": "vertical",
                                    "aria-label": "Resize {name} and {names[index + 1]}",
                                    title: "Drag to resize, or focus it and use the arrow keys. Double-click to reset.",
                                    "aria-valuemin": "{MIN}", "aria-valuemax": "{max}", "aria-valuenow": "{left}",
                                    onkeydown: move |event| {
                                        let next = match event.key() {
                                            Key::ArrowLeft => left.saturating_sub(3),
                                            Key::ArrowRight => left.saturating_add(3),
                                            Key::Home => MIN,
                                            Key::End => max,
                                            _ => return,
                                        };
                                        event.prevent_default();
                                        event.stop_propagation();
                                        *SIZES.write() = update(sizes, index, next);
                                        persist();
                                    },
                                }
                            }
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
    fn resizing_transfers_only_neighboring_sections_and_clamps_each() {
        assert_eq!(parse("25,35,20,20"), [25, 35, 20, 20]);
        assert_eq!(parse("0,60,20,20"), DEFAULT);
        assert_eq!(update(DEFAULT, 1, 42), [25, 42, 8, 25]);
        assert_eq!(update(DEFAULT, 1, 90), [25, 45, 5, 25]);
    }

    #[test]
    fn a_finished_drag_or_a_double_click_changes_the_sizes_once_and_safely() {
        // The end of a drag: divider 1 leaves 42 to its left section.
        assert_eq!(after_message(DEFAULT, "1,42"), Some([25, 42, 8, 25]));
        // Out of range is clamped like a key press; the total never changes.
        assert_eq!(after_message(DEFAULT, "0,0"), Some([5, 45, 25, 25]));
        assert_eq!(after_message(DEFAULT, "2,999"), Some([25, 25, 45, 5]));
        assert_eq!(after_message(DEFAULT, "1,41.6"), Some([25, 42, 8, 25]));
        // A double-click restores the defaults.
        assert_eq!(after_message([5, 45, 25, 25], "reset"), Some(DEFAULT));
        // There is no divider after the last section, and nonsense is ignored.
        for bad in [
            "3,20", "9,20", "", "1", "1,", "x,20", "1,NaN", "1,inf", "-1,20",
        ] {
            assert_eq!(after_message(DEFAULT, bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_dividers_are_drawn_by_the_page_and_keep_their_keyboard_and_names() {
        fn app() -> Element {
            rsx! {
                ToolbarSections {
                    canvas: rsx! { span { "a" } },
                    label: rsx! { span { "b" } },
                    zoom: rsx! { span { "c" } },
                    output: rsx! { span { "d" } },
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        // Three dividers for four sections, each a focusable, named separator.
        assert_eq!(html.matches("role=\"separator\"").count(), 3, "{html}");
        assert_eq!(html.matches("aria-valuenow=\"25\"").count(), 3, "{html}");
        assert!(
            html.contains("aria-label=\"Resize Zoom &#38; panels and Settings and print\""),
            "{html}"
        );
        // The last group holds Settings and Print; it is no longer named for a theme switch.
        assert!(
            html.contains("Settings and print") && !html.contains("Theme"),
            "{html}"
        );
        // The drag itself is the page's: captured pointer, one write per frame,
        // one report at the end, Escape to cancel, double-click to reset.
        let script = include_str!("toolbar_dividers.js");
        for needed in [
            "setPointerCapture",
            "requestAnimationFrame",
            "dioxus.send(index + ',' + now)",
            "dioxus.send('reset')",
            "'Escape'",
            "--toolbar-section-space",
        ] {
            assert!(script.contains(needed), "{needed}");
        }
        assert_eq!(
            script.matches("dioxus.send(").count(),
            2,
            "nothing is sent while dragging"
        );
    }
}
