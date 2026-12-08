//! `reyin-sim --compare` exit status: 0 equal, 1 not equal, 2 could not compare.
#![allow(clippy::unwrap_used)]

use std::process::Command;
use std::sync::Arc;

fn page_file(directory: &std::path::Path, name: &str, raster: u8) -> std::path::PathBuf {
    let page = reyin_sim::SimPage {
        width: 8,
        length: 1,
        dpi: 203,
        raster: Arc::new(vec![raster]),
        options_seen: Arc::default(),
    };
    let path = directory.join(name);
    std::fs::write(&path, reyin_sim::dump::page_png(&page).unwrap()).unwrap();
    path
}

fn compare(args: &[&std::path::Path]) -> Option<i32> {
    Command::new(env!("CARGO_BIN_EXE_reyin-sim"))
        .arg("--compare")
        .args(args)
        .output()
        .unwrap()
        .status
        .code()
}

#[test]
fn compare_exit_status_tells_not_equal_from_an_error() {
    let directory = tempfile::tempdir().unwrap();
    let a = page_file(directory.path(), "a.png", 0x80);
    let b = page_file(directory.path(), "b.png", 0x80);
    let c = page_file(directory.path(), "c.png", 0xC0);
    let missing = directory.path().join("missing.png");
    let garbage = directory.path().join("garbage.png");
    std::fs::write(&garbage, b"not a png").unwrap();
    assert_eq!(compare(&[&a, &b]), Some(0));
    assert_eq!(compare(&[&a, &c]), Some(1));
    assert_eq!(compare(&[&a, &missing]), Some(2));
    assert_eq!(compare(&[&a, &garbage]), Some(2));
    assert_eq!(compare(&[&a]), Some(2), "bad arguments");
}
