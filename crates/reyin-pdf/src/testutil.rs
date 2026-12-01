//! A deterministic fake backend for tests (not part of the public API).
//!
//! Documents are rectangles with an optional black content rectangle, both in
//! points with a top-left origin. Rendering classifies each pixel by the
//! centre of its sample cell, so expectations can be computed analytically in
//! tests.

#![allow(clippy::unwrap_used)]

use bytes::Bytes;
use reyin_model::units::Dpi;
use reyin_model::{Error, ErrorCode};

use crate::{PdfBackend, PdfDocument};

/// One fake page: `width_pt` × `height_pt`, with black content in `content`
/// (top-left origin, in points). `content: None` renders an all-white page.
#[derive(Clone, Debug, PartialEq)]
pub struct FakePage {
    /// Page width in points.
    pub width_pt: f32,
    /// Page height in points.
    pub height_pt: f32,
    /// Black content rectangle `(x0, y0, x1, y1)` in points, top-left origin.
    pub content: Option<(f32, f32, f32, f32)>,
}

impl FakePage {
    /// An all-white page.
    pub fn blank(width_pt: f32, height_pt: f32) -> Self {
        Self {
            width_pt,
            height_pt,
            content: None,
        }
    }

    /// A fully black page.
    pub fn solid(width_pt: f32, height_pt: f32) -> Self {
        Self {
            width_pt,
            height_pt,
            content: Some((0.0, 0.0, width_pt, height_pt)),
        }
    }

    /// A Letter page (612×792 pt) with black content covering the whole page.
    pub fn letter_with(content: (f32, f32, f32, f32)) -> Self {
        Self {
            width_pt: 612.0,
            height_pt: 792.0,
            content: Some(content),
        }
    }
}

/// [`PdfBackend`] serving [`FakePage`]s; ignores the PDF bytes entirely.
#[derive(Clone, Debug, Default)]
pub struct FakeBackend {
    /// Pages of every opened document.
    pub pages: Vec<FakePage>,
}

impl FakeBackend {
    /// A one-page 2×1 in solid black document.
    pub fn simple() -> Self {
        Self {
            pages: vec![FakePage::solid(144.0, 72.0)],
        }
    }
}

impl PdfBackend for FakeBackend {
    fn open(&self, _data: Bytes, _password: Option<&str>) -> Result<Box<dyn PdfDocument>, Error> {
        Ok(Box::new(FakeDoc {
            pages: self.pages.clone(),
        }))
    }
}

struct FakeDoc {
    pages: Vec<FakePage>,
}

impl PdfDocument for FakeDoc {
    fn page_count(&self) -> u32 {
        self.pages.len() as u32
    }

    fn page_size_pt(&self, index: u32) -> Result<(f32, f32), Error> {
        self.pages
            .get(index as usize)
            .map(|p| (p.width_pt, p.height_pt))
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EInvalidDocument,
                    format!("page {index} of {}", self.pages.len()),
                )
            })
    }

    fn render_band(
        &mut self,
        index: u32,
        dpi: Dpi,
        y0_px: u32,
        rows: u32,
        out: &mut [u8],
    ) -> Result<(), Error> {
        let page = self.pages.get(index as usize).ok_or_else(|| {
            Error::new(
                ErrorCode::EInvalidDocument,
                format!("page {index} of {}", self.pages.len()),
            )
        })?;
        let width = (f64::from(page.width_pt) * f64::from(dpi.x) / 72.0).round() as u32;
        if out.len() != width as usize * rows as usize {
            return Err(Error::new(
                ErrorCode::EInternal,
                format!("render_band: got {} bytes, want {width}×{rows}", out.len()),
            ));
        }
        let sx = f64::from(dpi.x) / 72.0;
        let sy = f64::from(dpi.y) / 72.0;
        let content = page.content;
        for r in 0..rows as usize {
            let y_pt = (f64::from(y0_px) + r as f64 + 0.5) / sy;
            for x in 0..width as usize {
                let x_pt = (x as f64 + 0.5) / sx;
                let black = content.is_some_and(|(x0, y0, x1, y1)| {
                    x_pt >= f64::from(x0)
                        && x_pt < f64::from(x1)
                        && y_pt >= f64::from(y0)
                        && y_pt < f64::from(y1)
                });
                out[r * width as usize + x] = if black { 0 } else { 255 };
            }
        }
        Ok(())
    }
}
