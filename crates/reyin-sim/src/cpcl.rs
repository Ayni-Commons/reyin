use crate::engine::{Action, CpclStatus, Format, MAX_INPUT_BYTES, Status, checked_len, hex};

#[derive(Default)]
pub(crate) struct CpclEmulator {
    buffer: Vec<u8>,
    width: u32,
    height: u32,
    copies: u32,
    raster: Vec<u8>,
}

impl CpclEmulator {
    pub(crate) fn feed(&mut self, data: &[u8]) -> Vec<Action> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > MAX_INPUT_BYTES {
            self.buffer.clear();
            self.reset_page();
            return vec![Action::Error("CPCL input buffer full".into())];
        }
        let mut actions = Vec::new();
        while let Some(line_end) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line = String::from_utf8_lossy(&self.buffer[..line_end])
                .trim_end_matches('\r')
                .to_string();
            let mut fields = line.split_whitespace();
            let command = fields.next().unwrap_or("").to_ascii_uppercase();
            if matches!(command.as_str(), "CG" | "EG") {
                let parsed = parse_graphic(&command, fields);
                let Ok((x, y, width, height, expected)) = parsed else {
                    self.buffer.drain(..=line_end);
                    actions.push(Action::Error("invalid CPCL graphic header".into()));
                    continue;
                };
                let payload_start = self.buffer[..line_end]
                    .iter()
                    .enumerate()
                    .filter(|(_, byte)| byte.is_ascii_whitespace())
                    .nth(4)
                    .map(|(index, _)| index + 1);
                let Some(payload_start) = payload_start else {
                    self.buffer.drain(..=line_end);
                    actions.push(Action::Error("CPCL graphic has no payload".into()));
                    continue;
                };
                if self.buffer.len() < payload_start + expected {
                    break;
                }
                let payload = &self.buffer[payload_start..payload_start + expected];
                let decoded = if command == "EG" {
                    decode_hex(payload)
                } else {
                    Ok(payload.to_vec())
                };
                match decoded {
                    Ok(data) if data.len() == width * height => {
                        if let Err(error) = self.draw(x, y, width, height, &data) {
                            actions.push(Action::Error(error));
                        }
                    }
                    _ => actions.push(Action::Error("invalid CPCL graphic payload".into())),
                }
                let mut consumed = payload_start + expected;
                if self.buffer.get(consumed) == Some(&b'\r') {
                    consumed += 1;
                }
                if self.buffer.get(consumed) == Some(&b'\n') {
                    consumed += 1;
                }
                self.buffer.drain(..consumed);
                continue;
            }
            self.buffer.drain(..=line_end);
            match command.as_str() {
                // SGD getvar shares the "!" prefix with the session header;
                // it must be recognised before the header arm below.
                _ if line.starts_with("! U1 getvar") => {
                    let status = if line.contains("device.languages") {
                        CpclStatus::Languages
                    } else if line.contains("device.product_name") {
                        CpclStatus::Product
                    } else if line.contains("head.latch") {
                        CpclStatus::Latch
                    } else if line.contains("media.status") {
                        CpclStatus::Media
                    } else if line.contains("power.percent_full") {
                        CpclStatus::Power
                    } else {
                        actions.push(Action::Reply(b"\"\"\r\n".to_vec()));
                        continue;
                    };
                    actions.push(Action::Status(Status::Cpcl(status)));
                }
                "!" => {
                    let values = fields
                        .filter_map(|field| field.parse::<u32>().ok())
                        .collect::<Vec<_>>();
                    if values.len() == 5 {
                        self.height = values[3];
                        self.copies = values[4].max(1);
                        if self.width == 0 {
                            self.width = 384;
                        }
                        self.raster = vec![0; checked_len(self.width, self.height).unwrap_or(0)];
                    } else {
                        actions.push(Action::Error("invalid CPCL session header".into()));
                    }
                }
                "PAGE-WIDTH" | "PW" => {
                    if let Some(Ok(width)) = fields.next().map(str::parse::<u32>) {
                        self.width = width;
                        if self.height > 0 {
                            self.raster =
                                vec![0; checked_len(self.width, self.height).unwrap_or(0)];
                        }
                    }
                }
                "PRINT" => {
                    if self.width > 0 && self.height > 0 {
                        actions.push(Action::Format(Format::new(
                            self.width,
                            self.height,
                            self.copies,
                            std::mem::take(&mut self.raster),
                        )));
                    }
                    self.reset_page();
                }
                "FORM" => {}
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
        let expected = checked_len(self.width, self.height)?;
        if self.raster.len() != expected {
            return Err("CPCL graphic before page dimensions".into());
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

    fn reset_page(&mut self) {
        self.width = 0;
        self.height = 0;
        self.copies = 0;
        self.raster.clear();
    }
}

fn parse_graphic<'a>(
    command: &str,
    mut fields: impl Iterator<Item = &'a str>,
) -> Result<(u32, u32, usize, usize, usize), String> {
    let width = fields
        .next()
        .ok_or("width")?
        .parse::<usize>()
        .map_err(|_| "width")?;
    let height = fields
        .next()
        .ok_or("height")?
        .parse::<usize>()
        .map_err(|_| "height")?;
    let x = fields.next().ok_or("x")?.parse().map_err(|_| "x")?;
    let y = fields.next().ok_or("y")?.parse().map_err(|_| "y")?;
    let bytes = width.checked_mul(height).ok_or("graphic overflow")?;
    if width == 0 || height == 0 || bytes > MAX_INPUT_BYTES {
        return Err("graphic dimensions".into());
    }
    let encoded_bytes = if command == "EG" {
        bytes.checked_mul(2).ok_or("graphic overflow")?
    } else {
        bytes
    };
    Ok((x, y, width, height, encoded_bytes))
}

fn decode_hex(data: &[u8]) -> Result<Vec<u8>, String> {
    if !data.len().is_multiple_of(2) {
        return Err("odd hex payload".into());
    }
    data.as_chunks::<2>()
        .0
        .iter()
        .map(|pair| Ok(hex(pair[0]).ok_or("hex")? << 4 | hex(pair[1]).ok_or("hex")?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpcl_graphics_round_trip() {
        let mut emulator = CpclEmulator::default();
        let input = b"! 0 203 203 2 1\nPAGE-WIDTH 16\nEG 1 2 0 0 80FF\nPRINT\n".to_vec();
        let actions = input
            .chunks(3)
            .flat_map(|chunk| emulator.feed(chunk))
            .collect::<Vec<_>>();
        assert!(actions.iter().any(|action| matches!(action, Action::Format(page) if page.width == 16 && page.length == 2 && page.raster == vec![0x80, 0x00, 0xFF, 0x00])), "{actions:?}");
    }

    #[test]
    fn cpcl_same_line_cg_payload_honors_non_byte_aligned_x_offset() {
        let mut emulator = CpclEmulator::default();
        let actions = emulator.feed(b"! 0 203 203 1 1\nPAGE-WIDTH 16\nCG 1 1 1 0 \x80\nPRINT\n");
        assert!(
            actions.iter().any(|action| {
                matches!(action, Action::Format(page) if page.raster == vec![0x40, 0x00])
            }),
            "{actions:?}"
        );
    }

    #[test]
    fn cpcl_sgd_getvar_is_not_mistaken_for_a_session_header() {
        let mut emulator = CpclEmulator::default();
        let actions = emulator.feed(b"! U1 getvar \"media.status\"\r\n");
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, Action::Status(Status::Cpcl(CpclStatus::Media)))),
            "{actions:?}"
        );
        // Unknown keys answer an empty quoted string, without an error action.
        let actions = emulator.feed(b"! U1 getvar \"device.status\"\r\n");
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, Action::Reply(reply) if reply == b"\"\"\r\n")),
            "{actions:?}"
        );
        assert!(
            !actions.iter().any(|a| matches!(a, Action::Error(_))),
            "{actions:?}"
        );
    }

    #[test]
    fn cpcl_processes_pipelined_sessions() {
        let mut emulator = CpclEmulator::default();
        let actions = emulator.feed(
            b"! 0 203 203 1 2\nPAGE-WIDTH 8\nEG 1 1 0 0 80\nPRINT\n! 0 203 203 1 3\nPAGE-WIDTH 8\nEG 1 1 0 0 40\nPRINT\n",
        );
        let pages = actions
            .iter()
            .filter_map(|action| match action {
                Action::Format(page) => Some(page),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(pages.len(), 2, "{actions:?}");
        assert_eq!(pages[0].copies, 2);
        assert_eq!(pages[0].raster, vec![0x80]);
        assert_eq!(pages[1].copies, 3);
        assert_eq!(pages[1].raster, vec![0x40]);
    }
}
