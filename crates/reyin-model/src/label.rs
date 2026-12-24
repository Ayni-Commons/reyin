//! The label document (`label.json`, see `docs/standards/reyin-file-formats.md`).
//!
//! Text fields may
//! contain `{{variable}}` placeholders that `reyin-templates` resolves.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, ops::Range, sync::Arc};
use time::OffsetDateTime;

use crate::document::Language;
use crate::geometry::{Margins, Rect, Rotation};
use crate::ids::DocumentId;
use crate::media::{DpiChoice, MediaKind, MediaSize};
use crate::options::{Dither, PrintOptions};
use crate::units::Um;

/// Current `label.json` schema version.
pub const LABEL_SCHEMA_VERSION: u16 = 5;

/// First label schema version that preserves embedded images.
pub const EMBEDDED_IMAGE_SCHEMA_VERSION: u16 = 2;
/// First schema version with printable text decorations.
pub const TEXT_DECORATION_SCHEMA_VERSION: u16 = 3;
/// First schema version with styled text runs (partial formatting inside one text element).
pub const TEXT_RUNS_SCHEMA_VERSION: u16 = 4;
/// First schema version whose file may carry `editorValues`, the values typed in the
/// editor. The document model ignores that key: only the editor reads or writes it, and
/// a document never holds this number for itself (see `reyin-editor-core::store`).
pub const EDITOR_VALUES_SCHEMA_VERSION: u16 = 5;
/// Largest number of styled runs one text element may carry.
pub const MAX_TEXT_RUNS: usize = 256;

/// A label or template.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelDocument {
    /// File format version.
    pub schema_version: u16,
    /// Document id.
    pub id: DocumentId,
    /// Display name.
    pub name: String,
    /// Media the label is designed for.
    pub media: LabelMedia,
    /// Orientation of the design relative to the feed.
    #[serde(default)]
    pub orientation: Rotation,
    /// Safe area.
    #[serde(default)]
    pub margins: Margins,
    /// Variables; empty for one-off labels.
    #[serde(default)]
    pub variables: Vec<VariableDecl>,
    /// Elements, back to front.
    #[serde(default)]
    pub elements: Vec<Element>,
    /// Print defaults carried by the document.
    #[serde(default)]
    pub print_defaults: PrintOptions,
    /// Fixed or automatic length.
    #[serde(default)]
    pub length_mode: LengthMode,
    /// Multi-up layout.
    #[serde(default)]
    pub repeat: Option<RepeatSpec>,
    /// Metadata.
    pub meta: DocumentMeta,
}

/// Media part of a document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelMedia {
    /// Label size.
    pub size: MediaSize,
    /// Kind of stock.
    pub kind: MediaKind,
    /// Resolution choice.
    pub dpi: DpiChoice,
}

/// Fixed or automatic page length.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum LengthMode {
    /// The media length.
    #[default]
    Fixed,
    /// Lowest visible element + `end_margin`, clamped to `min..=max` (continuous media).
    #[serde(rename_all = "camelCase")]
    Auto {
        /// Space after the lowest element.
        end_margin: Um,
        /// Shortest page.
        min: Um,
        /// Longest page.
        max: Um,
    },
}

/// Several label cells side by side.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepeatSpec {
    /// Cells across (≥ 1).
    pub across: u8,
    /// Gap between cells.
    pub column_gap: Um,
}

/// Maximum number of embedded images in one label.
pub const MAX_EMBEDDED_IMAGES: usize = 32;
/// Maximum decoded PNG bytes per embedded image.
pub const MAX_EMBEDDED_IMAGE_BYTES: usize = 512 * 1024;
/// Maximum total decoded PNG bytes per label.
pub const MAX_EMBEDDED_IMAGE_TOTAL_BYTES: usize = 2 * 1024 * 1024;

/// Produce the content address used by an embedded image and its element.
pub fn image_asset_id(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

/// Decode the embedded images after checking their sizes, PNG signatures and content addresses.
/// Image consumers still apply their own decoded pixel limits.
///
/// # Errors
/// An asset exceeds a limit or has invalid encoding, signature or content address.
pub fn decode_embedded_images(
    images: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Vec<u8>>, &'static str> {
    if images.len() > MAX_EMBEDDED_IMAGES {
        return Err("too many embedded images");
    }
    let mut total = 0usize;
    let mut decoded = BTreeMap::new();
    for (id, body) in images {
        if body.len() > MAX_EMBEDDED_IMAGE_BYTES.div_ceil(3) * 4 {
            return Err("an embedded image is too large");
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(body)
            .map_err(|_| "an embedded image is not valid base64")?;
        total += bytes.len();
        if bytes.len() > MAX_EMBEDDED_IMAGE_BYTES || total > MAX_EMBEDDED_IMAGE_TOTAL_BYTES {
            return Err("the embedded images exceed their size limit");
        }
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || image_asset_id(&bytes) != *id {
            return Err("an embedded image has an invalid PNG signature or content address");
        }
        decoded.insert(id.clone(), bytes);
    }
    Ok(decoded)
}

/// Document metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentMeta {
    /// Creation time.
    #[serde(with = "time::serde::rfc3339")]
    pub created: OffsetDateTime,
    /// Last change.
    #[serde(with = "time::serde::rfc3339")]
    pub modified: OffsetDateTime,
    /// Tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Whether this document is a template.
    #[serde(default)]
    pub template: bool,
    /// The paper shown behind the design (display only, never printed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper: Option<crate::paper::PaperLook>,
    /// Base64 PNG assets keyed by their SHA-256 content address.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub images: Arc<BTreeMap<String, String>>,
}

/// A declared variable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VariableDecl {
    /// Key, `[a-z][a-z0-9_]*`.
    pub key: String,
    /// Kind and its settings.
    pub kind: VariableKind,
    /// Label shown in forms.
    pub label: String,
    /// Whether a value is required.
    #[serde(default)]
    pub required: bool,
    /// Default value.
    #[serde(default)]
    pub default: Option<serde_json::Value>,
}

impl VariableDecl {
    /// Whether `key` matches `[a-z][a-z0-9_]*` (at most 64 characters).
    pub fn key_is_valid(key: &str) -> bool {
        let mut chars = key.chars();
        key.len() <= 64
            && chars.next().is_some_and(|c| c.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Variable kinds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum VariableKind {
    /// One line of text.
    #[serde(rename_all = "camelCase")]
    Text {
        /// Maximum length in characters.
        #[serde(default)]
        max_len: Option<u32>,
    },
    /// Several lines of text.
    #[serde(rename_all = "camelCase")]
    Multiline {
        /// Maximum length in characters.
        #[serde(default)]
        max_len: Option<u32>,
    },
    /// A decimal number.
    Number {
        /// Display pattern, for example `#,##0.00`.
        #[serde(default)]
        pattern: Option<String>,
    },
    /// A date or time.
    Date {
        /// Rule such as `today+3d` or `now`; `None` means user input.
        #[serde(default)]
        rule: Option<String>,
    },
    /// A counter assigned at resolve time.
    Counter {
        /// First value.
        start: i64,
        /// Increment.
        step: i64,
        /// Zero-padding width.
        #[serde(default)]
        pad: u8,
    },
    /// One of a list.
    Choice {
        /// Allowed values.
        options: Vec<String>,
    },
    /// True or false.
    Boolean,
    /// An image asset (`sha256:…`).
    Image,
    /// A secret (password, Wi-Fi key): never stored in journals, spools or logs.
    #[serde(rename_all = "camelCase")]
    Secret {
        /// The value may hold line feeds (a multi-line key such as an OpenSSH or PEM
        /// private key). Without it a line feed in the value is refused. Default false.
        #[serde(default, skip_serializing_if = "is_false")]
        multiline: bool,
    },
    /// A structured QR payload.
    Qr,
}

/// Placement shared by every element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementCommon {
    /// Unique within the document.
    pub id: String,
    /// Frame in micrometres, origin top-left, reading orientation.
    pub frame: Rect,
    /// Rotation of the element.
    #[serde(default)]
    pub rotation: Rotation,
    /// Locked in the editor.
    #[serde(default)]
    pub locked: bool,
    /// Not printed.
    #[serde(default)]
    pub hidden: bool,
    /// Template expression; the element prints only when it is true.
    #[serde(default)]
    pub print_if: Option<String>,
}

/// A label element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Element {
    /// Text.
    Text(TextElement),
    /// 1D barcode.
    Barcode(BarcodeElement),
    /// QR code.
    Qr(QrElement),
    /// Data Matrix, PDF417 or Aztec.
    Matrix2d(Matrix2dElement),
    /// Image.
    Image(ImageElement),
    /// Line.
    Line(LineElement),
    /// Rectangle.
    Rect(RectElement),
    /// Ellipse.
    Ellipse(EllipseElement),
    /// Date or time.
    Date(DateElement),
    /// Counter.
    Counter(CounterElement),
    /// Table.
    Table(TableElement),
    /// Group of elements.
    Group(GroupElement),
    /// Raw printer commands, printed as-is when the driver's language matches.
    RawPassthrough(RawElement),
}

impl Element {
    /// The shared placement fields.
    pub fn common(&self) -> &ElementCommon {
        match self {
            Self::Text(e) => &e.common,
            Self::Barcode(e) => &e.common,
            Self::Qr(e) => &e.common,
            Self::Matrix2d(e) => &e.common,
            Self::Image(e) => &e.common,
            Self::Line(e) => &e.common,
            Self::Rect(e) => &e.common,
            Self::Ellipse(e) => &e.common,
            Self::Date(e) => &e.common,
            Self::Counter(e) => &e.common,
            Self::Table(e) => &e.common,
            Self::Group(e) => &e.common,
            Self::RawPassthrough(e) => &e.common,
        }
    }

    /// Mutable reference to the common placement fields.
    ///
    /// This accessor lives in the defining crate, so adding a variant forces the
    /// compiler to update it; downstream crates can move/rename any element they
    /// can construct without an unreachable panic.
    pub fn common_mut(&mut self) -> &mut ElementCommon {
        match self {
            Self::Text(e) => &mut e.common,
            Self::Barcode(e) => &mut e.common,
            Self::Qr(e) => &mut e.common,
            Self::Matrix2d(e) => &mut e.common,
            Self::Image(e) => &mut e.common,
            Self::Line(e) => &mut e.common,
            Self::Rect(e) => &mut e.common,
            Self::Ellipse(e) => &mut e.common,
            Self::Date(e) => &mut e.common,
            Self::Counter(e) => &mut e.common,
            Self::Table(e) => &mut e.common,
            Self::Group(e) => &mut e.common,
            Self::RawPassthrough(e) => &mut e.common,
        }
    }
}

/// Horizontal alignment.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HAlign {
    /// Left.
    #[default]
    Left,
    /// Centre.
    Center,
    /// Right.
    Right,
    /// Justified.
    Justify,
}

/// Vertical alignment.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VAlign {
    /// Top.
    #[default]
    Top,
    /// Middle.
    Middle,
    /// Bottom.
    Bottom,
}

/// How text fits its frame.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextFit {
    /// Draw at the given size.
    #[default]
    None,
    /// Shrink to fit (minimum 4 pt).
    Shrink,
    /// Wrap lines.
    Wrap,
    /// Clip at the frame.
    Clip,
}

fn default_size_pt() -> f32 {
    10.0
}
fn default_weight() -> u16 {
    400
}
fn default_line_spacing() -> f32 {
    1.0
}

/// Text element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Text, possibly with `{{variables}}`.
    pub text: String,
    /// Font family; `None` = default.
    #[serde(default)]
    pub font: Option<String>,
    /// Size in points.
    #[serde(default = "default_size_pt")]
    pub size_pt: f32,
    /// Weight (100..=900).
    #[serde(default = "default_weight")]
    pub weight: u16,
    /// Italic.
    #[serde(default)]
    pub italic: bool,
    /// Draw a line below the glyphs.
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    /// Draw a line through the glyphs.
    #[serde(default, skip_serializing_if = "is_false")]
    pub strikethrough: bool,
    /// Horizontal alignment.
    #[serde(default)]
    pub align: HAlign,
    /// Vertical alignment.
    #[serde(default)]
    pub valign: VAlign,
    /// Line spacing factor.
    #[serde(default = "default_line_spacing")]
    pub line_spacing: f32,
    /// Fit mode.
    #[serde(default)]
    pub fit: TextFit,
    /// White on black.
    #[serde(default)]
    pub invert: bool,
    /// Styled runs: parts of `text` whose style differs from the element's own.
    /// Empty for a text in one style; an empty list is not written to the file.
    /// Read them through [`TextElement::effective_runs`], never directly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<TextRun>,
}

/// A styled run: a range of a text element's characters that overrides part of the
/// element's style.
///
/// `start` and `len` count Unicode scalar values of the element's `text` (Rust `char`s),
/// never bytes or UTF-16 units. An attribute left as `None` keeps the element's value.
/// A run carries no font and no size: line metrics stay those of the element.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextRun {
    /// Index of the first character of the run.
    pub start: u32,
    /// Number of characters in the run (at least 1).
    pub len: u32,
    /// Weight override, under the same rule as the element's weight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u16>,
    /// Italic override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    /// Underline override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline: Option<bool>,
    /// Strikethrough override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strikethrough: Option<bool>,
}

impl TextRun {
    /// Whether the run overrides nothing.
    fn is_plain(&self) -> bool {
        self.weight.is_none()
            && self.italic.is_none()
            && self.underline.is_none()
            && self.strikethrough.is_none()
    }

    /// The same overrides as `other`, whatever the ranges.
    fn same_overrides(&self, other: &Self) -> bool {
        self.weight == other.weight
            && self.italic == other.italic
            && self.underline == other.underline
            && self.strikethrough == other.strikethrough
    }
}

/// The style of one piece of a text element once its runs are applied.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ResolvedStyle {
    /// Weight.
    pub weight: u16,
    /// Italic.
    pub italic: bool,
    /// Underline.
    pub underline: bool,
    /// Strikethrough.
    pub strikethrough: bool,
}

/// Weights a text may carry: the range the renderer accepts for an element's weight.
/// The JSON Schema narrows it to 100..=900 as guidance for authors, for the element
/// and for runs alike.
pub const TEXT_WEIGHT_RANGE: std::ops::RangeInclusive<u16> = 1..=1000;

impl TextElement {
    /// The element's own style, the one a character outside every run has.
    fn base_style(&self) -> ResolvedStyle {
        ResolvedStyle {
            weight: self.weight,
            italic: self.italic,
            underline: self.underline,
            strikethrough: self.strikethrough,
        }
    }

    /// Check the runs against the text: at most [`MAX_TEXT_RUNS`], each with `len >= 1`
    /// and at least one override, inside the text (counted in Unicode scalar values,
    /// with `start + len` checked for overflow), sorted by `start`, not overlapping,
    /// and with a weight the element itself could carry.
    ///
    /// Returns the first problem. Grapheme clusters and `{{…}}` placeholders are not
    /// this crate's concern: the editor keeps selections on those boundaries.
    pub fn validate_runs(&self) -> Result<(), String> {
        if self.runs.is_empty() {
            return Ok(());
        }
        if self.runs.len() > MAX_TEXT_RUNS {
            return Err(format!(
                "{} text runs (limit {MAX_TEXT_RUNS})",
                self.runs.len()
            ));
        }
        let chars = self.text.chars().count() as u64;
        let mut previous: Option<(u32, u64)> = None;
        for (i, run) in self.runs.iter().enumerate() {
            if run.len == 0 {
                return Err(format!("text run {i} is empty"));
            }
            let Some(end) = run.start.checked_add(run.len) else {
                return Err(format!("text run {i}: start + len overflows"));
            };
            let end = u64::from(end);
            if end > chars {
                return Err(format!(
                    "text run {i} ends at character {end}, past the text ({chars} characters)"
                ));
            }
            if let Some((prev_start, prev_end)) = previous {
                if run.start < prev_start {
                    return Err(format!("text run {i} is not sorted by start"));
                }
                if u64::from(run.start) < prev_end {
                    return Err(format!("text run {i} overlaps the run before it"));
                }
            }
            if run.is_plain() {
                return Err(format!("text run {i} overrides nothing"));
            }
            if let Some(weight) = run.weight
                && !TEXT_WEIGHT_RANGE.contains(&weight)
            {
                return Err(format!(
                    "text run {i}: weight {weight} is outside {} to {}",
                    TEXT_WEIGHT_RANGE.start(),
                    TEXT_WEIGHT_RANGE.end()
                ));
            }
            previous = Some((run.start, end));
        }
        Ok(())
    }

    /// The text cut into styled pieces: the single way to read [`TextElement::runs`].
    ///
    /// Without runs the result is empty: the whole text has the element's own style.
    /// With runs the pieces cover the whole text in order, without gaps: each is a
    /// **byte** range of `text` that starts and ends on a `char` boundary, with the
    /// style that applies there (the element's style plus the run's overrides; the
    /// text between runs has the element's style).
    ///
    /// The runs are checked on every call ([`TextElement::validate_runs`]), so this
    /// never panics and never cuts inside a character, whatever the element holds.
    pub fn effective_runs(&self) -> Result<Vec<(Range<usize>, ResolvedStyle)>, String> {
        self.validate_runs()?;
        if self.runs.is_empty() {
            return Ok(Vec::new());
        }
        let base = self.base_style();
        // One pass over the characters: `offset` is always a `char` boundary (the end
        // of the text once the characters run out), so no range can cut a character.
        let mut chars = self.text.char_indices();
        let mut passed = 0u64;
        let mut byte_at = |target: u64| -> usize {
            while passed < target && chars.next().is_some() {
                passed += 1;
            }
            chars.offset()
        };
        let mut pieces = Vec::with_capacity(self.runs.len() * 2 + 1);
        let mut cursor = 0usize;
        for run in &self.runs {
            let start_char = u64::from(run.start);
            let start = byte_at(start_char);
            let end = byte_at(start_char + u64::from(run.len));
            if start > cursor {
                pieces.push((cursor..start, base));
            }
            pieces.push((
                start..end,
                ResolvedStyle {
                    weight: run.weight.unwrap_or(base.weight),
                    italic: run.italic.unwrap_or(base.italic),
                    underline: run.underline.unwrap_or(base.underline),
                    strikethrough: run.strikethrough.unwrap_or(base.strikethrough),
                },
            ));
            cursor = end;
        }
        if cursor < self.text.len() {
            pieces.push((cursor..self.text.len(), base));
        }
        Ok(pieces)
    }

    /// Rewrite the runs into their canonical form, keeping every character's style:
    /// sorted, not overlapping, inside the text, without empty runs, without an
    /// override that repeats the element's value, with equal neighbours merged, and
    /// with an attribute that is the same over the whole text moved into the element.
    ///
    /// Accepts any runs and never panics. A run reaching past the text is clipped;
    /// where two runs overlap, the one that starts first keeps the shared characters.
    /// The number of runs is not capped here: [`TextElement::validate_runs`] reports
    /// a list that is still over [`MAX_TEXT_RUNS`].
    pub fn normalize(&mut self) {
        if self.runs.is_empty() {
            return;
        }
        let chars = self.text.chars().count() as u64;
        let mut runs = std::mem::take(&mut self.runs);
        runs.sort_by_key(|run| run.start);
        // Clip to the text and to the end of the run before; `u64` cannot overflow.
        let mut clipped: Vec<(u64, u64, TextRun)> = Vec::with_capacity(runs.len());
        let mut cursor = 0u64;
        for run in runs {
            let start = u64::from(run.start).max(cursor);
            let end = (u64::from(run.start) + u64::from(run.len)).min(chars);
            if start < end {
                clipped.push((start, end, run));
                cursor = end;
            }
        }
        // An attribute with one value over the whole text belongs to the element.
        let covered: u64 = clipped.iter().map(|(start, end, _)| end - start).sum();
        let gaps = covered < chars;
        fn uniform<T: Copy + PartialEq>(
            base: T,
            gaps: bool,
            values: impl Iterator<Item = Option<T>>,
        ) -> Option<T> {
            let mut seen = gaps.then_some(base);
            for value in values {
                let value = value.unwrap_or(base);
                match seen {
                    None => seen = Some(value),
                    Some(s) if s != value => return None,
                    Some(_) => {}
                }
            }
            seen
        }
        // A weight the element could not carry stays in its run, where validation
        // reports it: normalizing must not turn a bad run into a bad element.
        if let Some(v) = uniform(self.weight, gaps, clipped.iter().map(|r| r.2.weight))
            && TEXT_WEIGHT_RANGE.contains(&v)
        {
            self.weight = v;
        }
        if let Some(v) = uniform(self.italic, gaps, clipped.iter().map(|r| r.2.italic)) {
            self.italic = v;
        }
        if let Some(v) = uniform(self.underline, gaps, clipped.iter().map(|r| r.2.underline)) {
            self.underline = v;
        }
        if let Some(v) = uniform(
            self.strikethrough,
            gaps,
            clipped.iter().map(|r| r.2.strikethrough),
        ) {
            self.strikethrough = v;
        }
        let base = self.base_style();
        let mut out: Vec<TextRun> = Vec::with_capacity(clipped.len());
        let mut out_end = 0u64;
        for (start, end, mut run) in clipped {
            run.weight = run.weight.filter(|v| *v != base.weight);
            run.italic = run.italic.filter(|v| *v != base.italic);
            run.underline = run.underline.filter(|v| *v != base.underline);
            run.strikethrough = run.strikethrough.filter(|v| *v != base.strikethrough);
            if run.is_plain() {
                continue;
            }
            // `start` and `end` are at most `u32::MAX`: both come from `u32` fields or
            // from an earlier end, clipped to the text.
            let (Ok(start32), Ok(len32)) = (u32::try_from(start), u32::try_from(end - start))
            else {
                continue;
            };
            if let Some(last) = out.last_mut()
                && out_end == start
                && last.same_overrides(&run)
                && let Some(merged) = last.len.checked_add(len32)
            {
                last.len = merged;
            } else {
                run.start = start32;
                run.len = len32;
                out.push(run);
            }
            out_end = end;
        }
        self.runs = out;
    }
}

/// 1D symbologies.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Symbology1d {
    /// Code 128 (automatic subset).
    Code128,
    /// GS1-128.
    #[serde(rename = "gs1-128")]
    Gs1_128,
    /// EAN-13.
    Ean13,
    /// EAN-8.
    Ean8,
    /// UPC-A.
    UpcA,
    /// UPC-E.
    UpcE,
    /// Code 39.
    Code39,
    /// ITF-14.
    Itf14,
    /// Codabar.
    Codabar,
}

/// Where the human-readable text goes.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HumanReadable {
    /// No text.
    None,
    /// Below the bars.
    #[default]
    Below,
    /// Above the bars.
    Above,
}

/// 1D barcode element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BarcodeElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Symbology.
    pub symbology: Symbology1d,
    /// Data, possibly with `{{variables}}`.
    pub data: String,
    /// Narrow module width.
    pub module_um: Um,
    /// Bar height.
    pub height_um: Um,
    /// Human-readable text.
    #[serde(default)]
    pub human_readable: HumanReadable,
    /// Add a check digit where optional.
    #[serde(default)]
    pub check_digit: bool,
    /// Encode as GS1 (application identifiers).
    #[serde(default)]
    pub gs1: bool,
}

/// QR error correction levels. `M` is the default; `L` gives the smallest symbol
/// (largest modules for a dense payload) but scans less reliably, so a render at
/// `L` carries a warning.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Ecc {
    /// Low (~7 %): smallest symbol, least tolerant of dirt and printer dot gain.
    L,
    /// Medium (~15 %).
    #[default]
    M,
    /// Quartile (~25 %).
    Q,
    /// High (~30 %).
    H,
}

/// Smallest allowed QR module size: the hard floor that keeps a 600 dpi 3-dot
/// module (127 µm) from passing as a scannable symbol. It matches the fit API's
/// default of 400 µm; `QrElement.min_module_um` is a required field.
pub const QR_MIN_MODULE_UM: i32 = 400;

/// Raise every QR element's module size to the floor (nested groups included).
fn clamp_qr_floor(elements: &mut [Element]) {
    for element in elements {
        match element {
            Element::Qr(qr) => {
                qr.min_module_um = Um(qr.min_module_um.0.max(QR_MIN_MODULE_UM));
            }
            Element::Group(group) => clamp_qr_floor(&mut group.children),
            _ => {}
        }
    }
}

/// QR element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Structured payload, defined by `reyin-qr`.
    pub payload: serde_json::Value,
    /// Error correction (minimum M).
    #[serde(default)]
    pub ecc: Ecc,
    /// Smallest module size allowed; at least QR_MIN_MODULE_UM (400 µm).
    pub min_module_um: Um,
    /// Pinned version 1..=40; `None` = automatic.
    #[serde(default)]
    pub version: Option<u8>,
    /// Centre logo asset (`sha256:…`).
    #[serde(default)]
    pub logo: Option<String>,
}

/// 2D symbologies other than QR.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Matrix2dSymbology {
    /// Data Matrix.
    Datamatrix,
    /// PDF417.
    Pdf417,
    /// Aztec.
    Aztec,
}

/// Data Matrix, PDF417 or Aztec element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Matrix2dElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Symbology.
    pub symbology: Matrix2dSymbology,
    /// Data.
    pub data: String,
    /// Module size.
    pub module_um: Um,
    /// Symbology-specific options.
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
}

/// How an image fits its frame.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageFit {
    /// Fit inside, keep proportions.
    #[default]
    Contain,
    /// Fill, crop.
    Cover,
    /// Stretch.
    Stretch,
}

/// Image element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Asset reference `sha256:{hex}`.
    pub source: String,
    /// Fit.
    #[serde(default)]
    pub fit: ImageFit,
    /// Dithering; `None` = chosen by the renderer.
    #[serde(default)]
    pub dither: Option<Dither>,
    /// Threshold for line art (0..=255).
    #[serde(default)]
    pub threshold: Option<u8>,
}

/// Line element; the end point is relative to the frame origin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// End x, relative.
    pub x2: Um,
    /// End y, relative.
    pub y2: Um,
    /// Thickness.
    pub thickness_um: Um,
}

/// Fill of shapes.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Fill {
    /// Outline only.
    #[default]
    None,
    /// Solid black.
    Black,
    /// Hatched.
    Hatch,
}

/// Rectangle element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RectElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Stroke width.
    pub stroke_um: Um,
    /// Fill.
    #[serde(default)]
    pub fill: Fill,
    /// Corner radius.
    #[serde(default)]
    pub corner_radius_um: Um,
}

/// Ellipse element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EllipseElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Stroke width.
    pub stroke_um: Um,
    /// Fill.
    #[serde(default)]
    pub fill: Fill,
}

/// Date element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Unicode TR35 pattern, for example `dd/MM/yyyy`.
    pub format: String,
    /// Offset such as `+3d`.
    #[serde(default)]
    pub offset: Option<String>,
    /// IANA time zone name; `None` = the host's.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Text style.
    #[serde(default)]
    pub style: TextStyle,
}

/// Counter element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CounterElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Counter name (shared across devices through the hub).
    pub name: String,
    /// First value.
    pub start: i64,
    /// Increment.
    pub step: i64,
    /// Zero-padding width.
    #[serde(default)]
    pub pad: u8,
    /// Text before the number.
    #[serde(default)]
    pub prefix: String,
    /// Text after the number.
    #[serde(default)]
    pub suffix: String,
    /// Text style.
    #[serde(default)]
    pub style: TextStyle,
}

/// Text style for elements that render text but are not text elements.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextStyle {
    /// Font family.
    #[serde(default)]
    pub font: Option<String>,
    /// Size in points.
    #[serde(default = "default_size_pt")]
    pub size_pt: f32,
    /// Weight.
    #[serde(default = "default_weight")]
    pub weight: u16,
    /// Alignment.
    #[serde(default)]
    pub align: HAlign,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: None,
            size_pt: default_size_pt(),
            weight: default_weight(),
            align: HAlign::Left,
        }
    }
}

/// One table cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableCell {
    /// Text, possibly with `{{variables}}`.
    pub text: String,
    /// Style.
    #[serde(default)]
    pub style: TextStyle,
    /// Vertical alignment in the cell.
    #[serde(default)]
    pub valign: VAlign,
    /// How text fits the cell.
    #[serde(default)]
    pub fit: TextFit,
    /// White on black.
    #[serde(default)]
    pub invert: bool,
}

/// Table element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Column widths.
    pub columns: Vec<Um>,
    /// Rows of cells.
    pub rows: Vec<Vec<TableCell>>,
    /// Draw borders.
    #[serde(default)]
    pub borders: bool,
}

/// Group element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupElement {
    /// Placement.
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Children, positioned relative to the group frame.
    pub children: Vec<Element>,
}

/// Raw passthrough element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawElement {
    /// Placement (for previews only).
    #[serde(flatten)]
    pub common: ElementCommon,
    /// Language of the commands.
    pub language: Language,
    /// The commands.
    pub data: String,
}

/// Limits applied when checking a document from an untrusted source.
pub const MAX_ELEMENTS: usize = 2_000;
/// Maximum nesting depth of groups.
pub const MAX_GROUP_DEPTH: usize = 8;

/// Deepest JSON nesting accepted for a label document. Each group level adds two
/// levels (the element object and its `children` array); this leaves room for
/// [`MAX_GROUP_DEPTH`] groups plus the document, table and style objects.
pub const MAX_JSON_DEPTH: usize = 2 * MAX_GROUP_DEPTH + 16;

/// Error from [`LabelDocument::from_json_slice`] and [`LabelDocument::from_json_value`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LabelParseError {
    /// The JSON nests deeper than [`MAX_JSON_DEPTH`].
    #[error("label JSON nests deeper than {MAX_JSON_DEPTH} levels")]
    TooDeep,
    /// Not valid JSON, or not a label document.
    #[error("invalid label document: {0}")]
    Invalid(#[from] serde_json::Error),
}

/// Whether a JSON value nests deeper than [`MAX_JSON_DEPTH`], computed without
/// recursion. A reader that takes a key out of a label file before parsing the rest runs
/// this on the whole file first, so no part of it escapes the limit.
pub fn json_too_deep(v: &serde_json::Value) -> bool {
    json_depth_exceeds(v, MAX_JSON_DEPTH)
}

/// Depth of a JSON value, computed without recursion; stops early past `limit`.
fn json_depth_exceeds(v: &serde_json::Value, limit: usize) -> bool {
    let mut stack = vec![(v, 1usize)];
    while let Some((v, d)) = stack.pop() {
        let children: Box<dyn Iterator<Item = &serde_json::Value>> = match v {
            serde_json::Value::Array(a) => Box::new(a.iter()),
            serde_json::Value::Object(o) => Box::new(o.values()),
            _ => continue,
        };
        if d > limit {
            return true;
        }
        stack.extend(children.map(|c| (c, d + 1)));
    }
    false
}

/// The format features an element tree uses that need a newer schema version.
#[derive(Copy, Clone, Default)]
struct ElementFeatures {
    /// A text element is underlined or struck through.
    decorations: bool,
    /// A text element has styled runs.
    runs: bool,
}

/// Which versioned features the elements use (groups searched to the depth limit).
fn element_features(elements: &[Element]) -> ElementFeatures {
    fn walk(elements: &[Element], depth: usize, found: &mut ElementFeatures) {
        if depth > MAX_GROUP_DEPTH {
            return;
        }
        for element in elements {
            match element {
                Element::Text(text) => {
                    found.decorations |= text.underline || text.strikethrough;
                    found.runs |= !text.runs.is_empty();
                }
                Element::Group(group) => walk(&group.children, depth + 1, found),
                _ => {}
            }
        }
    }
    let mut found = ElementFeatures::default();
    walk(elements, 0, &mut found);
    found
}

/// Drop a JSON value without recursion (the default drop recurses once per level).
fn drop_flat(v: serde_json::Value) {
    let mut stack = vec![v];
    while let Some(mut v) = stack.pop() {
        match &mut v {
            serde_json::Value::Array(a) => stack.append(a),
            serde_json::Value::Object(o) => {
                stack.extend(std::mem::take(o).into_iter().map(|(_, c)| c));
            }
            _ => {}
        }
    }
}

impl LabelDocument {
    /// Parse `label.json` from untrusted bytes, with a nesting limit.
    ///
    /// Use this (or [`Self::from_json_value`]) rather than deserializing
    /// `LabelDocument` directly: `Element` is an internally tagged enum, so a generic
    /// deserializer recurses once per nesting level with no limit of its own, and
    /// deep input can exhaust the stack or take quadratic time. Call
    /// [`Self::validate`] afterwards for the structural rules.
    pub fn from_json_slice(bytes: &[u8]) -> Result<Self, LabelParseError> {
        // serde_json stops at 128 levels while building the value, so this is bounded.
        let v: serde_json::Value = serde_json::from_slice(bytes)?;
        Self::from_json_value(v)
    }

    /// Parse a label document from an already-built JSON value, with a nesting limit.
    ///
    /// The value's own nesting is not limited by `serde_json`, so a value built
    /// elsewhere (for example from a binding) is checked first, without recursion.
    pub fn from_json_value(v: serde_json::Value) -> Result<Self, LabelParseError> {
        if json_depth_exceeds(&v, MAX_JSON_DEPTH) {
            drop_flat(v);
            return Err(LabelParseError::TooDeep);
        }
        let mut doc: Self = serde_json::from_value(v)?;
        // Migration: documents saved before the 400 µm floor existed keep
        // opening. A below-floor value is raised to the floor in memory, so the
        // loaded document is valid and a re-save writes the migrated value.
        clamp_qr_floor(&mut doc.elements);
        Ok(doc)
    }

    /// The minimum readable revision for the supplied element tree.
    pub fn required_element_schema_version(elements: &[Element]) -> u16 {
        let features = element_features(elements);
        if features.runs {
            TEXT_RUNS_SCHEMA_VERSION
        } else if features.decorations {
            TEXT_DECORATION_SCHEMA_VERSION
        } else {
            1
        }
    }

    /// The lowest revision this document needs: the one its elements need, and at least
    /// [`EMBEDDED_IMAGE_SCHEMA_VERSION`] when it embeds images. A writer uses it so a label
    /// that does not use a newer addition stays readable by older readers.
    pub fn required_schema_version(&self) -> u16 {
        let images = if self.meta.images.is_empty() {
            1
        } else {
            EMBEDDED_IMAGE_SCHEMA_VERSION
        };
        Self::required_element_schema_version(&self.elements).max(images)
    }

    /// Structural problems (empty when valid): schema version, element id uniqueness,
    /// variable keys, group depth, element count and styled text runs.
    pub fn validate(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Err(problem) = decode_embedded_images(&self.meta.images) {
            out.push(problem.into());
        }
        if self.schema_version == 0 || self.schema_version > LABEL_SCHEMA_VERSION {
            out.push(format!(
                "unsupported schemaVersion {} (this build reads up to {})",
                self.schema_version, LABEL_SCHEMA_VERSION
            ));
        }
        if !self.meta.images.is_empty() && self.schema_version < EMBEDDED_IMAGE_SCHEMA_VERSION {
            out.push("embedded images require schemaVersion 2".into());
        }
        // One message per feature, each against the version that feature needs.
        let features = element_features(&self.elements);
        if features.decorations && self.schema_version < TEXT_DECORATION_SCHEMA_VERSION {
            out.push(format!(
                "text decorations require schemaVersion {TEXT_DECORATION_SCHEMA_VERSION}"
            ));
        }
        if features.runs && self.schema_version < TEXT_RUNS_SCHEMA_VERSION {
            out.push(format!(
                "styled text runs require schemaVersion {TEXT_RUNS_SCHEMA_VERSION}"
            ));
        }
        let mut ids = std::collections::HashSet::new();
        let mut count = 0usize;
        fn walk<'a>(
            els: &'a [Element],
            depth: usize,
            ids: &mut std::collections::HashSet<&'a str>,
            count: &mut usize,
            out: &mut Vec<String>,
        ) {
            if depth > MAX_GROUP_DEPTH {
                out.push(format!("groups nested deeper than {MAX_GROUP_DEPTH}"));
                return;
            }
            for e in els {
                *count += 1;
                let id = e.common().id.as_str();
                if id.is_empty() {
                    out.push("element with an empty id".into());
                } else if !ids.insert(id) {
                    out.push(format!("duplicate element id `{id}`"));
                }
                if let Element::Qr(qr) = e
                    && qr.min_module_um.0 < QR_MIN_MODULE_UM
                {
                    out.push(format!(
                        "QR element `{id}`: minModuleUm {} is below the {QR_MIN_MODULE_UM} µm floor",
                        qr.min_module_um.0
                    ));
                }
                if let Element::Text(text) = e
                    && let Err(problem) = text.validate_runs()
                {
                    out.push(format!("text element `{id}`: {problem}"));
                }
                if let Element::Group(g) = e {
                    walk(&g.children, depth + 1, ids, count, out);
                }
            }
        }
        walk(&self.elements, 0, &mut ids, &mut count, &mut out);
        if count > MAX_ELEMENTS {
            out.push(format!("{count} elements (limit {MAX_ELEMENTS})"));
        }
        let mut keys = std::collections::HashSet::new();
        for v in &self.variables {
            if !VariableDecl::key_is_valid(&v.key) {
                out.push(format!("invalid variable key `{}`", v.key));
            }
            if !keys.insert(v.key.as_str()) {
                out.push(format!("duplicate variable key `{}`", v.key));
            }
            if matches!(v.kind, VariableKind::Secret { .. }) && v.default.is_some() {
                out.push(format!(
                    "secret variable `{}` must not have a default (it would be saved in the file)",
                    v.key
                ));
            }
        }
        if let Some(r) = self.repeat
            && r.across == 0
        {
            out.push("repeat.across must be at least 1".into());
        }
        out
    }

    /// Whether any variable is a secret.
    pub fn has_secrets(&self) -> bool {
        self.variables
            .iter()
            .any(|v| matches!(v.kind, VariableKind::Secret { .. }))
    }
}
