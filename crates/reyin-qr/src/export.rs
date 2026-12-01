//! Exports of a QR symbol outside a label: SVG and PNG.

use reyin_model::units::Um;

use crate::Error;
use crate::matrix::QrMatrix;
use crate::matrix::rasterize_luma;

/// Render a symbol as an SVG string. `module_px` is the module size in (possibly
/// fractional) pixels; `quiet` is the quiet zone in modules (4 per the standard).
pub fn to_svg(m: &QrMatrix, module_px: f32, quiet: u8) -> String {
    let size = f32::from(m.size());
    let total = size + 2.0 * f32::from(quiet);
    let canvas = total * module_px;
    let mut out = String::with_capacity(1024);
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{canvas}\" height=\"{canvas}\" viewBox=\"0 0 {total} {total}\">"
    ));
    out.push_str(&format!(
        "<rect width=\"{total}\" height=\"{total}\" fill=\"#fff\"/>"
    ));
    out.push_str("<path d=\"");
    for y in 0..m.size() {
        for x in 0..m.size() {
            if m.module(u32::from(x), u32::from(y)) {
                out.push_str(&format!(
                    "M{} {}h1v1h-1z",
                    f32::from(x) + f32::from(quiet),
                    f32::from(y) + f32::from(quiet)
                ));
            }
        }
    }
    out.push_str("\" fill=\"#000\"/></svg>");
    out
}

/// Render a symbol as a grayscale PNG. `module` is the module size in micrometres;
/// the pixel size is derived at `dpi` (at least one pixel per module). The quiet zone
/// is 4 modules as required by the standard.
///
/// Fails with [`Error::Png`] when `module` or `dpi` is not positive; PNG encoding
/// itself cannot fail for a rendered symbol.
pub fn to_png(m: &QrMatrix, dpi: u16, module: Um) -> Result<Vec<u8>, Error> {
    to_png_result(m, dpi, module)
}

fn to_png_result(m: &QrMatrix, dpi: u16, module: Um) -> Result<Vec<u8>, Error> {
    if module.0 <= 0 || dpi == 0 {
        return Err(Error::Png(
            "module size and dpi must be positive".to_string(),
        ));
    }
    // Whole pixels per module (round), at least 1: round(module * dpi / 25400).
    let dots = (i64::from(module.0) * i64::from(dpi) + 12_700) / 25_400;
    let module_px = dots.clamp(1, 256) as u32;
    let (width, height, luma) = rasterize_luma(m, module_px, 4);

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| Error::Png(format!("{e}")))?;
        writer
            .write_image_data(&luma)
            .map_err(|e| Error::Png(format!("{e}")))?;
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::Ecc;
    use crate::encode::encode_symbol;

    fn sample() -> QrMatrix {
        let qr = encode_symbol(
            b"https://example.com",
            Ecc::M.to_qgen(),
            qrcodegen::Version::MIN,
            qrcodegen::Version::MAX,
        )
        .unwrap();
        QrMatrix::from_qrcode(&qr)
    }

    #[test]
    fn svg_structure() {
        let sample = sample();
        let svg = to_svg(&sample, 4.0, 4);
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(svg.contains("<path d=\"M"));
        assert!(svg.ends_with("</svg>"));
        // (size + 8 quiet modules) * 4 px.
        let canvas = (u32::from(sample.size()) + 8) * 4;
        assert!(svg.contains(&format!("width=\"{canvas}\"")));
    }

    #[test]
    fn svg_quiet_zone_is_white() {
        let svg = to_svg(&sample(), 1.0, 4);
        // The first drawn module is at offset >= 4 (quiet zone).
        let path = svg.split("d=\"").nth(1).unwrap();
        assert!(path.starts_with("M4 "));
    }

    #[test]
    fn png_is_valid_grayscale() {
        let sample = sample();
        let png = to_png(&sample, 300, Um(330)).expect("valid inputs encode");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoder = png::Decoder::new(std::io::Cursor::new(&png[..]));
        let reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().color_type, png::ColorType::Grayscale);
        // (size + 8 quiet modules); 330 um at 300 dpi rounds to 4 px per module.
        let canvas = (u32::from(sample.size()) + 8) * 4;
        assert_eq!(reader.info().width, canvas);
        assert_eq!(reader.info().height, canvas);
    }

    #[test]
    fn png_rejects_zero_inputs() {
        assert!(to_png(&sample(), 0, Um(330)).is_err());
        assert!(to_png(&sample(), 300, Um(0)).is_err());
    }
}
