use crate::engine::{Action, Format, MAX_INPUT_BYTES, Status, checked_len};

#[derive(Default)]
pub(crate) struct TsplEmulator {
    buffer: Vec<u8>,
    width: u32,
    height: u32,
    raster: Vec<u8>,
}

impl TsplEmulator {
    pub(crate) fn feed(&mut self, data: &[u8]) -> Vec<Action> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > MAX_INPUT_BYTES {
            self.buffer.clear();
            return vec![Action::Error("TSPL input buffer full".into())];
        }
        let mut actions = Vec::new();
        loop {
            if self.buffer.starts_with(b"\x1B!?") {
                self.buffer.drain(..3);
                actions.push(Action::Status(Status::Tspl));
                continue;
            }
            if self.buffer.starts_with(b"~!T") {
                self.buffer.drain(..3);
                actions.push(Action::Status(Status::TsplModel));
                continue;
            }
            if self.buffer.starts_with(b"\x1B!R") {
                self.buffer.drain(..3);
                self.width = 0;
                self.height = 0;
                self.raster.clear();
                continue;
            }
            if self.buffer.starts_with(b"\x1B") || self.buffer.starts_with(b"~") {
                if self.buffer.len() < 3 {
                    break;
                }
                self.buffer.drain(..1);
                continue;
            }
            let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') else {
                break;
            };
            let line = String::from_utf8_lossy(&self.buffer[..end])
                .trim_end_matches('\r')
                .to_string();
            if line.to_ascii_uppercase().starts_with("BITMAP ") {
                let values = line[7..]
                    .splitn(6, ',')
                    .take(5)
                    .map(str::parse::<u32>)
                    .collect::<Result<Vec<_>, _>>();
                let Ok(values) = values else {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("invalid TSPL BITMAP header".into()));
                    continue;
                };
                if values.len() != 5 {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("invalid TSPL BITMAP fields".into()));
                    continue;
                }
                let (x, y, width, height) =
                    (values[0], values[1], values[2] as usize, values[3] as usize);
                let Some(bytes) = width.checked_mul(height) else {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("TSPL bitmap overflow".into()));
                    continue;
                };
                if bytes > MAX_INPUT_BYTES {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("TSPL bitmap too large".into()));
                    continue;
                }
                let payload_start = self.buffer[..end]
                    .iter()
                    .enumerate()
                    .filter(|(_, byte)| **byte == b',')
                    .nth(4)
                    .map(|(index, _)| index + 1);
                let Some(payload_start) = payload_start else {
                    self.buffer.drain(..=end);
                    actions.push(Action::Error("TSPL bitmap has no payload".into()));
                    continue;
                };
                if self.buffer.len() < payload_start + bytes {
                    break;
                }
                let payload = self.buffer[payload_start..payload_start + bytes]
                    .iter()
                    .map(|byte| !byte)
                    .collect::<Vec<_>>();
                if let Err(error) = self.draw(x, y, width, height, &payload, values[4]) {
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
            let mut fields = line.split_whitespace();
            let command = fields.next().unwrap_or("").to_ascii_uppercase();
            let parameters = fields.collect::<Vec<_>>();
            match command.as_str() {
                "SIZE" => match parse_size(&parameters) {
                    Ok((width, height)) => {
                        self.width = width;
                        self.height = height;
                        self.raster = vec![0; checked_len(width, height).unwrap_or(0)];
                    }
                    Err(error) => actions.push(Action::Error(error)),
                },
                // Sensor calibration (feeds labels on a real printer); recorded, nothing printed.
                "GAPDETECT" | "BLINEDETECT" => actions.push(Action::Calibrate),
                "CLS" => {
                    self.raster = vec![0; checked_len(self.width, self.height).unwrap_or(0)];
                }
                "PRINT" => {
                    let sets = parameters
                        .first()
                        .and_then(|value| {
                            value.split(',').next().and_then(|v| v.parse::<u32>().ok())
                        })
                        .unwrap_or(1);
                    let copies = parameters
                        .first()
                        .and_then(|value| {
                            value.split(',').nth(1).and_then(|v| v.parse::<u32>().ok())
                        })
                        .unwrap_or(1);
                    if self.width > 0 && self.height > 0 {
                        actions.push(Action::Format(Format::new(
                            self.width,
                            self.height,
                            sets.saturating_mul(copies),
                            self.raster.clone(),
                        )));
                    }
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
        mode: u32,
    ) -> Result<(), String> {
        let stride = (self.width as usize).div_ceil(8);
        if self.raster.len() != checked_len(self.width, self.height)? {
            return Err("TSPL bitmap before SIZE".into());
        }
        for row in 0..height {
            for bit in 0..width * 8 {
                let target_x = x as usize + bit;
                let target_y = y as usize + row;
                if target_x >= self.width as usize || target_y >= self.height as usize {
                    continue;
                }
                let value = data[row * width + bit / 8] & (0x80 >> (bit % 8));
                let slot = &mut self.raster[target_y * stride + target_x / 8];
                match mode {
                    0 => {
                        if value == 0 {
                            *slot &= !(0x80 >> (target_x % 8));
                        } else {
                            *slot |= 0x80 >> (target_x % 8);
                        }
                    }
                    1 => {
                        if value != 0 {
                            *slot |= 0x80 >> (target_x % 8);
                        }
                    }
                    2 => {
                        if value != 0 {
                            *slot ^= 0x80 >> (target_x % 8);
                        }
                    }
                    _ => return Err(format!("unsupported TSPL bitmap mode {mode}")),
                }
            }
        }
        Ok(())
    }
}

fn parse_size(parameters: &[&str]) -> Result<(u32, u32), String> {
    let values = parameters.join(" ").replace(',', " ");
    let values = values.split_whitespace().collect::<Vec<_>>();
    if values.len() < 2 {
        return Err("SIZE needs width and height".into());
    }
    let separate_units = values.len() >= 4 && values[1].parse::<f64>().is_err();
    let (width, height, unit) = if separate_units {
        (values[0], values[2], values[1])
    } else {
        (values[0], values[1], values.get(2).copied().unwrap_or("in"))
    };
    let width = width.parse::<f64>().map_err(|_| "SIZE width")?;
    let height = height.parse::<f64>().map_err(|_| "SIZE height")?;
    let dots_per_unit = match unit.to_ascii_lowercase().as_str() {
        "mm" => 203.0 / 25.4,
        "dot" => 1.0,
        "in" => 203.0,
        _ => return Err(format!("unsupported SIZE unit {unit}")),
    };
    if width <= 0.0 || height <= 0.0 {
        return Err("SIZE dimensions must be positive".into());
    }
    Ok((
        (width * dots_per_unit).round() as u32,
        (height * dots_per_unit).round() as u32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tspl_bitmap_and_status_round_trip() {
        let mut emulator = TsplEmulator::default();
        let input = b"SIZE 25.4 mm,25.4 mm\nCLS\nBITMAP 0,0,1,2,0,\x7F\xFF\nPRINT 2\n\x1B!?";
        let actions = input
            .chunks(3)
            .flat_map(|chunk| emulator.feed(chunk))
            .collect::<Vec<_>>();
        assert!(actions.iter().any(|action| matches!(action, Action::Format(page) if page.width == 203 && page.copies == 2 && page.raster[0] == 0x80 && page.raster[26] == 0x00)), "{actions:?}");
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Status(Status::Tspl)))
        );
    }

    #[test]
    fn tspl_bitmap_modes_honor_non_byte_aligned_x_offset() {
        for mode in 0..=2 {
            let mut emulator = TsplEmulator::default();
            let input = format!("SIZE 16 dot,1 dot\nCLS\nBITMAP 1,0,1,1,{mode},\x7F\nPRINT\n");
            let actions = emulator.feed(input.as_bytes());
            assert!(
                actions.iter().any(|action| {
                    matches!(action, Action::Format(page) if page.raster == vec![0x40, 0x00])
                }),
                "mode {mode}: {actions:?}"
            );
        }
    }
}
