//! Release gates run through the real `xtask` binary (AR-1 and the bundle
//! identifier gate). They live in xtask, a non-published member, so they are
//! never packaged with a product crate.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::{Command, Output};

fn xtask(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(args)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))
        .output()
        .expect("run xtask")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn write_plist(dir: &Path, identifier: &str) -> std::path::PathBuf {
    let app = dir.join("Reyin.app");
    std::fs::create_dir_all(app.join("Contents")).unwrap();
    std::fs::write(
        app.join("Contents/Info.plist"),
        format!(
            "<?xml version=\"1.0\"?><plist><dict>\
             <key>CFBundleIdentifier</key><string>{identifier}</string></dict></plist>"
        ),
    )
    .unwrap();
    app
}

#[test]
fn shipped_feature_set_has_no_pdfium() {
    let output = xtask(&["release-check", "features"]);
    assert!(
        output.status.success(),
        "a shipped package resolves pdfium: {}",
        stderr(&output)
    );
}

#[test]
fn the_placeholder_bundle_identifier_is_refused() {
    for placeholder in ["local.reyin.desktop", "local.reyin.editor.dev"] {
        let output = xtask(&["release-check", "bundle", placeholder]);
        assert!(!output.status.success(), "{placeholder} must be refused");
        assert!(
            stderr(&output).contains("placeholder"),
            "{}",
            stderr(&output)
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let app = write_plist(dir.path(), "local.reyin.desktop");
    let output = xtask(&["release-check", "bundle", app.to_str().unwrap()]);
    assert!(
        !output.status.success(),
        "a placeholder .app must be refused"
    );

    let toml = dir.path().join("Dioxus.toml");
    std::fs::write(&toml, "[bundle]\nidentifier = \"local.reyin.desktop\"\n").unwrap();
    let output = xtask(&["release-check", "bundle", toml.to_str().unwrap()]);
    assert!(
        !output.status.success(),
        "a placeholder Dioxus.toml must be refused"
    );
}

#[test]
fn a_real_identifier_passes() {
    let dir = tempfile::tempdir().unwrap();
    let app = write_plist(dir.path(), "com.acme.reyin");
    let output = xtask(&[
        "release-check",
        "bundle",
        app.to_str().unwrap(),
        "com.acme.reyin",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn the_bundle_check_fails_closed() {
    // Nothing to check, a missing file and an unreadable plist are failures.
    assert!(!xtask(&["release-check", "bundle"]).status.success());
    assert!(
        !xtask(&["release-check", "bundle", "/nonexistent/Reyin.app"])
            .status
            .success()
    );
    let dir = tempfile::tempdir().unwrap();
    let plist = dir.path().join("Info.plist");
    std::fs::write(&plist, "bplist00-binary").unwrap();
    assert!(
        !xtask(&["release-check", "bundle", plist.to_str().unwrap()])
            .status
            .success()
    );
    // `all` needs a bundle too, and an unknown mode is not a pass.
    assert!(!xtask(&["release-check", "all"]).status.success());
    assert!(!xtask(&["release-check"]).status.success());
    assert!(!xtask(&["release-check", "nonsense"]).status.success());
}

fn plist_with(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!("<?xml version=\"1.0\"?><plist><dict>{body}</dict></plist>"),
    )
    .unwrap();
    path
}

#[test]
fn plist_tricks_cannot_slip_a_placeholder_through() {
    let dir = tempfile::tempdir().unwrap();
    let key = "<key>CFBundleIdentifier</key>";
    let cases = [
        // empty value must not borrow the next key's value
        format!("{key}<string/><key>CFBundleVersion</key><string>0.1.0</string>"),
        format!("{key}<string></string><key>CFBundleVersion</key><string>0.1.0.1</string>"),
        // a real id in a comment before the real (placeholder) key
        format!(
            "<!-- {key}<string>com.acme.reyin</string> -->{key}<string>local.reyin.desktop</string>"
        ),
        // duplicate keys, first one real
        format!("{key}<string>com.acme.reyin</string>{key}<string>local.reyin.desktop</string>"),
        // no key at all, non-string value, hyphen-only labels
        "<key>CFBundleName</key><string>Reyin</string>".to_string(),
        format!("{key}<integer>1</integer>"),
        format!("{key}<string>-.-.-</string>"),
    ];
    for (index, body) in cases.iter().enumerate() {
        let plist = plist_with(dir.path(), &format!("Info{index}.plist"), body);
        let output = xtask(&["release-check", "bundle", plist.to_str().unwrap()]);
        assert!(!output.status.success(), "case {index} passed: {body}");
    }
    // The same plist with one real identifier passes, directly and as part of an .app.
    let good = plist_with(
        dir.path(),
        "Good.plist",
        &format!(
            "{key}<string>com.acme.reyin</string><key>CFBundleVersion</key><string>1</string>"
        ),
    );
    assert!(
        xtask(&["release-check", "bundle", good.to_str().unwrap()])
            .status
            .success()
    );
}

#[test]
fn dioxus_toml_cases() {
    let dir = tempfile::tempdir().unwrap();
    let toml = dir.path().join("Dioxus.toml");
    std::fs::write(&toml, "[bundle]\nidentifier = \"com.acme.reyin\"\n").unwrap();
    assert!(
        xtask(&["release-check", "bundle", toml.to_str().unwrap()])
            .status
            .success()
    );
    for bad in [
        "[bundle]\nidentifier = \"com.acme.reyin\"\nidentifier = \"local.reyin.desktop\"\n",
        "[bundle]\nidentifier = 'com.acme.reyin'\n",
        "[bundle]\nname = \"x\"\n",
    ] {
        std::fs::write(&toml, bad).unwrap();
        assert!(
            !xtask(&["release-check", "bundle", toml.to_str().unwrap()])
                .status
                .success(),
            "{bad}"
        );
    }
}

// Unix only: the stand-in cargo is a `#!/bin/sh` script and the silent one is `true`.
#[cfg(unix)]
#[test]
fn the_feature_check_fails_when_cargo_tree_fails_or_prints_nothing() {
    use std::os::unix::fs::PermissionsExt;
    // CARGO is honoured. A tool that prints plausible output but exits non-zero, and
    // a silent tool that exits zero, are both failures.
    let dir = tempfile::tempdir().unwrap();
    let failing = dir.path().join("failing-cargo");
    std::fs::write(
        &failing,
        "#!/bin/sh\necho 'reyin-pdf v0.1.0 (/x)|hayro'\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (tool, what) in [(failing.to_str().unwrap(), "failing"), ("true", "silent")] {
        let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(["release-check", "features"])
            .env("CARGO", tool)
            .output()
            .expect("run xtask");
        assert!(
            !output.status.success(),
            "a {what} cargo must fail the check"
        );
    }
}
