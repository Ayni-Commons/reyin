//! Regression tests for the build-time PDFium pin.
//!
//! Independent review found that `build.rs` trusted a cached library
//! without verifying it against `pdfium.lock`; a corrupted or swapped cache
//! entry would be `dlopen`ed. `build.rs` now checks the cached file's SHA-256
//! against the lock's `lib_sha256` before emitting `REYIN_PDFIUM_BUNDLED_PATH`;
//! these tests pin that contract from the outside.

use sha2::{Digest, Sha256};

#[derive(serde::Deserialize)]
struct Lock {
    target: std::collections::BTreeMap<String, Target>,
}

#[derive(serde::Deserialize)]
struct Target {
    lib_sha256: String,
}

fn lock() -> Lock {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/build/pdfium.lock"))
        .expect("read build/pdfium.lock");
    toml::from_str(&text).expect("parse build/pdfium.lock")
}

/// Mirror of `host_key()` in `build.rs`, for the machine running the tests.
fn host_key() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("mac-arm64"),
        ("macos", "x86_64") => Some("mac-x64"),
        ("linux", "x86_64") => Some("linux-x64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        ("windows", "x86_64") => Some("win-x64"),
        ("android", "aarch64") => Some("android-arm64"),
        _ => None,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn lock_pins_extracted_library_hashes() {
    // Every target entry must carry a well-formed lib_sha256; build.rs
    // rejects cache entries that do not match it.
    let lock = lock();
    assert!(!lock.target.is_empty());
    for (name, target) in &lock.target {
        assert_eq!(
            target.lib_sha256.len(),
            64,
            "target {name}: lib_sha256 must be a SHA-256 hex digest"
        );
        assert!(
            target.lib_sha256.chars().all(|c| c.is_ascii_hexdigit()),
            "target {name}: lib_sha256 must be lowercase hex"
        );
        assert!(
            target.lib_sha256.chars().all(|c| !c.is_ascii_uppercase()),
            "target {name}: lib_sha256 must be lowercase hex"
        );
    }
}

#[test]
fn bundled_library_matches_lock() {
    // If build.rs emitted a bundled library (cache hit or fresh fetch), its
    // hash must equal the lock. Under the old cache-hit behavior a tampered
    // cache file was emitted as-is and this assertion fails.
    let Some(key) = host_key() else {
        eprintln!("no pdfium.lock key for this host; skipping");
        return;
    };
    let Ok(path) = std::env::var("REYIN_PDFIUM_BUNDLED_PATH") else {
        eprintln!("no bundled PDFium (fetch skipped); skipping");
        return;
    };
    let lock = lock();
    let want = &lock
        .target
        .get(key)
        .unwrap_or_else(|| panic!("pdfium.lock has no [target.{key}]"))
        .lib_sha256;
    let data = std::fs::read(&path).expect("read bundled PDFium library");
    let got = hex(&Sha256::digest(&data));
    assert_eq!(
        got, *want,
        "bundled library at {path} fails SHA-256 verification against pdfium.lock \
         (build.rs used an unverified cache entry)"
    );
}
