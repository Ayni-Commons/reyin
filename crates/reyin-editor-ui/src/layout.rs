//! The layout mode: one place that decides how the editor is arranged.
//!
//! The mode comes from the *effective* width, the window width divided by the
//! interface scale, because the whole shell is zoomed by that scale (UI-06). The
//! breakpoints are 1100, 820 and 560 px (design-system rule 8). The mode is
//! written to `data-layout` on the document root, so the stylesheets and the
//! Rust shell read the same value; stylesheets never read the real viewport.

use dioxus::prelude::*;

/// At or above this effective width the rail, the canvas and the Inspector sit side by side.
pub(crate) const WIDE_MIN: f64 = 1100.0;
/// At or above this width the Inspector becomes a drawer; the rail stays docked.
pub(crate) const MEDIUM_MIN: f64 = 820.0;
/// At or above this width the tools open from a button; below it the header is at its tightest.
pub(crate) const NARROW_MIN: f64 = 560.0;

/// At or above this effective width the header also fits the full command menu
/// bar and the Open button; below it they move into the Menu button.
pub(crate) const FULL_HEADER_MIN: f64 = 1400.0;

/// How the editor is arranged at the current effective width.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum LayoutMode {
    /// 1100 px and up: rail, canvas and Inspector docked.
    Wide,
    /// 820 to 1099 px: rail docked, Inspector in a drawer, menus in one button.
    Medium,
    /// 560 to 819 px: tools and Inspector in drawers, mode switch at the bottom.
    Narrow,
    /// Under 560 px: as Narrow, with the tightest header.
    Compact,
}

impl LayoutMode {
    /// The value of `data-layout`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Wide => "wide",
            Self::Medium => "medium",
            Self::Narrow => "narrow",
            Self::Compact => "compact",
        }
    }

    /// Whether the tool rail is docked beside the canvas.
    pub(crate) fn rail_docked(self) -> bool {
        matches!(self, Self::Wide | Self::Medium)
    }

    /// Whether the Inspector is docked beside the canvas (otherwise a drawer).
    pub(crate) fn inspector_docked(self) -> bool {
        self == Self::Wide
    }

    /// Whether a screen draws its narrow arrangement (cards, not tables): under 820 px.
    #[cfg_attr(not(feature = "native-api"), allow(dead_code))]
    pub(crate) fn narrow_screens(self) -> bool {
        matches!(self, Self::Narrow | Self::Compact)
    }
}

/// The width the layout sees: the window width divided by the interface scale.
pub(crate) fn effective_width(viewport_px: f64, scale_percent: u32) -> f64 {
    let scale = f64::from(scale_percent.max(1)) / 100.0;
    viewport_px / scale
}

/// The layout mode for a window width and an interface scale (percent).
pub(crate) fn layout_mode(viewport_px: f64, scale_percent: u32) -> LayoutMode {
    let width = effective_width(viewport_px, scale_percent);
    if width >= WIDE_MIN {
        LayoutMode::Wide
    } else if width >= MEDIUM_MIN {
        LayoutMode::Medium
    } else if width >= NARROW_MIN {
        LayoutMode::Narrow
    } else {
        LayoutMode::Compact
    }
}

/// Whether the header has room for the full menu bar and the Open button.
pub(crate) fn full_header(viewport_px: f64, scale_percent: u32) -> bool {
    effective_width(viewport_px, scale_percent) >= FULL_HEADER_MIN
}

/// The real window width in CSS pixels, reported by the page. A wide default
/// until the script reports, so the first frame is the desktop one.
static VIEWPORT_PX: GlobalSignal<f64> = Signal::global(|| 1440.0);

const VIEWPORT_SCRIPT: &str = r#"
const report = () => dioxus.send(window.innerWidth);
report();
window.addEventListener('resize', report);
await new Promise(() => {});
"#;

/// Start tracking the window width. Mount once, in the app root.
pub(crate) fn use_layout_driver() {
    use_hook(move || {
        spawn(async move {
            let mut eval = document::eval(VIEWPORT_SCRIPT);
            while let Ok(width) = eval.recv::<f64>().await {
                // Capture mode counts the layout pass until its frame is committed.
                #[cfg(not(feature = "desktop"))]
                let _pending = crate::capture::pending_through_frame();
                if (width - *VIEWPORT_PX.peek()).abs() >= 0.5 {
                    *VIEWPORT_PX.write() = width;
                }
            }
        });
    });
    // The stylesheets key off the document root, which also holds the dialogs
    // and sheets that live outside the zoomed shell.
    use_effect(move || {
        let mode = current().as_str();
        let header = if full_header_now() { "full" } else { "compact" };
        let _ = document::eval(&format!(
            "document.documentElement.setAttribute('data-layout','{mode}');document.documentElement.setAttribute('data-header','{header}')"
        ));
    });
}

/// Set the window width the layout sees (tests of what a screen does at 390, 1000 and 1440 px).
#[cfg(test)]
#[cfg_attr(not(feature = "native-api"), allow(dead_code))]
pub(crate) fn set_viewport_for_test(px: f64) {
    *VIEWPORT_PX.write() = px;
}

/// The current layout mode (reactive: reading it subscribes the caller).
pub(crate) fn current() -> LayoutMode {
    layout_mode(*VIEWPORT_PX.read(), crate::view_scale::UI_SCALE())
}

/// The toolbar uses a smaller zoom when the native window cannot grow further.
#[cfg(feature = "desktop")]
pub(crate) fn toolbar_zoom() -> f64 {
    crate::view_scale::toolbar_zoom(*VIEWPORT_PX.read(), crate::view_scale::UI_SCALE())
}

/// The effective width now: the window width over the interface scale (reactive).
pub(crate) fn effective_width_now() -> f64 {
    effective_width(*VIEWPORT_PX.read(), crate::view_scale::UI_SCALE())
}

/// Whether the header is roomy now (reactive).
pub(crate) fn full_header_now() -> bool {
    full_header(*VIEWPORT_PX.read(), crate::view_scale::UI_SCALE())
}

/// A memo of the current layout mode, for components that branch on it.
pub(crate) fn use_layout() -> Memo<LayoutMode> {
    use_memo(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screens_draw_their_narrow_form_at_390_and_not_at_1000_or_1440() {
        // The pack screen and the queue drawer take this one rule.
        for (width, narrow) in [
            (1440.0, false),
            (1000.0, false),
            (390.0, true),
            (700.0, true),
        ] {
            assert_eq!(layout_mode(width, 100).narrow_screens(), narrow, "{width}");
        }
    }

    #[test]
    fn the_widths_the_screens_are_checked_at_fall_in_wide_medium_and_compact() {
        // 1440, 1000 and 390 px at 100 % are the three widths of the width check.
        assert_eq!(layout_mode(1440.0, 100), LayoutMode::Wide);
        assert_eq!(layout_mode(1000.0, 100), LayoutMode::Medium);
        assert_eq!(layout_mode(390.0, 100), LayoutMode::Compact);
    }

    #[test]
    fn breakpoints_are_1100_820_and_560_of_the_effective_width() {
        assert_eq!(layout_mode(1920.0, 100), LayoutMode::Wide);
        assert_eq!(layout_mode(1100.0, 100), LayoutMode::Wide);
        assert_eq!(layout_mode(1099.0, 100), LayoutMode::Medium);
        assert_eq!(layout_mode(1000.0, 100), LayoutMode::Medium);
        assert_eq!(layout_mode(820.0, 100), LayoutMode::Medium);
        assert_eq!(layout_mode(819.0, 100), LayoutMode::Narrow);
        assert_eq!(layout_mode(560.0, 100), LayoutMode::Narrow);
        assert_eq!(layout_mode(559.0, 100), LayoutMode::Compact);
        assert_eq!(layout_mode(390.0, 100), LayoutMode::Compact);
    }

    #[test]
    fn the_interface_scale_changes_the_mode() {
        // 1440 px at 150% is 960 px of room: Medium, not Wide (UI-06).
        assert_eq!(layout_mode(1440.0, 150), LayoutMode::Medium);
        assert_eq!(layout_mode(1440.0, 125), LayoutMode::Wide);
        // The 1000 px minimum window: Medium at 100%, Wide at 90%, Narrow at 150%.
        assert_eq!(layout_mode(1000.0, 100), LayoutMode::Medium);
        assert_eq!(layout_mode(1000.0, 90), LayoutMode::Wide);
        assert_eq!(layout_mode(1000.0, 150), LayoutMode::Narrow);
        // Smaller than 100% gives room back.
        assert_eq!(layout_mode(900.0, 80), LayoutMode::Wide);
        assert_eq!(layout_mode(390.0, 80), LayoutMode::Compact);
        assert!((effective_width(1200.0, 150) - 800.0).abs() < 1e-9);
    }

    #[test]
    fn every_scale_the_app_offers_gives_a_defined_mode_at_every_audited_width() {
        for width in [1920.0, 1440.0, 1000.0, 820.0, 560.0, 390.0] {
            for scale in crate::view_scale::SCALES {
                let mode = layout_mode(width, scale);
                let eff = effective_width(width, scale);
                match mode {
                    LayoutMode::Wide => assert!(eff >= WIDE_MIN),
                    LayoutMode::Medium => assert!((MEDIUM_MIN..WIDE_MIN).contains(&eff)),
                    LayoutMode::Narrow => assert!((NARROW_MIN..MEDIUM_MIN).contains(&eff)),
                    LayoutMode::Compact => assert!(eff < NARROW_MIN),
                }
            }
        }
    }

    #[test]
    fn the_full_header_needs_1400_effective_pixels() {
        assert!(full_header(1920.0, 100));
        assert!(full_header(1400.0, 100));
        assert!(!full_header(1399.0, 100));
        assert!(!full_header(1440.0, 110));
        assert!(full_header(1440.0, 100));
        assert!(!full_header(1000.0, 80));
    }

    #[test]
    fn the_modes_say_what_is_docked() {
        assert!(LayoutMode::Wide.rail_docked() && LayoutMode::Wide.inspector_docked());
        assert!(LayoutMode::Medium.rail_docked() && !LayoutMode::Medium.inspector_docked());
        assert!(!LayoutMode::Narrow.rail_docked() && !LayoutMode::Narrow.inspector_docked());
        assert!(!LayoutMode::Compact.rail_docked());
        assert_eq!(LayoutMode::Compact.as_str(), "compact");
    }
}
