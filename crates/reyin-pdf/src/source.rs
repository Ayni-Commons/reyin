//! The `source()` adapter: turn a [`PdfDocument`] into a fitted
//! [`GraySource`] at the printer's DPI.

use bytes::Bytes;
use reyin_formats::fit::{Fitter, Scaling};
use reyin_formats::source::{GrayBandInfo, GraySource, SourcePage};
use reyin_model::Error;
use reyin_model::ErrorCode;
use reyin_model::geometry::Rotation;
use reyin_model::media::MediaSize;
use reyin_model::raster::GrayBand;
use reyin_model::raster::PageSetup;
use reyin_model::units::Dpi;

use crate::backend::{CropMode, PdfBackend, PdfDocument, PdfOptions};
use crate::crop::{self, CropRect, MediaMatch, PREVIEW_DPI};

/// Hard cap on rendered page pixels (width × height at the target DPI) for one
/// page. Beyond this the job fails with `EDocumentTooLarge` rather than
/// allocating attacker-controlled buffers. 64 MP is far above any label job
/// (a 4×6 in label at 600 dpi is 13 MP) and keeps the scaled fit path under
/// roughly 130 MB of grey buffers.
pub const MAX_PAGE_PIXELS: u64 = 64_000_000;

/// Sanity cap for [`PdfOptions::max_pages`].
pub const MAX_PAGES_HARD_LIMIT: u32 = 10_000;

/// Band height in rows (spec: 256).
const BAND_ROWS: u32 = 256;

/// Open `data` with `backend` and adapt it to `target` as a [`GraySource`].
///
/// Every emitted page is exactly `target.width × target.length` dots at
/// `target.dpi`, fitted per the crate spec: pages matching the printable area
/// within 1 mm (either orientation) print 1:1; anything else uses the job's
/// scaling option.
pub fn source(
    backend: &dyn PdfBackend,
    data: Bytes,
    target: &PageSetup,
    opts: PdfOptions,
) -> Result<Box<dyn GraySource>, Error> {
    let doc = backend.open(data, opts.password.as_deref())?;
    source_from_document(doc, target, opts)
}

/// Adapt an already-opened document. Useful for tests and for backends that
/// must outlive a borrow of the backend (e.g. the worker client).
pub fn source_from_document(
    doc: Box<dyn PdfDocument>,
    target: &PageSetup,
    opts: PdfOptions,
) -> Result<Box<dyn GraySource>, Error> {
    let pages = doc.page_count();
    let max_pages = opts.effective_max_pages();
    if pages > max_pages {
        return Err(Error::new(
            ErrorCode::EDocumentTooLarge,
            format!("PDF has {pages} pages, limit is {max_pages}"),
        ));
    }
    Ok(Box::new(PdfSource {
        doc,
        target: target.clone(),
        page_count: pages,
        crop: opts.crop,
        next: 0,
        current: None,
    }))
}

struct PdfSource {
    doc: Box<dyn PdfDocument>,
    target: PageSetup,
    /// Pages in this document (already ≤ the requested limit).
    page_count: u32,
    crop: CropMode,
    next: u32,
    current: Option<PageState>,
}

/// Per-page render plan, computed once when the page is entered.
struct PagePlan {
    /// 0-based document page index.
    index: u32,
    /// Page pixel size at the target DPI after cropping.
    width_px: u32,
    height_px: u32,
    /// Pixel offsets of the crop region on the host page.
    x_off_px: u32,
    y_off_px: u32,
    /// Full host page pixel width at the target DPI (render_band contract).
    host_width_px: u32,
}

impl PagePlan {
    fn compute(
        doc: &mut dyn PdfDocument,
        index: u32,
        target: &PageSetup,
        crop_mode: CropMode,
    ) -> Result<Self, Error> {
        let (page_w_pt, page_h_pt) = doc.page_size_pt(index)?;
        if !page_w_pt.is_finite() || !page_h_pt.is_finite() || page_w_pt <= 0.0 || page_h_pt <= 0.0
        {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("page {index} has invalid size {page_w_pt}×{page_h_pt} pt"),
            ));
        }
        let dpi = target.dpi;
        let host_width_px = scale_pt(page_w_pt, dpi.x);
        let host_height_px = scale_pt(page_h_pt, dpi.y);

        let crop = match crop_mode {
            CropMode::None => None,
            CropMode::AutoLabel => detect_crop(doc, index, page_w_pt, page_h_pt, target)?,
        };

        let (rect_w_pt, rect_h_pt) = match &crop {
            Some(r) => (r.width(), r.height()),
            None => (page_w_pt, page_h_pt),
        };
        let width_px = scale_pt(rect_w_pt, dpi.x);
        let height_px = scale_pt(rect_h_pt, dpi.y);
        let pixels = u64::from(width_px) * u64::from(height_px);
        if pixels == 0 || pixels > MAX_PAGE_PIXELS {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                format!(
                    "page {index} renders to {width_px}×{height_px} px at {} dpi",
                    dpi.x
                ),
            ));
        }

        let (x_off_px, y_off_px) = match &crop {
            Some(r) => (
                scale_pt(r.x0, dpi.x).min(host_width_px.saturating_sub(width_px)),
                scale_pt(r.y0, dpi.y).min(host_height_px.saturating_sub(height_px)),
            ),
            None => (0, 0),
        };

        Ok(PagePlan {
            index,
            width_px,
            height_px,
            x_off_px,
            y_off_px,
            host_width_px,
        })
    }

    /// The fitting decision for this page: 1:1 when the (cropped) page
    /// matches the printable area within 1 mm, otherwise the job scaling.
    fn fit_scaling(&self, target: &PageSetup) -> (Scaling, Rotation) {
        let dpi = target.dpi;
        // The page is compared against the printable raster (the PageSetup
        // width/length at the target DPI), not the physical stock: a 4 in
        // label on 4.25 in stock is still a 1:1 print on a 4 in head.
        let printable = MediaSize {
            width: to_um(dots_to_um(u64::from(target.width.0), dpi.x)),
            length: Some(to_um(dots_to_um(u64::from(target.length.0), dpi.y))),
        };
        let w_um = dots_to_um(u64::from(self.width_px), dpi.x);
        let h_um = dots_to_um(u64::from(self.height_px), dpi.y);
        let scaling = match crop::matches_media(w_um, h_um, printable) {
            MediaMatch::Direct => (Scaling::None, Rotation::R0),
            MediaMatch::Rotated => (Scaling::None, Rotation::R90),
            MediaMatch::No => (resolved_scaling(target.options.scaling), Rotation::R0),
        };
        // A user-requested orientation stacks on top of the page-to-media
        // rotation.
        let total = (scaling.1.degrees() + target.options.orientation.degrees()) % 360;
        let rotation = Rotation::from_degrees(total).unwrap_or(Rotation::R0);
        (scaling.0, rotation)
    }
}

/// Render the 36 dpi preview and detect a label crop (feature-gated math in
/// `crop`; rendering itself needs the document).
fn detect_crop(
    doc: &mut dyn PdfDocument,
    index: u32,
    page_w_pt: f32,
    page_h_pt: f32,
    target: &PageSetup,
) -> Result<Option<CropRect>, Error> {
    let prev_dpi = Dpi::square(PREVIEW_DPI as u16);
    let prev_w = scale_pt(page_w_pt, prev_dpi.x);
    let prev_h = scale_pt(page_h_pt, prev_dpi.y);
    if prev_w == 0 || prev_h == 0 || u64::from(prev_w) * u64::from(prev_h) > MAX_PAGE_PIXELS {
        return Ok(None);
    }
    let mut buf = vec![255u8; prev_w as usize * prev_h as usize];
    doc.render_band(index, prev_dpi, 0, prev_h, &mut buf)?;
    let bbox = match crop::content_bbox(&buf, prev_w, prev_h, prev_w as usize) {
        Some(b) => b,
        None => return Ok(None),
    };
    let media = target.options.media_size;
    // For detection, compare against the printable width like `fit_scaling`
    // does: the label width is the head width; its length comes from content
    // (fixed-length media compares length against the stock).
    let dpi = target.dpi;
    let printable = MediaSize {
        width: to_um(dots_to_um(u64::from(target.width.0), dpi.x)),
        length: media.length.map(|l| to_um(i64::from(l.0))),
    };
    Ok(crop::detect_label_crop(
        page_w_pt,
        page_h_pt,
        (prev_w, prev_h),
        bbox,
        printable,
        0.05,
    ))
}

/// Clamp an i64 micrometre value into the `Um` range.
fn to_um(v: i64) -> reyin_model::units::Um {
    reyin_model::units::Um(v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
}

fn resolved_scaling(scaling: reyin_model::options::Scaling) -> Scaling {
    match scaling {
        reyin_model::options::Scaling::None => Scaling::None,
        reyin_model::options::Scaling::Fit => Scaling::Fit,
        reyin_model::options::Scaling::Fill => Scaling::Fill,
        reyin_model::options::Scaling::Auto => Scaling::Auto,
    }
}

/// `round(pt * dpi / 72)` as a pixel count, saturating.
fn scale_pt(pt: f32, dpi: u16) -> u32 {
    let px = (f64::from(pt) * f64::from(dpi) / 72.0).round();
    if px <= 0.0 {
        0
    } else if px >= u64::from(u32::MAX) as f64 {
        u32::MAX
    } else {
        px as u32
    }
}

/// Device dots to micrometres, rounding.
fn dots_to_um(dots: u64, dpi: u16) -> i64 {
    ((dots * 25_400 + u64::from(dpi) / 2) / u64::from(dpi).max(1)) as i64
}

/// Per-page streaming state of the [`GraySource`] impl.
struct PageState {
    plan: PagePlan,
    scaling: Scaling,
    rotation: Rotation,
    /// Rows already served from `canvas`.
    served: u32,
    /// Fitted output, produced lazily on the first band request.
    canvas: Option<Vec<u8>>,
    scratch: Vec<u8>,
}

impl GraySource for PdfSource {
    fn next_page(&mut self) -> Result<Option<SourcePage>, Error> {
        if self.next >= self.page_count {
            self.current = None;
            return Ok(None);
        }
        let index = self.next;
        self.next += 1;
        let plan = PagePlan::compute(&mut *self.doc, index, &self.target, self.crop)?;
        let (scaling, rotation) = plan.fit_scaling(&self.target);
        self.current = Some(PageState {
            plan,
            scaling,
            rotation,
            served: 0,
            canvas: None,
            scratch: Vec::new(),
        });
        Ok(Some(SourcePage {
            width_px: self.target.width.0,
            height_px: self.target.length.0,
            dpi: Some(self.target.dpi),
            index: index + 1,
        }))
    }

    fn next_band(
        &mut self,
        max_rows: u32,
        buf: &mut Vec<u8>,
    ) -> Result<Option<GrayBandInfo>, Error> {
        let out_w = self.target.width.0 as usize;
        let out_h = self.target.length.0;
        if self.current.is_none() {
            return Ok(None);
        }
        if self.current.as_ref().expect("checked").canvas.is_none() {
            let doc: &mut dyn PdfDocument = &mut *self.doc;
            let target = &self.target;
            let state = self.current.as_mut().expect("checked");
            fit_current_page(doc, target, state)?;
        }
        let state = self.current.as_mut().expect("checked");
        let canvas = state.canvas.as_ref().expect("checked");
        if state.served >= out_h {
            return Ok(None);
        }
        let rows = max_rows.max(1).min(out_h - state.served).min(BAND_ROWS);
        let y = state.served;
        buf.clear();
        buf.extend_from_slice(&canvas[y as usize * out_w..(y + rows) as usize * out_w]);
        state.served += rows;
        Ok(Some(GrayBandInfo {
            y,
            rows,
            width: self.target.width.0,
            stride: out_w,
        }))
    }
}

/// Run the fitter over the current page, collecting the target-sized canvas
/// row-major (stride = width).
fn fit_current_page(
    doc: &mut dyn PdfDocument,
    target: &PageSetup,
    state: &mut PageState,
) -> Result<(), Error> {
    let out_w = target.width.0 as usize;
    let out_h = target.length.0 as usize;
    let mut reader = BandReader {
        doc,
        plan: &state.plan,
        dpi: target.dpi,
        y: 0,
        scratch: std::mem::take(&mut state.scratch),
    };
    let src_page = SourcePage {
        width_px: state.plan.width_px,
        height_px: state.plan.height_px,
        dpi: Some(target.dpi),
        index: state.plan.index + 1,
    };
    let mut fitter = Fitter::new(src_page, target, state.scaling, state.rotation);
    let mut canvas = vec![255u8; out_w * out_h];
    let mut sink = |band: GrayBand<'_>| {
        let start = band.y as usize * out_w;
        canvas[start..start + band.rows as usize * out_w]
            .copy_from_slice(&band.data[..band.rows as usize * out_w]);
        Ok(())
    };
    fitter.process(&mut reader, &mut sink)?;
    state.scratch = reader.scratch;
    state.canvas = Some(canvas);
    Ok(())
}

/// Adapts `PdfDocument::render_band` to the [`GraySource`] interface for one
/// page, honouring the crop region.
struct BandReader<'a> {
    doc: &'a mut dyn PdfDocument,
    plan: &'a PagePlan,
    dpi: Dpi,
    y: u32,
    scratch: Vec<u8>,
}

impl GraySource for BandReader<'_> {
    fn next_page(&mut self) -> Result<Option<SourcePage>, Error> {
        Ok(None)
    }

    fn next_band(
        &mut self,
        max_rows: u32,
        buf: &mut Vec<u8>,
    ) -> Result<Option<GrayBandInfo>, Error> {
        let plan = self.plan;
        if self.y >= plan.height_px {
            return Ok(None);
        }
        let rows = max_rows.max(1).min(plan.height_px - self.y).min(BAND_ROWS);
        // render_band contract: exactly host_width × rows bytes.
        self.scratch.clear();
        self.scratch
            .resize(plan.host_width_px as usize * rows as usize, 255);
        let page_y0 = plan.y_off_px + self.y;
        self.doc
            .render_band(plan.index, self.dpi, page_y0, rows, &mut self.scratch)?;
        // Copy the crop column window into the output buffer.
        buf.clear();
        buf.resize(plan.width_px as usize * rows as usize, 255);
        for r in 0..rows as usize {
            let src = &self.scratch
                [r * plan.host_width_px as usize..(r + 1) * plan.host_width_px as usize];
            let window = src
                .get(plan.x_off_px as usize..(plan.x_off_px + plan.width_px) as usize)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::EInternal,
                        format!(
                            "crop window {}..{} outside rendered row width {}",
                            plan.x_off_px,
                            plan.x_off_px + plan.width_px,
                            plan.host_width_px
                        ),
                    )
                })?;
            buf[r * plan.width_px as usize..(r + 1) * plan.width_px as usize]
                .copy_from_slice(window);
        }
        let y = self.y;
        self.y += rows;
        Ok(Some(GrayBandInfo {
            y,
            rows,
            width: plan.width_px,
            stride: plan.width_px as usize,
        }))
    }
}
