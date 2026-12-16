//! The widths of the left and the right side panel.
//!
//! Each panel has a separator the person drags or moves with the arrow keys.
//! The width is clamped, kept as a setting for that panel and restored at the
//! next start. Where the panels are sheets (phones and narrow windows) there is
//! no separator and the widths are not used.
use dioxus::prelude::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Side {
    Left,
    Right,
}

/// The canvas keeps at least this width (CSS px) whatever the panels ask for.
const CANVAS_MIN: f64 = 400.0;
/// What the rest of the window takes beside the two panels: the rail, the gaps and the padding.
const FIXED: f64 = 180.0;

/// One arrow key press moves a panel this many CSS pixels; Shift moves it four times as far.
const STEP: u32 = 16;

impl Side {
    pub(crate) const ALL: [Self; 2] = [Self::Left, Self::Right];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub(crate) fn setting(self) -> &'static str {
        match self {
            Self::Left => "design-left-panel-width",
            Self::Right => "design-right-panel-width",
        }
    }

    pub(crate) fn default_width(self) -> u32 {
        match self {
            Self::Left => 240,
            Self::Right => 340,
        }
    }

    /// The narrowest and the widest the panel gets. Together with the rail they
    /// leave the canvas room at the narrowest window that shows both panels.
    pub(crate) fn range(self) -> (u32, u32) {
        match self {
            Self::Left => (180, 360),
            Self::Right => (260, 480),
        }
    }

    /// The id of the panel this side resizes.
    fn panel_id(self) -> &'static str {
        match self {
            Self::Left => "left-design-dock",
            Self::Right => "right-design-dock",
        }
    }

    /// The factor that turns a pointer move to the right into a width change.
    fn drag_sign(self) -> i32 {
        match self {
            Self::Left => 1,
            Self::Right => -1,
        }
    }

    fn css_var(self) -> &'static str {
        match self {
            Self::Left => "--left-panel-w",
            Self::Right => "--right-panel-w",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Left => "Resize left panel",
            Self::Right => "Resize right panel",
        }
    }
}

/// The nearest width the panel may have.
pub(crate) fn clamp(side: Side, width: f64) -> u32 {
    let (min, max) = side.range();
    // `as` saturates, and a NaN becomes 0, which clamps to the minimum.
    (width.round() as u32).clamp(min, max)
}

/// The widest the panel may be in a window `window` CSS px wide (the effective width)
/// when the other panel is `other` px wide: the canvas keeps [`CANVAS_MIN`]. A narrow
/// window never goes under the panel's own minimum.
pub(crate) fn max_width(side: Side, window: f64, other: u32) -> u32 {
    let room = window - FIXED - CANVAS_MIN - f64::from(other);
    clamp(side, room)
}

/// The width after a key press on the separator; `None` when the key does nothing.
pub(crate) fn width_after_key(
    side: Side,
    key: &Key,
    shift: bool,
    width: u32,
    max: u32,
) -> Option<u32> {
    let step = if shift { STEP * 4 } else { STEP };
    // Right widens the left panel; Left widens the right panel.
    let (wider, narrower) = match side {
        Side::Left => (Key::ArrowRight, Key::ArrowLeft),
        Side::Right => (Key::ArrowLeft, Key::ArrowRight),
    };
    let (min, _) = side.range();
    let next = match key {
        key if *key == wider => width.saturating_add(step),
        key if *key == narrower => width.saturating_sub(step),
        Key::Home => min,
        Key::End => max,
        _ => return None,
    };
    Some(next.clamp(min, max.max(min)))
}

static WIDTHS: GlobalSignal<[u32; 2]> = Signal::global(|| Side::ALL.map(load));

fn load(side: Side) -> u32 {
    crate::storage::read_setting(side.setting())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .map_or(side.default_width(), |width| clamp(side, width))
}

/// The width the person chose (reactive).
pub(crate) fn width(side: Side) -> u32 {
    WIDTHS()[side as usize]
}

/// The widest this panel may be in the current window (reactive).
fn limit(side: Side) -> u32 {
    let other = if side == Side::Left {
        Side::Right
    } else {
        Side::Left
    };
    max_width(side, crate::layout::effective_width_now(), width(other))
}

/// The width the panel has now: the chosen one, held back in a window too narrow for it.
fn shown(side: Side) -> u32 {
    width(side).min(limit(side))
}

/// The width the panel has now, for the toolbar's room.
pub(crate) fn shown_width(side: Side) -> u32 {
    shown(side)
}

/// The style value that gives the two panels their widths.
pub(crate) fn style() -> String {
    format!(
        "--left-panel-w:{}px;--right-panel-w:{}px",
        shown(Side::Left),
        shown(Side::Right)
    )
}

/// Show a new width, held to the panel's range and to the room in the window.
fn set_width(side: Side, width: f64) {
    let width = clamp(side, width).min(limit(side));
    WIDTHS.write()[side as usize] = width;
}

#[cfg(test)]
pub(crate) fn set_width_for_test(side: Side, width: f64) {
    set_width(side, width);
}

/// Store the width as the setting when it differs from the stored one. Called when a
/// drag ends and when a key is released or the separator loses the focus, so holding an
/// arrow key does not write the setting on every repeat.
fn keep(side: Side) {
    let width = width(side);
    if width != load(side) {
        crate::storage::write_setting(side.setting(), &width.to_string());
    }
}

/// A key pressed on the separator: resize, and say whether the key was one for it.
fn apply_key(side: Side, key: &Key, shift: bool) -> bool {
    let next = width_after_key(side, key, shift, shown(side), limit(side));
    next.is_some_and(|width| {
        set_width(side, f64::from(width));
        true
    })
}

/// Back to the default widths and no stored setting.
pub(crate) fn reset() {
    for side in Side::ALL {
        crate::storage::write_setting(side.setting(), "");
        WIDTHS.write()[side as usize] = side.default_width();
    }
}

/// The separator between a side panel and the canvas.
#[component]
pub(crate) fn Separator(side: Side) -> Element {
    let current = shown(side);
    let (min, _) = side.range();
    let max = limit(side).max(min);
    let key = side.key();
    rsx! {
        div {
            id: "panel-resize-{key}",
            class: "panel-resizer {key}",
            role: "separator",
            tabindex: "0",
            "aria-orientation": "vertical",
            "aria-label": side.label(),
            "aria-valuemin": "{min}",
            "aria-valuemax": "{max}",
            "aria-valuenow": "{current}",
            title: "Drag or use the arrow keys to resize. Double-click to reset.",
            onmounted: move |_| {
                let mut events = crate::library_panel::watch_panel_resize(
                    &format!("panel-resize-{key}"),
                    side.panel_id(),
                    side.css_var(),
                    side.drag_sign(),
                );
                spawn(async move {
                    // The page shows the width while dragging; Rust hears the final one.
                    while let Ok(width) = events.recv::<f64>().await {
                        set_width(side, width);
                        keep(side);
                    }
                });
            },
            onkeydown: move |event| {
                if apply_key(side, &event.key(), event.modifiers().shift()) {
                    event.prevent_default();
                }
            },
            onkeyup: move |_| keep(side),
            onblur: move |_| keep(side),
            ondoubleclick: move |_| {
                set_width(side, f64::from(side.default_width()));
                keep(side);
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_are_clamped_to_each_panel_range() {
        assert_eq!(clamp(Side::Left, 10.0), 180);
        assert_eq!(clamp(Side::Left, 9999.0), 360);
        assert_eq!(clamp(Side::Left, 250.4), 250);
        assert_eq!(clamp(Side::Right, -5.0), 260);
        assert_eq!(clamp(Side::Right, f64::NAN), 260);
        assert_eq!(clamp(Side::Right, 9999.0), 480);
        for side in Side::ALL {
            let (min, max) = side.range();
            assert!((min..=max).contains(&side.default_width()));
        }
    }

    #[test]
    fn arrow_keys_resize_by_steps_and_stop_at_the_ends() {
        use Side::{Left, Right};
        let key = |side, key: Key, shift, width| width_after_key(side, &key, shift, width, 400);
        // Right widens the left panel; Left widens the right panel.
        assert_eq!(key(Left, Key::ArrowRight, false, 240), Some(256));
        assert_eq!(key(Left, Key::ArrowLeft, false, 240), Some(224));
        assert_eq!(key(Right, Key::ArrowLeft, false, 340), Some(356));
        assert_eq!(key(Right, Key::ArrowRight, true, 340), Some(276));
        assert_eq!(key(Left, Key::ArrowLeft, true, 190), Some(180));
        assert_eq!(key(Right, Key::ArrowLeft, true, 390), Some(400));
        assert_eq!(key(Left, Key::Home, false, 300), Some(180));
        // End goes to the widest the window allows, not to the panel's own maximum.
        assert_eq!(key(Right, Key::End, false, 300), Some(400));
        assert_eq!(key(Left, Key::ArrowUp, false, 240), None);
    }

    #[test]
    fn the_canvas_keeps_its_room_in_the_narrowest_wide_window() {
        use Side::{Left, Right};
        // 1100 px is the narrowest window with both panels docked.
        for (left, right) in [(180, 260), (240, 340), (360, 480)] {
            let l = left.min(max_width(Left, 1100.0, right));
            let r = right.min(max_width(Right, 1100.0, left));
            assert!(1100 - 180 - l - r >= 400, "{left} {right}: {l} {r}");
        }
        assert_eq!(max_width(Right, 1100.0, 240), 280);
        // Never under the panel's own minimum, never over its own maximum.
        assert_eq!(max_width(Left, 1100.0, 480), 180);
        assert_eq!(max_width(Right, 2400.0, 240), 480);
    }

    #[test]
    fn keys_resize_at_once_but_the_setting_is_written_when_the_key_is_released() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        fn app() -> Element {
            use_hook(|| {
                crate::layout::set_viewport_for_test(1400.0);
                reset();
                for _ in 0..3 {
                    assert!(apply_key(Side::Left, &Key::ArrowRight, false));
                }
                assert!(!apply_key(Side::Left, &Key::Enter, false));
                assert_eq!(width(Side::Left), 288);
                assert_eq!(crate::storage::read_setting(Side::Left.setting()), None);
                keep(Side::Left);
                assert_eq!(load(Side::Left), 288);
                // A window too narrow for the panels holds the width back, not the setting.
                crate::layout::set_viewport_for_test(1100.0);
                assert_eq!(shown(Side::Right), 260);
                assert_eq!(width(Side::Right), 340);
                reset();
                crate::layout::set_viewport_for_test(1440.0);
            });
            rsx! { span { "keys" } }
        }
        VirtualDom::new(app).rebuild_in_place();
    }

    #[test]
    fn widths_are_kept_per_panel_and_restored() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        fn app() -> Element {
            use_hook(|| {
                reset();
                assert_eq!(width(Side::Left), 240);
                crate::layout::set_viewport_for_test(1600.0);
                set_width(Side::Left, 300.0);
                set_width(Side::Right, 9999.0);
                keep(Side::Left);
                keep(Side::Right);
                // The stored values are what a restart loads, clamped.
                assert_eq!(load(Side::Left), 300);
                assert_eq!(load(Side::Right), 480);
                assert_eq!(style(), "--left-panel-w:300px;--right-panel-w:480px");
                // A hand-edited or unreadable setting falls back safely.
                crate::storage::write_setting(Side::Left.setting(), "wide");
                assert_eq!(load(Side::Left), 240);
                crate::storage::write_setting(Side::Left.setting(), "5");
                assert_eq!(load(Side::Left), 180);
                reset();
                assert_eq!(load(Side::Right), 340);
            });
            rsx! { span { "resize" } }
        }
        VirtualDom::new(app).rebuild_in_place();
    }

    #[test]
    fn the_separator_has_the_separator_role_and_its_range() {
        fn app() -> Element {
            rsx! { Separator { side: Side::Right } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        for part in [
            "role=\"separator\"",
            "tabindex=\"0\"",
            "aria-orientation=\"vertical\"",
            "aria-valuemin=\"260\"",
            "aria-valuemax=\"480\"",
            "aria-label=\"Resize right panel\"",
        ] {
            assert!(html.contains(part), "{part}: {html}");
        }
    }
}
