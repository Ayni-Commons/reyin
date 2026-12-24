//! The clap command tree.
//!
//! Help text is part of the CLI contract and is snapshotted by the trycmd tests
//! in `tests/cmd/`.

use std::path::PathBuf;

use clap::{Arg, ArgAction, Command, value_parser};

/// Build the full `reyin` command tree.
pub(crate) fn command() -> Command {
    Command::new("reyin")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Reyin printer tool")
        .arg(
            Arg::new("json")
                .long("json")
                .help("Machine output: one JSON document per command")
                .action(ArgAction::SetTrue)
                .global(true),
        )
        .arg(
            Arg::new("data-dir")
                .long("data-dir")
                .value_name("DIR")
                .value_parser(value_parser!(PathBuf))
                .help(
                    "Data directory for the journal, spool and profiles (also read from REYIN_DATA_DIR; this flag wins)",
                )
                .global(true),
        )
        .arg(
            Arg::new("control-dir")
                .long("control-dir")
                .value_name("DIR")
                .value_parser(value_parser!(std::ffi::OsString))
                .help(
                    "Service-user mode (Linux): the control directory of a daemon that runs as the account `reyin`, usually /run/reyin. Also read from REYIN_CONTROL_DIR; this flag wins. Never detected and never a fall back. The commands that talk to the daemon use it, and so does `inbox put`, which only uses it to check the service account and group and sends no request",
                )
                .global(true),
        )
        .arg(
            Arg::new("sim")
                .long("sim")
                .help("Use the in-process simulator instead of hardware")
                .action(ArgAction::SetTrue)
                .global(true),
        )
        .arg(
            Arg::new("pdf-input")
                .long("pdf-input")
                .help(
                    "Accept PDF files (off by default: PDF is parsed with no sandbox, known issue AR-1)",
                )
                .action(ArgAction::SetTrue)
                .global(true),
        )
        .arg(
            Arg::new("sim-fault")
                .long("sim-fault")
                .value_name("SPEC")
                .action(ArgAction::Append)
                .help(
                    "Simulator fault, repeatable: paper-out-after-labels=N, stall-at-bytes=N, unplug-at-bytes=N[,replug-after-ms=N][,new-port], cover-open-at-bytes=N,duration-ms=N, power-cycle-at-bytes=N,off-for-ms=N, ribbon-out-after-labels=N, slow-link=BYTES_PER_SEC, drop-replies=0.0..=1.0",
                )
                .global(true),
        )
        .arg(
            Arg::new("log-level")
                .long("log-level")
                .value_name("FILTER")
                .help("Logging filter on stderr (default: warn, or RUST_LOG)")
                .global(true),
        )
        .arg(
            Arg::new("no-color")
                .long("no-color")
                .help("Disable ANSI colors in logs (also honors NO_COLOR)")
                .action(ArgAction::SetTrue)
                .global(true),
        )
        .subcommand(
            Command::new("discover")
                .about("Discover printers")
                .arg(
                    Arg::new("transport")
                        .long("transport")
                        .value_name("KIND")
                        .help("Only this transport: usb, bt, ble, tcp, sim, all"),
                )
                .arg(
                    Arg::new("timeout")
                        .long("timeout")
                        .value_name("SECS")
                        .help("Discovery time, e.g. 5s (default: 5)"),
                ),
        )
        .subcommand(
            Command::new("add")
                .about("Add a printer manually")
                .arg(
                    Arg::new("transport")
                        .long("transport")
                        .value_name("KIND")
                        .required(true)
                        .help("usb, bt, ble, tcp or sim"),
                )
                .arg(
                    Arg::new("address")
                        .long("address")
                        .value_name("ADDR")
                        .required(true)
                        .help("Address within the transport, e.g. 10.0.0.5:9100"),
                )
                .arg(
                    Arg::new("profile")
                        .long("profile")
                        .value_name("PROFILE")
                        .required(true)
                        .help("Device profile id, e.g. zebra-zd421-203"),
                ),
        )
        .subcommand(
            Command::new("forget")
                .about("Remove a printer and its queued jobs")
                .arg(
                    Arg::new("printer")
                        .value_name("PRINTER")
                        .required(true)
                        .help("Printer id or name"),
                ),
        )
        .subcommand(
            Command::new("status")
                .about("Show printer status")
                .arg(
                    Arg::new("printer")
                        .value_name("PRINTER")
                        .help("Printer id or name"),
                ),
        )
        .subcommand(
            Command::new("print")
                .about("Print files")
                .arg(
                    Arg::new("files")
                        .value_name("FILE")
                        .num_args(1..)
                        .required(true)
                        .value_parser(value_parser!(PathBuf))
                        .help("Images, PDF, PWG/URF or .rylabel label documents"),
                )
                .arg(
                    Arg::new("printer")
                        .long("printer")
                        .value_name("PRINTER")
                        .help("Printer id or name (required when several are known)"),
                )
                .arg(
                    Arg::new("copies")
                        .long("copies")
                        .value_name("N")
                        .value_parser(value_parser!(u32))
                        .help("Number of copies (default: 1)"),
                )
                .arg(
                    Arg::new("media")
                        .long("media")
                        .value_name("MEDIA")
                        .help("Media-profile id or WIDTHxLENGTH inches, e.g. 4x6"),
                )
                .arg(
                    Arg::new("darkness")
                        .long("darkness")
                        .value_name("PCT")
                        .value_parser(value_parser!(u8))
                        .help("Darkness, 0-100 percent"),
                )
                .arg(
                    Arg::new("speed")
                        .long("speed")
                        .value_name("IPS")
                        .help("Print speed in inches per second"),
                )
                .arg(
                    Arg::new("label-mode")
                        .long("label-mode")
                        .value_name("MODE")
                        .help("Label mode: tear-off, peel-off, cutter, cutter-delayed, rewind, applicator, kiosk"),
                )
                .arg(
                    Arg::new("dither")
                        .long("dither")
                        .value_name("KIND")
                        .help("Dithering: ordered, floyd-steinberg, atkinson, threshold:LEVEL"),
                )
                .arg(
                    Arg::new("scaling")
                        .long("scaling")
                        .value_name("MODE")
                        .help("Document scaling: none, fit, fill, auto"),
                )
                .arg(
                    Arg::new("raw")
                        .long("raw")
                        .help("Treat each file as raw printer commands for the printer's language")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("data")
                        .long("data")
                        .value_name("CSV")
                        .value_parser(value_parser!(PathBuf))
                        .help("CSV data-merge rows for label documents"),
                )
                .arg(
                    Arg::new("hold")
                        .long("hold")
                        .help("Queue the job held; release it with `job release`")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("wait")
                        .long("wait")
                        .help("Wait for the job to reach a terminal state")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("timeout")
                        .long("timeout")
                        .value_name("SECS")
                        .help("Wait time limit, e.g. 30s"),
                ),
        )
        .subcommand(
            Command::new("jobs")
                .about("List jobs")
                .arg(Arg::new("printer").long("printer").value_name("PRINTER"))
                .arg(
                    Arg::new("all")
                        .long("all")
                        .help("Include finished jobs")
                        .action(ArgAction::SetTrue),
                ),
        )
        .subcommand(
            Command::new("job")
                .about("Inspect or control a job")
                .subcommand_required(true)
                .arg_required_else_help(true)
                .subcommand(
                    Command::new("show")
                        .about("Show one job")
                        .arg(Arg::new("id").value_name("JOB_ID").required(true)),
                )
                .subcommand(
                    Command::new("cancel")
                        .about("Cancel a job")
                        .arg(Arg::new("id").value_name("JOB_ID").required(true)),
                )
                .subcommand(
                    Command::new("resume")
                        .about("Resume a paused job from the first unconfirmed label")
                        .arg(Arg::new("id").value_name("JOB_ID").required(true)),
                )
                .subcommand(
                    Command::new("hold")
                        .about("Hold a pending job")
                        .arg(Arg::new("id").value_name("JOB_ID").required(true)),
                )
                .subcommand(
                    Command::new("release")
                        .about("Release a held job")
                        .arg(Arg::new("id").value_name("JOB_ID").required(true)),
                ),
        )
        .subcommand(
            Command::new("settings")
                .about("Show or apply printer settings")
                .arg(Arg::new("printer").value_name("PRINTER").required(true))
                .arg(
                    Arg::new("darkness")
                        .long("darkness")
                        .value_name("PCT")
                        .value_parser(value_parser!(u8)),
                )
                .arg(
                    Arg::new("speed")
                        .long("speed")
                        .value_name("IPS")
                        .value_parser(value_parser!(f32)),
                )
                .arg(
                    Arg::new("tear-offset")
                        .long("tear-offset")
                        .value_name("MM")
                        .value_parser(value_parser!(i32))
                        .help("Tear-off position adjustment in millimetres"),
                )
                .arg(
                    Arg::new("tracking")
                        .long("tracking")
                        .value_name("MODE")
                        .help("Media tracking: gap, mark, continuous"),
                )
                .arg(
                    Arg::new("media")
                        .long("media")
                        .value_name("MEDIA")
                        .help("Media-profile id or WIDTHxLENGTH inches to record with the settings"),
                ),
        )
        .subcommand(
            Command::new("calibrate")
                .about("Calibrate a printer")
                .arg(Arg::new("printer").value_name("PRINTER").required(true)),
        )
        .subcommand(
            Command::new("identify")
                .about("Identify a printer")
                .arg(Arg::new("printer").value_name("PRINTER").required(true)),
        )
        .subcommand(
            Command::new("setup")
                .about("Inspect, list or apply printer setup without printing")
                .subcommand_required(true)
                .arg_required_else_help(true)
                .subcommand(
                    Command::new("inspect")
                        .about("Discover printers with ranked profile candidates")
                        .arg(
                            Arg::new("transport")
                                .long("transport")
                                .value_name("KIND")
                                .help("Only this transport: usb, bt, ble, tcp, sim, all"),
                        )
                        .arg(
                            Arg::new("timeout")
                                .long("timeout")
                                .value_name("TIME")
                                .help("Discovery time, e.g. 5s (default: 5)"),
                        ),
                )
                .subcommand(Command::new("list").about("List registered printers"))
                .subcommand(
                    Command::new("apply")
                        .about("Register a printer by address and profile without printing")
                        .arg(
                            Arg::new("profile")
                                .long("profile")
                                .value_name("PROFILE_ID")
                                .required(true)
                                .help("Device-profile id from the active catalog"),
                        )
                        .arg(
                            Arg::new("address")
                                .long("address")
                                .value_name("ADDRESS")
                                .required(true)
                                .help("Exact address printed by `reyin setup inspect` (e.g. usb:0a5f:0181:SERIAL, tcp:10.0.0.5:9100, sim:SN:0)"),
                        )
                        .arg(
                            Arg::new("transport")
                                .long("transport")
                                .value_name("KIND")
                                .required(true)
                                .help("One transport: usb, bt, ble, tcp, sim"),
                        ),
                ),
        )
        .subcommand(
            Command::new("render")
                .about("Render a label document to a PNG preview")
                .arg(
                    Arg::new("file")
                        .value_name("FILE.rylabel")
                        .required(true)
                        .value_parser(value_parser!(PathBuf)),
                )
                .arg(
                    Arg::new("data")
                        .long("data")
                        .value_name("CSV")
                        .value_parser(value_parser!(PathBuf))
                        .help("CSV data-merge rows"),
                )
                .arg(Arg::new("printer").long("printer").value_name("PRINTER"))
                .arg(
                    Arg::new("dpi")
                        .long("dpi")
                        .value_name("DPI")
                        .value_parser(value_parser!(u16))
                        .help("Resolution (default: the printer's, the document's or 203)"),
                )
                .arg(
                    Arg::new("width")
                        .long("width")
                        .value_name("WIDTH")
                        .help("Label width, e.g. 4in or 100mm (default: the document's)"),
                )
                .arg(
                    Arg::new("length")
                        .long("length")
                        .value_name("LENGTH")
                        .help("Label length, e.g. 6in or 150mm (default: the document's)"),
                )
                .arg(
                    Arg::new("out")
                        .long("out")
                        .value_name("OUT.png")
                        .value_parser(value_parser!(PathBuf))
                        .required(true)
                        .help("Output PNG (later pages get -0002, -0003, … suffixes)"),
                )
                .arg(
                    Arg::new("now")
                        .long("now")
                        .value_name("RFC3339")
                        .help("Pin the render time for date elements (default: the current time)"),
                ),
        )
        .subcommand(
            Command::new("qr")
                .about("Build a QR code, check that it fits and verify it")
                .arg(Arg::new("format").value_name("FORMAT").required(true).help(
                    "Payload format: url, text, wifi, vcard, mecard, email, phone, sms, whatsapp, geo, event, pix, epc, crypto, app-store, gs1-digital-link, raw",
                ))
                .arg(
                    Arg::new("fields")
                        .value_name("KEY=VALUE")
                        .num_args(0..)
                        .help("Payload fields; repeated keys become arrays, object/array values are JSON"),
                )
                .arg(
                    Arg::new("size")
                        .long("size")
                        .value_name("SIZE")
                        .help("Square label area, e.g. 25mm (default: 25mm)"),
                )
                .arg(
                    Arg::new("dpi")
                        .long("dpi")
                        .value_name("DPI")
                        .value_parser(value_parser!(u16))
                        .help("Resolution (default: 203)"),
                )
                .arg(
                    Arg::new("ecc")
                        .long("ecc")
                        .value_name("LEVEL")
                        .help("Error correction: L, M, Q or H (default: M; L gives the smallest symbol but may not scan reliably)"),
                )
                .arg(
                    Arg::new("out")
                        .long("out")
                        .value_name("OUT.svg|.png")
                        .value_parser(value_parser!(PathBuf))
                        .help("Write the symbol as SVG or PNG (by extension)"),
                )
                .arg(
                    Arg::new("check")
                        .long("check")
                        .help("Verify the rendered symbol decodes, including ±1 dot of print growth")
                        .action(ArgAction::SetTrue),
                ),
        )
        .subcommand(
            Command::new("profile")
                .about("List, show, validate, import or export device and media profiles")
                .subcommand_required(true)
                .arg_required_else_help(true)
                .subcommand(
                    Command::new("list")
                        .about("List profiles")
                        .arg(
                            Arg::new("media")
                                .long("media")
                                .help("List media profiles instead of device profiles")
                                .action(ArgAction::SetTrue),
                        ),
                )
                .subcommand(
                    Command::new("show")
                        .about("Show one profile as JSON")
                        .arg(Arg::new("id").value_name("PROFILE_ID").required(true))
                        .arg(
                            Arg::new("media")
                                .long("media")
                                .help("Look up a media profile")
                                .action(ArgAction::SetTrue),
                        ),
                )
                .subcommand(
                    Command::new("validate")
                        .about("Validate profile files or directories without loading them")
                        .arg(
                            Arg::new("paths")
                                .value_name("PATH")
                                .num_args(1..)
                                .required(true)
                                .value_parser(value_parser!(PathBuf)),
                        ),
                )
                .subcommand(
                    Command::new("import")
                        .about("Validate and copy a profile file into the data directory")
                        .arg(
                            Arg::new("file")
                                .value_name("FILE")
                                .required(true)
                                .value_parser(value_parser!(PathBuf)),
                        ),
                )
                .subcommand(
                    Command::new("export")
                        .about("Write one profile in an importable format (device TOML, media JSON array)")
                        .arg(Arg::new("id").value_name("PROFILE_ID").required(true))
                        .arg(
                            Arg::new("media")
                                .long("media")
                                .help("Export a media profile (as a one-element JSON array)")
                                .action(ArgAction::SetTrue),
                        )
                        .arg(
                            Arg::new("out")
                                .long("out")
                                .value_name("FILE")
                                .value_parser(value_parser!(PathBuf)),
                        ),
                ),
        )
        .subcommand(
            Command::new("template")
                .about("List, show or create documents from the built-in template catalog")
                .subcommand_required(true)
                .arg_required_else_help(true)
                .subcommand(Command::new("list").about("List built-in templates"))
                .subcommand(
                    Command::new("show")
                        .about("Show one built-in template document as JSON")
                        .arg(Arg::new("id").value_name("TEMPLATE_ID").required(true)),
                )
                .subcommand(
                    Command::new("new")
                        .about("Create a new document from a built-in template or a file")
                        .arg(
                            Arg::new("from")
                                .long("from")
                                .value_name("SOURCE")
                                .required(true)
                                .help("builtin:TEMPLATE_ID or a .rylabel path"),
                        )
                        .arg(
                            Arg::new("out")
                                .long("out")
                                .value_name("FILE")
                                .value_parser(value_parser!(PathBuf))
                                .help("Write the document to a file (default: stdout)"),
                        ),
                ),
        )
        .subcommand(
            Command::new("serve")
                .about("Run a foreground IPP server (optionally with the sync hub)")
                .arg(
                    Arg::new("hub")
                        .long("hub")
                        .help("Also serve the sync hub")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("bind")
                        .long("bind")
                        .value_name("ADDR")
                        .help("IPP bind address (default: 127.0.0.1:8631)"),
                )
                .arg(
                    Arg::new("hub-bind")
                        .long("hub-bind")
                        .value_name("ADDR")
                        .help("Hub bind address (default: 127.0.0.1:8640)"),
                )
                .arg(
                    Arg::new("hub-root-key")
                        .long("hub-root-key")
                        .value_name("HEX")
                        .help("Workspace Ed25519 root public key, 64 hex chars (or REYIN_HUB_ROOT_KEY)"),
                )
                .arg(
                    Arg::new("hub-database")
                        .long("hub-database")
                        .value_name("FILE")
                        .value_parser(value_parser!(PathBuf))
                        .help("Hub SQLite database (default: <data-dir>/hub.sqlite)"),
                ),
        )
        .subcommand(
            Command::new("daemon")
                .about("Query a running reyind over its local control socket")
                .subcommand_required(true)
                .arg_required_else_help(true)
                .subcommand(Command::new("status").about("Daemon status"))
                .subcommand(Command::new("printers").about("Printers known to the daemon"))
                .subcommand(
                    Command::new("add")
                        .about("Add a printer manually through the daemon")
                        .arg(
                            Arg::new("transport")
                                .long("transport")
                                .value_name("KIND")
                                .required(true)
                                .help("usb, bt, ble, tcp or sim"),
                        )
                        .arg(
                            Arg::new("address")
                                .long("address")
                                .value_name("ADDR")
                                .required(true),
                        )
                        .arg(
                            Arg::new("profile")
                                .long("profile")
                                .value_name("PROFILE")
                                .required(true),
                        ),
                )
                .subcommand(
                    Command::new("forget")
                        .about("Remove a printer and its jobs through the daemon")
                        .arg(Arg::new("printer").value_name("PRINTER").required(true)),
                )
                .subcommand(
                    Command::new("share")
                        .about("Share or unshare a printer's IPP queue")
                        .arg(Arg::new("printer").value_name("PRINTER").required(true))
                        .arg(
                            Arg::new("state")
                                .value_name("on|off")
                                .required(true)
                                .help("on to share, off to stop sharing"),
                        ),
                )
                .subcommand(Command::new("pair").about("Pair a device (not supported yet)")),
        )
        .subcommand(automation_command())
        .subcommand(hooks_command())
        .subcommand(flow_command())
        .subcommand(inbox_command())
        .subcommand(
            Command::new("sim")
                .about("Run a standalone TCP printer simulator on the simulator")
                .arg(
                    Arg::new("emulator")
                        .long("emulator")
                        .value_name("KIND")
                        .required(true)
                        .help("zpl, tspl, escpos, brother-ql, brother-pt, dymo-lw4, niimbot, cpcl, catprinter or epl"),
                )
                .arg(
                    Arg::new("listen")
                        .long("listen")
                        .value_name("ADDR")
                        .required(true)
                        .help("TCP listen address, e.g. 127.0.0.1:9100"),
                ),
        )
        .subcommand(batch_command())
}

fn id_arg(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name).value_name("ID").required(true).help(help)
}

/// Arguments shared by `batch plan` and `batch run`.
fn plan_args(command: Command) -> Command {
    command
        .arg(
            Arg::new("file")
                .value_name("FILE")
                .required(true)
                .value_parser(value_parser!(PathBuf))
                .help("Data file: CSV, TSV, JSON or NDJSON"),
        )
        .arg(
            Arg::new("template")
                .long("template")
                .value_name("ID_OR_PATH")
                .required(true)
                .help("Built-in template id (builtin:...) or a .rylabel file"),
        )
        .arg(
            Arg::new("mapping")
                .long("mapping")
                .value_name("FILE")
                .value_parser(value_parser!(PathBuf))
                .conflicts_with_all(["preset", "accept-proposal"])
                .help("Mapping preset file that binds columns to variables"),
        )
        .arg(
            Arg::new("preset")
                .long("preset")
                .value_name("ID")
                .conflicts_with("accept-proposal")
                .help("Saved mapping preset (see `batch preset list`)"),
        )
        .arg(
            Arg::new("accept-proposal")
                .long("accept-proposal")
                .action(ArgAction::SetTrue)
                .help("Use the proposed mapping; only when it is Strong and unambiguous"),
        )
        .arg(
            Arg::new("format")
                .long("format")
                .value_name("FORMAT")
                .help("csv, tsv, json or ndjson (default: from the file extension)"),
        )
        .arg(
            Arg::new("header")
                .long("header")
                .value_name("MODE")
                .help("present (default), absent or auto"),
        )
        .arg(
            Arg::new("printer")
                .long("printer")
                .value_name("PRINTER")
                .help("Printer id or name (required when several are known)"),
        )
        .arg(
            Arg::new("copies")
                .long("copies")
                .value_name("N")
                .value_parser(value_parser!(u32))
                .help("Copies of every row, 1 to 1000 (default 1)"),
        )
        .arg(
            Arg::new("range")
                .long("range")
                .value_name("A-B")
                .help("Rows to print by row number, e.g. 5-20 or 5-"),
        )
        .arg(
            Arg::new("chunk-size")
                .long("chunk-size")
                .value_name("N")
                .value_parser(value_parser!(u32))
                .help("Rows per print job"),
        )
}

fn batch_command() -> Command {
    let plan = plan_args(
        Command::new("plan")
            .visible_alias("preview")
            .about("Check a data file against a template and show what would print"),
    )
    .arg(
        Arg::new("dry-run")
            .long("dry-run")
            .action(ArgAction::SetTrue)
            .help("Accepted for scripts; plan never writes the journal"),
    );
    let run = plan_args(
        Command::new("run")
            .visible_alias("start")
            .about("Plan and print a batch in this process"),
    )
    .arg(
        Arg::new("dry-run")
            .long("dry-run")
            .action(ArgAction::SetTrue)
            .help("Plan only; print nothing and write nothing"),
    )
    .arg(
        Arg::new("yes")
            .long("yes")
            .action(ArgAction::SetTrue)
            .help("Start without a prompt. The start is then unattended: it needs a driver that passed the hostile-value tests"),
    )
    .arg(
        Arg::new("wait")
            .long("wait")
            .action(ArgAction::SetTrue)
            .help("Accepted for scripts; a batch always runs to its end in this process"),
    )
    .arg(
        Arg::new("idempotency-key")
            .long("idempotency-key")
            .value_name("KEY")
            .help("Starting twice with the same key and data prints once"),
    )
    .arg(
        Arg::new("title")
            .long("title")
            .value_name("TEXT")
            .help("A title shown in lists"),
    );
    Command::new("batch")
        .about("Print one label per row of a data file")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("match")
                .about("Rank templates and saved presets for a data file")
                .arg(
                    Arg::new("file")
                        .value_name("FILE")
                        .required(true)
                        .value_parser(value_parser!(PathBuf)),
                )
                .arg(
                    Arg::new("template")
                        .long("template")
                        .value_name("ID_OR_PATH")
                        .help("Rank only this template"),
                )
                .arg(Arg::new("format").long("format").value_name("FORMAT"))
                .arg(Arg::new("header").long("header").value_name("MODE")),
        )
        .subcommand(
            Command::new("preset")
                .about("Saved mapping presets")
                .subcommand_required(true)
                .arg_required_else_help(true)
                .subcommand(Command::new("list").about("List presets"))
                .subcommand(
                    Command::new("show")
                        .about("Show one preset")
                        .arg(id_arg("id", "Preset id")),
                )
                .subcommand(
                    Command::new("save")
                        .about("Save a preset from a preset file")
                        .arg(
                            Arg::new("file")
                                .value_name("FILE")
                                .required(true)
                                .value_parser(value_parser!(PathBuf)),
                        )
                        .arg(
                            Arg::new("id")
                                .long("id")
                                .value_name("ID")
                                .help("Save under this id"),
                        )
                        .arg(
                            Arg::new("replace")
                                .long("replace")
                                .action(ArgAction::SetTrue)
                                .help("Replace an existing preset with the same id"),
                        ),
                )
                .subcommand(
                    Command::new("delete")
                        .about("Delete a preset")
                        .arg(id_arg("id", "Preset id")),
                ),
        )
        .subcommand(plan)
        .subcommand(run)
        .subcommand(
            Command::new("status")
                .about("Show a batch")
                .arg(id_arg("batch", "Batch id")),
        )
        .subcommand(
            Command::new("rows")
                .about("List the rows of a batch by row number")
                .arg(id_arg("batch", "Batch id"))
                .arg(
                    Arg::new("state")
                        .long("state")
                        .value_name("STATE")
                        .help("pending, queued, printing, printed, failed, skipped or interrupted"),
                )
                .arg(
                    Arg::new("limit")
                        .long("limit")
                        .value_name("N")
                        .value_parser(value_parser!(u32))
                        .help("At most N rows, 1 to 1000 (default 100)"),
                ),
        )
        .subcommand(Command::new("list").about("List batches that are not finished"))
        .subcommand(
            Command::new("pause")
                .about("Pause a batch")
                .arg(id_arg("batch", "Batch id")),
        )
        .subcommand(
            Command::new("resume")
                .about("Resume a paused batch and run it to its end")
                .arg(id_arg("batch", "Batch id")),
        )
        .subcommand(
            Command::new("release")
                .about("Release a pending batch and run it to its end")
                .arg(id_arg("batch", "Batch id")),
        )
        .subcommand(
            Command::new("cancel")
                .about("Cancel a batch")
                .arg(id_arg("batch", "Batch id")),
        )
        .subcommand(
            Command::new("retry")
                .about("Print the failed rows of a finished batch again")
                .arg(id_arg("batch", "Batch id"))
                .arg(
                    Arg::new("include-interrupted")
                        .long("include-interrupted")
                        .action(ArgAction::SetTrue)
                        .help("Also rows whose outcome is unknown; a label can print twice"),
                )
                .arg(
                    Arg::new("repin-now")
                        .long("repin-now")
                        .action(ArgAction::SetTrue)
                        .help("Use the current time instead of the batch's pinned time"),
                ),
        )
        .subcommand(
            Command::new("resolve")
                .about("Decide what to do with labels whose outcome is unknown")
                .arg(id_arg("batch", "Batch id"))
                .arg(
                    Arg::new("from")
                        .long("from")
                        .value_name("CHOICE")
                        .required(true)
                        .help("first-unconfirmed, label=N or skip"),
                ),
        )
        .subcommand(
            Command::new("delete")
                .about("Delete a finished batch and its stored files")
                .arg(id_arg("batch", "Batch id")),
        )
}

/// `--idempotency-key`, shared by the commands that change something through the daemon.
fn key_arg() -> Arg {
    Arg::new("idempotency-key")
        .long("idempotency-key")
        .value_name("KEY")
        .help("Repeat a call with the same key and it acts once (16 to 128 characters of letters, digits and . _ : -; generated when omitted)")
}

fn connection_arg(required: bool) -> Arg {
    Arg::new("name")
        .value_name("NAME")
        .required(required)
        .help("Connection name")
}

fn automation_command() -> Command {
    Command::new("automation")
        .about("The daemon's automation kill switch (talks to a running reyind)")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("pause")
                .about("Stop flows and webhook deliveries from printing")
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("resume")
                .about("Let flows and webhook deliveries print again (a person must type a confirmation at a terminal; there is no flag for it)")
                .arg(key_arg()),
        )
        .subcommand(Command::new("status").about("Show the automation state"))
}

fn hooks_command() -> Command {
    Command::new("hooks")
        .about("Inbound webhooks and their connections (talks to a running reyind)")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(Command::new("status").about("Listener, counters and queue depth per connection"))
        .subcommand(
            Command::new("check-secret")
                .about("Say whether the signing secret of a connection is readable (prints a count, never the value; the listener forgets its cached copy)")
                .arg(connection_arg(true)),
        )
        .subcommand(
            Command::new("deliveries")
                .about("List deliveries of a connection (metadata only: no body, no header)")
                .arg(connection_arg(true))
                .arg(
                    Arg::new("topic")
                        .long("topic")
                        .value_name("TOPIC")
                        .help("Only this topic"),
                )
                .arg(
                    Arg::new("state")
                        .long("state")
                        .value_name("STATE")
                        .action(ArgAction::Append)
                        .help("pending, handed_off, done, dropped or dropped_<reason>; repeatable"),
                )
                .arg(
                    Arg::new("limit")
                        .long("limit")
                        .value_name("N")
                        .value_parser(value_parser!(u32))
                        .help("At most N rows, 1 to 100 (default 50)"),
                )
                .arg(
                    Arg::new("cursor")
                        .long("cursor")
                        .value_name("CURSOR")
                        .help("The next-cursor of the previous page"),
                ),
        )
        .subcommand(
            Command::new("purge")
                .about("Clear stored delivery bodies; pending deliveries in them are dropped and will not print")
                .arg(connection_arg(false).help("Only this connection (default: all)"))
                .arg(
                    Arg::new("before")
                        .long("before")
                        .value_name("UNIX")
                        .value_parser(value_parser!(u64))
                        .help("Only deliveries received before this Unix time (default: now)"),
                )
                .arg(
                    Arg::new("yes")
                        .long("yes")
                        .action(ArgAction::SetTrue)
                        .help("Purge without asking (for scripts)"),
                )
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("poll")
                .about("Ask the poller of a connection for one run now")
                .arg(connection_arg(true))
                .arg(Arg::new("topic").value_name("TOPIC").required(true))
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("quarantine")
                .about("Stop a connection: its deliveries do not run")
                .arg(connection_arg(true))
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("release")
                .about("Release a connection from quarantine (a person must type a confirmation at a terminal; there is no flag for it)")
                .arg(connection_arg(true))
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("connections")
                .about("List the connections, or show one")
                .arg(connection_arg(false).help("Show only this connection"))
                .arg(
                    Arg::new("limit")
                        .long("limit")
                        .value_name("N")
                        .value_parser(value_parser!(u32))
                        .help("At most N connections, 1 to 100"),
                )
                .arg(
                    Arg::new("cursor")
                        .long("cursor")
                        .value_name("CURSOR")
                        .help("The next-cursor of the previous page"),
                ),
        )
}

fn inbox_command() -> Command {
    Command::new("inbox")
        .about("The inbox for files the service-user daemon reads (Linux, service mode)")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("put")
                .about("Copy a file into the inbox whole, mode 0660, under a random name; never replaces anything. Needs the service mode (--control-dir or REYIN_CONTROL_DIR) and prints the path")
                .arg(file_arg("The file to copy (a regular file of at most 64 MiB)")),
        )
}

fn flow_arg() -> Arg {
    Arg::new("flow")
        .value_name("FLOW")
        .required(true)
        .help("Flow id (its slug)")
}

fn run_arg() -> Arg {
    Arg::new("run")
        .value_name("RUN")
        .required(true)
        .help("Run id")
}

fn file_arg(help: &'static str) -> Arg {
    Arg::new("file")
        .value_name("FILE")
        .required(true)
        .value_parser(value_parser!(std::path::PathBuf))
        .help(help)
}

fn bind_arg(help: &'static str) -> Arg {
    Arg::new("bind")
        .long("bind")
        .value_name("KIND:ALIAS=NAME")
        .action(ArgAction::Append)
        .help(help)
}

fn page_args_flow(command: Command) -> Command {
    command
        .arg(
            Arg::new("limit")
                .long("limit")
                .value_name("N")
                .value_parser(value_parser!(u32))
                .help("At most N rows, 1 to 100"),
        )
        .arg(
            Arg::new("cursor")
                .long("cursor")
                .value_name("CURSOR")
                .help("The next-cursor of the previous page"),
        )
}

fn flow_command() -> Command {
    Command::new("flow")
        .about("Flows: import, approve, enable, run and follow them (talks to a running reyind)")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(page_args_flow(
            Command::new("list").about("List the flows"),
        ))
        .subcommand(
            Command::new("get")
                .about("Show a flow: state, capability summary and any held revision")
                .arg(flow_arg())
                .arg(bind_arg(
                    "With a held revision, show its summary as approval would store it with these bindings: connection:ALIAS=NAME, printer:ALIAS=ID, template:ALIAS=ID; repeatable",
                )),
        )
        .subcommand(
            Command::new("validate")
                .about("Check a flow file against the format and this host (the file is read here, at most 32 KiB)")
                .arg(file_arg("The flow file")),
        )
        .subcommand(
            Command::new("put")
                .about("Store a new revision of a flow; anything that is not a continuation of the stored revision is held until approved")
                .arg(file_arg("The flow file (at most 32 KiB)"))
                .arg(
                    Arg::new("expected-revision")
                        .long("expected-revision")
                        .value_name("N")
                        .value_parser(value_parser!(u32))
                        .help("The revision you are continuing"),
                )
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("import")
                .about("Check a flow file with its bindings and hold it; nothing is stored or runs until `flow approve`")
                .arg(file_arg("The flow file (at most 32 KiB)"))
                .arg(bind_arg(
                    "Bind a name the file uses: connection:ALIAS=NAME, printer:ALIAS=ID or template:ALIAS=ID; repeatable",
                ))
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("approve")
                .about("Approve a held revision after reading what it can do; it is then stored disabled (a person must type the flow id at a terminal; there is no flag for it)")
                .arg(flow_arg())
                .arg(bind_arg(
                    "The same bindings as an import: connection:ALIAS=NAME, printer:ALIAS=ID, template:ALIAS=ID; repeatable",
                ))
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("enable")
                .about("Enable an approved flow so triggers start it (a revision that was never approved is refused)")
                .arg(flow_arg())
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("disable")
                .about("Disable a flow")
                .arg(flow_arg())
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("export")
                .about("Write the stored flow as JSON (no bindings, no secrets)")
                .arg(flow_arg())
                .arg(
                    Arg::new("out")
                        .short('o')
                        .long("out")
                        .value_name("FILE")
                        .value_parser(value_parser!(std::path::PathBuf))
                        .help("Write to this new file (never replaces one) instead of standard output"),
                ),
        )
        .subcommand(
            Command::new("delete")
                .about("Delete a flow (type the flow id at a terminal, or pass --yes in a script)")
                .arg(flow_arg())
                .arg(
                    Arg::new("yes")
                        .long("yes")
                        .action(ArgAction::SetTrue)
                        .help("Delete without asking (for scripts)"),
                )
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("run")
                .about("Start a run of an enabled flow; a dry run unless --live is given")
                .arg(flow_arg())
                .arg(
                    Arg::new("dry")
                        .long("dry")
                        .action(ArgAction::SetTrue)
                        .conflicts_with("live")
                        .help("Do not send anything to a printer (the default)"),
                )
                .arg(
                    Arg::new("live")
                        .long("live")
                        .action(ArgAction::SetTrue)
                        .help("Print for real"),
                )
                .arg(
                    Arg::new("payload")
                        .long("payload")
                        .value_name("FILE")
                        .value_parser(value_parser!(std::path::PathBuf))
                        .help("A JSON object for the manual trigger (at most 16 KiB)"),
                )
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("status")
                .about("Show a run: state, steps and batches")
                .arg(run_arg())
                .arg(
                    Arg::new("since-seq")
                        .long("since-seq")
                        .value_name("N")
                        .value_parser(value_parser!(i64).range(0..))
                        .help("Say only whether the run changed since this seq"),
                ),
        )
        .subcommand(
            Command::new("confirm-run")
                .about("Let a run that is over a print cap continue (a person must type the run id at a terminal; there is no flag for it)")
                .arg(run_arg())
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("cancel")
                .about("Cancel a run, or end an interrupted run nobody can resume")
                .arg(run_arg())
                .arg(key_arg()),
        )
        .subcommand(
            Command::new("resolve")
                .about("Decide an interrupted run: retry its step (a label can print twice) or skip it (a person must type the run id at a terminal; there is no flag for it)")
                .arg(run_arg())
                .arg(
                    Arg::new("action")
                        .value_name("ACTION")
                        .required(true)
                        .value_parser(["retry", "skip"]),
                )
                .arg(key_arg()),
        )
        .subcommand(page_args_flow(
            Command::new("history")
                .about("List the runs of a flow (states and times; no payload)")
                .arg(flow_arg())
                .arg(
                    Arg::new("state")
                        .long("state")
                        .value_name("STATE")
                        .action(ArgAction::Append)
                        .help("Only runs in this state; repeatable"),
                ),
        ))
}
