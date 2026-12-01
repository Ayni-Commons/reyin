//! Whole-property edits of one element kind, for the inspector.
//!
//! Each [`ElementProps`] value carries every editable field of one element kind.
//! Applying it swaps the fields in and returns the previous values as the inverse,
//! so undo and redo work like every other patch.

use reyin_model::label::{
    Element, Fill, HAlign, HumanReadable, Symbology1d, TableCell, TextFit, TextStyle, VAlign,
};
use reyin_model::units::Um;

use crate::EditError;

/// The most rows or columns a table may have in the editor.
pub const MAX_TABLE_SIDE: usize = 40;

/// All the editable fields of one element kind (position, size and rotation have
/// their own patches).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ElementProps {
    /// Text layout (the text itself, size, weight and italic have their own patches).
    Text {
        /// Font name, `None` for the default.
        font: Option<String>,
        /// Horizontal alignment.
        align: HAlign,
        /// Vertical alignment.
        valign: VAlign,
        /// Line spacing factor, 0.5 to 5.
        line_spacing: f32,
        /// What happens when the text does not fit.
        fit: TextFit,
        /// White text on black.
        invert: bool,
    },
    /// A line; the end point is relative to the element's position.
    Line {
        /// End point, horizontal offset in micrometres.
        x2: Um,
        /// End point, vertical offset in micrometres.
        y2: Um,
        /// Stroke thickness in micrometres.
        thickness_um: Um,
    },
    /// A rectangle.
    Rect {
        /// Stroke thickness in micrometres.
        stroke_um: Um,
        /// Fill.
        fill: Fill,
        /// Corner radius in micrometres.
        corner_radius_um: Um,
    },
    /// An ellipse.
    Ellipse {
        /// Stroke thickness in micrometres.
        stroke_um: Um,
        /// Fill.
        fill: Fill,
    },
    /// A one-dimensional barcode.
    Barcode {
        /// Symbology.
        symbology: Symbology1d,
        /// Data.
        data: String,
        /// Narrowest bar in micrometres.
        module_um: Um,
        /// Bar height in micrometres.
        height_um: Um,
        /// Where the readable text goes.
        human_readable: HumanReadable,
        /// Add a check digit.
        check_digit: bool,
    },
    /// A QR code's size rules (payload and error correction have their own paths).
    Qr {
        /// Smallest module in micrometres.
        min_module_um: Um,
        /// Fixed version 1 to 40, `None` for automatic.
        version: Option<u8>,
    },
    /// A date field.
    Date {
        /// The date format.
        format: String,
        /// Offset such as `+7d`, `None` for today.
        offset: Option<String>,
        /// IANA time zone name, `None` for this computer's zone.
        timezone: Option<String>,
        /// Font, size, weight and alignment.
        style: TextStyle,
    },
    /// A counter field.
    Counter {
        /// Counter name.
        name: String,
        /// First value.
        start: i64,
        /// Step between labels.
        step: i64,
        /// Zero padding width.
        pad: u8,
        /// Text before the number.
        prefix: String,
        /// Text after the number.
        suffix: String,
        /// Font, size, weight and alignment.
        style: TextStyle,
    },
    /// A table: column widths, rows of cells and borders.
    Table {
        /// Column widths in micrometres.
        columns: Vec<Um>,
        /// Rows; each has one cell per column.
        rows: Vec<Vec<TableCell>>,
        /// Draw borders.
        borders: bool,
    },
}

fn bad(msg: &str) -> EditError {
    EditError::BadTextStyle(msg.to_string())
}

fn positive(v: Um, what: &str) -> Result<(), EditError> {
    if v.0 > 0 {
        Ok(())
    } else {
        Err(bad(&format!("{what} must be more than 0")))
    }
}

fn check_style(s: &TextStyle) -> Result<(), EditError> {
    if !(s.size_pt.is_finite() && s.size_pt > 0.0 && s.size_pt <= 1000.0) {
        return Err(bad("text size must be above 0 and at most 1000 pt"));
    }
    if !(100..=900).contains(&s.weight) {
        return Err(bad("text weight must be between 100 and 900"));
    }
    Ok(())
}

impl ElementProps {
    /// The current fields of `el`, or `None` for a kind without inspector fields.
    pub fn of(el: &Element) -> Option<Self> {
        Some(match el {
            Element::Text(t) => Self::Text {
                font: t.font.clone(),
                align: t.align,
                valign: t.valign,
                line_spacing: t.line_spacing,
                fit: t.fit,
                invert: t.invert,
            },
            Element::Line(l) => Self::Line {
                x2: l.x2,
                y2: l.y2,
                thickness_um: l.thickness_um,
            },
            Element::Rect(r) => Self::Rect {
                stroke_um: r.stroke_um,
                fill: r.fill,
                corner_radius_um: r.corner_radius_um,
            },
            Element::Ellipse(e) => Self::Ellipse {
                stroke_um: e.stroke_um,
                fill: e.fill,
            },
            Element::Barcode(b) => Self::Barcode {
                symbology: b.symbology,
                data: b.data.clone(),
                module_um: b.module_um,
                height_um: b.height_um,
                human_readable: b.human_readable,
                check_digit: b.check_digit,
            },
            Element::Qr(q) => Self::Qr {
                min_module_um: q.min_module_um,
                version: q.version,
            },
            Element::Date(d) => Self::Date {
                format: d.format.clone(),
                offset: d.offset.clone(),
                timezone: d.timezone.clone(),
                style: d.style.clone(),
            },
            Element::Counter(c) => Self::Counter {
                name: c.name.clone(),
                start: c.start,
                step: c.step,
                pad: c.pad,
                prefix: c.prefix.clone(),
                suffix: c.suffix.clone(),
                style: c.style.clone(),
            },
            Element::Table(t) => Self::Table {
                columns: t.columns.clone(),
                rows: t.rows.clone(),
                borders: t.borders,
            },
            _ => return None,
        })
    }

    /// Check the values without changing anything.
    pub fn validate(&self) -> Result<(), EditError> {
        match self {
            Self::Text { line_spacing, .. } => {
                if !(line_spacing.is_finite() && (0.5..=5.0).contains(line_spacing)) {
                    return Err(bad("line spacing must be between 0.5 and 5"));
                }
            }
            Self::Line { thickness_um, .. } => positive(*thickness_um, "line thickness")?,
            Self::Rect {
                stroke_um,
                corner_radius_um,
                ..
            } => {
                positive(*stroke_um, "stroke thickness")?;
                if corner_radius_um.0 < 0 {
                    return Err(bad("corner radius cannot be negative"));
                }
            }
            Self::Ellipse { stroke_um, .. } => positive(*stroke_um, "stroke thickness")?,
            Self::Barcode {
                module_um,
                height_um,
                ..
            } => {
                positive(*module_um, "module width")?;
                positive(*height_um, "barcode height")?;
            }
            Self::Qr {
                min_module_um,
                version,
            } => {
                positive(*min_module_um, "minimum module size")?;
                if min_module_um.0 < reyin_model::label::QR_MIN_MODULE_UM {
                    return Err(bad("minimum module size must be at least 400 µm (0.4 mm)"));
                }
                if matches!(version, Some(v) if !(1..=40).contains(v)) {
                    return Err(bad("QR version must be between 1 and 40"));
                }
            }
            Self::Date {
                format,
                timezone,
                style,
                ..
            } => {
                if format.trim().is_empty() {
                    return Err(bad("the date format cannot be empty"));
                }
                if let Some(zone) = timezone.as_deref().map(str::trim)
                    && !zone.is_empty()
                    && time_tz::timezones::get_by_name(zone).is_none()
                {
                    return Err(bad(
                        "the time zone must be an IANA name such as Europe/Lisbon",
                    ));
                }
                check_style(style)?;
            }
            Self::Counter {
                step, pad, style, ..
            } => {
                if *step == 0 {
                    return Err(bad("the counter step cannot be 0"));
                }
                if *pad > 20 {
                    return Err(bad("padding is at most 20 digits"));
                }
                check_style(style)?;
            }
            Self::Table { columns, rows, .. } => {
                if columns.is_empty() || columns.len() > MAX_TABLE_SIDE {
                    return Err(bad("a table needs 1 to 40 columns"));
                }
                if rows.is_empty() || rows.len() > MAX_TABLE_SIDE {
                    return Err(bad("a table needs 1 to 40 rows"));
                }
                for c in columns {
                    positive(*c, "column width")?;
                }
                if rows.iter().any(|r| r.len() != columns.len()) {
                    return Err(bad("every row needs one cell per column"));
                }
                for cell in rows.iter().flatten() {
                    check_style(&cell.style)?;
                }
            }
        }
        Ok(())
    }

    /// Write these fields into `el` and return the previous ones.
    pub(crate) fn apply(&self, el: &mut Element) -> Result<Self, EditError> {
        let old = Self::of(el).ok_or(EditError::PatchMismatch)?;
        if std::mem::discriminant(&old) != std::mem::discriminant(self) {
            return Err(EditError::PatchMismatch);
        }
        self.validate()?;
        match (self.clone(), el) {
            (
                Self::Text {
                    font,
                    align,
                    valign,
                    line_spacing,
                    fit,
                    invert,
                },
                Element::Text(t),
            ) => {
                t.font = font;
                t.align = align;
                t.valign = valign;
                t.line_spacing = line_spacing;
                t.fit = fit;
                t.invert = invert;
            }
            (
                Self::Line {
                    x2,
                    y2,
                    thickness_um,
                },
                Element::Line(l),
            ) => {
                l.x2 = x2;
                l.y2 = y2;
                l.thickness_um = thickness_um;
            }
            (
                Self::Rect {
                    stroke_um,
                    fill,
                    corner_radius_um,
                },
                Element::Rect(r),
            ) => {
                r.stroke_um = stroke_um;
                r.fill = fill;
                r.corner_radius_um = corner_radius_um;
            }
            (Self::Ellipse { stroke_um, fill }, Element::Ellipse(e)) => {
                e.stroke_um = stroke_um;
                e.fill = fill;
            }
            (
                Self::Barcode {
                    symbology,
                    data,
                    module_um,
                    height_um,
                    human_readable,
                    check_digit,
                },
                Element::Barcode(b),
            ) => {
                b.symbology = symbology;
                b.data = data;
                b.module_um = module_um;
                b.height_um = height_um;
                b.human_readable = human_readable;
                b.check_digit = check_digit;
            }
            (
                Self::Qr {
                    min_module_um,
                    version,
                },
                Element::Qr(q),
            ) => {
                q.min_module_um = min_module_um;
                q.version = version;
            }
            (
                Self::Date {
                    format,
                    offset,
                    timezone,
                    style,
                },
                Element::Date(d),
            ) => {
                d.format = format;
                d.offset = offset.filter(|o| !o.trim().is_empty());
                d.timezone = timezone
                    .map(|z| z.trim().to_string())
                    .filter(|z| !z.is_empty());
                d.style = style;
            }
            (
                Self::Counter {
                    name,
                    start,
                    step,
                    pad,
                    prefix,
                    suffix,
                    style,
                },
                Element::Counter(c),
            ) => {
                c.name = name;
                c.start = start;
                c.step = step;
                c.pad = pad;
                c.prefix = prefix;
                c.suffix = suffix;
                c.style = style;
            }
            (
                Self::Table {
                    columns,
                    rows,
                    borders,
                },
                Element::Table(t),
            ) => {
                t.columns = columns;
                t.rows = rows;
                t.borders = borders;
            }
            _ => return Err(EditError::PatchMismatch),
        }
        Ok(old)
    }
}
