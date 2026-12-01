//! Shared encoder rigs for the driver gate fuzz targets (`fuzz_<driver>_value` and
//! `fuzz_<driver>_raster_only`, spec DRV-6 and DRV-8). Each rig runs a whole job through the
//! real encoder of one driver; the checks are those of `tests/corpus/gate.rs`, shared with
//! the driver tests. Emulator runs carry no firmware coverage.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::sync::OnceLock;

use reyin_model::capabilities::Features;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::Driver;
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::units::{Dots, Dpi, Um};

#[path = "../tests/corpus/gate.rs"]
pub mod gate;

pub struct Setup {
    pub driver: Box<dyn Driver>,
    pub profile: DeviceProfile,
    pub opts: ResolvedOptions,
    pub width: u32,
    pub rows: u32,
    pub stride: usize,
    /// Interactive (request and reply) protocol: drive it against the emulator.
    pub niimbot: bool,
}

fn resolve(
    driver: &dyn Driver,
    profile: &DeviceProfile,
    width_mm: i32,
    length_mm: Option<i32>,
    tracking: MediaTracking,
) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(width_mm),
            length: length_mm.map(Um::from_mm),
        }),
        media_tracking: Some(tracking),
        ..Default::default()
    }
    .resolve(&driver.capabilities(profile))
    .expect("options resolve")
}

fn text_language(id: &str, options: serde_json::Value, features: Features) -> Setup {
    let driver: Box<dyn Driver> = match id {
        "zpl" => Box::new(reyin_driver_zpl::ZplDriver),
        "epl" => Box::new(reyin_driver_epl::EplDriver),
        "cpcl" => Box::new(reyin_driver_cpcl::CpclDriver),
        "tspl" => Box::new(reyin_driver_tspl::TsplDriver),
        "escpos" => Box::new(reyin_driver_escpos::EscPosDriver),
        _ => unreachable!(),
    };
    let mut profile = test_profile();
    profile.driver = id.into();
    profile.driver_options = options;
    profile.features |= features;
    let opts = resolve(&*driver, &profile, 100, Some(150), MediaTracking::Gap);
    Setup {
        driver,
        profile,
        opts,
        width: 384,
        rows: 16,
        stride: 48,
        niimbot: false,
    }
}

pub fn setup(id: &str) -> Setup {
    match id {
        "zpl" => text_language(
            id,
            serde_json::json!({"compression": "z64"}),
            Features::CONTINUOUS,
        ),
        "epl" | "tspl" => text_language(id, serde_json::json!({}), Features::CONTINUOUS),
        "cpcl" => text_language(
            id,
            serde_json::json!({}),
            Features::CONTINUOUS | Features::MARK_SENSOR,
        ),
        "escpos" => text_language(id, serde_json::json!({}), Features::empty()),
        "dymo" => {
            let driver = reyin_driver_dymo::DymoDriver;
            let mut profile = test_profile();
            profile.driver = "dymo".into();
            profile.driver_options = serde_json::json!({"generation": "lw4"});
            profile.media.resolutions = vec![Dpi::square(300), Dpi { x: 300, y: 600 }];
            profile.media.max_width_dots = 672;
            profile.features |= Features::CONTINUOUS;
            let opts = resolve(&driver, &profile, 28, Some(89), MediaTracking::Gap);
            Setup {
                driver: Box::new(driver),
                profile,
                opts,
                width: 320,
                rows: 16,
                stride: 40,
                niimbot: false,
            }
        }
        "brother-ql" => {
            let driver = reyin_driver_brother_ql::BrotherQlDriver;
            let mut profile = test_profile();
            profile.driver = "brother-ql".into();
            profile.driver_options = serde_json::json!({"supports_compression": true});
            profile.media.resolutions = vec![Dpi::square(300)];
            profile.media.max_width_dots = 720;
            profile.features |= Features::CONTINUOUS | Features::CUTTER;
            let opts = resolve(&driver, &profile, 62, None, MediaTracking::Continuous);
            Setup {
                driver: Box::new(driver),
                profile,
                opts,
                width: 384,
                rows: 16,
                stride: 48,
                niimbot: false,
            }
        }
        "brother-pt" => {
            let driver = reyin_driver_brother_pt::BrotherPtDriver;
            let mut profile = test_profile();
            profile.driver = "brother-pt".into();
            profile.driver_options = serde_json::json!({
                "head_bytes": 16,
                "invalidate_bytes": 200,
                "supports_compression": true
            });
            profile.media.resolutions = vec![Dpi::square(180)];
            profile.media.max_width_dots = 128;
            profile.features |= Features::CONTINUOUS;
            let opts = resolve(&driver, &profile, 12, None, MediaTracking::Continuous);
            Setup {
                driver: Box::new(driver),
                profile,
                opts,
                // 12 mm tape: 70 printable dots, 9 bytes per row.
                width: 70,
                rows: 16,
                stride: 9,
                niimbot: false,
            }
        }
        "niimbot" => {
            let driver = reyin_driver_niimbot::NiimbotDriver;
            let mut profile = test_profile();
            profile.driver = "niimbot".into();
            profile.driver_options = serde_json::json!({
                "protocol_generation": "v2",
                "max_width_dots": 384,
                "density_max": 5,
            });
            let opts = resolve(&driver, &profile, 48, Some(150), MediaTracking::Gap);
            Setup {
                driver: Box::new(driver),
                profile,
                opts,
                width: 384,
                rows: 16,
                stride: 48,
                niimbot: true,
            }
        }
        _ => unreachable!("unknown driver {id}"),
    }
}

impl Setup {
    /// Run a whole job through the real encoder and return every byte the driver sends.
    pub fn encode(&self, title: &str, data: &[u8]) -> Vec<u8> {
        let setup = JobSetup {
            job: JobId::new(),
            options: self.opts.clone(),
            copies: 1,
            pages: Some(1),
            title: title.into(),
        };
        let mut enc = self.driver.new_job(&self.profile, &setup).unwrap();
        let page = PageSetup {
            index: 0,
            width: Dots(self.width),
            length: Dots(self.rows),
            dpi: self.opts.resolution,
            options: self.opts.clone(),
            last: true,
        };
        let band = RasterBand {
            y: 0,
            rows: self.rows,
            width: self.width,
            stride: self.stride,
            data,
        };
        let mut out = Vec::new();
        enc.begin_job(&mut out).unwrap();
        enc.begin_page(&page, &mut out).unwrap();
        enc.band(&band, &mut out).unwrap();
        enc.end_page(&page, &mut out).unwrap();
        enc.end_job(&mut out).unwrap();
        if self.niimbot {
            // The interactive walk: collect every step's bytes against the emulator.
            let mut emulator = reyin_sim::niimbot::NiimbotEmulator::default();
            let interactive = enc.interactive().expect("niimbot is interactive");
            let mut sent = Vec::new();
            let mut reply: Option<Vec<u8>> = None;
            let mut pages: u16 = 0;
            while let Some(step) = interactive.next_step(reply.as_deref()).unwrap() {
                sent.extend_from_slice(&step.send);
                reply = None;
                for chunk in step.send.chunks(3) {
                    for action in emulator.feed(chunk) {
                        match action {
                            reyin_sim::niimbot::NiimbotAction::Format(format) => {
                                pages = pages.saturating_add(format.copies as u16);
                            }
                            reyin_sim::niimbot::NiimbotAction::Reply(bytes) => reply = Some(bytes),
                            reyin_sim::niimbot::NiimbotAction::Pages => {
                                reply = reyin_sim::niimbot::frame(0xA3, &pages.to_be_bytes()).ok();
                            }
                            _ => {}
                        }
                    }
                }
            }
            return sent;
        }
        out
    }

    pub fn rig<'a>(
        &'a self,
        name: &'a str,
        encode: &'a dyn Fn(&str, &[u8]) -> Vec<u8>,
    ) -> gate::Rig<'a> {
        gate::Rig {
            name,
            stride: self.stride,
            rows: self.rows,
            budget: self.stride * self.rows as usize * 2 + self.rows as usize * 16 + 256,
            encode,
        }
    }
}

/// The skeleton of one driver, measured once per process from benign rasters.
pub fn skeleton(id: &'static str, s: &Setup) -> &'static gate::Skeleton {
    static CELLS: OnceLock<std::sync::Mutex<Vec<(&'static str, &'static gate::Skeleton)>>> =
        OnceLock::new();
    let cells = CELLS.get_or_init(Default::default);
    let mut guard = cells.lock().unwrap();
    if let Some((_, sk)) = guard.iter().find(|(n, _)| *n == id) {
        return sk;
    }
    let encode = |t: &str, d: &[u8]| s.encode(t, d);
    let sk: &'static gate::Skeleton = Box::leak(Box::new(s.rig(id, &encode).skeleton()));
    guard.push((id, sk));
    sk
}

/// `fuzz_<driver>_value`: any text as value and as job title leaves the skeleton intact.
pub fn fuzz_value(id: &'static str, data: &[u8]) {
    let s = setup_cached(id);
    let sk = skeleton(id, &s);
    let encode = |t: &str, d: &[u8]| s.encode(t, d);
    let value = String::from_utf8_lossy(data).into_owned();
    s.rig(id, &encode).check_value(sk, "fuzz", &value);
}

/// `fuzz_<driver>_raster_only`: any raster changes only the graphic block.
pub fn fuzz_raster_only(id: &'static str, data: &[u8]) {
    let s = setup_cached(id);
    let sk = skeleton(id, &s);
    let encode = |t: &str, d: &[u8]| s.encode(t, d);
    let mut raster = vec![0u8; s.stride * s.rows as usize];
    let n = data.len().min(raster.len());
    raster[..n].copy_from_slice(&data[..n]);
    s.rig(id, &encode).check_raster(sk, "fuzz", &raster);
}

fn setup_cached(id: &'static str) -> std::rc::Rc<Setup> {
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<(&'static str, std::rc::Rc<Setup>)>> = Default::default();
    }
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some((_, s)) = c.iter().find(|(n, _)| *n == id) {
            return s.clone();
        }
        let s = std::rc::Rc::new(setup(id));
        c.push((id, s.clone()));
        s
    })
}
