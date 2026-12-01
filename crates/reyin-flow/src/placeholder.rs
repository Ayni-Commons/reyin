//! Placeholder scanning: `{{ path }}` and `{{ path ?? "literal" }}` inside strings.
//!
//! This module only finds and checks placeholders. Evaluating them is the job of the
//! evaluator, which never expands a value a second time. There is no secret form: a
//! root other than the six path roots is a bad path.

use crate::limits;
use crate::path::Path;

/// One placeholder found in a string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placeholder {
    /// The path read.
    pub path: Path,
    /// The literal after `??`, if any.
    pub default: Option<String>,
}

/// Why a string failed to scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceholderError {
    /// A `{{` that does not form a placeholder.
    Bad,
    /// A placeholder whose path is not a path.
    BadPath,
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    i
}

/// Finds every placeholder of `s`. A literal `{{` cannot be written in version 1, so
/// a `{{` that does not start a valid placeholder is an error.
///
/// # Errors
///
/// [`PlaceholderError::Bad`] for a malformed placeholder, [`PlaceholderError::BadPath`]
/// when the path inside is not a valid path.
pub fn scan(s: &str) -> Result<Vec<Placeholder>, PlaceholderError> {
    Ok(spans(s)?.into_iter().map(|(_, _, p)| p).collect())
}

/// `s` with every placeholder replaced by `x`, for checks on the literal parts.
///
/// # Errors
///
/// As [`scan`].
pub fn literal_parts(s: &str) -> Result<String, PlaceholderError> {
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    for (start, end, _) in spans(s)? {
        out.push_str(&s[at..start]);
        out.push('x');
        at = end;
    }
    out.push_str(&s[at..]);
    Ok(out)
}

/// `s` with every placeholder removed: the literal text around them.
///
/// # Errors
///
/// As [`scan`].
pub fn strip_placeholders(s: &str) -> Result<String, PlaceholderError> {
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    for (start, end, _) in spans(s)? {
        out.push_str(&s[at..start]);
        at = end;
    }
    out.push_str(&s[at..]);
    Ok(out)
}

pub(crate) fn spans(s: &str) -> Result<Vec<(usize, usize, Placeholder)>, PlaceholderError> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < b.len() {
        if !(b[i] == b'{' && b[i + 1] == b'{') {
            i += 1;
            continue;
        }
        let begin = i;
        i = skip_ws(b, i + 2);
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'-' | b'.')) {
            i += 1;
        }
        if i == start {
            return Err(PlaceholderError::Bad);
        }
        let path = Path::parse(&s[start..i]).ok_or(PlaceholderError::BadPath)?;
        i = skip_ws(b, i);
        let mut default = None;
        if b[i..].starts_with(b"??") {
            i = skip_ws(b, i + 2);
            if b.get(i) != Some(&b'"') {
                return Err(PlaceholderError::Bad);
            }
            i += 1;
            let mut lit = String::new();
            loop {
                let Some(c) = s[i..].chars().next() else {
                    return Err(PlaceholderError::Bad);
                };
                i += c.len_utf8();
                match c {
                    '"' => break,
                    '\\' => match b.get(i) {
                        Some(b'"') => {
                            lit.push('"');
                            i += 1;
                        }
                        Some(b'\\') => {
                            lit.push('\\');
                            i += 1;
                        }
                        _ => return Err(PlaceholderError::Bad),
                    },
                    c => lit.push(c),
                }
                if lit.chars().count() > limits::MAX_PLACEHOLDER_DEFAULT_CHARS {
                    return Err(PlaceholderError::Bad);
                }
            }
            default = Some(lit);
            i = skip_ws(b, i);
        }
        if !b[i..].starts_with(b"}}") {
            return Err(PlaceholderError::Bad);
        }
        i += 2;
        out.push((begin, i, Placeholder { path, default }));
    }
    Ok(out)
}
