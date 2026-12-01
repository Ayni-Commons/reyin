//! The paper looks shown behind a design (P-19): what label marketplaces sell,
//! as CSS backgrounds for the canvas and the Print screen. Display only: the
//! printer never sees the paper.
//!
//! Sources for the list (2026-11-18): coloured 4 x 6 in direct-thermal rolls
//! (Uline, Fruugo); Brother DK-4605 and DK-2606 yellow, DK-2113 clear film;
//! Phomemo colour, star, galaxy and transparent flower rolls; Niimbot colour
//! pattern, transparent and Christmas series; clear and holographic BOPP from
//! sticker printers.

use reyin_model::paper::{PaperLook, is_hex_color};

/// A tab of the paper picker.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PaperGroup {
    /// Plain coloured paper.
    Colours,
    /// Clear, metallic and black films.
    Films,
    /// Printed patterns.
    Patterns,
}

impl PaperGroup {
    /// Every group, in tab order.
    pub const ALL: [PaperGroup; 3] = [Self::Colours, Self::Films, Self::Patterns];

    /// The tab name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Colours => "Colours",
            Self::Films => "Films",
            Self::Patterns => "Patterns",
        }
    }
}

/// One built-in paper look.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PaperSwatch {
    /// Stored id (`PaperLook::look`).
    pub id: &'static str,
    /// Name shown in the picker.
    pub name: &'static str,
    /// Picker tab.
    pub group: PaperGroup,
    /// CSS `background` of the paper.
    pub background: &'static str,
    /// CSS `background` of what shows through clear film, if any.
    pub surface: Option<&'static str>,
    /// Black codes on this paper may not scan.
    pub low_contrast: bool,
    /// Printed in white (a ribbon printer); the ink is shown white.
    pub white_ink: bool,
}

const fn sw(
    id: &'static str,
    name: &'static str,
    group: PaperGroup,
    background: &'static str,
) -> PaperSwatch {
    PaperSwatch {
        id,
        name,
        group,
        background,
        surface: None,
        low_contrast: false,
        white_ink: false,
    }
}

use PaperGroup::{Colours, Films, Patterns};

const SWATCHES: [PaperSwatch; 22] = [
    sw("white", "White", Colours, "#fbfbf8"),
    sw("cream", "Cream", Colours, "#f6efd9"),
    sw("yellow", "Yellow", Colours, "#ffe45c"),
    sw("pink", "Pink", Colours, "#ffb3cf"),
    sw("blue", "Blue", Colours, "#9fd0f5"),
    sw("green", "Green", Colours, "#a8e3a1"),
    sw("orange", "Orange", Colours, "#ffb36b"),
    sw("lavender", "Lavender", Colours, "#cdb9f2"),
    PaperSwatch {
        low_contrast: true,
        ..sw("red", "Red", Colours, "#e2484a")
    },
    sw(
        "kraft",
        "Kraft",
        Colours,
        "radial-gradient(rgba(90,60,30,.18) 1px,transparent 1.5px) 0 0/7px 7px,radial-gradient(rgba(255,255,255,.12) 1px,transparent 1.5px) 3px 4px/9px 9px,#c49a6c",
    ),
    PaperSwatch {
        surface: Some("#b8895a"),
        ..sw(
            "clear-box",
            "Clear on a box",
            Films,
            "linear-gradient(135deg,rgba(255,255,255,.35),transparent 40%),rgba(255,255,255,.12)",
        )
    },
    PaperSwatch {
        surface: Some("linear-gradient(90deg,#9fb8b0,#d9e6e1 30%,#8ea9a1 60%,#c8d8d2)"),
        ..sw(
            "clear-glass",
            "Clear on glass",
            Films,
            "linear-gradient(135deg,rgba(255,255,255,.4),transparent 45%),rgba(255,255,255,.18)",
        )
    },
    sw(
        "silver",
        "Silver",
        Films,
        "linear-gradient(135deg,#e9ecef,#b9c0c6 40%,#f4f6f8 55%,#a8b0b7)",
    ),
    sw(
        "gold",
        "Gold",
        Films,
        "linear-gradient(135deg,#f6dd8b,#c99a2e 40%,#fbe9a9 55%,#b8862a)",
    ),
    PaperSwatch {
        low_contrast: true,
        ..sw(
            "holographic",
            "Holographic",
            Films,
            "linear-gradient(120deg,#ffd1f0,#c6f0ff 25%,#d9ffd1 45%,#fff4c2 65%,#e2cbff 85%)",
        )
    },
    PaperSwatch {
        white_ink: true,
        ..sw("black", "Matte black", Films, "#1e1f21")
    },
    sw(
        "stars",
        "Stars",
        Patterns,
        "radial-gradient(circle,#f2c94c 2px,transparent 2.5px) 0 0/22px 22px,radial-gradient(circle,#f7a8c4 1.5px,transparent 2px) 11px 11px/22px 22px,#fdf6c9",
    ),
    PaperSwatch {
        low_contrast: true,
        ..sw(
            "galaxy",
            "Galaxy",
            Patterns,
            "radial-gradient(#fff 1px,transparent 1.5px) 0 0/19px 23px,radial-gradient(ellipse at 30% 30%,#6b4bd6,transparent 60%),radial-gradient(ellipse at 70% 70%,#d64b9a,transparent 55%),#1b1446",
        )
    },
    sw(
        "flowers",
        "Flowers",
        Patterns,
        "radial-gradient(circle,#f7b2bd 5px,transparent 5.5px) 0 0/46px 46px,radial-gradient(circle,#b9dfb4 4px,transparent 4.5px) 23px 23px/46px 46px,#fff8f4",
    ),
    sw(
        "cartoon",
        "Cartoon dots",
        Patterns,
        "radial-gradient(circle,#ffd166 6px,transparent 6.5px) 0 0/40px 40px,radial-gradient(circle,#ef476f 4px,transparent 4.5px) 20px 20px/40px 40px,#e9f6ff",
    ),
    sw(
        "christmas",
        "Christmas",
        Patterns,
        "repeating-linear-gradient(45deg,rgba(200,40,40,.25) 0 6px,transparent 6px 22px),repeating-linear-gradient(-45deg,rgba(30,120,60,.22) 0 6px,transparent 6px 22px),#f7f3ea",
    ),
    sw(
        "marble",
        "Marble",
        Patterns,
        "linear-gradient(115deg,transparent 30%,rgba(120,120,130,.25) 31%,transparent 33%),linear-gradient(160deg,transparent 55%,rgba(150,140,150,.22) 56%,transparent 58%),linear-gradient(80deg,transparent 70%,rgba(110,110,120,.18) 71%,transparent 72.5%),#f4f2ee",
    ),
];

/// Every built-in paper look, in picker order.
pub fn swatches() -> &'static [PaperSwatch] {
    &SWATCHES
}

/// The built-in look with this id.
pub fn swatch(id: &str) -> Option<&'static PaperSwatch> {
    SWATCHES.iter().find(|s| s.id == id)
}

/// How to draw a paper look: CSS for the paper, what shows through clear film,
/// and how the ink picture sits on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaperStyle {
    /// Name shown in the toolbar and the Print screen.
    pub name: String,
    /// CSS `background` of the paper.
    pub background: String,
    /// CSS `background` behind clear film.
    pub surface: Option<String>,
    /// Show the ink white (a white-ink print on dark paper).
    pub white_ink: bool,
    /// Black codes may not scan on this paper.
    pub low_contrast: bool,
}

impl PaperStyle {
    /// The CSS for the ink picture: black ink multiplies onto the paper, so its
    /// white background disappears; white ink is the picture inverted and screened.
    /// Both set every property, because the renderer updates style properties one by
    /// one and a property left out would keep its old value.
    pub fn ink_css(&self) -> &'static str {
        if self.white_ink {
            "mix-blend-mode:screen; filter:invert(1);"
        } else {
            "mix-blend-mode:multiply; filter:none;"
        }
    }
}

/// The style for a label's paper. `None`, an unknown id or a malformed look is
/// plain white, so an odd file never breaks the canvas.
pub fn style(paper: Option<&PaperLook>) -> PaperStyle {
    let white = || from_swatch(&SWATCHES[0]);
    let Some(p) = paper.filter(|p| p.is_valid()) else {
        return white();
    };
    if p.look == "custom" {
        let color = p
            .color
            .as_deref()
            .filter(|c| is_hex_color(c))
            .unwrap_or("#ffffff");
        let background = match &p.photo {
            Some(uri) => format!("url(\"{uri}\") center/cover no-repeat,{color}"),
            None => color.to_string(),
        };
        return PaperStyle {
            name: if p.photo.is_some() {
                "My paper (photo)".to_string()
            } else {
                format!("Custom {color}")
            },
            background,
            surface: None,
            white_ink: false,
            // A photo cannot be judged here; a colour can.
            low_contrast: p.photo.is_none() && luminance(color) < 0.25,
        };
    }
    swatch(&p.look).map_or_else(white, from_swatch)
}

fn from_swatch(s: &PaperSwatch) -> PaperStyle {
    PaperStyle {
        name: s.name.to_string(),
        background: s.background.to_string(),
        surface: s.surface.map(str::to_string),
        white_ink: s.white_ink,
        low_contrast: s.low_contrast,
    }
}

/// Relative luminance (WCAG) of `#rrggbb`; 1.0 for anything else.
pub fn luminance(hex: &str) -> f64 {
    if !is_hex_color(hex) {
        return 1.0;
    }
    let ch = |i: usize| {
        let v = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(255)) / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(1) + 0.7152 * ch(3) + 0.0722 * ch(5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_swatch_has_a_unique_valid_id() {
        let mut ids = std::collections::HashSet::new();
        for s in swatches() {
            assert!(PaperLook::builtin(s.id).is_valid(), "{}", s.id);
            assert!(ids.insert(s.id), "duplicate {}", s.id);
            assert!(!s.background.contains('"') && !s.background.contains(';'));
        }
        assert!(swatch("custom").is_none(), "custom is not a swatch id");
        for g in PaperGroup::ALL {
            assert!(swatches().iter().any(|s| s.group == g));
        }
    }

    #[test]
    fn no_paper_unknown_or_malformed_is_white() {
        assert_eq!(style(None).name, "White");
        assert_eq!(style(Some(&PaperLook::builtin("unknown"))).name, "White");
        assert_eq!(style(Some(&PaperLook::builtin("Bad id"))).name, "White");
    }

    #[test]
    fn low_contrast_papers_are_flagged() {
        assert!(style(Some(&PaperLook::builtin("red"))).low_contrast);
        assert!(style(Some(&PaperLook::builtin("galaxy"))).low_contrast);
        assert!(!style(Some(&PaperLook::builtin("kraft"))).low_contrast);
        let mut dark = PaperLook::builtin("custom");
        dark.color = Some("#202060".into());
        assert!(style(Some(&dark)).low_contrast);
        dark.color = Some("#ffe45c".into());
        assert!(!style(Some(&dark)).low_contrast);
    }

    #[test]
    fn a_custom_photo_is_drawn_over_its_colour() {
        let mut p = PaperLook::builtin("custom");
        p.color = Some("#ffffff".into());
        p.photo = Some("data:image/png;base64,iVBORw0K".into());
        let s = style(Some(&p));
        assert!(
            s.background
                .starts_with("url(\"data:image/png;base64,iVBORw0K\")")
        );
        assert!(s.background.ends_with("#ffffff"));
    }

    #[test]
    fn white_ink_inverts_the_picture() {
        assert!(
            style(Some(&PaperLook::builtin("black")))
                .ink_css()
                .contains("invert")
        );
        let plain = style(Some(&PaperLook::builtin("white"))).ink_css();
        assert!(plain.contains("multiply") && plain.contains("filter:none"));
    }
}
