//! Build-time fetch of the pinned prebuilt PDFium binary (see
//! `build/pdfium.lock`).
//!
//! The download is a convenience for development and CI. Failure never fails
//! the build: a `cargo:warning` is emitted and the crate falls back at runtime
//! to `$REYIN_PDFIUM_PATH` or the system library search path. Set
//! `REYIN_PDFIUM_OFFLINE=1` to skip the network entirely.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

#[derive(serde::Deserialize)]
struct Lock {
    version: String,
    base_url: String,
    target: std::collections::BTreeMap<String, Target>,
}

#[derive(serde::Deserialize)]
struct Target {
    archive: String,
    sha256: String,
    lib_sha256: String,
    #[serde(default)]
    bytes: Option<u64>,
    lib: String,
}

fn main() {
    println!("cargo:rerun-if-env-changed=REYIN_PDFIUM_PATH");
    println!("cargo:rerun-if-env-changed=REYIN_PDFIUM_OFFLINE");
    println!("cargo:rerun-if-changed=build/pdfium.lock");
    // A hayro-only build must not download or embed the C++ library.
    if std::env::var_os("CARGO_FEATURE_PDFIUM").is_none() {
        return;
    }

    if env::var_os("REYIN_PDFIUM_PATH").is_some() {
        println!("cargo:warning=REYIN_PDFIUM_PATH is set; skipping PDFium fetch");
        return;
    }
    if env::var_os("REYIN_PDFIUM_OFFLINE").is_some() {
        println!("cargo:warning=REYIN_PDFIUM_OFFLINE set; skipping PDFium fetch");
        return;
    }

    let lock: Lock = match fs::read_to_string("build/pdfium.lock")
        .map_err(|e| e.to_string())
        .and_then(|text| toml::from_str(&text).map_err(|e| e.to_string()))
    {
        Ok(lock) => lock,
        Err(e) => {
            println!("cargo:warning=pdfium.lock unreadable ({e}); skipping PDFium fetch");
            return;
        }
    };

    let Some(key) = host_key() else {
        println!(
            "cargo:warning=no pinned PDFium archive for target {}; skipping fetch",
            env::var("TARGET").unwrap_or_default()
        );
        return;
    };
    let Some(target) = lock.target.get(key) else {
        println!("cargo:warning=pdfium.lock has no entry for {key}; skipping fetch");
        return;
    };

    let cache_root = match cache_root() {
        Some(p) => p,
        None => {
            println!("cargo:warning=cannot determine a cache directory; skipping PDFium fetch");
            return;
        }
    };
    let dest = cache_root
        .join("pdfium")
        .join(&lock.version)
        .join(key)
        .join(&target.lib);
    if dest.exists() {
        // A cache hit still verifies the extracted library against the lock:
        // the cache directory is user-writable (and `REYIN_PDFIUM_CACHE`
        // points anywhere), and this file is dlopened later — a corrupted or
        // swapped cache entry must never become code execution. Fail closed:
        // a mismatching entry is discarded and refetched, never emitted.
        match verify_cached(&dest, target) {
            Ok(()) => {
                emit(&lock, &dest);
                return;
            }
            Err(e) => {
                println!("cargo:warning={e}");
                let _ = fs::remove_file(&dest);
            }
        }
    }

    if let Err(e) = fetch(&lock, target, &dest) {
        println!("cargo:warning=PDFium fetch failed: {e}; set REYIN_PDFIUM_PATH to a libpdfium");
        println!("cargo:warning=(fetched nothing; PDFium tests will be skipped at runtime)");
    }
}

fn emit(lock: &Lock, lib: &Path) {
    println!(
        "cargo:rustc-env=REYIN_PDFIUM_BUNDLED_PATH={}",
        lib.display()
    );
    println!(
        "cargo:rustc-env=REYIN_PDFIUM_BUNDLED_VERSION={}",
        lock.version
    );
}

/// Map the Cargo target triple to a `[target.*]` key in `pdfium.lock`.
fn host_key() -> Option<&'static str> {
    match env::var("TARGET").as_deref() {
        Ok("aarch64-apple-darwin") => Some("mac-arm64"),
        Ok("x86_64-apple-darwin") => Some("mac-x64"),
        Ok("x86_64-unknown-linux-gnu") => Some("linux-x64"),
        Ok("aarch64-unknown-linux-gnu") => Some("linux-arm64"),
        Ok("x86_64-pc-windows-msvc") => Some("win-x64"),
        Ok("aarch64-linux-android") => Some("android-arm64"),
        _ => None,
    }
}

/// A stable per-user cache so repeat builds do not re-download.
fn cache_root() -> Option<PathBuf> {
    if let Some(p) = env::var_os("REYIN_PDFIUM_CACHE") {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = env::var_os("XDG_CACHE_HOME") {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = env::var_os("HOME") {
        return Some(PathBuf::from(p).join(".cache"));
    }
    if let Some(p) = env::var_os("LOCALAPPDATA") {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = env::var_os("USERPROFILE") {
        return Some(PathBuf::from(p).join("AppData").join("Local"));
    }
    None
}

fn fetch(lock: &Lock, target: &Target, dest: &Path) -> Result<(), String> {
    let url = format!("{}/{}", lock.base_url, target.archive);
    let work = dest
        .parent()
        .expect("dest has a parent")
        .join("download.tmp");
    fs::create_dir_all(&work).map_err(|e| format!("create {}: {e}", work.display()))?;

    let archive = work.join(&target.archive);
    download(&url, &archive)?;

    let got = hex(&Sha256::digest(
        &fs::read(&archive).map_err(|e| e.to_string())?,
    ));
    if got != target.sha256 {
        return Err(format!(
            "checksum mismatch for {url}: got {got}, lock has {}",
            target.sha256
        ));
    }

    // The archives are .tgz (gzip tar). `tar` ships with macOS, every Linux
    // image we build on and Windows 10+ (bsdtar), so no decompression
    // dependencies are needed.
    let status = Command::new("tar")
        .args(["-xzf"])
        .arg(&archive)
        .arg("-C")
        .arg(&work)
        .status()
        .map_err(|e| format!("spawn tar: {e}"))?;
    if !status.success() {
        return Err("tar -xzf failed".into());
    }

    let extracted = work.join(&target.lib);
    if !extracted.exists() {
        return Err(format!(
            "archive {} did not contain {}",
            target.archive, target.lib
        ));
    }
    let lib_hash = sha256_file(&extracted)?;
    if lib_hash != target.lib_sha256 {
        return Err(format!(
            "extracted {} fails SHA-256 verification: got {lib_hash}, lock has {}",
            target.lib, target.lib_sha256
        ));
    }
    if let Some(want) = target.bytes {
        let got = fs::metadata(&archive).map_err(|e| e.to_string())?.len();
        if got != want {
            return Err(format!("archive size changed: got {got}, lock has {want}"));
        }
    }
    fs::create_dir_all(dest.parent().expect("dest has a parent"))
        .map_err(|e| format!("create dest dir: {e}"))?;
    fs::rename(&extracted, dest).map_err(|e| format!("move library into place: {e}"))?;
    fs::remove_dir_all(&work).map_err(|e| format!("clean up: {e}"))?;
    emit(lock, dest);
    Ok(())
}

fn download(url: &str, dest: &Path) -> Result<(), String> {
    let tmp = dest.with_extension("part");
    let result = try_download(url, &tmp);
    match result {
        Ok(()) => fs::rename(&tmp, dest).map_err(|e| format!("rename: {e}")),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn try_download(url: &str, dest: &Path) -> Result<(), String> {
    if command_exists("curl") {
        let status = Command::new("curl")
            .args(["-fsSL", "--retry", "3", "--connect-timeout", "15", "-o"])
            .arg(dest)
            .arg(url)
            .status()
            .map_err(|e| format!("spawn curl: {e}"))?;
        if status.success() {
            return Ok(());
        }
    }
    if command_exists("wget") {
        let status = Command::new("wget")
            .args(["-q", "-O"])
            .arg(dest)
            .arg(url)
            .status()
            .map_err(|e| format!("spawn wget: {e}"))?;
        if status.success() {
            return Ok(());
        }
    }
    Err(format!(
        "could not download {url} (neither curl nor wget worked)"
    ))
}

fn command_exists(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let data = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(hex(&Sha256::digest(&data)))
}

/// Whether a cached library may be used: its SHA-256 must equal the lock's
/// `lib_sha256`. Any read error or mismatch is a rejection (fail closed), so
/// the caller can discard the entry and refetch.
fn verify_cached(dest: &Path, target: &Target) -> Result<(), String> {
    let got = sha256_file(dest)?;
    if got != target.lib_sha256 {
        return Err(format!(
            "cached {} fails SHA-256 verification: got {got}, lock has {}; refetching",
            dest.display(),
            target.lib_sha256
        ));
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
