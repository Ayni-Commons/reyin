//! Content commands: render, qr, profile and template.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::ArgMatches;
use reyin::qr::{Ecc, FitRequest, FitResult, QrMatrix, RasterRegion, Severity};
use reyin_model::capabilities::IntRange;
use reyin_model::options::{OptionViolation, PrintMethod};
use serde_json::{Value, json};

use crate::Global;
use crate::device;
use crate::fsutil;
use crate::output;
use crate::parse::{self, internal, invalid_document, usage};

/// The maximum QR raster side the `--check` verifier will build, in dots.
const MAX_QR_RASTER_DOTS: u32 = 20_000;

/// The largest QR label area the command renders, in dots per side. Bounds both
/// the verification raster and the exported PNG so a typo cannot allocate
/// gigabytes.
const MAX_QR_AREA_DOTS: u32 = 8_192;

// ---------------------------------------------------------------------------
// render
// ---------------------------------------------------------------------------

/// `reyin render FILE.rylabel --out OUT.png`.
pub(crate) async fn render(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let path = sub
        .get_one::<PathBuf>("file")
        .ok_or_else(|| usage("render needs a label document"))?;
    let bytes = parse::read_bounded(path, "label document")?;
    let document = reyin::LabelDocument::from_json_slice(&bytes).map_err(|_| {
        invalid_document(format!(
            "{} is not a label document (expected .rylabel JSON)",
            path.display()
        ))
    })?;
    let records = match sub.get_one::<PathBuf>("data") {
        Some(data) => {
            parse::type_number_cells(&parse::records_from_csv(data)?, &document.variables)?
        }
        None => vec![serde_json::Map::new()],
    };
    let (dpi, head_width, media_size, capabilities, language) =
        render_target(global, sub, &document).await?;
    let media = reyin::MediaProfile {
        schema_version: 1,
        id: reyin::ProfileId("cli-render".to_string()),
        name: "render".to_string(),
        kind: document.media.kind,
        size: media_size,
        gap_or_mark: None,
        labels_across: 1,
        column_gap: reyin::Um(0),
        corner_radius: reyin::Um(0),
        margins: document.margins,
        dpi: reyin::media::DpiChoice::UsePrinter,
        options: reyin::PrintOptions::default(),
        pinned_printer: None,
        vendor_code: None,
    };
    let resolved = reyin::PrintOptions {
        media_size: Some(media_size),
        resolution: Some(dpi),
        ..reyin::PrintOptions::default()
    }
    .resolve(&capabilities)
    .map_err(|violations| usage(describe_violations(&violations)))?;
    let target = reyin::render::DeviceTarget {
        dpi,
        head_width: reyin::Dots(head_width),
        feed_rotation: reyin::Rotation::R0,
        media,
        language,
        options: resolved,
    };
    let engine = reyin::templates::Engine::new();
    let mut context = reyin::templates::RenderContext::fixed();
    context.now = match sub.get_one::<String>("now") {
        Some(value) => {
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
                .map_err(|_| {
                    usage(format!(
                        "--now must be an RFC 3339 date-time, got {value:?}"
                    ))
                })?
        }
        None => time::OffsetDateTime::now_utc(),
    };
    let outcome = engine
        .resolve_records(&document, &records, &mut context)
        .map_err(|error| invalid_document(format!("cannot resolve {}: {error}", path.display())))?;
    let mut labels = Vec::with_capacity(outcome.outcomes.len());
    let mut failures = Vec::new();
    for record in outcome.outcomes {
        match record.result {
            Ok(label) => labels.push(label),
            Err(error) => {
                // Report every bad row; the good rows still render.
                eprintln!("record {}: {error}", record.index + 1);
                failures.push((record.index + 1, error.to_string()));
            }
        }
    }
    if labels.is_empty() {
        return Err(invalid_document(
            "the data file has no data rows to render (a header row alone produces no pages, and a data row may have failed to resolve)",
        ));
    }
    let renderer = reyin::render::Renderer::new(reyin::render::FontSet::bundled());
    let across = usize::from(document.repeat.map(|repeat| repeat.across).unwrap_or(1)).max(1);
    let out = sub
        .get_one::<PathBuf>("out")
        .ok_or_else(|| usage("render needs --out OUT.png"))?;
    let mut pages: Vec<Value> = Vec::new();
    for (index, chunk) in labels.chunks(across).enumerate() {
        let page: Vec<reyin::LabelDocument> =
            chunk.iter().map(|label| label.document.clone()).collect();
        let layout = renderer
            .layout_merge(&page, &reyin::render::NoAssets, &target, context.now)
            .map_err(|error| {
                invalid_document(format!("cannot render {}: {error}", path.display()))
            })?;
        let png = renderer
            .preview_png(
                &layout,
                reyin::render::PreviewOptions {
                    scale: 1,
                    guides: false,
                    show_unprintable: false,
                },
            )
            .map_err(|error| internal(format!("cannot rasterize page {}: {error}", index + 1)))?;
        let page_path = parse::page_path(out, index);
        write_file(&page_path, &png)?;
        pages.push(json!({
            "out": page_path.display().to_string(),
            "width_dots": layout.page.width.0,
            "length_dots": layout.page.length.0,
            "dpi": [layout.page.dpi.x, layout.page.dpi.y],
            "warnings": layout.warnings.iter().map(|warning| format!("{warning:?}")).collect::<Vec<_>>(),
        }));
    }
    if global.json {
        let mut document = json!({"pages": pages});
        if !failures.is_empty() {
            document["failed_records"] = json!(
                failures
                    .iter()
                    .map(|(record, error)| json!({"record": record, "error": error}))
                    .collect::<Vec<_>>()
            );
        }
        output::json_document(&document);
    } else {
        for page in &pages {
            outln!("{}", page["out"].as_str().unwrap_or(""));
            if let Some(warnings) = page["warnings"].as_array() {
                for warning in warnings {
                    eprintln!("warning: {}", warning.as_str().unwrap_or(""));
                }
            }
        }
    }
    if failures.is_empty() {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

/// Resolve the render device target from the printer or explicit flags.
async fn render_target(
    global: &Global,
    sub: &ArgMatches,
    document: &reyin::LabelDocument,
) -> Result<
    (
        reyin::Dpi,
        u32,
        reyin::MediaSize,
        reyin::Capabilities,
        reyin::Language,
    ),
    reyin::Error,
> {
    let explicit_dpi = sub.get_one::<u16>("dpi").copied();
    let explicit_width = sub
        .get_one::<String>("width")
        .map(|text| parse::parse_length(text))
        .transpose()?;
    let explicit_length = sub
        .get_one::<String>("length")
        .map(|text| parse::parse_length(text))
        .transpose()?;
    if let Some(wanted) = sub.get_one::<String>("printer").map(String::as_str) {
        let manager = device::manager(global, None).await?;
        let printers = device::ensure_printers(&manager).await?;
        let Some(info) = device::select(&printers, Some(wanted)) else {
            return Err(reyin::Error::new(
                reyin::ErrorCode::EPrinterNotFound,
                "printer not found",
            ));
        };
        let printer = manager.printer(&info.id).await?;
        let capabilities = printer.capabilities().await?;
        let dpi = explicit_dpi
            .map(reyin::Dpi::square)
            .or_else(|| capabilities.resolutions.first().copied())
            .or_else(|| fixed_dpi(document))
            .unwrap_or(reyin::Dpi::square(203));
        let media_size = reyin::MediaSize {
            width: explicit_width.unwrap_or(document.media.size.width),
            length: explicit_length.or(document.media.size.length),
        };
        let (catalog, _) = device::catalog(global);
        let language = device::language_for_profile(&catalog, &info.profile_id)
            .unwrap_or(reyin::Language::Zpl);
        return Ok((
            dpi,
            capabilities.max_width.0,
            media_size,
            capabilities,
            language,
        ));
    }
    let dpi = explicit_dpi
        .map(reyin::Dpi::square)
        .or_else(|| fixed_dpi(document))
        .unwrap_or(reyin::Dpi::square(203));
    if dpi.x == 0 || dpi.y == 0 {
        return Err(usage("--dpi must be positive"));
    }
    let media_size = reyin::MediaSize {
        width: explicit_width.unwrap_or(document.media.size.width),
        length: explicit_length.or(document.media.size.length),
    };
    let head_width = media_size.width.to_dots(dpi.x).0;
    let capabilities = synthetic_capabilities(dpi, head_width, media_size.length);
    Ok((
        dpi,
        head_width,
        media_size,
        capabilities,
        reyin::Language::Zpl,
    ))
}

/// The document's own fixed resolution, if it declares one.
fn fixed_dpi(document: &reyin::LabelDocument) -> Option<reyin::Dpi> {
    match document.media.dpi {
        reyin::media::DpiChoice::Fixed(dpi) => Some(dpi),
        reyin::media::DpiChoice::UsePrinter => None,
    }
}

/// Capabilities for a hypothetical device described by the render flags.
fn synthetic_capabilities(
    dpi: reyin::Dpi,
    head_width: u32,
    length: Option<reyin::Um>,
) -> reyin::Capabilities {
    reyin::Capabilities {
        resolutions: vec![dpi],
        max_width: reyin::Dots(head_width.max(1)),
        min_length: reyin::Um(1),
        max_length: length.unwrap_or(reyin::Um(1_000_000)),
        label_modes: vec![reyin::LabelMode::TearOff],
        media_tracking: vec![reyin::MediaTracking::Gap, reyin::MediaTracking::Continuous],
        print_methods: vec![PrintMethod::DirectThermal],
        darkness_pct: IntRange {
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
        rolls: Vec::new(),
        features: reyin::Features::CONTINUOUS,
        bidirectional: false,
    }
}

fn describe_violations(violations: &[OptionViolation]) -> String {
    format!(
        "invalid render target: {}",
        violations
            .iter()
            .map(|violation| format!(
                "{}: {} (allowed: {})",
                violation.field, violation.value, violation.allowed
            ))
            .collect::<Vec<_>>()
            .join("; ")
    )
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), reyin::Error> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| internal(format!("cannot create {}: {error}", parent.display())))?;
    }
    std::fs::write(path, bytes)
        .map_err(|error| internal(format!("cannot write {}: {error}", path.display())))
}

// ---------------------------------------------------------------------------
// qr
// ---------------------------------------------------------------------------

/// `reyin qr FORMAT [FIELDS…]`.
pub(crate) fn qr(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let format = sub
        .get_one::<String>("format")
        .map(String::as_str)
        .unwrap_or("text")
        .to_ascii_lowercase();
    let fields: Vec<String> = sub
        .get_many::<String>("fields")
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let payload = parse::parse_qr_payload(&format, &fields)?;
    let issues = payload.validate();
    let errors: Vec<String> = issues
        .iter()
        .filter(|issue| issue.severity == Severity::Error)
        .map(|issue| format!("{}: {}", issue.field, issue.message))
        .collect();
    if !errors.is_empty() {
        return Err(usage(format!("invalid qr payload: {}", errors.join("; "))));
    }
    let size_text = sub.get_one::<String>("size").map_or("25mm", String::as_str);
    let size = parse::parse_length(size_text)?;
    let dpi = sub.get_one::<u16>("dpi").copied().unwrap_or(203);
    if dpi == 0 {
        return Err(usage("--dpi must be positive"));
    }
    let ecc = match sub.get_one::<String>("ecc") {
        Some(text) => parse::parse_ecc(text)?,
        None => Ecc::M,
    };
    let encoded = payload
        .encode()
        .map_err(|error| usage(format!("cannot encode qr payload: {error}")))?;
    let dots = size.to_dots(dpi);
    if dots.0 == 0 || dots.0 > MAX_QR_AREA_DOTS {
        return Err(usage(format!(
            "--size gives {} dots per side at {dpi} dpi; a qr area is limited to {MAX_QR_AREA_DOTS} dots",
            dots.0
        )));
    }
    let request = FitRequest {
        payload: encoded.clone(),
        ecc_min: ecc,
        area: (dots, dots),
        dpi: reyin::Dpi::square(dpi),
        min_module: reyin::Um(400), // QR_MIN_MODULE_UM: phones cannot read smaller modules
        version: None,
        logo: None,
        structured: Some(payload.clone()),
    };
    let (version, module_dots, module_um, symbol, used_ecc) = match reyin::qr::fit(&request) {
        FitResult::Fits {
            version,
            module_dots,
            module_um,
            symbol,
            ecc: used,
            ..
        } => (version, module_dots, module_um, symbol, used),
        other => {
            return Err(reyin::Error::new(
                reyin::ErrorCode::EQrDoesNotFit,
                describe_fit(&other),
            ));
        }
    };
    let mut checked = false;
    if sub.get_flag("check") {
        verify_symbol(&symbol, module_dots, &encoded)?;
        checked = true;
    }
    let mut out = None;
    if let Some(path) = sub.get_one::<PathBuf>("out") {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("");
        let bytes = if extension.eq_ignore_ascii_case("svg") {
            reyin::qr::to_svg(&symbol, module_dots as f32, 4).into_bytes()
        } else if extension.eq_ignore_ascii_case("png") {
            reyin::qr::to_png(&symbol, dpi, module_um)
                .map_err(|error| internal(format!("cannot encode qr png: {error}")))?
        } else {
            return Err(usage("--out must end in .svg or .png"));
        };
        write_file(path, &bytes)?;
        out = Some(path.display().to_string());
    }
    let mut warnings: Vec<String> = issues
        .iter()
        .filter(|issue| issue.severity == Severity::Warning)
        .map(|issue| format!("{}: {}", issue.field, issue.message))
        .collect();
    if used_ecc == Ecc::L || used_ecc < ecc {
        warnings.push(format!(
            "ecc: the symbol uses error correction {} (asked for {}); it may not scan, especially from a thermal printer",
            ecc_name(used_ecc),
            ecc_name(ecc)
        ));
    }
    if global.json {
        output::json_document(&json!({
            "format": format,
            "version": version,
            "ecc": ecc_name(used_ecc),
            "module_dots": module_dots,
            "module_um": module_um.0,
            "size_um": size.0,
            "dpi": dpi,
            "checked": checked,
            "out": out,
            "warnings": warnings,
        }));
    } else {
        outln!(
            "qr {} v{} ecc {} {} dots/module at {} dpi",
            format,
            version,
            ecc_name(used_ecc),
            module_dots,
            dpi
        );
        if let Some(out) = &out {
            outln!("wrote {out}");
        }
        for warning in &warnings {
            eprintln!("warning: {warning}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn ecc_name(ecc: Ecc) -> &'static str {
    match ecc {
        Ecc::L => "L",
        Ecc::M => "M",
        Ecc::Q => "Q",
        Ecc::H => "H",
    }
}

fn describe_fit(result: &FitResult) -> String {
    let (headline, suggestions) = match result {
        FitResult::FitsOnlyAtL { suggestions } => (
            String::from("qr fits only at a lower error correction"),
            suggestions,
        ),
        FitResult::TooLarge {
            bytes_over,
            suggestions,
        } => (
            if *bytes_over == 0 {
                String::from("qr does not fit in this area at any error correction level")
            } else {
                format!(
                    "qr does not fit at any error correction level ({bytes_over} bytes over capacity)"
                )
            },
            suggestions,
        ),
        FitResult::Fits { .. } => return "qr fits".to_string(),
    };
    let mut message = headline;
    if !suggestions.is_empty() {
        message.push_str("; suggestions: ");
        message.push_str(
            &suggestions
                .iter()
                .map(|suggestion| format!("{suggestion:?}"))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    message
}

/// Render the symbol at `module_dots` into a packed 1-bit region and verify it.
fn verify_symbol(
    symbol: &QrMatrix,
    module_dots: u32,
    expected: &reyin::qr::EncodedPayload,
) -> Result<(), reyin::Error> {
    let modules = u32::from(symbol.size());
    let quiet = 4u32;
    let side = modules
        .checked_add(quiet * 2)
        .and_then(|total| total.checked_mul(module_dots))
        .ok_or_else(|| usage("qr symbol geometry overflows"))?;
    if side == 0 || side > MAX_QR_RASTER_DOTS {
        return Err(usage(format!(
            "qr symbol is {side} dots wide; --check supports at most {MAX_QR_RASTER_DOTS}"
        )));
    }
    let stride = side.div_ceil(8) as usize;
    let mut data = vec![0u8; stride * side as usize];
    for y in 0..modules {
        for x in 0..modules {
            if !symbol.module(x, y) {
                continue;
            }
            for dy in 0..module_dots {
                let row = ((quiet + y) * module_dots + dy) as usize * stride;
                for dx in 0..module_dots {
                    let dot = (quiet + x) * module_dots + dx;
                    data[row + (dot / 8) as usize] |= 0x80 >> (dot % 8);
                }
            }
        }
    }
    let region = RasterRegion {
        width: reyin::Dots(side),
        height: reyin::Dots(side),
        stride,
        data: &data,
    };
    reyin::qr::verify(&region, expected).map_err(|failure| {
        reyin::Error::new(
            reyin::ErrorCode::EQrVerifyFailed,
            format!("qr verification failed: {failure:?}"),
        )
    })
}

// ---------------------------------------------------------------------------
// profile
// ---------------------------------------------------------------------------

/// `reyin profile list|show|validate|import|export`.
pub(crate) fn profile(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let Some((action, args)) = sub.subcommand() else {
        return Ok(output::usage(global.json, "profile needs an action"));
    };
    let (catalog, mut load_issues) = device::catalog(global);
    let profiles_directory = global.data_dir.join("profiles");
    load_issues.extend(staging_leftovers(&profiles_directory));
    match action {
        "list" => {
            let devices: Vec<Value> = catalog.devices().map(device_summary).collect::<Vec<_>>();
            let media: Vec<Value> = catalog.media().map(media_summary).collect::<Vec<_>>();
            if global.json {
                output::json_document(&json!({
                    "devices": devices,
                    "media": media,
                    "issues": issues_json(&load_issues),
                }));
            } else if args.get_flag("media") {
                for issue in &load_issues {
                    eprintln!("warning: {}: {}", issue.path.display(), issue.message);
                }
                for media in catalog.media() {
                    outln!(
                        "{}\t{}\t{:.1}x{:.1} mm",
                        media.id.0,
                        media.name,
                        f64::from(media.size.width.0) / 1000.0,
                        media
                            .size
                            .length
                            .map_or(0.0, |length| f64::from(length.0) / 1000.0)
                    );
                }
            } else {
                for issue in &load_issues {
                    eprintln!("warning: {}: {}", issue.path.display(), issue.message);
                }
                for device in catalog.devices() {
                    outln!(
                        "{}\t{} {}\t{}",
                        device.id,
                        device.vendor,
                        device.model,
                        device.driver
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "show" => {
            let id = args
                .get_one::<String>("id")
                .map(String::as_str)
                .unwrap_or("");
            let media = args.get_flag("media");
            let value = profile_value(&catalog, id, media)?;
            print_profile(global, &value);
            Ok(ExitCode::SUCCESS)
        }
        "validate" => {
            let paths: Vec<PathBuf> = args
                .get_many::<PathBuf>("paths")
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            let mut issues = Vec::new();
            for path in &paths {
                issues.extend(validate_path(path)?);
            }
            report_issues(global, &issues)
        }
        "import" => import_profile(global, args),
        "export" => export_profile(global, args, &catalog),
        _ => Ok(output::usage(global.json, "unknown profile action")),
    }
}

fn device_summary(device: &reyin_profiles::DeviceProfile) -> Value {
    json!({
        "id": device.id,
        "vendor": device.vendor,
        "model": device.model,
        "driver": device.driver,
        "label_modes": device.label_modes.iter().map(|mode| serde_json::to_value(mode).unwrap_or_default()).collect::<Vec<_>>(),
    })
}

fn media_summary(media: &reyin_profiles::MediaProfile) -> Value {
    json!({
        "id": media.id.0,
        "name": media.name,
        "width_um": media.size.width.0,
        "length_um": media.size.length.map(|length| length.0),
        "vendor_code": media.vendor_code,
    })
}

fn issues_json(issues: &[reyin_profiles::ProfileIssue]) -> Vec<Value> {
    issues
        .iter()
        .map(|issue| {
            json!({
                "path": issue.path.display().to_string(),
                "message": issue.message,
            })
        })
        .collect()
}

fn profile_value(
    catalog: &reyin_profiles::Catalog,
    id: &str,
    media: bool,
) -> Result<Value, reyin::Error> {
    if !media && let Some(device) = catalog.device(id) {
        return serde_json::to_value(device)
            .map_err(|error| internal(format!("cannot serialize profile: {error}")));
    }
    if let Some(profile) = catalog.media().find(|profile| profile.id.0 == id) {
        return serde_json::to_value(profile)
            .map_err(|error| internal(format!("cannot serialize profile: {error}")));
    }
    Err(usage(format!("unknown profile {id:?}")))
}

fn print_profile(global: &Global, value: &Value) {
    if global.json {
        output::json_document(value);
    } else {
        outln!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_default()
        );
    }
}

/// Validate one file by validating its directory and keeping only its issues.
fn validate_path(path: &Path) -> Result<Vec<reyin_profiles::ProfileIssue>, reyin::Error> {
    if path.is_dir() {
        let mut issues = reyin_profiles::validate_directory(path);
        issues.extend(staging_leftovers(path));
        return Ok(issues);
    }
    if !path.is_file() {
        return Err(usage(format!("{} does not exist", path.display())));
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    if !extension.eq_ignore_ascii_case("toml") && !extension.eq_ignore_ascii_case("json") {
        return Err(usage(format!(
            "{} is not a .toml device profile or .json media catalog",
            path.display()
        )));
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let target = match path.file_name() {
        Some(name) => parent.join(name),
        None => path.to_path_buf(),
    };
    Ok(reyin_profiles::validate_directory(parent)
        .into_iter()
        .filter(|issue| issue.path == target)
        .collect())
}

fn report_issues(
    global: &Global,
    issues: &[reyin_profiles::ProfileIssue],
) -> Result<ExitCode, reyin::Error> {
    let ok = issues.is_empty();
    if global.json {
        output::json_document(&json!({"ok": ok, "issues": issues_json(issues)}));
    } else {
        for issue in issues {
            eprintln!("{}: {}", issue.path.display(), issue.message);
        }
        if ok {
            outln!("ok");
        }
    }
    Ok(if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn import_profile(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let file = args
        .get_one::<PathBuf>("file")
        .ok_or_else(|| usage("profile import needs a file"))?;
    if !file.is_file() {
        return Err(usage(format!("{} does not exist", file.display())));
    }
    // The catalog loader only reads lowercase .toml/.json extensions, so the
    // destination name is normalized to the lowercase form.
    let extension = file
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if extension != "toml" && extension != "json" {
        return Err(usage(
            "profile import accepts a .toml device profile or a .json media catalog",
        ));
    }
    // The catalog loader caps files at 1 MiB; reject an oversized import before
    // copying it into the override directory.
    let size = std::fs::metadata(file)
        .map_err(|error| internal(format!("cannot inspect {}: {error}", file.display())))?
        .len();
    if size > 1024 * 1024 {
        return Err(usage("a profile file is at most 1 MiB"));
    }
    let bytes = std::fs::read(file)
        .map_err(|error| internal(format!("cannot read {}: {error}", file.display())))?;
    let ids = imported_ids(&bytes, &extension);

    let directory = global.data_dir.join("profiles");
    std::fs::create_dir_all(&directory)
        .map_err(|error| internal(format!("cannot create {}: {error}", directory.display())))?;
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| usage("profile import needs a file name"))?;
    let destination = directory.join(format!("{stem}.{extension}"));

    // Validate a staging copy outside the catalog directory: a file left behind
    // by an interrupted import can never be loaded as an override, and staging
    // files cannot influence duplicate detection. Each import gets its own
    // staging subdirectory, so a stale one from a crashed import is never
    // validated against a later import.
    let staging_root = global.data_dir.join("profile-import");
    fsutil::create_private_dir(&staging_root)?;
    let staging_dir = staging_root.join(staging_dir_name());
    fsutil::create_private_dir(&staging_dir)?;
    let staging = staging_dir.join(format!("profile.{extension}"));
    if let Err(error) = std::fs::write(&staging, &bytes) {
        cleanup_staging(&staging, &staging_dir, &staging_root);
        return Err(internal(format!(
            "cannot stage {}: {error}",
            file.display()
        )));
    }
    let staging_issues: Vec<reyin_profiles::ProfileIssue> =
        reyin_profiles::validate_directory(&staging_dir)
            .into_iter()
            .map(|issue| reyin_profiles::ProfileIssue {
                path: file.clone(),
                message: issue.message,
            })
            .collect();
    if !staging_issues.is_empty() {
        cleanup_staging(&staging, &staging_dir, &staging_root);
        return report_issues(global, &staging_issues);
    }

    let previous = match std::fs::read(&destination) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            cleanup_staging(&staging, &staging_dir, &staging_root);
            return Err(internal(format!(
                "cannot read {}: {error}",
                destination.display()
            )));
        }
    };
    if let Err(error) = install_staged(&staging, &destination) {
        cleanup_staging(&staging, &staging_dir, &staging_root);
        restore_import(&destination, previous.as_deref());
        return Err(internal(format!(
            "cannot install {}: {error}",
            destination.display()
        )));
    }
    // Re-validate the directory, but scope duplicate detection to the ids this
    // file introduces: a pre-existing duplicate elsewhere in the override
    // directory must not block an unrelated import (the directory as a whole is
    // still reported by `profile validate` and `profile list`).
    let issues: Vec<reyin_profiles::ProfileIssue> = reyin_profiles::validate_directory(&directory)
        .into_iter()
        .filter(|issue| issue.path == destination || is_duplicate_for(issue, &ids))
        .collect();
    if !issues.is_empty() {
        cleanup_staging(&staging, &staging_dir, &staging_root);
        restore_import(&destination, previous.as_deref());
        return report_issues(global, &issues);
    }
    cleanup_staging(&staging, &staging_dir, &staging_root);
    if global.json {
        output::json_document(&json!({
            "imported": destination.display().to_string(),
            "ok": true,
        }));
    } else {
        outln!("imported {}", destination.display());
    }
    Ok(ExitCode::SUCCESS)
}

/// The profile ids a catalog file declares, when it parses.
///
/// A file the loader will reject yields an empty list and the loader's own
/// issue (mapped back to the source path) explains why.
fn imported_ids(bytes: &[u8], extension: &str) -> Vec<String> {
    if extension == "toml" {
        std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| toml::from_str::<reyin_profiles::DeviceProfile>(text).ok())
            .map(|profile| vec![profile.id])
            .unwrap_or_default()
    } else {
        serde_json::from_slice::<Vec<reyin_profiles::MediaProfile>>(bytes)
            .map(|profiles| profiles.into_iter().map(|profile| profile.id.0).collect())
            .unwrap_or_default()
    }
}

/// A unique per-import staging directory name.
fn staging_dir_name() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

/// Remove a staging file, its per-import directory and an empty staging root
/// (best effort; a crashed import can only leave an inert subdirectory).
fn cleanup_staging(staging: &Path, staging_dir: &Path, staging_root: &Path) {
    let _ = std::fs::remove_file(staging);
    let _ = std::fs::remove_dir(staging_dir);
    let _ = std::fs::remove_dir(staging_root);
}

/// Install a staged profile.
///
/// Unix renames over the destination atomically, which closes the window where
/// the destination does not exist. Windows rename does not overwrite, so the
/// destination is removed first (the previous bytes are already in memory for a
/// rollback).
fn install_staged(staging: &Path, destination: &Path) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        std::fs::rename(staging, destination)
    }
    #[cfg(not(unix))]
    {
        if destination.exists() {
            let _ = std::fs::remove_file(destination);
        }
        std::fs::rename(staging, destination)
    }
}

/// Whether an issue is a duplicate-id finding for one of the imported ids.
///
/// With no parsed ids (the loader rejected the file) any duplicate is treated as
/// blocking, which fails closed.
fn is_duplicate_for(issue: &reyin_profiles::ProfileIssue, ids: &[String]) -> bool {
    if !issue.message.starts_with("duplicate ") {
        return false;
    }
    if ids.is_empty() {
        return true;
    }
    ids.iter()
        .any(|id| issue.message.contains(&format!("`{id}`")))
}

/// Staging files from an interrupted older import that still sit inside the
/// catalog directory. The current importer stages outside it; these are
/// surfaced by `profile list`/`profile validate` so they can be removed.
fn staging_leftovers(directory: &Path) -> Vec<reyin_profiles::ProfileIssue> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(".import-")
                && matches!(
                    entry
                        .path()
                        .extension()
                        .and_then(|extension| extension.to_str()),
                    Some("toml" | "json")
                )
        })
        .map(|entry| reyin_profiles::ProfileIssue {
            path: entry.path(),
            message: "stale profile-import staging file left by an interrupted import; remove it"
                .to_string(),
        })
        .collect()
}

/// Put `destination` back the way it was after a rejected import.
fn restore_import(destination: &Path, previous: Option<&[u8]>) {
    match previous {
        Some(bytes) => {
            let _ = std::fs::write(destination, bytes);
        }
        None => {
            let _ = std::fs::remove_file(destination);
        }
    }
}
fn export_profile(
    global: &Global,
    args: &ArgMatches,
    catalog: &reyin_profiles::Catalog,
) -> Result<ExitCode, reyin::Error> {
    let id = args
        .get_one::<String>("id")
        .map(String::as_str)
        .unwrap_or("");
    let media = args.get_flag("media");
    // The exported file must be importable: a device profile is the catalog's
    // TOML format, a media profile is a one-element JSON-array catalog. `value`
    // is the JSON view used for `--json` inspection; `text` is the on-disk
    // format written by `--out` (and by the plain stdout path).
    let (value, text) = if !media {
        if let Some(device) = catalog.device(id) {
            let value = serde_json::to_value(device)
                .map_err(|error| internal(format!("cannot serialize profile: {error}")))?;
            let text = toml::to_string(device)
                .map_err(|error| internal(format!("cannot serialize profile: {error}")))?;
            (value, text)
        } else {
            let value = media_value(catalog, id)?;
            let text = serde_json::to_string(&value)
                .map_err(|error| internal(format!("cannot serialize profile: {error}")))?;
            (value, text)
        }
    } else {
        let value = media_value(catalog, id)?;
        let text = serde_json::to_string(&value)
            .map_err(|error| internal(format!("cannot serialize profile: {error}")))?;
        (value, text)
    };
    if let Some(path) = args.get_one::<PathBuf>("out") {
        write_file(path, format!("{text}\n").as_bytes())?;
        if global.json {
            output::json_document(&json!({"out": path.display().to_string()}));
        } else {
            outln!("wrote {}", path.display());
        }
    } else if global.json {
        output::json_document(&value);
    } else {
        outln!("{text}");
    }
    Ok(ExitCode::SUCCESS)
}

fn media_value(catalog: &reyin_profiles::Catalog, id: &str) -> Result<Value, reyin::Error> {
    let profile = catalog
        .media()
        .find(|profile| profile.id.0 == id)
        .ok_or_else(|| usage(format!("unknown media profile {id:?}")))?;
    // Media catalogs are JSON arrays, so the export is re-importable.
    serde_json::to_value([profile])
        .map_err(|error| internal(format!("cannot serialize media profile: {error}")))
}

// ---------------------------------------------------------------------------
// template
// ---------------------------------------------------------------------------

/// `reyin template list|show|new`.
pub(crate) fn template(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let Some((action, args)) = sub.subcommand() else {
        return Ok(output::usage(global.json, "template needs an action"));
    };
    match action {
        "list" => {
            let templates: Vec<Value> = reyin::templates::builtin::list()
                .iter()
                .map(|info| {
                    json!({
                        "id": info.id,
                        "name": info.name,
                        "description": info.description,
                        "width_um": info.size.width.0,
                        "length_um": info.size.length.map(|length| length.0),
                        "kind": serde_json::to_value(info.kind).unwrap_or_default(),
                    })
                })
                .collect();
            if global.json {
                output::json_document(&json!({"templates": templates}));
            } else {
                for info in reyin::templates::builtin::list() {
                    outln!(
                        "{}\t{}\t{:.1}x{:.1} mm",
                        info.id,
                        info.name,
                        f64::from(info.size.width.0) / 1000.0,
                        info.size
                            .length
                            .map_or(0.0, |length| f64::from(length.0) / 1000.0)
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "show" => {
            let id = args
                .get_one::<String>("id")
                .map(String::as_str)
                .unwrap_or("");
            let document = reyin::templates::builtin::get(id)
                .ok_or_else(|| usage(format!("unknown built-in template {id:?}")))?;
            print_document(global, &document)?;
            Ok(ExitCode::SUCCESS)
        }
        "new" => new_template(global, args),
        _ => Ok(output::usage(global.json, "unknown template action")),
    }
}

fn new_template(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let source = args
        .get_one::<String>("from")
        .map(String::as_str)
        .unwrap_or("");
    let mut document = if source.starts_with("builtin:") {
        reyin::templates::builtin::get(source)
            .ok_or_else(|| usage(format!("unknown built-in template {source:?}")))?
    } else {
        let path = PathBuf::from(source);
        let bytes = parse::read_bounded(&path, "label document")?;
        reyin::LabelDocument::from_json_slice(&bytes).map_err(|_| {
            invalid_document(format!(
                "{} is not a label document (expected .rylabel JSON)",
                path.display()
            ))
        })?
    };
    let now = time::OffsetDateTime::now_utc();
    document.id = reyin::DocumentId::new();
    document.meta.created = now;
    document.meta.modified = now;
    if let Some(path) = args.get_one::<PathBuf>("out") {
        let text = serde_json::to_string(&document)
            .map_err(|error| internal(format!("cannot serialize document: {error}")))?;
        write_file(path, format!("{text}\n").as_bytes())?;
        if global.json {
            output::json_document(&json!({"out": path.display().to_string()}));
        } else {
            outln!("wrote {}", path.display());
        }
        return Ok(ExitCode::SUCCESS);
    }
    print_document(global, &document)?;
    Ok(ExitCode::SUCCESS)
}

fn print_document(global: &Global, document: &reyin::LabelDocument) -> Result<(), reyin::Error> {
    let value = serde_json::to_value(document)
        .map_err(|error| internal(format!("cannot serialize document: {error}")))?;
    if global.json {
        output::json_document(&value);
    } else {
        outln!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_default()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecc_name_maps_each_level() {
        assert_eq!(ecc_name(Ecc::M), "M");
        assert_eq!(ecc_name(Ecc::Q), "Q");
        assert_eq!(ecc_name(Ecc::H), "H");
    }

    #[test]
    fn staging_dir_name_is_pid_prefixed() {
        let name = staging_dir_name();
        let pid = std::process::id().to_string();
        assert!(name.starts_with(&format!("{pid}-")));
    }

    #[test]
    fn imported_ids_rejects_malformed_input() {
        assert!(imported_ids(b"not a toml profile", "toml").is_empty());
        assert!(imported_ids(b"not json either", "json").is_empty());
    }

    #[test]
    fn is_duplicate_for_fails_closed_without_ids() {
        let issue = reyin_profiles::ProfileIssue {
            path: std::path::PathBuf::new(),
            message: "duplicate `abc`".to_string(),
        };
        assert!(is_duplicate_for(&issue, &[]));
        assert!(!is_duplicate_for(&issue, &["other".to_string()]));
        assert!(is_duplicate_for(&issue, &["abc".to_string()]));
    }

    #[test]
    fn describe_fit_reports_each_outcome() {
        assert_eq!(
            describe_fit(&FitResult::TooLarge {
                bytes_over: 0,
                suggestions: vec![]
            }),
            "qr does not fit in this area at any error correction level"
        );
        assert_eq!(
            describe_fit(&FitResult::TooLarge {
                bytes_over: 5,
                suggestions: vec![]
            }),
            "qr does not fit at any error correction level (5 bytes over capacity)"
        );
        assert_eq!(
            describe_fit(&FitResult::TooLarge {
                bytes_over: 1,
                suggestions: vec![reyin::qr::Suggestion::HigherDpi(300)],
            }),
            "qr does not fit at any error correction level (1 bytes over capacity); suggestions: HigherDpi(300)"
        );
    }

    #[test]
    fn describe_violations_lists_each_field() {
        let v = |field: &'static str, value: &str, allowed: &str| OptionViolation {
            field: field.into(),
            value: value.to_string(),
            allowed: allowed.to_string(),
            suggestion: None,
        };
        assert_eq!(
            describe_violations(&[v("darkness", "200", "0..=100")]),
            "invalid render target: darkness: 200 (allowed: 0..=100)"
        );
        assert_eq!(
            describe_violations(&[v("darkness", "200", "0..=100"), v("speed", "99", "0..=65")]),
            "invalid render target: darkness: 200 (allowed: 0..=100); speed: 99 (allowed: 0..=65)"
        );
        assert_eq!(describe_violations(&[]), "invalid render target: ");
    }

    #[test]
    fn issues_json_maps_path_and_message() {
        let issues = vec![
            reyin_profiles::ProfileIssue {
                path: std::path::PathBuf::from("a.toml"),
                message: "bad width".to_string(),
            },
            reyin_profiles::ProfileIssue {
                path: std::path::PathBuf::from("b.toml"),
                message: "bad height".to_string(),
            },
        ];
        let json = issues_json(&issues);
        assert_eq!(json.len(), 2);
        assert_eq!(json[0]["path"].as_str(), Some("a.toml"));
        assert_eq!(json[0]["message"].as_str(), Some("bad width"));
        assert_eq!(json[1]["path"].as_str(), Some("b.toml"));
    }

    #[test]
    fn synthetic_capabilities_fills_sane_defaults() {
        let caps = synthetic_capabilities(reyin::Dpi::square(203), 384, Some(reyin::Um(50_000)));
        assert_eq!(caps.resolutions, vec![reyin::Dpi::square(203)]);
        assert_eq!(caps.max_width, reyin::Dots(384));
        assert_eq!(caps.min_length, reyin::Um(1));
        assert_eq!(caps.max_length, reyin::Um(50_000));
        assert_eq!(caps.label_modes, vec![reyin::LabelMode::TearOff]);
        assert_eq!(caps.media_tracking.len(), 2);
        assert_eq!(caps.darkness_pct.default, 50);
        assert_eq!(caps.speed_ips_x10.default, 40);
        assert!(!caps.bidirectional);
        let auto = synthetic_capabilities(reyin::Dpi::square(203), 384, None);
        assert_eq!(auto.max_length, reyin::Um(1_000_000));
    }
}
