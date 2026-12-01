//! The strict JSON reader of the preset file (F2-001).
//!
//! A preset is semi-trusted input, so it is read by this small parser instead
//! of a general one: exactly one value, nothing after it, duplicate keys
//! rejected (after unescaping), nesting bounded at 8, no comments, no trailing
//! commas, no raw control characters in strings, lone surrogates rejected.
//! Numbers are classified, not converted: an integer that fits an `i64` is
//! [`Json::Int`]; anything else (a fraction, an exponent, a huge integer) is
//! [`Json::Float`] and is rejected by the schema wherever it appears.
//!
//! The parser is recursive with a hard depth of 8 and holds no input-sized
//! recursion; its memory is linear in the (already bounded) input.

use std::collections::HashSet;

/// Deepest nesting of arrays and objects accepted (F2-001).
pub(crate) const MAX_DEPTH: usize = 8;

/// A parsed JSON value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    /// An integer that fits an `i64`.
    Int(i64),
    /// An integer too large for an `i64` (`negative` is its sign): only the
    /// version field reads it, as "newer".
    Big {
        negative: bool,
    },
    /// Any other number; never usable by the schema.
    Float,
    Str(String),
    Arr(Vec<Json>),
    /// Members in file order; keys are unique.
    Obj(Vec<(String, Json)>),
}

impl Json {
    /// The member `name` of an object.
    pub(crate) fn get(&self, name: &str) -> Option<&Json> {
        match self {
            Self::Obj(m) => m.iter().find(|(k, _)| k == name).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// A syntax problem: a fixed description and the byte offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SyntaxError {
    pub detail: &'static str,
    pub offset: usize,
}

fn fail<T>(detail: &'static str, offset: usize) -> Result<T, SyntaxError> {
    Err(SyntaxError { detail, offset })
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    max_depth: usize,
}

/// Parse `text` as exactly one JSON value (RFC 8259) under the preset rules.
pub(crate) fn parse(text: &str) -> Result<Json, SyntaxError> {
    parse_with_depth(text, MAX_DEPTH)
}

/// Like [`parse`] with another nesting bound (the pack file needs room for a
/// condition of depth 8 inside a member).
pub(crate) fn parse_with_depth(text: &str, max_depth: usize) -> Result<Json, SyntaxError> {
    let mut p = Parser {
        text,
        bytes: text.as_bytes(),
        pos: 0,
        max_depth,
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.pos != p.bytes.len() {
        return fail("content after the JSON value", p.pos);
    }
    Ok(v)
}

impl Parser<'_> {
    fn ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn value(&mut self, depth: usize) -> Result<Json, SyntaxError> {
        match self.peek() {
            None => fail("unexpected end of input", self.pos),
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => self.string().map(Json::Str),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => fail("unexpected character", self.pos),
        }
    }

    fn literal(&mut self, word: &'static str, v: Json) -> Result<Json, SyntaxError> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(v)
        } else {
            fail("invalid literal", self.pos)
        }
    }

    fn number(&mut self) -> Result<Json, SyntaxError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => self.digits(),
            _ => return fail("invalid number", self.pos),
        }
        let mut integer = true;
        if self.peek() == Some(b'.') {
            integer = false;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return fail("invalid number", self.pos);
            }
            self.digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            integer = false;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return fail("invalid number", self.pos);
            }
            self.digits();
        }
        if !integer {
            return Ok(Json::Float);
        }
        // The slice is ASCII digits and an optional sign.
        Ok(self.text[start..self.pos].parse::<i64>().map_or(
            Json::Big {
                negative: self.bytes[start] == b'-',
            },
            Json::Int,
        ))
    }

    fn digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
    }

    fn hex4(&mut self) -> Result<u32, SyntaxError> {
        let end = self.pos + 4;
        let Some(h) = self.bytes.get(self.pos..end) else {
            return fail("truncated escape", self.pos);
        };
        let mut v = 0u32;
        for &b in h {
            let d = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return fail("invalid escape", self.pos),
            };
            v = v * 16 + u32::from(d);
        }
        self.pos = end;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, SyntaxError> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        loop {
            let run = self.pos;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            // Delimiters are ASCII, so the run ends on a character boundary.
            out.push_str(&self.text[run..self.pos]);
            match self.peek() {
                None => return fail("unterminated string", self.pos),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    let Some(e) = self.peek() else {
                        return fail("unterminated string", self.pos);
                    };
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => out.push(self.unicode()?),
                        _ => return fail("invalid escape", self.pos - 1),
                    }
                }
                Some(_) => return fail("control character in string", self.pos),
            }
        }
    }

    fn unicode(&mut self) -> Result<char, SyntaxError> {
        let first = self.hex4()?;
        let code = match first {
            0xD800..=0xDBFF => {
                if !self.bytes[self.pos..].starts_with(b"\\u") {
                    return fail("lone surrogate", self.pos);
                }
                self.pos += 2;
                let second = self.hex4()?;
                if !(0xDC00..=0xDFFF).contains(&second) {
                    return fail("lone surrogate", self.pos);
                }
                0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
            }
            0xDC00..=0xDFFF => return fail("lone surrogate", self.pos),
            c => c,
        };
        char::from_u32(code).map_or_else(|| fail("invalid code point", self.pos), Ok)
    }

    fn array(&mut self, depth: usize) -> Result<Json, SyntaxError> {
        if depth > self.max_depth {
            return fail("nesting too deep", self.pos);
        }
        self.pos += 1;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.ws();
            items.push(self.value(depth)?);
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return fail("expected a comma or a closing bracket", self.pos),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, SyntaxError> {
        if depth > self.max_depth {
            return fail("nesting too deep", self.pos);
        }
        self.pos += 1;
        let mut members: Vec<(String, Json)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(members));
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return fail("expected a member name", self.pos);
            }
            let at = self.pos;
            let key = self.string()?;
            self.ws();
            if self.peek() != Some(b':') {
                return fail("expected a colon", self.pos);
            }
            self.pos += 1;
            self.ws();
            let value = self.value(depth)?;
            if !seen.insert(key.clone()) {
                return fail("duplicate key", at);
            }
            members.push((key, value));
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(members));
                }
                _ => return fail("expected a comma or a closing brace", self.pos),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Json {
        parse(s).unwrap()
    }

    #[test]
    fn basics() {
        assert_eq!(ok(" [1, -0, \"a\\u00e9\\n\", null, true] "), {
            Json::Arr(vec![
                Json::Int(1),
                Json::Int(0),
                Json::Str("a\u{e9}\n".into()),
                Json::Null,
                Json::Bool(true),
            ])
        });
        assert_eq!(ok("1.5"), Json::Float);
        assert_eq!(ok("1e2"), Json::Float);
        assert_eq!(ok("99999999999999999999"), Json::Big { negative: false });
        assert_eq!(ok("-99999999999999999999"), Json::Big { negative: true });
        assert_eq!(ok("\"\\ud83d\\ude00\""), Json::Str("\u{1F600}".into()));
    }

    #[test]
    fn rejects_malformed() {
        for s in [
            "",
            "  ",
            "{",
            "[1,]",
            "{\"a\":1,}",
            "{\"a\" 1}",
            "01",
            "-",
            "1.",
            ".5",
            "+1",
            "nul",
            "'a'",
            "[1] 2",
            "{} {}",
            "// x\n{}",
            "\"\\x\"",
            "\"\\ud800\"",
            "\"\\udc00\"",
            "\"\\ud800\\u0041\"",
            "\"a\u{1}b\"",
            "\"a\nb\"",
            "\"abc",
            "{\"a\":1,\"a\":2}",
            "{\"a\":1,\"\\u0061\":2}",
            "[1 2]",
            "{1:2}",
        ] {
            assert!(parse(s).is_err(), "{s:?}");
        }
    }

    #[test]
    fn depth_limit_is_eight() {
        let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(parse(&deep(8)).is_ok());
        assert!(parse(&deep(9)).is_err());
        // Far deeper than the stack could take: still an error, no overflow.
        assert!(parse(&deep(100_000)).is_err());
        let obj = format!("{}1{}", "{\"a\":".repeat(9), "}".repeat(9));
        assert!(parse(&obj).is_err());
    }
}
