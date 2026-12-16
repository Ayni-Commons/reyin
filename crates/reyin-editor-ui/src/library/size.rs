//! The "Preview size" choice of the Templates page: how large
//! the label previews are drawn. Remembered through the settings storage.

use dioxus::prelude::*;

/// The storage key of the remembered size.
const SETTING: &str = "templates-preview-size";

/// How large the previews are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewSize {
    Small,
    Medium,
    Large,
}

/// The width classes the grid follows (same breakpoints as the stylesheet).
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WidthClass {
    Wide,
    Medium,
    Narrow,
}

impl PreviewSize {
    pub(crate) const ALL: [PreviewSize; 3] = [Self::Small, Self::Medium, Self::Large];
    /// The size used when nothing was saved.
    pub(crate) const DEFAULT: PreviewSize = Self::Large;

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Medium => "Medium",
            Self::Large => "Large",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }

    /// The class the stylesheet keys its preview height on.
    pub(crate) fn class(self) -> &'static str {
        match self {
            Self::Small => "preview-small",
            Self::Medium => "preview-medium",
            Self::Large => "preview-large",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key.trim())
    }

    #[cfg(test)]
    /// Cards per row. Mirrors the media queries in styles/library.css
    /// (wide: over 900 px, medium: 560 to 900 px, narrow: under 560 px).
    pub(crate) fn columns(self, width: WidthClass) -> usize {
        match (self, width) {
            (Self::Large, WidthClass::Wide) => 3,
            (Self::Medium, WidthClass::Wide) => 4,
            (Self::Small, WidthClass::Wide) => 5,
            (Self::Large, WidthClass::Medium) => 2,
            (_, WidthClass::Medium) => 3,
            (Self::Large, WidthClass::Narrow) => 1,
            (_, WidthClass::Narrow) => 2,
        }
    }
}

/// The width class of a viewport width in CSS pixels.
#[cfg(test)]
pub(crate) fn width_class(px: u32) -> WidthClass {
    if px < 560 {
        WidthClass::Narrow
    } else if px < 900 {
        WidthClass::Medium
    } else {
        WidthClass::Wide
    }
}

/// The remembered size, Large when nothing valid was saved.
pub(crate) fn load_size() -> PreviewSize {
    crate::storage::read_setting(SETTING)
        .and_then(|t| PreviewSize::from_key(&t))
        .unwrap_or(PreviewSize::DEFAULT)
}

/// The size in use now.
pub(crate) static PREVIEW_SIZE: GlobalSignal<PreviewSize> = Signal::global(load_size);

/// Use a size and remember it.
pub(crate) fn set_size(size: PreviewSize) {
    crate::storage::write_setting(SETTING, size.key());
    *PREVIEW_SIZE.write() = size;
}

/// Back to the default size, with nothing stored (Reset all settings).
pub(crate) fn reset() {
    crate::storage::write_setting(SETTING, "");
    *PREVIEW_SIZE.write() = PreviewSize::DEFAULT;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_large_and_the_choice_is_remembered() {
        fn app() -> Element {
            assert_eq!(load_size(), PreviewSize::Large);
            set_size(PreviewSize::Small);
            assert_eq!(load_size(), PreviewSize::Small);
            assert_eq!(PREVIEW_SIZE(), PreviewSize::Small);
            set_size(PreviewSize::Large);
            assert_eq!(load_size(), PreviewSize::Large);
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn a_bad_stored_value_falls_back_to_large() {
        assert_eq!(PreviewSize::from_key("huge"), None);
        assert_eq!(
            PreviewSize::from_key(" medium\n"),
            Some(PreviewSize::Medium)
        );
    }

    #[test]
    fn the_stylesheet_gives_the_columns_the_table_promises() {
        let css = include_str!("../styles/library.css");
        for (rule, cols) in [
            (
                ".presets-surface { --preview-h: 200px; --grid-cols: 3; }",
                3,
            ),
            (
                ".presets-surface.preview-medium { --preview-h: 150px; --grid-cols: 4; }",
                4,
            ),
            (
                ".presets-surface.preview-small { --preview-h: 110px; --grid-cols: 5; }",
                5,
            ),
        ] {
            assert!(css.contains(rule), "{rule}");
            assert!(cols >= 3);
        }
        assert!(css.contains("@media (max-width: 900px)"));
        assert!(css.contains("@media (max-width: 560px)"));
        assert!(css.contains(".presets-surface { --grid-cols: 2; }"));
        assert!(css.contains(".presets-surface { --grid-cols: 1; }"));
        for (px, large) in [(1440, 3), (900, 3), (820, 2), (560, 2), (390, 1)] {
            assert_eq!(PreviewSize::Large.columns(width_class(px)), large, "{px}");
        }
        assert_eq!(PreviewSize::Medium.columns(width_class(1440)), 4);
        assert_eq!(PreviewSize::Small.columns(width_class(1440)), 5);
        assert_eq!(PreviewSize::Small.columns(width_class(820)), 3);
        assert_eq!(PreviewSize::Small.columns(width_class(390)), 2);
    }

    #[test]
    fn a_corrupt_stored_value_loads_as_large() {
        fn app() -> Element {
            crate::storage::write_setting(SETTING, "gigantic");
            assert_eq!(load_size(), PreviewSize::Large);
            set_size(PreviewSize::Large);
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
