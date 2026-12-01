//! Strict framing readers for the printer drivers' job bytes (included by the driver tests
//! and by the core driver gate with `#[path = "../../../tests/corpus/framing.rs"] mod framing;`).
//!
//! The shared gate in `gate.rs` measures the bytes around the graphic block and allows a size
//! budget for the block itself, so a byte that changes with the raster could hide inside
//! that tolerance. A reader here accounts for every byte of a job instead. It has three layers:
//!
//! 1. **Framing (L1).** The reader consumes the whole job. Every command token must equal
//!    the token of a blank job, and every length, count or row field the reader accepts is
//!    recomputed from the geometry or from the payload it walked. Anything else is an error.
//! 2. **Pixels (L2).** The reader decodes the graphic data, including the compressed forms
//!    (hex, PackBits, `ETB` runs, repeat and empty rows), and the decoded pixels must equal
//!    the raster the test sent. This only shows that our own encoder and reader agree; both
//!    follow the same vendor documents, so it is a consistency check, not printer evidence.
//! 3. **Emulator (L3).** Still the job of each driver test, as a pixel sink.
//!
//! Three separate claims are made, and they are not the same strength:
//!
//! - **Geometry.** Each reader reports a [`Block`] (bytes per row, rows) for every graphic block
//!   it walked, measured from the job's own length, count and row fields. A driver test passes
//!   the blocks its own fixture implies (stride, rows and any chunking it configured), written
//!   in the test and never read back from a job, so a wrong or row-dependent header cannot pass
//!   just because the same encoder wrote it into the blank job too. Where a test cannot name
//!   the geometry (the core gate), it checks only that jobs agree with each other.
//! - **Codec validity.** The graphic data decodes, under the documented codec, to the expected
//!   pixels.
//! - **Canonical packetization.** On top of validity, some readers refuse streams that decode
//!   correctly but are not the one form our encoder writes (runs that are not maximal, a literal
//!   run where a repeat run is shorter, a blank line that is not `Z`, an `ETB` row that is not
//!   shorter). That is a statement about this encoder, not a vendor rule: a stream a printer
//!   accepts may still fail it.
//!
//! The expected pixels (`wire`) are independent of the driver for every language except
//! Brother P-touch, whose test builds the head lines with the driver crate's own `place_row`
//! helper (the same function the encoder uses). There the pixel check shows the bytes carry what
//! that helper produces, not that the mirroring and centring are right.
//!
//! The readers are plain functions over bytes, written from the driver documentation in
//! `docs/crates/reyin-driver-*.md` and `docs/standards/`, and import no driver or simulator code,
//! so a new unknown byte cannot hide inside the tolerance of an old reader. The gate has no
//! firmware coverage: a reader accepting a job says nothing about what a real printer does with it.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, missing_docs)]

/// One graphic block as a reader measured it: `stride` bytes per wire row and `rows` rows. The
/// reader takes them from the job's own fields (a `^GF` total over its row width, a `GW` or
/// `GS v 0` size, the `ESC D` byte count with the rows that follow it) or from the rows it walked
/// (the lines of one Brother page, the image rows of one Niimbot print block). For Brother and
/// Niimbot, a row width the caller passes to the reader is enforced on every row and then reported
/// as the stride; without one, the width is learned from the first data row (0 if there is none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub stride: usize,
    pub rows: usize,
}

/// What one reader found in a job.
#[derive(Debug, PartialEq, Eq)]
pub struct Parsed {
    /// Every command of the job in order. Row records, whose form legitimately follows the
    /// pixels, are replaced by one fixed marker after the reader checked their form.
    pub tokens: Vec<Vec<u8>>,
    /// The decoded graphic data, as it sits on the wire (before any polarity or placement).
    pub pixels: Vec<u8>,
    /// The graphic blocks in job order, as the job's own fields describe them.
    pub blocks: Vec<Block>,
}

/// A reader: job bytes in, tokens, pixels and blocks out, or the first byte it cannot account for.
pub type Reader<'a> = &'a dyn Fn(&[u8]) -> Result<Parsed, String>;

/// Check a driver against the strict reader: for every raster, the blocks equal `blocks`, the
/// command tokens equal those of a blank job and the decoded pixels equal `wire(raster)`. Returns
/// the number of rasters checked. `rasters` must be non-empty and all of one size.
///
/// `blocks` is the geometry the caller derives from its own fixture (the stride, the rows and the
/// chunking it configured), written out by the test. It is compared with what the reader measured
/// in the job, so the geometry check does not rest on the blank job, which the same encoder wrote.
/// It must also account for every byte `wire` returns, so a test cannot name a geometry that
/// leaves part of the wire raster unmeasured.
pub fn check_rasters(
    name: &str,
    read: Reader<'_>,
    encode: &dyn Fn(&str, &[u8]) -> Vec<u8>,
    wire: &dyn Fn(&[u8]) -> Vec<u8>,
    blocks: &[Block],
    rasters: &[(String, Vec<u8>)],
) -> usize {
    let len = rasters.first().expect("rasters").1.len();
    let zeros = vec![0u8; len];
    let wire_len: usize = blocks.iter().map(|b| b.stride * b.rows).sum();
    assert_eq!(
        wire_len,
        wire(&zeros).len(),
        "{name}: the expected geometry {blocks:?} does not cover the wire raster"
    );
    let blank = read(&encode("benign", &zeros))
        .unwrap_or_else(|error| panic!("{name}: the blank job is not well formed: {error}"));
    assert_eq!(
        blank.blocks, blocks,
        "{name}: blank job geometry differs from the fixture geometry"
    );
    assert_eq!(
        blank.pixels,
        wire(&zeros),
        "{name}: blank job pixels differ from the blank raster"
    );
    for (id, raster) in rasters {
        let parsed = read(&encode("benign", raster))
            .unwrap_or_else(|error| panic!("{name}: {id}: job is not well formed: {error}"));
        assert_eq!(
            parsed.blocks, blocks,
            "{name}: {id}: geometry differs from the fixture geometry"
        );
        assert_eq!(
            parsed.tokens, blank.tokens,
            "{name}: {id}: command tokens differ from a blank job"
        );
        assert_eq!(
            parsed.pixels,
            wire(raster),
            "{name}: {id}: decoded pixels differ from the input raster"
        );
    }
    rasters.len()
}

// ---- Shared helpers ----

/// The marker that stands for one checked row record in `Parsed::tokens`.
const ROW: &[u8] = b"<row>";

struct Cur<'a> {
    buf: &'a [u8],
    at: usize,
}

impl<'a> Cur<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, at: 0 }
    }

    fn done(&self) -> bool {
        self.at == self.buf.len()
    }

    fn rest(&self) -> &'a [u8] {
        &self.buf[self.at..]
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&end| end <= self.buf.len())
            .ok_or_else(|| {
                format!(
                    "{n} bytes wanted at offset {}, only {} left",
                    self.at,
                    self.buf.len() - self.at
                )
            })?;
        let taken = &self.buf[self.at..end];
        self.at = end;
        Ok(taken)
    }

    /// Consume exactly `expected` or fail.
    fn expect(&mut self, expected: &[u8]) -> Result<&'a [u8], String> {
        let at = self.at;
        let got = self.take(expected.len())?;
        if got == expected {
            Ok(got)
        } else {
            Err(format!(
                "expected {expected:02X?} at offset {at}, found {got:02X?}"
            ))
        }
    }

    fn starts_with(&self, prefix: &[u8]) -> bool {
        self.rest().starts_with(prefix)
    }
}

/// A canonical decimal number (no sign, no leading zero) ended by `sep`.
fn number(cur: &mut Cur<'_>, sep: u8) -> Result<usize, String> {
    let rest = cur.rest();
    let end = rest
        .iter()
        .position(|&b| b == sep)
        .ok_or("a number is not terminated")?;
    let digits = &rest[..end];
    if digits.is_empty()
        || digits.len() > 9
        || !digits.iter().all(u8::is_ascii_digit)
        || (digits.len() > 1 && digits[0] == b'0')
    {
        return Err(format!("not a canonical number: {digits:02X?}"));
    }
    let value = digits
        .iter()
        .fold(0usize, |acc, d| acc * 10 + usize::from(d - b'0'));
    cur.take(end + 1)?;
    Ok(value)
}

/// Strict uppercase hexadecimal, two digits per byte.
fn unhex(raw: &[u8]) -> Result<Vec<u8>, String> {
    fn nibble(b: u8) -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            other => Err(format!("not an uppercase hex digit: {other:#04x}")),
        }
    }
    if !raw.len().is_multiple_of(2) {
        return Err("odd number of hex digits".into());
    }
    raw.as_chunks::<2>()
        .0
        .iter()
        .map(|&[high, low]| Ok((nibble(high)? << 4) | nibble(low)?))
        .collect()
}

// ---- ZPL ----

type Z64Decoder<'a> = &'a dyn Fn(&str) -> Result<Vec<u8>, String>;

/// ZPL: `^`-separated commands. The graphic block is exactly `^FO0,y` `^GFA,total,total,stride,<data>`
/// `^FS`; `total` must equal `stride * rows` and the data must decode to `total` bytes (hex, or
/// `:Z64:` through `z64`, which also checks the CRC). With `z64 = None` a `:Z64:` body is only
/// checked for its shape and yields no pixels.
pub fn zpl(job: &[u8], z64: Option<Z64Decoder<'_>>) -> Result<Parsed, String> {
    if !job.is_ascii() {
        return Err("a ZPL job is ASCII text".into());
    }
    let text = std::str::from_utf8(job).map_err(|error| error.to_string())?;
    if text.contains('~') {
        return Err("a ~ command inside the job".into());
    }
    let mut parts = text.split('^');
    if parts.next() != Some("") {
        return Err("bytes before the first ^ command".into());
    }
    let (mut tokens, mut pixels) = (Vec::<Vec<u8>>::new(), Vec::new());
    let mut blocks = Vec::new();
    let mut need_fs = false;
    for part in parts {
        if part.is_empty() {
            return Err("an empty ^ command".into());
        }
        if need_fs {
            if part != "FS" {
                return Err(format!("^{part} follows a graphic field instead of ^FS"));
            }
            need_fs = false;
        }
        let Some(field) = part.strip_prefix("GF") else {
            tokens.push(format!("^{part}").into_bytes());
            continue;
        };
        if !tokens.last().is_some_and(|t| t.starts_with(b"^FO0,")) {
            return Err("a graphic field not directly after ^FO0,y".into());
        }
        let mut fields = field.splitn(5, ',');
        let kind = fields.next().unwrap_or_default();
        let mut num = || -> Result<usize, String> {
            let text = fields.next().ok_or("a ^GF field is missing")?;
            if text.is_empty()
                || text.len() > 9
                || !text.bytes().all(|b| b.is_ascii_digit())
                || (text.len() > 1 && text.starts_with('0'))
            {
                return Err(format!("not a canonical number: {text:?}"));
            }
            text.parse::<usize>().map_err(|error| error.to_string())
        };
        let (total, again, stride) = (num()?, num()?, num()?);
        let body = fields.next().ok_or("a ^GF field is missing")?;
        if kind != "A"
            || total != again
            || stride == 0
            || total == 0
            || !total.is_multiple_of(stride)
        {
            return Err(format!(
                "^GF operands {kind:?},{total},{again},{stride} are not one graphic field"
            ));
        }
        if body.contains(',') {
            return Err("a ^GF body holds a comma".into());
        }
        if let Some(rest) = body.strip_prefix(":Z64:") {
            match z64 {
                Some(decode) => {
                    let bytes = decode(body)?;
                    if bytes.len() != total {
                        return Err(format!("Z64 body holds {} bytes, not {total}", bytes.len()));
                    }
                    pixels.extend_from_slice(&bytes);
                }
                None => {
                    let (b64, crc) = rest.rsplit_once(':').ok_or("a Z64 body has no CRC field")?;
                    let b64_ok = b64
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
                    let crc_ok = crc.len() == 4
                        && crc
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b));
                    if !b64_ok || !crc_ok {
                        return Err("a Z64 body is not base64, a colon and four hex digits".into());
                    }
                }
            }
        } else {
            if body.len() != total * 2 {
                return Err(format!(
                    "hex body holds {} digits, not {}",
                    body.len(),
                    total * 2
                ));
            }
            pixels.extend_from_slice(&unhex(body.as_bytes())?);
        }
        tokens.push(format!("^GF{kind},{total},{again},{stride},").into_bytes());
        blocks.push(Block {
            stride,
            rows: total / stride,
        });
        need_fs = true;
    }
    if need_fs {
        return Err("the job ends inside a graphic field".into());
    }
    Ok(Parsed {
        tokens,
        pixels,
        blocks,
    })
}

// ---- EPL, TSPL and CPCL: text command lines with one sized graphic record ----

/// One graphic command of a line-oriented language: a prefix, `fields` numbers each ended by
/// `sep`, then `stride * rows` data bytes (twice that in hex) and the line end.
struct Gfx {
    prefix: &'static [u8],
    sep: u8,
    fields: usize,
    stride: usize,
    rows: usize,
    hex: bool,
}

fn text_lines(job: &[u8], eol: &[u8], gfx: &[Gfx]) -> Result<Parsed, String> {
    let mut cur = Cur::new(job);
    let (mut tokens, mut pixels) = (Vec::<Vec<u8>>::new(), Vec::new());
    let mut blocks = Vec::new();
    while !cur.done() {
        if let Some(g) = gfx.iter().find(|g| cur.starts_with(g.prefix)) {
            let start = cur.at;
            cur.take(g.prefix.len())?;
            let mut nums = Vec::new();
            for _ in 0..g.fields {
                nums.push(number(&mut cur, g.sep)?);
            }
            let header = job[start..cur.at].to_vec();
            let (stride, rows) = (nums[g.stride], nums[g.rows]);
            if stride == 0 || rows == 0 {
                return Err("a graphic record with no data".into());
            }
            let size = stride
                .checked_mul(rows)
                .and_then(|n| if g.hex { n.checked_mul(2) } else { Some(n) })
                .ok_or("graphic size overflows")?;
            let data = cur.take(size)?;
            if g.hex {
                pixels.extend_from_slice(&unhex(data)?);
            } else {
                pixels.extend_from_slice(data);
            }
            cur.expect(eol)?;
            tokens.push(header);
            blocks.push(Block { stride, rows });
        } else {
            let rest = cur.rest();
            let end = rest
                .windows(eol.len())
                .position(|w| w == eol)
                .ok_or("a command line is not terminated")?;
            let line = cur.take(end + eol.len())?;
            if !line[..end]
                .iter()
                .all(|&b| (0x20..0x7F).contains(&b) || b == 0x1B)
            {
                return Err(format!("a command line holds a non-text byte: {line:02X?}"));
            }
            tokens.push(line.to_vec());
        }
    }
    Ok(Parsed {
        tokens,
        pixels,
        blocks,
    })
}

/// EPL: `\n` lines; `GWx,y,stride,rows,` then `stride * rows` bytes and `\n`.
pub fn epl(job: &[u8]) -> Result<Parsed, String> {
    text_lines(
        job,
        b"\n",
        &[Gfx {
            prefix: b"GW",
            sep: b',',
            fields: 4,
            stride: 2,
            rows: 3,
            hex: false,
        }],
    )
}

/// TSPL: `\r\n` lines; `BITMAP x,y,stride,rows,0,` then `stride * rows` bytes and `\r\n`.
pub fn tspl(job: &[u8]) -> Result<Parsed, String> {
    text_lines(
        job,
        b"\r\n",
        &[Gfx {
            prefix: b"BITMAP ",
            sep: b',',
            fields: 5,
            stride: 2,
            rows: 3,
            hex: false,
        }],
    )
}

/// CPCL: `\r\n` lines; `CG stride rows x y ` then raw bytes, or `EG ...` then hex, and `\r\n`.
pub fn cpcl(job: &[u8]) -> Result<Parsed, String> {
    text_lines(
        job,
        b"\r\n",
        &[
            Gfx {
                prefix: b"CG ",
                sep: b' ',
                fields: 4,
                stride: 0,
                rows: 1,
                hex: false,
            },
            Gfx {
                prefix: b"EG ",
                sep: b' ',
                fields: 4,
                stride: 0,
                rows: 1,
                hex: true,
            },
        ],
    )
}

// ---- ESC/POS ----

/// The data length of an ESC/POS raster record, `stride * rows`, with the multiplication checked.
fn escpos_area(stride: usize, rows: usize, at: usize) -> Result<usize, String> {
    stride
        .checked_mul(rows)
        .ok_or_else(|| format!("the raster size overflows at offset {at}"))
}

/// ESC/POS: only the commands the driver emits. `GS v 0 0 xL xH yL yH` and `GS ( L` store
/// records are followed by exactly `xL|xH<<8 * yL|yH<<8` data bytes, and the `GS ( L` length
/// field must equal six plus the data length. Each such record is one [`Block`], so a page the
/// driver splits into several images (`max_band_rows`, or the 16-bit `GS ( L` length field) shows
/// up as several blocks. The arithmetic is checked, though two 16-bit fields cannot overflow a
/// 64-bit `usize`.
pub fn escpos(job: &[u8]) -> Result<Parsed, String> {
    let mut cur = Cur::new(job);
    let (mut tokens, mut pixels) = (Vec::<Vec<u8>>::new(), Vec::new());
    let mut blocks = Vec::new();
    let size = |lo: u8, hi: u8| usize::from(lo) | (usize::from(hi) << 8);
    while !cur.done() {
        let at = cur.at;
        let (head, data_len) = match cur.rest() {
            [0x1B, 0x40, ..] => (2, 0),
            [0x1B, b'N', 0x04, _, ..] => (4, 0),
            [0x1F, 0x11, _, ..] => (3, 0),
            [0x1F, 0xF0, 0x05 | 0x03, 0x00, ..] => (4, 0),
            [0x1D, 0x0C, ..] => (2, 0),
            [0x1B, 0x4A, _, ..] => (3, 0),
            [0x1D, 0x56, 0x00 | 0x01, ..] => (3, 0),
            [0x1D, 0x28, 0x4C, 0x02, 0x00, 0x30, 0x32, ..] => (7, 0),
            [0x1D, 0x76, 0x30, 0x00, xl, xh, yl, yh, ..] => {
                let (stride, rows) = (size(*xl, *xh), size(*yl, *yh));
                if stride == 0 || rows == 0 {
                    return Err(format!("GS v 0 with an empty size at offset {at}"));
                }
                blocks.push(Block { stride, rows });
                (8, escpos_area(stride, rows, at)?)
            }
            [0x1D, 0x28, 0x4C, pl, ph, 0x30, 0x70, xl, xh, yl, yh, ..] => {
                let (stride, rows) = (size(*xl, *xh), size(*yl, *yh));
                if stride == 0 || rows == 0 {
                    return Err(format!("GS ( L with an empty size at offset {at}"));
                }
                let area = escpos_area(stride, rows, at)?;
                let want = area
                    .checked_add(6)
                    .ok_or_else(|| format!("the GS ( L length overflows at offset {at}"))?;
                if size(*pl, *ph) != want {
                    return Err(format!(
                        "GS ( L length {} is not 6 + {area} at offset {at}",
                        size(*pl, *ph)
                    ));
                }
                blocks.push(Block { stride, rows });
                (11, area)
            }
            other => {
                return Err(format!(
                    "unknown ESC/POS byte {:#04x} at offset {at}",
                    other.first().copied().unwrap_or(0)
                ));
            }
        };
        tokens.push(cur.take(head)?.to_vec());
        pixels.extend_from_slice(cur.take(data_len)?);
    }
    Ok(Parsed {
        tokens,
        pixels,
        blocks,
    })
}

// ---- Dymo LabelWriter 4xx ----

/// The `ETB` run form of one row, or `None` when the row holds a byte other than `00` or `FF`.
/// Each control byte is a colour bit (`0x80` = black) and a run length minus one (1 to 128), and
/// runs are maximal.
fn dymo_runs(row: &[u8]) -> Option<Vec<u8>> {
    let mut runs = Vec::new();
    let mut at = 0;
    while at < row.len() {
        let colour = match row[at] {
            0x00 => 0x00u8,
            0xFF => 0x80,
            _ => return None,
        };
        let len = row[at..]
            .iter()
            .take(128)
            .take_while(|&&b| b == row[at])
            .count();
        runs.push(colour | (len as u8 - 1));
        at += len;
    }
    Some(runs)
}

/// Dymo lw4: header commands, then rows of `ESC D n` bytes as `SYN` plus the bytes or `ETB` plus
/// runs. A row is run-coded exactly when it holds only `00`/`FF` and the run form is shorter,
/// so the row form is a pure function of the row (canonical packetization of this encoder; a
/// printer would also accept the plain form of a row that could be run-coded). Each `ESC D n`
/// opens one [`Block`] of `n` bytes per row, and every row record after it adds a row.
pub fn dymo(job: &[u8]) -> Result<Parsed, String> {
    let mut cur = Cur::new(job);
    let (mut tokens, mut pixels) = (Vec::<Vec<u8>>::new(), Vec::new());
    let mut blocks = Vec::<Block>::new();
    let mut row_bytes: Option<usize> = None;
    while !cur.done() {
        let at = cur.at;
        match cur.rest() {
            [0x1B, 0x40, ..] => tokens.push(cur.take(2)?.to_vec()),
            [0x1B, 0x42, _, ..] => tokens.push(cur.take(3)?.to_vec()),
            [0x1B, 0x44, n, ..] if *n > 0 => {
                row_bytes = Some(usize::from(*n));
                blocks.push(Block {
                    stride: usize::from(*n),
                    rows: 0,
                });
                tokens.push(cur.take(3)?.to_vec());
            }
            [0x1B, 0x4C, _, _, ..] => tokens.push(cur.take(4)?.to_vec()),
            [0x1B, 0x68 | 0x69, ..] => tokens.push(cur.take(2)?.to_vec()),
            [0x1B, 0x63 | 0x64 | 0x65 | 0x67, ..] => tokens.push(cur.take(2)?.to_vec()),
            [0x1B, 0x71, _, ..] => tokens.push(cur.take(3)?.to_vec()),
            [0x1B, 0x45, ..] => {
                row_bytes = None;
                tokens.push(cur.take(2)?.to_vec());
            }
            [0x16, ..] => {
                let n = row_bytes.ok_or_else(|| format!("a row before ESC D at offset {at}"))?;
                cur.take(1)?;
                let row = cur.take(n)?;
                if dymo_runs(row).is_some_and(|runs| runs.len() < n) {
                    return Err(format!("row at offset {at} should be run-coded"));
                }
                pixels.extend_from_slice(row);
                blocks.last_mut().ok_or("a row before ESC D")?.rows += 1;
                tokens.push(ROW.to_vec());
            }
            [0x17, ..] => {
                let n = row_bytes.ok_or_else(|| format!("a row before ESC D at offset {at}"))?;
                cur.take(1)?;
                let (mut row, mut runs, mut last) = (Vec::new(), 0usize, None::<(u8, usize)>);
                while row.len() < n {
                    let control = cur.take(1)?[0];
                    let (colour, len) = (control >> 7, usize::from(control & 0x7F) + 1);
                    if row.len() + len > n {
                        return Err(format!("run at offset {at} overruns the row"));
                    }
                    if let Some((previous, previous_len)) = last
                        && previous == colour
                        && previous_len < 128
                    {
                        return Err(format!("runs at offset {at} are not maximal"));
                    }
                    row.extend(std::iter::repeat_n(
                        if colour == 1 { 0xFF } else { 0x00 },
                        len,
                    ));
                    runs += 1;
                    last = Some((colour, len));
                }
                if runs >= n {
                    return Err(format!("run-coded row at offset {at} is not shorter"));
                }
                pixels.extend_from_slice(&row);
                blocks.last_mut().ok_or("a row before ESC D")?.rows += 1;
                tokens.push(ROW.to_vec());
            }
            other => {
                return Err(format!(
                    "unknown Dymo byte {:#04x} at offset {at}",
                    other.first().copied().unwrap_or(0)
                ));
            }
        }
    }
    Ok(Parsed {
        tokens,
        pixels,
        blocks,
    })
}

// ---- Brother QL and P-touch ----

/// How a Brother family writes one raster row: QL `g 00 n` + `n` bytes, P-touch `G nL nH` + bytes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RowForm {
    Ql,
    Pt,
}

/// Strict PackBits: a run past the end, or the no-op `-128` the driver never writes, is an error.
fn unpack_strict(payload: &[u8]) -> Result<Vec<u8>, String> {
    let (mut out, mut at) = (Vec::new(), 0);
    while at < payload.len() {
        let header = payload[at] as i8;
        at += 1;
        match header {
            0..=127 => {
                let n = header as usize + 1;
                out.extend_from_slice(payload.get(at..at + n).ok_or("literal run past the end")?);
                at += n;
            }
            -127..=-1 => {
                let n = (1 - i16::from(header)) as usize;
                out.extend(std::iter::repeat_n(
                    *payload.get(at).ok_or("repeat run past the end")?,
                    n,
                ));
                at += 1;
            }
            -128 => return Err("the PackBits no-op byte".into()),
        }
    }
    Ok(out)
}

/// The literal form of a line: runs of at most 128 bytes, each with its header.
fn literal_runs(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in line.chunks(128) {
        out.push(chunk.len() as u8 - 1);
        out.extend_from_slice(chunk);
    }
    out
}

/// Brother QL or P-touch job: invalidate bytes, `ESC @`, `ESC i a 01`, then one or more page
/// copies of `ESC i z` (its line count must equal the rows that follow), `ESC i M`, an optional
/// `ESC i A`, `ESC i K`, `ESC i d`, an optional `M 02`, the rows, and a `FF`/`^Z` terminator, with
/// `^Z` only last. A row is `Z` exactly when its head line is blank. Otherwise it decodes to one
/// head line of `head` bytes (learned from the first line when `None`): plain, or with `M 02`
/// PackBits that is one literal form when it does not shrink the line. The PackBits decoder is
/// strict about codec validity (no run past the end, no no-op byte); the rules that a blank line
/// is `Z`, that a line which does not shrink is one literal form, and that the declared count
/// equals the rows walked are canonical packetization of this encoder. Each page copy is one
/// [`Block`] of `head` bytes (0 when every line was `Z` and `head` was not given) and the lines
/// counted for that page.
pub fn brother(job: &[u8], form: RowForm, head: Option<usize>) -> Result<Parsed, String> {
    let mut cur = Cur::new(job);
    let mut tokens = Vec::<Vec<u8>>::new();
    let mut blocks = Vec::<Block>::new();
    let zeros = cur.rest().iter().take_while(|&&b| b == 0).count();
    tokens.push(cur.take(zeros)?.to_vec());
    tokens.push(cur.expect(b"\x1B@\x1Bia\x01")?.to_vec());
    let mut head = head;
    let mut lines: Vec<Option<Vec<u8>>> = Vec::new();
    let mut last_terminator = 0u8;
    while !cur.done() {
        if last_terminator == 0x1A {
            return Err("bytes after the final ^Z".into());
        }
        let start = cur.at;
        cur.expect(b"\x1Biz")?;
        let operands = cur.take(10)?;
        let declared = u32::from_le_bytes([operands[4], operands[5], operands[6], operands[7]]);
        cur.expect(b"\x1BiM")?;
        cur.take(1)?;
        if cur.starts_with(b"\x1BiA") {
            cur.take(4)?;
        }
        cur.expect(b"\x1BiK")?;
        cur.take(1)?;
        cur.expect(b"\x1Bid")?;
        cur.take(2)?;
        let compressed = cur.starts_with(b"M\x02");
        if compressed {
            cur.take(2)?;
        }
        tokens.push(job[start..cur.at].to_vec());
        let mut count = 0u32;
        loop {
            let at = cur.at;
            let payload = match (form, cur.rest()) {
                (_, [0x5A, ..]) => {
                    cur.take(1)?;
                    lines.push(None);
                    count += 1;
                    tokens.push(ROW.to_vec());
                    continue;
                }
                (_, [terminator @ (0x0C | 0x1A), ..]) => {
                    last_terminator = *terminator;
                    tokens.push(cur.take(1)?.to_vec());
                    break;
                }
                (RowForm::Ql, [0x67, 0x00, n, ..]) => {
                    cur.take(3)?;
                    cur.take(usize::from(*n))?
                }
                (RowForm::Pt, [0x47, lo, hi, ..]) => {
                    cur.take(3)?;
                    cur.take(usize::from(*lo) | (usize::from(*hi) << 8))?
                }
                (_, other) => {
                    return Err(format!(
                        "offset {at}: {:#04x} is not a row or the page terminator",
                        other.first().copied().unwrap_or(0)
                    ));
                }
            };
            let line = if compressed {
                let line = unpack_strict(payload).map_err(|e| format!("row at {at}: {e}"))?;
                if payload.len() >= line.len() && payload != literal_runs(&line) {
                    return Err(format!(
                        "row at {at} does not shrink but is not literal runs"
                    ));
                }
                line
            } else {
                payload.to_vec()
            };
            if head.is_some_and(|h| h != line.len()) || line.is_empty() {
                return Err(format!(
                    "row at {at} is {} bytes, not one head line of {head:?}",
                    line.len()
                ));
            }
            head = Some(line.len());
            if line.iter().all(|&b| b == 0) {
                return Err(format!("row at {at} is a blank line not written as Z"));
            }
            lines.push(Some(line));
            count += 1;
            tokens.push(ROW.to_vec());
        }
        if count != declared {
            return Err(format!("ESC i z declares {declared} lines, {count} follow"));
        }
        blocks.push(Block {
            stride: head.unwrap_or(0),
            rows: count as usize,
        });
    }
    if last_terminator != 0x1A {
        return Err("the job does not end with ^Z".into());
    }
    let pixels = lines
        .iter()
        .flat_map(|line| match (line, head) {
            (Some(line), _) => line.clone(),
            (None, Some(head)) => vec![0u8; head],
            (None, None) => Vec::new(),
        })
        .collect();
    Ok(Parsed {
        tokens,
        pixels,
        blocks,
    })
}

// ---- Niimbot ----

/// The control commands the print walk sends (everything but image rows): start and end print,
/// start and end page, dimension, quantity, label type, density and the print-status poll.
const NIIMBOT_CONTROL: [u8; 9] = [0x01, 0x03, 0x13, 0x15, 0x21, 0x23, 0xA3, 0xE3, 0xF3];

/// Niimbot: `55 55 cmd len payload checksum AA AA`, the checksum the XOR of command, length and
/// payload. Image rows are checked against the page they build: `0x85` carries a row number equal
/// to the next row, three black counts recomputed from the row (split into thirds of `chunk`
/// bytes, each capped at 255; `chunk` is `None` to skip that check) and a repeat byte of 1, and the
/// row is never blank; `0x84` is a run of blank rows; `0x83` repeats the previous non-blank row.
/// The rows of one print block become one `<rows>` token and their pixels, and one [`Block`] of
/// the row width and the number of rows, blank and repeated rows included. With `row_bytes` and
/// `chunk` given, the row width and the black-count thirds come from the caller's fixture; with
/// `None` they are only checked for agreement between rows (the core gate has no fixture).
pub fn niimbot(
    job: &[u8],
    row_bytes: Option<usize>,
    chunk: Option<usize>,
) -> Result<Parsed, String> {
    let mut cur = Cur::new(job);
    let (mut tokens, mut pixels) = (Vec::<Vec<u8>>::new(), Vec::new());
    let mut blocks = Vec::<Block>::new();
    let mut rows: Vec<Option<Vec<u8>>> = Vec::new();
    let mut width = row_bytes;
    let flush = |rows: &mut Vec<Option<Vec<u8>>>,
                 tokens: &mut Vec<Vec<u8>>,
                 pixels: &mut Vec<u8>,
                 blocks: &mut Vec<Block>,
                 width: Option<usize>| {
        if rows.is_empty() {
            return;
        }
        tokens.push(b"<rows>".to_vec());
        blocks.push(Block {
            stride: width.unwrap_or(0),
            rows: rows.len(),
        });
        for row in rows.drain(..) {
            match (row, width) {
                (Some(row), _) => pixels.extend_from_slice(&row),
                (None, Some(width)) => pixels.resize(pixels.len() + width, 0),
                (None, None) => {}
            }
        }
    };
    while !cur.done() {
        let at = cur.at;
        cur.expect(&[0x55, 0x55])?;
        let head = cur.take(2)?;
        let (command, length) = (head[0], usize::from(head[1]));
        let payload = cur.take(length)?;
        let checksum = cur.take(1)?[0];
        cur.expect(&[0xAA, 0xAA])?;
        let expected = payload.iter().fold(head[0] ^ head[1], |sum, b| sum ^ b);
        if checksum != expected {
            return Err(format!(
                "packet at {at}: checksum {checksum:#04x}, expected {expected:#04x}"
            ));
        }
        let row_number = |p: &[u8]| (usize::from(p[0]) << 8) | usize::from(p[1]);
        match command {
            0x85 => {
                if length < 7 || row_number(payload) != rows.len() {
                    return Err(format!("packet at {at}: image row out of order"));
                }
                let row = &payload[6..];
                if width.is_some_and(|w| w != row.len()) {
                    return Err(format!("packet at {at}: row of {} bytes", row.len()));
                }
                width = Some(row.len());
                if payload[5] != 1 || row.iter().all(|&b| b == 0) {
                    return Err(format!(
                        "packet at {at}: repeat byte or a blank row in 0x85"
                    ));
                }
                if let Some(chunk) = chunk {
                    for part in 0..3 {
                        let from = part * chunk;
                        let count = if chunk == 0 || from >= row.len() {
                            0
                        } else {
                            row[from..row.len().min(from + chunk)]
                                .iter()
                                .map(|b| b.count_ones() as usize)
                                .sum::<usize>()
                                .min(255)
                        };
                        if usize::from(payload[2 + part]) != count {
                            return Err(format!(
                                "packet at {at}: black count {part} is not {count}"
                            ));
                        }
                    }
                }
                rows.push(Some(row.to_vec()));
            }
            0x84 | 0x83 => {
                if length != 3 || payload[2] == 0 {
                    return Err(format!("packet at {at}: a run packet of {length} bytes"));
                }
                let count = usize::from(payload[2]);
                if command == 0x84 {
                    if row_number(payload) != rows.len() {
                        return Err(format!("packet at {at}: blank run out of order"));
                    }
                    rows.extend(std::iter::repeat_n(None, count));
                } else {
                    let source = match rows.last() {
                        Some(Some(row)) if row_number(payload) + 1 == rows.len() => row.clone(),
                        _ => {
                            return Err(format!(
                                "packet at {at}: repeat of a row that is not the last data row"
                            ));
                        }
                    };
                    rows.extend(std::iter::repeat_n(Some(source), count));
                }
            }
            command if NIIMBOT_CONTROL.contains(&command) => {
                flush(&mut rows, &mut tokens, &mut pixels, &mut blocks, width);
                tokens.push(job[at..cur.at].to_vec());
            }
            other => return Err(format!("packet at {at}: unknown command {other:#04x}")),
        }
    }
    flush(&mut rows, &mut tokens, &mut pixels, &mut blocks, width);
    Ok(Parsed {
        tokens,
        pixels,
        blocks,
    })
}
