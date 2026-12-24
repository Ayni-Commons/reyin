//! `reyin batch`: print one label per row of a data file, in this process.
//!
//! Everything here runs in the command's own process over the data directory (the batch
//! journal is core's), never through the daemon. When a running daemon or another command
//! holds the data directory, the command stops with a documented message (exit 2).
//!
//! Untrusted input: the data file, its path, its headers and every cell value come from
//! somebody else. They are size-bounded by the reader, opened as a regular file, and never
//! printed unescaped: every such string goes through [`crate::safe`] first. Reports name rows
//! by number and error code only.
//!
//! The start rules (BAT-78) live in [`crate::origin`]: `batch run` builds a user-started
//! origin only after a typed confirmation on a terminal; `--yes`, a missing terminal and every
//! other command here are unattended.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use reyin::LabelDocument;
use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPlan, BatchSpec, BatchState, CorePlanHost,
    CoreRunnerHost, CoreStore, InvalidRow, LocalUser, PlanOrigin, ResumeFrom, RetryOptions,
    RetryScope, RowCounts, Runner, RunnerHost, RunnerSetup, RunnerStore, TemplateRef, plan_batch,
};
use reyin_core::Manager;
use reyin_core::batch_log::{RowFilter, RowState as LogRowState};
use reyin_data::{
    Band, Budget, Format, FsPresetStore, HeaderMode, ImportOptions, MappingPreset, PresetId,
    PresetStore, ProposeOptions, ReadOptions, Source, Table, TemplateCandidate, ValidateOptions,
    propose, rank_templates,
};
use serde_json::{Value, json};

use crate::origin::{Decision, RealTerminal, Terminal, confirm};
use crate::parse::{internal, invalid_document, read_bounded, usage};
use crate::{Global, device, output, safe};
use clap::ArgMatches;
use reyin::templates::Engine;

/// The most a data file may weigh (the reader's own ceiling).
const MAX_DATA_BYTES: u64 = 64 * 1024 * 1024;
/// Failed rows listed in one report.
const MAX_REPORTED_ROWS: u32 = 1000;
/// Wall time for planning a large file.
const PLAN_WALL_TIME: Duration = Duration::from_secs(120);

/// Why a handler stopped early.
enum Exit {
    /// A finished outcome with this exit code (already reported).
    Code(ExitCode),
    /// An error to report in the usual way.
    Error(reyin::Error),
}

impl From<reyin::Error> for Exit {
    fn from(e: reyin::Error) -> Self {
        Self::Error(e)
    }
}

impl From<BatchError> for Exit {
    fn from(e: BatchError) -> Self {
        Self::Error(batch_error(&e))
    }
}

impl From<reyin_data::DataError> for Exit {
    fn from(e: reyin_data::DataError) -> Self {
        Self::Error(invalid_document(safe::text(&e.to_string())))
    }
}

impl From<reyin_data::PresetError> for Exit {
    fn from(e: reyin_data::PresetError) -> Self {
        Self::Error(usage(safe::text(&e.to_string())))
    }
}

/// A batch error as a CLI error: the code of the batch layer, a cleaned message.
fn batch_error(e: &BatchError) -> reyin::Error {
    let message = match e {
        BatchError::InvalidSpec { field: "header" } => {
            "the first row may or may not be a header; pass --header present or --header absent"
                .to_owned()
        }
        BatchError::InvalidSpec { field: "id" } => "invalid batch id".to_owned(),
        other => safe::text(&other.to_string()),
    };
    reyin::Error::new(e.code(), message)
}

/// Run a `batch` subcommand.
pub(crate) async fn run(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let mut terminal = RealTerminal;
    match dispatch(global, sub, &mut terminal).await {
        Ok(code) | Err(Exit::Code(code)) => Ok(code),
        Err(Exit::Error(error)) => Err(error),
    }
}

async fn dispatch(
    global: &Global,
    sub: &ArgMatches,
    terminal: &mut dyn Terminal,
) -> Result<ExitCode, Exit> {
    match sub.subcommand() {
        Some(("match", m)) => rank(global, m),
        Some(("preset", m)) => preset(global, m),
        Some(("plan", m)) => plan_command(global, m).await,
        Some(("run", m)) => run_command(global, m, terminal).await,
        Some((name, m)) => stored(global, name, m).await,
        None => Err(Exit::Code(output::usage(
            global.json,
            "a batch command is required",
        ))),
    }
}

// ---- output helpers -----------------------------------------------------------------------

/// Print one JSON document with every string cleaned.
fn emit(mut value: Value) {
    safe::clean_value(&mut value);
    output::json_document(&value);
}

fn fail(global: &Global, message: &str, code: u8) -> Exit {
    Exit::Code(output::cli_error(global.json, &safe::text(message), code))
}

fn code_name(code: &reyin::ErrorCode) -> String {
    format!("{code:?}")
}

// ---- reading the inputs ---------------------------------------------------------------------

/// Open a data file as a regular file: not a link, not a device or pipe, within the size cap.
///
/// On Unix the file is opened with `O_NOFOLLOW | O_NONBLOCK` (so a link or a pipe swapped in
/// at the last moment is refused and never blocks) and then checked with `fstat` on the
/// descriptor itself.
fn open_data_file(path: &Path) -> Result<std::fs::File, reyin::Error> {
    let shown = safe::text(&path.display().to_string());
    let cannot = || usage(format!("cannot read data file {shown}"));
    #[cfg(unix)]
    let file: std::fs::File = {
        use rustix::fs::{Mode, OFlags, open};
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| cannot())?
        .into()
    };
    #[cfg(not(unix))]
    let file = {
        let meta = std::fs::symlink_metadata(path).map_err(|_| cannot())?;
        if !meta.file_type().is_file() {
            return Err(usage(format!("data file {shown} is not a regular file")));
        }
        std::fs::File::open(path).map_err(|_| cannot())?
    };
    let opened = file.metadata().map_err(|_| cannot())?;
    if !opened.is_file() {
        return Err(usage(format!(
            "data file {shown} is not a regular file (links, devices and pipes are refused)"
        )));
    }
    if opened.len() > MAX_DATA_BYTES {
        return Err(invalid_document(format!(
            "data file {shown} is larger than {} MiB",
            MAX_DATA_BYTES / (1024 * 1024)
        )));
    }
    Ok(file)
}

fn pick_format(sub: &ArgMatches, path: &Path) -> Result<Format, reyin::Error> {
    let text = match sub.get_one::<String>("format") {
        Some(t) => t.to_ascii_lowercase(),
        None => path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase(),
    };
    match text.as_str() {
        "csv" | "txt" => Ok(Format::Csv),
        "tsv" | "tab" => Ok(Format::Tsv),
        "json" => Ok(Format::Json),
        "ndjson" | "jsonl" => Ok(Format::Ndjson),
        _ => Err(usage(
            "cannot tell the data format; use --format csv, tsv, json or ndjson",
        )),
    }
}

/// The header mode asked for, and whether the person decided it explicitly.
fn header_mode(sub: &ArgMatches) -> Result<(HeaderMode, bool), reyin::Error> {
    match sub.get_one::<String>("header").map(String::as_str) {
        None => Ok((HeaderMode::Present, true)),
        Some("present") => Ok((HeaderMode::Present, true)),
        Some("absent") => Ok((HeaderMode::Absent, true)),
        Some("auto") => Ok((HeaderMode::Auto, false)),
        Some(_) => Err(usage("--header takes present, absent or auto")),
    }
}

fn read_table(sub: &ArgMatches) -> Result<(Table, bool), Exit> {
    let path = sub
        .get_one::<std::path::PathBuf>("file")
        .ok_or_else(|| usage("a data file is required"))?;
    let format = pick_format(sub, path)?;
    let (mode, explicit) = header_mode(sub)?;
    let file = open_data_file(path)?;
    let mut options = ReadOptions::for_format(format);
    options.header = mode;
    // A display name only, never the path.
    options.name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| safe::clean(n, 80));
    let table = reyin_data::read(
        Source::reader(std::io::Read::take(file, MAX_DATA_BYTES + 1)),
        &options,
    )?;
    Ok((table, explicit))
}

/// A template by built-in id or by `.rylabel` path, with the id presets are compared with.
fn load_template(arg: &str) -> Result<(String, LabelDocument), reyin::Error> {
    if arg.starts_with("builtin:") {
        let doc = reyin::templates::builtin::get(arg)
            .ok_or_else(|| usage(format!("unknown built-in template {}", safe::text(arg))))?;
        return Ok((arg.to_owned(), doc));
    }
    let bytes = read_bounded(Path::new(arg), "label template")?;
    let doc = LabelDocument::from_json_slice(&bytes).map_err(|_| {
        invalid_document(format!(
            "{} is not a label document (expected .rylabel JSON)",
            safe::text(arg)
        ))
    })?;
    Ok((doc.id.0.to_string(), doc))
}

fn preset_store(global: &Global) -> FsPresetStore {
    FsPresetStore::new(global.data_dir.join("mapping-presets"))
}

fn parse_range(text: &str) -> Result<reyin_batch::RowRange, reyin::Error> {
    let bad = || usage("--range takes A-B, A- or a single row number, counted from 1");
    let (first, last) = match text.split_once('-') {
        None => {
            let n: u32 = text.trim().parse().map_err(|_| bad())?;
            (n, Some(n))
        }
        Some((a, b)) => {
            let first: u32 = if a.trim().is_empty() {
                1
            } else {
                a.trim().parse().map_err(|_| bad())?
            };
            let last = if b.trim().is_empty() {
                None
            } else {
                Some(b.trim().parse::<u32>().map_err(|_| bad())?)
            };
            (first, last)
        }
    };
    if first == 0 || last.is_some_and(|l| l < first) {
        return Err(bad());
    }
    Ok(reyin_batch::RowRange::new(first, last))
}

// ---- match and presets ----------------------------------------------------------------------

fn proposal_json(p: &reyin_data::Proposal) -> Value {
    json!({
        "target": serde_json::to_value(&p.target).unwrap_or(Value::Null),
        "score": p.score,
        "band": format!("{:?}", p.band).to_lowercase(),
        "ambiguous": p.ambiguous,
        "columns": p.columns.iter().map(|c| json!({
            "variable": c.key, "column": c.column, "header": c.header, "score": c.score,
        })).collect::<Vec<_>>(),
        "missing_required": p.missing_required,
    })
}

fn rank(global: &Global, sub: &ArgMatches) -> Result<ExitCode, Exit> {
    let (table, _) = read_table(sub)?;
    let mut candidates = Vec::new();
    match sub.get_one::<String>("template") {
        Some(arg) => {
            let (id, doc) = load_template(arg)?;
            candidates.push(TemplateCandidate::new(
                id,
                doc.name.clone(),
                doc.variables.clone(),
            ));
        }
        None => {
            for info in reyin::templates::builtin::list() {
                if let Some(doc) = reyin::templates::builtin::get(info.id) {
                    candidates.push(TemplateCandidate::new(info.id, info.name, doc.variables));
                }
            }
        }
    }
    let presets = preset_store(global).load_all().unwrap_or_default();
    let ranked = rank_templates(&table, &candidates, &presets, &ProposeOptions::default())?;
    if global.json {
        let items: Vec<Value> = ranked
            .iter()
            .map(|m| {
                json!({
                    "template": m.template_id,
                    "score": m.score,
                    "band": format!("{:?}", m.band).to_lowercase(),
                    "ambiguous": m.ambiguous,
                    "proposal": proposal_json(&m.best),
                })
            })
            .collect();
        emit(json!({ "matches": items }));
    } else if ranked.is_empty() {
        outln!("no template matches this file");
    } else {
        for m in ranked.iter().take(5) {
            outln!(
                "{}  score {}  {}{}",
                safe::text(&m.template_id),
                m.score,
                format!("{:?}", m.band).to_lowercase(),
                if m.ambiguous { "  (ambiguous)" } else { "" }
            );
            for c in &m.best.columns {
                outln!("    {} <- {}", safe::text(&c.key), safe::text(&c.header));
            }
            for key in &m.best.missing_required {
                outln!("    missing: {}", safe::text(key));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn preset(global: &Global, sub: &ArgMatches) -> Result<ExitCode, Exit> {
    let store = preset_store(global);
    match sub.subcommand() {
        Some(("list", _)) => {
            let list = store.list()?;
            if global.json {
                let items: Vec<Value> = list
                    .iter()
                    .map(|s| {
                        json!({
                            "id": s.id, "name": s.name, "updated": s.updated,
                            "template": s.template_id, "bindings": s.bindings,
                            "error": s.error.as_ref().map(|e| e.to_string()),
                        })
                    })
                    .collect();
                emit(json!({ "presets": items }));
            } else {
                for s in &list {
                    outln!(
                        "{}  {}  {} bindings{}",
                        safe::text(&s.id),
                        safe::text(&s.name),
                        s.bindings,
                        if s.error.is_some() {
                            "  (unreadable)"
                        } else {
                            ""
                        }
                    );
                }
            }
        }
        Some(("show", m)) => {
            let id = PresetId::new(m.get_one::<String>("id").map_or("", String::as_str))?;
            let preset = store.load(&id)?;
            let text = String::from_utf8_lossy(&preset.to_bytes()).into_owned();
            if global.json {
                let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                emit(json!({ "preset": value }));
            } else {
                // One line at a time, so no line can carry a control character.
                for line in text.lines() {
                    outln!("{}", safe::clean(line, 400));
                }
            }
        }
        Some(("save", m)) => {
            let path = m
                .get_one::<std::path::PathBuf>("file")
                .ok_or_else(|| usage("a preset file is required"))?;
            let mut options = ImportOptions::default();
            if let Some(id) = m.get_one::<String>("id") {
                options.rename = Some(PresetId::new(id)?);
            }
            options.replace = m.get_flag("replace");
            let saved: MappingPreset = store.import_file(path, &options)?;
            if global.json {
                emit(json!({ "saved": saved.id }));
            } else {
                outln!("saved preset {}", safe::text(&saved.id));
            }
        }
        Some(("delete", m)) => {
            let id = PresetId::new(m.get_one::<String>("id").map_or("", String::as_str))?;
            store.delete(&id)?;
            if global.json {
                emit(json!({ "deleted": id.as_str() }));
            } else {
                outln!("deleted preset {}", safe::text(id.as_str()));
            }
        }
        _ => {
            return Err(Exit::Code(output::usage(
                global.json,
                "a preset command is required",
            )));
        }
    }
    Ok(ExitCode::SUCCESS)
}

// ---- the data directory ---------------------------------------------------------------------

/// Stop with the documented message when another process holds the data directory.
fn ensure_data_dir_free(global: &Global) -> Result<(), Exit> {
    let lock = global.data_dir.join("manager.lock");
    let Ok(file) = std::fs::File::open(&lock) else {
        return Ok(());
    };
    if let Err(std::fs::TryLockError::WouldBlock) = file.try_lock_shared() {
        return Err(fail(
            global,
            &format!(
                "the data directory {} is in use by the reyin daemon or another reyin command. Batch commands run in this process and need it to themselves; stop the daemon or choose another --data-dir. Sending batch commands through the daemon is not available yet",
                global.data_dir.display()
            ),
            2,
        ));
    }
    Ok(())
}

// ---- planning -------------------------------------------------------------------------------

struct Prepared {
    manager: Manager,
    spec: BatchSpec,
    printer_name: String,
}

async fn prepare(global: &Global, sub: &ArgMatches) -> Result<Prepared, Exit> {
    let (table, explicit_header) = read_table(sub)?;
    let template_arg = sub
        .get_one::<String>("template")
        .ok_or_else(|| usage("--template is required"))?;
    let (template_id, doc) = load_template(template_arg)?;

    // The mapping: a file, a saved preset or an accepted proposal; never a guess. A preset
    // also brings the file's default locale (`source.locale`); a column's own wins.
    let mut file_locale = None;
    let mapping = if let Some(path) = sub.get_one::<std::path::PathBuf>("mapping") {
        let bytes = read_bounded(path, "mapping preset")?;
        let preset = MappingPreset::parse(&bytes)?;
        file_locale = preset.source.locale;
        preset.mapping
    } else if let Some(id) = sub.get_one::<String>("preset") {
        let preset = preset_store(global).load(&PresetId::new(id)?)?;
        file_locale = preset.source.locale;
        preset.mapping
    } else if sub.get_flag("accept-proposal") {
        let presets = preset_store(global).load_all().unwrap_or_default();
        let mut options = ProposeOptions::default();
        options.template_id = Some(template_id.clone());
        let proposals = propose(&table, &doc.variables, &presets, &options)?;
        let best = proposals.first().ok_or_else(|| {
            usage("no mapping can be proposed for this file; use --mapping or --preset")
        })?;
        let accepted = best.band == Band::Strong
            && !best.ambiguous
            && best.missing_required.is_empty()
            && best.unresolved.is_empty();
        if !accepted {
            return Err(fail(
                global,
                &format!(
                    "the proposed mapping is not Strong and unambiguous (score {}, {} required variables missing); review it with `reyin batch match` and pass --mapping or --preset",
                    best.score,
                    best.missing_required.len()
                ),
                1,
            ));
        }
        best.mapping.clone()
    } else {
        return Err(fail(
            global,
            "no mapping given: pass --mapping FILE, --preset ID or --accept-proposal",
            1,
        ));
    };

    let mut vopts = ValidateOptions::default();
    vopts.untrusted = true;
    vopts.locale = file_locale;
    let records = reyin_data::map(&table, &mapping, &doc.variables, &vopts)?;

    let manager = device::manager(global, None).await?;
    let printers = device::ensure_printers(&manager).await?;
    let wanted = sub.get_one::<String>("printer").map(String::as_str);
    let Some(info) = device::select(&printers, wanted) else {
        return Err(Exit::Code(output::not_found(global.json)));
    };

    let mut spec = BatchSpec::new(
        TemplateRef::Document(Box::new(doc)),
        records,
        info.id.clone(),
    );
    if let Some(copies) = sub.get_one::<u32>("copies") {
        spec.copies = *copies;
    }
    if let Some(size) = sub.get_one::<u32>("chunk-size") {
        spec.chunk_size = *size;
    }
    if let Some(range) = sub.get_one::<String>("range") {
        spec.range = Some(parse_range(range)?);
    }
    // One pinned time, so the plan shown and the plan started agree.
    spec.render_time = Some(time::OffsetDateTime::now_utc());
    spec.header_confirmed = explicit_header;
    if let Some(key) = sub.try_get_one::<String>("idempotency-key").ok().flatten() {
        spec.idempotency_key = Some(key.clone());
    }
    spec.title = sub
        .try_get_one::<String>("title")
        .ok()
        .flatten()
        .map_or_else(|| "reyin batch".to_owned(), |t| safe::clean(t, 80));
    Ok(Prepared {
        manager,
        spec,
        printer_name: info.name,
    })
}

async fn make_plan(
    manager: &Manager,
    spec: BatchSpec,
    origin: PlanOrigin,
) -> Result<BatchPlan, BatchError> {
    let mut budget = Budget::default();
    budget.wall_time = PLAN_WALL_TIME;
    plan_batch(
        &CorePlanHost::new(manager),
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        origin,
        &budget,
    )
    .await
}

fn origin_name(plan: &BatchPlan) -> &'static str {
    if plan.preview().origin.is_local_file() {
        "local_user"
    } else {
        "unattended"
    }
}

fn invalid_json(rows: &[InvalidRow]) -> Vec<Value> {
    rows.iter()
        .map(|r| {
            json!({
                "row_no": r.row_no,
                "source_line": r.source_line,
                "kind": format!("{:?}", r.issue.kind),
                "code": code_name(&r.issue.code),
                "data_code": r.issue.data_code,
                "variable": r.issue.variable,
                "message": safe::text(&r.issue.message),
            })
        })
        .collect()
}

fn plan_json(plan: &BatchPlan) -> Value {
    let p = plan.preview();
    json!({
        "selected": p.selected,
        "ready": p.ready,
        "invalid": p.invalid,
        "physical_labels": p.physical_labels,
        "chunks": p.chunks,
        "contains_secrets": p.contains_secrets,
        "render_time": p.render_time.unix_timestamp(),
        "untrusted_values": p.untrusted_values,
        "origin": origin_name(plan),
        "startable": p.startable,
        "blocking": p.blocking.iter().map(|b| json!({
            "slug": b.slug,
            "printer": b.printer.as_ref().map(|p| p.0.clone()),
            "element": b.element,
        })).collect::<Vec<_>>(),
        "notices": p.notices.iter().map(|n| json!({"slug": n.slug, "text": n.text})).collect::<Vec<_>>(),
        "invalid_rows": invalid_json(&p.invalid_rows),
        "sample": p.sample.iter().map(|s| json!({
            "row_no": s.row_no,
            "texts": s.texts.iter().map(|t| json!({
                "element": t.element_id, "text": t.text,
                "masked": t.masked, "truncated": t.truncated,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "counters": p.counters.iter().map(|c| json!({
            "name": c.name, "first": c.first, "next_after": c.next_after,
            "illustrative": c.illustrative,
        })).collect::<Vec<_>>(),
    })
}

/// What to change when a number or date needs a locale and none is declared.
fn locale_hint(variable: Option<&str>) -> String {
    let column = variable.map_or_else(
        || "that column".to_owned(),
        |v| format!("the column of `{}`", safe::text(v)),
    );
    format!(
        "hint: {column} holds numbers or dates that read differently by country (1.50 or 1,50). Say which: add \"locale\": \"en\" (or pt-BR, de, fr, es) to its binding in the --mapping file; a \"locale\" under \"source\" in that file sets it for every column"
    )
}

fn human_plan(plan: &BatchPlan) -> String {
    use std::fmt::Write as _;
    let p = plan.preview();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} rows selected: {} ready, {} invalid; {} labels in {} print jobs",
        p.selected, p.ready, p.invalid, p.physical_labels, p.chunks
    );
    for row in &p.invalid_rows {
        let code = row
            .issue
            .data_code
            .clone()
            .unwrap_or_else(|| code_name(&row.issue.code));
        let _ = writeln!(
            out,
            "row {}: {code}: {}",
            row.row_no,
            safe::text(&row.issue.message)
        );
    }
    let mut hinted = std::collections::BTreeSet::new();
    for row in &p.invalid_rows {
        if row.issue.data_code.as_deref() == Some("E-LOCALE-REQUIRED")
            && hinted.insert(row.issue.variable.clone())
        {
            let _ = writeln!(out, "{}", locale_hint(row.issue.variable.as_deref()));
        }
    }
    if p.ready == 0 && p.selected > 0 {
        let _ = writeln!(
            out,
            "no row can be printed; fix the rows above and plan again"
        );
    }
    for s in &p.sample {
        let texts: Vec<String> = s
            .texts
            .iter()
            .map(|t| {
                if t.masked {
                    "(hidden)".to_owned()
                } else {
                    safe::text(&t.text)
                }
            })
            .collect();
        let _ = writeln!(out, "  row {}: {}", s.row_no, texts.join(" | "));
    }
    for n in &p.notices {
        let _ = writeln!(out, "notice: {} ({})", n.slug, n.text);
    }
    for b in &p.blocking {
        let _ = writeln!(out, "blocked: {}", b.slug);
    }
    out
}

fn print_plan(global: &Global, plan: &BatchPlan) {
    if global.json {
        emit(plan_json(plan));
    } else {
        out!("{}", human_plan(plan));
    }
}

async fn plan_command(global: &Global, sub: &ArgMatches) -> Result<ExitCode, Exit> {
    ensure_data_dir_free(global)?;
    let prepared = prepare(global, sub).await?;
    let plan = make_plan(&prepared.manager, prepared.spec, PlanOrigin::unattended()).await?;
    print_plan(global, &plan);
    let p = plan.preview();
    let only_driver_gate = !p.blocking.is_empty()
        && p.blocking
            .iter()
            .all(|b| b.slug == reyin_batch::SLUG_DRIVER_NOT_AUTOMATION_SAFE);
    if only_driver_gate && !global.json {
        outln!(
            "this printer's driver has not passed the hostile-value tests; `reyin batch run` can start it only when you run it yourself at a terminal"
        );
    }
    prepared.manager.clone().shutdown().await.ok();
    Ok(if !p.startable || p.invalid > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

// ---- running --------------------------------------------------------------------------------

/// How the drive loop ended.
enum Ended {
    Finished,
    Paused,
    Interrupted,
}

async fn drive_to_end<S: RunnerStore, H: RunnerHost>(
    runner: &mut Runner<S, H>,
) -> Result<Ended, BatchError> {
    loop {
        runner.drive().await?;
        if runner.is_finished() {
            return Ok(Ended::Finished);
        }
        if matches!(runner.state(), BatchState::Paused | BatchState::Pending) {
            return Ok(Ended::Paused);
        }
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
            _ = tokio::signal::ctrl_c() => {
                runner.pause().await?;
                runner.drive().await?;
                return Ok(Ended::Interrupted);
            }
        }
    }
}

fn counts_json(c: &RowCounts) -> Value {
    json!({
        "pending": c.pending, "queued": c.queued, "printing": c.printing,
        "printed": c.printed, "failed": c.failed, "skipped": c.skipped,
        "interrupted": c.interrupted,
    })
}

/// A chunk job of the batch that waits, and what a person does about it.
struct PausedJob {
    job: String,
    why: String,
    next: String,
}

/// What a person must do for a paused chunk job: the job id and the reason are named, because
/// `batch resume` alone only pauses the batch again while the job still waits.
fn describe_pause(batch: &BatchId, job: &str, reason: Option<&reyin::PauseReason>) -> PausedJob {
    use reyin::PauseReason;
    let resume = format!("then run `reyin job resume {job}` and `reyin batch resume {batch}`");
    let again = "the last label sent may print again";
    let next = match reason {
        Some(PauseReason::Printer { reasons }) => {
            let fix = if media_is_out(reasons) {
                "load labels"
            } else {
                "fix that"
            };
            format!("{fix}, {resume} ({again})")
        }
        Some(PauseReason::Offline) => {
            format!("check the printer and its link, {resume} ({again})")
        }
        Some(PauseReason::NeedsUser { .. }) => format!(
            "look at the printer, then run `reyin batch resolve {batch} --from first-unconfirmed` (reprints them), `--from label=N` or `--from skip`"
        ),
        _ => resume,
    };
    PausedJob {
        job: job.to_owned(),
        why: pause_why(reason),
        next,
    }
}

/// Why a job is paused, in a sentence. `print --wait` and `status` say it too.
pub(crate) fn pause_why(reason: Option<&reyin::PauseReason>) -> String {
    use reyin::PauseReason;
    match reason {
        Some(PauseReason::Printer { reasons }) if media_is_out(reasons) => {
            "the printer is out of labels or paper".to_owned()
        }
        Some(PauseReason::Printer { reasons }) => {
            let names: Vec<&str> = reasons.iter().map(reyin::StateReason::as_str).collect();
            format!("the printer reports: {}", names.join(", "))
        }
        Some(PauseReason::Offline) => "the printer could not be reached".to_owned(),
        Some(PauseReason::HostRestarted) => "the program restarted during the job".to_owned(),
        Some(PauseReason::NeedsUser {
            doubtful_from,
            doubtful_to,
        }) => format!("labels {doubtful_from} to {doubtful_to} may or may not have printed"),
        Some(PauseReason::UserHold) => "the job is on hold".to_owned(),
        _ => "the job is paused".to_owned(),
    }
}

fn media_is_out(reasons: &[reyin::StateReason]) -> bool {
    reasons.iter().any(|r| {
        matches!(
            r,
            reyin::StateReason::MediaEmpty | reyin::StateReason::MediaNeeded
        )
    })
}

/// The paused chunk jobs of a batch, read from the journal.
async fn paused_jobs(manager: &Manager, id: &BatchId) -> Vec<PausedJob> {
    let filter = reyin::JobFilter {
        states: vec![reyin::JobState::Paused],
        ..reyin::JobFilter::default()
    };
    let Ok(jobs) = manager.jobs(filter).await else {
        return Vec::new();
    };
    jobs.iter()
        .filter(
            |j| matches!(&j.origin, reyin::JobOrigin::Batch { batch, .. } if batch == id.as_str()),
        )
        .map(|j| describe_pause(id, &j.id.0.to_string(), j.pause_reason.as_ref()))
        .collect()
}

/// How a run ended: its state, its row counts and how the drive loop stopped.
struct Outcome<'a> {
    state: BatchState,
    counts: RowCounts,
    ended: &'a Ended,
}

/// Print the end of a run and return its exit code.
///
/// Exit codes: 0 every row printed or skipped by the range; 1 some row failed, was invalid or
/// has an unknown outcome; 3 canceled; 4 paused; 10 the batch failed.
async fn report(
    global: &Global,
    store: &CoreStore,
    manager: &Manager,
    id: &BatchId,
    outcome: Outcome<'_>,
    plan: Option<&BatchPlan>,
) -> ExitCode {
    let Outcome {
        state,
        counts,
        ended,
    } = outcome;
    let paused = if matches!(ended, Ended::Paused | Ended::Interrupted) {
        paused_jobs(manager, id).await
    } else {
        Vec::new()
    };
    let mut rows: Vec<(u32, String)> = Vec::new();
    if let Some(plan) = plan {
        for r in &plan.preview().invalid_rows {
            rows.push((r.row_no, code_name(&r.issue.code)));
        }
    }
    let filter = RowFilter {
        states: vec![LogRowState::Failed, LogRowState::Interrupted],
        from_row: None,
        limit: MAX_REPORTED_ROWS,
    };
    if let Ok(found) = store.log().rows(id.as_str(), filter).await {
        for r in found {
            let what = r
                .error_code
                .map_or_else(|| r.state.as_str().to_owned(), |c| code_name(&c));
            rows.push((r.row_no, what));
        }
    }
    rows.sort_by_key(|(n, _)| *n);
    let invalid = plan.map_or(0, |p| p.preview().invalid);
    let code = match (state, ended) {
        (_, Ended::Paused | Ended::Interrupted) => 4,
        (BatchState::Completed, _) if invalid == 0 => 0,
        (BatchState::Completed | BatchState::CompletedWithFailures, _) => 1,
        (BatchState::Canceled, _) => 3,
        _ => 10,
    };
    if global.json {
        emit(json!({
            "batch": id.as_str(),
            "state": state.to_string(),
            "counts": counts_json(&counts),
            "origin": plan.map_or("unattended", origin_name),
            "rows": rows.iter().map(|(n, c)| json!({"row_no": n, "code": c})).collect::<Vec<_>>(),
            "paused_jobs": paused.iter().map(|p| json!({"job": p.job, "why": p.why, "next": p.next})).collect::<Vec<_>>(),
            "exit": code,
        }));
    } else {
        outln!(
            "batch {id}: {state}; {} printed, {} failed, {} unknown, {} skipped",
            counts.printed,
            counts.failed,
            counts.interrupted,
            counts.skipped
        );
        for (n, c) in &rows {
            outln!("row {n}: {c}");
        }
        for p in &paused {
            outln!("job {} is paused: {}; {}", p.job, p.why, p.next);
        }
        let lead = match ended {
            Ended::Interrupted => "interrupted: the batch is paused",
            _ => "the batch is paused",
        };
        if matches!(ended, Ended::Paused | Ended::Interrupted) {
            if paused.is_empty() {
                outln!("{lead}; continue with `reyin batch resume {id}`");
            } else {
                outln!(
                    "{lead}; follow the step above first, `reyin batch resume {id}` alone only pauses it again"
                );
            }
        }
    }
    ExitCode::from(code)
}

async fn run_command(
    global: &Global,
    sub: &ArgMatches,
    terminal: &mut dyn Terminal,
) -> Result<ExitCode, Exit> {
    ensure_data_dir_free(global)?;
    let prepared = prepare(global, sub).await?;
    let manager = prepared.manager.clone();
    let result = run_prepared(global, sub, terminal, prepared).await;
    manager.shutdown().await.ok();
    result
}

async fn run_prepared(
    global: &Global,
    sub: &ArgMatches,
    terminal: &mut dyn Terminal,
    prepared: Prepared,
) -> Result<ExitCode, Exit> {
    let Prepared {
        manager,
        spec,
        printer_name,
    } = prepared;
    let second = spec.clone();
    let first = make_plan(&manager, spec, PlanOrigin::unattended()).await?;
    let p = first.preview();
    if sub.get_flag("dry-run") {
        print_plan(global, &first);
        return Ok(if !p.startable || p.invalid > 0 {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        });
    }
    // Findings other than the driver gate stop every start. The driver gate alone is the
    // one a person at a terminal may pass (BAT-78).
    let hard_block = p
        .blocking
        .iter()
        .any(|b| b.slug != reyin_batch::SLUG_DRIVER_NOT_AUTOMATION_SAFE);
    if hard_block {
        print_plan(global, &first);
        return Ok(ExitCode::from(1));
    }
    if p.ready == 0 {
        print_plan(global, &first);
        return Err(fail(global, "no row can be printed", 1));
    }
    let labels = p.physical_labels;
    let expected = format!("PRINT {labels}");
    let escape_only = p
        .blocking
        .iter()
        .any(|b| b.slug == reyin_batch::SLUG_DRIVER_NOT_AUTOMATION_SAFE);
    let note = if escape_only {
        "This printer's driver has not passed the hostile-value tests: values are printed in its escape-only profile, with no firmware coverage.\n"
    } else {
        ""
    };
    let prompt = format!(
        "{note}About to print {labels} labels on printer \"{}\".\nType {expected} to start; anything else cancels: ",
        safe::text(&printer_name)
    );
    let interactive = terminal.is_interactive() && !sub.get_flag("yes");
    // A person at a terminal always sees the preview before being asked; with --json it goes
    // to standard error so standard output stays one JSON document.
    if interactive {
        if global.json {
            eprint!("{}", human_plan(&first));
        } else {
            print_plan(global, &first);
        }
    }
    let decision = confirm(terminal, sub.get_flag("yes"), &prompt, &expected);

    let store = CoreStore::new(&manager);
    let (plan, host) = match decision {
        Decision::UnattendedNoTerminal => {
            return Err(fail(
                global,
                "batch run needs a terminal to confirm, or --yes; without a terminal a start is unattended",
                1,
            ));
        }
        Decision::Declined => {
            return Err(fail(global, "not confirmed; nothing was started", 1));
        }
        Decision::UnattendedYes => {
            if !p.startable {
                print_plan(global, &first);
                return Err(fail(
                    global,
                    "an unattended start (--yes) needs a driver that passed the hostile-value tests; run without --yes at a terminal to confirm by hand",
                    1,
                ));
            }
            (first, CoreRunnerHost::new(&manager))
        }
        Decision::LocalUser(proof) => {
            let user = LocalUser::from_start(proof.into_start());
            let plan = make_plan(&manager, second, user.plan_origin()).await?;
            let (a, b) = (first.preview(), plan.preview());
            if !b.startable
                || (a.ready, a.invalid, a.physical_labels, a.chunks)
                    != (b.ready, b.invalid, b.physical_labels, b.chunks)
            {
                return Err(fail(
                    global,
                    "the plan changed after the confirmation; nothing was started",
                    1,
                ));
            }
            if !global.json {
                for n in &plan.preview().notices {
                    outln!("notice: {} ({})", n.slug, n.text);
                }
            }
            let host = CoreRunnerHost::new(&manager).with_local_user(&user);
            (plan, host)
        }
    };

    let started = store.start_batch(&plan, BatchState::Running).await?;
    let id = started.id.clone();
    let (ended, state, counts) = if started.created {
        host.prime(&id, &plan);
        let setup = RunnerSetup::from_plan(id.clone(), &plan, &BatchConfig::default());
        let mut runner = Runner::new(
            store.clone(),
            host,
            setup,
            plan.chunks().to_vec(),
            BatchState::Running,
        )?;
        let ended = drive_to_end(&mut runner).await?;
        (ended, runner.state(), runner.counts())
    } else {
        // The key named an equal batch: report it, print nothing twice.
        let mut runner = load_runner(&manager, &id).await?;
        let ended = drive_to_end(&mut runner).await?;
        (ended, runner.state(), runner.counts())
    };
    Ok(report(
        global,
        &store,
        &manager,
        &id,
        Outcome {
            state,
            counts,
            ended: &ended,
        },
        Some(&plan),
    )
    .await)
}

// ---- stored batches ---------------------------------------------------------------------------

async fn load_runner(
    manager: &Manager,
    id: &BatchId,
) -> Result<Runner<CoreStore, CoreRunnerHost>, BatchError> {
    let store = CoreStore::new(manager);
    let stored = store.load_batch(id, &BatchConfig::default()).await?;
    Runner::recover(
        store,
        CoreRunnerHost::new(manager),
        stored.setup,
        stored.recovered,
    )
    .await
}

fn record_json(r: &reyin_core::batch_log::BatchRecord) -> Value {
    json!({
        "batch": r.id,
        "title": r.title,
        "state": r.state.as_str(),
        "pause_reason": r.pause_reason,
        "printer": r.printer.0,
        "copies": r.copies,
        "chunk_size": r.chunk_size,
        "rows": r.row_total,
        "labels": r.label_total,
        "resumable": r.resumable,
        "contains_secrets": r.contains_secrets,
        "error": r.error_code.map(|c| code_name(&c)),
        "created": r.created.unix_timestamp(),
        "updated": r.updated.unix_timestamp(),
        "counts": {
            "pending": r.counts.pending, "queued": r.counts.queued,
            "printing": r.counts.printing, "printed": r.counts.printed,
            "failed": r.counts.failed, "skipped": r.counts.skipped,
            "interrupted": r.counts.interrupted,
        },
    })
}

fn print_record(global: &Global, r: &reyin_core::batch_log::BatchRecord) {
    if global.json {
        emit(record_json(r));
    } else {
        outln!(
            "{}  {}  {} printed of {} rows  {}",
            r.id,
            r.state.as_str(),
            r.counts.printed,
            r.row_total,
            safe::text(&r.title)
        );
    }
}

fn batch_id(sub: &ArgMatches) -> Result<BatchId, Exit> {
    let text = sub.get_one::<String>("batch").map_or("", String::as_str);
    Ok(text.parse::<BatchId>()?)
}

fn parse_resume(text: &str) -> Result<ResumeFrom, reyin::Error> {
    match text {
        "first-unconfirmed" => Ok(ResumeFrom::FirstUnconfirmed),
        "skip" => Ok(ResumeFrom::Skip),
        other => other
            .strip_prefix("label=")
            .and_then(|n| n.parse::<u32>().ok())
            .filter(|n| *n >= 1)
            .map(ResumeFrom::Label)
            .ok_or_else(|| usage("--from takes first-unconfirmed, label=N or skip")),
    }
}

async fn stored(global: &Global, name: &str, sub: &ArgMatches) -> Result<ExitCode, Exit> {
    ensure_data_dir_free(global)?;
    let manager = device::journal_manager(global).await?;
    let result = stored_inner(global, name, sub, &manager).await;
    manager.clone().shutdown().await.ok();
    result
}

async fn stored_inner(
    global: &Global,
    name: &str,
    sub: &ArgMatches,
    manager: &Manager,
) -> Result<ExitCode, Exit> {
    let store = CoreStore::new(manager);
    match name {
        "list" => {
            let records = store.log().load_unfinished().await.map_err(Exit::Error)?;
            if global.json {
                emit(json!({ "batches": records.iter().map(record_json).collect::<Vec<_>>() }));
            } else {
                records.iter().for_each(|r| print_record(global, r));
            }
            Ok(ExitCode::SUCCESS)
        }
        "status" => {
            let id = batch_id(sub)?;
            let record = store.log().info(id.as_str()).await.map_err(Exit::Error)?;
            print_record(global, &record);
            Ok(ExitCode::SUCCESS)
        }
        "rows" => {
            let id = batch_id(sub)?;
            let mut filter = RowFilter::default();
            if let Some(state) = sub.get_one::<String>("state") {
                filter.states = vec![LogRowState::parse(state).ok_or_else(|| {
                    usage("--state takes pending, queued, printing, printed, failed, skipped or interrupted")
                })?];
            }
            if let Some(limit) = sub.get_one::<u32>("limit") {
                if !(1..=1000).contains(limit) {
                    return Err(fail(global, "--limit takes 1 to 1000", 1));
                }
                filter.limit = *limit;
            }
            let rows = store
                .log()
                .rows(id.as_str(), filter)
                .await
                .map_err(Exit::Error)?;
            if global.json {
                let items: Vec<Value> = rows
                    .iter()
                    .map(|r| {
                        json!({
                            "row_no": r.row_no, "state": r.state.as_str(),
                            "chunk": r.chunk_no, "attempts": r.attempts,
                            "source_line": r.source_line,
                            "code": r.error_code.map(|c| code_name(&c)),
                            "skip_reason": r.skip_reason,
                        })
                    })
                    .collect();
                emit(json!({ "rows": items }));
            } else {
                for r in &rows {
                    let extra = r
                        .error_code
                        .map(|c| format!(" {}", code_name(&c)))
                        .unwrap_or_default();
                    outln!("row {}: {}{extra}", r.row_no, r.state.as_str());
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "delete" => {
            let id = batch_id(sub)?;
            store.delete(&id).await?;
            if global.json {
                emit(json!({ "deleted": id.as_str() }));
            } else {
                outln!("deleted batch {id}");
            }
            Ok(ExitCode::SUCCESS)
        }
        _ => {
            let id = batch_id(sub)?;
            let mut runner = load_runner(manager, &id).await?;
            match name {
                "pause" => {
                    runner.pause().await?;
                    let record = store.log().info(id.as_str()).await.map_err(Exit::Error)?;
                    print_record(global, &record);
                    return Ok(ExitCode::SUCCESS);
                }
                "resume" => runner.resume().await?,
                "release" => runner.release().await?,
                "cancel" => runner.cancel().await?,
                "retry" => {
                    let scope = if sub.get_flag("include-interrupted") {
                        RetryScope::FailedAndInterrupted
                    } else {
                        RetryScope::Failed
                    };
                    let mut options = RetryOptions::with_scope(scope);
                    options.repin_now = sub.get_flag("repin-now");
                    let report = runner.retry_failed(options).await?;
                    if !global.json {
                        outln!("{} rows queued again", report.retried);
                    }
                }
                "resolve" => {
                    let from =
                        parse_resume(sub.get_one::<String>("from").map_or("", String::as_str))?;
                    runner.resolve_interrupted(from).await?;
                }
                other => {
                    return Err(Exit::Error(internal(format!(
                        "unknown batch command {}",
                        safe::text(other)
                    ))));
                }
            }
            let ended = drive_to_end(&mut runner).await?;
            Ok(report(
                global,
                &store,
                manager,
                &id,
                Outcome {
                    state: runner.state(),
                    counts: runner.counts(),
                    ended: &ended,
                },
                None,
            )
            .await)
        }
    }
}
