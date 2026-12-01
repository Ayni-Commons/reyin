//! Source gates of the strict XLSX reader (F1-110, F1-120, F1-141, F1-165, F1-040):
//! one XML module, one archive module, no `unsafe`, no extraction, no
//! `catch_unwind`, no spreadsheet library anywhere in the shipped source.
#![cfg(feature = "xlsx")]
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::{Path, PathBuf};

fn src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn all_sources() -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    rust_files(&src(), &mut files);
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let t = std::fs::read_to_string(&p).unwrap();
            (p, t)
        })
        .collect()
}

/// The code of a file without its unit-test module and without comments.
fn code_only(text: &str) -> String {
    let cut = text.find("#[cfg(test)]").unwrap_or(text.len());
    text[..cut]
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

fn names_in(dir: &str, needle: &str) -> Vec<String> {
    all_sources()
        .into_iter()
        .filter(|(p, _)| p.starts_with(src().join(dir)) || dir.is_empty())
        .filter(|(_, t)| code_only(t).contains(needle))
        .map(|(p, _)| p.strip_prefix(src()).unwrap().display().to_string())
        .collect()
}

#[test]
fn lint_single_xml_module() {
    let users = names_in("", "quick_xml");
    assert_eq!(
        users,
        ["xlsx/xml.rs"],
        "only the XML module may name quick_xml"
    );
}

#[test]
fn lint_single_zip_module() {
    let mut users: Vec<String> = Vec::new();
    for (p, t) in all_sources() {
        let code = code_only(&t);
        if code.contains("zip::") || code.contains("use zip") || code.contains("ZipArchive") {
            users.push(p.strip_prefix(src()).unwrap().display().to_string());
        }
    }
    assert_eq!(
        users,
        ["xlsx/archive.rs"],
        "only the archive module may name zip"
    );
}

#[test]
fn lint_forbid_unsafe() {
    let lib = std::fs::read_to_string(src().join("lib.rs")).unwrap();
    assert!(lib.contains("#![forbid(unsafe_code)]"));
    for (p, t) in all_sources() {
        let code = code_only(&t);
        for kw in [
            "unsafe {",
            "unsafe fn",
            "unsafe impl",
            "unsafe trait",
            "unsafe extern",
        ] {
            assert!(!code.contains(kw), "{} uses {kw}", p.display());
        }
        assert!(!code.contains("allow(unsafe_code)"), "{}", p.display());
    }
}

#[test]
fn lint_no_extract_and_no_unwinding_and_no_oracle() {
    for (p, t) in all_sources() {
        if !p.starts_with(src().join("xlsx")) {
            continue;
        }
        let code = code_only(&t);
        for forbidden in [
            ".extract(",
            "extract_unwrapped_root_dir",
            "enclosed_name",
            "mangled_name",
            "std::fs",
            "File::create",
            "catch_unwind",
            "calamine",
            "std::process",
            "std::thread",
            "std::env",
            "rand::",
            "SystemTime",
            "HashMap",
            "HashSet",
        ] {
            assert!(
                !code.contains(forbidden),
                "{} contains {forbidden}",
                p.display()
            );
        }
        // Recursion over document depth is not used; the only loops are explicit.
        assert!(!code.contains("#[recursion"), "{}", p.display());
    }
}

#[test]
fn feature_is_off_by_default_in_this_crate() {
    let toml =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let default = toml.lines().find(|l| l.starts_with("default =")).unwrap();
    assert!(!default.contains("xlsx"), "{default}");
    assert!(!default.contains("ods"), "{default}");
    // calamine is a dev-dependency only.
    let dev = toml.split("[dev-dependencies]").nth(1).unwrap();
    let normal = toml.split("[dev-dependencies]").next().unwrap();
    assert!(dev.contains("calamine"));
    assert!(!normal.contains("calamine"));
}
