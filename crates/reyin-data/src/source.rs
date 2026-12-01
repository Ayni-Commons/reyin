//! Input sources, bounded loading and hashing (spec C1 section 2.2, C1-005, F1-060).

use std::borrow::Cow;
use std::io::{Read, Seek};

use sha2::{Digest, Sha256};

use crate::budget::BudgetClock;
use crate::error::DataError;
use crate::limits::Limits;
use crate::table::{Format, LimitKind};

/// A reader that can also seek (archives need it).
pub trait ReadSeek: Read + Seek {}

impl<T: Read + Seek + ?Sized> ReadSeek for T {}

/// Where the bytes come from.
///
/// ```
/// use reyin_data::Source;
/// let s = Source::Bytes(b"a,b\n1,2\n");
/// assert!(matches!(s, Source::Bytes(_)));
/// ```
#[non_exhaustive]
pub enum Source<'a> {
    /// The whole input in memory.
    Bytes(&'a [u8]),
    /// A forward-only reader; read at most the input limit plus one byte.
    Reader(Box<dyn Read + 'a>),
    /// A seekable reader (needed by the workbook readers of later packages).
    SeekReader(Box<dyn ReadSeek + 'a>),
}

impl<'a> Source<'a> {
    /// A source over a byte slice.
    pub fn bytes(bytes: &'a [u8]) -> Self {
        Self::Bytes(bytes)
    }

    /// A source over any reader.
    pub fn reader(reader: impl Read + 'a) -> Self {
        Self::Reader(Box::new(reader))
    }
}

impl std::fmt::Debug for Source<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bytes(b) => write!(f, "Source::Bytes({} bytes)", b.len()),
            Self::Reader(_) => f.write_str("Source::Reader(..)"),
            Self::SeekReader(_) => f.write_str("Source::SeekReader(..)"),
        }
    }
}

/// The loaded input: bytes (borrowed when possible), length and SHA-256.
pub(crate) struct Input<'a> {
    pub bytes: Cow<'a, [u8]>,
    pub sha256: String,
}

fn too_large(format: Format, limits: &Limits) -> DataError {
    DataError::TooLarge {
        what: LimitKind::Input,
        limit: limits.max_input_bytes,
        format: Some(format),
        row_no: None,
    }
}

fn hex(digest: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Load at most `limits.max_input_bytes` (one more byte proves overflow, so an
/// over-long input is an error and never a silent truncation, F1-060), hash
/// the exact bytes while loading and check the budget between chunks.
pub(crate) fn load<'a>(
    source: Source<'a>,
    format: Format,
    limits: &Limits,
    clock: &BudgetClock,
) -> Result<Input<'a>, DataError> {
    clock.check()?;
    match source {
        Source::Bytes(b) => {
            if b.len() as u64 > limits.max_input_bytes {
                return Err(too_large(format, limits));
            }
            let sha256 = hex(&Sha256::digest(b));
            Ok(Input {
                bytes: Cow::Borrowed(b),
                sha256,
            })
        }
        Source::Reader(r) => load_reader(r, format, limits, clock),
        Source::SeekReader(r) => load_reader(r, format, limits, clock),
    }
}

fn load_reader<'a>(
    mut reader: impl Read,
    format: Format,
    limits: &Limits,
    clock: &BudgetClock,
) -> Result<Input<'a>, DataError> {
    const CHUNK: usize = 64 * 1024;
    let mut bytes: Vec<u8> = Vec::new();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        clock.check()?;
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let total = bytes.len() as u64 + n as u64;
                if total > limits.max_input_bytes {
                    return Err(too_large(format, limits));
                }
                hasher.update(&buf[..n]);
                bytes.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Input {
        bytes: Cow::Owned(bytes),
        sha256: hex(&hasher.finalize()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Budget;

    #[test]
    fn hash_matches_known_vector() {
        let clock = Budget::default().start();
        let i = load(
            Source::Bytes(b"abc"),
            Format::Csv,
            &Limits::default(),
            &clock,
        )
        .unwrap();
        assert_eq!(
            i.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn reader_over_limit_is_an_error_not_a_truncation() {
        let clock = Budget::default().start();
        let limits = Limits::builder().max_input_bytes(10).build();
        let data = vec![b'a'; 11];
        let e = load(
            Source::reader(std::io::Cursor::new(data)),
            Format::Csv,
            &limits,
            &clock,
        )
        .err()
        .unwrap();
        assert_eq!(e.code(), "E-LIMIT-INPUT");
        let ok = load(
            Source::reader(std::io::Cursor::new(vec![b'a'; 10])),
            Format::Csv,
            &limits,
            &clock,
        )
        .unwrap();
        assert_eq!(ok.bytes.len(), 10);
    }

    #[test]
    fn io_error_surfaces_without_a_path() {
        struct Bad;
        impl Read for Bad {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("/secret/path"))
            }
        }
        let clock = Budget::default().start();
        let e = load(Source::reader(Bad), Format::Csv, &Limits::default(), &clock)
            .err()
            .unwrap();
        assert_eq!(e.code(), "E-IO");
        assert!(!e.to_string().contains("secret"));
    }
}
