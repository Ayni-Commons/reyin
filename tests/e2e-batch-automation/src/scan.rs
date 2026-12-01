// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The byte scanner: finds a canary in bytes, in a file tree and in JSON answers.

use std::path::{Path, PathBuf};

/// Whether `hay` holds `needle` as raw bytes.
pub fn contains(hay: &[u8], needle: &str) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// Every regular file under `dir` (not following links), except those under a `skip` path.
pub fn files(dir: &Path, skip: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(dir, skip, &mut out);
    out
}

fn walk(dir: &Path, skip: &[PathBuf], out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if skip.iter().any(|s| p.starts_with(s)) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            walk(&p, skip, out);
        } else if meta.is_file() {
            out.push(p);
        }
    }
}

/// The files under `dir` (minus `skip`) whose bytes hold `needle`.
pub fn hits(dir: &Path, needle: &str, skip: &[PathBuf]) -> Vec<PathBuf> {
    files(dir, skip)
        .into_iter()
        .filter(|f| std::fs::read(f).is_ok_and(|b| contains(&b, needle)))
        .collect()
}
