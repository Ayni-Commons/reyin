use crate::engine::{Action, Format, MAX_INPUT_BYTES, Status};

#[derive(Default)]
pub(crate) struct DymoEmulator {
    buffer: Vec<u8>,
    bytes_per_row: usize,
    expected_length: usize,
    dot_tab: usize,
    rows: Vec<Vec<u8>>,
}

impl DymoEmulator {
    pub(crate) fn feed(&mut self, data: &[u8]) -> Vec<Action> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > MAX_INPUT_BYTES {
            self.buffer.clear();
            self.rows.clear();
            return vec![Action::Error("DYMO input buffer full".into())];
        }
        let mut actions = Vec::new();
        let mut consumed = 0;
        while consumed < self.buffer.len() {
            let input = &self.buffer[consumed..];
            match input {
                [0x1B, 0x40, ..] => {
                    self.rows.clear();
                    consumed += 2;
                }
                [0x1B, 0x42, count, ..] => {
                    self.dot_tab = usize::from(*count);
                    consumed += 3;
                }
                [0x1B, 0x44, count, ..] => {
                    self.bytes_per_row = usize::from(*count);
                    if self.bytes_per_row == 0 || self.bytes_per_row > 156 {
                        actions.push(Action::Error("invalid DYMO row width".into()));
                    }
                    consumed += 3;
                }
                [0x1B, 0x4C, high, low, ..] => {
                    self.expected_length = usize::from(u16::from_be_bytes([*high, *low]));
                    consumed += 4;
                }
                [0x1B, 0x68 | 0x69, ..] => consumed += 2,
                [0x1B, 0x41, ..] => {
                    actions.push(Action::Status(Status::Dymo));
                    consumed += 2;
                }
                [0x1B, 0x45, ..] => {
                    if self.bytes_per_row > 0 && !self.rows.is_empty() {
                        let length = if self.expected_length == 0 {
                            self.rows.len()
                        } else {
                            self.expected_length.min(self.rows.len())
                        };
                        actions.push(Action::Format(Format::new(
                            ((self.bytes_per_row + self.dot_tab) * 8) as u32,
                            length as u32,
                            1,
                            self.rows[..length].concat(),
                        )));
                        self.rows.clear();
                    }
                    consumed += 2;
                }
                [0x16, ..] => {
                    if self.bytes_per_row == 0 {
                        actions.push(Action::Error("DYMO raster before ESC D".into()));
                        consumed += 1;
                        continue;
                    }
                    if input.len() < 1 + self.bytes_per_row {
                        break;
                    }
                    if !self.push_row(input[1..1 + self.bytes_per_row].to_vec()) {
                        actions.push(Action::Error("DYMO page buffer full".into()));
                    }
                    consumed += 1 + self.bytes_per_row;
                }
                [0x17, ..] => {
                    if self.bytes_per_row == 0 {
                        actions.push(Action::Error("DYMO compressed raster before ESC D".into()));
                        consumed += 1;
                        continue;
                    }
                    let Some((row, used)) = decode_etb(&input[1..], self.bytes_per_row) else {
                        if input.len() > MAX_INPUT_BYTES {
                            actions.push(Action::Error("invalid DYMO ETB row".into()));
                            consumed += 1;
                        }
                        break;
                    };
                    if !self.push_row(row) {
                        actions.push(Action::Error("DYMO page buffer full".into()));
                    }
                    consumed += 1 + used;
                }
                [0x1B] | [0x1B, 0x42 | 0x44 | 0x4C] => break,
                _ => consumed += 1,
            }
        }
        self.buffer.drain(..consumed);
        actions
    }
}

impl DymoEmulator {
    fn push_row(&mut self, mut row: Vec<u8>) -> bool {
        if self.rows.len() >= 8192
            || self
                .rows
                .len()
                .saturating_mul(self.bytes_per_row + self.dot_tab)
                > MAX_INPUT_BYTES
        {
            return false;
        }
        row.resize(self.bytes_per_row + self.dot_tab, 0);
        self.rows.push(row);
        true
    }
}

fn decode_etb(data: &[u8], width: usize) -> Option<(Vec<u8>, usize)> {
    let mut row = Vec::with_capacity(width);
    let mut cursor = 0;
    while row.len() < width {
        let control = *data.get(cursor)?;
        cursor += 1;
        let count = usize::from(control & 0x7F) + 1;
        if row.len() + count > width {
            return None;
        }
        row.extend(std::iter::repeat_n(
            if control & 0x80 == 0 { 0 } else { 0xFF },
            count,
        ));
    }
    Some((row, cursor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dymo_raw_compressed_and_status_round_trip() {
        let mut emulator = DymoEmulator::default();
        let input = b"\x1BD\x01\x16\x80\x17\x00\x1BE\x1BA";
        let actions = input
            .chunks(2)
            .flat_map(|chunk| emulator.feed(chunk))
            .collect::<Vec<_>>();
        assert!(actions.iter().any(|action| matches!(action, Action::Format(page) if page.length == 2 && page.raster == vec![0x80, 0x00])));
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Status(Status::Dymo)))
        );
    }
}
