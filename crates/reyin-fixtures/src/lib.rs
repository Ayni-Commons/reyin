//! Test fixtures for Reyin crates. Use as a `dev-dependency`:
//!
//! ```
//! let r = reyin_fixtures::raster("checkerboard_384x128");
//! assert_eq!((r.width, r.height), (384, 128));
//! assert_eq!(r.data.len(), r.stride * r.height as usize);
//! let png = reyin_fixtures::input("gradient_400x300.png");
//! assert!(png.starts_with(b"\x89PNG"));
//! ```
//!
//! Files live in `tests/fixtures/` and are produced by `scripts/gen-fixtures.py`
//! (see `tests/fixtures/README.md`). Loading panics with a clear message if a fixture
//! is missing or its contents do not match the recorded SHA-256, because a test with a
//! wrong fixture would test nothing.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// A packed 1-bit raster fixture: MSB-first, 1 = black, `stride` bytes per row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raster {
    /// Fixture name.
    pub name: String,
    /// Width in dots.
    pub width: u32,
    /// Height in rows.
    pub height: u32,
    /// Bytes per row (`ceil(width / 8)`).
    pub stride: usize,
    /// `stride * height` bytes.
    pub data: Vec<u8>,
    /// Number of black dots (for quick sanity checks).
    pub black_dots: u64,
}

#[derive(Deserialize)]
struct RasterEntry {
    name: String,
    width: u32,
    height: u32,
    stride: usize,
    black_dots: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct InputManifest {
    files: Vec<InputEntry>,
}

#[derive(Deserialize)]
struct InputEntry {
    path: String,
    sha256: String,
}

/// The `tests/fixtures` directory.
pub fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn read(rel: &str) -> Vec<u8> {
    let p = dir().join(rel);
    std::fs::read(&p).unwrap_or_else(|e| panic!("fixture {} not readable: {e}", p.display()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn check(rel: &str, data: &[u8], want: &str) {
    let got = hex(&Sha256::digest(data));
    assert_eq!(
        got, want,
        "fixture {rel} does not match its recorded SHA-256; regenerate with scripts/gen-fixtures.py"
    );
}

fn raster_index() -> Vec<RasterEntry> {
    serde_json::from_slice(&read("rasters/index.json"))
        .unwrap_or_else(|e| panic!("rasters/index.json: {e}"))
}

/// Names of every raster fixture.
pub fn raster_names() -> Vec<String> {
    raster_index().into_iter().map(|e| e.name).collect()
}

/// Load a raster fixture by name (without extension), verified against its SHA-256.
pub fn raster(name: &str) -> Raster {
    let entry = raster_index()
        .into_iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| {
            panic!(
                "no raster fixture named {name}; known: {:?}",
                raster_names()
            )
        });
    let rel = format!("rasters/{name}.bin");
    let data = read(&rel);
    check(&rel, &data, &entry.sha256);
    assert_eq!(
        data.len(),
        entry.stride * entry.height as usize,
        "fixture {rel} has the wrong size"
    );
    Raster {
        name: entry.name,
        width: entry.width,
        height: entry.height,
        stride: entry.stride,
        data,
        black_dots: entry.black_dots,
    }
}

/// Every raster fixture.
pub fn rasters() -> Vec<Raster> {
    raster_names().iter().map(|n| raster(n)).collect()
}

/// Load an input sample (`gradient_400x300.png`, `hostile/truncated.png`, …), verified
/// against the manifest.
pub fn input(path: &str) -> Vec<u8> {
    let manifest: InputManifest = serde_json::from_slice(&read("inputs/manifest.json"))
        .unwrap_or_else(|e| panic!("inputs/manifest.json: {e}"));
    let rel = format!("inputs/{path}");
    let entry = manifest
        .files
        .iter()
        .find(|f| f.path == rel)
        .unwrap_or_else(|| panic!("no input fixture {rel} in the manifest"));
    let data = read(&rel);
    check(&rel, &data, &entry.sha256);
    data
}

/// Paths (relative to `inputs/`) of the malformed samples every parser must reject safely.
pub fn hostile_inputs() -> Vec<String> {
    let manifest: InputManifest = serde_json::from_slice(&read("inputs/manifest.json"))
        .unwrap_or_else(|e| panic!("inputs/manifest.json: {e}"));
    manifest
        .files
        .into_iter()
        .filter_map(|f| {
            f.path
                .strip_prefix("inputs/hostile/")
                .map(|p| format!("hostile/{p}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_raster_loads_and_matches_its_index() {
        let all = rasters();
        assert_eq!(all.len(), 12);
        for r in &all {
            assert_eq!(r.stride, (r.width as usize).div_ceil(8), "{}", r.name);
            let black: u64 = r.data.iter().map(|b| u64::from(b.count_ones())).sum();
            assert_eq!(black, r.black_dots, "{}", r.name);
        }
    }

    #[test]
    fn known_shapes() {
        let empty = raster("empty_384x64");
        assert!(empty.data.iter().all(|&b| b == 0));
        let black = raster("full_black_384x64");
        assert!(black.data.iter().all(|&b| b == 0xFF));
        let check = raster("checkerboard_384x128");
        // Top-left square is black: first byte of row 0 is all ones, second all zeros.
        assert_eq!((check.data[0], check.data[1]), (0xFF, 0x00));
        // Odd width: padding bits beyond width 203 in the last byte of each row are zero.
        let odd = raster("odd_203x37");
        for row in odd.data.chunks(odd.stride) {
            let last = row[odd.stride - 1];
            assert_eq!(last & 0b0001_1111, 0, "padding bits must be white");
        }
    }

    #[test]
    fn inputs_load_and_have_the_right_magic() {
        assert!(input("gradient_400x300.png").starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(input("gradient_400x300.jpg").starts_with(&[0xFF, 0xD8]));
        assert!(input("vector_2x1in.pdf").starts_with(b"%PDF-"));
        assert!(input("black1_203dpi_2x1in.pwg").starts_with(b"RaS2"));
        assert!(input("sgray8_300dpi_2x1in.urf").starts_with(b"UNIRAST\0"));
        for png in [
            "palette_400x300.png",
            "grey_alpha_400x300.png",
            "grey16_400x300.png",
            "interlaced_400x300.png",
        ] {
            assert!(input(png).starts_with(b"\x89PNG"), "{png}");
        }
        for jpg in ["progressive_400x300.jpg", "cmyk_400x300.jpg"] {
            assert!(input(jpg).starts_with(&[0xFF, 0xD8]), "{jpg}");
        }
        assert_eq!(hostile_inputs().len(), 6);
        for h in hostile_inputs() {
            let _ = input(&h);
        }
    }

    #[test]
    #[should_panic(expected = "no raster fixture named")]
    fn unknown_fixture_panics_clearly() {
        let _ = raster("does_not_exist");
    }
}
