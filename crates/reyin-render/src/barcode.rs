//! Barcode elements: encode symbols at module resolution via `bwipp-rs` (a pure-Rust
//! port of Barcode Writer in Pure PostScript, byte-for-byte verified against
//! bwip-js) and draw them with integer module scaling (never resampled).
//!
//! `rxing` was the original choice but depends unconditionally on `chrono`, which
//! the workspace bans (`deny.toml`); see the crate spec, "Implementation notes".
//!
//! Quiet zones follow the reyin standard (docs/standards/barcodes.md), not the
//! writer's renderer defaults: 10 modules for most 1D symbols, EAN-13 11/7,
//! EAN-8 7/7, UPC-A/E 9/9, Data Matrix 1 on every side, PDF417 2, Aztec none.
//!
//! GS1 element strings accept the parenthesised AI notation `(01)…(10)…`, bare
//! concatenation (`010123456789012110ABC`), or ASCII 29 (`<GS>`) separators; the
//! parser validates AI lengths and GTIN check digits, and the writer re-validates.

use bwipp::{Encoded, LinearPattern, Options, Symbology};
use reyin_model::label::{BarcodeElement, Matrix2dElement, Matrix2dSymbology, Symbology1d};
use reyin_model::units::{Dpi, Um};

use crate::bitmap::Bitmap;
use crate::error::RenderError;

/// A 1D symbol at one pixel per module (quiet zone included).
pub(crate) struct LinearSymbol {
    pub(crate) modules: Bitmap,
    pub(crate) module_dots: u32,
    /// Human-readable text below/above the bars, if requested.
    pub(crate) hr_text: Option<String>,
    /// Footprint width in dots (`modules.width × module_dots`, checked).
    pub(crate) width_dots: u32,
}

/// A Data Matrix / PDF417 / Aztec symbol at one pixel per module. PDF417 rows are
/// expanded to 3 modules vertically (ISO 15438 module aspect 1:3) at encode time.
pub(crate) struct MatrixSymbol {
    pub(crate) modules: Bitmap,
    pub(crate) module_dots: u32,
    pub(crate) width_dots: u32,
    pub(crate) height_dots: u32,
}

/// Whole-dot module width for `module_um` at `dpi`, plus whether rounding moved it
/// by more than 10 % (the `BarcodeModuleRounded` warning condition).
pub(crate) fn module_width(module_um: Um, dpi: Dpi) -> (u32, bool) {
    let dots = module_um.to_dots(dpi.x).0.max(1);
    let exact = f64::from(module_um.0) * f64::from(dpi.x) / 25_400.0;
    let changed = if exact > 0.0 {
        (f64::from(dots) - exact).abs() / exact > 0.10
    } else {
        false
    };
    (dots, changed)
}

fn opts() -> Options {
    Options {
        // Only the module stream matters: we draw on the dot grid ourselves, so
        // the writer's pixel scale/quiet-zone/HRI rendering are all ignored.
        // `include_text` only attaches the human-readable string to the pattern
        // (whether it is drawn is the element's `human_readable`).
        scale: 1,
        bar_height: 1,
        quiet_zone: 0,
        include_text: true,
        ..Default::default()
    }
}

/// Left/right quiet zone in modules (docs/standards/barcodes.md).
fn linear_quiet_zone(sym: Symbology1d) -> (u32, u32) {
    match sym {
        Symbology1d::Ean13 => (11, 7),
        Symbology1d::Ean8 => (7, 7),
        Symbology1d::UpcA | Symbology1d::UpcE => (9, 9),
        _ => (10, 10),
    }
}

/// Encode a 1D element at module resolution.
pub(crate) fn encode_1d(el: &BarcodeElement, dpi: Dpi) -> Result<LinearSymbol, RenderError> {
    let (module_dots, _rounded) = module_width(el.module_um, dpi);
    let id = &el.common.id;
    let (symbology, data, mut options) = prepare_1d(el)?;
    options.quiet_zone = 0;
    let encoded = symbology
        .encode(&data, &options)
        .map_err(|e| RenderError::Barcode(format!("{id}: {e}")))?;
    let Encoded::Linear(pattern) = encoded else {
        return Err(RenderError::Barcode(format!("{id}: not a linear symbol")));
    };
    let (left, right) = linear_quiet_zone(el.symbology);
    let modules = linear_bitmap(&pattern, left, right);
    let width_dots = (modules.width())
        .checked_mul(module_dots)
        .ok_or_else(|| RenderError::TooLarge(format!("barcode {id} too wide")))?;
    Ok(LinearSymbol {
        modules,
        module_dots,
        hr_text: pattern.text,
        width_dots,
    })
}

/// Expand a run-length pattern (bars alternate, starting with a bar) into a module
/// bitmap with `left`/`right` white quiet-zone columns.
fn linear_bitmap(pattern: &LinearPattern, left: u32, right: u32) -> Bitmap {
    let width = pattern.total_width() + left + right;
    let mut bitmap = Bitmap::blank(width.max(1), 1);
    let mut x = left;
    for (i, &run) in pattern.bars.iter().enumerate() {
        if i % 2 == 0 {
            bitmap.fill_rect(x, 0, u32::from(run), 1);
        }
        x += u32::from(run);
    }
    bitmap
}

fn prepare_1d(el: &BarcodeElement) -> Result<(Symbology, String, Options), RenderError> {
    let data = el.data.trim();
    let id = &el.common.id;
    let err = |m: String| RenderError::Barcode(format!("{id}: {m}"));
    match el.symbology {
        Symbology1d::Code128 => {
            if data.is_empty() {
                return Err(err("Code 128 needs non-empty data".into()));
            }
            Ok((Symbology::Code128, data.to_string(), opts()))
        }
        Symbology1d::Gs1_128 => {
            let parsed = gs1::parse(data)?;
            Ok((Symbology::Gs1_128, parsed.paren_form, opts()))
        }
        Symbology1d::Ean13 => {
            digits(data, 12, 13, id)?;
            Ok((Symbology::Ean13, data.to_string(), opts()))
        }
        Symbology1d::Ean8 => {
            digits(data, 7, 8, id)?;
            Ok((Symbology::Ean8, data.to_string(), opts()))
        }
        Symbology1d::UpcA => {
            digits(data, 11, 12, id)?;
            Ok((Symbology::UpcA, data.to_string(), opts()))
        }
        Symbology1d::UpcE => {
            digits(data, 7, 8, id)?;
            Ok((Symbology::UpcE, data.to_string(), opts()))
        }
        Symbology1d::Code39 => {
            if data.is_empty() || data.len() > 80 {
                return Err(err("Code 39 takes 1..=80 characters".into()));
            }
            if !data
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || "-. $/+%".contains(c))
            {
                return Err(err(
                    "Code 39 takes 0-9 A-Z - . space $ / + % (no lowercase)".into(),
                ));
            }
            let mut options = opts();
            if el.check_digit {
                options = options.with("includecheck", "true");
            }
            Ok((Symbology::Code39, data.to_string(), options))
        }
        Symbology1d::Itf14 => {
            if !data.chars().all(|c| c.is_ascii_digit()) {
                return Err(err("ITF-14 takes digits only".into()));
            }
            match data.len() {
                13 | 14 => {}
                n => return Err(err(format!("ITF-14 takes 13 or 14 digits, got {n}"))),
            }
            Ok((Symbology::Itf14, data.to_string(), opts()))
        }
        Symbology1d::Codabar => {
            if el.check_digit {
                return Err(RenderError::UnsupportedOption(format!(
                    "{id}: Codabar has no standard check digit"
                )));
            }
            let valid =
                |c: char| c.is_ascii_digit() || "-$:/.+".contains(c) || "ABCDTN*E".contains(c);
            if !data.chars().all(valid) || data.is_empty() || data.len() > 80 {
                return Err(err(
                    "Codabar takes 0-9 - $ : / . + (1..=80 chars), start/stop A-D".into(),
                ));
            }
            // Auto-wrap with A start/stop when the user omitted both.
            let first = data.chars().next().unwrap_or('A');
            let last = data.chars().last().unwrap_or('A');
            let starts = "ABCD".contains(first);
            let ends = "ABCD".contains(last);
            let data = match (starts, ends) {
                (true, true) => data.to_string(),
                (false, false) => format!("A{data}A"),
                _ => {
                    return Err(err(
                        "Codabar needs start/stop characters at both ends (A-D)".into(),
                    ));
                }
            };
            Ok((Symbology::Codabar, data, opts()))
        }
    }
}

fn digits(
    data: &str,
    without_check: usize,
    with_check: usize,
    id: &str,
) -> Result<(), RenderError> {
    if !data.chars().all(|c| c.is_ascii_digit()) {
        return Err(RenderError::Barcode(format!("{id}: digits only")));
    }
    match data.chars().count() {
        n if n == without_check || n == with_check => Ok(()),
        n => Err(RenderError::Barcode(format!(
            "{id}: expected {without_check} digits (check digit computed) or {with_check} (verified), got {n}"
        ))),
    }
}

/// Encode a Data Matrix / PDF417 / Aztec element at module resolution.
pub(crate) fn encode_2d(el: &Matrix2dElement, dpi: Dpi) -> Result<MatrixSymbol, RenderError> {
    let (module_dots, _rounded) = module_width(el.module_um, dpi);
    let id = &el.common.id;
    let err = |m: String| RenderError::Barcode(format!("{id}: {m}"));
    let mut options = opts();

    let encoded = match el.symbology {
        Matrix2dSymbology::Datamatrix => {
            if let Some(shape) = opt_str(el, "shape")? {
                match shape {
                    "square" | "rectangular" => {
                        options = options.with("shape", shape);
                    }
                    other => {
                        return Err(RenderError::InvalidDocument(format!(
                            "{id}: shape must be `square` or `rectangle`, got `{other}`"
                        )));
                    }
                }
            }
            if opt_bool(el, "gs1")?.unwrap_or(false) {
                let parsed = gs1::parse(&el.data)?;
                Symbology::Gs1DataMatrix
                    .encode(&parsed.paren_form, &options)
                    .map_err(|e| err(format!("{e}")))?
            } else {
                Symbology::DataMatrix
                    .encode(&el.data, &options)
                    .map_err(|e| err(format!("{e}")))?
            }
        }
        Matrix2dSymbology::Pdf417 => {
            if let Some(ecc) = opt_u32(el, "ecc")? {
                if ecc > 8 {
                    return Err(err(format!("PDF417 ecc must be 0..=8, got {ecc}")));
                }
                options = options.with("eclevel", ecc.to_string());
            }
            if let Some(cols) = opt_u32(el, "cols")? {
                if cols == 0 {
                    return Err(err("PDF417 cols must be >= 1".into()));
                }
                options = options.with("columns", cols.to_string());
            }
            Symbology::Pdf417
                .encode(&el.data, &options)
                .map_err(|e| err(format!("{e}")))?
        }
        Matrix2dSymbology::Aztec => {
            if opt_bool(el, "compact")?.unwrap_or(false) {
                Symbology::AztecCodeCompact
                    .encode(&el.data, &options)
                    .map_err(|e| err(format!("{e}")))?
            } else {
                Symbology::AztecCode
                    .encode(&el.data, &options)
                    .map_err(|e| err(format!("{e}")))?
            }
        }
    };

    // Quiet zones per the standard: Data Matrix 1 module, PDF417 2 X, Aztec none.
    // PDF417 rows are 3 modules tall (ISO 15438 aspect 1:3).
    let modules = match (el.symbology, encoded) {
        (Matrix2dSymbology::Pdf417, Encoded::Matrix(m)) => pdf417_bitmap(&m, 2),
        (_, Encoded::Matrix(m)) => matrix_bitmap(
            &m,
            match el.symbology {
                Matrix2dSymbology::Datamatrix => 1,
                _ => 0,
            },
        ),
        (_, Encoded::Stacked(s)) => stacked_bitmap(&s, 2),
        _ => return Err(err("unexpected symbol carrier".into())),
    };
    let width_dots = modules
        .width()
        .checked_mul(module_dots)
        .ok_or_else(|| RenderError::TooLarge(format!("{id}: symbol too wide")))?;
    let height_dots = modules
        .height()
        .checked_mul(module_dots)
        .ok_or_else(|| RenderError::TooLarge(format!("{id}: symbol too tall")))?;
    Ok(MatrixSymbol {
        modules,
        module_dots,
        width_dots,
        height_dots,
    })
}

/// BitMatrix → module bitmap with a white margin on every side.
fn matrix_bitmap(m: &bwipp::BitMatrix, margin: u32) -> Bitmap {
    let mut out = Bitmap::blank(
        m.width() as u32 + 2 * margin,
        m.height() as u32 + 2 * margin,
    );
    for y in 0..m.height() {
        for x in 0..m.width() {
            if m.get(x, y) {
                out.set_dot(x as u32 + margin, y as u32 + margin);
            }
        }
    }
    out
}

/// PDF417 (bwipp-rs returns a module matrix, one row per symbol row): expand each
/// row to 3 modules vertically (ISO 15438 aspect 1:3) with a 2X quiet zone.
fn pdf417_bitmap(m: &bwipp::BitMatrix, margin_x: u32) -> Bitmap {
    const ROW_H: u32 = 3;
    let v_margin = margin_x * ROW_H;
    let mut out = Bitmap::blank(
        m.width() as u32 + 2 * margin_x,
        m.height() as u32 * ROW_H + 2 * v_margin,
    );
    for y in 0..m.height() {
        for x in 0..m.width() {
            if m.get(x, y) {
                out.fill_rect(x as u32 + margin_x, y as u32 * ROW_H + v_margin, 1, ROW_H);
            }
        }
    }
    out
}

/// Stacked rows → module bitmap; each row is 3 modules tall (ISO 15438 aspect) and
/// rows abut without gaps.
fn stacked_bitmap(s: &bwipp::StackedPattern, margin: u32) -> Bitmap {
    const ROW_HEIGHT: u32 = 3;
    let rows = s.rows.len() as u32;
    let width = s.width() + 2 * margin;
    let mut out = Bitmap::blank(width, rows * ROW_HEIGHT + 2 * margin);
    for (i, row) in s.rows.iter().enumerate() {
        let mut x = margin;
        for (j, &run) in row.bars.iter().enumerate() {
            if j % 2 == 0 {
                out.fill_rect(
                    x,
                    margin + i as u32 * ROW_HEIGHT,
                    u32::from(run),
                    ROW_HEIGHT,
                );
            }
            x += u32::from(run);
        }
    }
    out
}

fn opt_str<'a>(el: &'a Matrix2dElement, key: &str) -> Result<Option<&'a str>, RenderError> {
    match el.options.get(key) {
        None => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(RenderError::InvalidDocument(format!(
            "{}: option `{key}` must be a string",
            el.common.id
        ))),
    }
}

fn opt_bool(el: &Matrix2dElement, key: &str) -> Result<Option<bool>, RenderError> {
    match el.options.get(key) {
        None => Ok(None),
        Some(serde_json::Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(RenderError::InvalidDocument(format!(
            "{}: option `{key}` must be a boolean",
            el.common.id
        ))),
    }
}

fn opt_u32(el: &Matrix2dElement, key: &str) -> Result<Option<u32>, RenderError> {
    match el.options.get(key) {
        None => Ok(None),
        Some(serde_json::Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| {
                RenderError::InvalidDocument(format!(
                    "{}: option `{key}` must be a non-negative integer",
                    el.common.id
                ))
            }),
        Some(_) => Err(RenderError::InvalidDocument(format!(
            "{}: option `{key}` must be a non-negative integer",
            el.common.id
        ))),
    }
}

/// GS1 application identifier parsing: parenthesised, bare and GS-separated
/// notations → normalised `(AI)data` form for the writer, plus the parenthesised
/// human-readable form. GTIN check digits (AI 01/02) are verified.
pub(crate) mod gs1 {
    use crate::error::RenderError;

    /// Application identifier: `digits`, fixed value length, and a fixed prefix
    /// length for variable AIs like 253/255/421/423.
    struct Ai {
        digits: &'static str,
        fixed: Option<usize>,
        prefix: usize,
    }

    const AIS: &[Ai] = &[
        Ai {
            digits: "01",
            fixed: Some(14),
            prefix: 0,
        },
        Ai {
            digits: "02",
            fixed: Some(14),
            prefix: 0,
        },
        Ai {
            digits: "10",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "11",
            fixed: Some(6),
            prefix: 0,
        },
        Ai {
            digits: "12",
            fixed: Some(6),
            prefix: 0,
        },
        Ai {
            digits: "13",
            fixed: Some(6),
            prefix: 0,
        },
        Ai {
            digits: "15",
            fixed: Some(6),
            prefix: 0,
        },
        Ai {
            digits: "16",
            fixed: Some(6),
            prefix: 0,
        },
        Ai {
            digits: "17",
            fixed: Some(6),
            prefix: 0,
        },
        Ai {
            digits: "20",
            fixed: Some(2),
            prefix: 0,
        },
        Ai {
            digits: "21",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "22",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "30",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "37",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "240",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "241",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "242",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "250",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "251",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "253",
            fixed: None,
            prefix: 13,
        },
        Ai {
            digits: "254",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "255",
            fixed: None,
            prefix: 13,
        },
        Ai {
            digits: "400",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "401",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "403",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "420",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "421",
            fixed: None,
            prefix: 3,
        },
        Ai {
            digits: "423",
            fixed: None,
            prefix: 3,
        },
        Ai {
            digits: "7001",
            fixed: Some(13),
            prefix: 0,
        },
        Ai {
            digits: "7002",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "8001",
            fixed: Some(14),
            prefix: 0,
        },
        Ai {
            digits: "8003",
            fixed: None,
            prefix: 14,
        },
        Ai {
            digits: "8004",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "8005",
            fixed: Some(6),
            prefix: 0,
        },
        Ai {
            digits: "8006",
            fixed: Some(18),
            prefix: 0,
        },
        Ai {
            digits: "8007",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "8010",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "8020",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "90",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "91",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "92",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "93",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "94",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "95",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "96",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "97",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "98",
            fixed: None,
            prefix: 0,
        },
        Ai {
            digits: "99",
            fixed: None,
            prefix: 0,
        },
    ];

    /// A parsed GS1 element string.
    pub(crate) struct Parsed {
        /// `(AI)data(AI)data…` for the writer.
        pub(crate) paren_form: String,
        /// `(AI)data(AI)data…` for humans (identical to the input's paren form).
        #[allow(dead_code)]
        pub(crate) hr: String,
    }

    /// Parse a GS1 element string. See the module docs for the accepted notations.
    pub(crate) fn parse(input: &str) -> Result<Parsed, RenderError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(RenderError::Barcode("empty GS1 data".into()));
        }
        let fields = if input.contains('(') {
            parse_paren(input)?
        } else {
            parse_bare(input)?
        };
        verify_check_digits(&fields)?;
        let mut paren_form = String::new();
        for (ai, value) in &fields {
            paren_form.push('(');
            paren_form.push_str(ai);
            paren_form.push(')');
            paren_form.push_str(value);
        }
        Ok(Parsed {
            hr: paren_form.clone(),
            paren_form,
        })
    }

    fn find_ai(digits: &str) -> Option<&'static Ai> {
        AIS.iter().find(|a| a.digits == digits)
    }

    /// Longest AI match at `pos` (GS1 prioritises longer AIs, e.g. 7001 before 70).
    fn match_ai(chars: &[char], pos: usize) -> Option<&'static Ai> {
        for len in (2..=4).rev() {
            if pos + len <= chars.len() {
                let digits: String = chars[pos..pos + len].iter().collect();
                if let Some(ai) = find_ai(&digits) {
                    return Some(ai);
                }
            }
        }
        None
    }

    fn parse_paren(input: &str) -> Result<Vec<(&'static str, String)>, RenderError> {
        let chars: Vec<char> = input.chars().collect();
        let mut fields = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != '(' {
                return Err(RenderError::Barcode(format!(
                    "GS1: expected `(` at position {i} in `{input}`"
                )));
            }
            let ai_end = chars[i + 1..]
                .iter()
                .position(|&c| c == ')')
                .map(|p| i + 1 + p)
                .ok_or_else(|| {
                    RenderError::Barcode(format!("GS1: unterminated AI in `{input}`"))
                })?;
            let ai_digits: String = chars[i + 1..ai_end].iter().collect();
            if !ai_digits.chars().all(|c| c.is_ascii_digit()) {
                return Err(RenderError::Barcode(format!(
                    "GS1: AI `{ai_digits}` is not digits"
                )));
            }
            let ai = find_ai(&ai_digits).ok_or_else(|| {
                RenderError::Barcode(format!("GS1: unknown application identifier ({ai_digits})"))
            })?;
            i = ai_end + 1;
            let value_start = i;
            while i < chars.len() && chars[i] != '(' {
                i += 1;
            }
            let value: String = chars[value_start..i].iter().collect();
            check_value(ai, &value)?;
            fields.push((ai.digits, value));
        }
        Ok(fields)
    }

    /// ASCII 29 (`<GS>`) and U+00F1 both delimit fields explicitly; within a
    /// field a variable-length AI consumes the rest.
    fn parse_bare(input: &str) -> Result<Vec<(&'static str, String)>, RenderError> {
        let groups: Vec<&str> = input
            .split(['\u{1d}', '\u{00f1}'])
            .filter(|s| !s.is_empty())
            .collect();
        let mut fields = Vec::new();
        for group in groups {
            let chars: Vec<char> = group.chars().collect();
            let mut pos = 0;
            while pos < chars.len() {
                let ai = match_ai(&chars, pos).ok_or_else(|| {
                    RenderError::Barcode(format!("GS1: no application identifier at `{group}`"))
                })?;
                pos += ai.digits.len();
                let value_len = match ai.fixed {
                    Some(n) => {
                        if pos + n > chars.len() {
                            return Err(RenderError::Barcode(format!(
                                "GS1: AI {} needs {} digits, got {}",
                                ai.digits,
                                n,
                                chars.len() - pos
                            )));
                        }
                        n
                    }
                    None => chars.len() - pos,
                };
                let value: String = chars[pos..pos + value_len].iter().collect();
                check_value(ai, &value)?;
                fields.push((ai.digits, value));
                pos += value_len;
            }
        }
        Ok(fields)
    }

    fn check_value(ai: &Ai, value: &str) -> Result<(), RenderError> {
        if ai.prefix > 0 && value.len() < ai.prefix {
            return Err(RenderError::Barcode(format!(
                "GS1: AI {} needs at least {} digits, got `{}`",
                ai.digits, ai.prefix, value
            )));
        }
        if let Some(n) = ai.fixed
            && value.len() != n
        {
            return Err(RenderError::Barcode(format!(
                "GS1: AI {} needs exactly {n} characters, got `{}`",
                ai.digits, value
            )));
        }
        Ok(())
    }

    /// GTIN check digits (AI 01, 02): the data must carry a valid check digit.
    fn verify_check_digits(fields: &[(&str, String)]) -> Result<(), RenderError> {
        for (ai, value) in fields {
            if matches!(*ai, "01" | "02") && value.len() == 14 {
                let (body, check) = value.split_at(13);
                let computed = gtin_check(body);
                if computed.to_string() != check {
                    return Err(RenderError::Barcode(format!(
                        "GS1: AI ({ai}) check digit is {computed}, data ends in {check}"
                    )));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn gtin_check(body: &str) -> u32 {
        let mut sum = 0u32;
        for (i, c) in body.chars().rev().enumerate() {
            let d = c.to_digit(10).unwrap_or(0);
            sum += d * if i % 2 == 0 { 3 } else { 1 };
        }
        (10 - (sum % 10)) % 10
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::gs1;

    #[test]
    fn gs1_parens_and_bare_agree() {
        let gtin = format!("0061414199999{}", super::gs1::gtin_check("0061414199999"));
        let paren = gs1::parse(&format!("(01){gtin}(17)260515(10)ABC123")).unwrap();
        let bare = gs1::parse(&format!("01{gtin}1726051510ABC123")).unwrap();
        assert_eq!(paren.paren_form, bare.paren_form);
        assert_eq!(paren.paren_form, format!("(01){gtin}(17)260515(10)ABC123"));
    }

    #[test]
    fn gs1_group_separator_delimits_variable_ais() {
        let gtin = format!("0061414199999{}", super::gs1::gtin_check("0061414199999"));
        let parsed = gs1::parse(&format!("10ABC\u{1d}01{gtin}")).unwrap();
        assert_eq!(parsed.paren_form, format!("(10)ABC(01){gtin}"));
    }

    #[test]
    fn gs1_check_digit_verified() {
        let gtin = format!("0061414199999{}", super::gs1::gtin_check("0061414199999"));
        assert!(gs1::parse(&format!("(01){gtin}")).is_ok());
        let bad = format!(
            "(01)0061414199999{}",
            (super::gs1::gtin_check("0061414199999") + 1) % 10
        );
        assert!(gs1::parse(&bad).is_err());
        assert!(gs1::parse("(5555)x").is_err());
        assert!(gs1::parse("(17)26051").is_err());
        assert!(gs1::parse("(17)260515x(10)A").is_err());
    }

    #[test]
    fn quiet_zone_table() {
        use reyin_model::label::Symbology1d::*;
        assert_eq!(super::linear_quiet_zone(Ean13), (11, 7));
        assert_eq!(super::linear_quiet_zone(Ean8), (7, 7));
        assert_eq!(super::linear_quiet_zone(UpcA), (9, 9));
        assert_eq!(super::linear_quiet_zone(Code128), (10, 10));
        assert_eq!(super::linear_quiet_zone(Codabar), (10, 10));
    }
}
