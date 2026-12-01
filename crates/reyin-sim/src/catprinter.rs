use crate::engine::{Action, Format, MAX_INPUT_BYTES};

#[derive(Default)]
pub(crate) struct CatPrinterEmulator {
    buffer: Vec<u8>,
    rows: Vec<Vec<u8>>,
    lattice_open: bool,
}

impl CatPrinterEmulator {
    pub(crate) fn feed(&mut self, data: &[u8]) -> Vec<Action> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > MAX_INPUT_BYTES {
            self.buffer.clear();
            self.rows.clear();
            return vec![Action::Error("cat-printer input buffer full".into())];
        }
        let mut actions = Vec::new();
        loop {
            if self.buffer.starts_with(&[0x51, 0x78]) {
                if self.buffer.len() < 9 {
                    break;
                }
                let length = usize::from(self.buffer[4]);
                let frame_len = 8 + length;
                if self.buffer.len() < frame_len {
                    break;
                }
                let payload = self.buffer[6..6 + length].to_vec();
                let command = self.buffer[2];
                let crc = self.buffer[6 + length];
                if self.buffer[5] != 0
                    || self.buffer[3] != 0
                    || self.buffer[frame_len - 1] != 0xFF
                    || crc8(&payload) != crc
                {
                    actions.push(Action::Error("invalid cat-printer frame".into()));
                    self.buffer.drain(..frame_len);
                    continue;
                }
                self.command(command, &payload, &mut actions);
                self.buffer.drain(..frame_len);
            } else {
                if self.buffer.len() == 1 && self.buffer[0] == 0x51 {
                    break;
                }
                let Some(start) = self
                    .buffer
                    .windows(2)
                    .position(|window| window == [0x51, 0x78])
                else {
                    self.buffer.clear();
                    break;
                };
                self.buffer.drain(..start);
            }
        }
        actions
    }

    fn command(&mut self, command: u8, payload: &[u8], actions: &mut Vec<Action>) {
        match command {
            0xA2 => {
                if payload.len() != 48 {
                    actions.push(Action::Error("cat-printer raw row must be 48 bytes".into()));
                    return;
                }
                if !self.push_row(payload.iter().map(|byte| byte.reverse_bits()).collect()) {
                    actions.push(Action::Error("cat-printer page buffer full".into()));
                }
            }
            0xBF => {
                let mut row: Vec<u8> = Vec::new();
                for control in payload {
                    let count = usize::from(control & 0x7F);
                    if count == 0 || row.len() + count > 48 {
                        actions.push(Action::Error("invalid cat-printer compressed row".into()));
                        return;
                    }
                    row.extend(std::iter::repeat_n(
                        if control & 0x80 == 0 { 0 } else { 0xFF },
                        count,
                    ));
                }
                if row.len() != 48 {
                    actions.push(Action::Error("cat-printer compressed row is short".into()));
                    return;
                }
                if !self.push_row(row.iter().map(|byte| byte.reverse_bits()).collect()) {
                    actions.push(Action::Error("cat-printer page buffer full".into()));
                }
            }
            0xA1 if payload.len() == 2 => {
                let lines = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
                if self.rows.len().saturating_add(lines) <= 8192
                    && self.rows.len().saturating_add(lines).saturating_mul(48) <= MAX_INPUT_BYTES
                {
                    self.rows.extend((0..lines).map(|_| vec![0; 48]));
                } else {
                    actions.push(Action::Error("cat-printer feed too large".into()));
                }
            }
            0xA6 => {
                if self.lattice_open {
                    if !self.rows.is_empty() {
                        actions.push(Action::Format(Format::new(
                            384,
                            self.rows.len() as u32,
                            1,
                            self.rows.concat(),
                        )));
                    }
                    self.rows.clear();
                    self.lattice_open = false;
                } else {
                    self.rows.clear();
                    self.lattice_open = true;
                }
            }
            _ => {}
        }
    }
}

impl CatPrinterEmulator {
    fn push_row(&mut self, row: Vec<u8>) -> bool {
        if self.rows.len() >= 8192 || self.rows.len().saturating_mul(48) > MAX_INPUT_BYTES {
            return false;
        }
        self.rows.push(row);
        true
    }
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0;
    for byte in data {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x07
            };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(command: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x51, 0x78, command, 0, payload.len() as u8, 0];
        frame.extend_from_slice(payload);
        frame.push(crc8(payload));
        frame.push(0xFF);
        frame
    }

    #[test]
    fn raw_rows_and_lattice_round_trip() {
        let mut emulator = CatPrinterEmulator::default();
        let input = [
            frame(0xA6, &[0; 11]),
            frame(0xA2, &[1; 48]),
            frame(0xA6, &[0; 11]),
        ]
        .concat();
        let actions = input
            .chunks(5)
            .flat_map(|chunk| emulator.feed(chunk))
            .collect::<Vec<_>>();
        assert!(
            !emulator.lattice_open,
            "{} rows remain",
            emulator.rows.len()
        );
        assert!(actions.iter().any(|action| matches!(action, Action::Format(page) if page.width == 384 && page.length == 1 && page.raster[0] == 0x80)), "{actions:?}");
    }

    #[test]
    fn bad_crc_is_rejected() {
        let mut emulator = CatPrinterEmulator::default();
        let mut input = frame(0xA2, &[1; 48]);
        input[6] = 2;
        let actions = emulator.feed(&input);
        assert!(matches!(actions[0], Action::Error(_)));
    }
}
