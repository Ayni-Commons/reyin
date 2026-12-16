//! Reyin CLI entry point.
#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    // Hidden worker child mode: run the hardened PDF worker loop instead of the
    // CLI. The manager spawns this same executable with --pdf-worker, so an
    // embedding process never renders untrusted PDFs in-process.
    let raw: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // Only the first argument selects worker mode; a file literally named
    // "--pdf-worker" in a later position must stay a normal CLI argument.
    if raw
        .get(1)
        .is_some_and(|argument| argument == "--pdf-worker")
    {
        let engine = raw
            .iter()
            .position(|argument| argument == "--pdf-engine")
            .and_then(|index| raw.get(index + 1))
            .and_then(|value| value.to_str())
            .unwrap_or("hayro");
        let result = match engine {
            "hayro" => reyin::pdf::worker::run(&reyin::pdf::hayro::HayroWorkerBackend),
            other => {
                eprintln!("reyin --pdf-worker: unsupported engine {other:?}");
                return ExitCode::from(10);
            }
        };
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("reyin --pdf-worker: {error}");
                ExitCode::from(10)
            }
        };
    }
    // Hidden child mode: the macOS Bluetooth preflight (see `reyin::bluetooth_check`).
    #[cfg(target_os = "macos")]
    if let Some(code) = reyin::bluetooth_check::answer_child(&raw) {
        return ExitCode::from(code);
    }
    // `--json` is a global flag, but a clap parse error happens before the
    // matches exist, so look for it in the raw arguments to keep usage errors
    // machine-readable too.
    let json = std::env::args_os().any(|argument| argument == "--json");
    let matches = match reyin_cli::command().try_get_matches() {
        Ok(matches) => matches,
        Err(error) => {
            return match error.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    let _ = error.print();
                    ExitCode::SUCCESS
                }
                _ => {
                    if json {
                        reyin_cli::print_json(&serde_json::json!({
                            "error": {
                                "code": 1,
                                "kind": "CLI",
                                "message": error.to_string().trim(),
                            }
                        }));
                    } else {
                        let _ = error.print();
                    }
                    ExitCode::from(1)
                }
            };
        }
    };
    if let Err(code) = reyin_cli::init_logging(&matches) {
        return code;
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            // Even a runtime failure keeps the --json error contract.
            if matches.get_flag("json") {
                reyin_cli::print_json(&serde_json::json!({
                    "error": {
                        "code": 10,
                        "kind": "EInternal",
                        "message": format!("runtime: {error}"),
                    }
                }));
            } else {
                eprintln!("reyin: runtime: {error}");
            }
            return ExitCode::from(10);
        }
    };
    runtime.block_on(reyin_cli::dispatch(&matches))
}
