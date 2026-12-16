//! Pure-Rust PDF backend using the hayro rasterizer.
//!
//! Not fully memory-safe: `hayro-interpret` turns on `hayro-syntax`'s `unsafe`
//! feature, and its JPEG, image-scaling and colour-management dependencies use
//! `unsafe` and SIMD code on the document's bytes (SE-3 M1).
//!
//! Supports Standard-handler encryption via `Pdf::new_with_password`, and
//! renders banded 8-bit grey at device resolution. hayro is the default engine;
//! PDFium is a developer-build fallback for features hayro does not cover
//! (blending/isolation, knockout groups, colour-key masking).

use bytes::Bytes;
use hayro::hayro_interpret::{InterpreterSettings, TransformExt};
#[cfg(feature = "worker")]
use hayro::hayro_syntax::object::{Dict, Name, Number, Object};
#[cfg(feature = "worker")]
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};
use reyin_model::units::Dpi;
use reyin_model::{Error, ErrorCode};

use crate::{PdfBackend, PdfDocument};

/// A PdfBackend that renders with the pure-Rust hayro rasterizer.
#[derive(Debug, Clone, Copy, Default)]
pub struct HayroBackend;

impl PdfBackend for HayroBackend {
    fn open(&self, data: Bytes, password: Option<&str>) -> Result<Box<dyn PdfDocument>, Error> {
        HayroDocument::open(data, password).map(|doc| Box::new(doc) as Box<dyn PdfDocument>)
    }
}

/// The hayro engine as served by a worker child (`reyind --pdf-worker`).
///
/// It behaves like [`HayroBackend`], except that a document using features
/// hayro cannot render correctly is refused with `E_UNSUPPORTED_OPTION`, so the
/// parent can hand it to PDFium. The parent process never parses or renders the
/// untrusted document itself.
#[cfg(feature = "worker")]
#[derive(Debug, Clone, Copy, Default)]
pub struct HayroWorkerBackend;

#[cfg(feature = "worker")]
impl PdfBackend for HayroWorkerBackend {
    fn open(&self, data: Bytes, password: Option<&str>) -> Result<Box<dyn PdfDocument>, Error> {
        let doc = HayroDocument::open(data, password)?;
        if doc.needs_pdfium_fallback() {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "document needs the PDFium engine",
            ));
        }
        Ok(Box::new(doc))
    }
}

/// An opened hayro document.
pub(crate) struct HayroDocument {
    pdf: Pdf,
    page_count: u32,
}

impl HayroDocument {
    pub(crate) fn open(data: Bytes, password: Option<&str>) -> Result<Self, Error> {
        let pdf = Pdf::new_with_password(data.to_vec(), password.unwrap_or(""))
            .map_err(map_load_error)?;
        let page_count = pdf.pages().len() as u32;
        Ok(Self { pdf, page_count })
    }

    fn page(&self, index: u32) -> Result<&hayro::hayro_syntax::page::Page<'_>, Error> {
        let pages = self.pdf.pages();
        if index as usize >= pages.len() {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("page index {index} out of range ({} pages)", pages.len()),
            ));
        }
        Ok(&pages[index as usize])
    }

    /// True when the document uses a feature hayro does not render correctly
    /// (blending/soft masks/non-opaque alpha, knockout groups, colour-key
    /// masks), so the caller must route it to PDFium. Conservative: scans every
    /// page's /Resources; a nested form XObject with its own transparency is a
    /// known gap.
    #[cfg(feature = "worker")]
    pub(crate) fn needs_pdfium_fallback(&self) -> bool {
        self.pdf.pages().iter().any(page_needs_pdfium)
    }
}

impl PdfDocument for HayroDocument {
    fn page_count(&self) -> u32 {
        self.page_count
    }

    fn page_size_pt(&self, index: u32) -> Result<(f32, f32), Error> {
        Ok(self.page(index)?.render_dimensions())
    }

    fn render_band(
        &mut self,
        index: u32,
        dpi: Dpi,
        y0_px: u32,
        rows: u32,
        out: &mut [u8],
    ) -> Result<(), Error> {
        let page = self.page(index)?;
        let (w_pt, h_pt) = page.render_dimensions();
        let width_px = pixels(w_pt, dpi.x);
        let height_px = pixels(h_pt, dpi.y);
        let need = width_px as usize * rows as usize;
        if rows == 0 || out.len() != need {
            return Err(Error::new(
                ErrorCode::EInternal,
                format!(
                    "render_band: got {} bytes, want {}x{}",
                    out.len(),
                    width_px,
                    rows
                ),
            ));
        }
        if y0_px >= height_px {
            out.fill(255);
            return Ok(());
        }
        let rows = rows.min(height_px - y0_px);
        let need = width_px as usize * rows as usize;
        if width_px > u16::MAX as u32 {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "page width exceeds the hayro backend limit",
            ));
        }

        // hayro's cache is !Send (Rc), so it is rebuilt per call. This
        // re-decodes images/fonts each band; a shared-cache variant needs a
        // self-referential + Send wrapper (follow-up).
        let cache = RenderCache::new();
        let isettings = InterpreterSettings::default();
        let rsettings = RenderSettings::default();

        // Round-first scale (matching PDFium) so the page maps exactly onto
        // width_px x height_px; then shift the band to the device origin.
        let sx = if w_pt > 0.0 {
            f64::from(width_px) / f64::from(w_pt)
        } else {
            1.0
        };
        let sy = if h_pt > 0.0 {
            f64::from(height_px) / f64::from(h_pt)
        } else {
            1.0
        };
        let transform = Affine::translate((0.0, -f64::from(y0_px)))
            * Affine::scale_non_uniform(sx, sy)
            * page.initial_transform(true).to_kurbo();

        let mut ctx = RenderContext::new(width_px as u16, rows as u16);
        render_into(page, &cache, &isettings, &rsettings, &mut ctx, transform);
        ctx.flush();
        let mut pix = Pixmap::new(width_px as u16, rows as u16);
        ctx.render_with(
            &mut pix,
            &mut Resources::default(),
            RasterizerSettings {
                target_init: TargetInit::Clear(WHITE),
                ..Default::default()
            },
        );

        // Premultiplied RGBA over an opaque white clear: alpha == 255, so the
        // channels are the straight colour. Rec.601 luma -> 8-bit grey.
        for (dst, px) in out[..need].iter_mut().zip(pix.data()) {
            let [r, g, b, _a] = px.to_u8_array();
            let grey =
                (0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b)).round() as u8;
            *dst = grey;
        }
        out[need..].fill(255);
        Ok(())
    }
}

/// round(pt * dpi / 72) as a pixel count, saturating.
fn pixels(pt: f32, dpi: u16) -> u32 {
    let v = (f64::from(pt) * f64::from(dpi) / 72.0).round();
    if v <= 0.0 {
        0
    } else if v >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        v as u32
    }
}

/// Detect transparency/knockout/colour-key features hayro does not render
/// correctly, on one page's resources. See [`HayroDocument::needs_pdfium_fallback`].
#[cfg(feature = "worker")]
fn page_needs_pdfium(page: &Page<'_>) -> bool {
    // Knockout transparency group on the page itself.
    if let Some(group) = page.raw().get::<Dict>(b"Group")
        && matches!(group.get::<Object>(b"K"), Some(Object::Boolean(true)))
    {
        return true;
    }
    let res = page.resources();
    for name in res.ext_g_states.keys() {
        let Some(gs) = res.get_ext_g_state(&name) else {
            continue;
        };
        if let Some(bm) = gs.get::<Name>(b"BM")
            && bm.as_str() != "Normal"
        {
            return true;
        }
        if gs.contains_key(b"SMask") {
            return true;
        }
        if let Some(ca) = gs.get::<Number>(b"ca")
            && ca.as_f64() < 1.0
        {
            return true;
        }
        if let Some(ca) = gs.get::<Number>(b"CA")
            && ca.as_f64() < 1.0
        {
            return true;
        }
    }
    for name in res.x_objects.keys() {
        let Some(xobj) = res.get_x_object(&name) else {
            continue;
        };
        let d = xobj.dict();
        let is_image = d
            .get::<Name>(b"Subtype")
            .map(|n| n.as_str() == "Image")
            .unwrap_or(false);
        if is_image && (d.contains_key(b"Mask") || d.contains_key(b"SMask")) {
            return true;
        }
    }
    false
}

fn map_load_error(e: LoadPdfError) -> Error {
    use hayro::hayro_syntax::DecryptionError;
    match e {
        LoadPdfError::Decryption(DecryptionError::PasswordProtected) => {
            Error::new(ErrorCode::EAuth, "encrypted PDF needs a password")
        }
        LoadPdfError::Decryption(DecryptionError::UnsupportedAlgorithm) => Error::new(
            ErrorCode::EUnsupportedFormat,
            "PDF uses an unsupported encryption algorithm",
        ),
        LoadPdfError::Decryption(_) => {
            Error::new(ErrorCode::EInvalidDocument, "PDF encryption is malformed")
        }
        LoadPdfError::Invalid => Error::new(ErrorCode::EInvalidDocument, "PDF could not be parsed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_fixtures::input;

    #[test]
    fn opens_and_renders_a_band() {
        let data = Bytes::from(input("vector_2x1in.pdf"));
        let backend = HayroBackend;
        let mut doc = backend.open(data, None).expect("open");
        assert_eq!(doc.page_count(), 1);
        let (w, h) = doc.page_size_pt(0).expect("test fixture");
        assert!((w - 144.0).abs() < 0.5 && (h - 72.0).abs() < 0.5, "{w}x{h}");
        let dpi = Dpi::square(300);
        let width = (144.0f32 * f32::from(dpi.x) / 72.0).round() as usize;
        let height = (72.0f32 * f32::from(dpi.y) / 72.0).round() as usize;
        let mut out = vec![255u8; width * height];
        doc.render_band(0, dpi, 0, height as u32, &mut out)
            .expect("test fixture");
        let black = out.iter().filter(|&&b| b < 128).count();
        assert!(black > 0, "band should contain ink");
    }

    #[test]
    fn bands_stitch_to_full_page() {
        let data = Bytes::from(input("vector_2x1in.pdf"));
        let backend = HayroBackend;
        let mut doc = backend.open(data, None).expect("test fixture");
        let dpi = Dpi::square(300);
        let (w, h) = doc.page_size_pt(0).expect("test fixture");
        let width = (f64::from(w) * f64::from(dpi.x) / 72.0).round() as usize;
        let height = (f64::from(h) * f64::from(dpi.y) / 72.0).round() as usize;
        let mut full = vec![255u8; width * height];
        doc.render_band(0, dpi, 0, height as u32, &mut full)
            .expect("test fixture");

        let mut stitched = vec![255u8; width * height];
        let mut y = 0u32;
        while y < height as u32 {
            let rows = 256u32.min(height as u32 - y);
            let mut buf = vec![255u8; width * rows as usize];
            doc.render_band(0, dpi, y, rows, &mut buf)
                .expect("test fixture");
            let start = y as usize * width;
            stitched[start..start + buf.len()].copy_from_slice(&buf);
            y += rows;
        }
        assert_eq!(full, stitched, "banded render must equal full-page render");
    }

    #[test]
    fn wrong_password_fails_eauth() {
        let data = Bytes::from(
            std::fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/encrypted_user_pw.pdf"
            ))
            .expect("test fixture"),
        );
        let backend = HayroBackend;
        let err = match backend.open(data.clone(), None) {
            Ok(_) => panic!("encrypted PDF must require a password"),
            Err(e) => e,
        };
        assert_eq!(err.code, ErrorCode::EAuth);
        let ok = backend.open(data, Some("reyin")).expect("correct password");
        assert_eq!(ok.page_count(), 1);
    }

    /// Build a minimal PDF whose page ExtGState sets non-opaque alpha.
    #[cfg(feature = "worker")]
    fn pdf_with_transparency() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::new();
        offsets.push(out.len());
        out.extend_from_slice(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        offsets.push(out.len());
        out.extend_from_slice(b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n");
        offsets.push(out.len());
        out.extend_from_slice(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /ExtGState << /GS1 5 0 R >> >> /Contents 4 0 R >> endobj\n");
        let stream = b"q /GS1 gs 0 0 100 100 re f Q\n";
        offsets.push(out.len());
        out.extend_from_slice(
            format!("4 0 obj << /Length {} >> stream\n", stream.len()).as_bytes(),
        );
        out.extend_from_slice(stream);
        out.extend_from_slice(b"endstream endobj\n");
        offsets.push(out.len());
        out.extend_from_slice(b"5 0 obj << /Type /ExtGState /ca 0.5 >> endobj\n");
        let xref = out.len();
        out.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer << /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        out
    }

    #[cfg(feature = "worker")]
    #[test]
    fn detects_transparency_for_fallback() {
        let doc = HayroDocument::open(Bytes::from(pdf_with_transparency()), None).expect("open");
        assert!(doc.needs_pdfium_fallback());
    }

    #[cfg(feature = "worker")]
    #[test]
    fn plain_page_does_not_need_fallback() {
        let doc = HayroDocument::open(Bytes::from(input("vector_2x1in.pdf")), None).expect("open");
        assert!(!doc.needs_pdfium_fallback());
    }
}
