//! ZPL emulator: `^XA … ^XZ` formats with `^PW ^LL ^MN ^MM ^PR ^PQ ^FO`, `^GF`
//! (hex, B64 and bounded Z64; ACS is not a `^GF` encoding) and `^FS`, plus `~SD ~TA ~JC ~JA ~HS ~HI`.
//! Other commands are recorded in `options_seen` and otherwise ignored.
//!
//! The parser is incremental: bytes may arrive in any chunking, with the same result and
//! linear cost. Every size it reads from the stream is bounded, so a hostile or buggy
//! stream cannot make it allocate much. Commands end where the next `^` or `~` starts;
//! commands without parameters, `~SDnn` and `~TA[-]nnn` also end at their fixed length,
//! so a trailing `^XZ` or `~HS` acts at once. Like a printer, a trailing `~SD5` waits for
//! its second digit.

use std::collections::BTreeMap;
use std::io::Read;

use flate2::read::ZlibDecoder;

/// Largest page the emulator accepts, in dots (both directions).
pub const MAX_DOTS: u32 = 8192;
/// Largest single command (parameters and graphic data), in bytes.
pub const MAX_COMMAND_BYTES: usize = 8 * 1024 * 1024;
/// Largest total of graphic data kept for one format, in bytes.
pub const MAX_FORMAT_GRAPHIC_BYTES: usize = 16 * 1024 * 1024;
/// Most entries kept in [`ZplFormat::options_seen`]; values are cut to
/// [`MAX_OPTION_VALUE_BYTES`].
pub const MAX_OPTIONS_SEEN: usize = 64;
/// Longest value kept in [`ZplFormat::options_seen`].
pub const MAX_OPTION_VALUE_BYTES: usize = 256;

/// A complete label format received from the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZplFormat {
    /// Print width (`^PW`), dots.
    pub width: u32,
    /// Label length (`^LL`), dots.
    pub length: u32,
    /// Copies (`^PQ`), at least 1.
    pub copies: u32,
    /// Packed 1-bit raster, MSB-first, 1 = black, stride `ceil(width / 8)`, exactly
    /// `stride * length` bytes (empty only when width or length is 0).
    pub raster: Vec<u8>,
    /// Other commands seen in the format, with their last parameters.
    pub options_seen: BTreeMap<String, String>,
}

/// Something the emulator wants the device to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZplAction {
    /// A format is complete and goes to the print buffer.
    Format(ZplFormat),
    /// Host asked for `~HS`.
    HostStatus,
    /// Host asked for `~HI`.
    HostIdentification,
    /// `~JA`: cancel all formats in the buffer.
    CancelAll,
    /// Feed one blank label (~PH).
    FeedBlank,
    /// `~JC`: calibrate.
    Calibrate,
    /// `~SD nn`: darkness 0..=30.
    Darkness(u8),
    /// `~TA nnn`: tear-off adjust in dots.
    TearOff(i32),
    /// A command the emulator could not accept; the format is dropped.
    Error(String),
}

/// A graphic field, drawn when the format ends.
struct Graphic {
    x: u32,
    y: u32,
    per_row: usize,
    data: Vec<u8>,
}

#[derive(Default)]
struct Current {
    width: u32,
    length: u32,
    copies: u32,
    field_origin: (u32, u32),
    graphics: Vec<Graphic>,
    graphic_bytes: usize,
    options_seen: BTreeMap<String, String>,
}

impl Current {
    fn finish(self) -> Result<ZplFormat, String> {
        let raster = if self.width == 0 || self.length == 0 {
            if !self.graphics.is_empty() {
                return Err("^GF without ^PW and ^LL".into());
            }
            Vec::new()
        } else {
            let stride = (self.width as usize).div_ceil(8);
            let mut canvas = vec![0u8; crate::engine::checked_len(self.width, self.length)?];
            for g in &self.graphics {
                draw(&mut canvas, stride, self.width, self.length, g);
            }
            canvas
        };
        Ok(ZplFormat {
            width: self.width,
            length: self.length,
            copies: self.copies.max(1),
            raster,
            options_seen: self.options_seen,
        })
    }
}

/// OR a graphic into the canvas, clipped at the right and bottom edges like a printer.
fn draw(canvas: &mut [u8], stride: usize, width: u32, length: u32, g: &Graphic) {
    if g.x >= width || g.y >= length {
        return;
    }
    // Both below MAX_DOTS, so the sums below cannot overflow even on 32-bit targets.
    let (x0, y0, width, length) = (g.x as usize, g.y as usize, width as usize, length as usize);
    let visible_bytes = (width - x0).div_ceil(8).min(g.per_row);
    for (r, row) in g.data.chunks(g.per_row).enumerate() {
        let y = y0 + r;
        if y >= length {
            break;
        }
        for (i, &byte) in row[..visible_bytes].iter().enumerate() {
            if byte == 0 {
                continue;
            }
            for bit in 0..8 {
                let x = x0 + i * 8 + bit;
                if byte & (0x80 >> bit) != 0 && x < width {
                    canvas[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
    }
}

/// Incremental ZPL parser.
#[derive(Default)]
pub struct ZplEmulator {
    /// Received bytes; `buf[pos..]` is not yet consumed.
    buf: Vec<u8>,
    pos: usize,
    /// How far past `pos` the search for the next command start has already looked.
    scanned: usize,
    /// Dropping an oversized command until the next command starts.
    skipping: bool,
    current: Option<Current>,
}

fn is_prefix(b: u8) -> bool {
    b == b'^' || b == b'~'
}

impl ZplEmulator {
    /// A new emulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget any partial command and open format (power cycle).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feed bytes; returns the actions completed by them.
    pub fn feed(&mut self, data: &[u8]) -> Vec<ZplAction> {
        let mut out = Vec::new();
        // Compact only once at least half the buffer is consumed, so each byte is moved
        // a bounded number of times.
        if self.pos > 0 && self.pos * 2 >= self.buf.len() {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
        loop {
            if self.skipping {
                match self.buf[self.pos..].iter().position(|&b| is_prefix(b)) {
                    Some(p) => {
                        self.pos += p;
                        self.skipping = false;
                    }
                    None => {
                        self.pos = self.buf.len();
                        break;
                    }
                }
            }
            // Find the start of the next command; bytes before it are ignored.
            let Some(start) = self.buf[self.pos..].iter().position(|&b| is_prefix(b)) else {
                self.pos = self.buf.len();
                self.scanned = 0;
                break;
            };
            if start > 0 {
                self.pos += start;
                self.scanned = 0;
            }
            let pending = &self.buf[self.pos..];
            let from = self.scanned.max(1);
            let next = pending
                .get(from..)
                .and_then(|rest| rest.iter().position(|&b| is_prefix(b)))
                .map(|p| p + from);
            let fixed = fixed_len(pending).filter(|&n| pending.len() >= n);
            let end = match (next, fixed) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let Some(end) = end else {
                self.scanned = pending.len();
                if pending.len() > MAX_COMMAND_BYTES {
                    out.push(ZplAction::Error("command too long".into()));
                    self.current = None;
                    self.pos = self.buf.len();
                    self.scanned = 0;
                    self.skipping = true;
                }
                break;
            };
            self.scanned = 0;
            let (cmd_start, cmd_end) = (self.pos, self.pos + end);
            self.pos = cmd_end;
            if end > MAX_COMMAND_BYTES {
                out.push(ZplAction::Error("command too long".into()));
                self.current = None;
                continue;
            }
            Self::command(&mut self.current, &self.buf[cmd_start..cmd_end], &mut out);
        }
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        out
    }

    fn command(current: &mut Option<Current>, cmd: &[u8], out: &mut Vec<ZplAction>) {
        if cmd.len() < 3 {
            return;
        }
        let prefix = cmd[0];
        let name = [cmd[1].to_ascii_uppercase(), cmd[2].to_ascii_uppercase()];
        let params = &cmd[3..];
        let text = || String::from_utf8_lossy(params).trim().to_string();
        match (prefix, &name) {
            (b'~', b"HS") => out.push(ZplAction::HostStatus),
            (b'~', b"HI") => out.push(ZplAction::HostIdentification),
            (b'~', b"JA") => {
                *current = None;
                out.push(ZplAction::CancelAll);
            }
            (b'~', b"PH") => out.push(ZplAction::FeedBlank),
            (b'~', b"JC") => out.push(ZplAction::Calibrate),
            (b'~', b"SD") => match text().parse::<u8>() {
                Ok(v) if v <= 30 => out.push(ZplAction::Darkness(v)),
                _ => out.push(ZplAction::Error(format!("~SD {}", text()))),
            },
            (b'~', b"TA") => match text().parse::<i32>() {
                Ok(v) if (-120..=120).contains(&v) => out.push(ZplAction::TearOff(v)),
                _ => out.push(ZplAction::Error(format!("~TA {}", text()))),
            },
            (b'^', b"XA") => {
                *current = Some(Current {
                    copies: 1,
                    ..Default::default()
                })
            }
            (b'^', b"XZ") => {
                if let Some(c) = current.take() {
                    out.push(match c.finish() {
                        Ok(f) => ZplAction::Format(f),
                        Err(e) => ZplAction::Error(e),
                    });
                }
            }
            _ => {
                let Some(c) = current.as_mut() else { return };
                if let Err(e) = Self::format_command(c, prefix, &name, params) {
                    out.push(ZplAction::Error(e));
                    *current = None;
                }
            }
        }
    }

    fn format_command(
        c: &mut Current,
        prefix: u8,
        name: &[u8; 2],
        params: &[u8],
    ) -> Result<(), String> {
        let name_str = format!("{}{}", prefix as char, String::from_utf8_lossy(name));
        // Omitted parameters take their default, as on a printer.
        let num = |s: Option<&str>, default: Option<u32>| -> Result<u32, String> {
            match s.map(str::trim) {
                None | Some("") => default.ok_or_else(|| format!("{name_str}: missing value")),
                Some(v) => v
                    .parse::<u32>()
                    .map_err(|_| format!("{name_str}: bad number `{v}`")),
            }
        };
        let is_graphic = (prefix, name) == (b'^', b"GF");
        let text = if is_graphic {
            String::new()
        } else {
            String::from_utf8_lossy(params).into_owned()
        };
        let mut fields = text.split(',');
        match (prefix, name) {
            (b'^', b"PW") => {
                let w = num(fields.next(), None)?;
                if w == 0 || w > MAX_DOTS {
                    return Err(format!("^PW {w} out of range"));
                }
                c.width = w;
            }
            (b'^', b"LL") => {
                let l = num(fields.next(), None)?;
                if l == 0 || l > crate::engine::MAX_LENGTH_DOTS {
                    return Err(format!("^LL {l} out of range"));
                }
                c.length = l;
            }
            (b'^', b"PQ") => c.copies = num(fields.next(), Some(1))?.clamp(1, 99_999),
            (b'^', b"FO") => {
                let x = num(fields.next(), Some(0))?;
                let y = num(fields.next(), Some(0))?;
                c.field_origin = (x, y);
            }
            (b'^', b"FS") => {}
            (b'^', b"GF") => Self::graphic(c, params)?,
            _ => {
                if c.options_seen.len() < MAX_OPTIONS_SEEN || c.options_seen.contains_key(&name_str)
                {
                    let mut v = text.trim().to_string();
                    if v.len() > MAX_OPTION_VALUE_BYTES {
                        let mut cut = MAX_OPTION_VALUE_BYTES;
                        while !v.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        v.truncate(cut);
                    }
                    c.options_seen.insert(name_str, v);
                }
            }
        }
        Ok(())
    }

    fn graphic(c: &mut Current, params: &[u8]) -> Result<(), String> {
        let parts: Vec<&[u8]> = params.splitn(5, |&b| b == b',').collect();
        let part = |i: usize| parts.get(i).copied().unwrap_or(b"");
        let field = |i: usize, what: &str| -> Result<usize, String> {
            std::str::from_utf8(part(i))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .ok_or_else(|| format!("^GF {what}"))
        };
        let kind = part(0).trim_ascii();
        let total = field(1, "total")?;
        let _field_count = field(2, "field count")?;
        let per_row = field(3, "bytes per row")?;
        let data = part(4);
        if total == 0
            || per_row == 0
            || per_row > total
            || !total.is_multiple_of(per_row)
            || total > MAX_COMMAND_BYTES
        {
            return Err(format!("^GF sizes total {total}, per row {per_row}"));
        }
        if c.graphic_bytes + total > MAX_FORMAT_GRAPHIC_BYTES {
            return Err("graphic data for this format exceeds the limit".into());
        }
        let decoded = decode_graphic(kind, total, data)?;
        c.graphic_bytes += total;
        c.graphics.push(Graphic {
            x: c.field_origin.0,
            y: c.field_origin.1,
            per_row,
            data: decoded,
        });
        Ok(())
    }
}

fn decode_graphic(kind: &[u8], total: usize, data: &[u8]) -> Result<Vec<u8>, String> {
    match kind {
        b"A" if data.starts_with(b":Z64:") => decode_z64(data, total),
        b"A" if data.starts_with(b":B64:") => {
            let encoded = data.strip_prefix(b":B64:").ok_or("missing :B64: prefix")?;
            let decoded = decode_base64(encoded)?;
            if decoded.len() != total {
                return Err("B64 decoded length mismatch".into());
            }
            Ok(decoded)
        }
        b"A" => decode_hex(data, total),

        b"Z64" => decode_z64(data, total),
        _ => Err(format!(
            "unsupported ^GF compression {}",
            String::from_utf8_lossy(kind)
        )),
    }
}

fn decode_z64(data: &[u8], total: usize) -> Result<Vec<u8>, String> {
    let encoded = data.strip_prefix(b":Z64:").ok_or("missing :Z64: prefix")?;
    let separator = encoded
        .iter()
        .rposition(|byte| *byte == b':')
        .ok_or("missing Z64 CRC")?;
    let (base64, crc_text) = encoded.split_at(separator);
    let crc_text = &crc_text[1..];
    if crc_text.len() != 4 {
        return Err("Z64 CRC must have four hex digits".into());
    }
    let expected = u16::from_str_radix(
        std::str::from_utf8(crc_text).map_err(|_| "Z64 CRC is not ASCII")?,
        16,
    )
    .map_err(|_| "Z64 CRC is not hexadecimal")?;
    if crc16_ccitt(base64) != expected {
        return Err("Z64 CRC mismatch".into());
    }
    let compressed = decode_base64(base64)?;
    let mut decoded = Vec::new();
    ZlibDecoder::new(compressed.as_slice())
        .take(total as u64 + 1)
        .read_to_end(&mut decoded)
        .map_err(|error| format!("invalid Z64 zlib stream: {error}"))?;
    if decoded.len() != total {
        return Err("Z64 decoded length mismatch".into());
    }
    Ok(decoded)
}

fn decode_hex(data: &[u8], total: usize) -> Result<Vec<u8>, String> {
    let mut decoded = Vec::with_capacity(total);
    let mut high = None;
    for &byte in data.iter().filter(|byte| !byte.is_ascii_whitespace()) {
        let value = hex(byte).ok_or("^GFA data is not hex")?;
        match high.take() {
            None => high = Some(value),
            Some(high) => {
                if decoded.len() == total {
                    return Err("^GFA has more data than its total".into());
                }
                decoded.push((high << 4) | value);
            }
        }
    }
    if high.is_some() || decoded.len() != total {
        return Err("^GFA data is not exactly total*2 hex digits".into());
    }
    Ok(decoded)
}

fn decode_base64(data: &[u8]) -> Result<Vec<u8>, String> {
    let data = data
        .iter()
        .filter(|byte| !byte.is_ascii_whitespace())
        .copied()
        .collect::<Vec<_>>();
    if !data.len().is_multiple_of(4) {
        return Err("base64 length is not a multiple of four".into());
    }
    let mut output = Vec::with_capacity(data.len() / 4 * 3);
    for (index, quartet) in data.as_chunks::<4>().0.iter().enumerate() {
        let padding = quartet.iter().filter(|byte| **byte == b'=').count();
        if padding > 2 || (padding > 0 && index + 1 != data.len() / 4) {
            return Err("invalid base64 padding".into());
        }
        if quartet[..4 - padding].contains(&b'=') {
            return Err("base64 padding inside quartet".into());
        }
        let values = quartet
            .iter()
            .map(|byte| {
                if *byte == b'=' {
                    Ok(0)
                } else {
                    base64_value(*byte).ok_or_else(|| "invalid base64".to_string())
                }
            })
            .collect::<Result<Vec<_>, String>>()?;
        let value = (u32::from(values[0]) << 18)
            | (u32::from(values[1]) << 12)
            | (u32::from(values[2]) << 6)
            | u32::from(values[3]);
        output.push((value >> 16) as u8);
        if padding < 2 {
            output.push((value >> 8) as u8);
        }
        if padding == 0 {
            output.push(value as u8);
        }
    }
    Ok(output)
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc = 0xFFFF;
    for byte in data {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x1021
            };
        }
    }
    crc
}

/// Total length of commands whose length is known from their name, given the bytes of
/// a command that starts at `cmd[0]`.
fn fixed_len(cmd: &[u8]) -> Option<usize> {
    if cmd.len() < 3 {
        return None;
    }
    let name = [cmd[1].to_ascii_uppercase(), cmd[2].to_ascii_uppercase()];
    match (cmd[0], &name) {
        (b'^', b"XA" | b"XZ" | b"FS") | (b'~', b"HS" | b"HI" | b"JA" | b"JC" | b"PH") => Some(3),
        (b'~', b"SD") => Some(5), // ~SDnn
        // ~TAnnn, optionally signed: ~TA-120
        (b'~', b"TA") => match cmd.get(3) {
            None => None,
            Some(b'-' | b'+') => Some(7),
            Some(_) => Some(6),
        },
        _ => None,
    }
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Values reported by `~HS`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostStatus {
    /// Paper out.
    pub paper_out: bool,
    /// Paused.
    pub paused: bool,
    /// Label length in dots.
    pub label_length: u32,
    /// Formats waiting in the receive buffer.
    pub formats_in_buffer: u32,
    /// Head (cover) open.
    pub head_up: bool,
    /// Ribbon out.
    pub ribbon_out: bool,
    /// Labels remaining in the current batch.
    pub labels_remaining: u32,
}

impl HostStatus {
    /// The three-line `~HS` reply (field order per docs/standards/zpl.md).
    pub fn reply(&self) -> Vec<u8> {
        let f = |b: bool| u8::from(b);
        format!(
            "\x02030,{},{},{:04},{:03},0,0,0,000,0,0,0\x03\r\n\x02001,0,{},{},0,2,4,0,{:08},1,000\x03\r\n\x021234,0\x03\r\n",
            f(self.paper_out), f(self.paused), self.label_length.min(9999), self.formats_in_buffer.min(999),
            f(self.head_up), f(self.ribbon_out), self.labels_remaining.min(99_999_999)
        )
        .into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gfa(width: u32, rows: &[&[u8]]) -> String {
        let per_row = (width as usize).div_ceil(8);
        let mut hexdata = String::new();
        for r in rows {
            for b in *r {
                hexdata.push_str(&format!("{b:02X}"));
            }
        }
        format!(
            "^FO0,0^GFA,{},{},{},{}^FS",
            per_row * rows.len(),
            per_row * rows.len(),
            per_row,
            hexdata
        )
    }

    #[test]
    fn long_labels_are_bounded_by_length_and_area() {
        let mut emulator = ZplEmulator::new();
        let actions = emulator.feed(b"^XA^PW800^LL16000^FO0,15999^GFA,1,1,1,FF^FS^XZ");
        let ZplAction::Format(page) = &actions[0] else {
            panic!("{actions:?}");
        };
        assert_eq!(
            (page.width, page.length, page.raster.len()),
            (800, 16000, 1_600_000)
        );
        assert_eq!(page.raster[1_599_900], 0xff);
        for stream in [b"^XA^PW8192^LL32000^XZ".as_slice(), b"^XA^PW800^LL32001^XZ"] {
            let mut emulator = ZplEmulator::new();
            assert!(
                emulator
                    .feed(stream)
                    .iter()
                    .any(|a| matches!(a, ZplAction::Error(_)))
            );
        }
    }

    #[test]
    fn decodes_a_graphic_field_in_any_chunking() {
        let z = format!(
            "^XA^PW16^LL3{}^PQ2^XZ",
            gfa(16, &[&[0xFF, 0x00], &[0x81, 0x01], &[0x00, 0x80]])
        );
        for chunk in [1usize, 3, 7, 1000] {
            let mut e = ZplEmulator::new();
            let mut acts = Vec::new();
            for part in z.as_bytes().chunks(chunk) {
                acts.extend(e.feed(part));
            }
            let fmt = acts
                .iter()
                .find_map(|a| {
                    if let ZplAction::Format(f) = a {
                        Some(f.clone())
                    } else {
                        None
                    }
                })
                .expect("format");
            assert_eq!((fmt.width, fmt.length, fmt.copies), (16, 3, 2));
            assert_eq!(
                fmt.raster,
                vec![0xFF, 0x00, 0x81, 0x01, 0x00, 0x80],
                "chunk {chunk}"
            );
        }
    }

    #[test]
    fn field_origin_offsets_and_clipping() {
        let mut e = ZplEmulator::new();
        let acts = e.feed(b"^XA^PW16^LL2^FO4,1^GFA,2,2,1,FF80^FS^XZ");
        let ZplAction::Format(f) = &acts[0] else {
            panic!("{acts:?}")
        };
        // Row 0 of the field lands on y=1 at x=4..12; row 1 would be y=2 and is clipped.
        assert_eq!(f.raster, vec![0x00, 0x00, 0x0F, 0xF0]);
    }

    #[test]
    fn control_commands_and_status() {
        let mut e = ZplEmulator::new();
        let acts = e.feed(b"~SD15~TA-10~HS~HI~JC~JA");
        assert_eq!(
            acts,
            vec![
                ZplAction::Darkness(15),
                ZplAction::TearOff(-10),
                ZplAction::HostStatus,
                ZplAction::HostIdentification,
                ZplAction::Calibrate,
                ZplAction::CancelAll
            ]
        );
        let r = HostStatus {
            paper_out: true,
            labels_remaining: 3,
            ..Default::default()
        }
        .reply();
        let text = String::from_utf8(r).unwrap_or_default();
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("\x02030,1,0,"));
        assert!(lines[1].ends_with(",00000003,1,000\x03"));
    }

    fn feed_all(e: &mut ZplEmulator, data: &[u8], chunk: usize) -> Vec<ZplAction> {
        data.chunks(chunk.max(1)).flat_map(|c| e.feed(c)).collect()
    }

    fn formats(acts: &[ZplAction]) -> Vec<&ZplFormat> {
        acts.iter()
            .filter_map(|a| {
                if let ZplAction::Format(f) = a {
                    Some(f)
                } else {
                    None
                }
            })
            .collect()
    }

    fn errors(acts: &[ZplAction]) -> usize {
        acts.iter()
            .filter(|a| matches!(a, ZplAction::Error(_)))
            .count()
    }

    #[test]
    fn hostile_streams_are_bounded_and_rejected() {
        // Each input on a fresh emulator, so one cannot mask another.
        for bad in [
            "^XA^GFA,2,2,1,FFFF^XZ",
            "^XA^PW16^LL1^GFA,2,2,2,FFF^XZ",
            "^XA^PW16^LL1^GFA,3,3,2,FFFFFF^XZ",
            "^XA^PW99999^XZ",
            "^XA^PW16^LL1^GFA,99999999999,1,1,FF^XZ",
            "^XA^PW16^LL1^GFB,2,2,2,ab^XZ",
            "^XA^PW16^LL1^FO-5,0^XZ",
            "^XA^PW16^LL1^GFA,1,1,1,FFFF^XZ",
            "^XA^PW^XZ",
            "~SD99",
            "~TAabc",
        ] {
            let acts = ZplEmulator::new().feed(bad.as_bytes());
            assert_eq!(errors(&acts), 1, "{bad}: {acts:?}");
            assert!(formats(&acts).is_empty(), "{bad}: {acts:?}");
        }
        // Garbage without any command prefix is discarded.
        assert!(ZplEmulator::new().feed(&[0u8; 4096]).is_empty());
    }

    #[test]
    fn cost_is_linear_in_any_chunking() {
        // Many short commands in one write, and one long command in small writes: both
        // took seconds to minutes with a quadratic parser.
        let started = std::time::Instant::now();
        let mut e = ZplEmulator::new();
        let many = format!("^XA^PW8^LL1{}^XZ", "^FS".repeat(400_000));
        assert_eq!(formats(&e.feed(many.as_bytes())).len(), 1);
        let long = format!("^XA^PW8^LL1^FD{}^FS^XZ", "x".repeat(4 * 1024 * 1024));
        assert_eq!(formats(&feed_all(&mut e, long.as_bytes(), 64)).len(), 1);
        let gfa = format!(
            "^XA^PW8192^LL256^GFA,262144,262144,1024,{}^FS^XZ",
            "A5".repeat(262_144)
        );
        assert_eq!(formats(&feed_all(&mut e, gfa.as_bytes(), 512)).len(), 1);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn command_limit_does_not_depend_on_chunking() {
        let huge = format!(
            "^XA^PW8^LL1^FD{}^FS^XZ^XA^PW8^LL1^XZ",
            "x".repeat(MAX_COMMAND_BYTES + 10)
        );
        for chunk in [huge.len(), 4096, 100_000] {
            let mut e = ZplEmulator::new();
            let acts = feed_all(&mut e, huge.as_bytes(), chunk);
            assert_eq!(errors(&acts), 1, "chunk {chunk}");
            // The oversized format is dropped; the next one still parses.
            assert_eq!(formats(&acts).len(), 1, "chunk {chunk}");
            assert!(e.buf.capacity() < 3 * MAX_COMMAND_BYTES, "chunk {chunk}");
        }
        // Graphic data larger than the command limit fails the same way whole or chunked.
        let total = 4_718_592; // 4.5 MiB of bytes is 9 MiB of hex digits
        let gfa = format!(
            "^XA^PW8192^LL8192^GFA,{total},{total},1024,{}^FS^XZ",
            "0".repeat(total * 2)
        );
        for chunk in [gfa.len(), 8192] {
            let acts = feed_all(&mut ZplEmulator::new(), gfa.as_bytes(), chunk);
            assert_eq!(
                (errors(&acts), formats(&acts).len()),
                (1, 0),
                "chunk {chunk}"
            );
        }
    }

    #[test]
    fn canvas_is_always_stride_times_length() {
        let acts = ZplEmulator::new().feed(b"^XA^PW16^LL2^XZ");
        assert_eq!(formats(&acts)[0].raster, vec![0; 4]);
        // ^PW after the graphic re-lays it out instead of dropping it.
        let acts = ZplEmulator::new().feed(b"^XA^PW16^LL1^FO0,0^GFA,1,1,1,FF^FS^PW8^XZ");
        assert_eq!(formats(&acts)[0].raster, vec![0xFF]);
        // A non-aligned origin clipped at the right edge.
        let acts = ZplEmulator::new().feed(b"^XA^PW10^LL1^FO3,0^GFA,2,2,2,FFFF^FS^XZ");
        assert_eq!(formats(&acts)[0].raster, vec![0x1F, 0xC0]);
        // An origin far outside the label draws nothing and cannot overflow.
        let acts =
            ZplEmulator::new().feed(b"^XA^PW8^LL1^FO4294967295,4294967295^GFA,1,1,1,FF^FS^XZ");
        assert_eq!(formats(&acts)[0].raster, vec![0]);
    }

    #[test]
    fn fixed_length_controls_and_defaults() {
        let mut e = ZplEmulator::new();
        assert_eq!(e.feed(b"~TA-120"), vec![ZplAction::TearOff(-120)]);
        assert_eq!(e.feed(b"~TA005"), vec![ZplAction::TearOff(5)]);
        // A trailing ~SD waits for its second digit, like a printer.
        assert!(e.feed(b"~SD1").is_empty());
        assert_eq!(e.feed(b"5"), vec![ZplAction::Darkness(15)]);
        // Omitted parameters take their defaults.
        let acts = e.feed(b"^XA^PW8^LL2^FO,1^PQ^GFA,1,1,1,80^FS^XZ");
        let f = formats(&acts)[0];
        assert_eq!((f.copies, f.raster.clone()), (1, vec![0x00, 0x80]));
    }

    #[test]
    fn options_seen_is_capped() {
        let mut z = String::from("^XA^PW8^LL1");
        for i in 0..200 {
            z.push_str(&format!(
                "^A{}{}",
                (b'A' + (i % 26) as u8) as char,
                "y".repeat(1000)
            ));
            z.push_str(&format!("^C{}x", (b'A' + (i / 26) as u8) as char));
        }
        z.push_str("^XZ");
        let acts = ZplEmulator::new().feed(z.as_bytes());
        let f = formats(&acts)[0];
        assert!(f.options_seen.len() <= MAX_OPTIONS_SEEN);
        assert!(
            f.options_seen
                .values()
                .all(|v| v.len() <= MAX_OPTION_VALUE_BYTES)
        );
    }

    #[test]
    fn reset_forgets_partial_input() {
        let mut e = ZplEmulator::new();
        assert!(e.feed(b"^XA^PW8^LL1^GFA,1,1,1,F").is_empty());
        e.reset();
        assert!(e.feed(b"0^FS^XZ").is_empty());
    }

    #[test]
    fn decodes_z64_and_b64_in_a_fields() {
        for field in [
            b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,:Z64:eJxrAAAAgQCB:9639^FS^XZ".as_slice(),
            b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,:B64:gA==^FS^XZ".as_slice(),
        ] {
            let mut e = ZplEmulator::new();
            let actions = e.feed(field);
            let format = formats(&actions)[0];
            assert_eq!(format.raster, vec![0x80]);
        }
    }

    #[test]
    fn rejects_bad_z64_crc_and_bounded_streams() {
        let actions =
            ZplEmulator::new().feed(b"^XA^PW8^LL1^GFZ64,1,1,1,:Z64:eJxrAAAAgQCB:0000^FS^XZ");
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, ZplAction::Error(_)))
        );
        assert_eq!(decode_base64(b"gA=").ok(), None);
        assert_eq!(decode_base64(b"g!==").ok(), None);
    }
}
