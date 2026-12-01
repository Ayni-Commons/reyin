//! Printable-area table and head-line layout (mirroring + alignment) for
//! Brother QL media, per `docs/standards/brother-raster.md`.
//!
//! Brother raster lines run across the tape; the head's dot 0 is at the far
//! edge relative to the label's reading left, so each row is mirrored
//! horizontally and placed inside the head line according to the media's
//! printable-area offset.

use reyin_model::units::Um;

/// Media type code for continuous-length tape (`ESC i z` n2, status byte 11).
pub const MEDIA_TYPE_CONTINUOUS: u8 = 0x0A;
/// Media type code for die-cut labels (`ESC i z` n2, status byte 11).
pub const MEDIA_TYPE_DIE_CUT: u8 = 0x0B;

/// The 720-dot head of QL-5xx/7xx/8xx models, in dots.
pub const HEAD_DOTS_720: u32 = 720;
/// The 1296-dot head of QL-1100-series models, in dots.
pub const HEAD_DOTS_1296: u32 = 1296;

/// Unprintable head border assumed for media widths missing from the table,
/// in dots at 300 dpi. The three table rows from
/// `crates/reyin-profiles/profiles/brother-media.toml`
/// all satisfy `round(width_mm * 300 / 25.4) - printable_dots == 36`.
const HEAD_BORDER_DOTS: u32 = 36;

/// One row of the Brother QL printable-area table.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MediaInfo {
    /// Tape or label width in whole millimetres.
    pub width_mm: u16,
    /// Printable width in dots at 300 dpi.
    pub printable_dots: u32,
    /// Head dots left blank before the printable area (centred alignment).
    pub left_margin_dots: u32,
}

/// Printable-area data for `width_mm` media on a `head_dots`-wide head.
///
/// Rows for 12, 29 and 62 mm come from the verified table in
/// `crates/reyin-profiles/profiles/brother-media.toml`. Other widths derive from the head border
/// constant; **Verify** both against the Brother raster reference before
/// relying on them for position-critical work.
///
/// Returns `None` when the printable area does not fit the head.
pub fn media_info(width_mm: u16, head_dots: u32) -> Option<MediaInfo> {
    let printable_dots = match width_mm {
        12 => 106,
        29 => 306,
        62 => 696,
        _ => {
            let full = Um::from_mm(i32::from(width_mm)).to_dots(300).0;
            full.saturating_sub(HEAD_BORDER_DOTS)
        }
    };
    if printable_dots == 0 || printable_dots > head_dots {
        return None;
    }
    Some(MediaInfo {
        width_mm,
        printable_dots,
        left_margin_dots: (head_dots - printable_dots) / 2,
    })
}

/// Mirror one label row (packed MSB-first, `width` dots, 1 = black) into a
/// head line of `line.len()` bytes: the row's bit order is reversed and the
/// result is placed so the label's reading-left edge sits at
/// `media.left_margin_dots + width - 1` (the head's far edge relative to the
/// label's left). Bits outside `[left_margin, left_margin + width)` stay 0.
pub fn place_row(line: &mut [u8], row: &[u8], width: u32, media: &MediaInfo) {
    line.fill(0);
    let margin = media.left_margin_dots;
    for x in 0..width {
        let bit = row[(x / 8) as usize] & (0x80 >> (x % 8));
        if bit != 0 {
            let p = margin + width - 1 - x;
            line[(p / 8) as usize] |= 0x80 >> (p % 8);
        }
    }
}

/// Whether every dot of `line` within `width` head dots is white.
pub(crate) fn line_is_blank(line: &[u8], width: u32) -> bool {
    let full = (width / 8) as usize;
    if line[..full].iter().any(|&b| b != 0) {
        return false;
    }
    let rem = width % 8;
    if rem == 0 {
        return true;
    }
    let mask = u8::MAX << (8 - rem);
    line[full] & mask == 0
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn table_rows_match_the_profile_catalog() {
        let m = media_info(62, HEAD_DOTS_720).unwrap();
        assert_eq!(m.printable_dots, 696);
        assert_eq!(m.left_margin_dots, 12);
        let m = media_info(29, HEAD_DOTS_720).unwrap();
        assert_eq!(m.printable_dots, 306);
        assert_eq!(m.left_margin_dots, 207);
        let m = media_info(12, HEAD_DOTS_720).unwrap();
        assert_eq!(m.printable_dots, 106);
        assert_eq!(m.left_margin_dots, 307);
    }

    #[test]
    fn wide_media_centres_on_the_ql1100_head() {
        let m = media_info(102, HEAD_DOTS_1296).unwrap();
        assert_eq!(m.printable_dots, 1169);
        assert_eq!(m.left_margin_dots, (1296 - 1169) / 2);
        // 62 mm tape on a wide head keeps its printable width.
        let m = media_info(62, HEAD_DOTS_1296).unwrap();
        assert_eq!(m.printable_dots, 696);
        assert_eq!(m.left_margin_dots, 300);
    }

    #[test]
    fn unknown_widths_derive_from_the_head_border() {
        assert_eq!(
            media_info(38, HEAD_DOTS_720).unwrap().printable_dots,
            Um::from_mm(38).to_dots(300).0 - 36
        );
        // Unprintable on this head.
        assert!(media_info(102, HEAD_DOTS_720).is_none());
    }

    #[test]
    fn rows_are_mirrored_into_the_printable_area() {
        let media = media_info(62, HEAD_DOTS_720).unwrap();
        let mut line = vec![0u8; 90];
        // Reading-left dot (bit 7 of byte 0) must land at the far edge of the
        // printable area; reading-right dot (bit 0) at its near edge.
        place_row(&mut line, &[0b1000_0001], 8, &media);
        let far = (media.left_margin_dots + 7) as usize;
        let near = media.left_margin_dots as usize;
        assert_eq!(line[far / 8] & (0x80 >> (far % 8)), 0x80 >> (far % 8));
        assert_eq!(line[near / 8] & (0x80 >> (near % 8)), 0x80 >> (near % 8));
        // One dot in, one dot out: mirror exchanges their positions.
        let mut line = vec![0u8; 90];
        place_row(&mut line, &[0b0100_0010], 8, &media);
        let x1 = (media.left_margin_dots + 1) as usize;
        let x6 = (media.left_margin_dots + 6) as usize;
        assert_ne!(line[x1 / 8] & (0x80 >> (x1 % 8)), 0);
        assert_ne!(line[x6 / 8] & (0x80 >> (x6 % 8)), 0);
        let x0 = media.left_margin_dots as usize;
        let x7 = (media.left_margin_dots + 7) as usize;
        assert_eq!(line[x0 / 8] & (0x80 >> (x0 % 8)), 0);
        assert_eq!(line[x7 / 8] & (0x80 >> (x7 % 8)), 0);
    }

    #[test]
    fn rows_narrower_than_the_printable_area_stay_left() {
        let media = media_info(62, HEAD_DOTS_720).unwrap();
        let mut line = vec![0u8; 90];
        place_row(&mut line, &[0b1000_0000], 1, &media);
        // The single dot is the label's left edge: the far edge of the area.
        let p = (media.left_margin_dots + 1 - 1) as usize;
        assert_ne!(line[p / 8] & (0x80 >> (p % 8)), 0);
        assert!(line_is_blank(&line, media.left_margin_dots));
    }

    #[test]
    fn blank_detection_respects_width() {
        let mut line = vec![0u8; 90];
        assert!(line_is_blank(&line, 720));
        line[89] = 0x01; // last dot of the head
        assert!(!line_is_blank(&line, 720));
        // Outside the printable area still counts for a full-head check.
        let mut line = vec![0u8; 90];
        line[0] = 0x80;
        assert!(!line_is_blank(&line, 720));
    }
}
