//! Golden 1-bit output for the PDF fixtures at 203 and 300 dpi.
//!
//! Regenerate with `REYIN_BLESS=1 cargo test -p reyin-pdf --test golden` and
//! review the diff. Goldens are per backend: PDFium baselines are checked
//! against the pinned build (`build/pdfium.lock`) and hayro baselines against
//! the pinned hayro version. Rendering is deterministic for a fixed binary but
//! never across versions, target binaries or font environments, so baselines
//! are keyed by OS/architecture (and backend). A target without hayro baselines
//! skips (bless it with `REYIN_BLESS=1`); PDFium baselines still fail closed.

#![allow(clippy::unwrap_used)]

mod common;

use bytes::Bytes;
use reyin_formats::dither::{Dither, ditherer};
use reyin_model::raster::GrayBand;
#[cfg(feature = "hayro")]
use reyin_pdf::hayro::HayroBackend;
#[cfg(feature = "pdfium")]
use reyin_pdf::pdfium::{PINNED_VERSION, PdfiumBackend};
use reyin_pdf::{CropMode, PdfBackend, PdfOptions, source};

struct Case {
    name: &'static str,
    fixture: &'static str,
    width_in: f64,
    length_in: f64,
    dpi: u16,
    crop: CropMode,
}

const CASES: &[Case] = &[
    Case {
        name: "vector_2x1in_203",
        fixture: "vector_2x1in.pdf",
        width_in: 2.0,
        length_in: 1.0,
        dpi: 203,
        crop: CropMode::None,
    },
    Case {
        name: "vector_2x1in_300",
        fixture: "vector_2x1in.pdf",
        width_in: 2.0,
        length_in: 1.0,
        dpi: 300,
        crop: CropMode::None,
    },
    Case {
        name: "raster_4x6_203",
        fixture: "raster_2pages_4x6in.pdf",
        width_in: 4.0,
        length_in: 6.0,
        dpi: 203,
        crop: CropMode::None,
    },
    Case {
        name: "raster_4x6_300",
        fixture: "raster_2pages_4x6in.pdf",
        width_in: 4.0,
        length_in: 6.0,
        dpi: 300,
        crop: CropMode::None,
    },
    Case {
        name: "carrier_4x6_on_letter_203",
        fixture: "carrier_label_4x6_on_letter.pdf",
        width_in: 4.0,
        length_in: 6.0,
        dpi: 203,
        crop: CropMode::AutoLabel,
    },
    Case {
        name: "carrier_4x6_on_letter_300",
        fixture: "carrier_label_4x6_on_letter.pdf",
        width_in: 4.0,
        length_in: 6.0,
        dpi: 300,
        crop: CropMode::AutoLabel,
    },
];

/// Baseline directory for a backend. `prefix` is empty for PDFium (the
/// existing `{os}-{arch}` layout is unchanged) and e.g. `hayro-0.9.0` for hayro.
fn golden_dir(prefix: &str) -> std::path::PathBuf {
    let leaf = if prefix.is_empty() {
        format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
    } else {
        format!(
            "{prefix}-{}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    };
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(leaf)
}

fn load_fixture(path: &str) -> Vec<u8> {
    let crate_local = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(path);
    let full = if crate_local.exists() {
        crate_local
    } else {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/inputs")
            .join(path)
    };
    std::fs::read(&full).unwrap_or_else(|e| panic!("read {}: {e}", full.display()))
}

/// Render the first page to a packed 1-bit raster with ordered dithering.
fn render(backend: &dyn PdfBackend, case: &Case) -> (u32, u32, u64, Vec<u8>) {
    let target = common::page_setup_in(case.width_in, case.length_in, case.dpi);
    let mut src = source(
        backend,
        Bytes::from(load_fixture(case.fixture)),
        &target,
        PdfOptions {
            crop: case.crop,
            ..Default::default()
        },
    )
    .unwrap();
    let page = src.next_page().unwrap().expect("one page");
    let mut dither = ditherer(Dither::Ordered, page.width_px);
    let stride = (page.width_px as usize).div_ceil(8);
    let mut out = vec![0u8; stride * page.height_px as usize];
    let mut buf = Vec::new();
    while let Some(band) = src.next_band(256, &mut buf).unwrap() {
        let data = buf.clone();
        let gray = GrayBand {
            y: band.y,
            rows: band.rows,
            width: band.width,
            stride: band.stride,
            data: &data[..],
        };
        let mut packed = vec![0u8; stride * band.rows as usize];
        let info = dither.band(&gray, &mut packed);
        assert_eq!(info.stride, stride, "{}", case.name);
        let dst = info.y as usize * stride;
        out[dst..dst + packed.len()].copy_from_slice(&packed);
    }
    let black: u64 = out.iter().map(|b| u64::from(b.count_ones())).sum();
    (page.width_px, page.height_px, black, out)
}

fn sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(data))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(serde::Deserialize, serde::Serialize)]
struct IndexEntry {
    name: String,
    width: u32,
    height: u32,
    black_dots: u64,
    sha256: String,
}

fn read_index(dir: &std::path::Path) -> Vec<IndexEntry> {
    let path = dir.join("index.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("index.json: {e}"))
}

/// Render every case with `backend`, compare against (or bless) the baselines
/// in `golden_dir(prefix)`, and fail closed when a baseline is missing.
fn run_goldens(backend: &dyn PdfBackend, version: &str, prefix: &str) {
    let bless = std::env::var_os("REYIN_BLESS").is_some();
    let dir = golden_dir(prefix);
    let index_path = dir.join("index.json");
    let mut index: Vec<IndexEntry> = if bless { Vec::new() } else { read_index(&dir) };

    let leaf = if prefix.is_empty() {
        format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
    } else {
        format!(
            "{prefix}-{}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    };
    let actual_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/pdf-golden-actual")
        .join(leaf);
    std::fs::create_dir_all(&actual_dir).unwrap();
    let mut actual_index = Vec::new();
    let mut failures = Vec::new();
    for case in CASES {
        let (w, h, black, raster) = render(backend, case);
        std::fs::write(actual_dir.join(format!("{}.bin", case.name)), &raster).unwrap();
        let mut pbm = format!("P4\n{w} {h}\n").into_bytes();
        pbm.extend_from_slice(&raster);
        std::fs::write(actual_dir.join(format!("{}.pbm", case.name)), pbm).unwrap();
        actual_index.push(IndexEntry {
            name: case.name.into(),
            width: w,
            height: h,
            black_dots: black,
            sha256: sha256(&raster),
        });
        if bless {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{}.bin", case.name)), &raster).unwrap();
            index.push(IndexEntry {
                name: case.name.to_string(),
                width: w,
                height: h,
                black_dots: black,
                sha256: sha256(&raster),
            });
            continue;
        }
        let entry = index.iter().find(|e| e.name == case.name);
        if entry.is_none_or(|entry| {
            entry.width != w
                || entry.height != h
                || entry.black_dots != black
                || entry.sha256 != sha256(&raster)
        }) {
            failures.push(case.name);
        }
    }
    std::fs::write(
        actual_dir.join("index.json"),
        serde_json::to_string_pretty(&actual_index).unwrap(),
    )
    .unwrap();
    assert!(
        failures.is_empty(),
        "{version}: golden mismatches {failures:?}; actual rasters: {}",
        actual_dir.display()
    );
    if bless {
        std::fs::create_dir_all(&dir).unwrap();
        let json = serde_json::to_string_pretty(&index).unwrap();
        std::fs::write(&index_path, json).unwrap();
        eprintln!("blessed {} goldens", index.len());
    }
}

#[cfg(feature = "pdfium")]
#[test]
fn pdfium_goldens_match() {
    if PINNED_VERSION.is_empty() {
        eprintln!("SKIP: no pinned PDFium binary at build time");
        return;
    }
    let backend = PdfiumBackend::new();
    if !backend.is_available() {
        eprintln!("SKIP: no PDFium library available");
        return;
    }
    run_goldens(&backend, PINNED_VERSION, "");
}

#[cfg(feature = "hayro")]
#[test]
fn hayro_goldens_match() {
    // Baselines are blessed per OS/architecture. A target without them skips
    // (rather than failing closed): the PDFium path skips when the library is
    // absent, and hayro's grey conversion does not depend on the PDFium build.
    // `REYIN_BLESS=1` still writes the baselines for a new target.
    let blessed = std::env::var_os("REYIN_BLESS").is_some();
    if !blessed && !golden_dir("hayro-0.9.0").join("index.json").exists() {
        eprintln!("SKIP: no hayro baselines for this target");
        return;
    }
    run_goldens(&HayroBackend, "hayro-0.9.0", "hayro-0.9.0");
}
