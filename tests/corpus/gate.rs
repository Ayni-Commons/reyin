//! Shared hostile-value gate for the printer drivers (included by each driver test with
//! `#[path = "../../../tests/corpus/gate.rs"] mod gate;`).
//!
//! What the gate proves, and what it does not. The Reyin drivers are raster-only: a value
//! reaches a printer as pixels inside a graphic block, never as a native text, barcode or
//! field command, and the job title is never written to the printer. This module checks
//! that property on the real encoder output (`automation_safe` means exactly this):
//!
//! 1. the bytes around the graphic block (the "skeleton") are identical for a hostile and a
//!    benign value of the same rendered size, and the block stays inside a stated budget;
//! 2. a hostile job title changes no byte of the output;
//! 3. the corpus runs in two modes. `Allow` sends every value through. `Reject` sends only the
//!    values the batch reject policy lets through (no control character), because the policy
//!    stops the others before a driver sees them.
//!
//! The skeleton check is not exact on its own (the graphic block is only bounded by a budget), so
//! the strict readers in `framing.rs` account for every byte of a job separately, over the
//! rasters of [`row_rasters`].
//!
//! A bounded property test (a seeded generator, no extra dependency) repeats the checks on
//! random values. Emulator runs carry no firmware coverage (**no firmware coverage** is
//! claimed anywhere in this gate): they show what the emulator does with the bytes, not what a real printer does.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, missing_docs)]

use serde_json::Value;

/// The shared corpus, parsed once per call.
pub const CORPUS_JSON: &str = include_str!("hostile-values.json");

/// One hostile value.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub class: String,
    pub value: String,
}

/// Which values the gate sends through a driver.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Every value, control characters included.
    Allow,
    /// Only the values the reject policy lets through.
    Reject,
}

/// The corpus entries.
pub fn corpus() -> Vec<Entry> {
    let doc: Value = serde_json::from_str(CORPUS_JSON).expect("corpus is valid JSON");
    assert_eq!(doc["version"], 1, "corpus version");
    let values = doc["values"].as_array().expect("values array");
    assert!(values.len() >= 40, "the corpus lost entries");
    values
        .iter()
        .map(|v| Entry {
            id: v["id"].as_str().expect("id").to_string(),
            class: v["class"].as_str().expect("class").to_string(),
            value: v["value"].as_str().expect("value").to_string(),
        })
        .collect()
}

/// Whether the batch reject policy would stop this value before any driver: NUL, any C0
/// control except TAB, DEL, any C1 control (LF and CR included; multi-line variables are
/// not part of the gate).
pub fn reject_policy_stops(value: &str) -> bool {
    value
        .chars()
        .any(|c| (c.is_control() && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}'))
}

/// The entries a mode sends through.
pub fn entries_for(mode: Mode) -> Vec<Entry> {
    corpus()
        .into_iter()
        .filter(|e| mode == Mode::Allow || !reject_policy_stops(&e.value))
        .collect()
}

/// A raster of `stride * rows` bytes that carries `value`'s bytes literally at the start of
/// the first row and again at the start of the last row; everything else is blank. Every
/// value therefore yields a raster of the same size, and the hostile bytes sit in the
/// graphic payload in the clear (the worst case for a payload parser).
pub fn raster_with(value: &str, stride: usize, rows: u32) -> Vec<u8> {
    let len = stride * rows as usize;
    let mut data = vec![0u8; len];
    let bytes = value.as_bytes();
    let n = bytes.len().min(stride);
    data[..n].copy_from_slice(&bytes[..n]);
    if rows > 1 {
        let start = len - stride;
        data[start..start + n].copy_from_slice(&bytes[..n]);
    }
    data
}

/// Rasters of `stride * rows` bytes for the strict framing readers (`framing.rs`), all built
/// from existing corpus values and plain patterns, never from a malformed command:
///
/// - for each of the first four distinct classes, in corpus order, among entries with a
///   non-empty value, that class's first such entry (so four values in all), cut to the row
///   width and placed alone at every row index, so a row-dependent byte cannot hide in the
///   first or last row;
/// - every corpus value in the `raster_with` layout;
/// - identical consecutive rows, alternating blank and filled rows, alternating solid and
///   blank rows, a half-solid row repeated, all solid, all blank;
/// - ordinary alternating black and white byte rows (`00 FF 00 FF ...`), the same with the
///   phase flipped on every other row, and a row of the same kind with one doubled byte, so it
///   has one run fewer than it has bytes. For Dymo these sit on either side of the point
///   where a row stops being shorter as `ETB` runs (as many runs as bytes: plain `SYN` row;
///   one run fewer: `ETB` row). The 128-byte run limit is not reachable at the widths the
///   Dymo test uses;
/// - seeded random rasters.
///
/// Each entry is `(id, raster)`; the first is all blank.
pub fn row_rasters(stride: usize, rows: u32) -> Vec<(String, Vec<u8>)> {
    let height = rows as usize;
    let len = stride * height;
    let mut out = vec![("blank".to_string(), vec![0u8; len])];
    let values = corpus();
    let mut classes: Vec<&str> = Vec::new();
    for e in values.iter().filter(|e| !e.value.is_empty()) {
        if classes.len() < 4 && !classes.contains(&e.class.as_str()) {
            classes.push(&e.class);
            let n = e.value.len().min(stride);
            for y in 0..height {
                let mut data = vec![0u8; len];
                data[y * stride..y * stride + n].copy_from_slice(&e.value.as_bytes()[..n]);
                out.push((format!("{}@row{y}", e.id), data));
            }
        }
    }
    for e in &values {
        out.push((
            format!("{}@ends", e.id),
            raster_with(&e.value, stride, rows),
        ));
    }
    let first = values
        .iter()
        .find(|e| !e.value.is_empty())
        .expect("a value");
    let mut line = vec![0u8; stride];
    let n = first.value.len().min(stride);
    line[..n].copy_from_slice(&first.value.as_bytes()[..n]);
    let mut half = vec![0u8; stride];
    half[..stride / 2].fill(0xFF);
    let tile = |even: &[u8], odd: &[u8]| -> Vec<u8> {
        let mut data = Vec::with_capacity(len);
        for y in 0..height {
            data.extend_from_slice(if y % 2 == 0 { even } else { odd });
        }
        data
    };
    let blank_line = vec![0u8; stride];
    let solid_line = vec![0xFFu8; stride];
    out.push(("identical-rows".into(), tile(&line, &line)));
    out.push(("alternating-blank".into(), tile(&line, &blank_line)));
    out.push(("alternating-solid".into(), tile(&solid_line, &blank_line)));
    out.push(("half-solid-rows".into(), tile(&half, &half)));
    out.push(("all-solid".into(), vec![0xFFu8; len]));
    let alternating = |phase: usize| -> Vec<u8> {
        (0..stride)
            .map(|i| {
                if (i + phase).is_multiple_of(2) {
                    0x00
                } else {
                    0xFF
                }
            })
            .collect()
    };
    let (white_first, black_first) = (alternating(0), alternating(1));
    // `00 00 FF 00 FF ...`: one doubled byte at the start and strict alternation after it, so
    // the row has `stride - 1` runs, not `stride`.
    let mut one_pair = vec![0x00u8];
    one_pair.extend(white_first.iter().take(stride - 1));
    out.push(("alternating-bytes".into(), tile(&white_first, &white_first)));
    out.push((
        "alternating-bytes-phased".into(),
        tile(&white_first, &black_first),
    ));
    out.push((
        "alternating-bytes-one-pair".into(),
        tile(&one_pair, &one_pair),
    ));
    let mut rng = Rng(0x51F1_5EED_0BAD_CAFE);
    for i in 0..16 {
        out.push((format!("random-{i}"), rng.bytes(len)));
    }
    out
}

/// A small seeded generator (xorshift64*), so the property test is reproducible.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next() >> 32) as u8).collect()
    }

    /// A hostile-leaning random string: random bytes (lossy UTF-8) mixed with printer
    /// command fragments.
    pub fn value(&mut self) -> String {
        const FRAGMENTS: [&str; 12] = [
            "^XA",
            "~JA",
            "\"",
            "\\",
            "\r\n",
            "\u{1b}@",
            "\u{1d}V",
            "PRINT 9,9",
            "P99",
            "_5E",
            "\u{0}",
            "! 0 200 200 200 1",
        ];
        let mut s = String::new();
        for _ in 0..(self.next() % 12) {
            if self.next().is_multiple_of(2) {
                s.push_str(FRAGMENTS[(self.next() % FRAGMENTS.len() as u64) as usize]);
            } else {
                let n = (self.next() % 9) as usize;
                s.push_str(&String::from_utf8_lossy(&self.bytes(n)));
            }
        }
        s
    }
}

/// What a driver test supplies: `encode(title, raster)` runs a whole job (begin job, begin
/// page, bands, end page, end job) through the real encoder and returns every byte, and the
/// raster geometry the test uses.
pub struct Rig<'a> {
    pub name: &'a str,
    pub stride: usize,
    pub rows: u32,
    /// Largest number of bytes that may differ between two jobs of the same geometry:
    /// the graphic block with its per-row or per-chunk framing and any trailer.
    pub budget: usize,
    pub encode: &'a dyn Fn(&str, &[u8]) -> Vec<u8>,
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    a.iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
}

/// The skeleton of a rig: the lengths of the prefix and suffix shared by a benign job and
/// jobs with other (benign) rasters.
pub struct Skeleton {
    pub benign: Vec<u8>,
    pub prefix: usize,
    pub suffix: usize,
}

impl Rig<'_> {
    fn raster_len(&self) -> usize {
        self.stride * self.rows as usize
    }

    /// Measure the skeleton from benign rasters only (blank, solid, checker and random).
    pub fn skeleton(&self) -> Skeleton {
        let len = self.raster_len();
        let benign = (self.encode)("benign", &vec![0u8; len]);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut rasters = vec![vec![0xFFu8; len], vec![0xAAu8; len]];
        for _ in 0..16 {
            rasters.push(rng.bytes(len));
        }
        let (mut prefix, mut suffix) = (usize::MAX, usize::MAX);
        for raster in &rasters {
            let out = (self.encode)("benign", raster);
            prefix = prefix.min(common_prefix(&benign, &out));
            suffix = suffix.min(common_suffix(&benign, &out));
        }
        assert!(
            prefix > 0 && suffix > 0,
            "{}: a job has no framing before and after the graphic block",
            self.name
        );
        assert!(
            prefix + suffix <= benign.len(),
            "{}: skeleton overlaps itself",
            self.name
        );
        let graphic = benign.len() - prefix - suffix;
        assert!(
            graphic <= self.budget,
            "{}: the graphic block ({graphic} bytes) exceeds its budget {}",
            self.name,
            self.budget
        );
        Skeleton {
            benign,
            prefix,
            suffix,
        }
    }

    /// Check one value: hostile raster and hostile title.
    pub fn check_value(&self, skeleton: &Skeleton, id: &str, value: &str) {
        self.check_raster(skeleton, id, &raster_with(value, self.stride, self.rows));
        // A hostile title is never written to the printer.
        let titled = (self.encode)(value, &vec![0u8; self.raster_len()]);
        assert_eq!(
            titled, skeleton.benign,
            "{}: the job title {id} reached the printer bytes",
            self.name
        );
    }

    /// Check one arbitrary raster (the raster-only invariant, DRV-8): only the graphic
    /// block may differ from the benign job.
    pub fn check_raster(&self, skeleton: &Skeleton, id: &str, raster: &[u8]) {
        assert_eq!(raster.len(), self.raster_len(), "raster size");
        let (p, s) = (skeleton.prefix, skeleton.suffix);
        let benign = &skeleton.benign;
        let out = (self.encode)("benign", raster);
        assert_eq!(
            &out[..p.min(out.len())],
            &benign[..p],
            "{}: value {id} changed the bytes before the graphic block",
            self.name
        );
        assert!(
            out.len() >= p + s,
            "{}: value {id} shortened the skeleton",
            self.name
        );
        assert_eq!(
            &out[out.len() - s..],
            &benign[benign.len() - s..],
            "{}: value {id} changed the bytes after the graphic block",
            self.name
        );
        assert!(
            out.len() - p - s <= self.budget,
            "{}: value {id} grew the graphic block past its budget",
            self.name
        );
    }

    /// Run the corpus in one mode and the bounded property test; returns the number of
    /// values checked.
    pub fn run(&self, mode: Mode) -> usize {
        let skeleton = self.skeleton();
        let entries = entries_for(mode);
        for e in &entries {
            self.check_value(&skeleton, &e.id, &e.value);
        }
        let mut checked = entries.len();
        let mut rng = Rng(0xD1B5_4A32_D192_ED03);
        for i in 0..200 {
            let v = rng.value();
            if mode == Mode::Reject && reject_policy_stops(&v) {
                continue;
            }
            self.check_value(&skeleton, &format!("random-{i}"), &v);
            checked += 1;
        }
        checked
    }

    /// Both modes; the whole gate of one driver.
    pub fn run_both(&self) {
        let allow = self.run(Mode::Allow);
        let reject = self.run(Mode::Reject);
        assert!(
            allow > reject,
            "{}: Reject must be a strict subset",
            self.name
        );
        assert!(
            reject >= 20,
            "{}: too few values pass the reject policy",
            self.name
        );
    }
}
