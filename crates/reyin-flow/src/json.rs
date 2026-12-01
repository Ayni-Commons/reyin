//! The strict reader for flow files: size, byte order mark, UTF-8, then one pass of a
//! hand-written JSON reader (RFC 8259 with the I-JSON rules of RFC 7493).
//!
//! `serde_json` is not used to read the text because it cannot report a duplicate
//! key, a lone surrogate or a number outside the safe range. Every limit is checked
//! before the memory it guards is used: the file size first (so nothing below can
//! allocate more than a small multiple of 32 KiB), the nesting depth before a container
//! is opened, the integer length before it is converted.

use serde_json::{Map, Number, Value};

use crate::error::{FlowIssue, IssueCode};
use crate::limits::{MAX_DEPTH, MAX_FILE_BYTES, MAX_SAFE_INT};
use crate::pointer::Ptr;

struct Fail {
    code: IssueCode,
    ptr: Ptr,
}

type R<T> = Result<T, Fail>;

enum Seg {
    Key(String),
    Idx(usize),
}

/// Characters a flow file may not contain in any string or key: C0 and C1 controls,
/// DEL, line and paragraph separators, bidirectional overrides, isolates and marks, and
/// the byte order mark character. (Trojan-source and log-injection defence.)
pub(crate) fn forbidden_char(c: char) -> bool {
    let u = c as u32;
    u < 0x20
        || (0x7f..=0x9f).contains(&u)
        || u == 0x061c
        || u == 0x200e
        || u == 0x200f
        || u == 0x2028
        || u == 0x2029
        || (0x202a..=0x202e).contains(&u)
        || (0x2066..=0x2069).contains(&u)
        || u == 0xfeff
        || u == 0x00ad
        || (0x200b..=0x200d).contains(&u)
        || (0x2060..=0x2064).contains(&u)
        || (0xe0000..=0xe007f).contains(&u)
        || u == 0x034f
        || u == 0x115f
        || u == 0x1160
        || u == 0x17b4
        || u == 0x17b5
        || (0x180b..=0x180e).contains(&u)
        || (0x206a..=0x206f).contains(&u)
        || u == 0x2800
        || u == 0x3164
        || u == 0xffa0
        || (0xfff9..=0xfffb).contains(&u)
        || (0x1d173..=0x1d17a).contains(&u)
}

/// Reads a flow file into a JSON value, or reports the first problem.
pub(crate) fn read(bytes: &[u8]) -> Result<Value, Box<FlowIssue>> {
    read_inner(bytes).map_err(|f| Box::new(FlowIssue::new(f.code, &f.ptr)))
}

fn read_inner(bytes: &[u8]) -> R<Value> {
    let fail = |code| Fail {
        code,
        ptr: Ptr::root(),
    };
    if bytes.len() > MAX_FILE_BYTES {
        return Err(fail(IssueCode::TooLarge));
    }
    if bytes
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
    {
        return Err(fail(IssueCode::Empty));
    }
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Err(fail(IssueCode::BomNotAllowed));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| fail(IssueCode::BadUtf8))?;
    let mut p = Parser {
        text,
        s: text.as_bytes(),
        i: 0,
        path: Vec::new(),
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.s.len() {
        return Err(p.fail(IssueCode::TrailingData));
    }
    Ok(v)
}

struct Parser<'a> {
    text: &'a str,
    s: &'a [u8],
    i: usize,
    path: Vec<Seg>,
}

impl Parser<'_> {
    fn ptr(&self) -> Ptr {
        let mut p = Ptr::root();
        for seg in &self.path {
            p = match seg {
                Seg::Key(k) => p.child(k),
                Seg::Idx(i) => p.index(*i),
            };
        }
        p
    }

    fn fail(&self, code: IssueCode) -> Fail {
        Fail {
            code,
            ptr: self.ptr(),
        }
    }

    fn ws(&mut self) {
        while matches!(self.s.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn value(&mut self, depth: usize) -> R<Value> {
        match self.s.get(self.i) {
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b't') => self.literal(b"true", Value::Bool(true)),
            Some(b'f') => self.literal(b"false", Value::Bool(false)),
            Some(b'n') => self.literal(b"null", Value::Null),
            _ => Err(self.fail(IssueCode::Syntax)),
        }
    }

    fn literal(&mut self, word: &[u8], v: Value) -> R<Value> {
        if self.s[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(self.fail(IssueCode::Syntax))
        }
    }

    fn object(&mut self, depth: usize) -> R<Value> {
        if depth > MAX_DEPTH {
            return Err(self.fail(IssueCode::TooDeep));
        }
        self.i += 1;
        let mut map = Map::new();
        self.ws();
        if self.s.get(self.i) == Some(&b'}') {
            self.i += 1;
            return Ok(Value::Object(map));
        }
        loop {
            self.ws();
            if self.s.get(self.i) != Some(&b'"') {
                return Err(self.fail(IssueCode::Syntax));
            }
            let key = self.string()?;
            if map.contains_key(&key) {
                self.path.push(Seg::Key(key));
                return Err(self.fail(IssueCode::DuplicateKey));
            }
            self.ws();
            if self.s.get(self.i) != Some(&b':') {
                return Err(self.fail(IssueCode::Syntax));
            }
            self.i += 1;
            self.ws();
            self.path.push(Seg::Key(key.clone()));
            let v = self.value(depth)?;
            self.path.pop();
            map.insert(key, v);
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Value::Object(map));
                }
                _ => return Err(self.fail(IssueCode::Syntax)),
            }
        }
    }

    fn array(&mut self, depth: usize) -> R<Value> {
        if depth > MAX_DEPTH {
            return Err(self.fail(IssueCode::TooDeep));
        }
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.s.get(self.i) == Some(&b']') {
            self.i += 1;
            return Ok(Value::Array(items));
        }
        loop {
            self.ws();
            self.path.push(Seg::Idx(items.len()));
            let v = self.value(depth)?;
            self.path.pop();
            items.push(v);
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err(self.fail(IssueCode::Syntax)),
            }
        }
    }

    fn number(&mut self) -> R<Value> {
        let start = self.i;
        let neg = self.s[self.i] == b'-';
        if neg {
            self.i += 1;
        }
        let digits = self.i;
        while self.s.get(self.i).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
        }
        let n = self.i - digits;
        if n == 0 || (n > 1 && self.s[digits] == b'0') {
            return Err(self.fail(IssueCode::Syntax));
        }
        if matches!(self.s.get(self.i), Some(b'.' | b'e' | b'E')) {
            return Err(self.fail(IssueCode::FloatNotAllowed));
        }
        // 16 digits hold 2^53 - 1; refuse longer ones before converting.
        if n > 16 {
            return Err(self.fail(IssueCode::NumberRange));
        }
        let v: i64 = self.text[start..self.i]
            .parse()
            .map_err(|_| self.fail(IssueCode::Syntax))?;
        if v.abs() > MAX_SAFE_INT {
            return Err(self.fail(IssueCode::NumberRange));
        }
        Ok(Value::Number(Number::from(v)))
    }

    fn string(&mut self) -> R<String> {
        self.i += 1;
        let mut out = String::new();
        let mut run = self.i;
        loop {
            let Some(&b) = self.s.get(self.i) else {
                return Err(self.fail(IssueCode::Syntax));
            };
            match b {
                b'"' => {
                    self.push_run(&mut out, run, self.i)?;
                    self.i += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.push_run(&mut out, run, self.i)?;
                    self.i += 1;
                    let Some(&e) = self.s.get(self.i) else {
                        return Err(self.fail(IssueCode::Syntax));
                    };
                    self.i += 1;
                    let c = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.unicode()?,
                        _ => return Err(self.fail(IssueCode::Syntax)),
                    };
                    self.check_char(c)?;
                    out.push(c);
                    run = self.i;
                }
                0..=0x1f => return Err(self.fail(IssueCode::ControlCharacter)),
                _ => self.i += 1,
            }
        }
    }

    fn check_char(&self, c: char) -> R<()> {
        if forbidden_char(c) {
            Err(self.fail(IssueCode::ControlCharacter))
        } else {
            Ok(())
        }
    }

    fn push_run(&self, out: &mut String, from: usize, to: usize) -> R<()> {
        let run = &self.text[from..to];
        if run.chars().any(forbidden_char) {
            return Err(self.fail(IssueCode::ControlCharacter));
        }
        out.push_str(run);
        Ok(())
    }

    fn hex4(&mut self) -> R<u32> {
        let mut v = 0u32;
        for _ in 0..4 {
            let d = self
                .s
                .get(self.i)
                .and_then(|b| (*b as char).to_digit(16))
                .ok_or_else(|| self.fail(IssueCode::Syntax))?;
            v = v * 16 + d;
            self.i += 1;
        }
        Ok(v)
    }

    fn unicode(&mut self) -> R<char> {
        let hi = self.hex4()?;
        let cp = match hi {
            0xd800..=0xdbff => {
                if self.s.get(self.i) != Some(&b'\\') || self.s.get(self.i + 1) != Some(&b'u') {
                    return Err(self.fail(IssueCode::BadUnicode));
                }
                self.i += 2;
                let lo = self.hex4()?;
                if !(0xdc00..=0xdfff).contains(&lo) {
                    return Err(self.fail(IssueCode::BadUnicode));
                }
                0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00)
            }
            0xdc00..=0xdfff => return Err(self.fail(IssueCode::BadUnicode)),
            cp => cp,
        };
        char::from_u32(cp).ok_or_else(|| self.fail(IssueCode::BadUnicode))
    }
}
