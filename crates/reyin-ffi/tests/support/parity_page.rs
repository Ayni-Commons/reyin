// Reads the tables of `docs/guides/binding-parity.md`. Shared by the unit test in
// `src/status.rs` (through `include!`, so no inner attributes or `//!` comments here) and by
// `tests/binding_parity.rs`.

use std::{fs, path::PathBuf};

/// The repository root.
pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The page, or `None` outside the repository (a packaged crate has no docs to check).
pub fn page() -> Option<String> {
    let text = fs::read_to_string(root().join("docs/guides/binding-parity.md")).ok();
    assert!(
        text.is_some() || !root().join("Cargo.lock").is_file(),
        "parity page missing"
    );
    text
}

/// The body rows (cells trimmed, outer edges dropped) of the first table under `heading`.
pub fn rows(page: &str, heading: &str) -> Vec<Vec<String>> {
    let section = page.split(heading).nth(1).expect(heading);
    let section = section.split("\n#").next().unwrap_or(section);
    section
        .lines()
        .filter(|line| line.starts_with('|') && !line.starts_with("| ---"))
        .skip(1)
        .map(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            cells[1..cells.len() - 1]
                .iter()
                .map(|c| c.to_string())
                .collect()
        })
        .collect()
}
