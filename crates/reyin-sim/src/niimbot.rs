//! Niimbot BLE protocol emulator: `55 55` framing with the XOR checksum,
//! `SET_DIMENSION` page assembly from image-row packets and the
//! printed-page counter. Image-row packets are one-way, matching the
//! community-documented protocol. See `docs/standards/niimbot.md`.

use std::collections::BTreeMap;

use crate::engine::MAX_INPUT_BYTES;

/// A complete page received from the host: the reconstructed raster with
/// the dimensions and quantity declared by `SET_DIMENSION`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NiimbotFormat {
    /// Row width in dots (the `SET_DIMENSION` column count).
    pub width: u32,
    /// Page length in rows (the `SET_DIMENSION` row count).
    pub length: u32,
    /// Copies, at least 1.
    pub copies: u32,
    /// Packed 1-bit raster, MSB-first, 1 = black, stride `ceil(width / 8)`,
    /// exactly `stride * length` bytes.
    pub raster: Vec<u8>,
}

/// Something the emulator wants the device to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NiimbotAction {
    /// A page is complete and goes to the print buffer.
    Format(NiimbotFormat),
    /// The host asked for the printed-page counter; the device answers with
    /// a `GET_PRINT_STATUS` reply carrying `pages_completed`.
    Pages,
    /// An ack reply to a command.
    Reply(Vec<u8>),
    /// A command the emulator could not accept.
    Error(String),
}

/// Incremental Niimbot packet parser (docs/standards/niimbot.md).
#[derive(Default)]
pub struct NiimbotEmulator {
    buffer: Vec<u8>,
    rows: BTreeMap<u16, Vec<u8>>,
    row_dots: u16,
    declared_rows: u16,
    copies: u32,
}

impl NiimbotEmulator {
    /// Feed bytes; returns the actions completed by them. Bytes may arrive
    /// in any chunking, with the same result.
    pub fn feed(&mut self, data: &[u8]) -> Vec<NiimbotAction> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > MAX_INPUT_BYTES {
            self.buffer.clear();
            return vec![NiimbotAction::Error("Niimbot input buffer full".into())];
        }
        let mut actions = Vec::new();
        loop {
            if !self.buffer.starts_with(&[0x55, 0x55]) {
                if self.buffer.len() == 1 && self.buffer[0] == 0x55 {
                    break;
                }
                let Some(start) = self
                    .buffer
                    .windows(2)
                    .position(|window| window == [0x55, 0x55])
                else {
                    self.buffer.clear();
                    break;
                };
                self.buffer.drain(..start);
            }
            if self.buffer.len() < 7 {
                break;
            }
            let length = usize::from(self.buffer[3]);
            let frame_len = length + 7;
            if self.buffer.len() < frame_len {
                break;
            }
            let command = self.buffer[2];
            let payload = self.buffer[4..4 + length].to_vec();
            let checksum = self.buffer[4 + length];
            if self.buffer[5 + length] != 0xAA
                || self.buffer[6 + length] != 0xAA
                || checksum
                    != command ^ self.buffer[3] ^ payload.iter().fold(0, |sum, byte| sum ^ byte)
            {
                actions.push(NiimbotAction::Error(
                    "invalid Niimbot frame checksum".into(),
                ));
                self.buffer.drain(..frame_len);
                continue;
            }
            self.command(command, &payload, &mut actions);
            self.buffer.drain(..frame_len);
        }
        actions
    }

    fn command(&mut self, command: u8, payload: &[u8], actions: &mut Vec<NiimbotAction>) {
        match command {
            0x03 => {
                self.rows.clear();
                self.row_dots = 0;
                self.declared_rows = 0;
                self.copies = 1;
                push_reply(actions, command, &[]);
            }
            0x13 if payload.len() >= 4 => {
                let rows = u16::from_be_bytes([payload[0], payload[1]]);
                self.row_dots = u16::from_be_bytes([payload[2], payload[3]]);
                if self.row_dots == 0 || rows == 0 || self.row_dots > 8192 || rows > 8192 {
                    actions.push(NiimbotAction::Error("invalid Niimbot dimensions".into()));
                    return;
                }
                self.declared_rows = rows;
                if payload.len() >= 6 {
                    self.copies = u32::from(u16::from_be_bytes([payload[4], payload[5]])).max(1);
                }
                push_reply(actions, command, &[]);
            }
            0x15 if payload.len() == 2 => {
                self.copies = u32::from(u16::from_be_bytes([payload[0], payload[1]])).max(1);
                push_reply(actions, command, &[]);
            }
            0x85 => {
                if payload.len() < 6 || self.row_dots == 0 {
                    actions.push(NiimbotAction::Error("invalid Niimbot image row".into()));
                    return;
                }
                let row = u16::from_be_bytes([payload[0], payload[1]]);
                let row_bytes = usize::from(self.row_dots).div_ceil(8);
                let (header, repeat) =
                    if payload.len() >= 6 && (payload.len() - 6).is_multiple_of(row_bytes) {
                        (6, payload.len() - 6)
                    } else if payload.len() >= 7 && (payload.len() - 7).is_multiple_of(row_bytes) {
                        (7, payload.len() - 7)
                    } else {
                        actions.push(NiimbotAction::Error(
                            "Niimbot image payload width mismatch".into(),
                        ));
                        return;
                    };
                let data = &payload[header..];
                let repeat_count = repeat / row_bytes;
                if usize::from(row).saturating_add(repeat_count) > usize::from(self.declared_rows) {
                    actions.push(NiimbotAction::Error(
                        "Niimbot image row exceeds declared height".into(),
                    ));
                    return;
                }
                for index in 0..repeat_count {
                    self.rows.insert(
                        row.saturating_add(index as u16),
                        data[index * row_bytes..(index + 1) * row_bytes].to_vec(),
                    );
                }
                // Image rows are one-way: no ack, per the documented protocol.
            }
            0x84 if payload.len() == 3 => {
                let row = u16::from_be_bytes([payload[0], payload[1]]);
                let count = u32::from(payload[2]);
                if u32::from(row) + count > u32::from(self.declared_rows) {
                    actions.push(NiimbotAction::Error(
                        "Niimbot blank rows exceed declared height".into(),
                    ));
                    return;
                }
                let bytes = vec![0; usize::from(self.row_dots).div_ceil(8)];
                for index in 0..count {
                    self.rows.insert(row + index as u16, bytes.clone());
                }
                // Image rows are one-way: no ack, per the documented protocol.
            }
            0x83 if payload.len() == 3 => {
                let row = u16::from_be_bytes([payload[0], payload[1]]);
                let count = u32::from(payload[2]);
                if u32::from(row) + count > u32::from(self.declared_rows) {
                    actions.push(NiimbotAction::Error(
                        "Niimbot repeated rows exceed declared height".into(),
                    ));
                    return;
                }
                if let Some(data) = self.rows.get(&row).cloned() {
                    for index in 0..count {
                        self.rows.insert(row + 1 + index as u16, data.clone());
                    }
                }
                // Image rows are one-way: no ack, per the documented protocol.
            }
            0xE3 => {
                if self.row_dots > 0 && self.declared_rows > 0 && !self.rows.is_empty() {
                    let row_bytes = usize::from(self.row_dots).div_ceil(8);
                    let mut raster = vec![0; row_bytes * usize::from(self.declared_rows)];
                    for (row, data) in &self.rows {
                        let row = usize::from(*row);
                        if data.len() == row_bytes && row < usize::from(self.declared_rows) {
                            let start = row * row_bytes;
                            raster[start..start + row_bytes].copy_from_slice(data);
                        }
                    }
                    actions.push(NiimbotAction::Format(NiimbotFormat {
                        width: u32::from(self.row_dots),
                        length: u32::from(self.declared_rows),
                        copies: self.copies,
                        raster,
                    }));
                }
                push_reply(actions, command, &[]);
            }
            0xA3 => {
                actions.push(NiimbotAction::Pages);
            }
            0x40 | 0x1A | 0xDC => push_reply(actions, command, &[]),
            0x01 | 0xF3 | 0x20 | 0x21 | 0x23 => push_reply(actions, command, &[]),
            _ => actions.push(NiimbotAction::Error(format!(
                "unsupported Niimbot command {command:#04X}"
            ))),
        }
    }
}

/// Queue an ack reply, or an error action if the payload cannot be framed.
fn push_reply(actions: &mut Vec<NiimbotAction>, command: u8, payload: &[u8]) {
    match frame(command, payload) {
        Ok(bytes) => actions.push(NiimbotAction::Reply(bytes)),
        Err(message) => actions.push(NiimbotAction::Error(message)),
    }
}

/// Build a Niimbot packet (used by the device for replies and by tests).
///
/// Returns an error message if the payload exceeds the 255-byte limit of
/// the 1-byte length field; a truncated length byte must never be sent.
pub fn frame(command: u8, payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.len() > u8::MAX as usize {
        return Err(format!(
            "Niimbot payload of {} bytes exceeds the 255-byte frame limit",
            payload.len()
        ));
    }
    let length = payload.len() as u8;
    let checksum = command ^ length ^ payload.iter().fold(0, |sum, byte| sum ^ byte);
    let mut frame = vec![0x55, 0x55, command, length];
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&[checksum, 0xAA, 0xAA]);
    Ok(frame)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn image_rows_are_one_way() {
        // Per the documented protocol, image packets get no ack: the page
        // acks at START_PAGE_PRINT / SET_DIMENSION and END_PAGE_PRINT only.
        let mut emulator = NiimbotEmulator::default();
        let setup = [
            frame(0x03, &[]).unwrap(),
            frame(0x13, &[0, 1, 0, 8]).unwrap(),
        ]
        .concat();
        emulator.feed(&setup);
        let actions = emulator.feed(&frame(0x85, &[0, 0, 0, 0, 0, 1, 0x80]).unwrap());
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, NiimbotAction::Reply(_))),
            "image rows must not be acked: {actions:?}"
        );
    }

    #[test]
    fn frame_rejects_oversized_payloads() {
        assert!(frame(0x85, &[0u8; 256]).is_err());
        assert!(frame(0x85, &[0u8; 255]).is_ok());
    }

    #[test]
    fn image_page_and_status_round_trip() {
        let mut emulator = NiimbotEmulator::default();
        let input = [
            frame(0x03, &[]).unwrap(),
            frame(0x13, &[0, 1, 0, 8]).unwrap(),
            frame(0x85, &[0, 0, 0, 0, 0, 1, 0x80]).unwrap(),
            frame(0xE3, &[]).unwrap(),
            frame(0xA3, &[]).unwrap(),
        ]
        .concat();
        let actions = input
            .chunks(4)
            .flat_map(|chunk| emulator.feed(chunk))
            .collect::<Vec<_>>();
        assert_eq!(emulator.row_dots, 8, "{actions:?}");
        assert!(actions.iter().any(|action| matches!(action, NiimbotAction::Format(page) if page.width == 8 && page.length == 1 && page.raster == vec![0x80])), "{actions:?}");
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, NiimbotAction::Pages))
        );
    }

    #[test]
    fn bad_checksum_is_rejected() {
        let mut emulator = NiimbotEmulator::default();
        let mut input = frame(0x03, &[]).unwrap();
        input[4] ^= 1;
        let actions = emulator.feed(&input);
        assert!(matches!(actions[0], NiimbotAction::Error(_)));
    }

    #[test]
    fn rejects_image_row_65535() {
        let mut emulator = NiimbotEmulator::default();
        let input = [
            frame(0x03, &[]).unwrap(),
            frame(0x13, &[0, 1, 0, 8]).unwrap(),
            frame(0x85, &[0xFF, 0xFF, 0, 0, 0, 1, 0x80]).unwrap(),
        ]
        .concat();
        let actions = emulator.feed(&input);
        assert!(matches!(
            actions.last(),
            Some(NiimbotAction::Error(message)) if message == "Niimbot image row exceeds declared height"
        ));
        assert!(emulator.rows.is_empty());
    }

    #[test]
    fn end_page_preserves_declared_trailing_blank_height() {
        let mut emulator = NiimbotEmulator::default();
        let input = [
            frame(0x03, &[]).unwrap(),
            frame(0x13, &[0, 4, 0, 8]).unwrap(),
            frame(0x85, &[0, 0, 0, 0, 0, 1, 0x80]).unwrap(),
            frame(0xE3, &[]).unwrap(),
        ]
        .concat();
        let actions = emulator.feed(&input);
        assert!(actions.iter().any(|action| matches!(
            action,
            NiimbotAction::Format(page) if page.length == 4 && page.raster == vec![0x80, 0, 0, 0]
        )));
    }

    #[test]
    fn accepts_three_byte_blank_and_repeat_packets() {
        let mut emulator = NiimbotEmulator::default();
        let input = [
            frame(0x03, &[]).unwrap(),
            frame(0x13, &[0, 3, 0, 8]).unwrap(),
            frame(0x85, &[0, 0, 0, 0, 0, 1, 0x80]).unwrap(),
            frame(0x83, &[0, 0, 2]).unwrap(),
            frame(0x84, &[0, 1, 1]).unwrap(),
            frame(0xE3, &[]).unwrap(),
        ]
        .concat();
        let actions = emulator.feed(&input);
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, NiimbotAction::Error(_)))
        );
        assert!(actions.iter().any(|action| matches!(
            action,
            NiimbotAction::Format(page) if page.raster == vec![0x80, 0, 0x80]
        )));
    }
}
