//! Release gates: `cargo xtask release-check <features|bundle|all>`.
//!
//! Two checks that every shipped (signed, notarized or public) build must pass.
//! Both fail closed: a missing input, an unreadable file or an unexpected
//! output is a failure, never a pass.
//!
//! - `features` resolves the Cargo feature set of every shipped package and fails
//!   when `reyin-pdf` carries the `pdfium` feature (AR-1: PDFium has no real
//!   sandbox, so it is a developer-build option only).
//! - `bundle <identifier|path>...` fails when a bundle identifier is empty, not a
//!   reverse-domain name or a placeholder such as `local.reyin.desktop`. A path
//!   may be an `.app` directory, an `Info.plist` or a `Dioxus.toml`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Shipped packages with the extra `cargo tree` arguments that select the feature
/// set actually shipped. A package whose shipped set is not its default (the C ABI
/// and the desktop editor) is resolved with that set, so a `pdfium` pulled in only
/// by a shipped feature is seen.
const SHIPPED: &[(&str, &[&str])] = &[
    ("reyind", &[]),
    ("reyin-cli", &[]),
    ("reyin-server", &[]),
    ("reyin", &[]),
    (
        "reyin-ffi",
        &["--features", "runtime,system,sim,host-ble,pdf-worker"],
    ),
    ("reyin-node", &[]),
    ("reyin-python", &[]),
    ("reyin-dart-glue", &[]),
    ("reyin-editor-ui", &[]),
    (
        "reyin-editor-ui",
        &["--no-default-features", "--features", "desktop"],
    ),
];

/// Identifier prefixes that are placeholders and never valid in a shipped build.
const PLACEHOLDER_PREFIXES: &[&str] = &["local.", "com.example.", "org.example."];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// Entry point for `cargo xtask release-check ...`.
pub fn run(options: &[String]) -> ExitCode {
    let Some((mode, rest)) = options.split_first() else {
        return usage();
    };
    let result = match mode.as_str() {
        "features" if rest.is_empty() => check_features(),
        "bundle" => check_bundles(rest),
        "all" => check_features().and_then(|()| check_bundles(rest)),
        _ => return usage(),
    };
    match result {
        Ok(()) => {
            eprintln!("release-check {mode}: ok");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("release-check {mode}: FAILED: {message}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: cargo xtask release-check features");
    eprintln!(
        "       cargo xtask release-check bundle <identifier|.app|Info.plist|Dioxus.toml>..."
    );
    eprintln!("       cargo xtask release-check all <identifier|path>...");
    ExitCode::FAILURE
}

fn check_features() -> Result<(), String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    for (package, extra) in SHIPPED {
        let output = Command::new(&cargo)
            .current_dir(workspace_root())
            .args(["tree", "--locked", "-p", package])
            .args(["-e", "normal,build", "--target", "all", "--prefix", "none"])
            .args(["-f", "{p}|{f}"])
            .args(*extra)
            .output()
            .map_err(|e| format!("cannot run cargo tree for {package}: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "cargo tree failed for {package}: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        if text.trim().is_empty() {
            return Err(format!("cargo tree printed nothing for {package}"));
        }
        if let Some(line) = pdfium_line(&text) {
            return Err(format!(
                "{package} resolves reyin-pdf with the pdfium feature ({line}); \
                 PDFium is a developer-only build option (AR-1)"
            ));
        }
    }
    Ok(())
}

/// The first `cargo tree -f "{p}|{f}"` line in which `reyin-pdf` has `pdfium`.
fn pdfium_line(tree: &str) -> Option<&str> {
    tree.lines().find(|line| {
        let Some((package, features)) = line.split_once('|') else {
            return false;
        };
        package.split_whitespace().next() == Some("reyin-pdf")
            && features
                .split(',')
                .any(|feature| feature.trim() == "pdfium")
    })
}

fn check_bundles(inputs: &[String]) -> Result<(), String> {
    if inputs.is_empty() {
        return Err("no bundle identifier or bundle path given (refusing to pass blind)".into());
    }
    for input in inputs {
        let identifier = identifier_of(input)?;
        check_identifier(&identifier).map_err(|e| format!("{input}: {e}"))?;
    }
    Ok(())
}

/// The bundle identifier named by `input`: a path to read, or the identifier itself.
fn identifier_of(input: &str) -> Result<String, String> {
    let path = Path::new(input);
    let file = if path.is_dir() && path.extension().is_some_and(|e| e == "app") {
        path.join("Contents/Info.plist")
    } else if path.is_file() {
        path.to_path_buf()
    } else if input.contains('/') || input.contains('\\') {
        return Err(format!("{input}: no such bundle, plist or config file"));
    } else {
        return Ok(input.to_string());
    };
    let text = std::fs::read_to_string(&file)
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let found = match file.extension().and_then(|e| e.to_str()) {
        Some("plist") => plist_identifier(&text),
        Some("toml") => toml_identifier(&text),
        _ => Err("an XML Info.plist or a Dioxus.toml is expected".into()),
    };
    found.map_err(|e| {
        format!(
            "no usable bundle identifier in {}: {e} (convert a binary plist with \
             `plutil -convert xml1`)",
            file.display()
        )
    })
}

/// The value of the one `CFBundleIdentifier` key. Fail closed: a comment, CDATA,
/// a duplicate or missing key, a value that is not a plain `<string>` directly after
/// the key, or markup/entities inside the value all give `Err`.
fn plist_identifier(text: &str) -> Result<String, String> {
    const KEY: &str = "<key>CFBundleIdentifier</key>";
    if text.contains("<!--") || text.contains("<![CDATA[") {
        return Err("comments and CDATA in the plist are not supported".into());
    }
    let mut parts = text.split(KEY);
    parts.next();
    let (Some(after), None) = (parts.next(), parts.next()) else {
        return Err("expected exactly one CFBundleIdentifier key".into());
    };
    let after = after.trim_start();
    if after.starts_with("<string/>") {
        return Ok(String::new());
    }
    let value = after
        .strip_prefix("<string>")
        .and_then(|rest| rest.split_once("</string>"))
        .map(|(value, _)| value)
        .ok_or("CFBundleIdentifier must be followed by a <string> value")?;
    if value.contains(['<', '&']) {
        return Err("the CFBundleIdentifier value holds markup or an entity".into());
    }
    Ok(value.trim().to_string())
}

/// The value of the one `identifier = "..."` line (double quotes, no comment).
fn toml_identifier(text: &str) -> Result<String, String> {
    let values: Vec<&str> = text
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "identifier").then_some(value.trim())
        })
        .collect();
    let [value] = values.as_slice() else {
        return Err("expected exactly one identifier line".into());
    };
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .filter(|v| !v.contains('"'))
        .map(str::to_string)
        .ok_or_else(|| "the identifier must be one double-quoted string".into())
}

/// Refuse an empty, malformed or placeholder identifier.
fn check_identifier(identifier: &str) -> Result<(), String> {
    let lower = identifier.to_ascii_lowercase();
    if lower.is_empty() {
        return Err("the bundle identifier is empty".into());
    }
    if let Some(prefix) = PLACEHOLDER_PREFIXES.iter().find(|p| lower.starts_with(**p)) {
        return Err(format!(
            "{identifier:?} is a placeholder (prefix {prefix:?}); a signed, notarized or public \
             build needs the real reverse-domain identifier"
        ));
    }
    let labels: Vec<&str> = lower.split('.').collect();
    let well_formed = labels.len() >= 3
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.starts_with(|c: char| c.is_ascii_alphanumeric())
                && label.ends_with(|c: char| c.is_ascii_alphanumeric())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if !well_formed {
        return Err(format!(
            "{identifier:?} is not a reverse-domain identifier such as com.<domain>.reyin"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_and_malformed_identifiers_are_refused() {
        for bad in [
            "",
            "local.reyin.desktop",
            "Local.Reyin.Desktop",
            "local.reyin.editor.dev",
            "com.example.reyin",
            "reyin",
            "a..b.c",
            "com.dom ain.reyin",
        ] {
            assert!(check_identifier(bad).is_err(), "{bad:?} must be refused");
        }
        assert!(check_identifier("com.acme.reyin").is_ok());
    }

    #[test]
    fn pdfium_is_found_only_on_the_reyin_pdf_line() {
        let clean = "reyin-pdf v0.1.0 (/x)|hayro,worker\nreyind v0.1.0 (/x)|pdfium-like\n";
        assert_eq!(pdfium_line(clean), None);
        let dirty = "reyin-pdf v0.1.0 (/x)|hayro,pdfium,worker\n";
        assert!(pdfium_line(dirty).is_some());
        assert_eq!(pdfium_line("reyin-pdf v0.1.0 (/x)|pdfium-render\n"), None);
    }

    #[test]
    fn identifiers_are_read_from_plist_and_toml() {
        let plist =
            "<dict><key>CFBundleIdentifier</key>\n <string>local.reyin.desktop</string></dict>";
        assert_eq!(
            plist_identifier(plist).as_deref(),
            Ok("local.reyin.desktop")
        );
        let toml = "[bundle]\nidentifier = \"com.acme.reyin\"\n";
        assert_eq!(toml_identifier(toml).as_deref(), Ok("com.acme.reyin"));
    }

    #[test]
    fn malformed_plists_and_tomls_fail_closed() {
        let key = "<key>CFBundleIdentifier</key>";
        // empty value must not read the next key's value
        let empty = format!("{key}<string/><key>CFBundleVersion</key><string>0.1.0</string>");
        assert_eq!(plist_identifier(&empty).as_deref(), Ok(""));
        let empty = format!("{key}<string></string><key>V</key><string>0.1.0</string>");
        assert_eq!(plist_identifier(&empty).as_deref(), Ok(""));
        // a non-string value, comments, CDATA, duplicates, missing key, entities
        assert!(plist_identifier(&format!("{key}<integer>1</integer>")).is_err());
        let comment = format!(
            "<!-- {key}<string>com.acme.reyin</string> -->{key}<string>local.reyin.desktop</string>"
        );
        assert!(plist_identifier(&comment).is_err());
        assert!(plist_identifier(&format!("{key}<string><![CDATA[x]]></string>")).is_err());
        let dup = format!(
            "{key}<string>com.acme.reyin</string>{key}<string>local.reyin.desktop</string>"
        );
        assert!(plist_identifier(&dup).is_err());
        assert!(plist_identifier("<dict/>").is_err());
        assert!(plist_identifier(&format!("{key}<string>a&amp;b</string>")).is_err());
        // toml: duplicate, single quotes, trailing comment, missing
        assert!(toml_identifier("identifier = \"a.b.c\"\nidentifier = \"d.e.f\"").is_err());
        assert!(toml_identifier("identifier = 'a.b.c'").is_err());
        assert!(toml_identifier("identifier = \"a.b.c\" # x").is_err());
        assert!(toml_identifier("name = \"x\"").is_err());
    }

    #[test]
    fn hyphen_only_and_edge_hyphen_labels_are_refused() {
        for bad in ["-.-.-", "com.-acme.reyin", "com.acme-.reyin"] {
            assert!(check_identifier(bad).is_err(), "{bad}");
        }
        assert!(check_identifier("com.a-b.reyin").is_ok());
    }
}
