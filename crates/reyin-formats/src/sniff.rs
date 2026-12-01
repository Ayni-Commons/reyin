//! Format detection from magic numbers and MIME types.

use reyin_model::document::DocumentFormat;

/// Detect the document format from the first bytes of a stream.
///
/// Returns `None` when the header is too short or unrecognized.
pub fn sniff(head: &[u8]) -> Option<DocumentFormat> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(DocumentFormat::Png)
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(DocumentFormat::Jpeg)
    } else if head.starts_with(b"RaS2") {
        Some(DocumentFormat::PwgRaster)
    } else if head.starts_with(b"UNIRAST\0") {
        Some(DocumentFormat::Urf)
    } else if head.starts_with(b"%PDF-") {
        Some(DocumentFormat::Pdf)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_numbers_are_recognized() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n\0\0"), Some(DocumentFormat::Png));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(DocumentFormat::Jpeg));
        assert_eq!(sniff(b"RaS2"), Some(DocumentFormat::PwgRaster));
        assert_eq!(sniff(b"UNIRAST\0\x01"), Some(DocumentFormat::Urf));
        assert_eq!(sniff(b"%PDF-1.4"), Some(DocumentFormat::Pdf));
        assert_eq!(sniff(b"unknown"), None);
        assert_eq!(sniff(b""), None);
    }
}
