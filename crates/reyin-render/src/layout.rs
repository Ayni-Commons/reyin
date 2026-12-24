//! Layout: validate a resolved document against a device and build the display list
//! that `rasterize` and `preview_png` replay.
//!
//! Geometry rules (spec "Rendering rules"):
//! * document geometry converts µm → dots once ([`Um::to_dots`]); element frames snap
//!   to whole dots by construction;
//! * group/element rotations are quarter turns composed in µm (exact integer math)
//!   around the group origin / element frame centre, then snapped;
//! * nothing is clamped to fit: geometry that cannot print fails layout with a typed
//!   error; geometry that prints but looks wrong produces a [`LayoutWarning`].

use std::collections::HashMap;

use reyin_model::geometry::{DotRect, Rect, Rotation};
use reyin_model::label::{
    BarcodeElement, CounterElement, DateElement, Element, ElementCommon, EllipseElement, Fill,
    GroupElement, ImageElement, ImageFit, LabelDocument, LengthMode, LineElement, QrElement,
    RawElement, RectElement, RepeatSpec, TableCell, TableElement, TextElement, TextFit, VAlign,
};
use reyin_model::raster::PageSetup;
use reyin_model::units::{Dots, Dpi, Um};
use time::OffsetDateTime;

use crate::assets::AssetSource;
use crate::barcode;
use crate::bitmap::Bitmap;
use crate::dates;
use crate::error::RenderError;
use crate::fonts::Fonts;
use crate::image;
use crate::qr;
use crate::scale::Gray;
use crate::target::DeviceTarget;
use crate::text::{TextMask, TextSpec, TextStyle};

/// A [`LabelDocument`] ready to render: no `{{…}}` left, `print_if` evaluated,
/// counters and dates concrete. Produced by `reyin-templates`; the alias keeps both
/// crates on one type.
pub type ResolvedLabel = LabelDocument;

/// Something printable-but-suspect found while laying out. Geometry that cannot be
/// printed at all is a hard [`RenderError`] instead.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum LayoutWarning {
    /// The element extends past the loaded media's safe area (`media.margins`).
    OutsideSafeArea {
        /// Element id.
        element: String,
    },
    /// Some text of the element is cut off, even when its frame is inside the
    /// label: it is drawn past the label edge, or dots of it are never drawn
    /// (outside the box of inverted text, before the start of a line that
    /// overflows there, or outside a table cell that clips). A text element set
    /// to clip is not reported for what its own box removes.
    TextCutOff {
        /// Element id.
        element: String,
    },
    /// The element extends past the print head.
    OutsideHead {
        /// Element id.
        element: String,
    },
    /// `Shrink` reduced the text below its requested size (minimum 4 pt).
    TextShrunk {
        /// Element id.
        element: String,
        /// The size actually used, in points.
        to_pt: f32,
    },
    /// One or more characters are not covered by the active font set: they print
    /// the font's notdef glyph (a tofu box, or blank in some fonts).
    MissingGlyph {
        /// Element id.
        element: String,
    },
    /// Rounding the module width to whole dots moved it by more than 10 %.
    BarcodeModuleRounded {
        /// Element id.
        element: String,
        /// The requested module width.
        from_um: Um,
        /// The whole-dot width used.
        to_dots: u32,
    },
    /// The QR symbol uses a weaker error correction than the element asked for, or
    /// level L: it may not scan, especially from a thermal printer.
    QrLowErrorCorrection {
        /// Element id.
        element: String,
        /// The level of the symbol.
        used: reyin_qr::Ecc,
        /// The level the element asked for.
        requested: reyin_qr::Ecc,
    },
    /// The QR modules are small (a dense code on a low-resolution printer): it may
    /// not scan reliably.
    QrDense {
        /// Element id.
        element: String,
        /// Module size in whole dots.
        module_dots: u32,
        /// Module size in micrometres.
        module_um: Um,
    },
    /// A barcode or QR quiet zone overlaps another element's frame.
    QuietZoneOverlap {
        /// The barcode/QR element id.
        element: String,
        /// The overlapped element id.
        other: String,
    },
}

/// One drawing primitive in cell coordinates (the unrotated label cell).
#[derive(Clone, Debug)]
pub(crate) enum Item {
    /// A prepared 1-bit mask (text, barcode, QR, image) OR-ed onto the page.
    Blit {
        /// Left edge, dots from the cell origin (may be negative → clipped).
        x: i64,
        /// Top edge, dots from the cell origin.
        y: i64,
        /// 1 = black.
        mask: Bitmap,
    },
    /// A vector shape rendered through `tiny-skia`.
    Shape(Shape),
}

/// A vector shape in cell coordinates. A rectangle or ellipse is stroked inside
/// its `w` x `h` frame; a line is stroked centred on its path.
#[derive(Clone, Debug)]
pub(crate) struct Shape {
    pub(crate) kind: ShapeKind,
    /// Geometry box (dots).
    pub(crate) x: i64,
    pub(crate) y: i64,
    pub(crate) w: u32,
    pub(crate) h: u32,
    /// Stroke width in dots (0 = no stroke).
    pub(crate) stroke: u32,
    pub(crate) fill: Fill,
    /// Corner radius (rect), dots.
    pub(crate) radius: u32,
}

#[derive(Copy, Clone, Debug)]
pub(crate) enum ShapeKind {
    Rect,
    Ellipse,
    /// Line from the shape origin to (`x2`, `y2`), relative dots.
    Line {
        x2: i64,
        y2: i64,
    },
}

/// One QR symbol to verify from the composed page raster.
#[derive(Clone, Debug)]
pub(crate) struct QrCheck {
    pub(crate) id: String,
    /// The payload bytes the symbol must decode to (shared across repeat cells, so
    /// virtual copies never clone the payload).
    pub(crate) data: std::sync::Arc<Vec<u8>>,
    /// Whether the payload needs ECI 26 when decoded.
    pub(crate) eci_utf8: bool,
    /// The symbol's ink box in unrotated page dots (quiet zone included).
    pub(crate) frame: DotRect,
}

/// A laid-out page, ready for [`Renderer::rasterize`](crate::Renderer::rasterize) or
/// [`Renderer::preview_png`](crate::Renderer::preview_png).
pub struct Layout {
    // (fields documented below)
    /// Final page setup (after auto-length measurement and rotation).
    pub page: PageSetup,
    /// Problems found while laying out (never fatal; fatal issues are errors).
    pub warnings: Vec<LayoutWarning>,
    /// Each rendered element's bounding box on the device grid (after snapping,
    /// group transforms, the element's own rotation and multi-up cell placement),
    /// for editor hit-testing. Date, counter and table content is drawn without
    /// rotation, so those boxes stay unrotated. The final document orientation
    /// and feed rotation applied to the raster are not included. Hidden and
    /// `print_if`-false elements have no box.
    pub element_boxes: Vec<(String, DotRect)>,
    /// Raw printer commands to emit verbatim (see `JobEncoder::raw`); never drawn.
    pub raw: Vec<RawElement>,
    /// QR symbols whose drawn region is decoded before the raster is released.
    pub(crate) qr_checks: Vec<QrCheck>,
    /// Display lists: one entry per record when data merging, or a single entry that
    /// `across` virtual cells repeat.
    pub(crate) cells: Vec<Vec<Item>>,
    /// Cell count (`repeat.across`, or the record count when merging).
    pub(crate) across: u8,
    /// Cell pitch in dots (cell width + column gap).
    pub(crate) cell_pitch: u32,
    /// Cell width/length in dots (unrotated).
    pub(crate) cell: (u32, u32),
    /// Total rotation applied at the end: document orientation + feed rotation.
    pub(crate) rotation: Rotation,
    /// Unrotated grid width in dots.
    pub(crate) grid_width: u32,
    /// Safe area in cell coordinates (dots), for preview guides.
    pub(crate) safe: DotRect,
}

impl std::fmt::Debug for Layout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Layout")
            .field("page", &self.page)
            .field("warnings", &self.warnings)
            .field("element_boxes", &self.element_boxes)
            .field("raw", &self.raw)
            .field("cells", &self.cells.len())
            .field(
                "items",
                &self.cells.iter().map(Vec::len).collect::<Vec<_>>(),
            )
            .field(
                "kinds",
                &self
                    .cells
                    .iter()
                    .flat_map(|c| c.iter())
                    .map(|i| match i {
                        Item::Blit { x, y, mask } => {
                            format!("blit@{x},{y} {}x{}", mask.width(), mask.height())
                        }
                        Item::Shape(sh) => format!("shape@{},{} {}x{}", sh.x, sh.y, sh.w, sh.h),
                    })
                    .collect::<Vec<_>>(),
            )
            .field("across", &self.across)
            .field("rotation", &self.rotation)
            .finish()
    }
}

/// Page-area backstop, matching `PrintOptions::resolve`'s `MAX_MEDIA_DOTS`: 100 M
/// dots = 12.5 MB of packed 1-bit raster.
pub(crate) const MAX_PAGE_DOTS: u128 = 100_000_000;
/// Display-list bitmap budget (masks are shared by `repeat` cells).
pub(crate) const MAX_DISPLAY_BYTES: usize = 256 * 1024 * 1024;
/// QR modules smaller than this (µm) draw a "may not scan" warning. A module of at least the 0.4 mm floor scans on phones, so nothing at or
/// above the floor warns (four dots at 203 dpi, 0.49 mm, is fine); the warning stays as a
/// safety net for a document that somehow holds a smaller module.
const QR_DENSE_BELOW_UM: i32 = reyin_model::label::QR_MIN_MODULE_UM;
/// How far drawn text may pass a label edge before it counts as cut off: rounding
/// to whole dots can move an edge by about one. The editor's printable-area check
/// allows element frames the same.
const EDGE_TOLERANCE_UM: i64 = 130;
/// Whether ink `dots` beyond where it is kept is more than rounding.
pub(crate) fn past_tolerance(dots: i64, per_inch: u16) -> bool {
    dots.saturating_mul(25_400) > EDGE_TOLERANCE_UM * i64::from(per_inch)
}
/// Table cell padding (µm).
const CELL_PAD_UM: i32 = 500;

/// Per-cell table mask byte cap. The display-list budget bounds the total; the
/// extra 8 KiB covers the two-row slack over the text-mask cap (the row height is
/// the measured content height plus two dots).
const MAX_CELL_MASK_BYTES: usize = 64 * 1024 * 1024 + 8 * 1024;

/// Layout one document (`repeat` duplicates it across cells) or a page of records
/// (`layout_merge`): `docs` holds one reference per cell, up to `across`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_document(
    fonts: &mut Fonts,
    cache: &mut ImageCache,
    docs: &[&ResolvedLabel],
    assets: &dyn AssetSource,
    device: &DeviceTarget,
    now: OffsetDateTime,
    repeat_single: bool,
) -> Result<Layout, RenderError> {
    let doc = docs[0];
    let problems = doc.validate();
    if !problems.is_empty() {
        return Err(RenderError::InvalidDocument(problems.join("; ")));
    }
    validate_device(device)?;

    let dpi = device.dpi;
    let media = &device.media;
    let cell_w_um = media.size.width;
    let cell_w = cell_w_um.to_dots(dpi.x).0;
    let repeat = doc.repeat.unwrap_or(RepeatSpec {
        across: 1,
        column_gap: Um(0),
    });
    if repeat.across == 0 {
        return Err(RenderError::InvalidDocument(
            "repeat.across must be >= 1".into(),
        ));
    }
    if docs.is_empty() || docs.len() > usize::from(repeat.across) {
        return Err(RenderError::InvalidDocument(format!(
            "layout_merge takes 1..={} records, got {}",
            repeat.across,
            docs.len()
        )));
    }
    // The head prints across the *page*, which is the label's width only when
    // the total rotation is 0 or 180. At 90 or 270 the label's length runs
    // across the head, and its width runs along the feed.
    let rotation = add_rotations(doc.orientation, device.feed_rotation);
    let head_across_x = matches!(rotation, Rotation::R0 | Rotation::R180);
    let gap = repeat.column_gap.to_dots(dpi.x).0;
    let full_grid = cell_w
        .checked_mul(u32::from(repeat.across))
        .and_then(|w| w.checked_add(gap.saturating_mul(u32::from(repeat.across.saturating_sub(1)))))
        .ok_or_else(|| RenderError::TooLarge("multi-up grid width overflows".into()))?;
    // A multi-up grid must fit the head. A single cell wider than the head prints
    // clipped (with OutsideHead warnings for the elements that stick out).
    if head_across_x && full_grid > device.head_width.0 && repeat.across > 1 {
        return Err(RenderError::InvalidDocument(format!(
            "multi-up grid is {full_grid} dots wide but the head prints {}",
            device.head_width.0
        )));
    }
    let grid_width = if head_across_x {
        full_grid.min(device.head_width.0)
    } else {
        full_grid
    };

    let margins = media.margins;
    let safe = DotRect {
        x: margins.left.to_dots(dpi.x).0,
        y: margins.top.to_dots(dpi.y).0,
        w: cell_w
            .saturating_sub(margins.left.to_dots(dpi.x).0)
            .saturating_sub(margins.right.to_dots(dpi.x).0),
        h: 0, // filled once the length is known
    };

    let mut warnings = Vec::new();
    let mut raw = Vec::new();
    let mut boxes: Vec<(String, DotRect)> = Vec::new();
    let mut bounds_um: Vec<(String, i64)> = Vec::new();
    let mut qr_checks: Vec<QrCheck> = Vec::new();
    let mut cells: Vec<Vec<Item>> = Vec::new();
    let mut budget = Budget::default();
    let mut lowest_um = 0i64; // bottom of the lowest visible element (µm, cell coords)
    let mut text_ink = Vec::new();

    let cell_docs: Vec<&ResolvedLabel> = if docs.len() == 1 {
        vec![doc]
    } else {
        docs.to_vec()
    };
    for (cell_idx, cell_doc) in cell_docs.iter().enumerate() {
        let mut ctx = CellCtx {
            fonts,
            cache,
            assets,
            device,
            now,
            warnings: &mut warnings,
            raw: &mut raw,
            items: Vec::new(),
            frames: Vec::new(),
            bounds_um: Vec::new(),
            qr_checks: Vec::new(),
            quiet_zones: Vec::new(),
            budget: &mut budget,
            head_across_x,
            safe_um: SafeArea {
                left: margins.left.0,
                top: margins.top.0,
                right: cell_w_um.0.saturating_sub(margins.right.0),
            },
            lowest_um: &mut lowest_um,
            text_ink: &mut text_ink,
        };
        let space = FrameSpace::default();
        walk(&mut ctx, &cell_doc.elements, &space)?;
        bounds_um.append(&mut ctx.bounds_um);
        // Quiet zones must not overlap any *other* element's frame.
        for (id, zone) in &ctx.quiet_zones {
            for (other_id, frame) in &ctx.frames {
                if other_id != id && rects_overlap(zone, frame) {
                    ctx.warnings.push(LayoutWarning::QuietZoneOverlap {
                        element: id.clone(),
                        other: other_id.clone(),
                    });
                }
            }
        }
        let cell_count = usize::from(repeat.across);
        let dx = cell_offset(cell_idx, cell_w, gap);
        for (id, frame) in &ctx.frames {
            boxes.push((
                id.clone(),
                DotRect {
                    x: (i64::from(frame.x) + dx).max(0) as u32,
                    y: i64::from(frame.y).max(0) as u32,
                    w: frame.w,
                    h: frame.h,
                },
            ));
            // For repeat, every extra cell shows the same boxes shifted right.
            if repeat_single && cell_docs.len() == 1 {
                for extra in 1..cell_count {
                    let dx = cell_offset(cell_idx + extra, cell_w, gap);
                    boxes.push((
                        id.clone(),
                        DotRect {
                            x: (i64::from(frame.x) + dx).max(0) as u32,
                            y: i64::from(frame.y).max(0) as u32,
                            w: frame.w,
                            h: frame.h,
                        },
                    ));
                }
            }
        }
        for (id, data, eci_utf8, frame) in &ctx.qr_checks {
            let push = |checks: &mut Vec<QrCheck>, dx: i64| {
                checks.push(QrCheck {
                    id: id.clone(),
                    data: std::sync::Arc::clone(data),
                    eci_utf8: *eci_utf8,
                    frame: DotRect {
                        x: (i64::from(frame.x) + dx).max(0) as u32,
                        y: i64::from(frame.y).max(0) as u32,
                        w: frame.w,
                        h: frame.h,
                    },
                });
            };
            push(&mut qr_checks, dx);
            if repeat_single && cell_docs.len() == 1 {
                for extra in 1..cell_count {
                    let dx = cell_offset(cell_idx + extra, cell_w, gap);
                    push(&mut qr_checks, dx);
                }
            }
        }
        cells.push(ctx.items);
    }

    if !repeat_single {
        cells.resize_with(usize::from(repeat.across), Vec::new);
    }

    // Page length: fixed or measured (auto length = lowest element + end margin).
    let length_um = match doc.length_mode {
        LengthMode::Fixed => match media.size.length {
            Some(l) => l,
            None => {
                return Err(RenderError::InvalidDocument(
                    "fixed length mode needs media with a length (continuous stock uses auto)"
                        .into(),
                ));
            }
        },
        LengthMode::Auto {
            end_margin,
            min,
            max,
        } => {
            if min.0 < 0 || max.0 <= 0 || min.0 > max.0 || end_margin.0 < 0 {
                return Err(RenderError::InvalidDocument(
                    "invalid auto-length bounds".into(),
                ));
            }
            let measured = lowest_um
                .checked_add(i64::from(end_margin.0))
                .ok_or_else(|| RenderError::TooLarge("auto length overflows".into()))?
                .clamp(i64::from(min.0), i64::from(max.0));
            let clamped = measured.clamp(0, i64::from(i32::MAX));
            match media.size.length {
                Some(l) => Um(clamped.min(i64::from(l.0)) as i32),
                None => Um(clamped as i32),
            }
        }
    };
    let length_dots = length_um.to_dots(dpi.y).0.max(1);
    let safe = DotRect {
        h: length_dots
            .saturating_sub(margins.top.to_dots(dpi.y).0)
            .saturating_sub(margins.bottom.to_dots(dpi.y).0),
        ..safe
    };
    // An element whose bottom is past the safe area warns once per element. On a
    // fixed length that means it is clipped; auto length grows the page, but an
    // end margin smaller than the media's bottom margin still leaves the element
    // inside the margin (only a max/media clamp actually clips). Compare in µm,
    // not dots: rounding each coordinate independently could warn a 1-dot edge.
    let safe_bottom_um = i64::from(length_um.0) - i64::from(margins.bottom.0);
    for (id, bottom) in bounds_um {
        if bottom > safe_bottom_um
            && !warnings.iter().any(|warning| {
                matches!(warning, LayoutWarning::OutsideSafeArea { element } if element == &id)
            })
        {
            warnings.push(LayoutWarning::OutsideSafeArea { element: id });
        }
    }

    let um = |dots: i64, per_inch: u16| {
        i64::from(Dots(u32::try_from(dots).unwrap_or(0)).to_um(per_inch).0)
    };
    for (element, (left, top, right, bottom)) in text_ink {
        let cut = um(-left, dpi.x) > EDGE_TOLERANCE_UM
            || um(-top, dpi.y) > EDGE_TOLERANCE_UM
            || um(right, dpi.x) > i64::from(cell_w_um.0) + EDGE_TOLERANCE_UM
            || um(bottom, dpi.y) > i64::from(length_um.0) + EDGE_TOLERANCE_UM;
        let warning = LayoutWarning::TextCutOff { element };
        if cut && !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }

    // Backstop: the composed page bitmap must fit.
    let area = u128::from(grid_width) * u128::from(length_dots);
    if area > MAX_PAGE_DOTS {
        return Err(RenderError::TooLarge(format!(
            "page is {grid_width}x{length_dots} dots ({area} dots, limit {MAX_PAGE_DOTS})"
        )));
    }

    // Rotated by a quarter turn, the label's length is what the head must
    // cover. Silently printing a cut-off label is worse than refusing it.
    if !head_across_x && length_dots > device.head_width.0 {
        return Err(RenderError::InvalidDocument(format!(
            "the rotated label is {length_dots} dots across the head but the head prints {}",
            device.head_width.0
        )));
    }
    let (page_w, page_l) = match rotation {
        Rotation::R90 | Rotation::R270 => (length_dots, grid_width),
        _ => (grid_width, length_dots),
    };

    Ok(Layout {
        page: PageSetup {
            index: 0,
            width: Dots(page_w),
            length: Dots(page_l),
            dpi,
            options: device.options.clone(),
            last: true,
        },
        warnings,
        element_boxes: boxes,
        raw,
        qr_checks,
        cells,
        across: repeat.across,
        cell_pitch: cell_w.saturating_add(gap),
        cell: (cell_w, length_dots),
        rotation,
        grid_width,
        safe,
    })
}

fn cell_offset(idx: usize, cell_w: u32, gap: u32) -> i64 {
    (idx as i64).saturating_mul(i64::from(cell_w).saturating_add(i64::from(gap)))
}

#[derive(Default)]
struct Budget {
    bytes: usize,
}

impl Budget {
    fn add(&mut self, bytes: usize) -> Result<(), RenderError> {
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .ok_or_else(|| RenderError::TooLarge("display list size overflows".into()))?;
        if self.bytes > MAX_DISPLAY_BYTES {
            return Err(RenderError::TooLarge(format!(
                "display list bitmaps exceed {} bytes",
                MAX_DISPLAY_BYTES
            )));
        }
        Ok(())
    }
}

struct SafeArea {
    left: i32,
    top: i32,
    right: i32,
}

pub(crate) struct CellCtx<'a> {
    pub(crate) fonts: &'a mut Fonts,
    pub(crate) cache: &'a mut ImageCache,
    pub(crate) assets: &'a dyn AssetSource,
    pub(crate) device: &'a DeviceTarget,
    pub(crate) now: OffsetDateTime,
    pub(crate) warnings: &'a mut Vec<LayoutWarning>,
    pub(crate) raw: &'a mut Vec<RawElement>,
    pub(crate) items: Vec<Item>,
    /// Visible element frames (cell dots) for overlap checks and hit-testing.
    frames: Vec<(String, DotRect)>,
    /// (id, bottom in µm) for the bottom-edge safe-area check, which must compare
    /// in document units to avoid independent dot-rounding false positives.
    bounds_um: Vec<(String, i64)>,
    /// (id, shared payload, ECI flag, ink box) for drawn-QR verification.
    qr_checks: Vec<(String, std::sync::Arc<Vec<u8>>, bool, DotRect)>,
    /// (id, footprint) of barcodes/QR for the quiet-zone overlap check.
    quiet_zones: Vec<(String, DotRect)>,
    budget: &'a mut Budget,
    safe_um: SafeArea,
    /// Whether the printhead spans the cell's width (total rotation 0 or 180)
    /// rather than its length.
    head_across_x: bool,
    lowest_um: &'a mut i64,
    /// (id, ink box) of text that may reach past the label, checked once the
    /// length is known.
    text_ink: &'a mut Vec<(String, InkBox)>,
}

/// Left, top, right and bottom of drawn dots, in cell coordinates.
type InkBox = (i64, i64, i64, i64);

/// The coordinate space of a group level: local point `p` maps to the parent as
/// (`ox`, `oy`) + `p` rotated `rot` clockwise around the pivot (`cx`, `cy`) — the
/// group's own centre (reading orientation, y down).
#[derive(Copy, Clone, Default)]
struct FrameSpace {
    ox: i64,
    oy: i64,
    rot: Rotation,
    cx: i64,
    cy: i64,
}

/// Compose two quarter turns.
pub(crate) fn add_rotations(a: Rotation, b: Rotation) -> Rotation {
    let deg = (a.degrees() + b.degrees()) % 360;
    match Rotation::from_degrees(deg) {
        Some(r) => r,
        None => Rotation::R0,
    }
}

/// Rotate point (`x`, `y`) clockwise around (`cx`, `cy`) (y down). Exact.
fn rotate_point(x: i64, y: i64, cx: i64, cy: i64, rot: Rotation) -> (i64, i64) {
    let (dx, dy) = (x - cx, y - cy);
    match rot {
        Rotation::R0 => (x, y),
        Rotation::R90 => (cx - dy, cy + dx),
        Rotation::R180 => (cx - dx, cy - dy),
        Rotation::R270 => (cx + dy, cy - dx),
    }
}

/// Map a local point through a frame space: rotate around the pivot, then offset.
fn transform_point(px: i64, py: i64, space: &FrameSpace) -> (i64, i64) {
    let (rx, ry) = rotate_point(px, py, space.cx, space.cy, space.rot);
    (space.ox + rx, space.oy + ry)
}

/// Map a local rect through a frame space; returns the parent-space bounding rect
/// (i64-safe, clamped into `Um` range).
fn transform_rect(r: Rect, space: &FrameSpace) -> Rect {
    if space.rot == Rotation::R0 {
        return Rect {
            x: Um(i32::try_from(space.ox + i64::from(r.x.0)).unwrap_or(i32::MAX)),
            y: Um(i32::try_from(space.oy + i64::from(r.y.0)).unwrap_or(i32::MAX)),
            w: r.w,
            h: r.h,
        };
    }
    let x0 = i64::from(r.x.0);
    let y0 = i64::from(r.y.0);
    let x1 = x0 + i64::from(r.w.0);
    let y1 = y0 + i64::from(r.h.0);
    let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
    let mut min_x = i64::MAX;
    let mut max_x = i64::MIN;
    let mut min_y = i64::MAX;
    let mut max_y = i64::MIN;
    for &(px, py) in &corners {
        let (tx, ty) = transform_point(px, py, space);
        min_x = min_x.min(tx);
        max_x = max_x.max(tx);
        min_y = min_y.min(ty);
        max_y = max_y.max(ty);
    }
    let clamp_i32 = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    Rect {
        x: Um(clamp_i32(min_x)),
        y: Um(clamp_i32(min_y)),
        w: Um((max_x - min_x).clamp(0, i64::from(i32::MAX)) as i32),
        h: Um((max_y - min_y).clamp(0, i64::from(i32::MAX)) as i32),
    }
}

/// Rotate a content box (dots) clockwise around the frame centre (dots).
/// Used to rotate prepared masks and shape geometry.
fn rotate_box(
    frame: (i64, i64, u32, u32),
    bx: i64,
    by: i64,
    bw: u32,
    bh: u32,
    rot: Rotation,
) -> (i64, i64, u32, u32) {
    if rot == Rotation::R0 {
        return (bx, by, bw, bh);
    }
    let (fx, fy, fw, fh) = frame;
    let cx = fx + i64::from(fw) / 2;
    let cy = fy + i64::from(fh) / 2;
    let x1 = bx + i64::from(bw);
    let y1 = by + i64::from(bh);
    let corners = [(bx, by), (x1, by), (x1, y1), (bx, y1)];
    let mut min_x = i64::MAX;
    let mut max_x = i64::MIN;
    let mut min_y = i64::MAX;
    let mut max_y = i64::MIN;
    for &(px, py) in &corners {
        let (rx, ry) = rotate_point(px, py, cx, cy, rot);
        min_x = min_x.min(rx);
        max_x = max_x.max(rx);
        min_y = min_y.min(ry);
        max_y = max_y.max(ry);
    }
    (
        min_x,
        min_y,
        (max_x - min_x).clamp(0, i64::from(u32::MAX)) as u32,
        (max_y - min_y).clamp(0, i64::from(u32::MAX)) as u32,
    )
}

fn rects_overlap(a: &DotRect, b: &DotRect) -> bool {
    let a_right = u64::from(a.x) + u64::from(a.w);
    let b_right = u64::from(b.x) + u64::from(b.w);
    let a_bottom = u64::from(a.y) + u64::from(a.h);
    let b_bottom = u64::from(b.y) + u64::from(b.h);
    u64::from(a.x) < b_right
        && u64::from(b.x) < a_right
        && u64::from(a.y) < b_bottom
        && u64::from(b.y) < a_bottom
}

fn validate_device(device: &DeviceTarget) -> Result<(), RenderError> {
    if device.dpi.x == 0 || device.dpi.y == 0 {
        return Err(RenderError::InvalidDocument(
            "device dpi must be positive in both axes".into(),
        ));
    }
    if device.head_width.0 == 0 {
        return Err(RenderError::InvalidDocument(
            "device head width must be positive".into(),
        ));
    }
    let problems = device.media.validate();
    if !problems.is_empty() {
        return Err(RenderError::InvalidDocument(format!(
            "media profile: {}",
            problems.join("; ")
        )));
    }
    Ok(())
}

fn walk(
    ctx: &mut CellCtx<'_>,
    elements: &[Element],
    space: &FrameSpace,
) -> Result<(), RenderError> {
    for el in elements {
        let common = el.common();
        if common.hidden || common.print_if.as_deref().is_some_and(|p| p != "true") {
            continue;
        }
        // Keep the transformed physical footprint separate from the local
        // sizing frame and its transformed pivot.
        let fx = i64::from(common.frame.x.0);
        let fy = i64::from(common.frame.y.0);
        let rel = Rect {
            x: checked_um(fx)?,
            y: checked_um(fy)?,
            w: common.frame.w,
            h: common.frame.h,
        };
        let abs = transform_rect(rel, space);
        let centre = transform_point(
            fx + i64::from(common.frame.w.0) / 2,
            fy + i64::from(common.frame.h.0) / 2,
            space,
        );
        // Intrinsic sizing stays local. Position its pivot in the accumulated
        // space; the renderer applies the effective content rotation once.
        let content = Rect {
            x: checked_um(centre.0 - i64::from(common.frame.w.0) / 2)?,
            y: checked_um(centre.1 - i64::from(common.frame.h.0) / 2)?,
            w: common.frame.w,
            h: common.frame.h,
        };
        // Effective content rotation: the group space's rotation plus the element's.
        let rotation = add_rotations(space.rot, common.rotation);
        walk_one(ctx, el, common, abs, content, centre, rotation)?;
    }
    Ok(())
}

/// i64 µm → `Um`, failing closed when the document's geometry exceeds the i32 range
/// (positions near ±2.1 m are far outside any printable area).
fn checked_um(v: i64) -> Result<Um, RenderError> {
    i32::try_from(v)
        .map(Um)
        .map_err(|_| RenderError::InvalidDocument("element position out of range".into()))
}

/// µm rect → device dots: positions keep their sign (clipped later), sizes snap
/// via `Um::to_dots`.
fn dots_frame(abs_um: Rect, dpi: Dpi) -> (i64, i64, u32, u32) {
    (
        div_round_um(abs_um.x.0, dpi.x),
        div_round_um(abs_um.y.0, dpi.y),
        abs_um.w.to_dots(dpi.x).0,
        abs_um.h.to_dots(dpi.y).0,
    )
}

/// Signed µm → dots (half away from zero), for positions where negatives matter.
fn div_round_um(um: i32, dpi: u16) -> i64 {
    let n = i64::from(um) * i64::from(dpi);
    if n >= 0 {
        (n + 12_700) / 25_400
    } else {
        -((-n + 12_700) / 25_400)
    }
}

/// Element physical bounds in micrometres after its own rotation: a quarter turn
/// swaps width and height around the same centre; other turns leave it alone.
fn rotate_rect_um(rect: Rect, rotation: Rotation) -> Rect {
    match rotation {
        Rotation::R0 | Rotation::R180 => rect,
        Rotation::R90 | Rotation::R270 => {
            let cx = i64::from(rect.x.0) + i64::from(rect.w.0) / 2;
            let cy = i64::from(rect.y.0) + i64::from(rect.h.0) / 2;
            Rect {
                x: clamp_um(cx - i64::from(rect.h.0) / 2),
                y: clamp_um(cy - i64::from(rect.w.0) / 2),
                w: rect.h,
                h: rect.w,
            }
        }
    }
}

/// Clamp an i64 micrometre value back into the model's i32 range.
fn clamp_um(value: i64) -> Um {
    Um(value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
}

fn record_frame(ctx: &mut CellCtx<'_>, id: &str, frame: (i64, i64, u32, u32)) {
    ctx.frames.push((
        id.to_string(),
        DotRect {
            x: frame.0.max(0) as u32,
            y: frame.1.max(0) as u32,
            w: frame.2,
            h: frame.3,
        },
    ));
}

/// Record `MissingGlyph` once per element for a shaped mask.
fn warn_missing_glyphs(ctx: &mut CellCtx<'_>, id: &str, mask: &TextMask) {
    if mask.missing_glyphs > 0
        && !ctx.warnings.iter().any(
            |warning| matches!(warning, LayoutWarning::MissingGlyph { element } if element == id),
        )
    {
        ctx.warnings.push(LayoutWarning::MissingGlyph {
            element: id.to_string(),
        });
    }
}

/// Record `TextCutOff` once per element.
fn warn_cut_off(ctx: &mut CellCtx<'_>, id: &str) {
    let warning = LayoutWarning::TextCutOff {
        element: id.to_string(),
    };
    if !ctx.warnings.contains(&warning) {
        ctx.warnings.push(warning);
    }
}

/// Extend an element's recorded physical bottom with painted ink, in dots. The
/// bottom-edge check compares these µm values with the safe bottom.
fn extend_bottom(ctx: &mut CellCtx<'_>, id: &str, bottom_dots: i64) {
    let bottom_um = i64::from(Dots(bottom_dots.max(0) as u32).to_um(ctx.device.dpi.y).0);
    if let Some((_, bottom)) = ctx.bounds_um.iter_mut().find(|(element, _)| element == id) {
        *bottom = (*bottom).max(bottom_um);
    }
}

fn push_item(ctx: &mut CellCtx<'_>, item: Item) -> Result<(), RenderError> {
    if let Item::Blit { mask, .. } = &item {
        ctx.budget.add(mask.data().len())?;
    }
    ctx.items.push(item);
    Ok(())
}

fn walk_one(
    ctx: &mut CellCtx<'_>,
    el: &Element,
    common: &ElementCommon,
    abs_um: Rect,
    content_um: Rect,
    centre: (i64, i64),
    rotation: Rotation,
) -> Result<(), RenderError> {
    let dpi = ctx.device.dpi;
    let id = &common.id;

    // Date, counter and table content is drawn without rotation (a documented
    // limitation), so their physical bounds are the unrotated content frame.
    let honors_rotation = !matches!(
        el,
        Element::Group(_)
            | Element::RawPassthrough(_)
            | Element::Date(_)
            | Element::Counter(_)
            | Element::Table(_)
    );
    let bounds = if honors_rotation {
        rotate_rect_um(abs_um, common.rotation)
    } else {
        content_um
    };
    let right = i64::from(bounds.x.0) + i64::from(bounds.w.0);
    let bottom = i64::from(bounds.y.0) + i64::from(bounds.h.0);
    if i64::from(bounds.x.0) < i64::from(ctx.safe_um.left)
        || right > i64::from(ctx.safe_um.right)
        || i64::from(bounds.y.0) < i64::from(ctx.safe_um.top)
    {
        ctx.warnings.push(LayoutWarning::OutsideSafeArea {
            element: id.clone(),
        });
    }
    let (head_um, extent) = if ctx.head_across_x {
        (Dots(ctx.device.head_width.0).to_um(dpi.x), right)
    } else {
        (Dots(ctx.device.head_width.0).to_um(dpi.y), bottom)
    };
    if extent > i64::from(head_um.0) {
        ctx.warnings.push(LayoutWarning::OutsideHead {
            element: id.clone(),
        });
    }

    if abs_um.w.0 <= 0 || abs_um.h.0 <= 0 {
        return Err(RenderError::InvalidDocument(format!(
            "{id}: frame dimensions must be positive"
        )));
    }
    let frame = dots_frame(content_um, dpi);
    if frame.2 == 0 || frame.3 == 0 {
        return Err(RenderError::InvalidDocument(format!(
            "{id}: frame rounds to zero dots"
        )));
    }
    // Reject pathological frames before any text/image/symbol allocation.
    if u128::from(frame.2) * u128::from(frame.3) > MAX_PAGE_DOTS
        || frame.2 > 32768
        || frame.3 > 32768
    {
        return Err(RenderError::TooLarge(format!(
            "{id}: frame exceeds raster limits"
        )));
    }
    *ctx.lowest_um = (*ctx.lowest_um).max(bottom);

    // The physical footprint for hit-testing and overlap metadata: rotate the
    // content frame by the same effective rotation (group space plus own
    // rotation) the renderer uses, so the box matches the blitted dots exactly.
    // Types whose renderer ignores rotation keep the unrotated frame.
    if !matches!(el, Element::Group(_) | Element::RawPassthrough(_)) {
        let footprint = if honors_rotation {
            rotate_box(frame, frame.0, frame.1, frame.2, frame.3, rotation)
        } else {
            frame
        };
        ctx.bounds_um
            .push((id.clone(), i64::from(bounds.y.0) + i64::from(bounds.h.0)));
        record_frame(ctx, id, footprint);
        if matches!(
            el,
            Element::Barcode(_) | Element::Qr(_) | Element::Matrix2d(_)
        ) {
            ctx.quiet_zones.push((
                id.clone(),
                DotRect {
                    x: footprint.0.max(0) as u32,
                    y: footprint.1.max(0) as u32,
                    w: footprint.2,
                    h: footprint.3,
                },
            ));
        }
    }
    match el {
        Element::Text(t) => text_element(ctx, t, frame, rotation),
        Element::Barcode(b) => barcode_element(ctx, b, frame, rotation),
        Element::Qr(q) => qr_element(ctx, q, frame, rotation),
        Element::Matrix2d(m) => matrix_element(ctx, m, frame, rotation),
        Element::Image(i) => image_element(ctx, i, frame, rotation),
        Element::Line(l) => line_element(ctx, l, content_um, frame, rotation),
        Element::Rect(r) => rect_element(ctx, r, frame, rotation),
        Element::Ellipse(e) => ellipse_element(ctx, e, frame, rotation),
        Element::Date(d) => date_element(ctx, d, frame),
        Element::Counter(c) => counter_element(ctx, c, frame),
        Element::Table(t) => table_element(ctx, t, frame),
        Element::Group(g) => group_element(ctx, g, centre, rotation),
        Element::RawPassthrough(r) => raw_element(ctx, r),
        // Element is non_exhaustive: a future variant this renderer does not know
        // must fail closed instead of printing something silently.
        _ => Err(RenderError::InvalidDocument(
            "unsupported element type".into(),
        )),
    }
}

fn text_element(
    ctx: &mut CellCtx<'_>,
    el: &TextElement,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
) -> Result<(), RenderError> {
    let (x, y, w, h) = frame;
    let style = TextStyle {
        family: el.font.as_deref(),
        size_pt: el.size_pt,
        weight: el.weight,
        italic: el.italic,
        align: el.align,
        line_spacing: el.line_spacing,
        dpi: ctx.device.dpi,
    };
    let spec = TextSpec {
        fit: el.fit,
        invert: el.invert,
        underline: el.underline,
        strikethrough: el.strikethrough,
    };
    // The single way to read the runs; it validates them, so a document that
    // skipped `validate()` still cannot reach the shaper with a bad range.
    let runs = el
        .effective_runs()
        .map_err(|e| RenderError::InvalidDocument(format!("{}: {e}", el.common.id)))?;
    let mask = ctx
        .fonts
        .shape_text(&el.text, &style, &runs, (w, h), spec)?;
    if mask.shrunk {
        ctx.warnings.push(LayoutWarning::TextShrunk {
            element: el.common.id.clone(),
            to_pt: mask.used_pt,
        });
    }
    warn_missing_glyphs(ctx, &el.common.id, &mask);
    // An inverted box is all there is to draw on. What `Clip` removes is what
    // the person asked for.
    let cut = if el.invert {
        mask.cut_anywhere
    } else {
        mask.cut_at_start
    };
    if cut && el.fit != TextFit::Clip {
        warn_cut_off(ctx, &el.common.id);
    }
    // Clip/invert masks are frame-sized; vertical alignment must not move the
    // frame window (it would leave the element frame when content is shorter).
    let frame_sized = el.invert || el.fit == TextFit::Clip;
    let off = if frame_sized {
        0
    } else {
        valign_offset(el.valign, h, mask.content_h)
    };
    extend_bottom(ctx, &el.common.id, y + off + i64::from(mask.mask.height()));
    // A slanted first letter can lean left of the text origin; the mask then
    // starts that many dots before the frame, so the origin stays on its edge.
    let x = x - i64::from(mask.left);
    blit_rotated(ctx, frame, rotation, x, y + off, mask.mask)?;
    record_text_ink(ctx, &el.common.id);
    Ok(())
}

/// Note where the dots of the text just pushed lie. The mask itself may be larger
/// than its ink, so the dots are measured.
fn record_text_ink(ctx: &mut CellCtx<'_>, id: &str) {
    let Some(Item::Blit { x, y, mask }) = ctx.items.last() else {
        return;
    };
    let mut ink: Option<InkBox> = None;
    for row in 0..mask.height() {
        for column in (0..mask.width()).filter(|&column| mask.dot(column, row)) {
            let (px, py) = (x + i64::from(column), y + i64::from(row));
            let (left, top, right, bottom) = ink.unwrap_or((px, py, px + 1, py + 1));
            ink = Some((
                left.min(px),
                top.min(py),
                right.max(px + 1),
                bottom.max(py + 1),
            ));
        }
    }
    if let Some(ink) = ink {
        ctx.text_ink.push((id.to_string(), ink));
    }
}

/// Blit a content-sized mask at (`bx`, `by`), rotated around the frame centre.
fn blit_rotated(
    ctx: &mut CellCtx<'_>,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
    bx: i64,
    by: i64,
    mask: Bitmap,
) -> Result<(), RenderError> {
    let (nx, ny, _, _) = rotate_box(frame, bx, by, mask.width(), mask.height(), rotation);
    let mask = mask.rotated(rotation);
    push_item(ctx, Item::Blit { x: nx, y: ny, mask })
}

fn valign_offset(valign: VAlign, frame_h: u32, content_h: u32) -> i64 {
    let frame_h = i64::from(frame_h);
    let content_h = i64::from(content_h);
    match valign {
        VAlign::Top => 0,
        VAlign::Middle => (frame_h - content_h) / 2,
        VAlign::Bottom => frame_h - content_h,
    }
}

/// Shape and blit a plain text run (shared by Date/Counter/table cells/barcode HR).
fn text_run(
    ctx: &mut CellCtx<'_>,
    id: &str,
    text: &str,
    style: &TextStyle<'_>,
    frame: (i64, i64, u32, u32),
    valign: VAlign,
) -> Result<(), RenderError> {
    let spec = TextSpec {
        fit: TextFit::Wrap,
        invert: false,
        underline: false,
        strikethrough: false,
    };
    let mask = ctx
        .fonts
        .shape_text(text, style, &[], (frame.2, frame.3), spec)?;
    warn_missing_glyphs(ctx, id, &mask);
    if mask.cut_at_start {
        warn_cut_off(ctx, id);
    }
    let off = valign_offset(valign, frame.3, mask.content_h);
    extend_bottom(ctx, id, frame.1 + off + i64::from(mask.mask.height()));
    push_item(
        ctx,
        Item::Blit {
            x: frame.0,
            y: frame.1 + off,
            mask: mask.mask,
        },
    )
    .map_err(|e| match e {
        RenderError::TooLarge(m) => RenderError::TooLarge(format!("{id}: {m}")),
        other => other,
    })?;
    record_text_ink(ctx, id);
    Ok(())
}

fn date_element(
    ctx: &mut CellCtx<'_>,
    el: &DateElement,
    frame: (i64, i64, u32, u32),
) -> Result<(), RenderError> {
    let zoned = dates::in_timezone(ctx.now, el.timezone.as_deref())?;
    let shifted = match &el.offset {
        Some(o) => dates::apply_offset(zoned, &dates::parse_offset(o)?)?,
        None => zoned,
    };
    let text = dates::format_tr35(shifted, &el.format)?;
    let style = TextStyle {
        family: el.style.font.as_deref(),
        size_pt: el.style.size_pt,
        weight: el.style.weight,
        italic: false,
        align: el.style.align,
        line_spacing: 1.0,
        dpi: ctx.device.dpi,
    };
    text_run(ctx, &el.common.id, &text, &style, frame, VAlign::Top)
}

fn counter_element(
    ctx: &mut CellCtx<'_>,
    el: &CounterElement,
    frame: (i64, i64, u32, u32),
) -> Result<(), RenderError> {
    // The renderer prints the start value; allocation across copies is core's job.
    let value = if el.pad > 0 {
        format!(
            "{}{}{:0width$}{}",
            el.prefix,
            if el.start < 0 { "-" } else { "" },
            el.start.unsigned_abs(),
            el.suffix,
            width = usize::from(el.pad)
        )
    } else {
        format!("{}{}{}", el.prefix, el.start, el.suffix)
    };
    let style = TextStyle {
        family: el.style.font.as_deref(),
        size_pt: el.style.size_pt,
        weight: el.style.weight,
        italic: false,
        align: el.style.align,
        line_spacing: 1.0,
        dpi: ctx.device.dpi,
    };
    text_run(ctx, &el.common.id, &value, &style, frame, VAlign::Top)
}

fn barcode_element(
    ctx: &mut CellCtx<'_>,
    el: &BarcodeElement,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
) -> Result<(), RenderError> {
    let symbol = barcode::encode_1d(el, ctx.device.dpi)?;
    let (_, rounded) = barcode::module_width(el.module_um, ctx.device.dpi);
    if rounded {
        ctx.warnings.push(LayoutWarning::BarcodeModuleRounded {
            element: el.common.id.clone(),
            from_um: el.module_um,
            to_dots: symbol.module_dots,
        });
    }
    let (x, y, w, h) = frame;
    if symbol.width_dots > w {
        return Err(RenderError::InvalidDocument(format!(
            "{}: barcode is {} dots wide, frame is {w}",
            el.common.id, symbol.width_dots
        )));
    }
    let (bars_h, hr_h) = hr_split(h, el.human_readable, &el.common.id)?;
    // Bars: horizontal pitch is the module width; the height is the bar height
    // (the human-readable line, if any, takes the rest of the frame).
    let bars = scale_mask_xy(&symbol.modules, symbol.module_dots, bars_h);
    let bar_y = match el.human_readable {
        reyin_model::label::HumanReadable::Above => y + i64::from(hr_h) + 1,
        _ => y,
    };
    blit_rotated(
        ctx,
        frame,
        rotation,
        x + i64::from((w - symbol.width_dots) / 2),
        bar_y,
        bars,
    )?;
    if let (Some(hr), true) = (&symbol.hr_text, hr_h > 0) {
        let hr_y = match el.human_readable {
            reyin_model::label::HumanReadable::Above => y,
            reyin_model::label::HumanReadable::Below => y + i64::from(bars_h + 1),
            reyin_model::label::HumanReadable::None => y,
        };
        let pt = hr_h as f32 * 72.0 / f32::from(ctx.device.dpi.y);
        let style = TextStyle {
            family: None,
            size_pt: pt.max(4.0),
            weight: 400,
            italic: false,
            align: reyin_model::label::HAlign::Center,
            line_spacing: 1.0,
            dpi: ctx.device.dpi,
        };
        // Above/below are barcode-local positions. Keep the shaped line clipped
        // to its band, then rotate it around the same frame pivot as the bars.
        let text = ctx.fonts.shape_text(
            hr,
            &style,
            &[],
            (w, hr_h),
            TextSpec {
                fit: TextFit::Clip,
                invert: false,
                underline: false,
                strikethrough: false,
            },
        )?;
        warn_missing_glyphs(ctx, &el.common.id, &text);
        extend_bottom(ctx, &el.common.id, hr_y + i64::from(text.mask.height()));
        blit_rotated(ctx, frame, rotation, x, hr_y, text.mask)?;
    }
    Ok(())
}

/// Split the frame height into bars + human-readable text; the text height is at
/// most a fifth of the frame (and at least 6 dots) with at least 1 dot of bars and
/// a 1-dot gap.
fn hr_split(
    frame_h: u32,
    hr: reyin_model::label::HumanReadable,
    id: &str,
) -> Result<(u32, u32), RenderError> {
    use reyin_model::label::HumanReadable;
    if hr == HumanReadable::None {
        return Ok((frame_h, 0));
    }
    let hr_h = frame_h.saturating_sub(2).min((frame_h / 5).max(6));
    let bars_h = frame_h.saturating_sub(hr_h + 1);
    if bars_h < 1 || hr_h < 4 {
        return Err(RenderError::InvalidDocument(format!(
            "{id}: frame too small for a barcode with human-readable text"
        )));
    }
    Ok((bars_h, hr_h))
}

/// Scale a 1-px-per-module symbol bitmap by integer factors (exact replication,
/// never resampling). 1D barcodes use `fy` for the bar height in dots; 2D
/// symbols use the same factor both ways.
fn scale_mask(modules: &Bitmap, factor: u32) -> Bitmap {
    scale_mask_xy(modules, factor, factor)
}

fn scale_mask_xy(modules: &Bitmap, fx: u32, fy: u32) -> Bitmap {
    if fx == 1 && fy == 1 {
        return modules.clone();
    }
    let mut out = Bitmap::blank(modules.width() * fx, modules.height() * fy);
    for y in 0..modules.height() {
        for x in 0..modules.width() {
            if modules.dot(x, y) {
                out.fill_rect(x * fx, y * fy, fx, fy);
            }
        }
    }
    out
}

fn qr_element(
    ctx: &mut CellCtx<'_>,
    el: &QrElement,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
) -> Result<(), RenderError> {
    let (x, y, w, h) = frame;
    // A logo reserves a centred square of at most 1/5 of the symbol side.
    let want_logo = el.logo.is_some();
    let fitted = qr::fit_qr(el, (w, h), ctx.device.dpi, if want_logo { 1 } else { 0 })?;
    if fitted.ecc == reyin_qr::Ecc::L || fitted.ecc < fitted.requested {
        ctx.warnings.push(LayoutWarning::QrLowErrorCorrection {
            element: el.common.id.clone(),
            used: fitted.ecc,
            requested: fitted.requested,
        });
    }
    let module_um = Dots(fitted.module_dots).to_um(ctx.device.dpi.x.min(ctx.device.dpi.y));
    if module_um.0 < QR_DENSE_BELOW_UM {
        ctx.warnings.push(LayoutWarning::QrDense {
            element: el.common.id.clone(),
            module_dots: fitted.module_dots,
            module_um,
        });
    }
    let mut symbol = scale_mask(&fitted.modules, fitted.module_dots);
    if want_logo {
        let side_modules = (u32::from(fitted.version) * 4 + 17) / 5;
        let side_dots = side_modules * fitted.module_dots;
        let logo = overlay_logo(ctx, el, side_dots)?;
        if let Some((logo, side_dots)) = logo {
            let start = (fitted.modules.width() - side_modules) / 2 * fitted.module_dots;
            for dy in 0..side_dots {
                for dx in 0..side_dots {
                    symbol.clear_dot(start + dx, start + dy);
                }
            }
            for dy in 0..logo.height() {
                for dx in 0..logo.width() {
                    if logo.dot(dx, dy) {
                        symbol.set_dot(start + dx, start + dy);
                    }
                }
            }
        }
    }
    let start_x = x + i64::from(w.saturating_sub(fitted.side_dots) / 2);
    let start_y = y + i64::from(h.saturating_sub(fitted.side_dots) / 2);
    // Record the symbol plus its 4-module quiet zone, not the whole element frame:
    // a tiny symbol in a huge frame must not turn verification into a memory/CPU
    // amplifier. The region is rotated around the frame centre like the content.
    let quiet = fitted.module_dots.saturating_mul(4);
    let region_side = fitted.side_dots.saturating_add(quiet.saturating_mul(2));
    let region_x = start_x - i64::from(quiet);
    let region_y = start_y - i64::from(quiet);
    let (bx, by, bw, bh) = rotate_box(
        frame,
        region_x,
        region_y,
        region_side,
        region_side,
        rotation,
    );
    ctx.qr_checks.push((
        el.common.id.clone(),
        std::sync::Arc::new(fitted.data.clone()),
        fitted.eci_utf8,
        DotRect {
            x: bx.max(0) as u32,
            y: by.max(0) as u32,
            w: bw,
            h: bh,
        },
    ));
    blit_rotated(ctx, frame, rotation, start_x, start_y, symbol)?;
    Ok(())
}

/// Decode and scale a QR logo to `side_modules` modules.
fn overlay_logo(
    ctx: &mut CellCtx<'_>,
    el: &QrElement,
    side_dots: u32,
) -> Result<Option<(Bitmap, u32)>, RenderError> {
    let Some(hash) = &el.logo else {
        return Ok(None);
    };
    let bytes = ctx.assets.asset(hash).ok_or_else(|| {
        RenderError::InvalidDocument(format!("{}: missing logo asset {hash}", el.common.id))
    })?;
    let image_el = ImageElement {
        common: el.common.clone(),
        source: hash.clone(),
        fit: ImageFit::Contain,
        dither: Some(reyin_model::options::Dither::Threshold { level: 128 }),
        threshold: Some(128),
    };
    // Vector logos render at the module side, not at their 96-dpi preview.
    let key = if image::looks_like_svg(bytes) {
        format!(
            "{hash}:{side_dots}x{side_dots}:{}",
            image_el.threshold.unwrap_or(128)
        )
    } else {
        hash.clone()
    };
    let gray = ctx.cache.get_or_decode(&key, || {
        image::decode(&image_el, bytes, Some((side_dots, side_dots)))
    })?;
    let mask = image::to_mask(&image_el, &gray, side_dots, side_dots)?;
    Ok(Some((mask, side_dots)))
}

fn matrix_element(
    ctx: &mut CellCtx<'_>,
    el: &reyin_model::label::Matrix2dElement,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
) -> Result<(), RenderError> {
    let symbol = barcode::encode_2d(el, ctx.device.dpi)?;
    let (_, rounded) = barcode::module_width(el.module_um, ctx.device.dpi);
    if rounded {
        ctx.warnings.push(LayoutWarning::BarcodeModuleRounded {
            element: el.common.id.clone(),
            from_um: el.module_um,
            to_dots: symbol.module_dots,
        });
    }
    let (x, y, w, h) = frame;
    if symbol.width_dots > w || symbol.height_dots > h {
        return Err(RenderError::InvalidDocument(format!(
            "{}: symbol is {}x{} dots, frame is {w}x{h}",
            el.common.id, symbol.width_dots, symbol.height_dots
        )));
    }
    let mask = scale_mask(&symbol.modules, symbol.module_dots);
    blit_rotated(
        ctx,
        frame,
        rotation,
        x + i64::from((w - symbol.width_dots) / 2),
        y + i64::from((h - symbol.height_dots) / 2),
        mask,
    )?;
    Ok(())
}

fn image_element(
    ctx: &mut CellCtx<'_>,
    el: &ImageElement,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
) -> Result<(), RenderError> {
    let bytes = ctx.assets.asset(&el.source).ok_or_else(|| {
        RenderError::InvalidDocument(format!(
            "{}: missing image asset {}",
            el.common.id, el.source
        ))
    })?;
    let (x, y, w, h) = frame;
    if w == 0 || h == 0 {
        return Ok(());
    }
    // An SVG is rasterized at the frame's dot size; raster assets keep their
    // native pixels and are scaled below.
    let key = if image::looks_like_svg(bytes) {
        format!("{}:{w}x{h}:{}", el.source, el.threshold.unwrap_or(128))
    } else {
        el.source.clone()
    };
    let gray = ctx
        .cache
        .get_or_decode(&key, || image::decode(el, bytes, Some((w, h))))?;
    let mask = image::to_mask(el, &gray, w, h)?;
    let dx = i64::from((w.saturating_sub(mask.width())) / 2);
    let dy = i64::from((h.saturating_sub(mask.height())) / 2);
    blit_rotated(ctx, frame, rotation, x + dx, y + dy, mask)
}

fn line_element(
    ctx: &mut CellCtx<'_>,
    el: &LineElement,
    abs_um: Rect,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
) -> Result<(), RenderError> {
    let (x, y, _, _) = frame;
    let x2 = div_round_um(abs_um.x.0.saturating_add(el.x2.0), ctx.device.dpi.x);
    let y2 = div_round_um(abs_um.y.0.saturating_add(el.y2.0), ctx.device.dpi.y);
    let thickness = el.thickness_um.to_dots(ctx.device.dpi.y).0.max(1);
    // A line's ink can reach past its declared frame at either endpoint.
    extend_bottom(ctx, &el.common.id, y.max(y2) + i64::from(thickness) / 2 + 1);
    let shape = Shape {
        kind: ShapeKind::Line {
            x2: x2 - x,
            y2: y2 - y,
        },
        x,
        y,
        w: (x2 - x).unsigned_abs().max(1) as u32,
        h: (y2 - y).unsigned_abs().max(1) as u32,
        stroke: thickness,
        fill: Fill::None,
        radius: 0,
    };
    push_shape(ctx, frame, rotation, shape)
}

fn rect_element(
    ctx: &mut CellCtx<'_>,
    el: &RectElement,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
) -> Result<(), RenderError> {
    let (x, y, w, h) = frame;
    let stroke = el.stroke_um.to_dots(ctx.device.dpi.y).0.max(1);
    let radius = el
        .corner_radius_um
        .to_dots(ctx.device.dpi.y)
        .0
        .min(w / 2)
        .min(h / 2);
    if el.fill == Fill::Hatch && w > 0 && h > 0 {
        let mask = hatch_mask(w, h, radius, false);
        blit_rotated(ctx, frame, rotation, x, y, mask)?;
    }
    push_shape(
        ctx,
        frame,
        rotation,
        Shape {
            kind: ShapeKind::Rect,
            x,
            y,
            w,
            h,
            stroke,
            fill: if el.fill == Fill::Hatch {
                Fill::None
            } else {
                el.fill
            },
            radius,
        },
    )
}

/// 45° hatch pattern as a 1-bit mask (tiny-skia 0.11 has no clip path, so hatching
/// is prepared analytically). One dot every five, clipped to the shape's rows.
fn hatch_mask(w: u32, h: u32, radius: u32, ellipse: bool) -> Bitmap {
    let mut mask = Bitmap::blank(w, h);
    for y in 0..h {
        let Some((x0, x1)) = row_extent(y, w, h, radius, ellipse) else {
            continue;
        };
        // Dots where (x + y) % 5 == 0, starting from the first dot in the row.
        let phase = (5 - ((x0 + y) % 5)) % 5;
        let mut x = x0 + phase;
        while x < x1 {
            mask.set_dot(x, y);
            x += 5;
        }
    }
    mask
}

/// Horizontal extent of a shape row for hatching.
fn row_extent(y: u32, w: u32, h: u32, radius: u32, ellipse: bool) -> Option<(u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    if ellipse {
        let cy = f64::from(h) / 2.0;
        let ry = f64::from(h) / 2.0;
        let rx = f64::from(w) / 2.0;
        let t = ((f64::from(y) + 0.5) - cy) / ry;
        if t.abs() >= 1.0 {
            return None;
        }
        let half = rx * (1.0 - t * t).sqrt();
        let cx = f64::from(w) / 2.0;
        return Some((
            (cx - half).round().max(0.0) as u32,
            (cx + half).round().min(f64::from(w)) as u32,
        ));
    }
    if radius == 0 {
        return Some((0, w));
    }
    let r = f64::from(radius);
    let yc = f64::from(y) + 0.5;
    let d = if yc < r {
        r - yc
    } else if yc > f64::from(h) - r {
        yc - (f64::from(h) - r)
    } else {
        return Some((0, w));
    };
    let inset = (r - (r * r - d * d).max(0.0).sqrt()).round() as u32;
    let x0 = inset.min(w / 2);
    Some((x0, w.saturating_sub(x0)))
}

fn ellipse_element(
    ctx: &mut CellCtx<'_>,
    el: &EllipseElement,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
) -> Result<(), RenderError> {
    let (x, y, w, h) = frame;
    let stroke = el.stroke_um.to_dots(ctx.device.dpi.y).0.max(1);
    if el.fill == Fill::Hatch && w > 0 && h > 0 {
        let mask = hatch_mask(w, h, 0, true);
        blit_rotated(ctx, frame, rotation, x, y, mask)?;
    }
    push_shape(
        ctx,
        frame,
        rotation,
        Shape {
            kind: ShapeKind::Ellipse,
            x,
            y,
            w,
            h,
            stroke,
            fill: if el.fill == Fill::Hatch {
                Fill::None
            } else {
                el.fill
            },
            radius: 0,
        },
    )
}

/// Rotate a shape's box (and line endpoints) around the frame centre.
fn push_shape(
    ctx: &mut CellCtx<'_>,
    frame: (i64, i64, u32, u32),
    rotation: Rotation,
    shape: Shape,
) -> Result<(), RenderError> {
    if rotation == Rotation::R0 {
        return push_item(ctx, Item::Shape(shape));
    }
    let (x, y, w, h) = rotate_box(frame, shape.x, shape.y, shape.w, shape.h, rotation);
    let kind = match shape.kind {
        ShapeKind::Line { x2, y2 } => {
            // Rotate the endpoint around the frame centre (dots).
            let (fx, fy, fw, fh) = frame;
            let cx = fx + i64::from(fw) / 2;
            let cy = fy + i64::from(fh) / 2;
            let (rx, ry) = rotate_point(shape.x + x2, shape.y + y2, cx, cy, rotation);
            ShapeKind::Line {
                x2: rx - x,
                y2: ry - y,
            }
        }
        other => other,
    };
    // Under 90/270 the box dimensions swap.
    let (w, h) = match rotation {
        Rotation::R90 | Rotation::R270 => (shape.h, shape.w),
        _ => (w, h),
    };
    push_item(
        ctx,
        Item::Shape(Shape {
            kind,
            x,
            y,
            w,
            h,
            stroke: shape.stroke,
            fill: shape.fill,
            radius: shape.radius,
        }),
    )
}

fn group_element(
    ctx: &mut CellCtx<'_>,
    el: &GroupElement,
    centre: (i64, i64),
    rotation: Rotation,
) -> Result<(), RenderError> {
    // Anchor the local pivot at its already transformed physical centre. Using
    // the transformed top-left instead would rotate the pivot offset twice in
    // nested groups.
    let space = FrameSpace {
        ox: centre.0 - i64::from(el.common.frame.w.0) / 2,
        oy: centre.1 - i64::from(el.common.frame.h.0) / 2,
        rot: rotation,
        cx: i64::from(el.common.frame.w.0) / 2,
        cy: i64::from(el.common.frame.h.0) / 2,
    };
    walk(ctx, &el.children, &space)
}

fn raw_element(ctx: &mut CellCtx<'_>, el: &RawElement) -> Result<(), RenderError> {
    if el.language != ctx.device.language {
        return Err(RenderError::UnsupportedFormat(format!(
            "{}: passthrough is {:?}, device speaks {:?}",
            el.common.id, el.language, ctx.device.language
        )));
    }
    ctx.raw.push(el.clone());
    Ok(())
}

fn table_element(
    ctx: &mut CellCtx<'_>,
    el: &TableElement,
    frame: (i64, i64, u32, u32),
) -> Result<(), RenderError> {
    if el.columns.is_empty() || el.rows.is_empty() {
        return Ok(());
    }
    let dpi = ctx.device.dpi;
    let (x, y, w, _h) = frame;
    // Column widths in dots, normalised to the frame width.
    let mut col_dots: Vec<u32> = el
        .columns
        .iter()
        .map(|c| c.to_dots(dpi.x).0.max(1))
        .collect();
    let sum: u64 = col_dots.iter().map(|&c| u64::from(c)).sum();
    if sum > 0 {
        let scale = f64::from(w) / sum as f64;
        for c in &mut col_dots {
            *c = ((*c as f64 * scale).round() as u64).clamp(1, u64::from(u32::MAX)) as u32;
        }
    }
    let pad = i64::from(CELL_PAD_UM) * i64::from(dpi.x) / 25_400;

    let mut cy = y;
    // The smallest size a cell of this table had to shrink to.
    let mut shrunk_to: Option<f32> = None;
    let last_row = el.rows.len().saturating_sub(1);
    for (row_index, row) in el.rows.iter().enumerate() {
        let mut row_h = 1u32;
        // The measured masks stay here only until the row height is known; the
        // display-list budget charges the composed masks, so the transient peak is
        // one measured mask per cell (bounded by the text-mask cap).
        let mut shaped: Vec<Option<TextMask>> = Vec::new();
        for (i, cell) in row.iter().enumerate() {
            let cw = col_dots.get(i).copied().unwrap_or(0);
            let content_w = cw.saturating_sub((pad * 2) as u32);
            let mask = shape_cell(ctx, cell, content_w)?;
            // A column narrower than its padding draws none of its text.
            if content_w == 0 && !cell.text.trim().is_empty() {
                warn_cut_off(ctx, &el.common.id);
            }
            if let Some(m) = &mask {
                warn_missing_glyphs(ctx, &el.common.id, m);
                // What a cell's own edges remove is found when it is composed. A tall
                // accent lost above the line is not reported: a cell has no line
                // spacing, so the person could do nothing about it.
                if (cell.invert && m.cut_at_side) || m.cut_at_start {
                    warn_cut_off(ctx, &el.common.id);
                }
                if m.shrunk {
                    shrunk_to = Some(shrunk_to.map_or(m.used_pt, |pt| pt.min(m.used_pt)));
                }
                row_h = row_h.max(m.content_h.saturating_add(2));
            }
            // An inverted cell is a black box even without text: give it one line
            // of text height so the box is visible.
            if cell.invert {
                row_h = row_h.max(table_cell_line_height(&cell.style, dpi.y));
            }
            shaped.push(mask);
        }
        let mut cx = x;
        for (i, entry) in shaped.into_iter().enumerate() {
            let cw = col_dots.get(i).copied().unwrap_or(0);
            let content_w = cw.saturating_sub((pad * 2) as u32);
            if let Some(cell) = row.get(i) {
                // Inverted cells are composed against the row height, so their
                // mask can never be frame-sized with an unbounded height. The
                // black box covers the whole cell (padding included); clipped
                // text keeps only the glyphs inside the content area.
                if cell.invert {
                    let (mask, lost) = cell_mask(
                        entry.as_ref(),
                        cw.max(1),
                        row_h,
                        cell.valign,
                        true,
                        pad.clamp(0, i64::from(u32::MAX)) as u32,
                        dpi,
                    )?;
                    if lost {
                        warn_cut_off(ctx, &el.common.id);
                    }
                    push_item(ctx, Item::Blit { x: cx, y: cy, mask })?;
                    // An empty black cell holds no text to report.
                    if entry.is_some() {
                        record_text_ink(ctx, &el.common.id);
                    }
                } else if let Some(measured) = entry {
                    if cell.fit == TextFit::Clip {
                        let (mask, lost) = cell_mask(
                            Some(&measured),
                            content_w.max(1),
                            row_h,
                            cell.valign,
                            false,
                            0,
                            dpi,
                        )?;
                        if lost {
                            warn_cut_off(ctx, &el.common.id);
                        }
                        push_item(
                            ctx,
                            Item::Blit {
                                x: cx + pad,
                                y: cy,
                                mask,
                            },
                        )?;
                    } else {
                        let off = valign_offset(cell.valign, row_h, measured.content_h);
                        push_item(
                            ctx,
                            Item::Blit {
                                x: cx + pad,
                                y: cy + off,
                                mask: measured.mask,
                            },
                        )?;
                    }
                    record_text_ink(ctx, &el.common.id);
                }
            }
            if el.borders {
                push_item(
                    ctx,
                    Item::Shape(Shape {
                        kind: ShapeKind::Rect,
                        x: cx,
                        y: cy,
                        // Neighbouring cells share the dot on their common
                        // edge: every cell but the last in its row/column
                        // reaches one dot into the next, so inner lines are
                        // one dot thick like the outer border.
                        w: if i + 1 < col_dots.len() { cw + 1 } else { cw },
                        h: if row_index < last_row {
                            row_h + 1
                        } else {
                            row_h
                        },
                        stroke: 1,
                        fill: Fill::None,
                        radius: 0,
                    }),
                )?;
            }
            cx += i64::from(cw);
        }
        cy += i64::from(row_h);
    }
    if let Some(to_pt) = shrunk_to {
        ctx.warnings.push(LayoutWarning::TextShrunk {
            element: el.common.id.clone(),
            to_pt,
        });
    }
    // Tables lay out rows from the top and ignore the declared frame height, so
    // the painted bottom is the last row's bottom, not the frame's.
    extend_bottom(ctx, &el.common.id, cy);
    Ok(())
}

fn shape_cell(
    ctx: &mut CellCtx<'_>,
    cell: &TableCell,
    cell_w: u32,
) -> Result<Option<TextMask>, RenderError> {
    if cell.text.is_empty() || cell_w == 0 {
        return Ok(None);
    }
    let style = TextStyle {
        family: cell.style.font.as_deref(),
        size_pt: cell.style.size_pt,
        weight: cell.style.weight,
        italic: false,
        align: cell.style.align,
        line_spacing: 1.0,
        dpi: ctx.device.dpi,
    };
    // Measure the content without a frame-sized mask: Clip and invert are
    // composed after the row height is known. Shrink/Wrap measure normally.
    let measure_fit = match cell.fit {
        TextFit::Clip => TextFit::None,
        other => other,
    };
    let spec = TextSpec {
        fit: measure_fit,
        invert: false,
        underline: false,
        strikethrough: false,
    };
    let mask = ctx
        .fonts
        .shape_text(&cell.text, &style, &[], (cell_w, u32::MAX), spec)?;
    Ok(Some(mask))
}

/// One line of a table cell's text in dots, plus the two-dot row padding. Used
/// to give an empty inverted cell a visible black box.
fn table_cell_line_height(style: &reyin_model::label::TextStyle, dpi_y: u16) -> u32 {
    let px = style.size_pt * f32::from(dpi_y) / 72.0;
    (px * 1.2).ceil().max(1.0) as u32 + 2
}

/// Compose a table cell's text into a mask bounded to the cell and the measured
/// row height. A clipped cell keeps only the glyph dots inside the content area;
/// an inverted cell fills the whole cell (padding included) black and clears the
/// glyph dots. `x_off` places the glyphs inside the mask. The flag says that
/// glyph dots fell outside the mask by more than rounding.
fn cell_mask(
    measured: Option<&TextMask>,
    w: u32,
    h: u32,
    valign: VAlign,
    invert: bool,
    x_off: u32,
    dpi: Dpi,
) -> Result<(Bitmap, bool), RenderError> {
    let w = w.max(1);
    let h = h.max(1);
    let mut mask = Bitmap::new(w, h, MAX_CELL_MASK_BYTES)
        .map_err(|e| RenderError::TooLarge(format!("table cell mask: {e}")))?;
    if invert {
        mask.fill_rect(0, 0, w, h);
    }
    // How far the farthest glyph dot lies outside the mask, across and down.
    let (mut across, mut down) = (0i64, 0i64);
    if let Some(measured) = measured {
        let off = valign_offset(valign, h, measured.content_h);
        for y in 0..measured.mask.height() {
            let dy = i64::from(y) + off;
            for x in 0..measured.mask.width() {
                if !measured.mask.dot(x, y) {
                    continue;
                }
                let dx = i64::from(x) + i64::from(x_off);
                if dx >= i64::from(w) || dy < 0 || dy >= i64::from(h) {
                    across = across.max(dx + 1 - i64::from(w));
                    down = down.max(-dy).max(dy + 1 - i64::from(h));
                } else if invert {
                    mask.clear_dot(dx as u32, dy as u32);
                } else {
                    mask.set_dot(dx as u32, dy as u32);
                }
            }
        }
    }
    let lost = past_tolerance(across, dpi.x) || past_tolerance(down, dpi.y);
    Ok((mask, lost))
}

/// Decoded image cache keyed by asset hash (spec: "decoded images are cached by
/// content hash"). Failures are cached too so a bad asset fails once.
#[derive(Default)]
pub(crate) struct ImageCache {
    map: HashMap<String, Result<Gray, String>>,
    bytes: usize,
}

impl ImageCache {
    pub(crate) fn get_or_decode(
        &mut self,
        hash: &str,
        decode: impl FnOnce() -> Result<Gray, RenderError>,
    ) -> Result<Gray, RenderError> {
        match self.map.get(hash) {
            Some(Ok(g)) => return Ok(g.clone()),
            Some(Err(e)) => return Err(RenderError::Image(e.clone())),
            None => {}
        }
        match decode() {
            Ok(g) => {
                self.bytes += g.data.len();
                if self.bytes > MAX_DISPLAY_BYTES {
                    self.map.clear();
                    self.bytes = 0;
                }
                self.map.insert(hash.to_string(), Ok(g.clone()));
                Ok(g)
            }
            Err(e) => {
                let msg = e.to_string();
                self.map.insert(hash.to_string(), Err(msg.clone()));
                Err(RenderError::Image(msg))
            }
        }
    }
}
