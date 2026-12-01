//! The archive layer (F1-060 to F1-065, F1-115, F1-165): the only file of the
//! crate that names `zip` (gate `lint_single_zip_module`).
//!
//! The input is at most 64 MiB and already in memory, so the structure is read
//! here, strictly, from the bytes: the end record, the central directory, every
//! local header and the byte coverage of the file. `zip` (pinned `=9.2.1`) is
//! used for one thing only, inflating an entry; before an entry is read its
//! view of the entry (raw name, offsets, sizes, CRC, method) is compared with
//! ours, so the two cannot select different data. Entries are looked up by
//! their exact raw name, never through the crate's decoded-name fallback.
//!
//! Rules enforced before any entry is opened:
//!
//! * names are printable ASCII, at most 255 bytes, no backslash, no empty,
//!   `.` or `..` segment, no leading `/`, not a directory, unique raw and
//!   ASCII-case-insensitively (`E-ZIP-NAME`);
//! * one end record that ends the file, an empty archive comment, no zip64
//!   record or extra field, no Info-ZIP Unicode Path extra field (`0x7075`);
//! * local entries contiguous from offset 0 in central-directory order, then
//!   the central directory, then the end record: no gaps, no bytes before the
//!   first header (`E-ZIP-POLYGLOT`) or between parts (`E-ZIP-STRUCTURE`);
//! * only stored and deflate (`E-ZIP-METHOD`), nothing encrypted
//!   (`E-ZIP-ENCRYPTED`);
//! * declared sizes are advisory but an obviously over-limit declaration is
//!   refused early; the real limits (entry, total, ratio) are counted on the
//!   bytes that come out of the inflater, and the CRC-32 of every entry that is
//!   read is checked by reading it to its end (`E-ZIP-CRC`).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{self, Cursor, Read};

use zip::ZipArchive;
use zip::read::ZipFile;

use crate::error::{DataError, codes};
use crate::limits::Limits;
use crate::table::{Format, LimitKind};

const LOCAL_SIG: &[u8] = b"PK\x03\x04";
const CENTRAL_SIG: &[u8] = b"PK\x01\x02";
const EOCD_SIG: &[u8] = b"PK\x05\x06";
const ZIP64_LOCATOR_SIG: &[u8] = b"PK\x06\x07";
const DESCRIPTOR_SIG: &[u8] = b"PK\x07\x08";
const CFB_MAGIC: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const EOCD_LEN: usize = 22;
/// The ratio is only checked once an entry has expanded past this (F1-061).
const RATIO_FLOOR: u64 = 1024 * 1024;
const MAX_NAME_LEN: usize = 255;

/// One central-directory entry, checked against its local header.
#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub name: String,
    pub method: u16,
    pub crc: u32,
    pub csize: u64,
    pub size: u64,
    pub header_start: u64,
    pub data_start: u64,
}

fn structure(what: &'static str) -> DataError {
    DataError::format(codes::ZIP_STRUCTURE, what, None, None)
}

fn name_error() -> DataError {
    DataError::format(
        codes::ZIP_NAME,
        "a zip entry name is unsafe or duplicated",
        None,
        None,
    )
}

fn polyglot() -> DataError {
    DataError::format(
        codes::ZIP_POLYGLOT,
        "the file has bytes outside the zip archive",
        None,
        None,
    )
}

fn unsupported() -> DataError {
    DataError::format(
        codes::FORMAT_UNSUPPORTED,
        "encrypted, legacy, binary and macro-enabled workbooks are not supported; save as XLSX or CSV",
        None,
        None,
    )
}

fn zip_limit(what: LimitKind, limit: u64) -> DataError {
    DataError::TooLarge {
        what,
        limit,
        format: Some(Format::Xlsx),
        row_no: None,
    }
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// An entry name: printable ASCII, no backslash, no unsafe segment (F1-115).
pub(super) fn check_name(raw: &[u8]) -> Result<String, DataError> {
    if raw.is_empty()
        || raw.len() > MAX_NAME_LEN
        || !raw.iter().all(|b| (0x20..0x7F).contains(b))
        || raw.contains(&b'\\')
        || raw.starts_with(b"/")
        || raw.ends_with(b"/")
    {
        return Err(name_error());
    }
    let name = std::str::from_utf8(raw).map_err(|_| name_error())?;
    if name
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(name_error());
    }
    let b = name.as_bytes();
    // A drive letter is not a path of this package.
    if b.get(1) == Some(&b':') && b.first().is_some_and(u8::is_ascii_alphabetic) {
        return Err(name_error());
    }
    Ok(name.to_owned())
}

/// Walk an extra-field block: it must be well formed and hold neither a zip64
/// block (`0x0001`) nor an Info-ZIP Unicode Path block (`0x7075`).
fn check_extra(extra: &[u8]) -> Result<(), DataError> {
    let mut i = 0usize;
    while i < extra.len() {
        let id = le16(extra, i).ok_or_else(|| structure("a zip extra field is damaged"))?;
        let len = usize::from(
            le16(extra, i + 2).ok_or_else(|| structure("a zip extra field is damaged"))?,
        );
        i = i
            .checked_add(4)
            .and_then(|v| v.checked_add(len))
            .filter(|&e| e <= extra.len())
            .ok_or_else(|| structure("a zip extra field is damaged"))?;
        if id == 0x7075 {
            return Err(structure("a zip Unicode Path extra field is not accepted"));
        }
        if id == 0x0001 {
            return Err(structure("zip64 is not accepted"));
        }
    }
    Ok(())
}

/// Classify the first bytes before the structure is read.
fn check_magic(bytes: &[u8]) -> Result<(), DataError> {
    if bytes.starts_with(CFB_MAGIC) {
        // An encrypted workbook is a compound file around the package, as is an `.xls`.
        return Err(unsupported());
    }
    if bytes.starts_with(LOCAL_SIG) {
        return Ok(());
    }
    if bytes.len() >= EOCD_LEN
        && bytes
            .get(bytes.len() - EOCD_LEN..)
            .is_some_and(|t| t.starts_with(EOCD_SIG))
    {
        return Err(if bytes.starts_with(EOCD_SIG) {
            DataError::format(
                codes::WORKBOOK_INVALID,
                "the zip archive is empty",
                None,
                None,
            )
        } else {
            polyglot()
        });
    }
    Err(DataError::format(
        codes::FORMAT_MISMATCH,
        "the bytes are not an XLSX workbook (no zip archive)",
        None,
        None,
    ))
}

struct Eocd {
    entries: usize,
    cd_offset: usize,
    cd_size: usize,
}

fn window_start_of(bytes: &[u8]) -> usize {
    bytes.len().saturating_sub(EOCD_LEN + usize::from(u16::MAX))
}

fn read_eocd(bytes: &[u8], limits: &Limits) -> Result<Eocd, DataError> {
    let end = bytes.len();
    let at = end
        .checked_sub(EOCD_LEN)
        .ok_or_else(|| structure("the zip archive has no end record"))?;
    if bytes.get(at..at + 4) != Some(EOCD_SIG) {
        // Where is the record, if there is one: a comment or trailing bytes.
        let window = bytes
            .get(end.saturating_sub(EOCD_LEN + usize::from(u16::MAX))..)
            .unwrap_or(&[]);
        // Where is the record, if there is one: a comment after it, or other bytes.
        let found = window.windows(4).position(|w| w == EOCD_SIG);
        let Some(p) = found else {
            return Err(structure("the zip archive has no end record"));
        };
        let at = window_start_of(bytes) + p;
        let comment = le16(bytes, at + 20).map(usize::from);
        return Err(if comment.is_some_and(|c| at + EOCD_LEN + c == end) {
            structure("a zip archive comment is not accepted")
        } else {
            polyglot()
        });
    }
    if at >= 20 && bytes.get(at - 20..at - 16) == Some(ZIP64_LOCATOR_SIG) {
        return Err(structure("zip64 is not accepted"));
    }
    let disk = le16(bytes, at + 4).ok_or_else(|| structure("the end record is damaged"))?;
    let cd_disk = le16(bytes, at + 6).ok_or_else(|| structure("the end record is damaged"))?;
    let on_disk = le16(bytes, at + 8).ok_or_else(|| structure("the end record is damaged"))?;
    let total = le16(bytes, at + 10).ok_or_else(|| structure("the end record is damaged"))?;
    let cd_size = le32(bytes, at + 12).ok_or_else(|| structure("the end record is damaged"))?;
    let cd_offset = le32(bytes, at + 16).ok_or_else(|| structure("the end record is damaged"))?;
    let comment = le16(bytes, at + 20).ok_or_else(|| structure("the end record is damaged"))?;
    if comment != 0 {
        return Err(structure("a zip archive comment is not accepted"));
    }
    if disk != 0 || cd_disk != 0 || on_disk != total {
        return Err(structure("multi-disk zip archives are not accepted"));
    }
    if total == u16::MAX || cd_size == u32::MAX || cd_offset == u32::MAX {
        return Err(structure("zip64 is not accepted"));
    }
    if usize::from(total) > limits.max_zip_entries as usize {
        return Err(zip_limit(
            LimitKind::ZipEntries,
            u64::from(limits.max_zip_entries),
        ));
    }
    let cd_offset = cd_offset as usize;
    let cd_size = cd_size as usize;
    if cd_offset.checked_add(cd_size) != Some(at) {
        // The directory must end exactly where the end record begins.
        return Err(structure(
            "bytes between the central directory and the end record",
        ));
    }
    // Exactly one end-record signature where a reader could pick one (F1-165): the central
    // directory and the end record; entry data is never searched (a stored entry may hold the bytes).
    let tail = bytes.get(cd_offset..at + 3).unwrap_or(&[]);
    if tail.windows(4).any(|w| w == EOCD_SIG) {
        return Err(structure("the zip archive has two end records"));
    }
    Ok(Eocd {
        entries: usize::from(total),
        cd_offset,
        cd_size,
    })
}

struct Central {
    name: String,
    raw_name: Vec<u8>,
    flags: u16,
    method: u16,
    crc: u32,
    csize: u32,
    size: u32,
    lho: u32,
}

fn read_central(bytes: &[u8], eocd: &Eocd) -> Result<Vec<Central>, DataError> {
    let mut out = Vec::with_capacity(eocd.entries);
    let mut at = eocd.cd_offset;
    let end = eocd.cd_offset + eocd.cd_size;
    for _ in 0..eocd.entries {
        let damaged = || structure("the zip central directory is damaged");
        if bytes.get(at..at + 4) != Some(CENTRAL_SIG) {
            return Err(damaged());
        }
        let flags = le16(bytes, at + 8).ok_or_else(damaged)?;
        let method = le16(bytes, at + 10).ok_or_else(damaged)?;
        let crc = le32(bytes, at + 16).ok_or_else(damaged)?;
        let csize = le32(bytes, at + 20).ok_or_else(damaged)?;
        let size = le32(bytes, at + 24).ok_or_else(damaged)?;
        let name_len = usize::from(le16(bytes, at + 28).ok_or_else(damaged)?);
        let extra_len = usize::from(le16(bytes, at + 30).ok_or_else(damaged)?);
        let comment_len = usize::from(le16(bytes, at + 32).ok_or_else(damaged)?);
        let disk_start = le16(bytes, at + 34).ok_or_else(damaged)?;
        let lho = le32(bytes, at + 42).ok_or_else(damaged)?;
        let name_at = at + 46;
        let extra_at = name_at + name_len;
        let next = extra_at
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .filter(|&n| n <= end)
            .ok_or_else(damaged)?;
        if flags & 0x0001 != 0 || flags & 0x0040 != 0 {
            return Err(DataError::format(
                codes::ZIP_ENCRYPTED,
                "a zip entry is encrypted",
                None,
                None,
            ));
        }
        if method != 0 && method != 8 {
            return Err(DataError::format(
                codes::ZIP_METHOD,
                "a zip entry uses a compression method other than stored or deflate",
                None,
                None,
            ));
        }
        // Allowed flag bits: 1 and 2 (deflate level), 3 (data descriptor), 11 (UTF-8 names).
        if flags & !(0x0002 | 0x0004 | 0x0008 | 0x0800) != 0 {
            return Err(structure("a zip entry uses flags that are not accepted"));
        }
        if disk_start != 0 {
            return Err(structure("multi-disk zip archives are not accepted"));
        }
        if csize == u32::MAX || size == u32::MAX {
            return Err(structure("zip64 is not accepted"));
        }
        if method == 0 && csize != size {
            return Err(structure("a stored zip entry has two sizes"));
        }
        let raw_name = bytes.get(name_at..extra_at).ok_or_else(damaged)?;
        let name = check_name(raw_name)?;
        check_extra(
            bytes
                .get(extra_at..extra_at + extra_len)
                .ok_or_else(damaged)?,
        )?;
        out.push(Central {
            name,
            raw_name: raw_name.to_vec(),
            flags,
            method,
            crc,
            csize,
            size,
            lho,
        });
        at = next;
    }
    if at != end {
        return Err(structure("bytes after the last central directory entry"));
    }
    Ok(out)
}

/// Read the whole structure and the local headers; returns the entries.
fn parse_layout(bytes: &[u8], limits: &Limits) -> Result<Vec<Entry>, DataError> {
    check_magic(bytes)?;
    let eocd = read_eocd(bytes, limits)?;
    let central = read_central(bytes, &eocd)?;

    // Duplicates, raw and ASCII-case-insensitive (F1-115, F1-165 (2)).
    let mut seen: BTreeMap<String, ()> = BTreeMap::new();
    for c in &central {
        if seen.insert(c.name.to_ascii_lowercase(), ()).is_some() {
            return Err(name_error());
        }
    }

    // Local entries: contiguous from offset 0, in central-directory order.
    let mut entries = Vec::with_capacity(central.len());
    let mut cursor = 0usize;
    let mut declared_total = 0u64;
    for c in &central {
        let lho = c.lho as usize;
        // A local header precedes the directory; this also keeps every offset below inside the file.
        if lho >= eocd.cd_offset {
            return Err(structure("a zip local header lies outside the entries"));
        }
        if lho != cursor {
            return Err(if cursor == 0 {
                polyglot()
            } else {
                structure("bytes between zip entries, or entries out of order")
            });
        }
        let damaged = || structure("a zip local header is damaged");
        if bytes.get(lho..lho + 4) != Some(LOCAL_SIG) {
            return Err(if cursor == 0 { polyglot() } else { damaged() });
        }
        let l_flags = le16(bytes, lho + 6).ok_or_else(damaged)?;
        let l_method = le16(bytes, lho + 8).ok_or_else(damaged)?;
        let l_crc = le32(bytes, lho + 14).ok_or_else(damaged)?;
        let l_csize = le32(bytes, lho + 18).ok_or_else(damaged)?;
        let l_size = le32(bytes, lho + 22).ok_or_else(damaged)?;
        let name_len = usize::from(le16(bytes, lho + 26).ok_or_else(damaged)?);
        let extra_len = usize::from(le16(bytes, lho + 28).ok_or_else(damaged)?);
        let name_at = lho + 30;
        let extra_at = name_at + name_len;
        let data_start = extra_at.checked_add(extra_len).ok_or_else(damaged)?;
        if bytes.get(name_at..extra_at) != Some(c.raw_name.as_slice()) {
            return Err(structure(
                "a zip local header disagrees with the directory in the name",
            ));
        }
        check_extra(bytes.get(extra_at..data_start).ok_or_else(damaged)?)?;
        if l_method != c.method || l_flags != c.flags {
            return Err(structure("a zip local header disagrees with the directory"));
        }
        let has_descriptor = c.flags & 0x0008 != 0;
        if !has_descriptor && (l_crc != c.crc || l_csize != c.csize || l_size != c.size) {
            return Err(structure(
                "a zip local header disagrees with the directory in its sizes",
            ));
        }
        if has_descriptor
            && (l_crc != 0 && l_crc != c.crc
                || l_csize != 0 && l_csize != c.csize
                || l_size != 0 && l_size != c.size)
        {
            return Err(structure(
                "a zip local header disagrees with the directory in its sizes",
            ));
        }
        let data_end = data_start
            .checked_add(c.csize as usize)
            .filter(|&e| e <= eocd.cd_offset)
            .ok_or_else(|| structure("a zip entry runs past the central directory"))?;
        let mut entry_end = data_end;
        if has_descriptor {
            let with_sig = bytes.get(data_end..data_end + 4) == Some(DESCRIPTOR_SIG);
            let at = if with_sig { data_end + 4 } else { data_end };
            let d_crc = le32(bytes, at).ok_or_else(damaged)?;
            let d_csize = le32(bytes, at + 4).ok_or_else(damaged)?;
            let d_size = le32(bytes, at + 8).ok_or_else(damaged)?;
            if d_crc != c.crc || d_csize != c.csize || d_size != c.size {
                return Err(structure(
                    "a zip data descriptor disagrees with the directory",
                ));
            }
            entry_end = at + 12;
        }
        if entry_end > eocd.cd_offset {
            return Err(structure("a zip entry runs past the central directory"));
        }
        cursor = entry_end;
        // Declared sizes are advisory but a plainly over-limit one is refused early.
        if u64::from(c.size) > limits.max_zip_expanded_entry {
            return Err(zip_limit(
                LimitKind::ZipExpanded,
                limits.max_zip_expanded_entry,
            ));
        }
        if u64::from(c.size) > RATIO_FLOOR
            && u64::from(c.size)
                > u64::from(limits.max_zip_ratio).saturating_mul(u64::from(c.csize).max(1))
        {
            return Err(zip_limit(
                LimitKind::ZipRatio,
                u64::from(limits.max_zip_ratio),
            ));
        }
        declared_total = declared_total.saturating_add(u64::from(c.size));
        entries.push(Entry {
            name: c.name.clone(),
            method: c.method,
            crc: c.crc,
            csize: u64::from(c.csize),
            size: u64::from(c.size),
            header_start: lho as u64,
            data_start: data_start as u64,
        });
    }
    if cursor != eocd.cd_offset {
        return Err(structure(
            "bytes between the last zip entry and the central directory",
        ));
    }
    if declared_total > limits.max_zip_expanded_total {
        return Err(zip_limit(
            LimitKind::ZipExpanded,
            limits.max_zip_expanded_total,
        ));
    }
    Ok(entries)
}

/// Running totals of everything inflated (F1-060, F1-061).
pub(super) struct Counters {
    total_out: Cell<u64>,
    input_len: u64,
    max_total: u64,
    max_entry: u64,
    ratio: u64,
}

impl Counters {
    fn new(limits: &Limits, input_len: u64) -> Self {
        Self {
            total_out: Cell::new(0),
            input_len,
            max_total: limits.max_zip_expanded_total,
            max_entry: limits.max_zip_expanded_entry,
            ratio: u64::from(limits.max_zip_ratio),
        }
    }
}

// The names of the entries opened for reading, per thread (`xlsx_streaming_single_pass`).
#[cfg(test)]
thread_local! {
    pub(super) static OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The opened archive.
pub(super) struct Archive<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    pub entries: Vec<Entry>,
    index: BTreeMap<String, usize>,
    pub counters: Counters,
}

/// The inflating reader of one entry, with the counts and the end checks.
pub(super) struct Guard<'s, 'a> {
    file: ZipFile<'s, Cursor<&'a [u8]>>,
    ctr: &'s Counters,
    csize: u64,
    size: u64,
    out: u64,
    finished: bool,
}

fn wrap(e: DataError) -> io::Error {
    io::Error::other(e)
}

impl Read for Guard<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = match self.file.read(buf) {
            Ok(n) => n,
            Err(e) => {
                let crc = e.to_string().to_ascii_lowercase().contains("checksum");
                return Err(wrap(DataError::format(
                    if crc {
                        codes::ZIP_CRC
                    } else {
                        codes::ZIP_STRUCTURE
                    },
                    if crc {
                        "a zip entry fails its CRC-32 check"
                    } else {
                        "a zip entry could not be inflated"
                    },
                    None,
                    None,
                )));
            }
        };
        if n == 0 {
            if !self.finished {
                self.finished = true;
                if self.out != self.size {
                    return Err(wrap(structure(
                        "a zip entry's size disagrees with the directory",
                    )));
                }
            }
            return Ok(0);
        }
        self.out = self.out.saturating_add(n as u64);
        let total = self.ctr.total_out.get().saturating_add(n as u64);
        self.ctr.total_out.set(total);
        if self.out > self.ctr.max_entry || self.out > self.size {
            return Err(wrap(zip_limit(LimitKind::ZipExpanded, self.ctr.max_entry)));
        }
        if total > self.ctr.max_total {
            return Err(wrap(zip_limit(LimitKind::ZipExpanded, self.ctr.max_total)));
        }
        if self.out > RATIO_FLOOR && self.out > self.ctr.ratio.saturating_mul(self.csize.max(1)) {
            return Err(wrap(zip_limit(LimitKind::ZipRatio, self.ctr.ratio)));
        }
        if total > RATIO_FLOOR && total > self.ctr.ratio.saturating_mul(self.ctr.input_len.max(1)) {
            return Err(wrap(zip_limit(LimitKind::ZipRatio, self.ctr.ratio)));
        }
        Ok(n)
    }
}

impl<'a> Archive<'a> {
    /// Validate `bytes` and open the archive.
    ///
    /// # Errors
    /// `E-FORMAT-MISMATCH`, `E-FORMAT-UNSUPPORTED`, `E-ZIP-*`, `E-LIMIT-ZIP-*`.
    pub(super) fn open(bytes: &'a [u8], limits: &Limits) -> Result<Self, DataError> {
        let entries = parse_layout(bytes, limits)?;
        let zip = ZipArchive::new(Cursor::new(bytes))
            .map_err(|_| structure("the zip directory is damaged"))?;
        if zip.len() != entries.len() {
            return Err(structure(
                "the zip library and the reader disagree on the entries",
            ));
        }
        let mut index = BTreeMap::new();
        for (i, e) in entries.iter().enumerate() {
            index.insert(e.name.clone(), i);
        }
        Ok(Self {
            zip,
            entries,
            index,
            counters: Counters::new(limits, bytes.len() as u64),
        })
    }

    /// The index of the entry with exactly this name.
    pub(super) fn find(&self, name: &str) -> Option<usize> {
        self.index.get(name).copied()
    }

    /// Open entry `i` for reading after comparing the library's view with ours.
    pub(super) fn reader(&mut self, i: usize) -> Result<Guard<'_, 'a>, DataError> {
        let ours = self
            .entries
            .get(i)
            .ok_or_else(|| structure("a zip entry is missing"))?
            .clone();
        #[cfg(test)]
        OPENED.with(|o| o.borrow_mut().push(ours.name.clone()));
        let file = self
            .zip
            .by_index(i)
            .map_err(|_| structure("a zip entry could not be opened"))?;
        let agrees = file.name_raw() == ours.name.as_bytes()
            && file.compressed_size() == ours.csize
            && file.size() == ours.size
            && file.crc32() == ours.crc
            && file.header_start() == ours.header_start
            && file.data_start() == Some(ours.data_start)
            && !file.encrypted()
            && !file.is_dir()
            && matches!(
                (ours.method, file.compression()),
                (0, zip::CompressionMethod::Stored) | (8, zip::CompressionMethod::Deflated)
            );
        if !agrees {
            return Err(structure(
                "the zip library and the reader disagree on an entry",
            ));
        }
        Ok(Guard {
            file,
            ctr: &self.counters,
            csize: ours.csize,
            size: ours.size,
            out: 0,
            finished: false,
        })
    }
}
