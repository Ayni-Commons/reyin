//! The label thumbnail used on the Templates tiles and in the detail pane
//! It renders the preset with the same 1-bit preview as the canvas
//! (cached per preset in presets::preview_href). The box is reserved before the
//! picture exists, so nothing shifts; if drawing fails it shows an outlined
//! label of the right proportions with the size written in it.

use super::presets::preview_href;
use dioxus::prelude::*;
use reyin_editor_core::library::Preset;

/// The width / height ratio of a preset's label, clamped so a very long or very
/// wide label still fits the reserved box. Continuous labels use 2:1.
pub(crate) fn aspect_ratio(preset: &Preset) -> f64 {
    let w = f64::from(preset.width().0.max(1));
    let ratio = match preset.length() {
        Some(l) if l.0 > 0 => w / f64::from(l.0),
        _ => 2.0,
    };
    ratio.clamp(0.4, 4.0)
}

/// A thumbnail box. `class` adds the size variant (tile or detail).
#[component]
pub(crate) fn PresetThumb(preset: Preset, #[props(default)] class: String) -> Element {
    let ratio = aspect_ratio(&preset);
    let size = preset.size_text();
    let href = preview_href(&preset);
    rsx! {
        span { class: "preset-thumb {class}",
            if let Some(href) = href {
                img {
                    class: "thumb-img",
                    src: "{href}",
                    alt: "Preview of {preset.name}, {size}",
                    style: "aspect-ratio: {ratio};",
                }
            } else {
                span {
                    class: "thumb-fallback",
                    role: "img",
                    "aria-label": "{preset.name}, {size}, preview unavailable",
                    style: "aspect-ratio: {ratio};",
                    span { "{size}" }
                }
            }
        }
    }
}

/// The large preview of the Templates page: the same render, drawn on the
/// mid-tone desk at the label's true proportions and fitted to the tile.
#[component]
pub(crate) fn DeskThumb(preset: Preset) -> Element {
    let ratio = aspect_ratio(&preset);
    let size = preset.size_text();
    let href = preview_href(&preset);
    rsx! {
        span { class: "desk-thumb",
            if let Some(href) = href {
                img {
                    class: "desk-img",
                    src: "{href}",
                    alt: "Preview of {preset.name}, {size}",
                }
            } else {
                span {
                    class: "desk-fallback",
                    role: "img",
                    "aria-label": "{preset.name}, {size}, preview unavailable",
                    style: "aspect-ratio: {ratio};",
                    span { "{size}" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ratio_follows_the_label_and_stays_bounded() {
        for preset in reyin_editor_core::library::builtin_presets() {
            let r = aspect_ratio(&preset);
            assert!((0.4..=4.0).contains(&r), "{} {r}", preset.id);
        }
        let wide = reyin_editor_core::library::builtin_presets()
            .into_iter()
            .find(|p| p.id == "blank:100x50")
            .expect("100x50");
        assert!((aspect_ratio(&wide) - 2.0).abs() < 0.01);
    }

    #[test]
    fn a_thumbnail_mounts_for_every_builtin() {
        fn app() -> Element {
            rsx! {
                for p in reyin_editor_core::library::builtin_presets() {
                    PresetThumb { key: "{p.id}", preset: p }
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
