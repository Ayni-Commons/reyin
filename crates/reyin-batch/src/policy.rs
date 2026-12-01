//! The one control-character policy of a batch, and the structural limits of one record.
//!
//! Applied after the columns are mapped and before the template is resolved. `reyin-data`
//! only flags such characters; this module is the only place in the batch layer that
//! decides what happens to them. Drivers still escape or reject on their own: this is
//! defence in depth, because CR and LF end a command in several printer languages.
//!
//! The rules, for every string in a record (nested strings and object keys included):
//!
//! 1. CRLF and a lone CR become LF.
//! 2. NUL, every other C0 control, DEL and every C1 control (U+0080 to U+009F) make the
//!    row invalid. TAB is allowed everywhere.
//! 3. LF, U+2028 and U+2029 are allowed only in a variable declared multi-line (the
//!    Unicode separators become LF there); in any
//!    other variable they make the row invalid.
//!
//! The functions never put a value into an error: a fault names, at most, the key of the
//! top-level variable it was found in.

use reyin_data::Record;
use reyin_model::label::{MAX_JSON_DEPTH, VariableDecl, VariableKind};
use serde_json::Value;

use crate::ControlCharPolicy;

/// Most values (nodes) in one record, counted over the whole tree. Core refuses a
/// record above the same figure.
pub(crate) const MAX_RECORD_NODES: usize = 65_536;
/// Most top-level entries of one record (core's own bound).
pub(crate) const MAX_RECORD_KEYS: usize = 65_536;

/// Why a record cannot be used. Carries no value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// A forbidden control character; the top-level key when it is a plain variable key.
    Control(Option<String>),
}

/// Which variables may hold line breaks, and which are secret.
#[derive(Debug, Default)]
pub(crate) struct KeyKinds {
    multiline: Vec<String>,
    secret: Vec<String>,
}

impl KeyKinds {
    pub(crate) fn of(decls: &[VariableDecl]) -> Self {
        let mut k = Self::default();
        for d in decls {
            match d.kind {
                VariableKind::Multiline { .. } => k.multiline.push(d.key.clone()),
                VariableKind::Secret { multiline } => {
                    k.secret.push(d.key.clone());
                    // A multi-line key keeps its line feeds; any other Secret refuses them.
                    if multiline {
                        k.multiline.push(d.key.clone());
                    }
                }
                _ => {}
            }
        }
        k
    }

    fn is_multiline(&self, key: &str) -> bool {
        self.multiline.iter().any(|k| k == key)
    }

    /// The keys of the template's Secret variables.
    pub(crate) fn secret_keys(&self) -> &[String] {
        &self.secret
    }
}

/// The result of the shape scan of one record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    /// An upper bound of the serialized size, summed without serializing.
    pub(crate) approx_bytes: usize,
    /// Within the depth, node and key limits.
    pub(crate) ok: bool,
}

/// Measure a record without recursion and without allocating: depth, node count and an
/// upper bound of its size. Stops counting at the first limit it passes.
pub(crate) fn shape(record: &Record) -> Shape {
    let mut bytes = 2usize;
    if record.len() > MAX_RECORD_KEYS {
        return Shape {
            approx_bytes: bytes,
            ok: false,
        };
    }
    let mut nodes = 0usize;
    let mut stack: Vec<(&Value, usize)> = Vec::new();
    for (k, v) in record {
        bytes = bytes
            .saturating_add(k.len().saturating_mul(6))
            .saturating_add(4);
        stack.push((v, 1));
    }
    while let Some((v, depth)) = stack.pop() {
        nodes += 1;
        if depth > MAX_JSON_DEPTH || nodes > MAX_RECORD_NODES {
            return Shape {
                approx_bytes: bytes,
                ok: false,
            };
        }
        match v {
            // A control character expands to six bytes (`\u0000`) when serialized.
            Value::String(s) => bytes = bytes.saturating_add(s.len().saturating_mul(6)),
            Value::Array(a) => {
                // Count before pushing: a huge array is refused without its stack.
                if nodes.saturating_add(a.len()) > MAX_RECORD_NODES {
                    return Shape {
                        approx_bytes: bytes,
                        ok: false,
                    };
                }
                bytes = bytes.saturating_add(2 + a.len());
                stack.extend(a.iter().map(|x| (x, depth + 1)));
            }
            Value::Object(o) => {
                if nodes.saturating_add(o.len()) > MAX_RECORD_NODES {
                    return Shape {
                        approx_bytes: bytes,
                        ok: false,
                    };
                }
                bytes = bytes.saturating_add(2 + o.len());
                for (k, x) in o {
                    bytes = bytes
                        .saturating_add(k.len().saturating_mul(6))
                        .saturating_add(4);
                    stack.push((x, depth + 1));
                }
            }
            _ => bytes = bytes.saturating_add(24),
        }
    }
    Shape {
        approx_bytes: bytes,
        ok: true,
    }
}

fn is_line_separator(c: char) -> bool {
    matches!(c, '\u{2028}' | '\u{2029}')
}

/// Characters that reorder or hide text without printing (bidirectional controls).
/// Refused in untrusted batches; the data layer flags the same class.
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn needs_attention(s: &str) -> bool {
    s.chars()
        .any(|c| (c.is_control() && c != '\t') || is_line_separator(c) || is_bidi_control(c))
}

/// Normalise one string in place and say whether it is acceptable.
///
/// Returns `false` for a forbidden character. With [`ControlCharPolicy::Allow`] (a test
/// build only) it never refuses but still normalises line ends.
fn clean_string(s: &mut String, multiline: bool, policy: ControlCharPolicy, strict: bool) -> bool {
    if !needs_attention(s) {
        return true;
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let c = if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            '\n'
        } else {
            c
        };
        // A Unicode line separator is a line break like LF: kept as LF in a multi-line
        // variable so preview and print agree, refused elsewhere.
        let c = if is_line_separator(c) { '\n' } else { c };
        let allowed = match c {
            '\t' => true,
            '\n' => multiline,
            c if strict && is_bidi_control(c) => false,
            c => !c.is_control(),
        };
        if !allowed && policy == ControlCharPolicy::Reject {
            return false;
        }
        out.push(c);
    }
    *s = out;
    true
}

fn key_is_clean(key: &str) -> bool {
    !key.chars().any(|c| c.is_control() || is_line_separator(c))
}

/// Apply the policy to every string of `record` in place.
///
/// Call [`shape`] first: this walks the tree without recursion but trusts the caller to
/// have bounded it. On a fault the record may be partly normalised and must be dropped.
pub(crate) fn normalise(
    record: &mut Record,
    kinds: &KeyKinds,
    policy: ControlCharPolicy,
    strict: bool,
) -> Result<(), Fault> {
    for (top, value) in record.iter_mut() {
        let multiline = kinds.is_multiline(top);
        let named = VariableDecl::key_is_valid(top).then(|| top.clone());
        let fault = || Fault::Control(named.clone());
        if !key_is_clean(top) && policy == ControlCharPolicy::Reject {
            return Err(Fault::Control(None));
        }
        let mut stack: Vec<&mut Value> = vec![value];
        while let Some(v) = stack.pop() {
            match v {
                Value::String(s) => {
                    if !clean_string(s, multiline, policy, strict) {
                        return Err(fault());
                    }
                }
                Value::Array(a) => stack.extend(a.iter_mut()),
                Value::Object(o) => {
                    if policy == ControlCharPolicy::Reject && !o.keys().all(|k| key_is_clean(k)) {
                        return Err(fault());
                    }
                    stack.extend(o.values_mut());
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rec(v: Value) -> Record {
        v.as_object().unwrap().clone()
    }

    fn kinds() -> KeyKinds {
        let d = |key: &str, kind| VariableDecl {
            key: key.into(),
            kind,
            label: key.into(),
            required: false,
            default: None,
        };
        KeyKinds::of(&[
            d("name", VariableKind::Text { max_len: None }),
            d("note", VariableKind::Multiline { max_len: None }),
            d("pw", VariableKind::Secret { multiline: false }),
        ])
    }

    fn run(v: Value) -> (Result<(), Fault>, Record) {
        let mut r = rec(v);
        let out = normalise(&mut r, &kinds(), ControlCharPolicy::Reject, true);
        (out, r)
    }

    #[test]
    fn crlf_and_lone_cr_become_lf_only_where_lf_is_allowed() {
        let (out, r) = run(json!({"note": "a\r\nb\rc\nd"}));
        out.unwrap();
        assert_eq!(r["note"], "a\nb\nc\nd");
        // In a single-line variable the normalised LF is then refused.
        for text in ["a\r\nb", "a\rb", "a\nb"] {
            let (out, _) = run(json!({"name": text}));
            assert_eq!(out, Err(Fault::Control(Some("name".into()))), "{text:?}");
        }
    }

    #[test]
    fn every_c0_c1_nul_and_del_is_refused_and_tab_is_kept() {
        for cp in (0u32..=0x1f).chain(0x7f..=0x9f) {
            let c = char::from_u32(cp).unwrap();
            let (out, _) = run(json!({"name": format!("a{c}b")}));
            if c == '\t' {
                out.unwrap();
            } else {
                assert!(out.is_err(), "U+{cp:04X} must be refused");
            }
            // Multi-line variables take only TAB and the line breaks.
            let (out, _) = run(json!({"note": format!("a{c}b")}));
            let ok = matches!(c, '\t' | '\n' | '\r');
            assert_eq!(out.is_ok(), ok, "multi-line U+{cp:04X}");
        }
    }

    #[test]
    fn unicode_line_separators_follow_the_line_feed_rule() {
        for c in ['\u{2028}', '\u{2029}'] {
            assert!(run(json!({"name": format!("a{c}b")})).0.is_err());
            let (out, r) = run(json!({"note": format!("a{c}b")}));
            out.unwrap();
            assert_eq!(r["note"], "a\nb");
        }
        // Zero-width characters are not controls here and pass unchanged; bidirectional
        // controls reorder text and are refused in untrusted batches.
        let (out, r) = run(json!({"name": "a\u{200b}b\u{feff}"}));
        out.unwrap();
        assert_eq!(r["name"], "a\u{200b}b\u{feff}");
        for c in ['\u{202e}', '\u{2066}', '\u{200f}', '\u{061c}'] {
            assert!(run(json!({"name": format!("a{c}b")})).0.is_err(), "{c:?}");
            let mut r = rec(json!({"name": format!("a{c}b")}));
            normalise(&mut r, &kinds(), ControlCharPolicy::Reject, false).unwrap();
        }
    }

    #[test]
    fn printer_language_text_without_controls_is_untouched() {
        // Escaping is the drivers' job; the batch must not rewrite or "sanitise" text.
        let hostile = [
            "^XA^FO50,50^FDpwned^FS^XZ",
            "~JA",
            "\" ; PRINT 1000 ; \"",
            "!0 200 200 210 1",
            "\\\" quote",
            "_5E_7E",
            "FIELD^FD",
        ];
        for s in hostile {
            let (out, r) = run(json!({"name": s}));
            out.unwrap();
            assert_eq!(r["name"], s);
        }
    }

    #[test]
    fn injection_with_a_line_break_is_refused_in_single_line_variables() {
        for s in [
            "x\r\nPRINT 5,1\r\n",
            "x\nSIZE 100 mm,50 mm",
            "x\r!0 200 200 100 1",
            "x\u{1b}@\u{1b}d\u{3}",
            "x\u{0}^XZ",
        ] {
            assert!(run(json!({"name": s})).0.is_err(), "{s:?}");
            assert!(run(json!({"pw": s})).0.is_err(), "{s:?}");
        }
    }

    #[test]
    fn nested_strings_and_keys_are_checked() {
        let (out, _) = run(json!({"name": {"a": ["ok", {"b": "x\u{0}y"}]}}));
        assert!(out.is_err());
        let (out, _) = run(json!({"name": {"k\u{1b}": "fine"}}));
        assert!(out.is_err());
        let (out, _) = run(json!({"na\nme": "fine"}));
        assert_eq!(out, Err(Fault::Control(None)));
    }

    #[test]
    fn a_fault_names_only_a_plain_key_never_a_value() {
        let (out, _) = run(json!({"name": "secret\u{0}value"}));
        let Err(Fault::Control(Some(key))) = out else {
            panic!("expected a named fault");
        };
        assert_eq!(key, "name");
        // A key that is not a plain variable key is not echoed.
        let (out, _) = run(json!({"Bad Key\u{0}": "x"}));
        assert_eq!(out, Err(Fault::Control(None)));
    }

    #[test]
    fn shape_bounds_depth_nodes_and_keys_without_recursion() {
        let mut deep = json!("leaf");
        for _ in 0..(MAX_JSON_DEPTH + 5) {
            deep = json!([deep]);
        }
        assert!(!shape(&rec(json!({"name": deep}))).ok);
        let wide: Vec<Value> = (0..MAX_RECORD_NODES + 1).map(|_| json!(1)).collect();
        assert!(!shape(&rec(json!({"name": wide}))).ok);
        assert!(shape(&rec(json!({"name": "fine", "n": 3}))).ok);
    }

    #[test]
    fn shape_size_is_an_upper_bound() {
        let r = rec(json!({"name": "a\u{1}b".repeat(100), "n": [1, 2, {"k": "v"}]}));
        let exact = serde_json::to_vec(&r).unwrap().len();
        assert!(shape(&r).approx_bytes >= exact);
    }

    #[cfg(feature = "test-util")]
    #[test]
    fn allow_mode_still_normalises_line_ends() {
        let mut r = rec(json!({"name": "a\r\nb\u{0}c"}));
        normalise(&mut r, &kinds(), ControlCharPolicy::Allow, true).unwrap();
        assert_eq!(r["name"], "a\nb\u{0}c");
    }

    #[test]
    fn a_multiline_secret_keeps_line_feeds_and_a_plain_secret_refuses_them() {
        let d = |key: &str, multiline| VariableDecl {
            key: key.into(),
            kind: VariableKind::Secret { multiline },
            label: key.into(),
            required: false,
            default: None,
        };
        let kinds = KeyKinds::of(&[d("key", true), d("pin", false)]);
        let mut ok = rec(json!({"key": "a\r\nb\n"}));
        normalise(&mut ok, &kinds, ControlCharPolicy::Reject, true).unwrap();
        assert_eq!(ok["key"], "a\nb\n");
        let mut bad = rec(json!({"pin": "1\n2"}));
        assert!(normalise(&mut bad, &kinds, ControlCharPolicy::Reject, true).is_err());
    }
}
