//! The in-command copy model of every encoder (spec DRV-9), proven at encoder level.
//!
//! `reyin-core` hands most encoders `copies = 1` and repeats pages itself, so a job through
//! the manager never exercises the copy count a language carries inside its own commands
//! (ZPL `^PQ`, EPL `P`, CPCL quantity, TSPL `PRINT`, Brother page frames, Niimbot quantity).
//! Here each of the nine encoders is driven directly with `copies > 1`, its bytes go to the
//! emulator of that language, and the count the encoder reports must equal the labels the
//! emulator printed. A count one short must be rejected by the same comparison. Emulator runs
//! carry no firmware coverage.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use reyin_model::capabilities::Features;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::{Driver, JobEncoder, PhysicalLabels};
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::transport::{DeviceAddress, TransportKind, TransportProvider};
use reyin_model::units::{Dots, Dpi, Um};
use reyin_sim::niimbot::{NiimbotAction, NiimbotEmulator, frame};
use reyin_sim::{Emulator, SimDevice, SimProvider};

/// How the labels a byte stream prints are counted.
#[derive(Copy, Clone)]
enum Sink {
    /// A simulated device behind the transport interface.
    Device(Emulator, &'static str),
    /// The Brother raster emulator with the 128-pin head of the PT family.
    BrotherPt,
    /// The Niimbot interactive walk against its emulator.
    Niimbot,
}

struct Subject {
    name: &'static str,
    driver: Arc<dyn Driver>,
    profile: DeviceProfile,
    width_mm: i32,
    length_mm: Option<i32>,
    sink: Sink,
}

fn catalog(id: &str) -> DeviceProfile {
    reyin_profiles::Catalog::builtin()
        .device(id)
        .unwrap_or_else(|| panic!("profile {id}"))
        .clone()
}

fn subjects() -> Vec<Subject> {
    let mut tspl_native = catalog("generic-tspl-203");
    tspl_native.driver_options = serde_json::json!({"use_native_copies": true});
    let mut pt = test_profile();
    pt.driver = "brother-pt".into();
    pt.media.resolutions = vec![Dpi::square(180)];
    pt.media.max_width_dots = 128;
    pt.features |= Features::CONTINUOUS;
    let niimbot = |generation: &str| {
        let mut p = test_profile();
        p.driver = "niimbot".into();
        p.driver_options = serde_json::json!({
            "protocol_generation": generation,
            "max_width_dots": 384,
            "density_max": 5,
        });
        p
    };
    let s = |name, driver: Arc<dyn Driver>, profile, width_mm, length_mm, sink| Subject {
        name,
        driver,
        profile,
        width_mm,
        length_mm,
        sink,
    };
    vec![
        s(
            "zpl",
            Arc::new(reyin_driver_zpl::ZplDriver),
            catalog("zebra-zd421-203"),
            50,
            Some(25),
            Sink::Device(Emulator::Zpl, "zebra-zd421-203"),
        ),
        s(
            "epl",
            Arc::new(reyin_driver_epl::EplDriver),
            catalog("generic-epl-203"),
            50,
            Some(25),
            Sink::Device(Emulator::Epl, "generic-epl-203"),
        ),
        s(
            "cpcl",
            Arc::new(reyin_driver_cpcl::CpclDriver),
            catalog("generic-cpcl-203"),
            50,
            Some(25),
            Sink::Device(Emulator::Cpcl, "generic-cpcl-203"),
        ),
        s(
            "tspl-native",
            Arc::new(reyin_driver_tspl::TsplDriver),
            tspl_native,
            50,
            Some(25),
            Sink::Device(Emulator::Tspl, "generic-tspl-203"),
        ),
        s(
            "tspl-host",
            Arc::new(reyin_driver_tspl::TsplDriver),
            catalog("generic-tspl-203"),
            50,
            Some(25),
            Sink::Device(Emulator::Tspl, "generic-tspl-203"),
        ),
        s(
            "escpos",
            Arc::new(reyin_driver_escpos::EscPosDriver),
            catalog("phomemo-m110"),
            50,
            Some(25),
            Sink::Device(Emulator::EscPos, "phomemo-m110"),
        ),
        s(
            "dymo",
            Arc::new(reyin_driver_dymo::DymoDriver),
            catalog("dymo-lw450"),
            50,
            Some(25),
            Sink::Device(Emulator::DymoLw4, "dymo-lw450"),
        ),
        s(
            "brother-ql",
            Arc::new(reyin_driver_brother_ql::BrotherQlDriver),
            catalog("brother-ql-820nwb"),
            62,
            Some(29),
            Sink::Device(Emulator::BrotherQl, "brother-ql-820nwb"),
        ),
        s(
            "brother-pt",
            Arc::new(reyin_driver_brother_pt::BrotherPtDriver),
            pt,
            12,
            None,
            Sink::BrotherPt,
        ),
        s(
            "niimbot-v1",
            Arc::new(reyin_driver_niimbot::NiimbotDriver),
            niimbot("v1"),
            48,
            Some(150),
            Sink::Niimbot,
        ),
        s(
            "niimbot-v2",
            Arc::new(reyin_driver_niimbot::NiimbotDriver),
            niimbot("v2"),
            48,
            Some(150),
            Sink::Niimbot,
        ),
    ]
}

impl Subject {
    fn options(&self) -> ResolvedOptions {
        PrintOptions {
            media_size: Some(MediaSize {
                width: Um::from_mm(self.width_mm),
                length: self.length_mm.map(Um::from_mm),
            }),
            ..Default::default()
        }
        .resolve(&self.driver.capabilities(&self.profile))
        .unwrap_or_else(|_| panic!("{}: options resolve", self.name))
    }

    fn encoder(&self, copies: u32) -> Result<Box<dyn JobEncoder>, reyin_model::Error> {
        self.driver.new_job(
            &self.profile,
            &JobSetup {
                job: JobId::new(),
                options: self.options(),
                copies,
                pages: Some(1),
                title: String::new(),
            },
        )
    }

    fn page(&self, options: &ResolvedOptions, index: u32, last: bool) -> PageSetup {
        let width = self
            .driver
            .printable_width(&self.profile, options)
            .unwrap()
            .0
            .min(64);
        PageSetup {
            index,
            width: Dots(width),
            length: Dots(8),
            dpi: options.resolution,
            options: options.clone(),
            last,
        }
    }

    /// Encode `pages` pages with `copies` copies; returns the bytes (or, for Niimbot, the
    /// encoder to walk) and the count the encoder reports at the end.
    fn encode(&self, copies: u32, pages: u32) -> (Box<dyn JobEncoder>, Vec<u8>) {
        let options = self.options();
        let mut enc = self.encoder(copies).unwrap();
        let mut out = Vec::new();
        enc.begin_job(&mut out).unwrap();
        for index in 0..pages {
            let page = self.page(&options, index, index + 1 == pages);
            enc.begin_page(&page, &mut out).unwrap();
            let stride = RasterBand::min_stride(page.width.0);
            let data = vec![0xFFu8; stride * 8];
            let band = RasterBand {
                y: 0,
                rows: 8,
                width: page.width.0,
                stride,
                data: &data,
            };
            enc.band(&band, &mut out).unwrap();
            enc.end_page(&page, &mut out).unwrap();
        }
        enc.end_job(&mut out).unwrap();
        (enc, out)
    }

    /// Labels the emulator of this language prints for the encoded job.
    async fn printed(&self, enc: &mut Box<dyn JobEncoder>, bytes: &[u8]) -> u64 {
        match self.sink {
            Sink::Device(emulator, profile) => {
                let provider = SimProvider::new();
                let device = SimDevice::new(emulator, profile, "copies");
                provider.add(device.clone());
                let link = provider
                    .open(
                        &DeviceAddress {
                            kind: TransportKind::Sim,
                            address: device.address(),
                        },
                        &Default::default(),
                    )
                    .await
                    .unwrap();
                link.write_all(bytes).await.unwrap();
                device.advance_time(Duration::from_secs(3600));
                device.printed().len() as u64 + device.pages_dropped()
            }
            Sink::BrotherPt => count_pt_frames(bytes),
            Sink::Niimbot => {
                let mut emulator = NiimbotEmulator::default();
                let mut printed: u64 = 0;
                let mut completed: u16 = 0;
                let step_driver = enc.interactive().expect("niimbot is interactive");
                let mut reply: Option<Vec<u8>> = None;
                while let Some(step) = step_driver.next_step(reply.as_deref()).unwrap() {
                    reply = None;
                    for action in emulator.feed(&step.send) {
                        match action {
                            NiimbotAction::Format(f) => {
                                printed += u64::from(f.copies);
                                completed = completed.saturating_add(f.copies as u16);
                            }
                            NiimbotAction::Pages => {
                                reply = Some(frame(0xA3, &completed.to_be_bytes()).unwrap());
                            }
                            NiimbotAction::Reply(b) => reply = Some(b),
                            NiimbotAction::Error(e) => panic!("{e}"),
                        }
                    }
                }
                printed
            }
        }
    }
}

/// Page frames of a P-touch raster stream: the Brother QL emulator does not model the `G` line
/// command of this family, so the frames are walked here with the command lengths of the
/// driver's own documented framing (`ESC i z/M/A/K/d`, `M n`, `G n1 n2 data`, `FF` or `^Z`).
fn count_pt_frames(bytes: &[u8]) -> u64 {
    let mut i = 0;
    let mut frames = 0;
    while i < bytes.len() {
        match &bytes[i..] {
            [0, ..] => i += 1,
            [0x1B, 0x40, ..] => i += 2,
            [0x1B, 0x69, 0x61, ..] | [0x1B, 0x69, 0x4D | 0x41 | 0x4B, ..] => i += 4,
            [0x1B, 0x69, 0x7A, ..] => i += 13,
            [0x1B, 0x69, 0x64, ..] => i += 5,
            [0x4D, _, ..] => i += 2,
            [0x47, lo, hi, ..] => i += 3 + usize::from(u16::from_le_bytes([*lo, *hi])),
            [0x5A, ..] => i += 1,
            [0x0C | 0x1A, ..] => {
                frames += 1;
                i += 1;
            }
            other => panic!("unexpected P-touch byte {:#04x} at {i}", other[0]),
        }
    }
    frames
}

/// `Ok` only when the count equals what printed; a count too low (or too high) is `Err`.
fn agrees(count: PhysicalLabels, printed: u64) -> Result<(), String> {
    if count == PhysicalLabels::Known(printed) {
        Ok(())
    } else {
        Err(format!(
            "encoder reported {count:?}, emulator printed {printed}"
        ))
    }
}

/// With `copies > 1` (zero and one included) every encoder's count equals the labels its own
/// framing prints, for one and for several pages, and the pre-encode count agrees.
#[tokio::test(start_paused = true)]
async fn encoder_count_equals_copies_the_framing_prints() {
    for subject in subjects() {
        for pages in [1u32, 2] {
            for copies in [0u32, 1, 2, 7, 50] {
                let (mut enc, bytes) = subject.encode(copies, pages);
                let count = enc.physical_labels();
                let before = subject.encoder(copies).unwrap().physical_labels_for(pages);
                let printed = subject.printed(&mut enc, &bytes).await;
                agrees(count, printed).unwrap_or_else(|e| {
                    panic!("{} pages {pages} copies {copies}: {e}", subject.name)
                });
                assert_eq!(before, count, "{} pre-encode", subject.name);
                // A driver that under-reports by one label is caught by the same check.
                if let PhysicalLabels::Known(n) = count {
                    assert!(
                        agrees(PhysicalLabels::Known(n - 1), printed).is_err(),
                        "{}",
                        subject.name
                    );
                }
            }
        }
    }
}

/// A copy count inside the command really multiplies the labels: with copies 7 the drivers
/// that carry the count print more than one label per page, the others exactly one.
#[tokio::test(start_paused = true)]
async fn in_command_copies_multiply_the_count() {
    let native = [
        "zpl",
        "epl",
        "cpcl",
        "tspl-native",
        "brother-ql",
        "brother-pt",
        "niimbot-v1",
        "niimbot-v2",
    ];
    for subject in subjects() {
        let (mut enc, bytes) = subject.encode(7, 1);
        let count = enc.physical_labels();
        let printed = subject.printed(&mut enc, &bytes).await;
        if native.contains(&subject.name) {
            assert_eq!(printed, 7, "{}", subject.name);
            assert_eq!(count, PhysicalLabels::Known(7), "{}", subject.name);
        } else {
            // ESC/POS, Dymo and TSPL without native copies leave the repeat to the host.
            assert_eq!(printed, 1, "{}", subject.name);
            assert_eq!(count, PhysicalLabels::Known(1), "{}", subject.name);
        }
    }
}

/// Copy counts at and past each driver's own limit: the encoder either refuses the job or
/// reports a count of at least the copies it was given. Nothing is printed here.
#[test]
fn boundary_copy_counts_never_under_report() {
    for subject in subjects() {
        for copies in [
            99_999u32,
            100_000,
            65_535,
            65_536,
            1_000,
            1_001,
            u32::MAX - 1,
            u32::MAX,
        ] {
            let Ok(mut enc) = subject.encoder(copies) else {
                continue;
            };
            let mut out = Vec::new();
            if enc.begin_job(&mut out).is_err() {
                continue;
            }
            let options = subject.options();
            let page = subject.page(&options, 0, true);
            let _ = enc.begin_page(&page, &mut out);
            if let PhysicalLabels::Known(n) = enc.physical_labels() {
                let per_page = match subject.name {
                    "escpos" | "dymo" | "tspl-host" => 1,
                    _ => u64::from(copies),
                };
                assert!(
                    n >= per_page,
                    "{}: copies {copies} reported {n}",
                    subject.name
                );
            }
        }
    }
}

/// Raw bytes may carry any copy command, so every encoder with a raw path reports `Unknown`
/// after one, whether it is passed inside a page or before the first page.
#[test]
fn raw_passthrough_makes_every_raw_encoder_unknown() {
    let mut accepted_by: Vec<&'static str> = Vec::new();
    for subject in subjects() {
        for in_page in [false, true] {
            let options = subject.options();
            let mut enc = subject.encoder(1).unwrap();
            let mut out = Vec::new();
            enc.begin_job(&mut out).unwrap();
            if in_page {
                let page = subject.page(&options, 0, true);
                enc.begin_page(&page, &mut out).unwrap();
            }
            // A payload the encoder may refuse still must not leave a number behind.
            let payload: &[u8] = match subject.name {
                "zpl" => b"^FO0,0^FDx^FS",
                "epl" => b"A0,0,0,1,1,1,N,\"x\"\n",
                "cpcl" => b"TEXT 0 0 0 0 x\r\n",
                "tspl-native" | "tspl-host" => b"TEXT 0,0,\"0\",0,1,1,\"x\"\r\n",
                "escpos" => b"x",
                // `ESC @` is on the Dymo allow-list outside a page; inside a page the
                // body is refused, which must leave the count unknown all the same.
                "dymo" => &[0x1B, 0x40],
                _ => continue,
            };
            let accepted = enc.raw(payload, &mut out).is_ok();
            assert_eq!(
                enc.physical_labels(),
                PhysicalLabels::Unknown,
                "{} (in page: {in_page})",
                subject.name
            );
            if accepted {
                accepted_by.push(subject.name);
            }
        }
    }
    // Every raw-capable language accepted a payload at least once.
    for name in ["zpl", "epl", "cpcl", "tspl-native", "escpos", "dymo"] {
        assert!(
            accepted_by.contains(&name),
            "{name} accepted no raw payload (accepted: {accepted_by:?})"
        );
    }
}

/// Zero copies: ZPL writes `^PQ1`, the same one label it counts (it used to write `^PQ0`).
#[test]
fn zpl_zero_copies_emit_one_and_count_one() {
    let subject = subjects().into_iter().find(|s| s.name == "zpl").unwrap();
    let (enc, bytes) = subject.encode(0, 1);
    assert_eq!(enc.physical_labels(), PhysicalLabels::Known(1));
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("^PQ1,0,1,Y^XZ"), "no ^PQ1 in the page");
    assert!(!text.contains("^PQ0"), "^PQ0 is written");
}
