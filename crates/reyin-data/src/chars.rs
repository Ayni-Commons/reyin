//! Control, bidirectional and zero-width character audit (F1-085).
//!
//! The reader never removes or escapes these characters; it only counts them
//! and reports the first location, so callers can warn.

use crate::charclass::{is_bidi, is_control, is_zero_width};
use crate::table::{Diagnostic, Severity};

#[derive(Debug, Default, Clone, Copy)]
struct Stat {
    count: u64,
    first_line: Option<u64>,
}

impl Stat {
    fn hit(&mut self, line: u64) {
        self.count += 1;
        self.first_line.get_or_insert(line);
    }

    fn diagnostic(self, code: &str, unit: &str) -> Option<Diagnostic> {
        let first = self.first_line?;
        let mut d = Diagnostic::new(code, Severity::Warning, None);
        d.count = self.count;
        d.location = Some(format!("first at {unit} {first}"));
        Some(d)
    }
}

/// Counts characters that need a warning.
#[derive(Debug, Default)]
pub(crate) struct CharAudit {
    unit: &'static str,
    control: Stat,
    bidi: Stat,
    zero_width: Stat,
}

impl CharAudit {
    /// An audit that reports locations as `first at <unit> N`.
    #[cfg(feature = "xlsx")]
    pub(crate) fn with_unit(unit: &'static str) -> Self {
        Self {
            unit,
            ..Self::default()
        }
    }

    /// Scan `s`, found on physical `line`.
    pub(crate) fn scan(&mut self, s: &str, line: u64) {
        if s.is_ascii() {
            for &b in s.as_bytes() {
                if b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0) || b == 0x7F {
                    self.control.hit(line);
                }
            }
            return;
        }
        for c in s.chars() {
            if is_control(c) {
                self.control.hit(line);
            } else if is_bidi(c) {
                self.bidi.hit(line);
            } else if is_zero_width(c) {
                self.zero_width.hit(line);
            }
        }
    }

    /// The warnings, in a fixed order.
    pub(crate) fn into_diagnostics(self) -> Vec<Diagnostic> {
        let unit = if self.unit.is_empty() {
            "line"
        } else {
            self.unit
        };
        [
            self.control.diagnostic("W-CHAR-CONTROL", unit),
            self.bidi.diagnostic("W-CHAR-BIDI", unit),
            self.zero_width.diagnostic("W-CHAR-ZWNBSP", unit),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_locates() {
        let mut a = CharAudit::default();
        a.scan("ok\ttext\r\n", 1);
        a.scan("a\u{1B}b\u{7F}", 4);
        a.scan("x\u{202E}y\u{200B}z\u{FEFF}", 7);
        a.scan("caf\u{e9}\u{85}", 9);
        let d = a.into_diagnostics();
        let by = |c: &str| d.iter().find(|x| x.code == c).unwrap();
        assert_eq!(by("W-CHAR-CONTROL").count, 3);
        assert_eq!(
            by("W-CHAR-CONTROL").location.as_deref(),
            Some("first at line 4")
        );
        assert_eq!(by("W-CHAR-BIDI").count, 1);
        assert_eq!(by("W-CHAR-ZWNBSP").count, 2);
    }

    #[test]
    fn clean_text_has_no_warnings() {
        let mut a = CharAudit::default();
        a.scan("plain text, 100% \"quoted\" ^FD ~ ! \\", 1);
        assert!(a.into_diagnostics().is_empty());
    }
}
