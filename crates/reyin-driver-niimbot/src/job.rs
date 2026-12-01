//! The per-job Niimbot encoder: page buffering, row packetization and the
//! interactive request/reply walk (see `JobEncoder::interactive`).
//!
//! The walk is driven by `reyin-core` through [`InteractiveEncoder::next_step`]:
//! each phase validates the reply held for the step sent in the previous
//! call, then decides the next step to write.

use std::sync::Arc;

use reyin_model::driver::{InteractiveEncoder, Step};
use reyin_model::options::MediaTracking;
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::{Error, ErrorCode};

use crate::ProtocolGeneration;
use crate::packet;

/// Largest page dimension the protocol and the simulator accept, in dots.
pub const MAX_DOTS: u32 = 8192;
/// Reply timeout for control steps, image rows and status polls.
const TIMEOUT_MS: u32 = 1000;
/// Longest run a single `IMAGE_EMPTY_ROWS` / `IMAGE_REPEAT_ROW` packet covers.
const MAX_RUN: u32 = u8::MAX as u32;

/// Job-level options resolved at `new_job` time.
pub(crate) struct JobConfig {
    /// Protocol generation (v1: D110 and older firmware; v2: B1 and newer).
    pub generation: ProtocolGeneration,
    /// Density on the printer's native scale, `1..=density_max`.
    pub density: u8,
    /// Print head width in dots (for the image-row bit-count header).
    pub max_width_dots: u32,
}

/// One buffered page: packed 1-bit rows, `row_bytes` wide, `rows` long.
struct PageImage {
    cols: u32,
    rows: u32,
    row_bytes: usize,
    data: Vec<u8>,
}

impl PageImage {
    fn row(&self, index: u32) -> &[u8] {
        let start = index as usize * self.row_bytes;
        &self.data[start..start + self.row_bytes]
    }

    fn is_blank(&self, index: u32) -> bool {
        self.row(index).iter().all(|&byte| byte == 0)
    }
}

/// One print block: a page (v2: with native copies) worth of row packets.
/// v1 copies share one packetized page instead of deep-copying it per copy.
struct Block {
    rows: u32,
    cols: u32,
    /// `SET_QUANTITY` value (v2: copies; v1: always 1).
    quantity: u16,
    packets: Arc<Vec<Vec<u8>>>,
}

/// The step the walk is about to send. The reply handed to `next_step` is
/// always the ack for the step sent in the previous call (or `None` on a
/// read timeout).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Phase {
    Density,
    LabelType,
    StartPrint,
    Baseline,
    Dimension { block: usize },
    Quantity { block: usize },
    Rows { block: usize, packet: usize },
    EndPage { block: usize },
    Poll { block: usize },
    EndPrint,
    Done,
}

/// How to read a reply in the poll phases.
enum Classified {
    /// The expected ack (or a read timeout): send the poll now.
    Ack,
    /// A `GET_PRINT_STATUS` reply with the page counter.
    Counter(u16),
}

/// Per-job Niimbot encoder.
pub(crate) struct NiimbotJobEncoder {
    generation: ProtocolGeneration,
    density: u8,
    label_type: u8,
    copies: u32,
    max_width_dots: u32,
    total_pages: u32,
    pages: Vec<PageImage>,
    current: Option<PageImage>,
    blocks: Option<Vec<Block>>,
    phase: Phase,
    /// Pages completed before this job, from the baseline poll.
    baseline: Option<u16>,
    /// The next poll is the confirming poll: its reply (the advanced
    /// counter) is the page-completion signal for `reyin-core`.
    confirming: bool,
    /// Page and copies model behind `physical_labels` (DRV-9).
    labels: reyin_model::driver::LabelCounter,
}

impl NiimbotJobEncoder {
    pub(crate) fn new(config: JobConfig, setup: &JobSetup) -> Result<Self, Error> {
        let copies = setup.copies.max(1);
        if copies > u32::from(u16::MAX) {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("copy count {copies} exceeds 65535"),
            ));
        }
        let label_type = match setup.options.media_tracking {
            MediaTracking::Gap => 1,
            MediaTracking::Mark => 2,
            MediaTracking::Continuous => 3,
        };
        Ok(Self {
            generation: config.generation,
            density: config.density,
            label_type,
            copies,
            max_width_dots: config.max_width_dots,
            total_pages: 0,
            pages: Vec::new(),
            current: None,
            blocks: None,
            phase: Phase::Density,
            baseline: None,
            labels: reyin_model::driver::LabelCounter::new(copies),
            confirming: false,
        })
    }

    /// The print blocks, built once all pages are buffered. v2 folds copies
    /// into `SET_DIMENSION`/`SET_QUANTITY`; v1 repeats the page per copy.
    fn build_blocks(&mut self) -> Result<(), Error> {
        if self.blocks.is_some() {
            return Ok(());
        }
        let mut blocks = Vec::new();
        let mut total: u64 = 0;
        for page in &self.pages {
            // Packetize once; v1 copies share the same packet list.
            let packets = Arc::new(packetize(page, self.max_width_dots)?);
            let repeats = match self.generation {
                ProtocolGeneration::V2 => 1,
                ProtocolGeneration::V1 => self.copies,
            };
            let quantity = match self.generation {
                ProtocolGeneration::V2 => self.copies as u16,
                ProtocolGeneration::V1 => 1,
            };
            for _ in 0..repeats {
                total += u64::from(quantity);
                blocks.push(Block {
                    rows: page.rows,
                    cols: page.cols,
                    quantity,
                    packets: Arc::clone(&packets),
                });
            }
        }
        // The printed-page counter is a u16: a job printing more than 65535
        // labels could never be confirmed by the poll walk (the counter can
        // never reach baseline + total), so reject it up front — for v1
        // (pages × copies blocks) as well as v2 (native quantity).
        if total > u64::from(u16::MAX) {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("job prints {total} pages, exceeding 65535"),
            ));
        }
        self.total_pages = total as u32;
        self.blocks = Some(blocks);
        Ok(())
    }

    fn blocks(&self) -> Result<&[Block], Error> {
        self.blocks
            .as_deref()
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "print blocks not built yet"))
    }

    /// Cumulative labels expected once `block` has printed.
    fn expected_after(&self, block: usize) -> Result<u32, Error> {
        let blocks = self.blocks()?;
        let end = (block + 1).min(blocks.len());
        Ok(blocks[..end]
            .iter()
            .map(|block| u32::from(block.quantity))
            .sum())
    }

    fn step(&self, request: u8, payload: &[u8], page_completed: bool) -> Result<Step, Error> {
        Ok(Step {
            send: packet::frame(request, payload)?,
            expect: Some(packet::reply_framing()),
            timeout_ms: TIMEOUT_MS,
            page_completed,
        })
    }

    /// Classify a reply for a poll phase: an ack of `request` (or a read
    /// timeout) means "send the poll now"; a `GET_PRINT_STATUS` reply carries
    /// the page counter.
    fn classify(request: u8, reply: Option<&[u8]>) -> Result<Classified, Error> {
        let Some(reply) = reply else {
            return Ok(Classified::Ack);
        };
        let frame = packet::parse_frame(reply)?;
        if frame.command == packet::GET_PRINT_STATUS || frame.command == 0xB3 {
            return Ok(Classified::Counter(
                packet::parse_print_status(frame.payload).pages_completed,
            ));
        }
        if packet::is_accepted_reply(request, frame.command) {
            return Ok(Classified::Ack);
        }
        Err(Error::new(
            ErrorCode::ETransportPipe,
            format!(
                "unexpected Niimbot reply {:#04X} in the print-status poll",
                frame.command
            ),
        ))
    }

    /// Lenient ack validation for non-poll steps: `None` (timeout) degrades
    /// to fire-and-forget; a wrong command is a protocol error.
    fn validate(request: u8, reply: Option<&[u8]>) -> Result<(), Error> {
        packet::validate_reply(request, reply).map(|_| ())
    }
}

/// Split a page into `IMAGE_DATA` / `IMAGE_EMPTY_ROWS` / `IMAGE_REPEAT_ROW`
/// packets. Every page yields at least one packet (an all-blank page is one
/// `IMAGE_EMPTY_ROWS` run), because the printer only prints pages it has
/// data for.
///
/// An `IMAGE_DATA` payload is 6 header bytes plus the packed row, so a page
/// whose rows exceed [`packet::MAX_PAYLOAD`] - 6 bytes is rejected: the
/// 1-byte length field could not represent it.
///
/// Split-mode bit counts are emitted only when the row byte count divides
/// into three equal chunks (`head_bytes % 3 == 0`, e.g. the 96- and
/// 384-dot heads); other head widths send zero counts, which the community
/// documentation marks as acceptable (see `docs/standards/niimbot.md`).
fn packetize(page: &PageImage, max_width_dots: u32) -> Result<Vec<Vec<u8>>, Error> {
    if page.row_bytes + 6 > packet::MAX_PAYLOAD {
        return Err(Error::new(
            ErrorCode::EInvalidDocument,
            format!(
                "page width {} dots needs {}-byte image rows, exceeding the {}-byte payload limit",
                page.cols,
                page.row_bytes + 6,
                packet::MAX_PAYLOAD
            ),
        ));
    }
    let head_bytes = (max_width_dots / 8) as usize;
    let chunk = if head_bytes != 0 && head_bytes.is_multiple_of(3) {
        head_bytes / 3
    } else {
        0
    };
    let row_number = |index: u32| [(index >> 8) as u8, index as u8];
    let mut packets = Vec::new();
    let mut index = 0u32;
    while index < page.rows {
        if page.is_blank(index) {
            let mut run = 1u32;
            while index + run < page.rows && page.is_blank(index + run) {
                run += 1;
            }
            let mut sent = 0;
            while sent < run {
                let count = MAX_RUN.min(run - sent);
                packets.push(packet::frame(
                    packet::IMAGE_EMPTY_ROWS,
                    &[
                        row_number(index + sent)[0],
                        row_number(index + sent)[1],
                        count as u8,
                    ],
                )?);
                sent += count;
            }
            index += run;
            continue;
        }
        // Row-bit counts for the 3-byte header (split mode): the head is
        // divided into three equal chunks; counts are capped at 255.
        let row = page.row(index);
        let bit_count = |part: usize| -> u8 {
            if chunk == 0 {
                return 0;
            }
            let start = part * chunk;
            if start >= row.len() {
                return 0;
            }
            row[start..row.len().min(start + chunk)]
                .iter()
                .map(|byte| byte.count_ones() as u16)
                .sum::<u16>()
                .min(255) as u8
        };
        let mut payload = Vec::with_capacity(6 + row.len());
        payload.extend_from_slice(&row_number(index));
        payload.extend_from_slice(&[bit_count(0), bit_count(1), bit_count(2), 1]);
        payload.extend_from_slice(row);
        packets.push(packet::frame(packet::IMAGE_DATA, &payload)?);
        // Run of rows identical to this one: repeat it via IMAGE_REPEAT_ROW.
        let mut repeats = 0u32;
        while index + 1 + repeats < page.rows
            && !page.is_blank(index + 1 + repeats)
            && page.row(index + 1 + repeats) == row
        {
            repeats += 1;
        }
        let mut sent = 0;
        while sent < repeats {
            let count = MAX_RUN.min(repeats - sent);
            packets.push(packet::frame(
                packet::IMAGE_REPEAT_ROW,
                &[
                    row_number(index + sent)[0],
                    row_number(index + sent)[1],
                    count as u8,
                ],
            )?);
            sent += count;
        }
        index += 1 + repeats;
    }
    if packets.is_empty() {
        return Err(Error::new(
            ErrorCode::EInternal,
            "page produced no image packets",
        ));
    }
    Ok(packets)
}

impl reyin_model::driver::JobEncoder for NiimbotJobEncoder {
    fn physical_labels(&self) -> reyin_model::driver::PhysicalLabels {
        self.labels.total()
    }

    fn physical_labels_for(&self, pages: u32) -> reyin_model::driver::PhysicalLabels {
        self.labels.labels_for(pages)
    }

    fn begin_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
        self.phase = Phase::Density;
        self.baseline = None;
        self.confirming = false;
        Ok(())
    }

    fn begin_page(&mut self, page: &PageSetup, _out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.page();
        let width = page.width.0;
        let length = page.length.0;
        if width == 0 || length == 0 || width > MAX_DOTS || length > MAX_DOTS {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("page dimensions {width}x{length} out of range 1..={MAX_DOTS}"),
            ));
        }
        if width > self.max_width_dots {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "page width {width} exceeds the head width {} dots",
                    self.max_width_dots
                ),
            ));
        }
        let row_bytes = RasterBand::min_stride(width);
        self.current = Some(PageImage {
            cols: width,
            rows: length,
            row_bytes,
            data: vec![0; row_bytes * length as usize],
        });
        Ok(())
    }

    fn band(&mut self, band: &RasterBand<'_>, _out: &mut Vec<u8>) -> Result<(), Error> {
        band.validate()?;
        if band.width == 0 {
            return Ok(());
        }
        let Some(page) = &mut self.current else {
            return Err(Error::new(ErrorCode::EInternal, "band outside a page"));
        };
        let band_bottom = band.y.checked_add(band.rows).ok_or_else(|| {
            Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band at y {} with {} rows overflows the coordinate space",
                    band.y, band.rows
                ),
            )
        })?;
        if band.width > page.cols || band_bottom > page.rows {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band at y {} ({} rows, {} wide) does not fit the {}x{} page",
                    band.y, band.rows, band.width, page.cols, page.rows
                ),
            ));
        }
        let packed = RasterBand::min_stride(band.width);
        let last_mask = if band.width.is_multiple_of(8) {
            u8::MAX
        } else {
            u8::MAX << (8 - band.width % 8)
        };
        for (row_index, source) in band.data.chunks_exact(band.stride).enumerate() {
            let target = band.y as usize + row_index;
            let start = target * page.row_bytes;
            page.data[start..start + packed].copy_from_slice(&source[..packed]);
            if packed < page.row_bytes
                && let Some(last) = page.data.get_mut(start + packed - 1)
            {
                *last &= last_mask;
            }
        }
        Ok(())
    }

    fn end_page(&mut self, _page: &PageSetup, _out: &mut Vec<u8>) -> Result<(), Error> {
        let Some(page) = self.current.take() else {
            return Err(Error::new(
                ErrorCode::EInternal,
                "end_page without begin_page",
            ));
        };
        self.pages.push(page);
        Ok(())
    }

    fn end_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
        self.build_blocks()
    }

    fn interactive(&mut self) -> Option<&mut dyn InteractiveEncoder> {
        Some(self)
    }
}

impl InteractiveEncoder for NiimbotJobEncoder {
    fn next_step(&mut self, last_reply: Option<&[u8]>) -> Result<Option<Step>, Error> {
        self.build_blocks()?;
        let generation_v2 = self.generation == ProtocolGeneration::V2;
        let step = match self.phase {
            Phase::Density => {
                self.phase = Phase::LabelType;
                self.step(packet::SET_LABEL_DENSITY, &[self.density], false)?
            }
            Phase::LabelType => {
                Self::validate(packet::SET_LABEL_DENSITY, last_reply)?;
                self.phase = Phase::StartPrint;
                self.step(packet::SET_LABEL_TYPE, &[self.label_type], false)?
            }
            Phase::StartPrint => {
                Self::validate(packet::SET_LABEL_TYPE, last_reply)?;
                let payload: &[u8] = if generation_v2 {
                    &[
                        (self.total_pages >> 8) as u8,
                        self.total_pages as u8,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ]
                } else {
                    &[1]
                };
                self.phase = Phase::Baseline;
                self.step(packet::START_PRINT, payload, false)?
            }
            Phase::Baseline => match Self::classify(packet::START_PRINT, last_reply)? {
                Classified::Ack => self.step(packet::GET_PRINT_STATUS, &[1], false)?,
                Classified::Counter(count) => {
                    self.baseline = Some(count);
                    self.phase = Phase::Dimension { block: 0 };
                    self.step(packet::START_PAGE_PRINT, &[1], false)?
                }
            },
            Phase::Dimension { block } => {
                Self::validate(packet::START_PAGE_PRINT, last_reply)?;
                let blocks = self.blocks()?;
                let page = &blocks[block];
                let mut payload = Vec::with_capacity(6);
                payload.extend_from_slice(&[(page.rows >> 8) as u8, page.rows as u8]);
                payload.extend_from_slice(&[(page.cols >> 8) as u8, page.cols as u8]);
                if generation_v2 {
                    payload.extend_from_slice(&[(page.quantity >> 8) as u8, page.quantity as u8]);
                }
                self.phase = if generation_v2 {
                    Phase::Quantity { block }
                } else {
                    Phase::Rows { block, packet: 0 }
                };
                self.step(packet::SET_DIMENSION, &payload, false)?
            }
            Phase::Quantity { block } => {
                Self::validate(packet::SET_DIMENSION, last_reply)?;
                let quantity = self.blocks()?[block].quantity;
                self.phase = Phase::Rows { block, packet: 0 };
                self.step(
                    packet::SET_QUANTITY,
                    &[(quantity >> 8) as u8, quantity as u8],
                    false,
                )?
            }
            Phase::Rows { block, packet } => {
                let blocks = self.blocks()?;
                let previous = if packet == 0 {
                    if generation_v2 {
                        packet::SET_QUANTITY
                    } else {
                        packet::SET_DIMENSION
                    }
                } else {
                    blocks[block].packets[packet - 1][2]
                };
                Self::validate(previous, last_reply)?;
                let send = blocks[block].packets[packet].clone();
                let last = packet + 1 == blocks[block].packets.len();
                self.phase = if last {
                    Phase::EndPage { block }
                } else {
                    Phase::Rows {
                        block,
                        packet: packet + 1,
                    }
                };
                // Image rows are one-way per the community documentation:
                // no ack is expected, so silent firmware pays no per-row
                // timeout. The simulator models the same behaviour.
                Step {
                    send,
                    expect: None,
                    timeout_ms: TIMEOUT_MS,
                    page_completed: false,
                }
            }
            Phase::EndPage { block } => {
                let blocks = self.blocks()?;
                let last_packet = blocks[block].packets.last().map_or(0, |p| p[2]);
                Self::validate(last_packet, last_reply)?;
                self.phase = Phase::Poll { block };
                self.step(packet::END_PAGE_PRINT, &[1], false)?
            }
            Phase::Poll { block } => {
                match Self::classify(packet::END_PAGE_PRINT, last_reply)? {
                    Classified::Ack => {
                        // `END_PAGE_PRINT` ack or a timed-out poll: ask again,
                        // keeping the confirming flag across the retry.
                        self.step(packet::GET_PRINT_STATUS, &[1], self.confirming)?
                    }
                    Classified::Counter(count) => {
                        let advanced = match self.baseline {
                            Some(baseline) => {
                                u32::from(count)
                                    >= u32::from(baseline).wrapping_add(self.expected_after(block)?)
                            }
                            None => false,
                        };
                        if !advanced {
                            // Not printed yet: poll again. Unproductive polls
                            // are not page-completion signals.
                            self.confirming = false;
                            self.step(packet::GET_PRINT_STATUS, &[1], false)?
                        } else if self.confirming {
                            // The reply to the confirming poll carried the
                            // advanced counter; the page-completion signal
                            // has gone out. Move to the next block or end.
                            self.confirming = false;
                            if block + 1 < self.blocks()?.len() {
                                self.phase = Phase::Dimension { block: block + 1 };
                                self.step(packet::START_PAGE_PRINT, &[1], false)?
                            } else {
                                self.phase = Phase::EndPrint;
                                self.step(packet::END_PRINT, &[1], false)?
                            }
                        } else {
                            // The counter has advanced, so the page is
                            // printed; send the confirming poll. Its reply
                            // (the counter, still advanced) is the truthful
                            // page-completion signal for `reyin-core`.
                            self.confirming = true;
                            self.step(packet::GET_PRINT_STATUS, &[1], true)?
                        }
                    }
                }
            }
            Phase::EndPrint => {
                Self::validate(packet::END_PRINT, last_reply)?;
                self.phase = Phase::Done;
                return Ok(None);
            }
            Phase::Done => return Ok(None),
        };
        Ok(Some(step))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use reyin_model::driver::{Driver, JobEncoder};
    use reyin_model::ids::JobId;
    use reyin_model::options::PrintOptions;
    use reyin_model::raster::{JobSetup, PageSetup};
    use reyin_model::testing::test_profile;
    use reyin_model::units::{Dots, Dpi, Um};

    fn config(generation: ProtocolGeneration) -> JobConfig {
        JobConfig {
            generation,
            density: 2,
            max_width_dots: 96,
        }
    }

    fn resolved() -> reyin_model::options::ResolvedOptions {
        PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(12),
                length: Some(Um::from_mm(20)),
            }),
            ..Default::default()
        }
        .resolve(&crate::NiimbotDriver.capabilities(&test_profile()))
        .expect("options resolve")
    }

    fn setup(copies: u32) -> JobSetup {
        JobSetup {
            job: JobId::new(),
            options: resolved(),
            copies,
            pages: Some(1),
            title: "test".into(),
        }
    }

    fn encoder(generation: ProtocolGeneration, copies: u32) -> NiimbotJobEncoder {
        NiimbotJobEncoder::new(config(generation), &setup(copies)).expect("encoder")
    }

    fn push_page(enc: &mut NiimbotJobEncoder, width: u32, length: u32, rows: &[u8]) {
        let setup = PageSetup {
            index: 0,
            width: Dots(width),
            length: Dots(length),
            dpi: Dpi::square(203),
            options: resolved(),
            last: true,
        };
        let band = RasterBand {
            y: 0,
            rows: length,
            width,
            stride: RasterBand::min_stride(width),
            data: rows,
        };
        let mut out = Vec::new();
        enc.begin_page(&setup, &mut out).unwrap();
        enc.band(&band, &mut out).unwrap();
        enc.end_page(&setup, &mut out).unwrap();
        enc.end_job(&mut out).unwrap();
    }

    fn command_of(step: &Step) -> u8 {
        step.send[2]
    }

    /// Drive the walk to completion. The baseline poll sees counter 0, the
    /// confirmation polls see counter 1 (one label printed). Like
    /// `reyin-core`, fire-and-forget steps (image rows) get no reply.
    fn walk_to_end(enc: &mut NiimbotJobEncoder) -> Vec<u8> {
        let mut reply = None;
        let mut commands = Vec::new();
        let mut polls = 0u8;
        while let Some(step) = enc.next_step(reply.as_deref()).unwrap() {
            commands.push(command_of(&step));
            reply = if step.expect.is_none() {
                None
            } else if command_of(&step) == packet::GET_PRINT_STATUS {
                polls += 1;
                let count = u8::from(polls > 1);
                Some(packet::frame(packet::GET_PRINT_STATUS, &[0, count]).unwrap())
            } else {
                Some(packet::frame(command_of(&step), &[]).unwrap())
            };
        }
        commands
    }

    #[test]
    fn v1_walks_density_to_end_print() {
        let mut enc = encoder(ProtocolGeneration::V1, 1);
        push_page(&mut enc, 8, 1, &[0x80]);
        assert_eq!(
            walk_to_end(&mut enc),
            vec![
                packet::SET_LABEL_DENSITY,
                packet::SET_LABEL_TYPE,
                packet::START_PRINT,
                packet::GET_PRINT_STATUS, // baseline
                packet::START_PAGE_PRINT,
                packet::SET_DIMENSION,
                packet::IMAGE_DATA,
                packet::END_PAGE_PRINT,
                packet::GET_PRINT_STATUS, // poll: counter advanced
                packet::GET_PRINT_STATUS, // confirming poll (page_completed)
                packet::END_PRINT,
            ]
        );
    }

    #[test]
    fn v2_uses_extended_headers_and_quantity() {
        let mut enc = encoder(ProtocolGeneration::V2, 3);
        push_page(&mut enc, 8, 1, &[0x80]);
        let mut reply = None;
        let mut payloads = Vec::new();
        let mut polls = 0u8;
        while let Some(step) = enc.next_step(reply.as_deref()).unwrap() {
            let len = usize::from(step.send[3]);
            payloads.push(step.send[4..4 + len].to_vec());
            reply = if step.expect.is_none() {
                None
            } else if command_of(&step) == packet::GET_PRINT_STATUS {
                polls += 1;
                // Baseline sees 0; later polls see all 3 labels done.
                let count = if polls > 1 { 3 } else { 0 };
                Some(packet::frame(packet::GET_PRINT_STATUS, &[0, count]).unwrap())
            } else {
                Some(packet::frame(command_of(&step), &[]).unwrap())
            };
        }
        // START_PRINT v2: total pages, four zero bytes, colour.
        assert_eq!(payloads[2], vec![0, 3, 0, 0, 0, 0, 0]);
        // SET_DIMENSION v2: rows, columns, copies.
        assert_eq!(payloads[5], vec![0, 1, 0, 8, 0, 3]);
        assert_eq!(payloads[6], vec![0, 3]);
    }

    #[test]
    fn v1_repeats_the_page_for_copies() {
        let mut enc = encoder(ProtocolGeneration::V1, 2);
        push_page(&mut enc, 8, 1, &[0x80]);
        let mut reply = None;
        let mut page_starts = 0;
        let mut polls = 0u8;
        while let Some(step) = enc.next_step(reply.as_deref()).unwrap() {
            if step.expect.is_none() {
                reply = None;
                continue;
            }
            match command_of(&step) {
                packet::GET_PRINT_STATUS => {
                    polls += 1;
                    // Baseline sees 0; two labels advance 0 → 1 → 2.
                    let count = (polls - 1).min(2);
                    reply = Some(packet::frame(packet::GET_PRINT_STATUS, &[0, count]).unwrap());
                }
                command => {
                    if command == packet::START_PAGE_PRINT {
                        page_starts += 1;
                    }
                    reply = Some(packet::frame(command, &[]).unwrap());
                }
            }
        }
        assert_eq!(page_starts, 2, "v1 prints each copy as its own page");
    }

    #[test]
    fn poll_waits_for_the_counter_to_advance() {
        let mut enc = encoder(ProtocolGeneration::V1, 1);
        push_page(&mut enc, 8, 1, &[0x80]);
        let mut reply = None;
        let mut polls = 0u8;
        while let Some(step) = enc.next_step(reply.as_deref()).unwrap() {
            if step.expect.is_none() {
                reply = None;
                continue;
            }
            match command_of(&step) {
                packet::GET_PRINT_STATUS => {
                    polls += 1;
                    // The first two polls show nothing printed yet.
                    let count = polls.saturating_sub(2).min(1);
                    reply = Some(packet::frame(packet::GET_PRINT_STATUS, &[0, count]).unwrap());
                }
                command => reply = Some(packet::frame(command, &[]).unwrap()),
            }
        }
        assert!(polls >= 3, "baseline plus unproductive polls plus confirm");
    }

    #[test]
    fn blank_and_repeated_rows_use_short_packets() {
        // Row 0 drawn, rows 1-2 identical, rows 3-4 blank, row 5 drawn.
        let mut enc = encoder(ProtocolGeneration::V1, 1);
        push_page(&mut enc, 8, 6, &[0x80, 0x40, 0x40, 0, 0, 0x20]);
        let packets = &enc.blocks().unwrap()[0].packets;
        let commands = packets.iter().map(|packet| packet[2]).collect::<Vec<_>>();
        assert_eq!(
            commands,
            vec![
                packet::IMAGE_DATA,
                packet::IMAGE_DATA,
                packet::IMAGE_REPEAT_ROW,
                packet::IMAGE_EMPTY_ROWS,
                packet::IMAGE_DATA,
            ]
        );
        // Row 1 is sent, then repeated once (row 2); blanks cover rows 3-4.
        assert_eq!(&packets[2][4..7], &[0, 1, 1]);
        assert_eq!(&packets[3][4..7], &[0, 3, 2]);
    }

    #[test]
    fn blank_page_still_sends_an_empty_rows_packet() {
        let mut enc = encoder(ProtocolGeneration::V1, 1);
        push_page(&mut enc, 8, 3, &[0, 0, 0]);
        let packets = &enc.blocks().unwrap()[0].packets;
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0][2], packet::IMAGE_EMPTY_ROWS);
        assert_eq!(&packets[0][4..7], &[0, 0, 3]);
    }

    #[test]
    fn image_rows_carry_split_bit_counts() {
        // 96-dot head: 12 bytes per full row, chunks of 4 bytes.
        let mut enc = encoder(ProtocolGeneration::V1, 1);
        let row = [0xFFu8, 0xFF, 0x0F, 0, 0, 0, 0xF0, 0, 0, 0, 0, 0];
        push_page(&mut enc, 96, 1, &row);
        let packets = &enc.blocks().unwrap()[0].packets;
        assert_eq!(packets.len(), 1);
        // Payload: row (2), C1, C2, C3, repeat, data. Chunks are 4 bytes:
        // 0xFF+0xFF+0x0F = 20 bits, 0xF0 = 4 bits, then zeros.
        let payload = &packets[0][4..4 + usize::from(packets[0][3])];
        assert_eq!(&payload[2..5], &[20, 4, 0], "bit counts per chunk");
        assert_eq!(payload[5], 1);
        assert_eq!(&payload[6..], &row);
    }

    #[test]
    fn bands_outside_the_page_are_rejected() {
        let mut enc = encoder(ProtocolGeneration::V1, 1);
        let setup = PageSetup {
            index: 0,
            width: Dots(8),
            length: Dots(1),
            dpi: Dpi::square(203),
            options: resolved(),
            last: true,
        };
        let mut out = Vec::new();
        enc.begin_page(&setup, &mut out).unwrap();
        let wide = RasterBand {
            y: 0,
            rows: 1,
            width: 16,
            stride: 2,
            data: &[0, 0],
        };
        assert!(enc.band(&wide, &mut out).is_err());
        let below = RasterBand {
            y: 1,
            rows: 1,
            width: 8,
            stride: 1,
            data: &[0],
        };
        assert!(enc.band(&below, &mut out).is_err());
        let too_wide = PageSetup {
            width: Dots(128),
            ..setup
        };
        assert!(enc.begin_page(&too_wide, &mut out).is_err());
    }

    #[test]
    fn wrong_reply_command_is_a_protocol_error() {
        let mut enc = encoder(ProtocolGeneration::V1, 1);
        push_page(&mut enc, 8, 1, &[0x80]);
        // First step is SET_LABEL_DENSITY; answer it with garbage.
        let step = enc.next_step(None).unwrap().unwrap();
        assert_eq!(command_of(&step), packet::SET_LABEL_DENSITY);
        let bad = packet::frame(0x02, &[]).unwrap();
        assert!(enc.next_step(Some(&bad)).is_err());
    }

    #[test]
    fn band_geometry_uses_checked_addition() {
        // y + rows near u32::MAX must be a typed reject, not a wrap that
        // passes the bounds check and then panics on the data index.
        let mut enc = encoder(ProtocolGeneration::V1, 1);
        let setup = PageSetup {
            index: 0,
            width: Dots(8),
            length: Dots(10),
            dpi: Dpi::square(203),
            options: resolved(),
            last: true,
        };
        let mut out = Vec::new();
        enc.begin_page(&setup, &mut out).unwrap();
        let overflowing = RasterBand {
            y: u32::MAX - 1,
            rows: 4,
            width: 8,
            stride: 1,
            data: &[0, 0, 0, 0],
        };
        let error = enc.band(&overflowing, &mut out).expect_err("typed reject");
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        let at_the_top = RasterBand {
            y: u32::MAX,
            rows: 1,
            width: 8,
            stride: 1,
            data: &[0],
        };
        assert!(enc.band(&at_the_top, &mut out).is_err());
    }

    #[test]
    fn oversized_image_rows_are_rejected() {
        // 2048 dots → 256 row bytes → a 262-byte IMAGE_DATA payload, which
        // the 1-byte length field cannot represent.
        let mut enc = NiimbotJobEncoder::new(
            JobConfig {
                generation: ProtocolGeneration::V1,
                density: 2,
                max_width_dots: 2048,
            },
            &setup(1),
        )
        .expect("encoder");
        let setup = PageSetup {
            index: 0,
            width: Dots(2048),
            length: Dots(1),
            dpi: Dpi::square(203),
            options: resolved(),
            last: true,
        };
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 2048,
            stride: 256,
            data: &[0xFF; 256],
        };
        let mut out = Vec::new();
        enc.begin_page(&setup, &mut out).unwrap();
        enc.band(&band, &mut out).unwrap();
        enc.end_page(&setup, &mut out).unwrap();
        let error = enc.end_job(&mut out).expect_err("typed reject");
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn image_rows_are_fire_and_forget() {
        // The community documentation marks image packets one-way: no ack is
        // expected, so firmware that stays silent costs no per-row timeout.
        let mut enc = encoder(ProtocolGeneration::V2, 1);
        push_page(&mut enc, 96, 2, &[0xFF; 24]);
        let mut reply = None;
        let mut saw_a_row = false;
        let mut polls = 0u8;
        while let Some(step) = enc.next_step(reply.as_deref()).unwrap() {
            let is_row = matches!(
                command_of(&step),
                packet::IMAGE_DATA | packet::IMAGE_EMPTY_ROWS | packet::IMAGE_REPEAT_ROW
            );
            if is_row {
                saw_a_row = true;
                assert_eq!(step.expect, None, "image rows are one-way");
            } else {
                assert!(step.expect.is_some(), "control steps expect a reply");
            }
            reply = if step.expect.is_none() {
                None
            } else if command_of(&step) == packet::GET_PRINT_STATUS {
                polls += 1;
                // The baseline poll sees counter 0; later polls see 1.
                let count = u8::from(polls > 1);
                Some(packet::frame(packet::GET_PRINT_STATUS, &[0, count]).unwrap())
            } else {
                Some(packet::frame(command_of(&step), &[]).unwrap())
            };
        }
        assert!(saw_a_row);
    }

    #[test]
    fn only_the_confirming_poll_marks_the_page_completed() {
        // The counter stays at 0 for two polls, then advances: exactly one
        // step may carry `page_completed` — the confirming poll, whose reply
        // reports the advanced counter.
        let mut enc = encoder(ProtocolGeneration::V1, 1);
        push_page(&mut enc, 8, 1, &[0x80]);
        let mut reply = None;
        let mut polls = 0u8;
        let mut completed = Vec::new();
        while let Some(step) = enc.next_step(reply.as_deref()).unwrap() {
            if step.page_completed {
                completed.push(command_of(&step));
            }
            reply = if step.expect.is_none() {
                None
            } else if command_of(&step) == packet::GET_PRINT_STATUS {
                polls += 1;
                let count = polls.saturating_sub(2).min(1);
                Some(packet::frame(packet::GET_PRINT_STATUS, &[0, count]).unwrap())
            } else {
                Some(packet::frame(command_of(&step), &[]).unwrap())
            };
        }
        assert!(polls >= 3, "baseline plus unproductive polls plus confirm");
        assert_eq!(
            completed,
            vec![packet::GET_PRINT_STATUS],
            "only the confirming poll is a page-completion signal"
        );
    }

    #[test]
    fn heads_not_splitting_into_three_chunks_send_zero_counts() {
        // A 64-dot head is 8 bytes per row; 8 % 3 != 0, so split-mode bit
        // counts are unavailable and zero counts are sent instead (the row
        // data is authoritative).
        let mut enc = NiimbotJobEncoder::new(
            JobConfig {
                generation: ProtocolGeneration::V1,
                density: 2,
                max_width_dots: 64,
            },
            &setup(1),
        )
        .expect("encoder");
        push_page(&mut enc, 64, 1, &[0xFF; 8]);
        let packets = &enc.blocks().unwrap()[0].packets;
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0][2], packet::IMAGE_DATA);
        let payload = &packets[0][4..4 + usize::from(packets[0][3])];
        assert_eq!(&payload[2..5], &[0, 0, 0], "zero split counts");
        assert_eq!(payload[5], 1);
        assert_eq!(&payload[6..], [0xFF; 8]);
    }

    #[test]
    fn v1_copies_share_the_packetized_page() {
        let mut enc = encoder(ProtocolGeneration::V1, 2);
        push_page(&mut enc, 8, 1, &[0x80]);
        let blocks = enc.blocks().unwrap();
        assert_eq!(blocks.len(), 2, "one block per copy");
        assert!(
            Arc::ptr_eq(&blocks[0].packets, &blocks[1].packets),
            "v1 copies must share the packet list, not deep-copy it"
        );
    }

    #[test]
    fn v1_rejects_jobs_that_exceed_the_page_counter() {
        // v1 folds copies into repeated page blocks: 2 pages × 40000 copies
        // = 80000 labels, and the u16 printed-page counter can never reach
        // baseline + 80000 — the poll walk would hang forever. Reject at
        // job build, the same point (and with the same error) as v2.
        let mut enc = encoder(ProtocolGeneration::V1, 40_000);
        for _ in 0..2 {
            let setup = PageSetup {
                index: 0,
                width: Dots(8),
                length: Dots(1),
                dpi: Dpi::square(203),
                options: resolved(),
                last: true,
            };
            let band = RasterBand {
                y: 0,
                rows: 1,
                width: 8,
                stride: 1,
                data: &[0x80],
            };
            let mut out = Vec::new();
            enc.begin_page(&setup, &mut out).unwrap();
            enc.band(&band, &mut out).unwrap();
            enc.end_page(&setup, &mut out).unwrap();
        }
        let mut out = Vec::new();
        let error = enc.end_job(&mut out).expect_err("typed reject");
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn v1_largest_counter_valid_combination_builds() {
        // 1 page × 65535 copies = 65535 labels: exactly at the u16 counter
        // limit, so the job must build (and produce one block per copy).
        let mut enc = encoder(ProtocolGeneration::V1, 65_535);
        push_page(&mut enc, 8, 1, &[0x80]);
        assert_eq!(enc.blocks().unwrap().len(), 65_535);
    }
}
