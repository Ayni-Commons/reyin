use crate::engine::{Action, Format, MAX_INPUT_BYTES, checked_len};

#[derive(Default)]
pub(crate) struct EplEmulator {
    buffer: Vec<u8>,
    width: u32,
    height: u32,
    copies: u32,
    raster: Vec<u8>,
}

impl EplEmulator {
    pub(crate) fn feed(&mut self, data: &[u8]) -> Vec<Action> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > MAX_INPUT_BYTES {
            self.buffer.clear();
            return vec![Action::Error("EPL input buffer full".into())];
        }
        let mut actions = Vec::new();
        while let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line = String::from_utf8_lossy(&self.buffer[..end])
                .trim_end_matches('\r')
                .to_string();
            if let Some(parameters) = line.strip_prefix("GW") {
                let values = parameters
                    .splitn(5, ',')
                    .take(4)
                    .map(str::parse::<u32>)
                    .collect::<Result<Vec<_>, _>>();
                let Ok(values) = values else {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("invalid EPL GW header".into()));
                    continue;
                };
                if values.len() != 4 {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("invalid EPL GW fields".into()));
                    continue;
                }
                let (x, y, width, height) =
                    (values[0], values[1], values[2] as usize, values[3] as usize);
                let Some(bytes) = width.checked_mul(height) else {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("EPL graphic overflow".into()));
                    continue;
                };
                if bytes > MAX_INPUT_BYTES {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("EPL graphic too large".into()));
                    continue;
                }
                let payload_start = self.buffer[..end]
                    .iter()
                    .enumerate()
                    .filter(|(_, byte)| **byte == b',')
                    .nth(3)
                    .map(|(index, _)| index + 1);
                let Some(payload_start) = payload_start else {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("EPL graphic has no payload".into()));
                    continue;
                };
                if self.buffer.len() < payload_start + bytes {
                    break;
                }
                let payload = self.buffer[payload_start..payload_start + bytes]
                    .iter()
                    .map(|byte| !byte)
                    .collect::<Vec<_>>();
                if let Err(error) = self.draw(x, y, width, height, &payload) {
                    actions.push(Action::Error(error));
                }
                let mut consumed = payload_start + bytes;
                if self.buffer.get(consumed) == Some(&b'\r') {
                    consumed += 1;
                }
                if self.buffer.get(consumed) == Some(&b'\n') {
                    consumed += 1;
                }
                self.buffer.drain(..consumed);
                continue;
            }
            self.buffer.drain(..=end);
            match line.chars().next() {
                Some('N') => {
                    self.raster.clear();
                    if self.width > 0 && self.height > 0 {
                        self.raster = vec![0; checked_len(self.width, self.height).unwrap_or(0)];
                    }
                }
                Some('q') => {
                    if let Ok(width) = line[1..].parse() {
                        self.width = width;
                        if self.height > 0 {
                            self.raster =
                                vec![0; checked_len(self.width, self.height).unwrap_or(0)];
                        }
                    }
                }
                Some('Q') => {
                    if let Some(length) = line[1..].split(',').next().and_then(|v| v.parse().ok()) {
                        self.height = length;
                        if self.width > 0 {
                            self.raster =
                                vec![0; checked_len(self.width, self.height).unwrap_or(0)];
                        }
                    }
                }
                Some('P') => {
                    let sets = line[1..]
                        .split(',')
                        .next()
                        .and_then(|value| value.parse::<u32>().ok())
                        .unwrap_or(1);
                    let copies = line[1..]
                        .split(',')
                        .nth(1)
                        .and_then(|value| value.parse::<u32>().ok())
                        .unwrap_or(1);
                    self.copies = sets.saturating_mul(copies);
                    if self.width > 0 && self.height > 0 {
                        actions.push(Action::Format(Format::new(
                            self.width,
                            self.height,
                            self.copies,
                            self.raster.clone(),
                        )));
                    }
                }
                Some('U') if line == "UQ" => {
                    // Configuration inquiry: answer with the configuration
                    // printout, line by line, blank-line terminated (the same
                    // printout the `U` command prints).
                    actions.push(Action::Reply(
                        b"PRINTER MODEL: ZEBRA LP2844\nDARKNESS +10\nPRINT SPEED 102 MM/S\n\n"
                            .to_vec(),
                    ));
                }
                _ => {}
            }
        }
        actions
    }

    fn draw(
        &mut self,
        x: u32,
        y: u32,
        width: usize,
        height: usize,
        data: &[u8],
    ) -> Result<(), String> {
        let stride = (self.width as usize).div_ceil(8);
        if self.raster.len() != checked_len(self.width, self.height)? {
            return Err("EPL graphic before q/Q dimensions".into());
        }
        for row in 0..height {
            for bit in 0..width * 8 {
                let target_x = x as usize + bit;
                let target_y = y as usize + row;
                if target_x >= self.width as usize || target_y >= self.height as usize {
                    continue;
                }
                let value = data[row * width + bit / 8] & (0x80 >> (bit % 8));
                if value != 0 {
                    self.raster[target_y * stride + target_x / 8] |= 0x80 >> (target_x % 8);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epl_graphics_and_copies_round_trip() {
        let mut emulator = EplEmulator::default();
        let input = b"N\nq16\nQ2,0\nGW0,0,1,2,\x7F\xFF\nP3\n";
        let actions = input
            .chunks(2)
            .flat_map(|chunk| emulator.feed(chunk))
            .collect::<Vec<_>>();
        assert!(actions.iter().any(|action| matches!(action, Action::Format(page) if page.copies == 3 && page.raster == vec![0x80, 0x00, 0x00, 0x00])), "{actions:?}");
    }

    #[test]
    fn epl_graphic_honors_non_byte_aligned_x_offset() {
        let mut emulator = EplEmulator::default();
        let actions = emulator.feed(b"N\nq16\nQ1,0\nGW1,0,1,1,\x7F\nP1\n");
        assert!(
            actions.iter().any(|action| {
                matches!(action, Action::Format(page) if page.raster == vec![0x40, 0x00])
            }),
            "{actions:?}"
        );
    }

    #[test]
    fn epl_print_multiplies_sets_and_copies() {
        let mut emulator = EplEmulator::default();
        let actions = emulator.feed(b"N\nq8\nQ1,0\nP3,2\n");
        assert!(
            actions
                .iter()
                .any(|action| { matches!(action, Action::Format(page) if page.copies == 6) }),
            "{actions:?}"
        );
    }

    #[test]
    fn epl_uq_replies_with_the_configuration_printout() {
        let mut emulator = EplEmulator::default();
        // The query arrives LF-terminated, as the driver's probe sends it; a
        // bare `U` (print the configuration label) gets no reply.
        let actions = emulator.feed(b"UQ\n");
        assert!(
            actions.iter().any(|action| {
                matches!(action, Action::Reply(reply) if reply.ends_with(b"\n\n") && reply.windows(6).any(|w| w == b"LP2844"))
            }),
            "{actions:?}"
        );
        let actions = emulator.feed(b"U\n");
        assert!(
            actions
                .iter()
                .all(|action| !matches!(action, Action::Reply(_))),
            "{actions:?}"
        );
    }
}
