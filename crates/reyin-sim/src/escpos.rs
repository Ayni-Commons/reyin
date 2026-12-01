use crate::engine::{Action, Format, MAX_INPUT_BYTES, Status};

#[derive(Default)]
pub(crate) struct EscPosEmulator {
    buffer: Vec<u8>,
    page_width: u32,
    page: Vec<u8>,
}

impl EscPosEmulator {
    pub(crate) fn feed(&mut self, data: &[u8]) -> Vec<Action> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > MAX_INPUT_BYTES {
            self.buffer.clear();
            return vec![Action::Error("ESC/POS input buffer full".into())];
        }
        let mut actions = Vec::new();
        let mut consumed = 0;
        while consumed < self.buffer.len() {
            let input = &self.buffer[consumed..];
            match input {
                [0x1B, b'@', ..] => {
                    self.page_width = 0;
                    self.page.clear();
                    consumed += 2;
                }
                [0x10, 0x04, n, ..] => {
                    actions.push(Action::Status(Status::EscPos(*n)));
                    consumed += 3;
                }
                [0x1D, 0x76, 0x30, ..] => {
                    if input.len() < 8 {
                        break;
                    }
                    let mode = input[3];
                    let width = usize::from(u16::from_le_bytes([input[4], input[5]]));
                    let height = usize::from(u16::from_le_bytes([input[6], input[7]]));
                    let Some(bytes) = width.checked_mul(height) else {
                        actions.push(Action::Error("ESC/POS raster size overflow".into()));
                        consumed = self.buffer.len();
                        break;
                    };
                    if width == 0 || height == 0 || bytes > MAX_INPUT_BYTES {
                        actions.push(Action::Error("invalid ESC/POS raster dimensions".into()));
                        consumed += 8;
                        continue;
                    }
                    if input.len() < 8 + bytes {
                        break;
                    }
                    let raster =
                        scale_raster(&input[8..8 + bytes], width, height, mode, &mut actions);
                    let page_width = (width * 8) as u32 * if mode & 1 == 1 { 2 } else { 1 };
                    if self.page_width != 0 && self.page_width != page_width {
                        actions.push(Action::Error("ESC/POS band width changed".into()));
                    } else if self.page.len().saturating_add(raster.len()) > MAX_INPUT_BYTES * 4 {
                        actions.push(Action::Error("ESC/POS page buffer full".into()));
                    } else {
                        self.page_width = page_width;
                        self.page.extend_from_slice(&raster);
                    }
                    consumed += 8 + bytes;
                }
                // GS ( L pL pH m fn …: graphics store/print. Function 112
                // (m = 0x30) carries xL xH yL yH and the raster data, exactly
                // like `GS v 0` mode 0; the stored image prints immediately in
                // this model, so function 50 needs no further action.
                [0x1D, 0x28, 0x4C, ..] => {
                    if input.len() < 5 {
                        break;
                    }
                    // pL pH count the bytes after them: m fn xL xH yL yH d…
                    let payload = usize::from(u16::from_le_bytes([input[3], input[4]]));
                    if payload < 2 {
                        actions.push(Action::Error("invalid GS ( L payload length".into()));
                        consumed = self.buffer.len();
                        break;
                    }
                    if input.len() < 5 + payload {
                        break;
                    }
                    let body = &input[5..5 + payload];
                    // Function 112 (m = 0x30, fn = 0x70) carries xL xH yL yH and
                    // the raster data, exactly like `GS v 0` mode 0; the stored
                    // image prints immediately in this model, so function 50
                    // (and unknown functions) need no further action.
                    if body[0] == 0x30 && body[1] == 0x70 {
                        if payload < 6 {
                            actions.push(Action::Error("short GS ( L store".into()));
                        } else {
                            let width = usize::from(u16::from_le_bytes([body[2], body[3]]));
                            let height = usize::from(u16::from_le_bytes([body[4], body[5]]));
                            let data = &body[6..];
                            if width == 0
                                || height == 0
                                || data.len() != width.saturating_mul(height)
                            {
                                actions.push(Action::Error("invalid GS ( L raster".into()));
                            } else if self.page_width != 0 && self.page_width != (width * 8) as u32
                            {
                                actions.push(Action::Error("ESC/POS band width changed".into()));
                            } else if self.page.len().saturating_add(data.len())
                                > MAX_INPUT_BYTES * 4
                            {
                                actions.push(Action::Error("ESC/POS page buffer full".into()));
                            } else {
                                self.page_width = (width * 8) as u32;
                                self.page.extend_from_slice(data);
                            }
                        }
                    }
                    consumed += 5 + payload;
                }
                // Phomemo feed-to-gap / end-of-job.
                [0x1F, 0xF0, _, _, ..] => {
                    if let Some(page) = self.finish_page() {
                        actions.push(Action::Format(page));
                    }
                    consumed += 4;
                }
                // GS I n: printer identification (n = 67 model name).
                [0x1D, 0x49, n, ..] => {
                    actions.push(Action::Status(Status::EscPosId(*n)));
                    consumed += 3;
                }
                [0x1B, b'J', _, ..] | [0x1D, 0x0C, ..] | [0x1D, 0x56, _, ..] => {
                    let command_len = if input[0] == 0x1D && input[1] == 0x0C {
                        2
                    } else {
                        3
                    };
                    if let Some(page) = self.finish_page() {
                        actions.push(Action::Format(page));
                    }
                    consumed += command_len;
                }
                [0x1B]
                | [0x1B, b'J']
                | [0x10]
                | [0x1D]
                | [0x10, 0x04]
                | [0x1D, 0x76]
                | [0x1D, 0x56]
                | [0x1D, 0x28]
                | [0x1D, 0x49]
                | [0x1F]
                | [0x1F, 0xF0]
                | [0x1F, 0xF0, _] => break,
                _ => consumed += 1,
            }
        }
        self.buffer.drain(..consumed);
        actions
    }
}

impl EscPosEmulator {
    fn finish_page(&mut self) -> Option<Format> {
        if self.page_width == 0 || self.page.is_empty() {
            return None;
        }
        let stride = (self.page_width as usize).div_ceil(8);
        let length = self.page.len() / stride;
        let page = Format::new(
            self.page_width,
            length as u32,
            1,
            std::mem::take(&mut self.page),
        );
        self.page_width = 0;
        Some(page)
    }
}

fn scale_raster(
    data: &[u8],
    width: usize,
    height: usize,
    mode: u8,
    out: &mut Vec<Action>,
) -> Vec<u8> {
    let (double_width, double_height) = match mode {
        0 => (false, false),
        1 => (true, false),
        2 => (false, true),
        3 => (true, true),
        _ => {
            out.push(Action::Error(format!(
                "unsupported ESC/POS raster mode {mode}"
            )));
            (false, false)
        }
    };
    if !double_width && !double_height {
        return data.to_vec();
    }
    let source_width = width * 8;
    let target_width = if double_width {
        source_width * 2
    } else {
        source_width
    };
    let target_stride = target_width.div_ceil(8);
    let target_height = if double_height { height * 2 } else { height };
    let mut target = vec![0u8; target_stride * target_height];
    for y in 0..target_height {
        for x in 0..target_width {
            let source_x = if double_width { x / 2 } else { x };
            let source_y = if double_height { y / 2 } else { y };
            if data[source_y * width + source_x / 8] & (0x80 >> (source_x % 8)) != 0 {
                target[y * target_stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raster_and_status_are_chunk_independent() {
        let input = [
            0x1B, 0x40, 0x1D, 0x76, 0x30, 0, 1, 0, 2, 0, 0x80, 0x01, 0x1D, 0x76, 0x30, 0, 1, 0, 2,
            0, 0x80, 0x01, 0x1D, 0x56, 0, 0x10, 0x04, 1,
        ];
        let mut emulator = EscPosEmulator::default();
        let actions = input
            .chunks(2)
            .flat_map(|chunk| emulator.feed(chunk))
            .collect::<Vec<_>>();
        assert!(matches!(
            &actions[0],
            Action::Format(page)
                if page.width == 8
                    && page.length == 4
                    && page.raster == vec![0x80, 0x01, 0x80, 0x01]
        ));
        assert!(matches!(actions[1], Action::Status(Status::EscPos(1))));
    }

    #[test]
    fn malformed_raster_is_bounded() {
        let mut emulator = EscPosEmulator::default();
        let actions = emulator.feed(&[0x1D, 0x76, 0x30, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], Action::Error(_)));
    }

    #[test]
    fn gs_l_store_prints_like_gs_v_0() {
        let mut emulator = EscPosEmulator::default();
        // GS ( L: store one 1-byte-wide, 2-row image, then print; Phomemo
        // feed-to-gap ends the page.
        let input = [
            0x1D, 0x28, 0x4C, 0x08, 0x00, 0x30, 0x70, 1, 0, 2, 0, 0x80, 0x01, 0x1D, 0x28, 0x4C,
            0x02, 0x00, 0x30, 0x32, 0x1F, 0xF0, 0x05, 0x00,
        ];
        let actions = input
            .chunks(3)
            .flat_map(|chunk| emulator.feed(chunk))
            .collect::<Vec<_>>();
        assert!(
            matches!(
                &actions[0],
                Action::Format(page)
                    if page.width == 8 && page.length == 2 && page.raster == vec![0x80, 0x01]
            ),
            "{actions:?}"
        );
    }

    #[test]
    fn gs_l_hostile_payload_is_bounded() {
        // A store claiming 0xFFFF payload bytes that never arrive waits
        // quietly (bounded by the input-buffer limit like `GS v 0`).
        let mut emulator = EscPosEmulator::default();
        let actions = emulator.feed(&[0x1D, 0x28, 0x4C, 0xFF, 0xFF, 0x30, 0x70]);
        assert!(actions.is_empty(), "{actions:?}");
        // A complete store whose data does not match x*y is an error.
        let mut emulator = EscPosEmulator::default();
        let actions = emulator.feed(&[0x1D, 0x28, 0x4C, 0x07, 0x00, 0x30, 0x70, 1, 0, 3, 0, 0x80]);
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], Action::Error(_)), "{actions:?}");
    }

    #[test]
    fn phomemo_feed_and_gs_i_are_chunk_independent() {
        let mut emulator = EscPosEmulator::default();
        let input = [
            0x1B, 0x40, 0x1D, 0x76, 0x30, 0, 1, 0, 1, 0, 0x80, 0x1F, 0xF0, 0x05, 0x00, 0x1D, 0x49,
            67,
        ];
        let actions = input
            .chunks(2)
            .flat_map(|chunk| emulator.feed(chunk))
            .collect::<Vec<_>>();
        assert!(matches!(&actions[0], Action::Format(page) if page.raster == vec![0x80]));
        assert!(matches!(actions[1], Action::Status(Status::EscPosId(67))));
    }
}
