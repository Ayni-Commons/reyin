//! Golden-file tests: fixed media configurations encode to byte-identical
//! jobs. Regenerate with `REYIN_BLESS=1 cargo test -p reyin-driver-brother-ql
//! --test golden` and review the diff.

#![allow(clippy::unwrap_used)]

use std::path::Path;

use reyin_driver_brother_ql::BrotherQlDriver;
use reyin_model::capabilities::Features;
use reyin_model::driver::Driver;
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{LabelMode, MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::units::{Dots, Dpi, Um};

/// Deterministic pseudo-random raster (splitmix64); every 17th row is blank
/// so the `Z` shortcut is exercised.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u8 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 56) as u8
    }
}

fn synthetic(width: u32, height: u32) -> Vec<u8> {
    let stride = (width as usize).div_ceil(8);
    let mut rng = Rng(0x51E1_5EED);
    let mut data = vec![0u8; stride * height as usize];
    for y in 0..height {
        if y % 17 == 16 {
            continue; // blank row
        }
        for b in &mut data[y as usize * stride..(y as usize + 1) * stride] {
            *b = rng.next();
        }
    }
    data
}

struct Case {
    name: &'static str,
    head_bytes: usize,
    head_dots: u32,
    width_mm: i32,
    length_mm: Option<i32>,
    tracking: MediaTracking,
    label_mode: LabelMode,
    cut_every: Option<u32>,
    copies: u32,
    page_width: u32,
    page_height: u32,
    compression: bool,
}

const CASES: [Case; 8] = [
    Case {
        name: "die_cut_29mm",
        head_bytes: 90,
        head_dots: 720,
        width_mm: 29,
        length_mm: Some(90),
        tracking: MediaTracking::Gap,
        label_mode: LabelMode::TearOff,
        cut_every: None,
        copies: 2,
        page_width: 306,
        page_height: 128,
        compression: true,
    },
    Case {
        name: "die_cut_29mm",
        head_bytes: 90,
        head_dots: 720,
        width_mm: 29,
        length_mm: Some(90),
        tracking: MediaTracking::Gap,
        label_mode: LabelMode::TearOff,
        cut_every: None,
        copies: 2,
        page_width: 306,
        page_height: 128,
        compression: false,
    },
    Case {
        name: "continuous_62mm",
        head_bytes: 90,
        head_dots: 720,
        width_mm: 62,
        length_mm: None,
        tracking: MediaTracking::Continuous,
        label_mode: LabelMode::Cutter,
        cut_every: Some(2),
        copies: 1,
        page_width: 696,
        page_height: 300,
        compression: true,
    },
    Case {
        name: "continuous_62mm",
        head_bytes: 90,
        head_dots: 720,
        width_mm: 62,
        length_mm: None,
        tracking: MediaTracking::Continuous,
        label_mode: LabelMode::Cutter,
        cut_every: Some(2),
        copies: 1,
        page_width: 696,
        page_height: 300,
        compression: false,
    },
    Case {
        name: "die_cut_62x100mm",
        head_bytes: 90,
        head_dots: 720,
        width_mm: 62,
        length_mm: Some(100),
        tracking: MediaTracking::Gap,
        label_mode: LabelMode::TearOff,
        cut_every: None,
        copies: 1,
        page_width: 696,
        page_height: 512,
        compression: true,
    },
    Case {
        name: "die_cut_62x100mm",
        head_bytes: 90,
        head_dots: 720,
        width_mm: 62,
        length_mm: Some(100),
        tracking: MediaTracking::Gap,
        label_mode: LabelMode::TearOff,
        cut_every: None,
        copies: 1,
        page_width: 696,
        page_height: 512,
        compression: false,
    },
    Case {
        name: "wide_102mm_ql1100",
        head_bytes: 162,
        head_dots: 1296,
        width_mm: 102,
        length_mm: Some(150),
        tracking: MediaTracking::Gap,
        label_mode: LabelMode::TearOff,
        cut_every: None,
        copies: 1,
        page_width: 1169,
        page_height: 384,
        compression: true,
    },
    Case {
        name: "wide_102mm_ql1100",
        head_bytes: 162,
        head_dots: 1296,
        width_mm: 102,
        length_mm: Some(150),
        tracking: MediaTracking::Gap,
        label_mode: LabelMode::TearOff,
        cut_every: None,
        copies: 1,
        page_width: 1169,
        page_height: 384,
        compression: false,
    },
];

fn encode(case: &Case) -> Vec<u8> {
    let mut profile = test_profile();
    profile.driver = "brother-ql".into();
    profile.driver_options = serde_json::json!({
        "head_bytes": case.head_bytes,
        "supports_compression": case.compression,
    });
    profile.media.resolutions = vec![Dpi::square(300)];
    profile.media.max_width_dots = case.head_dots;
    profile.features |= Features::CONTINUOUS | Features::CUTTER;
    profile.label_modes = vec![LabelMode::TearOff, LabelMode::Cutter];
    let caps = BrotherQlDriver.capabilities(&profile);
    let options: ResolvedOptions = PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(case.width_mm),
            length: case.length_mm.map(Um::from_mm),
        }),
        media_tracking: Some(case.tracking),
        label_mode: Some(case.label_mode),
        cut_every: case.cut_every,
        ..Default::default()
    }
    .resolve(&caps)
    .expect("options resolve");
    let setup = JobSetup {
        job: JobId::new(),
        options: options.clone(),
        copies: case.copies,
        pages: Some(1),
        title: "golden".into(),
    };
    let mut encoder = BrotherQlDriver.new_job(&profile, &setup).unwrap();
    let page = PageSetup {
        index: 0,
        width: Dots(case.page_width),
        length: Dots(case.page_height),
        dpi: options.resolution,
        options,
        last: true,
    };
    let data = synthetic(case.page_width, case.page_height);
    let stride = (case.page_width as usize).div_ceil(8);
    let band = RasterBand {
        y: 0,
        rows: case.page_height,
        width: case.page_width,
        stride,
        data: &data,
    };
    let mut out = Vec::new();
    encoder.begin_job(&mut out).unwrap();
    encoder.begin_page(&page, &mut out).unwrap();
    encoder.band(&band, &mut out).unwrap();
    encoder.end_page(&page, &mut out).unwrap();
    encoder.end_job(&mut out).unwrap();
    out
}

fn to_hex(data: &[u8]) -> String {
    let mut hex = String::with_capacity(data.len() * 2 + data.len() / 32);
    for (i, b) in data.iter().enumerate() {
        if i % 32 == 0 && i > 0 {
            hex.push('\n');
        }
        hex.push_str(&format!("{b:02x}"));
    }
    hex.push('\n');
    hex
}

#[path = "../../../tests/corpus/framing.rs"]
mod framing;

fn golden_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.hex"))
}

#[test]
fn golden_encodings_are_stable() {
    for case in &CASES {
        let suffix = if case.compression { "" } else { "_nocompress" };
        let name = format!("{}{suffix}", case.name);
        let out = encode(case);
        // The strict reader accepts every golden job: all operands recomputed, every row a
        // `Z` or PackBits/plain line of exactly one head, and every blank line written as `Z`.
        // Only the sizes are compared here: the lines the pages hold in total and the length of
        // the decoded bytes. The content of the head lines is not compared with the raster in
        // this test; the golden file below fixes the exact bytes of the job.
        let parsed = framing::brother(&out, framing::RowForm::Ql, Some(case.head_bytes))
            .unwrap_or_else(|error| panic!("golden {name}: {error}"));
        assert_eq!(
            parsed.blocks.iter().map(|block| block.rows).sum::<usize>(),
            case.page_height as usize * case.copies as usize,
            "golden {name}: lines over all pages"
        );
        assert_eq!(
            parsed.pixels.len(),
            case.head_bytes * case.page_height as usize * case.copies as usize,
            "golden {name}: length of the decoded head lines"
        );
        let path = golden_path(&name);
        if std::env::var_os("REYIN_BLESS").is_some() {
            std::fs::write(&path, to_hex(&out)).unwrap();
            continue;
        }
        let expected = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("missing golden {name}: {e}; run REYIN_BLESS=1"));
        let expected: String = expected.chars().filter(|c| !c.is_whitespace()).collect();
        let actual: String = to_hex(&out)
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert_eq!(actual, expected, "golden {name} mismatch");
    }
}
