//! The preset library: label sizes and templates to start a label from, and the
//! printer limits used to show only the presets a chosen printer can print.
//!
//! A preset is a whole label document (size, elements, variables) plus sample
//! values for its variables, so it previews as soon as it is chosen. Built-in
//! presets come from blank common roll sizes and `reyin_templates::builtin`;
//! user presets are saved by the user (see [`crate::store`]).

use reyin_model::label::LabelDocument;
use reyin_model::units::Um;
use serde::{Deserialize, Serialize};

use crate::DataRecord;

/// Where a preset comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PresetSource {
    /// An empty label of a common roll size.
    Blank,
    /// A built-in template (shipping, price, Wi-Fi, ...).
    Template,
    /// Saved by the user.
    User,
}

/// A label to start from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    /// Stable id: `blank:<w>x<l>`, `builtin:<name>` or `user:<n>`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// What it is for.
    pub description: String,
    /// Where it comes from.
    pub source: PresetSource,
    /// The label document (its media size is the preset's size).
    pub document: LabelDocument,
    /// Values for the document's variables, so the preview draws at once.
    #[serde(default)]
    pub sample: DataRecord,
}

impl Preset {
    /// The sample values as a data file for the Batch job: a JSON list of one record, its keys
    /// the document's variable names. `None` when the preset has no sample values (a blank label).
    pub fn sample_data(&self) -> Option<Vec<u8>> {
        if self.sample.is_empty() {
            return None;
        }
        serde_json::to_vec(&[&self.sample]).ok()
    }

    /// Label width in micrometres.
    pub fn width(&self) -> Um {
        self.document.media.size.width
    }

    /// Label length in micrometres (`None` for continuous stock).
    pub fn length(&self) -> Option<Um> {
        self.document.media.size.length
    }

    /// "100 × 150 mm", or "62 mm continuous".
    pub fn size_text(&self) -> String {
        let mm = |um: Um| {
            let v = f64::from(um.0) / 1000.0;
            if v.fract() == 0.0 {
                format!("{v:.0}")
            } else {
                format!("{v:.1}")
            }
        };
        match self.length() {
            Some(l) => format!("{} × {} mm", mm(self.width()), mm(l)),
            None => format!("{} mm continuous", mm(self.width())),
        }
    }

    /// Whether `query` (case-insensitive words) matches the name, description or size.
    pub fn matches(&self, query: &str) -> bool {
        let hay = format!(
            "{} {} {}",
            self.name.to_lowercase(),
            self.description.to_lowercase(),
            self.size_text().to_lowercase()
        );
        query
            .split_whitespace()
            .all(|word| hay.contains(&word.to_lowercase()))
    }
}

/// Common roll sizes (width, length) in millimetres for blank presets.
const BLANK_SIZES: [(i32, i32, &str); 10] = [
    (25, 25, "Small square tag"),
    (40, 30, "Price or shelf tag"),
    (50, 25, "Address or barcode label"),
    (57, 32, "Small product label"),
    (62, 29, "Brother DK address label"),
    (76, 51, "Product label (3 × 2 in)"),
    (100, 50, "Wide product label"),
    (102, 76, "Shipping label (4 × 3 in)"),
    (100, 150, "Shipping label (100 × 150 mm)"),
    (150, 150, "Large square label"),
];

/// An empty die-cut label of `width_mm` × `length_mm`, with a fresh id.
pub fn blank_document(name: &str, width_mm: i32, length_mm: i32) -> Option<LabelDocument> {
    let mut doc = LabelDocument::from_json_slice(
        serde_json::json!({
            "schemaVersion": 1,
            "id": "01J8PK2R0V0A1B2C3D4E5FGH6J",
            "name": name,
            "media": {
                "size": {"width": width_mm.checked_mul(1000)?, "length": length_mm.checked_mul(1000)?},
                "kind": "die-cut",
                "dpi": "use-printer"
            },
            "meta": {"created": "2026-01-01T00:00:00Z", "modified": "2026-01-01T00:00:00Z"}
        })
        .to_string()
        .as_bytes(),
    )
    .ok()?;
    doc.id = reyin_model::ids::DocumentId::new();
    Some(doc)
}

/// Payload lengths (bytes) for the dense QR test presets: a short code, then
/// about the size of an RSA-2048 key as base64 DER (1200) and as PEM (1700), up
/// to the most a version-40 code holds at ECC M (2331).
const QR_TEST_LENGTHS: [usize; 6] = [200, 500, 1000, 1200, 1700, 2300];

/// Pseudo-random base64 text of `len` characters (deterministic; not a key).
fn test_payload(len: usize) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15 ^ len as u64;
    (0..len)
        .map(|_| {
            // xorshift64*: enough to look like key material to a QR encoder.
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let r = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
            char::from(ALPHABET[(r >> 58) as usize])
        })
        .collect()
}

/// White space kept on every side of the dense QR test codes.
const QR_TEST_MARGIN_UM: i32 = 8_000;

/// The "Alignment test" labels (100 x 150 mm and 4 x 6 in): a border at the label
/// edge, frames 2 mm and 5 mm inside it, millimetre ticks on all four edges with
/// numbers every 10 mm, corner marks and a QR code centred with a wide margin.
/// Printed, it shows what the printer clips and how far the picture is shifted.
fn alignment_presets() -> Vec<Preset> {
    let sizes = [
        (100_000, 150_000, "100 × 150 mm"),
        (101_600, 152_400, "4 × 6 in"),
    ];
    let mut out = Vec::new();
    for (w, l, size_name) in sizes {
        let Some(mut doc) = blank_document("Alignment test", 1, 1) else {
            continue;
        };
        doc.media.size.width = Um(w);
        doc.media.size.length = Some(Um(l));
        let mut els: Vec<serde_json::Value> = Vec::new();
        let rect = |id: &str, inset: i32, stroke: i32| {
            serde_json::json!({
                "type": "rect", "id": id,
                "frame": {"x": inset, "y": inset, "w": w - 2 * inset, "h": l - 2 * inset},
                "strokeUm": stroke
            })
        };
        els.push(rect("edge", 0, 400));
        els.push(rect("inset-2mm", 2_000, 200));
        els.push(rect("inset-5mm", 5_000, 200));
        let line = |id: String, x: i32, y: i32, x2: i32, y2: i32| {
            serde_json::json!({
                "type": "line", "id": id,
                "frame": {"x": x, "y": y, "w": x2.abs().max(100), "h": y2.abs().max(100)},
                "x2": x2, "y2": y2, "thicknessUm": 150
            })
        };
        let tick_len = |k: i32| match k % 10 {
            0 => 4_000,
            5 => 3_000,
            _ => 2_000,
        };
        for k in 1..=(w / 1000) {
            let (x, len) = (k * 1000, tick_len(k));
            if x < w {
                els.push(line(format!("tick-top-{k}"), x, 0, 0, len));
                els.push(line(format!("tick-bottom-{k}"), x, l - len, 0, len));
            }
        }
        for k in 1..=(l / 1000) {
            let (y, len) = (k * 1000, tick_len(k));
            if y < l {
                els.push(line(format!("tick-left-{k}"), 0, y, len, 0));
                els.push(line(format!("tick-right-{k}"), w - len, y, len, 0));
            }
        }
        let num = |id: String, text: i32, x: i32, y: i32| {
            serde_json::json!({
                "type": "text", "id": id, "text": text.to_string(),
                "frame": {"x": x, "y": y, "w": 10_000, "h": 4_000},
                "sizePt": 6
            })
        };
        let mut k = 20;
        while k * 1000 <= w - 20_000 {
            els.push(num(format!("num-top-{k}"), k, k * 1000 - 1_500, 6_000));
            els.push(num(
                format!("num-bottom-{k}"),
                k,
                k * 1000 - 3_000,
                l - 9_500,
            ));
            k += 10;
        }
        let mut k = 20;
        while k * 1000 <= l - 20_000 {
            els.push(num(format!("num-left-{k}"), k, 5_500, k * 1000 - 2_000));
            els.push(num(
                format!("num-right-{k}"),
                k,
                w - 12_000,
                k * 1000 - 1_700,
            ));
            k += 10;
        }
        // Corner marks: a small cross 10 mm in from each corner.
        for (name, cx, cy) in [
            ("tl", 10_000, 10_000),
            ("tr", w - 10_000, 10_000),
            ("bl", 10_000, l - 10_000),
            ("br", w - 10_000, l - 10_000),
        ] {
            els.push(line(format!("corner-{name}-h"), cx - 3_000, cy, 6_000, 0));
            els.push(line(format!("corner-{name}-v"), cx, cy - 3_000, 0, 6_000));
        }
        let side = 50_000;
        els.push(serde_json::json!({
            "type": "text", "id": "caption",
            "text": format!("ALIGNMENT TEST {size_name}"),
            "frame": {"x": (w - 70_000) / 2, "y": (l - side) / 2 - 12_000, "w": 70_000, "h": 6_000},
            "sizePt": 9, "weight": 700
        }));
        els.push(serde_json::json!({
            "type": "qr", "id": "qr",
            "frame": {"x": (w - side) / 2, "y": (l - side) / 2, "w": side, "h": side},
            "payload": {"format": "text", "text": format!("ALIGNMENT TEST {size_name}")},
            "ecc": "M",
            "minModuleUm": 400
        }));
        let parsed: Option<Vec<_>> = els
            .into_iter()
            .map(|v| serde_json::from_value(v).ok())
            .collect();
        let Some(elements) = parsed else { continue };
        doc.elements = elements;
        out.push(Preset {
            id: format!("alignment:{w}"),
            name: format!("Alignment test ({size_name})"),
            description: "Border, frames 2 and 5 mm inside, millimetre ticks with numbers every 10 mm, corner marks and a centred QR code: print it to see what the printer clips and how far the picture is shifted".to_string(),
            source: PresetSource::Template,
            document: doc,
            sample: DataRecord::new(),
        });
    }
    out
}

/// Dense QR test labels (100 x 150 mm and 4 x 6 in) with payloads of increasing
/// length at ECC M and ECC L, to check which ones print and scan on a given printer.
fn qr_test_presets() -> Vec<Preset> {
    let sizes = [
        (100_000, 150_000, "100 × 150 mm"),
        (101_600, 152_400, "4 × 6 in"),
    ];
    let mut out = Vec::new();
    for (w, l, size_name) in sizes {
        for (ecc, ecc_id) in [("M", "m"), ("L", "l")] {
            for len in QR_TEST_LENGTHS {
                let Some(mut doc) = blank_document(&format!("QR test {len} bytes"), 1, 1) else {
                    continue;
                };
                doc.media.size.width = Um(w);
                doc.media.size.length = Some(Um(l));
                // At least 8 mm of white on every side: a code near the edge can be
                // clipped by a printer that prints the picture slightly off-centre.
                let side = w - 2 * QR_TEST_MARGIN_UM;
                let caption = serde_json::json!({
                    "type": "text", "id": "caption",
                    "text": format!("QR test: {len} bytes, ECC {ecc}, {size_name}"),
                    "frame": {"x": QR_TEST_MARGIN_UM, "y": QR_TEST_MARGIN_UM, "w": side, "h": 6000}
                });
                let qr = serde_json::json!({
                    "type": "qr", "id": "qr",
                    "frame": {"x": QR_TEST_MARGIN_UM, "y": QR_TEST_MARGIN_UM + 8_000, "w": side, "h": side},
                    "payload": {"format": "text", "text": test_payload(len)},
                    "ecc": ecc,
                    "minModuleUm": 400
                });
                let (Ok(caption), Ok(qr)) =
                    (serde_json::from_value(caption), serde_json::from_value(qr))
                else {
                    continue;
                };
                doc.elements = vec![caption, qr];
                out.push(Preset {
                id: format!("qr-test:{len}-{ecc_id}-{w}"),
                name: format!("QR test {len} bytes, ECC {ecc} ({size_name})"),
                description: if ecc == "L" {
                    "Dense QR code at the lowest error correction (largest modules): to check what your printer can print and a phone can scan"
                } else {
                    "Dense QR code to check what your printer can print and a phone can scan"
                }
                .to_string(),
                source: PresetSource::Template,
                document: doc,
                sample: DataRecord::new(),
            });
            }
        }
    }
    out
}

/// Labels for cryptographic keys, laid out as a recovery sheet and an SSH key label:
/// a small heading in capitals over a rule, the key's name in bold, its facts in a
/// monospaced line, a short warning, the key as a centred QR code and how to bring it
/// back. They follow what printed and scanned on a 203 dpi thermal printer: error
/// correction L (the largest modules for the content), modules of at least 0.4 mm and
/// at least 8 mm of white beside the code on the large labels. The sample values are
/// made-up text, not keys. A private key printed on a label is as sensitive as the
/// key file.
fn key_presets() -> Vec<Preset> {
    const MONO: &str = "Noto Sans Mono";
    let ssh = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEexampleEXAMPLEexampleEXAMPLEexample00 user@example";
    let fingerprint = "SHA256:EXAMPLEexampleEXAMPLEexampleEXAMPLEexample0";
    // (id, text, frame x, y, w, h, size in points, bold, fit)
    #[allow(clippy::too_many_arguments)]
    fn text(
        id: &str,
        s: &str,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        size: f32,
        bold: bool,
        fit: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "type": "text", "id": id, "text": s, "font": MONO, "sizePt": size,
            "weight": if bold { 700 } else { 400 }, "fit": fit,
            "frame": {"x": x, "y": y, "w": w, "h": h}
        })
    }
    let rule = |x: i32, y: i32, w: i32| {
        serde_json::json!({
            "type": "line", "id": "rule",
            "frame": {"x": x, "y": y, "w": w, "h": 100},
            "x2": w, "y2": 0, "thicknessUm": 200
        })
    };
    let qr = |x: i32, y: i32, side: i32, payload: &str| {
        serde_json::json!({
            "type": "qr", "id": "key-qr",
            "frame": {"x": x, "y": y, "w": side, "h": side},
            "payload": {"format": "text", "text": payload},
            "ecc": "L", "minModuleUm": 400
        })
    };
    let name_var = serde_json::json!({"key": "key_name", "kind": {"type": "text", "maxLen": 60}, "label": "Key name or owner", "required": true});
    let type_var = serde_json::json!({"key": "key_type", "kind": {"type": "text", "maxLen": 30}, "label": "Key type (for example Ed25519)", "required": false});
    let date_var = serde_json::json!({"key": "printed", "kind": {"type": "date", "rule": "today"}, "label": "Date printed", "required": false});
    let meta =
        "{{#if key_type}}Type: {{key_type}}   {{/if}}Printed: {{date printed \"yyyy-MM-dd\"}}";

    let mut out = Vec::new();
    let mut push = |id: &str,
                    name: &str,
                    description: &str,
                    (w, l): (i32, i32),
                    variables: serde_json::Value,
                    elements: Vec<serde_json::Value>,
                    key_text: &str| {
        let Some(mut doc) = blank_document(name, 1, 1) else {
            return;
        };
        doc.media.size.width = Um(w);
        doc.media.size.length = Some(Um(l));
        let (Ok(variables), Ok(elements)) = (
            serde_json::from_value(variables),
            serde_json::from_value(serde_json::Value::Array(elements)),
        ) else {
            return;
        };
        doc.variables = variables;
        doc.elements = elements;
        let mut sample = DataRecord::new();
        sample.insert("key_name".into(), "example key".into());
        sample.insert("key_type".into(), "Ed25519".into());
        sample.insert("fingerprint".into(), fingerprint.into());
        if !key_text.is_empty() {
            sample.insert("key_text".into(), key_text.into());
        }
        out.push(Preset {
            id: id.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            source: PresetSource::Template,
            document: doc,
            sample,
        });
    };

    // The two 100 x 150 mm cards (the size of a recovery sheet).
    for (id, name, description, heading, warning, footer, private, sample) in [
        (
            "key:public-100x150",
            "Public key (100 × 150 mm)",
            "A public key as a QR code with its name, type, date and fingerprint: keys up to about 2,900 characters",
            "PUBLIC KEY",
            "Safe to share. Others use it to check your signatures, or to send you encrypted data if the key type supports it.",
            "To use it: scan the code, save the text as the key file and check the fingerprint (if printed).",
            false,
            test_payload(1200),
        ),
        (
            "key:private-100x150",
            "Private key backup (100 × 150 mm)",
            "A paper backup of a private key as a QR code (up to about 2,900 characters). Anyone who scans it has the key: keep it sealed, offline and locked away. The code has little tolerance for scuffs, so protect the label",
            "PRIVATE KEY · KEEP SECRET",
            "Anyone with this code has your key. Keep it like cash: sealed, offline, away from the computer.",
            "To restore: scan the code on an offline device, save the text as the key file, then check its fingerprint if one is printed.",
            true,
            test_payload(1700),
        ),
    ] {
        let (w, l, m) = (100_000, 150_000, 6_000);
        let tw = w - 2 * m;
        let side = w - 2 * QR_TEST_MARGIN_UM;
        let qy = 34_000;
        let elements = vec![
            text("heading", heading, m, m, tw, 4_000, 7.5, true, "shrink"),
            rule(m, m + 4_800, tw),
            text(
                "name",
                "{{key_name}}",
                m,
                m + 6_500,
                tw,
                6_000,
                11.0,
                true,
                "shrink",
            ),
            text("meta", meta, m, m + 13_000, tw, 4_000, 8.0, false, "shrink"),
            text(
                "warning",
                warning,
                m,
                m + 17_500,
                tw,
                7_500,
                6.2,
                false,
                "wrap",
            ),
            qr(QR_TEST_MARGIN_UM, qy, side, "{{key_text}}"),
            text(
                "fingerprint",
                "{{#if fingerprint}}Fingerprint: {{fingerprint}}{{/if}}",
                m,
                qy + side + 2_000,
                tw,
                7_000,
                6.5,
                true,
                "wrap",
            ),
            text(
                "footer",
                footer,
                m,
                l - m - 7_000,
                tw,
                7_000,
                6.0,
                false,
                "wrap",
            ),
        ];
        let variables = serde_json::json!([
            name_var,
            type_var,
            date_var,
            {"key": "fingerprint", "kind": {"type": "text", "maxLen": 100}, "label": "Fingerprint", "required": false},
            {"key": "key_text", "kind": if private { serde_json::json!({"type": "secret", "multiline": true}) } else { serde_json::json!({"type": "text"}) },
             "label": if private { "Private key (not saved with the label)" } else { "Key text" }, "required": true}
        ]);
        push(id, name, description, (w, l), variables, elements, &sample);
    }

    // SSH public key, 62 x 62 mm: heading, name, the code centred below.
    {
        let (w, l, m) = (62_000, 62_000, 4_000);
        let tw = w - 2 * m;
        let qy = m + 12_000;
        let side = (l - m - qy).min(tw);
        let elements = vec![
            text(
                "heading",
                "SSH PUBLIC KEY",
                m,
                m,
                tw,
                3_500,
                6.5,
                true,
                "shrink",
            ),
            rule(m, m + 4_200, tw),
            text(
                "name",
                "{{key_name}}",
                m,
                m + 5_500,
                tw,
                5_000,
                9.0,
                true,
                "shrink",
            ),
            qr((w - side) / 2, qy, side, "{{key_text}}"),
        ];
        let variables = serde_json::json!([
            name_var,
            {"key": "key_text", "kind": {"type": "text"}, "label": "Key text (one line of authorized_keys)", "required": true}
        ]);
        push(
            "key:ssh-62x62",
            "SSH public key (62 × 62 mm)",
            "A short public key (Ed25519, up to about 150 characters) for a device or a server",
            (w, l),
            variables,
            elements,
            ssh,
        );
    }

    // Key fingerprint, 62 x 40 mm: heading across, name and fingerprint at the left,
    // the code (of the fingerprint) at the right.
    {
        let (w, l, m) = (62_000, 40_000, 3_000);
        let tw = w - 2 * m;
        let qy = m + 5_500;
        let side = l - m - qy;
        let qx = w - m - side;
        let left = qx - m - 1_500;
        let elements = vec![
            text(
                "heading",
                "KEY FINGERPRINT",
                m,
                m,
                tw,
                3_500,
                6.5,
                true,
                "shrink",
            ),
            rule(m, m + 4_200, tw),
            text(
                "name",
                "{{key_name}}",
                m,
                qy,
                left,
                4_000,
                7.5,
                true,
                "shrink",
            ),
            text(
                "fingerprint",
                "{{fingerprint}}",
                m,
                qy + 5_000,
                left,
                side - 5_000,
                6.0,
                false,
                "wrap",
            ),
            qr(qx, qy, side, "{{fingerprint}}"),
        ];
        let variables = serde_json::json!([
            name_var,
            {"key": "fingerprint", "kind": {"type": "text", "maxLen": 60}, "label": "Fingerprint (up to 60 characters)", "required": true}
        ]);
        push(
            "key:fingerprint-62x40",
            "Key fingerprint (62 × 40 mm)",
            "The fingerprint of a key as text and a QR code, to check a key by eye or by scan",
            (w, l),
            variables,
            elements,
            "",
        );
    }
    out
}

/// The built-in presets: blank common sizes, dense QR tests, then the built-in
/// templates.
pub fn builtin_presets() -> Vec<Preset> {
    let mut out: Vec<Preset> = BLANK_SIZES
        .iter()
        .filter_map(|&(w, l, what)| {
            Some(Preset {
                id: format!("blank:{w}x{l}"),
                name: format!("Blank {w} × {l} mm"),
                description: what.to_string(),
                source: PresetSource::Blank,
                document: blank_document(&format!("Label {w} × {l} mm"), w, l)?,
                sample: DataRecord::new(),
            })
        })
        .collect();
    out.extend(alignment_presets());
    out.extend(qr_test_presets());
    out.extend(key_presets());
    for info in reyin_templates::builtin::list() {
        let Some(document) = reyin_templates::builtin::get(info.id) else {
            continue;
        };
        out.push(Preset {
            id: info.id.to_string(),
            name: info.name.to_string(),
            description: info.description.to_string(),
            source: PresetSource::Template,
            document,
            sample: reyin_templates::builtin::sample(info.id).unwrap_or_default(),
        });
    }
    out
}

/// The built-in presets that have sample data, which "Try with sample data" offers, in catalogue
/// order. The page names one by its index in this list.
pub fn sample_presets() -> Vec<Preset> {
    let mut presets = builtin_presets();
    presets.retain(|preset| !preset.sample.is_empty());
    presets
}

/// What a printer can print, for filtering presets.
#[derive(Clone, Debug, PartialEq)]
pub struct PrinterLimits {
    /// Device profile id.
    pub id: String,
    /// "Vendor Model".
    pub name: String,
    /// Widest label the head covers, in micrometres.
    pub max_width: Um,
    /// Shortest label.
    pub min_length: Um,
    /// Longest label.
    pub max_length: Um,
    /// Default resolution (dots per inch, horizontal).
    pub dpi: u16,
}

impl PrinterLimits {
    /// The widest stock (liner included) a printer with this head takes: the
    /// printable width plus 20 %. A 62 mm Brother DK roll runs on a 61 mm head, a
    /// 57 mm roll on a 48 mm (58 mm class) printer, but 62 mm does not.
    pub fn max_stock_width(&self) -> Um {
        Um((i64::from(self.max_width.0) * 6 / 5).min(i64::from(i32::MAX)) as i32)
    }

    /// Whether the printer can print `preset`: the stock fits (see
    /// [`PrinterLimits::max_stock_width`]) and its length is in the printer's
    /// range; continuous presets only need to fit the width. Turning a label 90
    /// degrees is not considered.
    pub fn fits(&self, preset: &Preset) -> bool {
        preset.width() <= self.max_stock_width()
            && preset
                .length()
                .is_none_or(|l| l >= self.min_length && l <= self.max_length)
    }
}

/// The printers in the built-in catalog, sorted by name.
pub fn printers() -> Vec<PrinterLimits> {
    let mut out: Vec<PrinterLimits> = reyin_profiles::Catalog::builtin()
        .devices()
        .filter_map(|p| {
            let dpi = p.media.resolutions.first()?.x;
            if dpi == 0 {
                return None;
            }
            let max_width = (i64::from(p.media.max_width_dots) * 25_400 / i64::from(dpi))
                .min(i64::from(i32::MAX));
            Some(PrinterLimits {
                id: p.id.clone(),
                name: format!("{} {}", p.vendor, p.model),
                max_width: Um(max_width as i32),
                min_length: p.media.min_length,
                max_length: p.media.max_length,
                dpi,
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The presets matching `query` that `printer` (if any) can print, in order.
pub fn filter<'a>(
    presets: &'a [Preset],
    printer: Option<&PrinterLimits>,
    query: &str,
) -> Vec<&'a Preset> {
    presets
        .iter()
        .filter(|p| printer.is_none_or(|pr| pr.fits(p)))
        .filter(|p| p.matches(query))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_include_blanks_and_templates_and_all_preview() {
        let presets = builtin_presets();
        assert!(presets.iter().any(|p| p.source == PresetSource::Blank));
        assert!(presets.iter().any(|p| p.source == PresetSource::Template));
        // Every preset resolves with its sample data, so choosing one draws at once.
        for p in &presets {
            let mut editor = crate::Editor::new(p.document.clone());
            for (k, v) in &p.sample {
                editor
                    .apply(crate::Command::SetVariable {
                        name: k.clone(),
                        value: Some(v.clone()),
                    })
                    .expect("set sample value");
            }
            editor
                .resolve(&DataRecord::new())
                .unwrap_or_else(|e| panic!("{} does not resolve: {e}", p.id));
        }
        // Ids are unique.
        let mut ids: Vec<_> = presets.iter().map(|p| p.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), presets.len());
    }

    #[test]
    fn a_printer_shows_only_presets_that_fit_its_head() {
        let presets = builtin_presets();
        let narrow = PrinterLimits {
            id: "narrow".into(),
            name: "Narrow".into(),
            max_width: Um(56_000),
            min_length: Um(6_000),
            max_length: Um(1_000_000),
            dpi: 203,
        };
        let shown = filter(&presets, Some(&narrow), "");
        assert!(!shown.is_empty());
        assert!(shown.iter().all(|p| p.width() <= narrow.max_stock_width()));
        assert!(!shown.iter().any(|p| p.id == "blank:100x150"));
        // No printer: everything.
        assert_eq!(filter(&presets, None, "").len(), presets.len());
    }

    #[test]
    fn stock_wider_than_the_printable_width_still_fits_within_reason() {
        let presets = builtin_presets();
        let by_id = |id: &str| {
            presets
                .iter()
                .find(|p| p.id == id)
                .cloned()
                .expect("preset")
        };
        // Brother QL: 720 dots at 300 dpi = 60.96 mm printable; DK 62 mm stock fits.
        let ql = PrinterLimits {
            id: "ql".into(),
            name: "QL".into(),
            max_width: Um(60_960),
            min_length: Um(6_000),
            max_length: Um(1_000_000),
            dpi: 300,
        };
        assert!(ql.fits(&by_id("blank:62x29")));
        // 58 mm class: 48 mm printable; 57 mm stock fits, 62 mm does not.
        let small = PrinterLimits {
            max_width: Um(48_000),
            ..ql.clone()
        };
        assert!(small.fits(&by_id("blank:57x32")));
        assert!(!small.fits(&by_id("blank:62x29")));
    }

    #[test]
    fn key_presets_exist_parse_and_use_the_proven_qr_settings() {
        use reyin_model::label::{Ecc, Element};
        let keys: Vec<_> = builtin_presets()
            .into_iter()
            .filter(|p| p.id.starts_with("key:"))
            .collect();
        assert_eq!(keys.len(), 4, "all four key labels parse");
        for p in &keys {
            assert!(
                p.document.validate().is_empty(),
                "{}: {:?}",
                p.id,
                p.document.validate()
            );
            let qr = p
                .document
                .elements
                .iter()
                .find_map(|e| {
                    if let Element::Qr(q) = e {
                        Some(q)
                    } else {
                        None
                    }
                })
                .expect("a QR code");
            assert_eq!(qr.ecc, Ecc::L, "{}: largest modules", p.id);
            assert!(qr.min_module_um.0 >= 400);
            let (w, l) = (p.width().0, p.length().expect("length").0);
            let f = qr.common.frame;
            assert_eq!(f.w, f.h);
            let edge =
                f.x.0
                    .min(f.y.0)
                    .min(w - f.x.0 - f.w.0)
                    .min(l - f.y.0 - f.h.0);
            assert!(edge >= 2_500, "{}: {edge} um from the edge", p.id);
            assert!(p.sample.contains_key("fingerprint"));
        }
    }

    #[test]
    fn private_key_card_has_multiline_and_keeps_the_proven_qr_level() {
        use reyin_model::label::{Ecc, Element, VariableKind};
        let preset = builtin_presets()
            .into_iter()
            .find(|p| p.id == "key:private-100x150")
            .expect("the private key card");
        let var = preset
            .document
            .variables
            .iter()
            .find(|v| v.key == "key_text")
            .expect("key_text");
        assert!(
            matches!(var.kind, VariableKind::Secret { multiline: true }),
            "a private key file has several lines"
        );
        // The other three key cards read their key as plain text.
        for p in builtin_presets()
            .into_iter()
            .filter(|p| p.id.starts_with("key:") && p.id != "key:private-100x150")
        {
            let v = p.document.variables.iter().find(|v| v.key == "key_text");
            assert!(
                v.is_none_or(|v| !matches!(v.kind, VariableKind::Secret { .. })),
                "{}",
                p.id
            );
        }
        // Level M is not set here: the proven settings stay (LP-843 asks the planner to pick M when
        // the payload fits; a fixed template cannot, so it is reported, not guessed).
        let ecc = preset.document.elements.iter().find_map(|e| match e {
            Element::Qr(q) => Some(q.ecc),
            _ => None,
        });
        assert_eq!(ecc, Some(Ecc::L));
    }

    #[test]
    fn qr_test_presets_cover_every_length_and_size_with_exact_payloads() {
        let presets = builtin_presets();
        let tests: Vec<_> = presets
            .iter()
            .filter(|p| p.id.starts_with("qr-test:"))
            .collect();
        assert_eq!(tests.len(), 4 * QR_TEST_LENGTHS.len());
        for len in QR_TEST_LENGTHS {
            for (ecc, id) in [
                (reyin_model::label::Ecc::M, "m"),
                (reyin_model::label::Ecc::L, "l"),
            ] {
                for w in [100_000, 101_600] {
                    let p = tests
                        .iter()
                        .find(|p| p.id == format!("qr-test:{len}-{id}-{w}"))
                        .expect("preset");
                    let Some(reyin_model::label::Element::Qr(q)) = p.document.elements.get(1)
                    else {
                        panic!("second element is the QR code");
                    };
                    assert_eq!(q.payload["text"].as_str().map(str::len), Some(len));
                    assert_eq!(q.ecc, ecc);
                }
            }
        }
        assert!(filter(&presets, None, "QR test 1700").len() >= 2);
    }

    #[test]
    fn search_matches_name_description_and_size() {
        let presets = builtin_presets();
        let hits = filter(&presets, None, "100 × 150");
        assert!(hits.iter().any(|p| p.id == "blank:100x150"));
        assert!(filter(&presets, None, "SHIPPING").len() >= 2);
        assert!(filter(&presets, None, "no such preset zzz").is_empty());
    }

    #[test]
    fn the_catalog_printers_have_sane_limits() {
        let printers = printers();
        assert!(!printers.is_empty());
        for p in &printers {
            assert!(p.max_width.0 > 10_000, "{} {:?}", p.id, p.max_width);
            assert!(p.dpi >= 100);
        }
    }

    #[test]
    fn the_alignment_test_fits_the_label_and_keeps_the_qr_clear_of_the_edge() {
        use reyin_model::label::Element;
        let presets = builtin_presets();
        let mut seen = 0;
        for p in presets.iter().filter(|p| p.id.starts_with("alignment:")) {
            seen += 1;
            let (w, l) = (p.width().0, p.length().expect("length").0);
            let mut ids = std::collections::HashSet::new();
            for e in &p.document.elements {
                assert!(
                    ids.insert(e.common().id.clone()),
                    "unique {}",
                    e.common().id
                );
                let f = e.common().frame;
                assert!(f.x.0 >= 0 && f.y.0 >= 0, "{}", e.common().id);
                assert!(
                    f.x.0 + f.w.0 <= w + 1000 && f.y.0 + f.h.0 <= l + 1000,
                    "{}",
                    e.common().id
                );
            }
            assert!(p.document.elements.len() < 800);
            let Some(Element::Qr(q)) = p
                .document
                .elements
                .iter()
                .find(|e| matches!(e, Element::Qr(_)))
            else {
                panic!("a QR code")
            };
            let f = q.common.frame;
            for margin in [f.x.0, f.y.0, w - f.x.0 - f.w.0, l - f.y.0 - f.h.0] {
                assert!(margin >= 10_000, "QR margin {margin}");
            }
        }
        assert_eq!(seen, 2);
    }

    #[test]
    fn dense_qr_tests_keep_eight_millimetres_on_every_side() {
        use reyin_model::label::Element;
        for p in builtin_presets()
            .iter()
            .filter(|p| p.id.starts_with("qr-test:"))
        {
            let (w, l) = (p.width().0, p.length().expect("length").0);
            let Some(Element::Qr(q)) = p.document.elements.get(1) else {
                panic!("QR")
            };
            let f = q.common.frame;
            for margin in [f.x.0, f.y.0, w - f.x.0 - f.w.0, l - f.y.0 - f.h.0] {
                assert!(margin >= 8_000, "{}: margin {margin}", p.id);
            }
        }
    }

    #[test]
    fn every_qr_test_code_fits_at_common_resolutions() {
        use reyin_model::label::Element;
        use reyin_model::units::Dpi;
        use reyin_qr::{FitRequest, FitResult};
        for p in builtin_presets()
            .iter()
            .filter(|p| p.id.starts_with("qr-test:"))
        {
            let Some(Element::Qr(q)) = p.document.elements.get(1) else {
                panic!("QR")
            };
            let payload: reyin_qr::Payload =
                serde_json::from_value(q.payload.clone()).expect("payload");
            for dpi in [203u16, 300, 600] {
                let data = payload.serialize_bytes();
                let encoded = reyin_qr::EncodedPayload {
                    eci_utf8: !data.is_ascii(),
                    data,
                };
                let area = (
                    reyin_model::units::Dots(q.common.frame.w.to_dots(dpi).0),
                    reyin_model::units::Dots(q.common.frame.h.to_dots(dpi).0),
                );
                let mut req = FitRequest::new(encoded, area, Dpi::square(dpi));
                req.ecc_min = match q.ecc {
                    reyin_model::label::Ecc::L => reyin_qr::Ecc::L,
                    reyin_model::label::Ecc::M => reyin_qr::Ecc::M,
                    reyin_model::label::Ecc::Q => reyin_qr::Ecc::Q,
                    reyin_model::label::Ecc::H => reyin_qr::Ecc::H,
                };
                req.min_module = q.min_module_um;
                req.structured = Some(payload.clone());
                assert!(
                    matches!(reyin_qr::fit(&req), FitResult::Fits { .. }),
                    "{} does not fit at {dpi} dpi",
                    p.id
                );
            }
        }
    }
}
