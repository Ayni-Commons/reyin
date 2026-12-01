//! How the label stock looks on screen (P-19). A display hint only: the paper look
//! is never sent to a printer and never changes what is printed.

use serde::{Deserialize, Serialize};

/// The largest photo, in bytes of the decoded image (1 MiB).
pub const PAPER_PHOTO_MAX_BYTES: usize = 1024 * 1024;

/// The paper a label is meant to be printed on, as shown behind the design.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperLook {
    /// A built-in look such as `kraft`, or `custom`.
    pub look: String,
    /// The custom colour, `#rrggbb` (look `custom`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// A photo of the user's own paper, as a `data:image/jpeg;base64,` or
    /// `data:image/png;base64,` URI of at most [`PAPER_PHOTO_MAX_BYTES`] decoded bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<String>,
}

impl PaperLook {
    /// A built-in look with no custom colour or photo.
    pub fn builtin(look: &str) -> Self {
        Self {
            look: look.to_string(),
            color: None,
            photo: None,
        }
    }

    /// Whether every field is well formed: a short lowercase id, a `#rrggbb`
    /// colour and a base64 PNG or JPEG data URI within the size cap. A file
    /// with a malformed paper look is shown on white paper, never rejected.
    pub fn is_valid(&self) -> bool {
        let id_ok = !self.look.is_empty()
            && self.look.len() <= 32
            && self
                .look
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let color_ok = self.color.as_deref().is_none_or(is_hex_color);
        let photo_ok = self.photo.as_deref().is_none_or(is_photo_uri);
        id_ok && color_ok && photo_ok
    }
}

/// Whether `s` is `#rrggbb` (hex digits, either case).
pub fn is_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `s` is a base64 PNG or JPEG data URI whose decoded size is within the cap.
/// Only the base64 alphabet is allowed after the prefix, so the value is safe to
/// place inside a CSS `url("...")`.
pub fn is_photo_uri(s: &str) -> bool {
    let body = s
        .strip_prefix("data:image/jpeg;base64,")
        .or_else(|| s.strip_prefix("data:image/png;base64,"));
    let Some(body) = body else {
        return false;
    };
    let max_chars = PAPER_PHOTO_MAX_BYTES.div_ceil(3) * 4;
    !body.is_empty()
        && body.len() <= max_chars
        && body.len() % 4 == 0
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn builtin_looks_are_valid() {
        assert!(PaperLook::builtin("kraft").is_valid());
        assert!(PaperLook::builtin("clear-box").is_valid());
    }

    #[test]
    fn malformed_values_are_refused() {
        assert!(!PaperLook::builtin("").is_valid());
        assert!(!PaperLook::builtin("Kraft").is_valid());
        assert!(!PaperLook::builtin("a\"b").is_valid());
        assert!(!PaperLook::builtin(&"a".repeat(33)).is_valid());
        let mut p = PaperLook::builtin("custom");
        p.color = Some("#12345".into());
        assert!(!p.is_valid());
        p.color = Some("red".into());
        assert!(!p.is_valid());
        p.color = Some("#a1B2c3".into());
        assert!(p.is_valid());
    }

    #[test]
    fn photo_uri_must_be_base64_png_or_jpeg_within_the_cap() {
        assert!(is_photo_uri("data:image/png;base64,iVBORw0K"));
        assert!(is_photo_uri("data:image/jpeg;base64,/9j/4AAQ"));
        assert!(!is_photo_uri("data:image/svg+xml;base64,PHN2Zz4="));
        assert!(!is_photo_uri("data:image/png;base64,abc\")"));
        assert!(!is_photo_uri("data:image/png;base64,"));
        assert!(!is_photo_uri("https://example.com/p.png"));
        let big = format!(
            "data:image/png;base64,{}",
            "A".repeat(PAPER_PHOTO_MAX_BYTES.div_ceil(3) * 4 + 4)
        );
        assert!(!is_photo_uri(&big));
    }

    #[test]
    fn serializes_without_empty_fields() {
        let json = serde_json::to_string(&PaperLook::builtin("kraft")).unwrap();
        assert_eq!(json, r#"{"look":"kraft"}"#);
    }
}
