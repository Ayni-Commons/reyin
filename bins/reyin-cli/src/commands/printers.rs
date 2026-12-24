//! Printer-facing commands: discover, status, print, jobs, job, settings,
//! calibrate and identify.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use serde_json::{Value, json};

use super::batch;
use crate::Global;
use crate::device;
use crate::output;
use crate::parse::{self, MediaChoice, invalid_document, usage};

/// `reyin discover`.
pub(crate) async fn discover(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let transport = sub.get_one::<String>("transport").map(String::as_str);
    let manager = device::manager(global, transport).await?;
    let timeout = match sub.get_one::<String>("timeout") {
        Some(text) => parse::parse_seconds(text, "--timeout")?,
        None => 5,
    };
    let printers = manager.discover(Duration::from_secs(timeout)).await?;
    if global.json {
        output::json_document(&json!({
            "printers": printers.iter().map(printer_json).collect::<Vec<_>>()
        }));
    } else if printers.is_empty() {
        outln!("no printers found");
    } else {
        for printer in &printers {
            outln!("{}\t{}\t{:?}", printer.id.0, printer.name, printer.state);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `reyin status [PRINTER]`.
pub(crate) async fn status(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let manager = device::manager(global, None).await?;
    let printers = device::ensure_printers(&manager).await?;
    if printers.is_empty() {
        return Ok(output::not_found(global.json));
    }
    let wanted = sub.get_one::<String>("printer").map(String::as_str);
    if let Some(wanted) = wanted {
        let Some(info) = device::select(&printers, Some(wanted)) else {
            return Ok(output::not_found(global.json));
        };
        // Said before the status is read: an unreachable printer returns its error from there.
        if !global.json {
            status_notes(global, &manager, &printers, Some(wanted)).await;
        }
        let printer = manager.printer(&info.id).await?;
        let status = printer.status().await?;
        let capabilities = printer.capabilities().await?;
        if global.json {
            output::json_document(&json!({
                "printer": printer_json(&info),
                "status": {
                    "state": serde_json::to_value(status.state).unwrap_or_default(),
                    "reasons": status.reasons.iter().map(|reason| serde_json::to_value(reason).unwrap_or_default()).collect::<Vec<_>>(),
                    "labels_printed": status.labels_printed,
                },
                "capabilities": capabilities_json(&capabilities),
            }));
        } else {
            outln!("{} {} {:?}", info.id.0, info.name, status.state);
        }
    } else if global.json {
        output::json_document(&json!({
            "printers": printers.iter().map(printer_json).collect::<Vec<_>>()
        }));
    } else {
        for printer in &printers {
            outln!("{}\t{}\t{:?}", printer.id.0, printer.name, printer.state);
        }
    }
    if wanted.is_none() && !global.json {
        status_notes(global, &manager, &printers, None).await;
    }
    Ok(ExitCode::SUCCESS)
}

/// The sentences `status` adds in its text output, on stderr so the lines scripts read stay as
/// they were: a printer Reyin refuses to connect to, and why each paused job waits.
async fn status_notes(
    global: &Global,
    manager: &reyin::Manager,
    printers: &[reyin::PrinterInfo],
    wanted: Option<&str>,
) {
    let shown: Vec<reyin::PrinterInfo> = match wanted {
        Some(wanted) => device::select(printers, Some(wanted)).into_iter().collect(),
        None => printers.to_vec(),
    };
    for printer in &shown {
        // With `--sim` no connection is made, so the port is not what the run is about. The
        // printer is named by its id: two printers of one profile share a name.
        if !global.sim && loopback_port_refused(&printer.address) {
            eprintln!("reyin: {}: {LOOPBACK_PORT_REFUSED}", printer.id.0);
        }
    }
    let filter = reyin::JobFilter {
        states: vec![reyin::JobState::Paused],
        ..Default::default()
    };
    let paused = manager.jobs(filter).await.unwrap_or_default();
    for job in paused
        .iter()
        .filter(|job| shown.iter().any(|printer| printer.id == job.printer))
    {
        eprintln!(
            "reyin: job {} is paused: {}",
            job.id.0,
            batch::pause_why(job.pause_reason.as_ref())
        );
    }
}

/// What Reyin refuses on a printer on this computer: a port that is not a printer port.
const LOOPBACK_PORT_REFUSED: &str = "this printer is on this computer at a port Reyin does not use for printers; it only connects there on 9100 to 9109, 515 and 631";

/// Whether the printer's address is on this computer at a port the transport refuses before it
/// connects (`reyin_channel::destination`), the same test it applies to what it dials. Only an
/// address written as a number is judged; a name is judged when the transport resolves it.
fn loopback_port_refused(address: &reyin::DeviceAddress) -> bool {
    use reyin_channel::destination::{LOOPBACK_PRINTER_PORTS, LocalKind, classify_local};
    if address.kind != reyin::TransportKind::Tcp {
        return false;
    }
    let text = address
        .address
        .strip_prefix("tcp:")
        .unwrap_or(&address.address);
    text.trim()
        .parse::<std::net::SocketAddr>()
        .is_ok_and(|place| {
            classify_local(place.ip()) == Some(LocalKind::Loopback)
                && !LOOPBACK_PRINTER_PORTS.contains(&place.port())
        })
}

/// The sentence that says why a `--wait`ed job stopped, when the job's own data does not: a
/// paused job's reason, or, for a failure with the internal code on such an address, the refusal
/// above as a fact about the printer. The internal code has other causes too, so the sentence
/// does not say the refusal is why the job failed.
fn stopped_note(job: &reyin::JobInfo, address: &reyin::DeviceAddress, sim: bool) -> Option<String> {
    match job.state {
        reyin::JobState::Paused => Some(format!(
            "job {} is paused: {}",
            job.id.0,
            batch::pause_why(job.pause_reason.as_ref())
        )),
        reyin::JobState::Failed
            if !sim
                && job.error == Some(reyin::ErrorCode::EInternal)
                && loopback_port_refused(address) =>
        {
            Some(format!(
                "job {} failed. Note that {LOOPBACK_PORT_REFUSED}",
                job.id.0
            ))
        }
        _ => None,
    }
}

/// `reyin print FILE...`.
pub(crate) async fn print(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    // Refuse a template that lacks its data before any device is touched.
    if sub.get_one::<PathBuf>("data").is_none()
        && !sub.get_flag("raw")
        && let Some(message) = missing_template_data(sub)?
    {
        return Ok(output::usage(global.json, &message));
    }
    let manager = device::manager(global, None).await?;
    let printers = device::ensure_printers(&manager).await?;
    let wanted = sub.get_one::<String>("printer").map(String::as_str);
    let Some(info) = device::select(&printers, wanted) else {
        return Ok(output::not_found(global.json));
    };
    let printer = manager.printer(&info.id).await?;
    let files: Vec<PathBuf> = sub
        .get_many::<PathBuf>("files")
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    if files.is_empty() {
        return Ok(output::usage(global.json, "print needs at least one file"));
    }
    for path in &files {
        if !path.exists() {
            return Ok(output::usage(
                global.json,
                &format!("file does not exist: {}", path.display()),
            ));
        }
    }
    let raw = sub.get_flag("raw");
    let data_path = sub.get_one::<PathBuf>("data");
    if raw && data_path.is_some() {
        return Ok(output::usage(
            global.json,
            "--raw prints printer commands and --data merges label documents; use one",
        ));
    }
    let mut options = reyin::PrintOptions::default();
    if let Some(copies) = sub.get_one::<u32>("copies") {
        if *copies == 0 {
            return Ok(output::usage(global.json, "--copies must be at least 1"));
        }
        options.copies = Some(*copies);
    }
    if let Some(darkness) = sub.get_one::<u8>("darkness") {
        options.darkness_pct = Some(*darkness);
    }
    if let Some(speed) = sub.get_one::<String>("speed") {
        options.speed_ips_x10 = Some(parse_speed(speed)?);
    }
    if let Some(mode) = sub.get_one::<String>("label-mode") {
        options.label_mode = Some(parse::parse_label_mode(mode)?);
    }
    if let Some(kind) = sub.get_one::<String>("dither") {
        options.dither = Some(parse::parse_dither(kind)?);
    }
    if let Some(mode) = sub.get_one::<String>("scaling") {
        options.scaling = Some(parse::parse_scaling(mode)?);
    }
    let (catalog, issues) = device::catalog(global);
    for issue in &issues {
        tracing::warn!(
            path = %issue.path.display(),
            message = %issue.message,
            "profile override skipped"
        );
    }
    let records = data_path
        .map(|path| parse::records_from_csv(path))
        .transpose()?;
    let mut media_set = false;
    if let Some(text) = sub.get_one::<String>("media") {
        match parse::parse_media_choice(text, &catalog)? {
            MediaChoice::Size(size) => options.media_size = Some(size),
            MediaChoice::Profile(profile) => {
                options.media_size = Some(profile.size);
                if let reyin::media::DpiChoice::Fixed(dpi) = profile.dpi {
                    options.resolution = Some(dpi);
                }
                printer
                    .set_media(reyin::Roll::Main, (*profile).clone())
                    .await?;
            }
        }
        media_set = true;
    }
    let raw_language = if raw {
        let profile = catalog.device(&info.profile_id).ok_or_else(|| {
            usage(format!(
                "--raw needs a known device profile to infer the language; {} is unknown",
                info.profile_id
            ))
        })?;
        Some(device::language_for_driver(&profile.driver))
    } else {
        None
    };
    let mut documents = Vec::with_capacity(files.len());
    let mut any_label = false;
    for path in &files {
        let label = read_label_document(path, records.is_some())?;
        any_label |= label.is_some();
        // Read every label's number cells now, so a bad cell stops the command before
        // any document is submitted.
        let data = match (&label, &records) {
            (Some(label), Some(records)) => parse::type_number_cells(records, &label.variables)?,
            _ => Vec::new(),
        };
        documents.push((path.clone(), label, data));
    }
    if !media_set {
        if raw {
            // Raw bytes are already encoded for the printer, so the geometry is
            // not used to write commands. Default it to the printer's current
            // stock (or its head width) so the core's option resolution has a
            // media size without requiring --media.
            let capabilities = printer.capabilities().await?;
            if let Some(media) = printer.active_media(reyin::Roll::Main).await {
                options.media_size = Some(media.size);
                if let reyin::media::DpiChoice::Fixed(dpi) = media.dpi {
                    options.resolution = Some(dpi);
                }
            } else {
                let dpi = options
                    .resolution
                    .or_else(|| capabilities.resolutions.first().copied())
                    .unwrap_or(reyin::Dpi::square(203));
                let length = capabilities.max_length.max(capabilities.min_length);
                options.media_size = Some(reyin::MediaSize {
                    width: capabilities.max_width.to_um(dpi.x),
                    length: Some(length),
                });
            }
        } else if records.is_none() && !any_label {
            // Images have no intrinsic media; PDF pages do.
            let all_pdf = files.iter().all(|path| {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
            });
            if !all_pdf {
                return Ok(output::usage(
                    global.json,
                    "print needs --media ID|WIDTHxLENGTH for image jobs",
                ));
            }
        }
    }
    let wait = sub.get_flag("wait");
    let hold = sub.get_flag("hold");
    if hold && wait {
        return Ok(output::usage(
            global.json,
            "--hold queues the job held; it cannot --wait for a terminal state (release it, then wait)",
        ));
    }
    let wait_timeout = match sub.get_one::<String>("timeout") {
        Some(_) if !wait => {
            return Ok(output::usage(
                global.json,
                "--timeout needs --wait: it bounds the wait, it does not schedule the job",
            ));
        }
        Some(text) => Some(Duration::from_secs(parse::parse_seconds(
            text,
            "--timeout",
        )?)),
        None => None,
    };
    let mut results: Vec<Value> = Vec::new();
    // Sentences for the text output only: why a job stopped, which the JSON carries as data.
    let mut notes: Vec<String> = Vec::new();
    let mut exit = ExitCode::SUCCESS;
    for (path, label, data) in documents {
        let document = if let Some(language) = raw_language.clone() {
            reyin::Document::File {
                format: Some(reyin::DocumentFormat::Raw(language)),
                path: path.clone(),
            }
        } else if let Some(label) = label {
            reyin::Document::Label {
                doc: Box::new(label),
                data,
            }
        } else {
            reyin::Document::File {
                format: None,
                path: path.clone(),
            }
        };
        let title = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("document")
            .to_string();
        let job = match printer
            .submit_with(reyin::SubmitRequest {
                document,
                options: options.clone(),
                title: title.clone(),
                origin: reyin::JobOrigin::Cli,
                hold,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .await
        {
            Ok(job) => job,
            Err(error) => {
                let code = output::code_for(&error.code);
                results.push(json!({
                    "file": title,
                    "error": {
                        "code": code,
                        "kind": format!("{:?}", error.code),
                        "message": error.message,
                    }
                }));
                exit = ExitCode::from(code);
                break;
            }
        };
        let id = job.id();
        if !wait {
            results.push(json!({
                "id": id.0.to_string(),
                "state": if hold { "held" } else { "submitted" },
                "options": options_json(&options),
            }));
            continue;
        }
        match wait_job(&job, wait_timeout).await? {
            WaitOutcome::Done(job_info) => {
                let code = finished_exit(job_info.state);
                notes.extend(stopped_note(&job_info, &info.address, global.sim));
                results.push(job_result(&job_info, &options));
                if code != 0 {
                    exit = ExitCode::from(code);
                    break;
                }
            }
            WaitOutcome::Paused(job_info) => {
                notes.extend(stopped_note(&job_info, &info.address, global.sim));
                results.push(job_result(&job_info, &options));
                exit = ExitCode::from(4);
                break;
            }
            WaitOutcome::Timeout(job_info) => {
                let mut value = job_info
                    .as_ref()
                    .map_or_else(|| json!({"id": id.0.to_string()}), job_json);
                value["state"] = json!("timeout");
                value["job_continues"] = json!(true);
                value["options"] = options_json(&options);
                results.push(value);
                exit = ExitCode::from(10);
                break;
            }
        }
    }
    if global.json {
        output::json_document(&Value::Array(results));
    } else {
        for value in &results {
            // A file whose job was refused has no id or state: say why instead.
            if let Some(message) = value["error"]["message"].as_str() {
                let file = value["file"].as_str().unwrap_or("document");
                eprintln!("reyin: {file}: {message}");
                continue;
            }
            outln!(
                "{}\t{}",
                value["id"].as_str().unwrap_or(""),
                value["state"].as_str().unwrap_or("")
            );
        }
        for note in &notes {
            eprintln!("reyin: {note}");
        }
    }
    Ok(exit)
}

/// A label file among the `print` files whose required variables have no value and no default.
///
/// Returns the message naming them, or `None` when every file can print without `--data`.
fn missing_template_data(sub: &ArgMatches) -> Result<Option<String>, reyin::Error> {
    for path in sub.get_many::<PathBuf>("files").into_iter().flatten() {
        // A file that does not exist is reported by the checks after the manager is built.
        if !path.exists() {
            continue;
        }
        let Some(label) = read_label_document(path, false)? else {
            continue;
        };
        let missing: Vec<&str> = label
            .variables
            .iter()
            .filter(|variable| variable.required && variable.default.is_none())
            .map(|variable| variable.key.as_str())
            .collect();
        if !missing.is_empty() {
            return Ok(Some(format!(
                "{} needs values for {}; give them with --data FILE.csv (one column per variable)",
                path.display(),
                missing.join(", ")
            )));
        }
    }
    Ok(None)
}

/// `reyin jobs`.
pub(crate) async fn jobs(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let manager = device::manager(global, None).await?;
    let printers = device::ensure_printers(&manager).await?;
    if printers.is_empty() {
        return Ok(output::not_found(global.json));
    }
    let wanted = sub.get_one::<String>("printer").map(String::as_str);
    let mut filter = reyin::JobFilter::default();
    if !sub.get_flag("all") {
        filter.states = vec![
            reyin::JobState::Pending,
            reyin::JobState::Processing,
            reyin::JobState::Paused,
            reyin::JobState::Reconnecting,
            reyin::JobState::Held,
        ];
    }
    if let Some(wanted) = wanted {
        let Some(info) = device::select(&printers, Some(wanted)) else {
            return Ok(output::not_found(global.json));
        };
        filter.printer = Some(info.id);
    }
    let jobs = manager.jobs(filter).await?;
    if global.json {
        output::json_document(&Value::Array(jobs.iter().map(job_json).collect()));
    } else {
        for job in &jobs {
            outln!(
                "{}\t{}\t{:?}\t{}",
                job.id.0,
                job.printer.0,
                job.state,
                job.title
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `reyin job show|cancel|resume|hold|release`.
pub(crate) async fn job(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let manager = device::manager(global, None).await?;
    let _ = device::ensure_printers(&manager).await?;
    let Some((action, args)) = sub.subcommand() else {
        return Ok(output::usage(global.json, "job needs an action"));
    };
    let id = args
        .get_one::<String>("id")
        .map(String::as_str)
        .unwrap_or("");
    let jobs = manager.jobs(reyin::JobFilter::default()).await?;
    let Some(info) = jobs.iter().find(|job| job.id.0.to_string() == id) else {
        return Ok(output::not_found(global.json));
    };
    let handle = manager.job(&info.id).await?;
    match action {
        "show" => {
            let info = handle.info().await?;
            if global.json {
                output::json_document(&job_json(&info));
            } else {
                outln!("{}\t{:?}\t{}", info.id.0, info.state, info.title);
            }
        }
        "cancel" => handle.cancel().await?,
        "hold" => handle.hold().await?,
        "release" => handle.release().await?,
        "resume" => handle.resume(reyin::ResumeFrom::FirstUnconfirmed).await?,
        _ => return Ok(output::usage(global.json, "unknown job action")),
    }
    if action != "show" {
        if global.json {
            output::json_document(
                &json!({"id": info.id.0.to_string(), "action": action, "ok": true}),
            );
        } else {
            outln!("{} {}", action, info.id.0);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `reyin settings PRINTER`.
pub(crate) async fn settings(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let manager = device::manager(global, None).await?;
    let printers = device::ensure_printers(&manager).await?;
    let wanted = sub.get_one::<String>("printer").map(String::as_str);
    let Some(info) = device::select(&printers, wanted) else {
        return Ok(output::not_found(global.json));
    };
    let printer = manager.printer(&info.id).await?;
    let capabilities = printer.capabilities().await?;
    let mut options = reyin::PrintOptions::default();
    if let Some(darkness) = sub.get_one::<u8>("darkness") {
        options.darkness_pct = Some(*darkness);
    }
    if let Some(speed) = sub.get_one::<f32>("speed") {
        options.speed_ips_x10 = Some(speed_to_x10(*speed)?);
    }
    if let Some(offset) = sub.get_one::<i32>("tear-offset") {
        options.tear_offset = Some(reyin::Um::from_mm(*offset));
    }
    if let Some(tracking) = sub.get_one::<String>("tracking") {
        options.media_tracking = Some(parse::parse_tracking(tracking)?);
    }
    let (catalog, issues) = device::catalog(global);
    for issue in &issues {
        tracing::warn!(
            path = %issue.path.display(),
            message = %issue.message,
            "profile override skipped"
        );
    }
    let mut media_set = false;
    if let Some(text) = sub.get_one::<String>("media") {
        match parse::parse_media_choice(text, &catalog)? {
            MediaChoice::Size(size) => options.media_size = Some(size),
            MediaChoice::Profile(profile) => {
                options.media_size = Some(profile.size);
                if let reyin::media::DpiChoice::Fixed(dpi) = profile.dpi {
                    options.resolution = Some(dpi);
                }
                printer
                    .set_media(reyin::Roll::Main, (*profile).clone())
                    .await?;
            }
        }
        media_set = true;
    }
    let apply = options.darkness_pct.is_some()
        || options.speed_ips_x10.is_some()
        || options.tear_offset.is_some()
        || options.media_tracking.is_some()
        || media_set;
    if apply {
        // The core resolves a complete option set, so a settings application
        // needs a media size. Prefer the assigned stock, then the head width
        // with a 4 in length as the settings-only placeholder (documented in
        // the crate spec's open risks).
        if options.media_size.is_none()
            && let Some(media) = printer.active_media(reyin::Roll::Main).await
        {
            options.media_size = Some(media.size);
        }
        if options.media_size.is_none() {
            let dpi = capabilities
                .resolutions
                .first()
                .copied()
                .unwrap_or(reyin::Dpi::square(203));
            let four_inches = reyin::Um::from_inches_f(4.0);
            let length =
                if (capabilities.min_length..=capabilities.max_length).contains(&four_inches) {
                    four_inches
                } else {
                    capabilities.min_length
                };
            options.media_size = Some(reyin::MediaSize {
                width: capabilities.max_width.to_um(dpi.x),
                length: Some(length),
            });
        }
        printer.apply_settings(&options).await?;
    }
    if global.json {
        output::json_document(&json!({
            "printer": printer_json(&info),
            "capabilities": capabilities_json(&capabilities),
            "applied": {
                "darkness_pct": options.darkness_pct,
                "speed_ips_x10": options.speed_ips_x10,
                "tear_offset_um": options.tear_offset.map(|um| um.0),
                "media_tracking": options.media_tracking.map(|tracking| serde_json::to_value(tracking).unwrap_or_default()),
                "media": options.media_size.map(|size| json!({
                    "width_um": size.width.0,
                    "length_um": size.length.map(|length| length.0),
                })),
            },
        }));
    } else {
        outln!("{}", info.id.0);
        if let Some(darkness) = options.darkness_pct {
            outln!("darkness\t{darkness}");
        }
        if let Some(speed) = options.speed_ips_x10 {
            outln!("speed\t{:.1} ips", f32::from(speed) / 10.0);
        }
        if let Some(offset) = options.tear_offset {
            outln!("tear-offset\t{} um", offset.0);
        }
        if let Some(tracking) = options.media_tracking {
            outln!("tracking\t{tracking:?}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `reyin calibrate PRINTER`.
pub(crate) async fn calibrate(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let manager = device::manager(global, None).await?;
    let printers = device::ensure_printers(&manager).await?;
    let wanted = sub.get_one::<String>("printer").map(String::as_str);
    let Some(info) = device::select(&printers, wanted) else {
        return Ok(output::not_found(global.json));
    };
    let printer = manager.printer(&info.id).await?;
    let adjustment = printer.calibrate().await?;
    if global.json {
        output::json_document(&json!({
            "printer": info.id.0,
            "tear_offset_um": adjustment.map(|um| um.0),
        }));
    } else {
        outln!("calibrated {}", info.id.0);
    }
    Ok(ExitCode::SUCCESS)
}

/// `reyin add --transport tcp --address HOST:PORT --profile PROFILE`.
pub(crate) async fn add(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    // Same validation as 'setup apply': empty values and bare USB/BT/BLE/sim
    // addresses are usage errors before anything is written, and an unknown
    // profile is a usage error rather than a journal mutation.
    let profile = sub.get_one::<String>("profile").expect("required").trim();
    let address = sub.get_one::<String>("address").expect("required").trim();
    let transport = sub.get_one::<String>("transport").expect("required");
    if profile.is_empty() {
        return Err(usage("--profile must not be empty"));
    }
    if address.is_empty() {
        return Err(usage("--address must not be empty"));
    }
    let Some(kinds) = parse::parse_transport(transport)? else {
        return Err(usage("--transport must name one transport kind"));
    };
    let Some(kind) = kinds.first().cloned() else {
        return Err(usage("--transport must name one transport kind"));
    };
    let prefix = match kind {
        reyin::TransportKind::Usb => Some("usb:"),
        reyin::TransportKind::Sim => Some("sim:"),
        reyin::TransportKind::BtClassic => Some("bt:"),
        reyin::TransportKind::Ble => Some("ble:"),
        reyin::TransportKind::Tcp => None,
    };
    if let Some(prefix) = prefix
        && !address.starts_with(prefix)
    {
        return Err(usage(format!(
            "--address for {transport} must be the exact address printed by 'reyin setup inspect' (it starts with {prefix:?})"
        )));
    }
    if device::catalog(global).0.device(profile).is_none() {
        return Err(usage(format!("no such profile: {profile}")));
    }
    let manager = device::journal_manager(global).await?;
    let info = manager
        .add_manual(
            reyin::DeviceAddress {
                kind,
                address: address.to_owned(),
            },
            profile,
        )
        .await?;
    if global.json {
        output::json_document(&json!({
            "applied": true,
            "printer": crate::commands::setup::setup_printer_json(&info),
        }));
    } else {
        outln!("added {} ({})", info.id.0, info.name);
    }
    Ok(ExitCode::SUCCESS)
}

/// `reyin forget PRINTER`.
pub(crate) async fn forget(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    // Journal-only: a destructive command must not discover/journal new printers.
    let manager = device::journal_manager(global).await?;
    let printers = manager.printers().await;
    let wanted = sub.get_one::<String>("printer").map(String::as_str);
    let Some(info) = device::select(&printers, wanted) else {
        return Ok(output::not_found(global.json));
    };
    manager.forget(&info.id).await?;
    if global.json {
        output::json_document(&json!({"forgotten": info.id.0}));
    } else {
        outln!("forgot {}", info.id.0);
    }
    Ok(ExitCode::SUCCESS)
}

/// `reyin identify PRINTER`.
pub(crate) async fn identify(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let manager = device::manager(global, None).await?;
    let printers = device::ensure_printers(&manager).await?;
    let wanted = sub.get_one::<String>("printer").map(String::as_str);
    let Some(info) = device::select(&printers, wanted) else {
        return Ok(output::not_found(global.json));
    };
    let printer = manager.printer(&info.id).await?;
    printer.identify().await?;
    if global.json {
        output::json_document(&json!({"printer": info.id.0, "identified": true}));
    } else {
        outln!("identified {}", info.id.0);
    }
    Ok(ExitCode::SUCCESS)
}

/// Parse `--speed` inches per second into tenths of an inch per second.
fn parse_speed(text: &str) -> Result<u16, reyin::Error> {
    let speed: f32 = text
        .trim()
        .parse()
        .map_err(|_| usage(format!("invalid --speed {text:?}")))?;
    speed_to_x10(speed).map_err(|_| usage(format!("invalid --speed {text:?}")))
}

/// Convert inches per second to the wire's tenths, with the CLI's range check.
fn speed_to_x10(speed: f32) -> Result<u16, reyin::Error> {
    if !speed.is_finite() || speed <= 0.0 || speed > 65.0 {
        return Err(usage(
            "print speed must be greater than 0 and at most 65 ips",
        ));
    }
    Ok((speed * 10.0).round().clamp(1.0, f32::from(u16::MAX)) as u16)
}

/// Read a label document for `print`.
///
/// `.rylabel`/`.rytemplate`/`.json` files must parse as label documents; when
/// `--data` is given every file must be a label document. Other files are left to
/// the core's format detection.
fn read_label_document(
    path: &Path,
    required: bool,
) -> Result<Option<reyin::LabelDocument>, reyin::Error> {
    let label_extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("rylabel")
                || ext.eq_ignore_ascii_case("rytemplate")
                || ext.eq_ignore_ascii_case("json")
        });
    if !label_extension && !required {
        return Ok(None);
    }
    let bytes = parse::read_bounded(path, "label document")?;
    let document = reyin::LabelDocument::from_json_slice(&bytes).map_err(|_| {
        invalid_document(format!(
            "{} is not a label document (expected .rylabel JSON)",
            path.display()
        ))
    })?;
    Ok(Some(document))
}

/// A printer as JSON.
pub(crate) fn printer_json(info: &reyin::PrinterInfo) -> Value {
    json!({
        "id": info.id.0,
        "name": info.name,
        "profile": info.profile_id,
        "state": serde_json::to_value(info.state).unwrap_or_default(),
        "needs_setup": info.needs_setup,
    })
}

/// A finished/submitted print result: the job snapshot plus the options the CLI
/// sent (unset fields omitted), so scripts and tests can confirm flag handling.
fn job_result(info: &reyin::JobInfo, options: &reyin::PrintOptions) -> Value {
    let mut value = job_json(info);
    value["options"] = options_json(options);
    value
}

/// The requested print options as JSON with unset fields omitted.
fn options_json(options: &reyin::PrintOptions) -> Value {
    let mut value = serde_json::to_value(options).unwrap_or_else(|_| json!({}));
    if let Value::Object(map) = &mut value {
        map.retain(|_, field| !field.is_null());
    }
    value
}

/// A job as JSON.
pub(crate) fn job_json(info: &reyin::JobInfo) -> Value {
    let mut value = json!({
        "id": info.id.0.to_string(),
        "printer": info.printer.0,
        "state": serde_json::to_value(info.state).unwrap_or_default(),
        "title": info.title,
        "labels_total": info.labels_total,
        "labels_sent": info.labels_sent,
        "labels_confirmed": info.labels_confirmed,
    });
    if let Some(error) = info.error {
        value["error"] = json!({
            "code": output::code_for(&error),
            "kind": format!("{error:?}"),
        });
    }
    if let Some(reason) = &info.pause_reason {
        value["pause_reason"] = serde_json::to_value(reason).unwrap_or_default();
    }
    value
}

/// Printer capabilities as JSON.
pub(crate) fn capabilities_json(capabilities: &reyin::Capabilities) -> Value {
    json!({
        "max_width_dots": capabilities.max_width.0,
        "min_length_um": capabilities.min_length.0,
        "max_length_um": capabilities.max_length.0,
        "label_modes": capabilities.label_modes.iter().map(|mode| serde_json::to_value(mode).unwrap_or_default()).collect::<Vec<_>>(),
        "media_tracking": capabilities.media_tracking.iter().map(|tracking| serde_json::to_value(tracking).unwrap_or_default()).collect::<Vec<_>>(),
        "darkness_pct": {
            "min": capabilities.darkness_pct.min,
            "max": capabilities.darkness_pct.max,
            "default": capabilities.darkness_pct.default,
        },
        "speed_ips_x10": {
            "min": capabilities.speed_ips_x10.min,
            "max": capabilities.speed_ips_x10.max,
            "default": capabilities.speed_ips_x10.default,
        },
    })
}

/// The exit code for a terminal `--wait` state: 3 for failed or canceled jobs.
fn finished_exit(state: reyin::JobState) -> u8 {
    if state == reyin::JobState::Failed || state == reyin::JobState::Canceled {
        3
    } else {
        0
    }
}

enum WaitOutcome {
    Done(reyin::JobInfo),
    Paused(reyin::JobInfo),
    Timeout(Option<reyin::JobInfo>),
}

/// Poll a job until it is terminal, paused, or the optional timeout expires.
async fn wait_job(
    job: &reyin::Job,
    timeout: Option<Duration>,
) -> Result<WaitOutcome, reyin::Error> {
    let deadline = match timeout {
        Some(limit) => Some(wait_deadline(limit)?),
        None => None,
    };
    loop {
        if let Ok(info) = job.info().await {
            if info.state.is_terminal() {
                return Ok(WaitOutcome::Done(info));
            }
            if info.state == reyin::JobState::Paused {
                return Ok(WaitOutcome::Paused(info));
            }
        }
        if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
            return Ok(WaitOutcome::Timeout(job.info().await.ok()));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The deadline for a wait, failing closed instead of panicking on overflow.
fn wait_deadline(limit: Duration) -> Result<tokio::time::Instant, reyin::Error> {
    tokio::time::Instant::now()
        .checked_add(limit)
        .ok_or_else(|| usage("the wait deadline is out of range"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_wait_maps_failed_and_canceled_jobs_to_exit_three() {
        // A healthy simulator run cannot reach a failed/canceled job with
        // --wait (simulator faults produce pause or reconnect), so the exit-3
        // classification of a terminal state is pinned here.
        assert_eq!(finished_exit(reyin::JobState::Failed), 3);
        assert_eq!(finished_exit(reyin::JobState::Canceled), 3);
        for state in [
            reyin::JobState::Completed,
            reyin::JobState::Pending,
            reyin::JobState::Processing,
        ] {
            assert_eq!(finished_exit(state), 0);
        }
    }

    #[test]
    fn huge_wait_deadlines_fail_instead_of_panicking() {
        assert!(wait_deadline(Duration::from_secs(u64::MAX)).is_err());
        assert!(wait_deadline(Duration::from_secs(60)).is_ok());
    }

    #[test]
    fn speed_is_converted_to_tenths_of_an_inch_per_second() {
        assert_eq!(parse_speed("4").unwrap(), 40);
        assert_eq!(parse_speed("4.5").unwrap(), 45);
        assert!(parse_speed("0").is_err());
        assert!(parse_speed("100").is_err());
        assert!(parse_speed("fast").is_err());
    }

    #[test]
    fn speed_to_x10_rejects_invalid_and_rounds() {
        assert!(speed_to_x10(-1.0).is_err());
        assert!(speed_to_x10(f32::NAN).is_err());
        assert!(speed_to_x10(f32::INFINITY).is_err());
        assert!(speed_to_x10(66.0).is_err());
        assert_eq!(speed_to_x10(0.4).unwrap(), 4);
        assert_eq!(speed_to_x10(65.0).unwrap(), 650);
    }

    #[test]
    fn printer_json_includes_identity_and_state() {
        let info = reyin::PrinterInfo {
            id: reyin::PrinterId("a".to_string()),
            name: "Alpha".to_string(),
            profile_id: "test".to_string(),
            address: reyin_model::transport::DeviceAddress {
                kind: reyin_model::transport::TransportKind::Sim,
                address: "sim".to_string(),
            },
            state: reyin::PrinterState::Idle,
            needs_setup: true,
            last_seen: None,
        };
        let json = printer_json(&info);
        assert_eq!(json["id"].as_str(), Some("a"));
        assert_eq!(json["name"].as_str(), Some("Alpha"));
        assert_eq!(json["profile"].as_str(), Some("test"));
        assert_eq!(json["needs_setup"].as_bool(), Some(true));
    }

    #[test]
    fn capabilities_json_reports_limits_and_ranges() {
        let caps = reyin::Capabilities {
            resolutions: vec![reyin::Dpi::square(203)],
            max_width: reyin::Dots(384),
            min_length: reyin::Um(1),
            max_length: reyin::Um(50_000),
            label_modes: vec![reyin::LabelMode::TearOff],
            media_tracking: vec![reyin::MediaTracking::Gap],
            print_methods: vec![],
            darkness_pct: reyin::IntRange {
                min: 0,
                max: 100,
                default: 50,
            },
            speed_ips_x10: reyin::IntRange {
                min: 1,
                max: 100,
                default: 40,
            },
            tear_offset: None,
            media_offset: None,
            rolls: vec![],
            features: reyin::Features::CONTINUOUS,
            bidirectional: false,
        };
        let json = capabilities_json(&caps);
        assert_eq!(json["max_width_dots"].as_u64(), Some(384));
        assert_eq!(json["min_length_um"].as_u64(), Some(1));
        assert_eq!(json["max_length_um"].as_u64(), Some(50_000));
        assert_eq!(json["darkness_pct"]["default"].as_u64(), Some(50));
        assert_eq!(json["speed_ips_x10"]["default"].as_u64(), Some(40));
    }

    #[test]
    fn options_json_omits_unset_fields() {
        assert_eq!(options_json(&reyin::PrintOptions::default()), json!({}));
        let opts = reyin::PrintOptions {
            copies: Some(2),
            ..Default::default()
        };
        let value = options_json(&opts);
        assert_eq!(value["copies"].as_u64(), Some(2));
    }

    #[test]
    fn job_json_includes_counts_and_state() {
        let info = reyin::JobInfo {
            id: reyin::JobId::new(),
            printer: reyin::PrinterId("p".to_string()),
            state: reyin::JobState::Completed,
            pause_reason: None,
            title: "label".to_string(),
            origin: reyin::JobOrigin::Cli,
            labels_total: Some(5),
            labels_sent: 5,
            labels_confirmed: 5,
            error: None,
            created: time::OffsetDateTime::now_utc(),
            updated: time::OffsetDateTime::now_utc(),
        };
        let json = job_json(&info);
        assert_eq!(json["printer"].as_str(), Some("p"));
        assert_eq!(json["title"].as_str(), Some("label"));
        assert_eq!(json["labels_total"].as_u64(), Some(5));
        assert_eq!(json["labels_sent"].as_u64(), Some(5));
        assert!(json.get("error").is_none());
    }

    fn job(state: reyin::JobState, error: Option<reyin::ErrorCode>) -> reyin::JobInfo {
        reyin::JobInfo {
            id: reyin::JobId::new(),
            printer: reyin::PrinterId("p".to_string()),
            state,
            pause_reason: Some(reyin::PauseReason::Offline),
            title: "label".to_string(),
            origin: reyin::JobOrigin::Cli,
            labels_total: Some(1),
            labels_sent: 0,
            labels_confirmed: 0,
            error,
            created: time::OffsetDateTime::now_utc(),
            updated: time::OffsetDateTime::now_utc(),
        }
    }

    fn tcp(address: &str) -> reyin::DeviceAddress {
        reyin::DeviceAddress {
            kind: reyin::TransportKind::Tcp,
            address: address.to_owned(),
        }
    }

    #[test]
    fn the_refusal_sentence_names_the_ports_the_transport_allows() {
        use reyin_channel::destination::LOOPBACK_PRINTER_PORTS;
        // The sentence is written out; this keeps it equal to the list it describes.
        assert_eq!(
            LOOPBACK_PRINTER_PORTS[..10],
            (9100..=9109).collect::<Vec<u16>>()[..]
        );
        assert_eq!(LOOPBACK_PRINTER_PORTS[10..], [515, 631]);
        assert!(LOOPBACK_PORT_REFUSED.contains("9100 to 9109, 515 and 631"));
    }

    #[test]
    fn only_a_numeric_loopback_address_on_another_port_is_refused() {
        for (address, refused) in [
            ("tcp:127.0.0.1:19102", true),
            ("127.0.0.1:80", true),
            ("tcp:[::1]:5432", true),
            ("tcp:127.0.0.1:9100", false),
            ("tcp:127.0.0.1:9109", false),
            ("tcp:127.0.0.1:515", false),
            ("tcp:[::1]:631", false),
            ("tcp:10.0.0.5:8080", false),
            ("tcp:printer.local:80", false),
            ("tcp:127.0.0.1", false),
        ] {
            assert_eq!(loopback_port_refused(&tcp(address)), refused, "{address}");
        }
        let usb = reyin::DeviceAddress {
            kind: reyin::TransportKind::Usb,
            address: "127.0.0.1:80".to_owned(),
        };
        assert!(!loopback_port_refused(&usb));
    }

    #[test]
    fn a_stopped_job_is_explained_only_when_the_program_knows_why() {
        let refused = tcp("tcp:127.0.0.1:19102");
        let paused = stopped_note(&job(reyin::JobState::Paused, None), &refused, false).unwrap();
        assert!(
            paused.ends_with("is paused: the printer could not be reached"),
            "{paused}"
        );
        let failed = job(reyin::JobState::Failed, Some(reyin::ErrorCode::EInternal));
        assert!(
            stopped_note(&failed, &refused, false)
                .unwrap()
                .contains("9100 to 9109")
        );
        // Under `--sim` nothing is dialled, so the refusal is not mentioned.
        assert_eq!(stopped_note(&failed, &refused, true), None);
        // A failure that is not the internal code, or on an address that is allowed, says nothing:
        // the refusal is not the reason.
        let other = job(
            reyin::JobState::Failed,
            Some(reyin::ErrorCode::EInvalidDocument),
        );
        assert_eq!(stopped_note(&other, &refused, false), None);
        assert_eq!(
            stopped_note(&failed, &tcp("tcp:127.0.0.1:9100"), false),
            None
        );
        assert_eq!(
            stopped_note(&job(reyin::JobState::Completed, None), &refused, false),
            None
        );
    }
}
