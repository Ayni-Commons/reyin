//! [`SecretText`]: the one type that carries a secret value (LP-820).
//!
//! A secret is typed or pasted by a person at print time and lives in memory
//! only. The type zeroizes its buffer on drop, prints as `[secret]` in `Debug`
//! and `Display`, has no `Serialize` and no `Clone`, and compares in constant
//! time. Nothing in `reyin-data` reads a secret from a file, the environment
//! or a command line.

use zeroize::Zeroizing;

/// Why a prompted value was refused. The messages are generic: they never
/// say what the value was or how long it is.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SecretInputError {
    /// Nothing was entered.
    #[error("pack-secret-invalid: the secret is empty")]
    Empty,
    /// A control character that is not allowed here.
    #[error("pack-secret-invalid: the secret contains a character that cannot be printed")]
    Control,
}

/// A secret value: zeroizing, redacting, never serialised, never cloned.
///
/// ```
/// use reyin_data::pack::SecretText;
/// let s = SecretText::new("hunter2".to_owned());
/// assert_eq!(format!("{s:?}"), "SecretText([secret])");
/// assert_eq!(s.to_string(), "[secret]");
/// assert!(s.ct_eq("hunter2") && !s.ct_eq("hunter3"));
/// ```
///
/// There is no `Clone` and no `Serialize`:
///
/// ```compile_fail
/// use reyin_data::pack::SecretText;
/// let s = SecretText::new("x".to_owned());
/// let _copy = s.clone();
/// ```
///
/// ```compile_fail
/// use reyin_data::pack::SecretText;
/// fn needs_serialize<T: serde::Serialize>(_: &T) {}
/// needs_serialize(&SecretText::new("x".to_owned()));
/// ```
pub struct SecretText {
    inner: Zeroizing<String>,
}

impl SecretText {
    /// Wrap `value` as it is (no normalisation).
    #[must_use]
    pub fn new(value: String) -> Self {
        Self {
            inner: Zeroizing::new(value),
        }
    }

    /// Normalise a value typed or pasted into a prompt (LP-820).
    ///
    /// * A value with no `multiline` allowance may hold no line feed.
    /// * With `multiline`, CR and CRLF become LF, and exactly one final LF is
    ///   kept (added when absent), because some tools refuse a key file
    ///   without it.
    /// * Without `multiline`, trailing whitespace is trimmed.
    /// * Any other control character is refused.
    ///
    /// ```
    /// use reyin_data::pack::SecretText;
    /// let k = SecretText::from_prompt("line1\r\nline2", true)?;
    /// assert!(k.ct_eq("line1\nline2\n"));
    /// assert!(SecretText::from_prompt("a\nb", false).is_err());
    /// assert!(SecretText::from_prompt("a\u{0}b", true).is_err());
    /// # Ok::<(), reyin_data::pack::SecretInputError>(())
    /// ```
    ///
    /// # Errors
    /// [`SecretInputError`].
    pub fn from_prompt(text: &str, multiline: bool) -> Result<Self, SecretInputError> {
        // Trailing whitespace is trimmed from a prompted value only, before the
        // character check: a trailing tab or blank line is not part of the key.
        let text = text.trim_end();
        let mut out = Zeroizing::new(String::with_capacity(text.len() + 1));
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' | '\n' if !multiline => return Err(SecretInputError::Control),
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    out.push('\n');
                }
                '\n' => out.push('\n'),
                c if c.is_control() => return Err(SecretInputError::Control),
                c => out.push(c),
            }
        }
        if out.is_empty() {
            return Err(SecretInputError::Empty);
        }
        if multiline {
            out.push('\n');
        }
        Ok(Self { inner: out })
    }

    /// The value, for the one place that must render it. Callers never log it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.inner
    }

    /// Whether the value is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Compare with `other` in time that does not depend on where they differ.
    #[must_use]
    pub fn ct_eq(&self, other: &str) -> bool {
        let (a, b) = (self.inner.as_bytes(), other.as_bytes());
        let n = a.len().max(b.len());
        let mut diff = u8::from(a.len() != b.len());
        for i in 0..n {
            let x = a.get(i).copied().unwrap_or(0);
            let y = b.get(i).copied().unwrap_or(0);
            diff |= x ^ y;
        }
        diff == 0
    }

    /// Whether the secret occurs in `haystack`, checked without stopping at
    /// the first difference (LP-846: a title or key must not hold the secret).
    #[must_use]
    pub fn occurs_in(&self, haystack: &str) -> bool {
        let needle = self.inner.as_bytes();
        let hay = haystack.as_bytes();
        if needle.is_empty() || needle.len() > hay.len() {
            return false;
        }
        let mut found = false;
        for w in hay.windows(needle.len()) {
            let mut diff = 0u8;
            for (x, y) in w.iter().zip(needle) {
                diff |= x ^ y;
            }
            found |= diff == 0;
        }
        found
    }
}

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretText([secret])")
    }
}

impl std::fmt::Display for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[secret]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_and_compares() {
        let s = SecretText::new("CANARY-1".to_owned());
        assert!(!format!("{s:?}{s}").contains("CANARY"));
        assert!(s.ct_eq("CANARY-1"));
        assert!(!s.ct_eq("CANARY-"));
        assert!(!s.ct_eq("CANARY-12"));
        assert!(s.occurs_in("title CANARY-1 end"));
        assert!(!s.occurs_in("title CANARY-2 end"));
    }

    #[test]
    fn prompt_rules() {
        let k = SecretText::from_prompt("a\r\nb\rc\n\n", true).unwrap();
        assert!(k.ct_eq("a\nb\nc\n"));
        assert!(
            SecretText::from_prompt("key \t ", false)
                .unwrap()
                .ct_eq("key")
        );
        assert_eq!(
            SecretText::from_prompt("  ", false).unwrap_err(),
            SecretInputError::Empty
        );
        assert_eq!(
            SecretText::from_prompt("a\u{7}", true).unwrap_err(),
            SecretInputError::Control
        );
        assert_eq!(
            SecretText::from_prompt("a\nb", false).unwrap_err(),
            SecretInputError::Control
        );
        let msg = SecretInputError::Control.to_string();
        // Generic: no length, no position, no character.
        assert!(!msg.chars().any(|c| c.is_ascii_digit()));
    }
}
