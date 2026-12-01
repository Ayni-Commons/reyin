//! Fit and best-fit: choose symbol version, ECC level and whole-dot module size for a
//! payload and a label area. The level is at least the requested one when that fits;
//! otherwise the fit falls back to the strongest weaker level that does (down to L).
//!
//! The fit rule (docs/standards/qr-code.md):
//!
//! ```text
//! n_min = max(3, ceil(min_module_um × dpi / 25 400))
//! fits  ⇔ (17 + 4·version + 8) × n ≤ min(area.w, area.h)   for some n ≥ n_min
//! ```

use reyin_model::units::{Dots, Dpi, Um};

use crate::encode::encode_symbol;
use crate::logo::{self, LogoSpec};
use crate::matrix::{QrMatrix, symbol_size};
use crate::payload::Payload;
use crate::{Ecc, EncodedPayload};

/// A fit request. Construct with [`FitRequest::new`] and override fields as needed;
/// `ecc_min` defaults to M and `min_module` to 400 µm.
#[derive(Clone, Debug)]
pub struct FitRequest {
    /// The encoded payload.
    pub payload: EncodedPayload,
    /// Requested ECC level: M unless a stronger or weaker level is wanted. When the
    /// payload does not fit at it, the fit falls back to the strongest weaker level
    /// that fits; compare the result's `ecc` with this to detect the fallback.
    pub ecc_min: Ecc,
    /// Available width × height in dots; the quiet zone is included in the footprint.
    pub area: (Dots, Dots),
    /// Resolution. The module pitch uses the coarser of the two axes, so a symbol
    /// always scans at the worst-case resolution.
    pub dpi: Dpi,
    /// Minimum module size. Default 400 µm (phones do not read smaller modules); the "far scanning" preset is 500 µm.
    pub min_module: Um,
    /// Pin the version (1–40); otherwise the smallest version that fits is used.
    pub version: Option<u8>,
    /// A logo to overlay; forces ECC ≥ Q and limits the covered area.
    pub logo: Option<LogoSpec>,
    /// The structured payload this was encoded from, if available. Used only for
    /// field-aware fit suggestions ([`Suggestion::DropFields`]); defaults to `None`.
    pub structured: Option<Payload>,
}

impl FitRequest {
    /// A request for `payload` in `area` at `dpi`, with ECC M and 400 µm modules.
    pub fn new(payload: EncodedPayload, area: (Dots, Dots), dpi: Dpi) -> Self {
        Self {
            payload,
            ecc_min: Ecc::M,
            area,
            dpi,
            min_module: Um(reyin_model::label::QR_MIN_MODULE_UM),
            version: None,
            logo: None,
            structured: None,
        }
    }
}

/// The outcome of a fit.
#[derive(Clone, Debug, PartialEq)]
pub enum FitResult {
    /// The payload fits. `module_dots` is the whole-dot module size, `module_um` the
    /// same in micrometres at the request DPI, and `size` the symbol side **including
    /// the 4-module quiet zone**, in micrometres.
    Fits {
        /// Symbol version (1–40).
        version: u8,
        /// ECC level used: the requested one or, if the payload did not fit at it,
        /// the strongest weaker one that does.
        ecc: Ecc,
        /// Module size in dots (≥ n_min).
        module_dots: u32,
        /// Module size in micrometres at the request DPI.
        module_um: Um,
        /// Symbol side including the quiet zone, in micrometres.
        size: Um,
        /// The encoded symbol.
        symbol: QrMatrix,
    },
    /// No longer returned: a payload that fits only at level L now comes back as
    /// [`FitResult::Fits`] with `ecc` L. The variant
    /// stays so the language bindings keep compiling until they drop it.
    #[doc(hidden)]
    FitsOnlyAtL {
        /// Unused.
        suggestions: Vec<Suggestion>,
    },
    /// The payload does not fit at all (even at L) in the given area.
    TooLarge {
        /// Bytes over the version-40 capacity (0 when capacity fits but the area does
        /// not).
        bytes_over: usize,
        /// How to make it fit.
        suggestions: Vec<Suggestion>,
    },
}

/// A hint for making a payload fit.
#[derive(Clone, Debug, PartialEq)]
pub enum Suggestion {
    /// Use a shorter payload format instead (e.g. MeCard for vCard).
    ShorterFormat(&'static str),
    /// Drop these (optional, long) fields.
    DropFields(Vec<String>),
    /// Enlarge the available area; `min_side` is the shortest side needed.
    LargerArea {
        /// Required shortest side in micrometres.
        min_side: Um,
    },
    /// Print at a higher DPI.
    HigherDpi(u16),
}

/// Whole-dot module minimum: `max(3, ceil(min_module_um × dpi / 25 400))`.
fn module_min_dots(min_module: Um, dpi: u16) -> u32 {
    let n = (i64::from(min_module.0) * i64::from(dpi) + 25_399) / 25_400;
    n.clamp(3, i64::from(u32::MAX)) as u32
}

/// Byte-mode capacity of version 40 at ECC L, the largest any symbol holds (ISO/IEC
/// 18004); a test pins it against the encoder.
pub(crate) const MAX_BYTES_L: usize = 2953;

/// Byte-mode capacity of a version/ECC pair, derived from the encoder (ISO/IEC 18004
/// codeword tables). Used by validation, suggestions and the published-table test.
pub fn capacity_bytes(version: u8, ecc: Ecc) -> usize {
    capacity_bytes_q(version, ecc.to_qgen())
}

fn capacity_bytes_q(version: u8, ecc: qrcodegen::QrCodeEcc) -> usize {
    // Binary search the largest byte payload that encodes at exactly this version in
    // byte mode ('a' repeated), without ECC boosting.
    let version = version.clamp(1, 40);
    let min = qrcodegen::Version::new(version);
    let fits = |len: usize| -> bool {
        let data = vec![b'a'; len];
        encode_symbol(&data, ecc, min, min).is_ok()
    };
    if !fits(1) {
        return 0;
    }
    let mut lo = 1usize;
    let mut hi = 1usize;
    while fits(hi) && hi < 4096 {
        hi *= 2;
    }
    hi = hi.min(4096);
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// The smallest version holding the payload at `ecc`, honouring `pinned`.
fn smallest_version(data: &[u8], ecc: qrcodegen::QrCodeEcc, pinned: Option<u8>) -> Option<u8> {
    match pinned {
        Some(v) => {
            let version = qrcodegen::Version::new(v.clamp(1, 40));
            encode_symbol(data, ecc, version, version)
                .ok()
                .map(|qr| qr.version().value())
        }
        None => encode_symbol(data, ecc, qrcodegen::Version::MIN, qrcodegen::Version::MAX)
            .ok()
            .map(|qr| qr.version().value()),
    }
}

/// A version, level and whole-dot module size that fits the area.
#[derive(Clone)]
struct Candidate {
    version: u8,
    ecc: Ecc,
    module_dots: u32,
}

fn try_candidates(req: &FitRequest, ecc_min: Ecc, side_dots: u32, n_min: u32) -> Vec<Candidate> {
    let mut out = Vec::new();
    for ecc in ecc_min.and_stronger() {
        let Some(version) = smallest_version(&req.payload.data, ecc.to_qgen(), req.version) else {
            break; // higher ECC levels hold strictly less data
        };
        let footprint = (u64::from(symbol_size(version)) + 8) * u64::from(n_min);
        if footprint > u64::from(side_dots) {
            break; // larger versions only need more room
        }
        let module_dots = u64::from(side_dots) / (u64::from(symbol_size(version)) + 8);
        let module_dots = module_dots.min(u64::from(u32::MAX)) as u32;
        if let Some(logo) = &req.logo {
            let module_um = Dots(module_dots).to_um(req.dpi.x.min(req.dpi.y));
            if logo::covered_modules(logo, module_um) > logo::allowed_modules(ecc, version) {
                continue; // try the next (stronger) level
            }
        }
        out.push(Candidate {
            version,
            ecc,
            module_dots,
        });
    }
    out
}

fn to_fits(req: &FitRequest, c: Candidate) -> FitResult {
    let size_modules = u32::from(symbol_size(c.version)) + 8;
    let module_um = Dots(c.module_dots).to_um(req.dpi.x.min(req.dpi.y));
    let size = Dots(size_modules * c.module_dots).to_um(req.dpi.x.min(req.dpi.y));
    let qr = encode_symbol(
        &req.payload.data,
        c.ecc.to_qgen(),
        qrcodegen::Version::new(c.version),
        qrcodegen::Version::new(c.version),
    );
    let Ok(qr) = qr else {
        return FitResult::TooLarge {
            bytes_over: req.payload.data.len(),
            suggestions: Vec::new(),
        };
    };
    FitResult::Fits {
        version: c.version,
        ecc: c.ecc,
        module_dots: c.module_dots,
        module_um,
        size,
        symbol: QrMatrix::from_qrcode(&qr),
    }
}

/// Compute suggestions for a payload that did not fit.
fn suggestions(req: &FitRequest, fits_at_l_capacity: bool) -> Vec<Suggestion> {
    let mut out = Vec::new();
    let dpi = req.dpi.x.min(req.dpi.y);
    let n_min = module_min_dots(req.min_module, dpi);

    if let Some(hint) = req
        .structured
        .as_ref()
        .and_then(shorter_format_hint)
        .or_else(|| shorter_format_hint_bytes(&req.payload))
    {
        out.push(Suggestion::ShorterFormat(hint));
    }
    let fields = req
        .structured
        .as_ref()
        .map_or_else(Vec::new, droppable_fields);
    if !fields.is_empty() {
        out.push(Suggestion::DropFields(fields));
    }

    // Version that would be needed at the requested ECC (or version 40 when even that
    // does not hold the payload).
    let version_needed = smallest_version(&req.payload.data, req.ecc_min.to_qgen(), None)
        .unwrap_or(40)
        .max(req.version.unwrap_or(1));
    let side = req.area.0.0.min(req.area.1.0);

    // Larger area: the side that fits the needed version at n_min.
    let needed_side = (u64::from(symbol_size(version_needed)) + 8) * u64::from(n_min);
    let min_side = Dots(needed_side.min(u64::from(u32::MAX)) as u32).to_um(dpi);
    if min_side > Dots(side).to_um(dpi) || !fits_at_l_capacity {
        out.push(Suggestion::LargerArea { min_side });
    }

    // Higher DPI: one more dot per module than currently fits.
    let current_n = u64::from(side) / (u64::from(symbol_size(version_needed)) + 8);
    let n_needed = current_n.saturating_add(1).max(u64::from(n_min));
    if fits_at_l_capacity && n_needed <= 32 {
        let min_module = i64::from(req.min_module.0).max(1) as u64;
        let dpi_needed = (n_needed * 25_400).div_ceil(min_module);
        if dpi_needed <= 2400 && dpi_needed > u64::from(dpi) {
            out.push(Suggestion::HigherDpi(
                dpi_needed.min(u64::from(u16::MAX)) as u16
            ));
        }
    }
    out
}

/// A shorter format worth suggesting, if any (traceable to the payload standards).
pub(crate) fn shorter_format_hint(payload: &Payload) -> Option<&'static str> {
    // MeCard is offered when vCard is too large (docs/standards/qr-payload-formats.md).
    match payload {
        Payload::Vcard { .. } => Some("mecard"),
        _ => None,
    }
}

/// Byte-level fallback when no structured payload is available.
fn shorter_format_hint_bytes(payload: &EncodedPayload) -> Option<&'static str> {
    if payload.data.starts_with(b"BEGIN:VCARD") {
        Some("mecard")
    } else {
        None
    }
}

/// Optional, potentially long fields of the structured payload (for `DropFields`),
/// longest first.
pub(crate) fn droppable_fields(payload: &Payload) -> Vec<String> {
    let mut fields: Vec<(String, usize)> = Vec::new();
    let mut push_if_long = |path: &str, value: Option<&String>| {
        if let Some(v) = value.filter(|v| v.chars().count() > 8) {
            fields.push((path.to_string(), v.chars().count()));
        }
    };
    match payload {
        Payload::Vcard { contact, .. } | Payload::Mecard { contact } => {
            push_if_long("note", contact.note.as_ref());
            for (i, a) in contact.addresses.iter().enumerate() {
                push_if_long(&format!("addresses[{i}]"), Some(a));
            }
            push_if_long("organization", contact.organization.as_ref());
        }
        Payload::Event { event } => {
            push_if_long("description", event.description.as_ref());
            push_if_long("location", event.location.as_ref());
        }
        Payload::Email { subject, body, .. } => {
            push_if_long("subject", subject.as_ref());
            push_if_long("body", body.as_ref());
        }
        Payload::Sms { message, .. } | Payload::Whatsapp { message, .. } => {
            push_if_long("message", message.as_ref());
        }
        Payload::Epc {
            reference, text, ..
        } => {
            push_if_long("reference", reference.as_ref());
            push_if_long("text", text.as_ref());
        }
        Payload::Pix { description, .. } => push_if_long("description", description.as_ref()),
        Payload::Gs1DigitalLink { serial, lot, .. } => {
            push_if_long("serial", serial.as_ref());
            push_if_long("lot", lot.as_ref());
        }
        _ => {}
    }
    fields.sort_by_key(|f| std::cmp::Reverse(f.1));
    fields.truncate(4);
    fields.into_iter().map(|(p, _)| p).collect()
}

/// Choose the smallest symbol at the minimum ECC that fits the area.
///
/// Equivalent to `best_fit(req, false)`.
pub fn fit(req: &FitRequest) -> FitResult {
    best_fit(req, false)
}

/// Choose the best fit.
///
/// With `prefer_higher_ecc`, the strongest level (up to H) that still fits is
/// returned; otherwise the minimum level. Within a level the smallest version (and
/// therefore the largest whole-dot module) wins.
pub fn best_fit(req: &FitRequest, prefer_higher_ecc: bool) -> FitResult {
    let dpi = req.dpi.x.min(req.dpi.y);
    let n_min = module_min_dots(req.min_module, dpi);
    let side_dots = req.area.0.0.min(req.area.1.0);
    let ecc_min = if req.logo.is_some() {
        req.ecc_min.max(Ecc::Q)
    } else {
        req.ecc_min
    };

    let candidates = try_candidates(req, ecc_min, side_dots, n_min);
    let chosen = if prefer_higher_ecc {
        // Highest ECC tried wins; within it, the largest module (smallest version).
        candidates.last().cloned()
    } else {
        candidates.first().cloned()
    };
    if let Some(c) = chosen {
        return to_fits(req, c);
    }

    // Nothing fits at the requested level: fall back to the strongest weaker level
    // that does (down to L). The caller sees `ecc` below the request and warns.
    // A logo is never drawn below Q: its coverage limit is the reason for that floor.
    let weaker: Vec<Ecc> = if req.logo.is_some() {
        Vec::new()
    } else {
        ecc_min.weaker().collect()
    };
    for ecc in weaker {
        if let Some(c) = try_candidates(req, ecc, side_dots, n_min)
            .into_iter()
            .find(|c| c.ecc == ecc)
        {
            return to_fits(req, c);
        }
    }
    let can_hold_at_l =
        smallest_version(&req.payload.data, Ecc::L.to_qgen(), req.version).is_some();
    let cap_l = MAX_BYTES_L;
    let bytes_over = req.payload.data.len().saturating_sub(cap_l);
    FitResult::TooLarge {
        bytes_over,
        suggestions: suggestions(req, can_hold_at_l),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::payload::Payload;

    fn encoded(bytes: &[u8]) -> EncodedPayload {
        EncodedPayload {
            data: bytes.to_vec(),
            eci_utf8: false,
        }
    }

    /// The worked example from docs/standards/qr-code.md: a 25.4 mm square at 203 dpi
    /// is 203 dots; n_min = ceil(0.4 * 203 / 25.4) = 4 (the 0.4 mm floor), so
    /// `(25 + 4v) * 4 ≤ 203` gives v ≤ 6; version 6-M holds 106 bytes and not 107.
    #[test]
    fn worked_example() {
        let area = (Dots(203), Dots(203));
        let dpi = Dpi::square(203);

        let fits_106 = best_fit(&FitRequest::new(encoded(&[b'a'; 106]), area, dpi), false);
        let FitResult::Fits {
            version,
            ecc,
            module_dots,
            ..
        } = fits_106
        else {
            panic!("106 bytes must fit the worked example: {fits_106:?}");
        };
        assert_eq!(version, 6);
        assert_eq!(ecc, Ecc::M);
        assert_eq!(module_dots, 4);

        // 107 bytes do not fit at M in this area. The fit falls back to level L
        // (version 6-L holds 134 bytes) and reports it, so the caller can warn.
        let l_fallback = best_fit(&FitRequest::new(encoded(&[b'a'; 107]), area, dpi), false);
        let FitResult::Fits { ecc, version, .. } = l_fallback else {
            panic!("107 bytes fit at L: {l_fallback:?}");
        };
        assert_eq!((version, ecc), (6, Ecc::L));
        // Preferring higher ECC does not help: nothing above L fits.
        let preferred = best_fit(&FitRequest::new(encoded(&[b'a'; 107]), area, dpi), true);
        assert!(matches!(preferred, FitResult::Fits { ecc: Ecc::L, .. }));
        // 135 bytes need version 7 even at L, which does not fit 203 dots at 4 dots a module.
        let none = best_fit(&FitRequest::new(encoded(&[b'a'; 135]), area, dpi), false);
        assert!(matches!(none, FitResult::TooLarge { .. }), "{none:?}");
    }

    #[test]
    fn an_explicit_l_request_gives_larger_modules_for_a_dense_payload() {
        // 1,675 bytes (an RSA-2048 key as PEM) in a 760-dot-wide area at 203 dpi.
        let data = vec![b'a'; 1675];
        let area = (Dots(760), Dots(1159));
        let at_m = best_fit(
            &FitRequest::new(encoded(&data), area, Dpi::square(203)),
            false,
        );
        let mut low = FitRequest::new(encoded(&data), area, Dpi::square(203));
        low.ecc_min = Ecc::L;
        let at_l = best_fit(&low, false);
        let (
            FitResult::Fits {
                module_dots: m,
                ecc: em,
                ..
            },
            FitResult::Fits {
                module_dots: l,
                ecc: el,
                ..
            },
        ) = (at_m, at_l)
        else {
            panic!("both fit");
        };
        assert_eq!((em, el), (Ecc::M, Ecc::L));
        assert!(
            l > m,
            "L modules ({l} dots) are larger than M modules ({m} dots)"
        );
    }

    #[test]
    fn the_default_request_stays_at_m_or_higher_when_it_fits() {
        // Tiny payload at a generous area: the default request is never lowered
        // to L; the fallback only happens when M does not fit.
        for prefer in [false, true] {
            let result = best_fit(
                &FitRequest::new(
                    encoded(b"https://example.com"),
                    (Dots(1000), Dots(1000)),
                    Dpi::square(300),
                ),
                prefer,
            );
            match result {
                FitResult::Fits { ecc, .. } => {
                    assert!(ecc >= Ecc::M);
                }
                other => panic!("must fit: {other:?}"),
            }
        }
    }

    #[test]
    fn prefer_higher_ecc_picks_strongest_that_fits() {
        let req = FitRequest::new(
            encoded(b"https://example.com/x"),
            (Dots(1000), Dots(1000)),
            Dpi::square(300),
        );
        let FitResult::Fits { ecc, version, .. } = best_fit(&req, true) else {
            panic!("must fit");
        };
        assert_eq!(ecc, Ecc::H);
        // 21 bytes at H: version 3 (24 byte capacity).
        assert_eq!(version, 3);
        // Without preference: minimal level and version, largest module.
        // 21 bytes need version 2 at M (26 byte capacity): 1000 / (25+8) = 30.
        let FitResult::Fits {
            ecc,
            version,
            module_dots,
            ..
        } = best_fit(&req, false)
        else {
            panic!("must fit");
        };
        assert_eq!(ecc, Ecc::M);
        assert_eq!(version, 2);
        assert_eq!(module_dots, 30);
    }

    #[test]
    fn module_min_dots_rule() {
        assert_eq!(module_min_dots(Um(330), 203), 3);
        assert_eq!(module_min_dots(Um(330), 300), 4);
        assert_eq!(module_min_dots(Um(330), 600), 8);
        assert_eq!(module_min_dots(Um(100), 600), 3); // never below 3
        assert_eq!(module_min_dots(Um(500), 203), 4); // far-scanning preset
        assert_eq!(module_min_dots(Um(500), 300), 6);
    }

    #[test]
    fn too_large_reports_bytes_over() {
        let req = FitRequest::new(
            encoded(&[b'a'; 4000]),
            (Dots(4000), Dots(4000)),
            Dpi::square(300),
        );
        let FitResult::TooLarge {
            bytes_over,
            suggestions,
        } = best_fit(&req, false)
        else {
            panic!("4000 bytes cannot fit any symbol");
        };
        assert_eq!(bytes_over, 4000 - capacity_bytes(40, Ecc::L));
        assert!(
            suggestions
                .iter()
                .any(|s| matches!(s, Suggestion::LargerArea { .. }))
        );
    }

    #[test]
    fn pinned_version_is_respected() {
        let mut req = FitRequest::new(
            encoded(b"https://example.com"),
            (Dots(500), Dots(500)),
            Dpi::square(203),
        );
        req.version = Some(5);
        let FitResult::Fits { version, .. } = best_fit(&req, false) else {
            panic!("must fit");
        };
        assert_eq!(version, 5);
        // A pinned version that cannot hold the payload is refused.
        let mut tiny = FitRequest::new(
            encoded(&[b'a'; 300]),
            (Dots(5000), Dots(5000)),
            Dpi::square(203),
        );
        tiny.version = Some(3);
        assert!(matches!(best_fit(&tiny, false), FitResult::TooLarge { .. }));
    }

    #[test]
    fn the_largest_capacity_constant_matches_the_encoder() {
        assert_eq!(capacity_bytes(40, Ecc::L), MAX_BYTES_L);
    }

    #[test]
    fn a_payload_only_level_l_can_hold_encodes_and_fits_when_the_area_allows() {
        // 2,500 bytes exceed version 40 at M (2,331) but fit at L (2,953).
        let data = vec![b'a'; 2500];
        let payload = Payload::Text {
            text: "a".repeat(2500),
        };
        assert!(
            payload.encode().is_ok(),
            "encode accepts up to the L capacity"
        );
        let area = (Dots(3000), Dots(3000));
        let result = best_fit(
            &FitRequest::new(encoded(&data), area, Dpi::square(300)),
            false,
        );
        assert!(
            matches!(result, FitResult::Fits { ecc: Ecc::L, .. }),
            "{result:?}"
        );
    }

    #[test]
    fn a_logo_never_falls_back_below_q() {
        // 700 bytes with a logo need ECC Q or H; the area only allows a symbol that
        // holds them at M, so the fit must refuse instead of drawing a logo at M.
        let data = vec![b'a'; 700];
        let area = (Dots(260), Dots(260));
        let mut req = FitRequest::new(encoded(&data), area, Dpi::square(203));
        req.logo = Some(crate::logo::LogoSpec::square(Um(3000)));
        let result = best_fit(&req, false);
        assert!(matches!(result, FitResult::TooLarge { .. }), "{result:?}");
    }

    #[test]
    fn capacity_at_v1_m_is_14_bytes() {
        assert_eq!(capacity_bytes(1, Ecc::M), 14);
        assert_eq!(capacity_bytes(40, Ecc::M), 2331);
        assert_eq!(capacity_bytes(40, Ecc::H), 1273);
    }

    #[test]
    fn suggestions_include_shorter_format_for_vcard() {
        // Build a vCard large enough to be refused on a small label, and check the
        // suggestion machinery points at MeCard and long fields.
        let payload = Payload::Vcard {
            version: crate::payload::VcardVersion::V3,
            contact: crate::payload::Contact {
                first_name: "Ana".into(),
                last_name: "Souza".into(),
                note: Some("word ".repeat(180)),
                ..crate::payload::Contact::default()
            },
        };
        assert_eq!(super::shorter_format_hint(&payload), Some("mecard"));

        let mut req = FitRequest::new(
            payload.encode().unwrap(),
            (Dots(203), Dots(203)),
            Dpi::square(203),
        );
        req.structured = Some(payload.clone());
        let result = best_fit(&req, false);
        match result {
            FitResult::TooLarge { suggestions, .. } => {
                assert!(
                    suggestions
                        .iter()
                        .any(|s| matches!(s, Suggestion::ShorterFormat("mecard")))
                );
                assert!(suggestions.iter().any(
                    |s| matches!(s, Suggestion::DropFields(f) if f.contains(&"note".to_string()))
                ));
            }
            other => panic!("expected a refusal on a 203-dot label: {other:?}"),
        }
    }
}
