//! `UQ` configuration-inquiry reply parser (identification only).

use reyin_model::driver::Identity;
use reyin_model::units::Dpi;

/// Known model families and their resolutions. Matching is done on whole
/// alphanumeric tokens (so `LP 2844` and `LP2844` both match `LP2844`), and a
/// matched token is returned whole (so `GK420D` keeps its suffix).
///
/// The configuration printout varies per printer and option set (see the
/// standard), so the parser only claims the model name; firmware and serial
/// extraction awaits a captured trace from a real device.
const MODELS: [(&str, u16); 10] = [
    ("TLP2844", 203),
    ("LP2844", 203),
    ("TLP2824", 203),
    ("LP2824", 203),
    ("TLP3842", 300),
    ("LP3842", 300),
    ("GK420", 203),
    ("GX420", 203),
    ("GK430", 300),
    ("GX430", 300),
];

/// Parse a `UQ` reply: the printer's configuration printout, line by line in
/// ASCII, terminated by a blank line. Returns `Some(Identity)` when a line
/// contains a known model token; anything else (including empty input) is
/// `None`, never an error — an unrecognized reply simply means "identify by
/// USB IDs" during discovery.
pub(crate) fn parse_uq(reply: &[u8]) -> Option<Identity> {
    let text = String::from_utf8_lossy(reply);
    for line in text.lines() {
        let tokens: Vec<&str> = line
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty())
            .collect();
        // Model names appear glued ("LP2844") or spaced ("TLP 2844"); check
        // single tokens and adjacent pairs.
        let mut candidates: Vec<String> = tokens.iter().map(|t| t.to_ascii_uppercase()).collect();
        for pair in tokens.windows(2) {
            candidates.push(format!(
                "{}{}",
                pair[0].to_ascii_uppercase(),
                pair[1].to_ascii_uppercase()
            ));
        }
        for candidate in &candidates {
            for &(model, dpi) in &MODELS {
                if candidate.starts_with(model) {
                    return Some(Identity {
                        model: Some(candidate.clone()),
                        firmware: None,
                        serial: None,
                        dpi: Some(Dpi::square(dpi)),
                    });
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_models_across_printout_shapes() {
        // LF-terminated lines, blank line at the end.
        let id =
            parse_uq(b"DARKNESS +10\nSPEED 102 MM/S\nZEBRA LP2844\n\n").expect("identification");
        assert_eq!(id.model.as_deref(), Some("LP2844"));
        assert_eq!(id.dpi, Some(Dpi::square(203)));

        // CRLF lines.
        let id = parse_uq(b"DARKNESS  +10\r\nTLP 2844\r\n\r\n").expect("identification");
        assert_eq!(id.model.as_deref(), Some("TLP2844"));

        // G-Series suffixes stay attached.
        let id = parse_uq(b"PRINTER MODEL: GK420D\r\n\r\n").expect("identification");
        assert_eq!(id.model.as_deref(), Some("GK420D"));

        // 300 dpi family.
        let id = parse_uq(b"LP3842\n\n").expect("identification");
        assert_eq!(id.dpi, Some(Dpi::square(300)));
    }

    #[test]
    fn rejects_garbage_and_lookalikes() {
        assert_eq!(parse_uq(b""), None);
        assert_eq!(parse_uq(b"\n\n"), None);
        assert_eq!(parse_uq(b"DARKNESS +10\nSPEED 102 MM/S\n\n"), None);
        // A bare number is not a model; a token merely containing a model
        // number is not one either.
        assert_eq!(parse_uq(b"2844\n\n"), None);
        assert_eq!(parse_uq(b"MAX2844SPEED\n\n"), None);
        assert_eq!(parse_uq(&[0xFF, 0xFE, 0x00, 0x0A]), None);
    }
}
