//! Repository automation: `cargo xtask <task>`.
#![forbid(unsafe_code)]

use std::{path::Path, process::ExitCode};

mod publish;
mod release;

fn check_profiles() -> ExitCode {
    // The profile data lives in the crate that owns it so every publishable
    // `.crate` is self-contained. Resolve it from this manifest instead of the
    // caller's working directory.
    let profiles = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/reyin-profiles/profiles");
    let issues = reyin_profiles::validate_directory(&profiles);
    if issues.is_empty() {
        return ExitCode::SUCCESS;
    }

    for issue in issues {
        eprintln!("{}: {}", issue.path.display(), issue.message);
    }
    ExitCode::FAILURE
}

fn usage() {
    eprintln!(
        "usage: cargo xtask <schemas|check-profiles|release-check|publish-order|package-check>"
    );
    eprintln!("package-check options: --no-verify | --verify-all | --allow-dirty");
}

fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let Some(task) = arguments.next() else {
        usage();
        return ExitCode::FAILURE;
    };
    let options: Vec<String> = arguments.collect();
    match task.as_str() {
        "schemas" => {
            eprintln!("xtask schemas: the schema export lives in reyin-model");
            ExitCode::SUCCESS
        }
        "check-profiles" => check_profiles(),
        "release-check" => release::run(&options),
        "publish-order" | "package-check" => publish::run(&task, &options),
        _ => {
            usage();
            ExitCode::FAILURE
        }
    }
}
