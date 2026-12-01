//! Printable-area table and head-line layout for Brother P-touch TZe tape,
//! per the vendor raster command reference (PT-H500/P700/E500 family, 128-pin
//! 180 dpi head) as recorded in docs/standards/brother-raster.md.
#![forbid(unsafe_code)]

use reyin_model::units::Um;

/// Media type code for laminated TZe tape (ESC i z n2 / status byte 11).
pub const MEDIA_TYPE_LAMINATED: u8 = 0x01;
/// Media type code for non-laminated tape.
pub const MEDIA_TYPE_NON_LAMINATED: u8 = 0x03;

/// The 128-dot P-touch head of PT-P700/P710BT/E550W class models.
pub const HEAD_DOTS_128: u32 = 128;

/// One row of the P-touch printable-area table (128-pin head, 180 dpi).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MediaInfo {
    /// Tape width in whole millimetres (3.5 mm tables use 4).
    pub width_mm: u16,
    /// Printable width in dots.
    pub printable_dots: u32,
    /// Head dots left blank before the printable area.
    pub left_margin_dots: u32,
}

/// Vendor printable-area rows: (tape width mm, printable dots, left offset
/// within the tape in dots). Offset is reduced by the head's centring shift
/// for tapes wider than the head.
const ROWS: [(u16, u32, u32); 6] = [
    (4, 24, 0),
    (6, 32, 5),
    (9, 50, 7),
    (12, 70, 7),
    (18, 112, 8),
    (24, 128, 21),
];

/// Printable-area data for a tape width on a P-touch head.
pub fn media_info(width_mm: u16, head_dots: u32) -> Option<MediaInfo> {
    let (_, printable_dots, offset_dots) = ROWS.iter().copied().find(|row| row.0 == width_mm)?;
    if printable_dots > head_dots {
        return None;
    }
    let tape_dots = Um::from_mm(i32::from(width_mm)).to_dots(180).0;
    let left_margin_dots = if tape_dots <= head_dots {
        (head_dots - tape_dots) / 2 + offset_dots
    } else {
        offset_dots.saturating_sub((tape_dots - head_dots) / 2)
    };
    if left_margin_dots + printable_dots > head_dots {
        return None;
    }
    Some(MediaInfo {
        width_mm,
        printable_dots,
        left_margin_dots,
    })
}

/// Mirror one label row into the head line, centred per the media table.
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

/// Whether every dot of the line within the printable width is white.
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
    fn vendor_table_rows_fit_the_head() {
        for (width, printable, offset) in ROWS {
            let media = media_info(width, HEAD_DOTS_128).unwrap();
            assert_eq!(media.printable_dots, printable);
            assert!(media.left_margin_dots + printable <= HEAD_DOTS_128);
            // The 24 mm tape is wider than the 128-dot head; the head is
            // centred on the tape, so the printable area starts at head dot 0.
            let expected = if width == 24 {
                0
            } else {
                let tape = Um::from_mm(i32::from(width)).to_dots(180).0;
                (HEAD_DOTS_128 - tape) / 2 + offset
            };
            assert_eq!(media.left_margin_dots, expected);
        }
    }

    #[test]
    fn unknown_widths_are_rejected() {
        assert!(media_info(20, HEAD_DOTS_128).is_none());
        assert!(media_info(36, HEAD_DOTS_128).is_none());
    }

    #[test]
    fn mirroring_places_the_label_edge_correctly() {
        let media = media_info(12, HEAD_DOTS_128).unwrap();
        let mut line = [0u8; 16];
        let mut row = [0u8; 9];
        row[0] = 0x80; // left-most label dot
        place_row(&mut line, &row, 70, &media);
        // The left-most label dot lands at the far edge of the printable area.
        let last = media.left_margin_dots + 70 - 1;
        assert_ne!(line[(last / 8) as usize] & (0x80 >> (last % 8)), 0);
    }
}
