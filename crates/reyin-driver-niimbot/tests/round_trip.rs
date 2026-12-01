//! Round-trip tests: drive a job through `NiimbotDriver`'s interactive walk
//! and feed each step to the `reyin-sim` Niimbot emulator, which must print
//! back the exact fixture raster. Page completion is confirmed through the
//! printed-page counter, as on a real device.

#![allow(clippy::unwrap_used)]

use reyin_driver_niimbot::NiimbotDriver;
use reyin_model::driver::{Driver, JobEncoder};
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::units::{Dots, Um};
use reyin_sim::niimbot::{NiimbotAction, NiimbotEmulator, NiimbotFormat, frame};

const FIXTURES: [&str; 6] = [
    "checkerboard_384x128",
    "text_384x96",
    "lines_1px_384x200",
    "full_black_384x64",
    "empty_384x64",
    "odd_203x37",
];

/// A test session: the emulator plus the device-side page counter.
struct Session {
    emulator: NiimbotEmulator,
    printed: Vec<NiimbotFormat>,
    pages_completed: u16,
}

impl Session {
    fn new() -> Self {
        Self {
            emulator: NiimbotEmulator::default(),
            printed: Vec::new(),
            pages_completed: 0,
        }
    }

    /// Feed one step's bytes (in small chunks) and return the reply the
    /// device would send for it. `expect_reply` mirrors `Step::expect`:
    /// fire-and-forget steps (image rows) get no reply.
    fn send(&mut self, bytes: &[u8], expect_reply: bool) -> Option<Vec<u8>> {
        let mut reply = None;
        for chunk in bytes.chunks(3) {
            for action in self.emulator.feed(chunk) {
                match action {
                    NiimbotAction::Format(format) => {
                        // The device prints `copies` labels from one page.
                        self.pages_completed =
                            self.pages_completed.saturating_add(format.copies as u16);
                        self.printed.push(format);
                    }
                    NiimbotAction::Pages => {
                        reply = Some(
                            frame(0xA3, &self.pages_completed.to_be_bytes())
                                .expect("the pages reply is two bytes"),
                        );
                    }
                    NiimbotAction::Reply(bytes) => reply = Some(bytes),
                    NiimbotAction::Error(error) => {
                        panic!("emulator rejected driver bytes: {error}")
                    }
                }
            }
        }
        if expect_reply {
            Some(reply.unwrap_or_else(|| {
                panic!("emulator produced no reply for {}", hex(bytes));
            }))
        } else {
            None
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn profile(generation: &str) -> reyin_model::device::DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "niimbot".into();
    profile.driver_options = serde_json::json!({
        "protocol_generation": generation,
        "max_width_dots": 384,
        "density_max": 5,
    });
    profile
}

fn options(
    driver: &NiimbotDriver,
    profile: &reyin_model::device::DeviceProfile,
) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(48),
            length: Some(Um::from_mm(150)),
        }),
        ..Default::default()
    }
    .resolve(&driver.capabilities(profile))
    .expect("options resolve")
}

fn encoder(
    profile: &reyin_model::device::DeviceProfile,
    options: &ResolvedOptions,
    copies: u32,
) -> Box<dyn JobEncoder> {
    let setup = JobSetup {
        job: JobId::new(),
        options: options.clone(),
        copies,
        pages: Some(1),
        title: "round-trip".into(),
    };
    NiimbotDriver.new_job(profile, &setup).unwrap()
}

fn push_band(
    enc: &mut Box<dyn JobEncoder>,
    page: &PageSetup,
    band: &RasterBand<'_>,
    out: &mut Vec<u8>,
) {
    enc.begin_page(page, out).unwrap();
    enc.band(band, out).unwrap();
    enc.end_page(page, out).unwrap();
}

fn page(options: &ResolvedOptions, width: u32, length: u32, index: u32, last: bool) -> PageSetup {
    PageSetup {
        index,
        width: Dots(width),
        length: Dots(length),
        dpi: options.resolution,
        options: options.clone(),
        last,
    }
}

/// Drive the whole interactive job; returns the pages the emulator printed.
fn run_job(enc: &mut Box<dyn JobEncoder>, session: &mut Session) -> Vec<NiimbotFormat> {
    let interactive = enc.interactive().expect("niimbot is interactive");
    let mut reply = None;
    while let Some(step) = interactive.next_step(reply.as_deref()).unwrap() {
        reply = session.send(&step.send, step.expect.is_some());
    }
    std::mem::take(&mut session.printed)
}

#[test]
fn fixtures_round_trip_through_the_emulator() {
    for name in FIXTURES {
        for generation in ["v1", "v2"] {
            let raster = reyin_fixtures::raster(name);
            let profile = profile(generation);
            let driver = NiimbotDriver;
            let opts = options(&driver, &profile);
            let mut enc = encoder(&profile, &opts, 1);
            let setup_page = page(&opts, raster.width, raster.height, 0, true);
            let band = RasterBand {
                y: 0,
                rows: raster.height,
                width: raster.width,
                stride: raster.stride,
                data: &raster.data,
            };
            let mut out = Vec::new();
            enc.begin_job(&mut out).unwrap();
            push_band(&mut enc, &setup_page, &band, &mut out);
            enc.end_job(&mut out).unwrap();

            let mut session = Session::new();
            let printed = run_job(&mut enc, &mut session);
            assert_eq!(printed.len(), 1, "{name}/{generation}");
            let format = &printed[0];
            assert_eq!(
                (format.width, format.length),
                (raster.width, raster.height),
                "{name}/{generation}"
            );
            assert_eq!(format.copies, 1, "{name}/{generation}");
            assert_eq!(
                format.raster, raster.data,
                "raster mismatch for {name}/{generation}"
            );
        }
    }
}

#[test]
fn v2_folds_copies_into_the_page() {
    let raster = reyin_fixtures::raster("text_384x96");
    let profile = profile("v2");
    let driver = NiimbotDriver;
    let opts = options(&driver, &profile);
    let mut enc = encoder(&profile, &opts, 3);
    let setup_page = page(&opts, raster.width, raster.height, 0, true);
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    push_band(&mut enc, &setup_page, &band, &mut out);
    enc.end_job(&mut out).unwrap();

    let mut session = Session::new();
    let printed = run_job(&mut enc, &mut session);
    assert_eq!(printed.len(), 1);
    assert_eq!(printed[0].copies, 3, "native copies in SET_DIMENSION");
    assert_eq!(printed[0].raster, raster.data);
}

#[test]
fn v1_prints_each_copy_as_its_own_page() {
    let raster = reyin_fixtures::raster("text_384x96");
    let profile = profile("v1");
    let driver = NiimbotDriver;
    let opts = options(&driver, &profile);
    let mut enc = encoder(&profile, &opts, 3);
    let setup_page = page(&opts, raster.width, raster.height, 0, true);
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    push_band(&mut enc, &setup_page, &band, &mut out);
    enc.end_job(&mut out).unwrap();

    let mut session = Session::new();
    let printed = run_job(&mut enc, &mut session);
    assert_eq!(printed.len(), 3, "v1 repeats the page per copy");
    for format in &printed {
        assert_eq!(format.copies, 1);
        assert_eq!(format.raster, raster.data);
    }
}

#[test]
fn multi_page_jobs_print_in_order() {
    let first = reyin_fixtures::raster("checkerboard_384x128");
    let second = reyin_fixtures::raster("full_black_384x64");
    let profile = profile("v2");
    let driver = NiimbotDriver;
    let opts = options(&driver, &profile);
    let mut enc = encoder(&profile, &opts, 1);
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    for (index, (raster, last)) in [(&first, false), (&second, true)].into_iter().enumerate() {
        let setup_page = page(&opts, raster.width, raster.height, index as u32, last);
        let band = RasterBand {
            y: 0,
            rows: raster.height,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data,
        };
        push_band(&mut enc, &setup_page, &band, &mut out);
    }
    enc.end_job(&mut out).unwrap();

    let mut session = Session::new();
    let printed = run_job(&mut enc, &mut session);
    assert_eq!(printed.len(), 2);
    assert_eq!(printed[0].raster, first.data);
    assert_eq!(
        (printed[0].width, printed[0].length),
        (first.width, first.height)
    );
    assert_eq!(printed[1].raster, second.data);
    assert_eq!(
        (printed[1].width, printed[1].length),
        (second.width, second.height)
    );
}

#[test]
fn split_bands_reassemble_into_one_page() {
    let raster = reyin_fixtures::raster("text_384x96");
    let profile = profile("v1");
    let driver = NiimbotDriver;
    let opts = options(&driver, &profile);
    let mut enc = encoder(&profile, &opts, 1);
    let half = raster.height / 2;
    let split = half as usize * raster.stride;
    let setup_page = page(&opts, raster.width, raster.height, 0, true);
    let bands = [
        RasterBand {
            y: 0,
            rows: half,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data[..split],
        },
        RasterBand {
            y: half,
            rows: raster.height - half,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data[split..],
        },
    ];
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    enc.begin_page(&setup_page, &mut out).unwrap();
    enc.band(&bands[0], &mut out).unwrap();
    enc.band(&bands[1], &mut out).unwrap();
    enc.end_page(&setup_page, &mut out).unwrap();
    enc.end_job(&mut out).unwrap();

    let mut session = Session::new();
    let printed = run_job(&mut enc, &mut session);
    assert_eq!(printed.len(), 1);
    assert_eq!(printed[0].raster, raster.data);
    assert_eq!(printed[0].length, raster.height);
}

#[test]
fn the_command_sequence_matches_the_specified_job_flow() {
    let raster = reyin_fixtures::raster("odd_203x37");
    let profile = profile("v1");
    let driver = NiimbotDriver;
    let opts = options(&driver, &profile);
    let mut enc = encoder(&profile, &opts, 1);
    let setup_page = page(&opts, raster.width, raster.height, 0, true);
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    push_band(&mut enc, &setup_page, &band, &mut out);
    enc.end_job(&mut out).unwrap();

    let mut session = Session::new();
    let interactive = enc.interactive().expect("niimbot is interactive");
    let mut reply = None;
    let mut commands = Vec::new();
    while let Some(step) = interactive.next_step(reply.as_deref()).unwrap() {
        commands.push(step.send[2]);
        reply = session.send(&step.send, step.expect.is_some());
    }
    let image_rows = commands
        .iter()
        .filter(|&&c| c == 0x85 || c == 0x84 || c == 0x83)
        .count();
    assert!(image_rows > 0);
    let flow: Vec<u8> = commands
        .iter()
        .copied()
        .filter(|&c| c != 0x85 && c != 0x84 && c != 0x83)
        .collect();
    assert_eq!(
        flow,
        vec![
            0x21, // SET_LABEL_DENSITY
            0x23, // SET_LABEL_TYPE
            0x01, // START_PRINT
            0xA3, // baseline poll
            0x03, // START_PAGE_PRINT
            0x13, // SET_DIMENSION
            0xE3, // END_PAGE_PRINT
            0xA3, // poll: counter advanced
            0xA3, // confirming poll (page_completed)
            0xF3, // END_PRINT
        ]
    );
}

// ---- Hostile-value gate (spec DRV-6, DRV-7, DRV-8; no firmware coverage) ----

#[path = "../../../tests/corpus/gate.rs"]
mod gate;

#[path = "../../../tests/corpus/framing.rs"]
mod framing;

/// Every corpus value, in Reject and Allow modes plus the bounded property test, changes
/// only the image rows of a Niimbot job (all interactive steps, concatenated) and never
/// the job title bytes; the emulator prints exactly the hostile raster. Then
/// `automation_safe` is asserted. The strict reader accounts for every packet of the job
/// (head, length, checksum and tail of each, the black counts and repeat counts of image
/// rows recomputed), separate from the pixel check, and its decoded pixels equal the input
/// raster, including blank and repeated rows. The row width (48 bytes), the black-count chunk (16
/// bytes, a third of the 384-dot head) and the row count of the print block (16, counting blank
/// and repeated rows) are the fixture's own numbers, passed in and compared here, not read back
/// from the job. The dimension command must also declare those dimensions and, in v2, one copy.
#[test]
fn hostile_corpus() {
    let (width, rows, stride) = (384u32, 16u32, 48usize);
    for generation in ["v1", "v2"] {
        let profile = profile(generation);
        let driver = NiimbotDriver;
        let opts = options(&driver, &profile);
        // Run the whole job against the emulator; return every byte the driver sent and
        // the formats the emulator printed.
        let run = |title: &str, data: &[u8]| -> (Vec<u8>, Vec<NiimbotFormat>) {
            let setup = JobSetup {
                job: JobId::new(),
                options: opts.clone(),
                copies: 1,
                pages: Some(1),
                title: title.into(),
            };
            let mut enc = driver.new_job(&profile, &setup).unwrap();
            let setup_page = page(&opts, width, rows, 0, true);
            let band = RasterBand {
                y: 0,
                rows,
                width,
                stride,
                data,
            };
            let mut out = Vec::new();
            enc.begin_job(&mut out).unwrap();
            push_band(&mut enc, &setup_page, &band, &mut out);
            enc.end_job(&mut out).unwrap();
            let mut session = Session::new();
            let interactive = enc.interactive().expect("niimbot is interactive");
            let mut sent = Vec::new();
            let mut reply = None;
            while let Some(step) = interactive.next_step(reply.as_deref()).unwrap() {
                sent.extend_from_slice(&step.send);
                reply = session.send(&step.send, step.expect.is_some());
            }
            (sent, std::mem::take(&mut session.printed))
        };
        let encode = |title: &str, data: &[u8]| run(title, data).0;
        let rig = gate::Rig {
            name: "niimbot",
            stride,
            rows,
            // Per-row framing (header and checksum) on top of the data.
            budget: stride * rows as usize * 2 + rows as usize * 16 + 256,
            encode: &encode,
        };
        rig.run_both();
        // The head is 384 dots, 48 bytes: the black counts split it into thirds of 16 bytes.
        let mut expected_dimensions = Vec::new();
        expected_dimensions.extend_from_slice(&(rows as u16).to_be_bytes());
        expected_dimensions.extend_from_slice(&(width as u16).to_be_bytes());
        if generation == "v2" {
            expected_dimensions.extend_from_slice(&1u16.to_be_bytes());
        }
        let read = |job: &[u8]| {
            let parsed = framing::niimbot(job, Some(stride), Some(16))?;
            let dimensions = parsed
                .tokens
                .iter()
                .filter_map(|token| match token.as_slice() {
                    [0x55, 0x55, 0x13, len, rest @ ..] => rest.get(..usize::from(*len)),
                    _ => None,
                });
            if !dimensions.eq(std::iter::once(expected_dimensions.as_slice())) {
                return Err("dimension packet differs from the fixture".into());
            }
            Ok(parsed)
        };
        let checked = framing::check_rasters(
            "niimbot",
            &read,
            &encode,
            &|raster| raster.to_vec(),
            &[framing::Block {
                stride: 48,
                rows: 16,
            }],
            &gate::row_rasters(stride, rows),
        );
        assert!(
            checked >= 100,
            "niimbot {generation}: only {checked} rasters"
        );
        for e in gate::entries_for(gate::Mode::Allow) {
            let data = gate::raster_with(&e.value, stride, rows);
            let printed = run(&e.value, &data).1;
            assert_eq!(printed.len(), 1, "{} ({generation})", e.id);
            assert_eq!(printed[0].raster, data, "{} ({generation})", e.id);
        }
    }
    const { assert!(reyin_driver_niimbot::AUTOMATION_SAFE) };
    assert!(NiimbotDriver.automation_safe());
}
