//! trycmd snapshots for help text and `--json` output shapes.
//!
//! Snapshots are regenerated only with `TRYCMD=overwrite cargo test -p reyin-cli --test cli_trycmd`
//! and reviewed in the PR.
#![allow(clippy::unwrap_used)]

#[test]
fn cli_snapshots() {
    trycmd::TestCases::new()
        .default_bin_name("reyin")
        .case("tests/cmd/*.toml");
}
