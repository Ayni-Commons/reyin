//! JSON Pointers that are safe to put in a report.
//!
//! The file is hostile. A key may be 30 KiB long or may be a pasted credential, so a
//! pointer segment is copied only when it is short, printable ASCII and not a
//! credential shape. Anything else becomes `(redacted)`.

use crate::secrets;

const MAX_SEGMENT: usize = 40;
const MAX_POINTER: usize = 400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ptr(String);

impl Ptr {
    pub fn root() -> Self {
        Self(String::new())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn child(&self, seg: &str) -> Self {
        if self.0.len() >= MAX_POINTER {
            return self.clone();
        }
        let mut s = self.0.clone();
        s.push('/');
        let printable = seg.len() <= MAX_SEGMENT
            && seg.bytes().all(|b| (0x21..=0x7e).contains(&b))
            && !secrets::strict_secret_shape(seg);
        if printable {
            for c in seg.chars() {
                match c {
                    '~' => s.push_str("~0"),
                    '/' => s.push_str("~1"),
                    c => s.push(c),
                }
            }
        } else {
            s.push_str("(redacted)");
        }
        Self(s)
    }

    pub fn index(&self, i: usize) -> Self {
        if self.0.len() >= MAX_POINTER {
            return self.clone();
        }
        Self(format!("{}/{i}", self.0))
    }
}
