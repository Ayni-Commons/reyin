//! Apple system backend (feature `system-apple`, macOS and iOS).
//!
//! Renders through the CoreGraphics PDF API (`CGPDFDocument`), the engine
//! PDFKit itself wraps. The C API gives exact CTM control, which is what
//! banding needs, and one code path serves both macOS and iOS. Apple
//! deprecated `CGPDFDocument` in macOS 15.4 / iOS 18.4 in favour of PDFKit,
//! but it remains fully functional and is still the only API with precise
//! transform control.
//!
//! Limitations versus the PDFium backend (documented in the crate spec):
//! annotations are not rendered (`CGPDFPage` draws page content only), and
//! XFA forms are unsupported.

use std::ffi::{c_int, c_void};

use bytes::Bytes;
use reyin_model::units::Dpi;
use reyin_model::{Error, ErrorCode};

use crate::{PdfBackend, PdfDocument};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: *const c_void,
        size: usize,
        release_data: *const c_void,
    ) -> CGDataProviderRef;
    fn CGDataProviderRelease(provider: CGDataProviderRef);
    fn CGPDFDocumentCreateWithProvider(provider: CGDataProviderRef) -> CGPDFDocumentRef;
    fn CGPDFDocumentGetNumberOfPages(document: CGPDFDocumentRef) -> usize;
    fn CGPDFDocumentGetPage(document: CGPDFDocumentRef, page_number: usize) -> CGPDFPageRef;
    fn CGPDFDocumentRelease(document: CGPDFDocumentRef);
    fn CGPDFDocumentIsEncrypted(document: CGPDFDocumentRef) -> bool;
    fn CGPDFDocumentIsUnlocked(document: CGPDFDocumentRef) -> bool;
    fn CGPDFDocumentUnlockWithPassword(document: CGPDFDocumentRef, password: *const u8) -> bool;
    fn CGPDFPageGetBoxRect(page: CGPDFPageRef, r#box: CGPDFBox) -> CGRect;
    fn CGPDFPageGetRotationAngle(page: CGPDFPageRef) -> c_int;
    fn CGPDFPageGetDrawingTransform(
        page: CGPDFPageRef,
        r#box: CGPDFBox,
        media_rect: CGRect,
        rotate: c_int,
        preserve_aspect_ratio: bool,
    ) -> CGAffineTransform;
    fn CGColorSpaceCreateDeviceGray() -> CGColorSpaceRef;
    fn CGColorSpaceRelease(space: CGColorSpaceRef);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CGColorSpaceRef,
        bitmap_info: u32,
    ) -> CGContextRef;
    fn CGContextRelease(context: CGContextRef);
    fn CGContextSetGrayFillColor(context: CGContextRef, gray: f64, alpha: f64);
    fn CGContextFillRect(context: CGContextRef, rect: CGRect);
    fn CGContextSaveGState(context: CGContextRef);
    fn CGContextRestoreGState(context: CGContextRef);
    fn CGContextClipToRect(context: CGContextRef, rect: CGRect);
    fn CGContextTranslateCTM(context: CGContextRef, tx: f64, ty: f64);
    fn CGContextConcatCTM(context: CGContextRef, transform: CGAffineTransform);
    fn CGContextDrawPDFPage(context: CGContextRef, page: CGPDFPageRef);
}

type CGDataProviderRef = *mut c_void;
type CGPDFDocumentRef = *mut c_void;
type CGPDFPageRef = *mut c_void;
type CGColorSpaceRef = *mut c_void;
type CGContextRef = *mut c_void;

/// `kCGPDFCropBox`: the visible page area (spec: CropBox defines the page).
const CG_PDF_CROP_BOX: CGPDFBox = 1;

#[allow(non_camel_case_types)]
type CGPDFBox = u32;

#[repr(C)]
#[derive(Copy, Clone)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

impl CGRect {
    fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self {
            origin: CGPoint { x, y },
            size: CGSize {
                width: w,
                height: h,
            },
        }
    }
}

/// `CGAffineTransform`, all components `CGFloat` (f64 on 64-bit Apple).
#[repr(C)]
#[derive(Copy, Clone)]
struct CGAffineTransform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

/// Apple system backend over CoreGraphics.
#[derive(Copy, Clone, Debug, Default)]
pub struct AppleBackend;

impl AppleBackend {
    /// Create the backend.
    pub fn new() -> Self {
        Self
    }
}

impl PdfBackend for AppleBackend {
    fn open(&self, data: Bytes, password: Option<&str>) -> Result<Box<dyn PdfDocument>, Error> {
        let data = data.to_vec();
        // SAFETY: `data` outlives the provider and document (kept in the
        // returned struct); no release callback is used, so CoreGraphics does
        // not touch the buffer after the provider is destroyed.
        let provider = unsafe {
            CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                data.as_ptr() as *const c_void,
                data.len(),
                std::ptr::null(),
            )
        };
        if provider.is_null() {
            return Err(Error::new(
                ErrorCode::EInternal,
                "CGDataProviderCreateWithData failed",
            ));
        }
        // SAFETY: `provider` is valid.
        let doc = unsafe { CGPDFDocumentCreateWithProvider(provider) };
        // The document retains the provider; drop our reference.
        // SAFETY: `provider` is valid and no longer used.
        unsafe { CGDataProviderRelease(provider) };
        if doc.is_null() {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "CoreGraphics could not parse the document",
            ));
        }
        // SAFETY: `doc` is valid.
        let encrypted = unsafe { CGPDFDocumentIsEncrypted(doc) };
        // SAFETY: `doc` is valid.
        let unlocked = unsafe { CGPDFDocumentIsUnlocked(doc) };
        if encrypted && !unlocked {
            let mut ok = false;
            if let Some(password) = password {
                let c_password = std::ffi::CString::new(password.as_bytes())
                    .map_err(|_| Error::new(ErrorCode::EAuth, "password contains NUL"))?;
                // SAFETY: `doc` is valid; `c_password` is NUL-terminated.
                ok = unsafe {
                    CGPDFDocumentUnlockWithPassword(doc, c_password.as_ptr() as *const u8)
                };
            }
            if !ok {
                // SAFETY: `doc` is valid.
                unsafe { CGPDFDocumentRelease(doc) };
                return Err(Error::new(
                    ErrorCode::EAuth,
                    "document is encrypted and the password was missing or wrong",
                ));
            }
        }
        // SAFETY: `doc` is valid.
        let page_count = unsafe { CGPDFDocumentGetNumberOfPages(doc) } as u32;
        Ok(Box::new(AppleDocument {
            doc,
            _data: data,
            page_count,
        }))
    }
}

struct AppleDocument {
    doc: CGPDFDocumentRef,
    /// Keeps the provider's buffer alive (no release callback was installed).
    _data: Vec<u8>,
    page_count: u32,
}

// SAFETY: the raw handles are only used on the thread owning the document;
// the handles move with the struct and every CoreGraphics object is touched
// only through `&mut` document methods.
unsafe impl Send for AppleDocument {}

impl AppleDocument {
    /// Get a page (1-based in CoreGraphics) without retaining it; the
    /// document keeps it alive.
    fn page(&self, index: u32) -> Result<CGPDFPageRef, Error> {
        if index >= self.page_count {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("page {index} of {}", self.page_count),
            ));
        }
        // SAFETY: `doc` is valid; index+1 is within 1..=page_count.
        let page = unsafe { CGPDFDocumentGetPage(self.doc, index as usize + 1) };
        if page.is_null() {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("page {index} could not be loaded"),
            ));
        }
        Ok(page)
    }

    /// Unrotated crop-box size in points.
    fn box_size_pt(&self, index: u32) -> Result<(f32, f32), Error> {
        let page = self.page(index)?;
        // SAFETY: `page` is valid.
        let rect = unsafe { CGPDFPageGetBoxRect(page, CG_PDF_CROP_BOX) };
        Ok((rect.size.width as f32, rect.size.height as f32))
    }
}

impl PdfDocument for AppleDocument {
    fn page_count(&self) -> u32 {
        self.page_count
    }

    fn page_size_pt(&self, index: u32) -> Result<(f32, f32), Error> {
        let (w, h) = self.box_size_pt(index)?;
        // The drawing transform applies `/Rotate`; the reported size must
        // match what rendering produces.
        let rotation = {
            let page = self.page(index)?;
            // SAFETY: `page` is valid.
            unsafe { CGPDFPageGetRotationAngle(page) }
        };
        if rotation == 90 || rotation == 270 {
            Ok((h, w))
        } else {
            Ok((w, h))
        }
    }

    fn render_band(
        &mut self,
        index: u32,
        dpi: Dpi,
        y0_px: u32,
        rows: u32,
        out: &mut [u8],
    ) -> Result<(), Error> {
        let (box_w_pt, box_h_pt) = self.box_size_pt(index)?;
        let rotation = {
            let page = self.page(index)?;
            // SAFETY: `page` is valid.
            unsafe { CGPDFPageGetRotationAngle(page) }
        };
        let (w_pt, h_pt) = if rotation == 90 || rotation == 270 {
            (box_h_pt, box_w_pt)
        } else {
            (box_w_pt, box_h_pt)
        };
        let width_px = pixels(w_pt, dpi.x);
        let height_px = pixels(h_pt, dpi.y);
        let need = width_px as usize * rows as usize;
        if rows == 0 || out.len() != need {
            return Err(Error::new(
                ErrorCode::EInternal,
                format!(
                    "render_band: got {} bytes, want {width_px}×{rows}",
                    out.len()
                ),
            ));
        }
        if y0_px >= height_px {
            out.fill(255);
            return Ok(());
        }
        let rows = rows.min(height_px - y0_px);
        let need = width_px as usize * rows as usize;

        let mut buf = vec![255u8; need];
        // SAFETY: creates a device-gray 8-bit context over `buf`
        // (stride = width, alpha none).
        let space = unsafe { CGColorSpaceCreateDeviceGray() };
        if space.is_null() {
            return Err(Error::new(ErrorCode::EInternal, "gray color space failed"));
        }
        // SAFETY: `buf` is width × rows bytes with matching stride; it
        // outlives the context.
        let ctx = unsafe {
            CGBitmapContextCreate(
                buf.as_mut_ptr() as *mut c_void,
                width_px as usize,
                rows as usize,
                8,
                width_px as usize,
                space,
                0, // kCGImageAlphaNone
            )
        };
        // SAFETY: `space` was created above and is no longer needed.
        unsafe { CGColorSpaceRelease(space) };
        if ctx.is_null() {
            return Err(Error::new(ErrorCode::EInternal, "bitmap context failed"));
        }
        let page = self.page(index)?;
        let band = render_band_cg(ctx, page, rotation, width_px, height_px, y0_px, rows);
        // SAFETY: `ctx` was created above and is not used afterwards.
        unsafe { CGContextRelease(ctx) };
        band?;
        out[..need].copy_from_slice(&buf[..need]);
        Ok(())
    }
}

/// Draw one band; separated so the context is released on every path.
///
/// CoreGraphics bitmap contexts use a y-up device space. The page-to-device
/// transform from `CGPDFPageGetDrawingTransform` maps the crop box onto the
/// full-page pixel rectangle (post-rotation); the band is the strip
/// `[y0, y0+rows)` measured from the top.
fn render_band_cg(
    ctx: CGContextRef,
    page: CGPDFPageRef,
    rotation: c_int,
    width_px: u32,
    height_px: u32,
    y0_px: u32,
    rows: u32,
) -> Result<(), Error> {
    // White background (the buffer is pre-filled too; this covers the CG
    // compositing path).
    // SAFETY: `ctx` is valid.
    unsafe {
        CGContextSetGrayFillColor(ctx, 1.0, 1.0);
        CGContextFillRect(ctx, CGRect::new(0.0, 0.0, width_px as f64, rows as f64));
    }
    // The whole page (post-rotation) in device pixels.
    let media = CGRect::new(0.0, 0.0, width_px as f64, height_px as f64);
    // SAFETY: `page` is valid; arguments per CG docs.
    let transform =
        unsafe { CGPDFPageGetDrawingTransform(page, CG_PDF_CROP_BOX, media, rotation, false) };
    // Strip from the page top, converted to y-up device coordinates.
    let strip_bottom = height_px as f64 - f64::from(y0_px + rows);
    // SAFETY: `ctx` is valid.
    unsafe { CGContextSaveGState(ctx) };
    // SAFETY: `ctx` is valid; the clip rect is in device space.
    unsafe {
        CGContextClipToRect(
            ctx,
            CGRect::new(0.0, strip_bottom, width_px as f64, rows as f64),
        );
    }
    // Shift the band to the bitmap origin.
    // SAFETY: `ctx` is valid.
    unsafe { CGContextTranslateCTM(ctx, 0.0, -strip_bottom) };
    // SAFETY: `ctx` is valid; the transform came from CG itself.
    unsafe { CGContextConcatCTM(ctx, transform) };
    // SAFETY: `ctx` and `page` are valid.
    unsafe { CGContextDrawPDFPage(ctx, page) };
    // SAFETY: balances the save.
    unsafe { CGContextRestoreGState(ctx) };
    Ok(())
}

/// `round(pt * dpi / 72)` as a pixel count, saturating.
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

impl Drop for AppleDocument {
    fn drop(&mut self) {
        // SAFETY: `doc` is a valid, unclosed document handle.
        unsafe { CGPDFDocumentRelease(self.doc) };
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::PdfBackend;

    #[test]
    fn renders_vector_fixture() {
        let backend = AppleBackend::new();
        let mut doc = backend
            .open(Bytes::from(reyin_fixtures::input("vector_2x1in.pdf")), None)
            .unwrap();
        assert_eq!(doc.page_count(), 1);
        let (w, h) = doc.page_size_pt(0).unwrap();
        assert!((w - 144.0).abs() < 0.5, "{w}");
        assert!((h - 72.0).abs() < 0.5, "{h}");
        let dpi = Dpi::square(203);
        let width = pixels(w, dpi.x) as usize;
        let height = pixels(h, dpi.y) as usize;
        let mut buf = vec![0u8; width * height];
        doc.render_band(0, dpi, 0, height as u32, &mut buf).unwrap();
        assert!(buf[0] > 200, "corner pixel {}", buf[0]);
        let dark = buf.iter().filter(|&&p| p < 100).count();
        assert!(
            dark > 100,
            "expected rendered content, found {dark} dark px"
        );
    }

    #[test]
    fn rejects_malformed_pdf() {
        let backend = AppleBackend::new();
        match backend.open(
            Bytes::from(reyin_fixtures::input("hostile/not_a_pdf.pdf")),
            None,
        ) {
            Ok(_) => panic!("malformed PDF must be rejected"),
            Err(e) => assert_eq!(e.code, ErrorCode::EInvalidDocument),
        }
    }
}
