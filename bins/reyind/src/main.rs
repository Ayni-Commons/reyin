//! Reyin daemon: IPP print server, sync hub and connector entry point.
// `deny`, not `forbid`: the one `unsafe` call of the binary is `load_env_secrets` below, which
// the library's contract requires to be made here, first, before any thread exists (HK-S11).
// The library crate stays `forbid(unsafe_code)`; the test `daemon::main_is_the_only_unsafe`
// keeps this to one block.
#![deny(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Arg, ArgAction, Command};
use reyind::config::{self, Overrides};
use reyind::daemon;

/// Reads the `REYIN_SECRET_<NAME>` variables the configuration refers to and removes them
/// from the process environment (HK-S4).
#[allow(unsafe_code)]
fn load_env_secrets(names: &[String]) -> Result<reyin_hooks::secrets::EnvSecrets, String> {
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    // SAFETY: `EnvSecrets::load` requires that no non-Rust code reads or changes the process
    // environment while it runs. It is called from `main`, after the arguments and the
    // configuration file were read (Rust-only code, no thread started, no foreign library
    // loaded) and before the logging subscriber, the async runtime or any worker exists.
    unsafe { reyin_hooks::secrets::EnvSecrets::load(&names) }
        .map_err(|e| format!("environment secrets: {e}"))
}

fn main() -> ExitCode {
    // First, before anything can hold a secret or start a thread: no core dump (HK-S11).
    let core_dumps = reyind::hardening::disable_core_dumps();
    let raw: Vec<String> = std::env::args().collect();
    // Hidden child mode: the macOS Bluetooth preflight (see `reyin::bluetooth_check`).
    #[cfg(target_os = "macos")]
    if let Some(code) = reyin::bluetooth_check::answer_child(&raw) {
        return ExitCode::from(code);
    }
    if raw.get(1).map(String::as_str) == Some("connect") {
        return reyind::connect::run(&raw[2..]);
    }
    let matches = command().get_matches();
    if matches.get_flag("pdf-worker") {
        let engine = matches
            .get_one::<String>("pdf-engine")
            .map_or("hayro", String::as_str);
        return pdf_worker(engine);
    }
    let config_path = matches.get_one::<PathBuf>("config").cloned();
    let ipp_bind = match matches.get_one::<String>("ipp-bind") {
        Some(text) => match text
            .split(',')
            .map(|part| part.trim().parse::<std::net::SocketAddr>())
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(addrs) => Some(addrs),
            Err(_) => {
                eprintln!("reyind: invalid --ipp-bind address in {text}");
                return ExitCode::from(1);
            }
        },
        None => None,
    };
    let hub_bind = match matches.get_one::<String>("hub-bind") {
        Some(text) => match text.parse::<std::net::SocketAddr>() {
            Ok(addr) => Some(addr),
            Err(_) => {
                eprintln!("reyind: invalid --hub-bind address in {text}");
                return ExitCode::from(1);
            }
        },
        None => None,
    };
    let overrides = Overrides {
        data_dir: matches.get_one::<PathBuf>("data-dir").cloned(),
        ipp_bind,
        hub: matches.get_flag("hub").then_some(true),
        hub_bind,
        log_level: matches.get_one::<String>("log-level").cloned(),
        control_socket: matches.get_one::<PathBuf>("control-socket").cloned(),
        hub_admin_socket: matches.get_one::<PathBuf>("hub-admin-socket").cloned(),
        hub_auth_jwks: matches.get_one::<String>("hub-auth-jwks").cloned(),
    };
    let config = match config::load(config_path.as_deref(), &overrides) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("reyind: {e}");
            return ExitCode::from(1);
        }
    };

    if config.automation.enabled {
        // HK-S11: the daemon that holds connection secrets does not start where a core
        // dump could not be switched off.
        if let Err(e) = core_dumps {
            eprintln!("reyind: {e}");
            return ExitCode::from(1);
        }
        // The environment secrets are read now, still before the logging subscriber and the
        // async runtime exist, and handed to the daemon.
        let names = reyind::automation::env_secret_names(&config.automation);
        match load_env_secrets(&names) {
            Ok(env) => reyind::automation::stash_env_secrets(env),
            Err(e) => {
                eprintln!("reyind: {e}");
                return ExitCode::from(1);
            }
        }
    }

    let level = matches
        .get_one::<String>("log-level")
        .cloned()
        .unwrap_or_else(|| config.log.level.clone());
    init_logging(&level, &config.log.format);

    for name in config::ignored_environment_switches(&|name| std::env::var(name).ok()) {
        tracing::warn!(
            "{name} is ignored: the control token can only be turned off in the configuration file"
        );
    }

    if matches.get_flag("check-config") {
        println!("{config:#?}");
        return ExitCode::SUCCESS;
    }

    // A maintainer decision of 2026-11-07, widened by SE-AR1: turning PDF input on
    // always logs the security summary at start, even when the log filter would
    // hide it. stderr keeps a JSON log stream on stdout parseable.
    if let Some(warning) = daemon::startup_pdf_warning(&config.pdf) {
        eprintln!("[info] {warning}");
        tracing::info!("{warning}");
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("reyind: runtime: {e}");
            return ExitCode::from(10);
        }
    };
    runtime.block_on(async move {
        if matches.get_flag("hub-only") {
            return run_hub_only(&config).await;
        }
        let sim = matches.get_flag("sim");
        let daemon = match daemon::start(&config, sim, matches.get_flag("hub")).await {
            Ok(daemon) => daemon,
            Err(e) => {
                eprintln!("reyind: {e}");
                return ExitCode::from(10);
            }
        };
        tracing::info!(
            ipp = ?daemon.ipp_addrs(),
            hub = ?daemon.hub_addrs(),
            socket = %daemon.socket().display(),
            "reyind started"
        );
        println!(
            "reyind listening: ipp={:?} hub={:?} control={} hooks={}",
            daemon.ipp_addrs(),
            daemon.hub_addrs(),
            daemon.socket().display(),
            daemon
                .automation()
                .and_then(|a| a.hooks_addr())
                .map_or_else(|| "none".to_owned(), |a| a.to_string())
        );
        if let Err(e) = tokio::signal::ctrl_c().await {
            eprintln!("reyind: signal: {e}");
        }
        daemon.shutdown().await;
        ExitCode::SUCCESS
    })
}

async fn run_hub_only(config: &reyind::config::Config) -> ExitCode {
    let daemon = match daemon::start_hub_only(config).await {
        Ok(daemon) => daemon,
        Err(e) => {
            eprintln!("reyind: {e}");
            return ExitCode::from(10);
        }
    };
    println!("reyind hub-only listening: {:?}", daemon.hub_addrs());
    if let Err(e) = tokio::signal::ctrl_c().await {
        eprintln!("reyind: signal: {e}");
    }
    daemon.shutdown().await;
    ExitCode::SUCCESS
}

fn pdf_worker(engine: &str) -> ExitCode {
    // The worker serves the bounded length-prefixed protocol on stdin/stdout;
    // it logs nothing by default and keeps the renderer out of the daemon.
    let result = match engine {
        "hayro" => reyin_pdf::worker::run(&reyin_pdf::hayro::HayroWorkerBackend),
        #[cfg(feature = "pdfium")]
        "pdfium" => reyin_pdf::worker::run(&reyin_pdf::pdfium::PdfiumBackend::new()),
        other => {
            eprintln!("reyind --pdf-worker: engine {other:?} is not in this build");
            return ExitCode::from(1);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("reyind --pdf-worker: {e}");
            ExitCode::from(1)
        }
    }
}

fn init_logging(level: &str, format: &str) {
    let filter = tracing_subscriber::EnvFilter::try_new(level)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    if format == "json" {
        let _ = tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    }
}

fn command() -> Command {
    Command::new("reyind")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Reyin daemon: IPP server, sync hub and connector")
        .arg(
            Arg::new("config")
                .long("config")
                .value_name("PATH")
                .value_parser(clap::value_parser!(PathBuf))
                .help("Configuration file (default: platform path)"),
        )
        .arg(
            Arg::new("data-dir")
                .long("data-dir")
                .value_name("DIR")
                .value_parser(clap::value_parser!(PathBuf))
                .help("Override the data directory"),
        )
        .arg(
            Arg::new("hub")
                .long("hub")
                .action(ArgAction::SetTrue)
                .help("Also run the sync hub"),
        )
        .arg(
            Arg::new("hub-only")
                .long("hub-only")
                .action(ArgAction::SetTrue)
                .help("Run only the sync hub"),
        )
        .arg(
            Arg::new("hub-bind")
                .long("hub-bind")
                .value_name("ADDR")
                .help("Hub bind address, e.g. 127.0.0.1:8640"),
        )
        .arg(
            Arg::new("hub-admin-socket")
                .long("hub-admin-socket")
                .value_name("PATH")
                .value_parser(clap::value_parser!(PathBuf))
                .help("Operator admin Unix socket for the hub"),
        )
        .arg(
            Arg::new("hub-auth-jwks")
                .long("hub-auth-jwks")
                .value_name("PATH")
                // Removed: kept hidden only so that the daemon refuses it with a clear
                // message (`config::reject_removed_hub_options`).
                .hide(true)
                .help("Removed; the daemon refuses to start when it is given"),
        )
        .arg(
            Arg::new("ipp-bind")
                .long("ipp-bind")
                .value_name("ADDR[,ADDR]")
                .help("IPP bind addresses (comma separated)"),
        )
        .arg(
            Arg::new("control-socket")
                .long("control-socket")
                .value_name("PATH")
                .value_parser(clap::value_parser!(PathBuf))
                .help("Local control socket path"),
        )
        .arg(
            Arg::new("log-level")
                .long("log-level")
                .value_name("FILTER")
                .help("Tracing filter, e.g. info or reyind=debug"),
        )
        .arg(
            Arg::new("sim")
                .long("sim")
                .action(ArgAction::SetTrue)
                .help("Use the simulator instead of real transports (development/tests)"),
        )
        .arg(
            Arg::new("pdf-worker")
                .long("pdf-worker")
                .action(ArgAction::SetTrue)
                .help("Run the per-document PDF worker child (same-UID crash isolation; not a sandbox)"),
        )
        .arg(
            Arg::new("pdf-engine")
                .long("pdf-engine")
                .value_parser(["hayro", "pdfium"])
                .requires("pdf-worker")
                .hide(true)
                .help("Engine the PDF worker child runs (default hayro; pdfium only in developer builds)"),
        )
        .arg(
            Arg::new("check-config")
                .long("check-config")
                .action(ArgAction::SetTrue)
                .help("Print the redacted effective configuration and exit"),
        )
        .subcommand(
            Command::new("connect")
                .about("Remote relay connector: enrol, run and status (not yet proven against a live relay)")
                .subcommand(Command::new("enrol").about("Enrol with a relay token"))
                .subcommand(Command::new("run").about("Run the connector"))
                .subcommand(Command::new("status").about("Print connector state")),
        )
}
