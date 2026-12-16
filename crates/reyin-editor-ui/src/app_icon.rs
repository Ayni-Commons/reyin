//! The application icon (Peel on the light ground, see `packaging/icons/README.md`).
//!
//! The desktop window icon is a 256 x 256 RGBA image embedded at compile time, so the app needs
//! no image decoder and no file next to the executable. (On macOS the Dock icon comes from the
//! bundled `.icns`, not from this.)

/// Side of the embedded icon in pixels.
pub const ICON_SIDE: u32 = 256;

/// The raw RGBA bytes of the 256 x 256 window icon.
pub const ICON_RGBA: &[u8] = include_bytes!("../assets/window-icon-256.rgba");

/// The window icon (desktop only).
#[cfg(feature = "desktop")]
pub fn window_icon() -> dioxus::desktop::tao::window::Icon {
    dioxus::desktop::tao::window::Icon::from_rgba(ICON_RGBA.to_vec(), ICON_SIDE, ICON_SIDE)
        .expect("the embedded icon has the size it declares (checked by a test)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_icon_has_exactly_the_declared_size() {
        assert_eq!(ICON_RGBA.len(), (ICON_SIDE * ICON_SIDE * 4) as usize);
    }

    #[test]
    fn the_icon_is_neither_blank_nor_transparent() {
        let pixels = ICON_RGBA.as_chunks::<4>().0;
        let opaque = pixels.iter().filter(|px| px[3] == 255).count();
        // The tile fills most of the square (a rounded square covers about 90 percent).
        assert!(
            opaque > (ICON_SIDE * ICON_SIDE) as usize * 8 / 10,
            "{opaque}"
        );
        // The vermilion flap (194, 59, 34) is present.
        let flap = pixels
            .iter()
            .any(|px| px[0].abs_diff(194) < 6 && px[1].abs_diff(59) < 6 && px[2].abs_diff(34) < 6);
        assert!(flap, "the vermilion flap is missing from the icon");
    }

    /// S8: the window icon (Linux and Windows) has a dark edge on its light tile, not the
    /// faint hairline: the left edge of the tile, halfway down, is the mid grey `#8E9488`.
    #[test]
    fn the_light_tile_has_a_dark_edge_in_the_window_icon() {
        let side = ICON_SIDE as usize;
        let at = (side / 2 * side + 1) * 4;
        let [r, g, b, a] = [0, 1, 2, 3].map(|i| ICON_RGBA[at + i]);
        assert_eq!(a, 255);
        for (got, want) in [(r, 0x8E), (g, 0x94), (b, 0x88)] {
            assert!(got.abs_diff(want) < 12, "edge pixel {r:#x} {g:#x} {b:#x}");
        }
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn the_window_icon_builds() {
        let _ = window_icon();
    }

    /// The inline favicon in `index.html` is `public/favicon.svg` with its double quotes turned
    /// into single quotes and percent-encoded; if the file changes the page must be updated.
    #[test]
    fn the_inline_favicon_matches_the_shipped_favicon_file() {
        let html = include_str!("../index.html");
        let marker = r#"rel="icon" type="image/svg+xml" href="data:image/svg+xml,"#;
        let start = html.find(marker).expect("inline favicon link") + marker.len();
        let encoded = &html[start..start + html[start..].find('"').expect("closing quote")];
        let mut decoded = Vec::new();
        let bytes = encoded.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).expect("hex digits");
                decoded.push(u8::from_str_radix(hex, 16).expect("valid percent escape"));
                i += 3;
            } else {
                decoded.push(bytes[i]);
                i += 1;
            }
        }
        let inline = String::from_utf8(decoded).expect("utf-8 svg");
        let file = include_str!("../public/favicon.svg")
            .trim()
            .replace('"', "'");
        assert_eq!(inline, file);
    }

    #[test]
    fn the_web_page_links_the_favicon_and_every_linked_file_ships() {
        let html = include_str!("../index.html");
        assert!(
            html.contains(r#"rel="icon" type="image/svg+xml""#),
            "inline SVG favicon"
        );
        for file in [
            "favicon.ico",
            "apple-touch-icon.png",
            "site.webmanifest",
            "safari-pinned-tab.svg",
        ] {
            assert!(
                html.contains(&format!("/{file}")),
                "index.html does not link {file}"
            );
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("public")
                .join(file);
            assert!(path.is_file(), "public/{file} is missing");
        }
        let manifest = include_str!("../public/site.webmanifest");
        for icon in ["icon-192.png", "icon-512.png", "icon-maskable-512.png"] {
            assert!(
                manifest.contains(icon),
                "the web manifest does not list {icon}"
            );
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("public")
                .join(icon);
            assert!(path.is_file(), "public/{icon} is missing");
        }
    }
}
