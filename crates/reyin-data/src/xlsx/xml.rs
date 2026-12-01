//! The one XML module (F1-120 to F1-126, F1-166, F1-167).
//!
//! This is the only file of the crate that names `quick_xml` (gate
//! `lint_single_xml_module`). `quick-xml` finds the events; everything the
//! specification asks that it does not promise is done here, once, on the
//! bytes that were checked:
//!
//! * a stream adapter ([`Cleaner`]) sits under the parser. It validates the
//!   UTF-8 and the XML 1.0 `Char` production on the raw bytes (a form feed or
//!   NUL is `E-XML-CHAR` before any value is interpreted), strips one BOM,
//!   normalises line endings (CR LF and CR become LF, F1-167), checks the
//!   cancellation token and wall-time budget every 64 KiB, and refuses any one
//!   event larger than 2 MiB before the parser can buffer it;
//! * names are matched against the XML `Name` production, attributes are parsed
//!   by our own small grammar (whitespace is `S` only: space, TAB, LF, CR),
//!   values are normalised once (F1-124) and entities are decoded here
//!   (the five predefined ones and character references to a `Char`);
//! * namespaces are resolved by URI, never by prefix text (F1-125);
//! * comments, processing instructions and any DOCTYPE are errors, there is one
//!   root, the XML declaration may only open the part (F1-121, F1-166).
//!
//! The reader yields [`Ev`] values; the element and its attributes, or the
//! text run, are read through accessors. No recursion over document depth.

use std::collections::VecDeque;
use std::io::{self, BufRead, Read};

use quick_xml::events::Event;
use quick_xml::reader::Reader;

use crate::budget::BudgetClock;
use crate::error::{DataError, codes};
use crate::limits::Limits;
use crate::table::{Format, LimitKind};

/// Attributes per element (F1-126).
pub(super) const MAX_ATTRS: usize = 32;
/// Attribute value bytes outside an opaque subtree (F1-126).
pub(super) const MAX_ATTR_VALUE: usize = 4_096;
/// Attribute value bytes inside an opaque subtree (F1-126).
pub(super) const MAX_ATTR_OPAQUE: usize = 32_768;
/// Element and attribute name bytes (F1-126).
pub(super) const MAX_NAME: usize = 128;
/// One text node after decoding (F1-126).
pub(super) const MAX_TEXT: usize = 65_536;
/// Namespace declarations per element (F1-125).
const MAX_NS_DECLS: usize = 16;
/// Namespace declarations in scope at once.
const MAX_NS_IN_SCOPE: usize = 64;
/// Namespace URI bytes.
const MAX_URI: usize = 1_024;
/// Bytes of the stream one event may consume before the parser has seen it whole.
const MAX_EVENT: usize = 2 * 1024 * 1024;
/// Read buffer size (F1-140).
const CHUNK: usize = 64 * 1024;

/// A resolved namespace.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Ns {
    /// No namespace (an unprefixed attribute, or an element without a default namespace).
    None,
    /// The reserved `xml` prefix.
    Xml,
    /// SpreadsheetML main, transitional or strict.
    Main,
    /// Package relationships.
    PkgRels,
    /// Package content types.
    ContentTypes,
    /// Document relationships (`r:id`), transitional or strict.
    DocRels,
    /// One of the extension namespaces of F1-114.
    Ext(Ext),
    /// Any other URI.
    Other,
}

/// The extension namespaces of F1-114, by their canonical prefix.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Ext {
    Mc,
    X14ac,
    X14,
    X15,
    X15ac,
    Xr,
    Xr2,
    Xr3,
    Xr6,
    Xr10,
    X16r2,
}

impl Ext {
    /// The canonical prefix used by the allowlist tables.
    pub(super) const fn prefix(self) -> &'static str {
        match self {
            Self::Mc => "mc",
            Self::X14ac => "x14ac",
            Self::X14 => "x14",
            Self::X15 => "x15",
            Self::X15ac => "x15ac",
            Self::Xr => "xr",
            Self::Xr2 => "xr2",
            Self::Xr3 => "xr3",
            Self::Xr6 => "xr6",
            Self::Xr10 => "xr10",
            Self::X16r2 => "x16r2",
        }
    }
}

const MS_BASE: &str = "http://schemas.microsoft.com/office/spreadsheetml";

/// The namespace URIs of the allowlist (F1-114, F1-125, F1-173): exact whole strings.
pub(super) fn classify_ns(uri: &str) -> Ns {
    match uri {
        "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
        | "http://purl.oclc.org/ooxml/spreadsheetml/main" => Ns::Main,
        "http://schemas.openxmlformats.org/package/2006/relationships" => Ns::PkgRels,
        "http://schemas.openxmlformats.org/package/2006/content-types" => Ns::ContentTypes,
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
        | "http://purl.oclc.org/ooxml/officeDocument/relationships" => Ns::DocRels,
        "http://schemas.openxmlformats.org/markup-compatibility/2006" => Ns::Ext(Ext::Mc),
        "http://www.w3.org/XML/1998/namespace" => Ns::Xml,
        _ => match uri.strip_prefix(MS_BASE) {
            Some("/2009/9/ac") => Ns::Ext(Ext::X14ac),
            Some("/2009/9/main") => Ns::Ext(Ext::X14),
            Some("/2010/11/main") => Ns::Ext(Ext::X15),
            Some("/2010/11/ac") => Ns::Ext(Ext::X15ac),
            Some("/2014/revision") => Ns::Ext(Ext::Xr),
            Some("/2015/revision2") => Ns::Ext(Ext::Xr2),
            Some("/2016/revision3") => Ns::Ext(Ext::Xr3),
            Some("/2016/revision6") => Ns::Ext(Ext::Xr6),
            Some("/2016/revision10") => Ns::Ext(Ext::Xr10),
            Some("/2015/02/main") => Ns::Ext(Ext::X16r2),
            _ => Ns::Other,
        },
    }
}

/// One attribute of the current element, namespace resolved, value normalised.
#[derive(Clone, Debug)]
pub(super) struct Attr {
    pub ns: Ns,
    pub local: String,
    pub value: String,
}

/// The current element (valid after [`Ev::Start`]).
#[derive(Debug, Default)]
pub(super) struct Element {
    pub ns: Option<Ns>,
    pub local: String,
    pool: Vec<Attr>,
    count: usize,
}

impl Element {
    /// The attributes, in document order (namespace declarations excluded).
    pub(super) fn attrs(&self) -> &[Attr] {
        self.pool.get(..self.count).unwrap_or(&[])
    }

    /// The value of the unprefixed attribute `name`, if present.
    pub(super) fn get(&self, name: &str) -> Option<&str> {
        self.attrs()
            .iter()
            .find(|a| a.ns == Ns::None && a.local == name)
            .map(|a| a.value.as_str())
    }

    /// The value of the attribute `name` in the document-relationships namespace (`r:id`).
    pub(super) fn get_r(&self, name: &str) -> Option<&str> {
        self.attrs()
            .iter()
            .find(|a| a.ns == Ns::DocRels && a.local == name)
            .map(|a| a.value.as_str())
    }

    fn reset(&mut self, ns: Ns, local: &str) {
        self.ns = Some(ns);
        self.local.clear();
        self.local.push_str(local);
        self.count = 0;
    }

    fn push(&mut self, ns: Ns, local: &str, value: String) {
        if let Some(slot) = self.pool.get_mut(self.count) {
            slot.ns = ns;
            slot.local.clear();
            slot.local.push_str(local);
            slot.value = value;
        } else {
            self.pool.push(Attr {
                ns,
                local: local.to_owned(),
                value,
            });
        }
        self.count += 1;
    }
}

/// What [`XmlReader::next`] produced.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Ev {
    /// A start tag; an empty element gives `Start` then `End`.
    Start,
    /// An end tag.
    End,
    /// A run of character data inside an element (text, references and CDATA joined).
    Text,
    /// The end of the part, after a complete root element.
    Eof,
}

/// Is `b` XML whitespace (`S`)?
pub(super) const fn is_s(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn is_name_start(c: char) -> bool {
    matches!(c,
        ':' | 'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

fn is_name_char(c: char) -> bool {
    is_name_start(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

fn is_ncname(s: &str) -> bool {
    let mut it = s.chars();
    match it.next() {
        Some(c) if c != ':' && is_name_start(c) => {}
        _ => return false,
    }
    it.all(|c| c != ':' && is_name_char(c))
}

/// Split a `QName` into prefix and local part; `None` when it is not a valid
/// name of the XML `Name` production with at most one colon (F1-166).
fn split_qname(s: &str) -> Option<(Option<&str>, &str)> {
    match s.split_once(':') {
        None => is_ncname(s).then_some((None, s)),
        Some((p, l)) => (is_ncname(p) && is_ncname(l)).then_some((Some(p), l)),
    }
}

/// Is `c` in the XML 1.0 `Char` production?
fn is_xml_char(c: u32) -> bool {
    matches!(c, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)
}

/// Decode the name inside `&...;` (F1-123).
pub(super) fn decode_ref(name: &str) -> Option<Result<char, ()>> {
    match name {
        "amp" => Some(Ok('&')),
        "lt" => Some(Ok('<')),
        "gt" => Some(Ok('>')),
        "apos" => Some(Ok('\'')),
        "quot" => Some(Ok('"')),
        _ => {
            let digits = name.strip_prefix('#')?;
            let (radix, body) = match digits.strip_prefix('x') {
                Some(h) => (16, h),
                None => (10, digits),
            };
            if body.is_empty() || body.len() > 8 || !body.chars().all(|c| c.is_digit(radix)) {
                return None;
            }
            let n = u32::from_str_radix(body, radix).ok()?;
            Some(if is_xml_char(n) {
                char::from_u32(n).ok_or(())
            } else {
                Err(())
            })
        }
    }
}

/// The stream adapter under the parser (see the module comment).
struct Cleaner<'c, R> {
    src: R,
    clock: &'c BudgetClock,
    raw: Box<[u8]>,
    carry: usize,
    out: Vec<u8>,
    pos: usize,
    started: bool,
    eof: bool,
    skip_lf: bool,
    consumed: usize,
    error: Option<DataError>,
}

impl<R: Read> Cleaner<'_, R> {
    fn fail(&mut self, e: DataError) -> io::Error {
        if self.error.is_none() {
            self.error = Some(e);
        }
        io::Error::other("xml stream error")
    }

    fn char_error(&mut self) -> io::Error {
        self.fail(DataError::format(
            codes::XML_CHAR,
            "a character that XML 1.0 forbids, or invalid UTF-8",
            None,
            None,
        ))
    }

    fn refill(&mut self) -> io::Result<()> {
        self.out.clear();
        self.pos = 0;
        if let Err(e) = self.clock.check() {
            return Err(self.fail(e));
        }
        let mut have = self.carry;
        let mut fresh = 0usize;
        // The first read must deliver at least a BOM's worth, or end.
        let need = if self.started { 1 } else { 3 };
        while fresh < need && !self.eof {
            let end = have + CHUNK.saturating_sub(fresh).min(CHUNK);
            let Some(buf) = self.raw.get_mut(have..end) else {
                break;
            };
            match self.src.read(buf) {
                Ok(0) => self.eof = true,
                Ok(n) => {
                    have += n;
                    fresh += n;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    let err = match e.into_inner().map(|b| b.downcast::<DataError>()) {
                        Some(Ok(d)) => *d,
                        _ => DataError::format(
                            codes::ZIP_STRUCTURE,
                            "a zip entry could not be read",
                            None,
                            None,
                        ),
                    };
                    return Err(self.fail(err));
                }
            }
        }
        let mut start = 0usize;
        if !self.started {
            self.started = true;
            let head = self.raw.get(..have.min(3)).unwrap_or(&[]);
            if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
                start = 3;
                // A second BOM would be stripped again by the parser: refuse it.
                if self.raw.get(3..6) == Some(&[0xEF, 0xBB, 0xBF][..]) {
                    return Err(self.fail(DataError::format(
                        codes::XML_MALFORMED,
                        "a second byte order mark",
                        None,
                        None,
                    )));
                }
            } else if head.starts_with(&[0xFE, 0xFF]) || head.starts_with(&[0xFF, 0xFE]) {
                return Err(self.fail(DataError::format(
                    codes::XML_ENCODING,
                    "UTF-16 parts are not accepted",
                    None,
                    None,
                )));
            }
        }
        let data = self.raw.get(start..have).unwrap_or(&[]);
        let valid = match std::str::from_utf8(data) {
            Ok(_) => data.len(),
            Err(e) if e.error_len().is_none() && !self.eof => e.valid_up_to(),
            Err(_) => return Err(self.char_error()),
        };
        // Scan the complete characters: the Char production, line endings.
        let mut i = 0usize;
        let mut skip_lf = self.skip_lf;
        let mut bad = false;
        if let Some(v) = data.get(..valid) {
            while i < v.len() {
                let run_end = v[i..]
                    .iter()
                    .position(|&b| b < 0x20 || b == 0xEF)
                    .map_or(v.len(), |p| i + p);
                if run_end > i {
                    self.out.extend_from_slice(&v[i..run_end]);
                    skip_lf = false;
                    i = run_end;
                    continue;
                }
                let b = v[i];
                match b {
                    b'\n' => {
                        if !skip_lf {
                            self.out.push(b'\n');
                        }
                        skip_lf = false;
                    }
                    b'\r' => {
                        self.out.push(b'\n');
                        skip_lf = true;
                    }
                    b'\t' => {
                        self.out.push(b);
                        skip_lf = false;
                    }
                    0xEF => {
                        // U+FFFE and U+FFFF are EF BF BE and EF BF BF.
                        if v.get(i + 1) == Some(&0xBF) && matches!(v.get(i + 2), Some(0xBE | 0xBF))
                        {
                            bad = true;
                            break;
                        }
                        self.out.push(b);
                        skip_lf = false;
                    }
                    _ => {
                        bad = true;
                        break;
                    }
                }
                i += 1;
            }
        }
        if bad {
            return Err(self.char_error());
        }
        self.skip_lf = skip_lf;
        let tail = have.saturating_sub(start + valid);
        if tail > 0 {
            self.raw.copy_within(start + valid..have, 0);
        }
        self.carry = tail;
        Ok(())
    }
}

impl<R: Read> Read for Cleaner<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = {
            let avail = self.fill_buf()?;
            let n = avail.len().min(buf.len());
            buf[..n].copy_from_slice(&avail[..n]);
            n
        };
        self.consume(n);
        Ok(n)
    }
}

impl<R: Read> BufRead for Cleaner<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.consumed > MAX_EVENT {
            return Err(self.fail(DataError::TooLarge {
                what: LimitKind::XmlText,
                limit: MAX_EVENT as u64,
                format: Some(Format::Xlsx),
                row_no: None,
            }));
        }
        while self.pos >= self.out.len() && !self.eof {
            self.refill()?;
        }
        if self.pos >= self.out.len() && self.eof && self.carry > 0 {
            self.carry = 0;
            return Err(self.char_error());
        }
        Ok(self.out.get(self.pos..).unwrap_or(&[]))
    }

    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos + amt).min(self.out.len());
        self.consumed = self.consumed.saturating_add(amt);
    }
}

#[derive(Debug)]
struct Decl {
    prefix: String,
    uri: String,
    ns: Ns,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Phase {
    Prolog,
    InRoot,
    Epilog,
}

/// Everything but the parser itself, so events can borrow the parser's buffer.
struct State {
    part: String,
    max_depth: usize,
    phase: Phase,
    seen_any: bool,
    depth: usize,
    decls: Vec<Decl>,
    marks: Vec<usize>,
    el: Element,
    text: String,
    text_cdata: bool,
    text_seen: bool,
    text_delivered: bool,
    queue: VecDeque<Ev>,
    synth_end: bool,
}

/// The strict XML reader over an already-inflated byte stream.
pub(super) struct XmlReader<'c, R: Read> {
    rd: Reader<Cleaner<'c, R>>,
    buf: Vec<u8>,
    st: State,
}

fn malformed(part: &str, offset: u64, what: &'static str) -> DataError {
    DataError::format(
        codes::XML_MALFORMED,
        what,
        Some(&format!("{part}@{offset}")),
        None,
    )
}

fn coded(code: &'static str, part: &str, offset: u64, what: &'static str) -> DataError {
    DataError::format(code, what, Some(&format!("{part}@{offset}")), None)
}

fn attrs_limit() -> DataError {
    DataError::TooLarge {
        what: LimitKind::XmlAttrs,
        limit: MAX_ATTRS as u64,
        format: Some(Format::Xlsx),
        row_no: None,
    }
}

/// One attribute as written: the name, the raw value between the quotes.
struct RawAttr<'a> {
    name: &'a str,
    raw: &'a str,
}

/// Parse the attributes of a tag body or an XML declaration. `rest` starts
/// right after the element name. Whitespace is `S` only; a value needs a
/// quote on both sides and no raw `<`; attributes are separated by `S`.
fn parse_attrs<'a>(rest: &'a str, out: &mut Vec<RawAttr<'a>>) -> Result<(), &'static str> {
    let b = rest.as_bytes();
    let mut i = 0usize;
    loop {
        while i < b.len() && is_s(b[i]) {
            i += 1;
        }
        if i >= b.len() {
            return Ok(());
        }
        let name_start = i;
        while i < b.len() && !is_s(b[i]) && b[i] != b'=' {
            i += 1;
        }
        let name = &rest[name_start..i];
        if name.len() > MAX_NAME {
            return Err("name too long");
        }
        if split_qname(name).is_none() {
            return Err("invalid attribute name");
        }
        while i < b.len() && is_s(b[i]) {
            i += 1;
        }
        if b.get(i) != Some(&b'=') {
            return Err("attribute without a value");
        }
        i += 1;
        while i < b.len() && is_s(b[i]) {
            i += 1;
        }
        let quote = match b.get(i) {
            Some(&q @ (b'"' | b'\'')) => q,
            _ => return Err("unquoted attribute value"),
        };
        i += 1;
        let value_start = i;
        while i < b.len() && b[i] != quote {
            i += 1;
        }
        if i >= b.len() {
            return Err("unterminated attribute value");
        }
        let raw = &rest[value_start..i];
        if raw.as_bytes().contains(&b'<') {
            return Err("raw < in an attribute value");
        }
        i += 1;
        if i < b.len() && !is_s(b[i]) {
            return Err("attributes need whitespace between them");
        }
        if out.len() >= MAX_ATTRS {
            return Err("too many attributes");
        }
        out.push(RawAttr { name, raw });
    }
}

/// Normalise and decode an attribute value (F1-124): TAB and LF (CR cannot
/// occur after F1-167) become one space each; character references are
/// decoded and not normalised.
fn decode_attr(raw: &str, max: usize, out: &mut String) -> Result<(), DataError> {
    out.clear();
    let mut rest = raw;
    while let Some(i) = rest.find(['&', '\t', '\n', '\r']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some(r) = tail.strip_prefix('&') {
            let Some(end) = r.find(';').filter(|&e| e <= 12) else {
                return Err(DataError::format(
                    codes::XML_ENTITY,
                    "an unterminated reference in an attribute value",
                    None,
                    None,
                ));
            };
            match decode_ref(&r[..end]) {
                Some(Ok(c)) => out.push(c),
                Some(Err(())) => {
                    return Err(DataError::format(
                        codes::XML_CHAR,
                        "a character reference to a forbidden character",
                        None,
                        None,
                    ));
                }
                None => {
                    return Err(DataError::format(
                        codes::XML_ENTITY,
                        "an unknown entity in an attribute value",
                        None,
                        None,
                    ));
                }
            }
            rest = &r[end + 1..];
        } else {
            out.push(' ');
            rest = &tail[1..];
        }
        if out.len() > max {
            return Err(attrs_limit_value(max));
        }
    }
    out.push_str(rest);
    if out.len() > max {
        return Err(attrs_limit_value(max));
    }
    Ok(())
}

fn attrs_limit_value(max: usize) -> DataError {
    DataError::TooLarge {
        what: LimitKind::XmlAttrs,
        limit: max as u64,
        format: Some(Format::Xlsx),
        row_no: None,
    }
}

impl State {
    fn lookup(&self, prefix: &str) -> Option<&Decl> {
        self.decls.iter().rev().find(|d| d.prefix == prefix)
    }

    fn bad(&self, offset: u64, what: &'static str) -> DataError {
        malformed(&self.part, offset, what)
    }

    /// Parse a start (or empty) tag body into `self.el`.
    fn start(&mut self, content: &str, empty: bool, offset: u64) -> Result<(), DataError> {
        match self.phase {
            Phase::Prolog => self.phase = Phase::InRoot,
            Phase::InRoot => {}
            Phase::Epilog => return Err(self.bad(offset, "a second root element")),
        }
        if self.depth >= self.max_depth {
            return Err(DataError::TooLarge {
                what: LimitKind::XmlDepth,
                limit: self.max_depth as u64,
                format: Some(Format::Xlsx),
                row_no: None,
            });
        }
        let name_end = content.find([' ', '\t', '\n', '\r']);
        let (name, rest) = match name_end {
            Some(e) => (&content[..e], &content[e..]),
            None => (content, ""),
        };
        if name.len() > MAX_NAME {
            return Err(attrs_limit());
        }
        let Some((eprefix, elocal)) = split_qname(name) else {
            return Err(self.bad(offset, "invalid element name"));
        };
        let mut raws: Vec<RawAttr<'_>> = Vec::new();
        parse_attrs(rest, &mut raws).map_err(|w| {
            if w == "too many attributes" || w == "name too long" {
                attrs_limit()
            } else {
                self.bad(offset, w)
            }
        })?;

        // Namespace declarations first.
        let mark = self.decls.len();
        let mut declared = 0usize;
        let mut value = String::new();
        for a in &raws {
            let (is_decl, prefix) = match a.name.split_once(':') {
                Some(("xmlns", p)) => (true, p),
                None if a.name == "xmlns" => (true, ""),
                _ => (false, ""),
            };
            if !is_decl {
                continue;
            }
            declared += 1;
            if declared > MAX_NS_DECLS {
                return Err(coded(
                    codes::XML_NS,
                    &self.part,
                    offset,
                    "too many namespace declarations",
                ));
            }
            decode_attr(a.raw, MAX_URI, &mut value)?;
            if prefix == "xml" || prefix == "xmlns" {
                return Err(coded(
                    codes::XML_NS,
                    &self.part,
                    offset,
                    "a reserved prefix is declared",
                ));
            }
            if !prefix.is_empty() && value.is_empty() {
                return Err(coded(
                    codes::XML_NS,
                    &self.part,
                    offset,
                    "a prefix is undeclared",
                ));
            }
            if value == "http://www.w3.org/2000/xmlns/"
                || value == "http://www.w3.org/XML/1998/namespace"
            {
                return Err(coded(
                    codes::XML_NS,
                    &self.part,
                    offset,
                    "a reserved namespace is bound",
                ));
            }
            // Same prefix twice on one element is a duplicate attribute.
            if self
                .decls
                .get(mark..)
                .is_some_and(|d| d.iter().any(|x| x.prefix == prefix))
            {
                return Err(coded(
                    codes::XML_ATTR_DUP,
                    &self.part,
                    offset,
                    "a namespace is declared twice on one element",
                ));
            }
            let ns = classify_ns(&value);
            // The xml namespace may only be reached through the `xml` prefix.
            let ns = if ns == Ns::Xml { Ns::Other } else { ns };
            self.decls.push(Decl {
                prefix: prefix.to_owned(),
                uri: value.clone(),
                ns,
            });
        }

        // The declarations in scope are bounded as a whole (a prefix lookup scans them).
        if self.decls.len() > MAX_NS_IN_SCOPE {
            self.decls.truncate(mark);
            return Err(coded(
                codes::XML_NS,
                &self.part,
                offset,
                "too many namespace declarations in scope",
            ));
        }
        // Resolve the element and the attributes.
        let ens = match eprefix {
            Some("xml") => Ns::Xml,
            Some("xmlns") => {
                self.decls.truncate(mark);
                return Err(coded(
                    codes::XML_NS,
                    &self.part,
                    offset,
                    "xmlns used as an element prefix",
                ));
            }
            Some(p) => match self.lookup(p) {
                Some(d) => d.ns,
                None => {
                    self.decls.truncate(mark);
                    return Err(coded(
                        codes::XML_NS,
                        &self.part,
                        offset,
                        "an unbound element prefix",
                    ));
                }
            },
            None => self.lookup("").map_or(Ns::None, |d| d.ns),
        };
        let mut el = std::mem::take(&mut self.el);
        el.reset(ens, elocal);
        // (uri, local) pairs for the duplicate check, after resolution.
        let mut seen: Vec<(&str, &str)> = Vec::with_capacity(raws.len());
        let mut seen_ns: Vec<(Ns, &str)> = Vec::with_capacity(raws.len());
        for a in &raws {
            let (aprefix, alocal) = match split_qname(a.name) {
                Some(x) => x,
                None => return Err(self.bad(offset, "invalid attribute name")),
            };
            if aprefix == Some("xmlns") || a.name == "xmlns" {
                continue;
            }
            let (ans, uri) = match aprefix {
                None => (Ns::None, ""),
                Some("xml") => (Ns::Xml, "xml"),
                Some(p) => match self.lookup(p) {
                    Some(d) => (d.ns, d.uri.as_str()),
                    None => {
                        self.decls.truncate(mark);
                        return Err(coded(
                            codes::XML_NS,
                            &self.part,
                            offset,
                            "an unbound attribute prefix",
                        ));
                    }
                },
            };
            if seen.iter().any(|&(u, l)| u == uri && l == alocal) {
                self.decls.truncate(mark);
                return Err(coded(
                    codes::XML_ATTR_DUP,
                    &self.part,
                    offset,
                    "a repeated attribute",
                ));
            }
            // Two spellings of one canonical name (transitional and strict `r:id`) are one duplicate.
            if !matches!(ans, Ns::Other | Ns::None)
                && seen_ns.iter().any(|&(n, l)| n == ans && l == alocal)
            {
                self.decls.truncate(mark);
                return Err(coded(
                    codes::XML_ATTR_DUP,
                    &self.part,
                    offset,
                    "a repeated attribute under two namespace spellings",
                ));
            }
            seen_ns.push((ans, alocal));
            seen.push((uri, alocal));
            let mut v = String::new();
            // Outside an opaque subtree the consumer enforces 4,096; here the
            // larger bound, so an opaque `sqref` fits (F1-126).
            decode_attr(a.raw, MAX_ATTR_OPAQUE, &mut v)?;
            el.push(ans, alocal, v);
        }
        self.el = el;
        self.marks.push(mark);
        self.depth += 1;
        if empty {
            self.synth_end = true;
        }
        Ok(())
    }

    fn end(&mut self) {
        if let Some(mark) = self.marks.pop() {
            self.decls.truncate(mark);
        }
        self.depth = self.depth.saturating_sub(1);
        if self.depth == 0 {
            self.phase = Phase::Epilog;
        }
    }

    fn push_text(&mut self, s: &str, offset: u64) -> Result<(), DataError> {
        if self.phase != Phase::InRoot {
            if s.bytes().all(is_s) {
                return Ok(());
            }
            return Err(self.bad(offset, "text outside the root element"));
        }
        if s.contains("]]>") {
            return Err(self.bad(offset, "]]> in character data"));
        }
        self.add_text(s)
    }

    fn add_text(&mut self, s: &str) -> Result<(), DataError> {
        if self.text.len().saturating_add(s.len()) > MAX_TEXT {
            // The text-node limit is the cell limit (F1-126).
            return Err(DataError::TooLarge {
                what: LimitKind::Cell,
                limit: MAX_TEXT as u64,
                format: Some(Format::Xlsx),
                row_no: None,
            });
        }
        self.text.push_str(s);
        self.text_seen = true;
        Ok(())
    }

    fn flush_text(&mut self) {
        if self.text_seen {
            self.queue.push_back(Ev::Text);
        }
    }

    /// The XML declaration (F1-166): only at the very start of the part.
    fn decl(&mut self, content: &str, offset: u64) -> Result<(), DataError> {
        // The event holds `xml` and the pseudo-attributes.
        let Some(content) = content.strip_prefix("xml") else {
            return Err(self.bad(offset, "malformed XML declaration"));
        };
        let mut raws = Vec::new();
        parse_attrs(content, &mut raws).map_err(|w| self.bad(offset, w))?;
        if !content.starts_with([' ', '\t', '\n', '\r']) {
            return Err(self.bad(offset, "malformed XML declaration"));
        }
        let mut it = raws.iter();
        let mut value = String::new();
        match it.next() {
            Some(a) if a.name == "version" => {
                decode_attr(a.raw, 16, &mut value)?;
                if value != "1.0" {
                    return Err(self.bad(offset, "only XML 1.0 is accepted"));
                }
            }
            _ => return Err(self.bad(offset, "the declaration needs a version first")),
        }
        let mut next = it.next();
        if let Some(a) = next.filter(|a| a.name == "encoding") {
            decode_attr(a.raw, 32, &mut value)?;
            if !value.eq_ignore_ascii_case("utf-8") {
                return Err(coded(
                    codes::XML_ENCODING,
                    &self.part,
                    offset,
                    "the declared encoding is not UTF-8",
                ));
            }
            next = it.next();
        }
        if let Some(a) = next.filter(|a| a.name == "standalone") {
            decode_attr(a.raw, 8, &mut value)?;
            if value != "yes" && value != "no" {
                return Err(self.bad(offset, "invalid standalone value"));
            }
            next = it.next();
        }
        if next.is_some() {
            return Err(self.bad(offset, "unexpected declaration attribute"));
        }
        Ok(())
    }
}

impl<'c, R: Read> XmlReader<'c, R> {
    /// Wrap `src`, the inflated bytes of the part named `part` (used in error
    /// messages only, clipped to 40 characters).
    pub(super) fn new(src: R, part: &str, limits: &Limits, clock: &'c BudgetClock) -> Self {
        let cleaner = Cleaner {
            src,
            clock,
            raw: vec![0u8; CHUNK + 8].into_boxed_slice(),
            carry: 0,
            out: Vec::with_capacity(CHUNK + 8),
            pos: 0,
            started: false,
            eof: false,
            skip_lf: false,
            consumed: 0,
            error: None,
        };
        let mut rd = Reader::from_reader(cleaner);
        configure(&mut rd);
        Self {
            rd,
            buf: Vec::new(),
            st: State {
                part: part.to_owned(),
                max_depth: limits.max_xml_depth as usize,
                phase: Phase::Prolog,
                seen_any: false,
                depth: 0,
                decls: Vec::new(),
                marks: Vec::new(),
                el: Element::default(),
                text: String::new(),
                text_cdata: false,
                text_seen: false,
                text_delivered: false,
                queue: VecDeque::new(),
                synth_end: false,
            },
        }
    }

    /// The element of the last [`Ev::Start`].
    pub(super) fn element(&self) -> &Element {
        &self.st.el
    }

    /// The text of the last [`Ev::Text`].
    pub(super) fn text(&self) -> &str {
        &self.st.text
    }

    /// Whether the last text run held CDATA.
    pub(super) fn text_has_cdata(&self) -> bool {
        self.st.text_cdata
    }

    /// The part label.
    pub(super) fn part(&self) -> &str {
        &self.st.part
    }

    /// The next event.
    pub(super) fn next(&mut self) -> Result<Ev, DataError> {
        loop {
            if let Some(ev) = self.st.queue.pop_front() {
                if ev == Ev::Text {
                    self.st.text_delivered = true;
                }
                return Ok(ev);
            }
            if self.st.synth_end {
                self.st.synth_end = false;
                self.st.end();
                return Ok(Ev::End);
            }
            // A text run that was delivered is dropped before the next one starts.
            if self.st.text_delivered {
                self.st.text.clear();
                self.st.text_cdata = false;
                self.st.text_seen = false;
                self.st.text_delivered = false;
            }
            self.rd.get_mut().consumed = 0;
            self.buf.clear();
            let XmlReader { rd, buf, st } = self;
            let ev = match rd.read_event_into(buf) {
                Ok(ev) => ev,
                Err(e) => return Err(map_error(rd, st, e)),
            };
            let offset = rd.buffer_position();
            let first = !st.seen_any;
            st.seen_any = true;
            match ev {
                Event::Text(t) => st.push_text(&t, offset)?,
                Event::CData(c) => {
                    if st.phase != Phase::InRoot {
                        return Err(st.bad(offset, "CDATA outside the root element"));
                    }
                    st.text_cdata = true;
                    st.add_text(&c)?;
                }
                Event::GeneralRef(r) => {
                    if st.phase != Phase::InRoot {
                        return Err(st.bad(offset, "a reference outside the root element"));
                    }
                    match decode_ref(&r) {
                        Some(Ok(c)) => {
                            let mut b = [0u8; 4];
                            st.add_text(c.encode_utf8(&mut b))?;
                        }
                        Some(Err(())) => {
                            return Err(coded(
                                codes::XML_CHAR,
                                &st.part,
                                offset,
                                "a character reference to a forbidden character",
                            ));
                        }
                        None => {
                            return Err(coded(
                                codes::XML_ENTITY,
                                &st.part,
                                offset,
                                "an entity other than the five predefined ones",
                            ));
                        }
                    }
                }
                Event::Start(s) => {
                    st.flush_text();
                    st.start(&s, false, offset)?;
                    st.queue.push_back(Ev::Start);
                }
                Event::Empty(s) => {
                    st.flush_text();
                    st.start(&s, true, offset)?;
                    st.queue.push_back(Ev::Start);
                }
                Event::End(_) => {
                    st.flush_text();
                    st.end();
                    st.queue.push_back(Ev::End);
                }
                Event::Decl(d) => {
                    if !first {
                        return Err(st.bad(offset, "the XML declaration is not at the start"));
                    }
                    st.decl(&d, offset)?;
                }
                Event::DocType(_) => {
                    return Err(coded(
                        codes::XML_DTD,
                        &st.part,
                        offset,
                        "a DOCTYPE is not accepted",
                    ));
                }
                Event::Comment(_) => return Err(st.bad(offset, "comments are not accepted")),
                Event::PI(_) => {
                    return Err(st.bad(offset, "processing instructions are not accepted"));
                }
                Event::Eof => {
                    if st.depth != 0 {
                        return Err(st.bad(offset, "an element is not closed"));
                    }
                    if st.phase == Phase::Prolog {
                        return Err(st.bad(offset, "the part has no root element"));
                    }
                    st.flush_text();
                    st.queue.push_back(Ev::Eof);
                }
            }
        }
    }
}

fn map_error<R: Read>(
    rd: &mut Reader<Cleaner<'_, R>>,
    st: &State,
    e: quick_xml::errors::Error,
) -> DataError {
    use quick_xml::errors::{Error, IllFormedError, SyntaxError};
    let offset = rd.buffer_position();
    if let Some(d) = rd.get_mut().error.take() {
        return d;
    }
    match e {
        Error::Syntax(SyntaxError::UnclosedDoctype)
        | Error::IllFormed(IllFormedError::MissingDoctypeName) => coded(
            codes::XML_DTD,
            &st.part,
            offset,
            "a DOCTYPE is not accepted",
        ),
        Error::Encoding(_) => coded(codes::XML_CHAR, &st.part, offset, "invalid text encoding"),
        Error::Escape(_) => coded(
            codes::XML_ENTITY,
            &st.part,
            offset,
            "an unknown or malformed reference",
        ),
        _ => malformed(&st.part, offset, "the part is not well formed"),
    }
}

/// The pinned parser configuration (F1-166); a unit test asserts it.
fn configure<R: BufRead>(rd: &mut Reader<R>) {
    let c = rd.config_mut();
    c.check_end_names = true;
    c.allow_unmatched_ends = false;
    c.check_comments = true;
    c.allow_dangling_amp = false;
    c.trim_text_start = false;
    c.trim_text_end = false;
    c.expand_empty_elements = false;
    c.trim_markup_names_in_closing_tags = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Budget;

    /// A reader that hands out at most `n` bytes per call, to exercise every chunk boundary.
    struct Dribble<'a>(&'a [u8], usize);

    impl Read for Dribble<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(buf.len()).min(self.1);
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    fn collect(xml: &[u8], chunk: usize) -> Result<String, DataError> {
        let clock = Budget::default().start();
        let limits = Limits::default();
        let mut rd = XmlReader::new(Dribble(xml, chunk), "t.xml", &limits, &clock);
        let mut out = String::new();
        loop {
            match rd.next()? {
                Ev::Eof => return Ok(out),
                Ev::Start => {
                    out.push('<');
                    out.push_str(&rd.element().local);
                    for a in rd.element().attrs() {
                        out.push_str(&format!(" {}={:?}", a.local, a.value));
                    }
                    out.push('>');
                }
                Ev::End => out.push('/'),
                Ev::Text => out.push_str(&format!("[{}]", rd.text())),
            }
        }
    }

    #[test]
    fn chunk_boundaries_do_not_change_the_result() {
        let xml = "\u{feff}<?xml version=\"1.0\"?>\r\n<a x=\"1\r\n2\"><b>caf\u{e9} \u{1F600}\r\nz\rq</b><c/></a>\r\n".as_bytes();
        let want = collect(xml, usize::MAX).unwrap();
        assert_eq!(want, "<a x=\"1 2\"><b>[café \u{1F600}\nz\nq]/<c>//");
        for chunk in 1..9 {
            assert_eq!(collect(xml, chunk).unwrap(), want, "chunk {chunk}");
        }
    }

    #[test]
    fn crlf_split_across_reads_is_one_newline() {
        let xml = b"<a>x\r\ny</a>";
        for chunk in 1..6 {
            assert_eq!(collect(xml, chunk).unwrap(), "<a>[x\ny]/", "{chunk}");
        }
    }

    #[test]
    fn xml_config_pinned() {
        let clock = Budget::default().start();
        let rd: XmlReader<'_, &[u8]> = XmlReader::new(&b""[..], "t", &Limits::default(), &clock);
        let c = rd.rd.config();
        assert!(c.check_end_names);
        assert!(!c.allow_unmatched_ends);
        assert!(c.check_comments);
        assert!(!c.allow_dangling_amp);
        assert!(!c.trim_text_start);
        assert!(!c.trim_text_end);
        assert!(!c.expand_empty_elements);
        assert!(!c.trim_markup_names_in_closing_tags);
    }

    #[test]
    fn name_production() {
        for ok in ["a", "a1", "_x", "a-b.c", "p:a", "\u{e9}l", "\u{4e2d}"] {
            assert!(split_qname(ok).is_some(), "{ok}");
        }
        for bad in [
            "", "1a", "-a", ".a", "a b", "a:", ":a", "a:b:c", "a<b", "a&b", "\u{b7}a",
        ] {
            assert!(split_qname(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn references() {
        assert_eq!(decode_ref("amp"), Some(Ok('&')));
        assert_eq!(decode_ref("#65"), Some(Ok('A')));
        assert_eq!(decode_ref("#x1F600"), Some(Ok('\u{1F600}')));
        assert_eq!(decode_ref("#0"), Some(Err(())));
        assert_eq!(decode_ref("#xD800"), Some(Err(())));
        assert_eq!(decode_ref("#x110000"), Some(Err(())));
        for bad in ["", "foo", "#", "#x", "#X41", "#4a", "AMP"] {
            assert_eq!(decode_ref(bad), None, "{bad}");
        }
    }

    #[test]
    fn namespaces_resolve_by_uri() {
        assert_eq!(
            classify_ns("http://schemas.openxmlformats.org/spreadsheetml/2006/main"),
            Ns::Main
        );
        assert_eq!(
            classify_ns("http://purl.oclc.org/ooxml/spreadsheetml/main"),
            Ns::Main
        );
        assert_eq!(
            classify_ns("http://schemas.microsoft.com/office/spreadsheetml/2014/revision"),
            Ns::Ext(Ext::Xr)
        );
        assert_eq!(
            classify_ns("http://schemas.microsoft.com/office/spreadsheetml/2014/revisionX"),
            Ns::Other
        );
        assert_eq!(
            classify_ns("HTTP://schemas.openxmlformats.org/spreadsheetml/2006/main"),
            Ns::Other
        );
        assert_eq!(classify_ns(""), Ns::Other);
    }
}
