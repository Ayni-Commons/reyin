//! Brother QL and P-touch raster emulator: invalidate (`00`), `ESC @`, `ESC i a/S/z/d/M/A/K`,
//! `M 00/02` (TIFF PackBits), `g 00 n` (QL), `G nL nH` (P-touch, 16-bit little-endian
//! length, at most twice the head width), `Z`, `FF` and `^Z`. Reconstructs the
//! printed page as head lines in feed order and answers `ESC i S` with a
//! 32-byte status. See `docs/standards/brother-raster.md`.

use crate::engine::{Action, Format, MAX_INPUT_BYTES, Status};

/// Largest head the emulator accepts, in bytes (1296-dot QL-1100 head).
const MAX_HEAD_BYTES: usize = 162;

/// A complete page reconstructed from `g`/`Z` raster lines, in feed order.
///
/// `raster` holds one head line per row: `rows * head_bytes` bytes, packed
/// MSB-first as sent by the host (the host already applied mirroring and
/// alignment). `width_dots` is the full head width (`head_bytes * 8`), not
/// the printable width.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrotherPage {
    /// Head width in dots.
    pub width_dots: u32,
    /// Number of raster lines (rows) in the page.
    pub rows: u32,
    /// `rows` head lines concatenated, `width_dots / 8` bytes each.
    pub raster: Vec<u8>,
}

/// Something the emulator wants the device to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrotherAction {
    /// A page is complete (`FF` or `^Z`) and goes to the print buffer.
    Page(BrotherPage),
    /// Host asked for status (`ESC i S`).
    StatusRequest,
    /// A command the emulator could not accept; the page data is dropped.
    Error(String),
}

/// Incremental parser for the Brother QL raster command set: invalidate
/// (`00` bytes), `ESC @`, `ESC i a/S/z/d/M/A/K`, `M 00/02`, `g 00 n`, `G nL nH`, `Z`,
/// `FF` and `^Z`. Bytes may arrive in any chunking, with the same result.
/// Every length read from the stream is bounded.
pub struct BrotherEmulator {
    buffer: Vec<u8>,
    rows: Vec<Vec<u8>>,
    compressed: bool,
    head_bytes: usize,
    /// P-touch mode: a byte no command accepts is an error, not skipped.
    strict: bool,
}

impl Default for BrotherEmulator {
    fn default() -> Self {
        Self {
            buffer: Vec::new(),
            rows: Vec::new(),
            compressed: false,
            head_bytes: 90,
            strict: false,
        }
    }
}

impl BrotherEmulator {
    /// A new emulator with the 720-dot head (90 bytes) QL-5xx/7xx/8xx use.
    pub fn new() -> Self {
        Self::default()
    }

    /// Select the head width, in bytes (90 or 162 for the QL-1100).
    pub fn with_head_bytes(&mut self, head_bytes: usize) {
        self.head_bytes = head_bytes.clamp(1, MAX_HEAD_BYTES);
    }

    /// Make this a P-touch emulator: 16-byte head and strict parsing. Unknown bytes are
    /// refused (error, page dropped) instead of skipped, so a stray command in the output
    /// cannot go unseen. This grammar was written from the same reading of the vendor manual
    /// as the encoder, so it is not an independent check of that manual and gives no
    /// firmware coverage.
    pub fn ptouch(&mut self) {
        self.head_bytes = 16;
        self.strict = true;
    }

    /// Feed bytes; returns the actions they complete.
    pub fn feed(&mut self, data: &[u8]) -> Vec<BrotherAction> {
        self.feed_actions(data)
            .into_iter()
            .map(|action| match action {
                Action::Format(format) => BrotherAction::Page(BrotherPage {
                    width_dots: format.width,
                    rows: format.length,
                    raster: format.raster,
                }),
                Action::Status(Status::Brother) => BrotherAction::StatusRequest,
                Action::Error(message) => BrotherAction::Error(message),
                other => BrotherAction::Error(format!("unexpected engine action: {other:?}")),
            })
            .collect()
    }

    pub(crate) fn feed_actions(&mut self, data: &[u8]) -> Vec<Action> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > MAX_INPUT_BYTES {
            self.buffer.clear();
            self.rows.clear();
            return vec![Action::Error("Brother input buffer full".into())];
        }
        let mut actions = Vec::new();
        let mut consumed = 0;
        while consumed < self.buffer.len() {
            let input = &self.buffer[consumed..];
            match input {
                [0, ..] => consumed += 1,
                [0x1B, 0x69, 0x53, ..] => {
                    actions.push(Action::Status(Status::Brother));
                    consumed += 3;
                }
                [0x1B, 0x40, ..] => {
                    self.rows.clear();
                    consumed += 2;
                }
                [0x1B, 0x69, 0x61, _, ..] => consumed += 4,
                [0x1B, 0x69, 0x7A, ..] => {
                    if input.len() < 13 {
                        break;
                    }
                    consumed += 13;
                }
                [0x1B, 0x69, 0x64, _, _, ..] => consumed += 5,
                [0x1B, 0x69, 0x4D | 0x41 | 0x4B, _, ..] => consumed += 4,
                [0x4D, mode, ..] => {
                    self.compressed = *mode == 2;
                    consumed += 2;
                }
                [0x67, 0x00, ..] => {
                    if input.len() < 3 {
                        break;
                    }
                    let length = usize::from(input[2]);
                    if input.len() < 3 + length {
                        break;
                    }
                    let payload = input[3..3 + length].to_vec();
                    self.take_row(&payload, &mut actions);
                    consumed += 3 + length;
                }
                // P-touch raster line: `G nL nH data`, little-endian length.
                [0x47, ..] => {
                    if input.len() < 3 {
                        break;
                    }
                    let length = usize::from(u16::from_le_bytes([input[1], input[2]]));
                    if length > self.head_bytes * 2 {
                        // A length no head line can need: refuse it, drop the page.
                        self.rows.clear();
                        actions.push(Action::Error("invalid Brother raster line length".into()));
                        consumed += 3;
                        continue;
                    }
                    if input.len() < 3 + length {
                        break;
                    }
                    let payload = input[3..3 + length].to_vec();
                    self.take_row(&payload, &mut actions);
                    consumed += 3 + length;
                }
                [0x5A, ..] => {
                    if !self.push_row(vec![0; self.head_bytes]) {
                        actions.push(Action::Error("Brother page buffer full".into()));
                    }
                    consumed += 1;
                }
                [0x0C | 0x1A, ..] => {
                    if !self.rows.is_empty() {
                        actions.push(Action::Format(Format::new(
                            (self.head_bytes * 8) as u32,
                            self.rows.len() as u32,
                            1,
                            self.rows.concat(),
                        )));
                        self.rows.clear();
                    }
                    consumed += 1;
                }
                [0x1B] | [0x1B, 0x69] | [0x67] | [0x4D] => break,
                _ if self.strict => {
                    self.rows.clear();
                    actions.push(Action::Error(format!(
                        "unknown Brother byte {:#04x}",
                        input[0]
                    )));
                    consumed += 1;
                }
                _ => consumed += 1,
            }
        }
        self.buffer.drain(..consumed);
        actions
    }
}

impl BrotherEmulator {
    /// One raster line payload (`g` or `G`): plain, or PackBits after `M 02`.
    fn take_row(&mut self, payload: &[u8], actions: &mut Vec<Action>) {
        let row = if self.compressed {
            unpack_bits(payload, self.head_bytes)
        } else {
            Ok(payload.to_vec())
        };
        match row {
            Ok(row) if row.len() <= self.head_bytes => {
                let mut padded = row;
                padded.resize(self.head_bytes, 0);
                if !self.push_row(padded) {
                    actions.push(Action::Error("Brother page buffer full".into()));
                }
            }
            _ => actions.push(Action::Error("invalid Brother PackBits row".into())),
        }
    }

    fn push_row(&mut self, row: Vec<u8>) -> bool {
        if self.rows.len() >= 8192
            || self.rows.len().saturating_mul(self.head_bytes) > MAX_INPUT_BYTES
        {
            return false;
        }
        self.rows.push(row);
        true
    }
}

/// Build a 32-byte status reply like the device emits: 62 mm continuous
/// media, optionally with the paper-out / cover-open error bits and the
/// "printing completed" status type. Useful as a parser fixture in driver
/// tests.
pub fn status_reply(completed: bool, paper_out: bool, cover_open: bool) -> Vec<u8> {
    status_with_media(62, 0x0A, completed, paper_out, cover_open)
}

/// The 32-byte status reply of a P-touch device with 12 mm laminated tape loaded
/// (media width 12, media type `0x01`), the media the P-touch driver tests use.
pub fn pt_status_reply(completed: bool, paper_out: bool, cover_open: bool) -> Vec<u8> {
    status_with_media(12, 0x01, completed, paper_out, cover_open)
}

fn status_with_media(
    width_mm: u8,
    media_type: u8,
    completed: bool,
    paper_out: bool,
    cover_open: bool,
) -> Vec<u8> {
    let mut status = vec![0u8; 32];
    status[0] = 0x80;
    status[1] = 0x20;
    status[2] = 0x42;
    status[3] = 0x30;
    status[4] = 0x30;
    status[5] = 0x30;
    status[6] = 0x30;
    status[8] = u8::from(paper_out) << 1;
    status[9] = u8::from(cover_open) << 4;
    status[10] = width_mm;
    status[11] = media_type;
    status[18] = u8::from(completed);
    status[19] = 0;
    status
}

fn unpack_bits(data: &[u8], head_bytes: usize) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    let mut cursor = 0;
    while cursor < data.len() {
        let header = data[cursor] as i8;
        cursor += 1;
        match header {
            0..=127 => {
                let count = header as usize + 1;
                if cursor + count > data.len() || output.len() + count > head_bytes {
                    return Err("literal run out of bounds".into());
                }
                output.extend_from_slice(&data[cursor..cursor + count]);
                cursor += count;
            }
            -127..=-1 => {
                let count = (1 - i16::from(header)) as usize;
                if cursor >= data.len() || output.len() + count > head_bytes {
                    return Err("repeat run out of bounds".into());
                }
                output.extend(std::iter::repeat_n(data[cursor], count));
                cursor += 1;
            }
            -128 => {}
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raster_status_and_packbits_round_trip() {
        let mut emulator = BrotherEmulator::default();
        let input = b"\x1BiS\x4D\x02\x67\x00\x02\x00\x80\x1A";
        let actions = input
            .chunks(2)
            .flat_map(|chunk| emulator.feed_actions(chunk))
            .collect::<Vec<_>>();
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Status(Status::Brother)))
        );
        assert!(actions.iter().any(|action| matches!(action, Action::Format(page) if page.width == 720 && page.length == 1 && page.raster[0] == 0x80)), "{actions:?}");
    }

    #[test]
    fn packbits_supports_162_byte_heads() {
        let mut emulator = BrotherEmulator::default();
        emulator.with_head_bytes(162);

        let actions = emulator.feed_actions(b"\x4D\x02\x67\x00\x04\x81\x80\xDF\x01\x1A");

        assert!(
            matches!(actions.as_slice(), [Action::Format(page)] if page.width == 1296 && page.length == 1 && page.raster.len() == 162 && page.raster[..128].iter().all(|byte| *byte == 0x80) && page.raster[128..].iter().all(|byte| *byte == 0x01)),
            "{actions:?}"
        );
    }

    #[test]
    fn persistent_rows_enforce_page_limit() {
        let mut emulator = BrotherEmulator::default();

        for _ in 0..8192 {
            assert!(emulator.feed_actions(&[0x5A]).is_empty());
        }
        assert!(
            matches!(emulator.feed_actions(&[0x5A]).as_slice(), [Action::Error(message)] if message == "Brother page buffer full")
        );

        let actions = emulator.feed_actions(&[0x1A]);
        assert!(
            matches!(actions.as_slice(), [Action::Format(page)] if page.length == 8192 && page.raster.len() == 8192 * 90),
            "{actions:?}"
        );
    }

    fn pt() -> BrotherEmulator {
        let mut emulator = BrotherEmulator::default();
        emulator.ptouch();
        emulator
    }

    #[test]
    fn ptouch_refuses_unknown_bytes_and_ql_skips_them() {
        let mut emulator = pt();
        assert!(emulator.feed_actions(&[0x5A]).is_empty());
        let actions = emulator.feed_actions(&[0x07, 0x1A]);
        assert!(
            matches!(actions.as_slice(), [Action::Error(m)] if m == "unknown Brother byte 0x07"),
            "{actions:?}"
        );
        let mut ql = BrotherEmulator::default();
        assert!(ql.feed_actions(&[0x07]).is_empty());
    }

    fn pages(actions: &[Action]) -> Vec<&crate::engine::Format> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Format(f) => Some(f),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn ptouch_plain_row() {
        let mut emulator = pt();
        let mut input = vec![0x47, 16, 0];
        input.extend((1..=16).collect::<Vec<u8>>());
        input.push(0x1A);
        let actions = emulator.feed_actions(&input);
        let pages = pages(&actions);
        assert_eq!(pages.len(), 1, "{actions:?}");
        assert_eq!((pages[0].width, pages[0].length), (128, 1));
        assert_eq!(pages[0].raster, (1..=16).collect::<Vec<u8>>());
    }

    #[test]
    fn ptouch_compressed_row() {
        let mut emulator = pt();
        // M 02, then G with a PackBits repeat of 0xAA x16 (header 0xF1 = -15).
        let actions = emulator.feed_actions(b"\x4D\x02\x47\x02\x00\xF1\xAA\x0C");
        let pages = pages(&actions);
        assert_eq!(pages.len(), 1, "{actions:?}");
        assert_eq!(pages[0].raster, vec![0xAA; 16]);
    }

    #[test]
    fn ptouch_split_chunking_matches_one_chunk() {
        let mut input = b"\x4D\x02\x47\x02\x00\xF1\xAA\x5A".to_vec();
        input.extend_from_slice(&[0x47, 4, 0, 2, 1, 2, 3]);
        input.push(0x0C);
        let whole = pt().feed_actions(&input);
        let mut emulator = pt();
        let mut parts = Vec::new();
        for byte in &input {
            parts.extend(emulator.feed_actions(&[*byte]));
        }
        assert_eq!(format!("{whole:?}"), format!("{parts:?}"));
        let pages = pages(&whole);
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].length, 3);
    }

    #[test]
    fn ptouch_short_payload_waits_for_the_rest() {
        let mut emulator = pt();
        assert!(emulator.feed_actions(&[0x47, 16]).is_empty());
        assert!(emulator.feed_actions(&[0, 0, 1, 2, 3]).is_empty());
        let mut rest = vec![4u8; 12];
        rest.push(0x1A);
        let actions = emulator.feed_actions(&rest);
        let pages = pages(&actions);
        assert_eq!(pages.len(), 1, "{actions:?}");
        assert_eq!(&pages[0].raster[..4], &[0, 1, 2, 3]);
    }

    #[test]
    fn ptouch_hostile_length_is_refused_and_drops_the_page() {
        let mut emulator = pt();
        assert!(emulator.feed_actions(&[0x5A]).is_empty());
        let actions = emulator.feed_actions(&[0x47, 0xFF, 0xFF, 0x1A]);
        assert!(
            matches!(actions.as_slice(), [Action::Error(m)] if m == "invalid Brother raster line length"),
            "{actions:?}"
        );
        // The longest accepted framing (twice the head) is read, not refused.
        let mut ok = pt();
        let mut input = vec![0x47, 32, 0];
        input.extend(vec![0u8; 32]);
        let actions = ok.feed_actions(&input);
        assert!(
            matches!(actions.as_slice(), [Action::Error(m)] if m == "invalid Brother PackBits row" || m == "Brother page buffer full")
                || actions.is_empty(),
            "{actions:?}"
        );
    }
}
