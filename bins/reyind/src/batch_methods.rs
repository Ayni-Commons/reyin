//! The `batch.*` control methods (DMN-2).
//!
//! Registered into the dispatcher's [`Registry`] by [`register`] when `[batch] enabled`.
//! Inputs travel by reference only (the dispatcher's input references): a request never
//! carries rows. The methods:
//!
//! | method | effect |
//! |---|---|
//! | `batch.read` | parse a file into a cached table (`table_id`); answers `running` when parsing is slow |
//! | `batch.plan` | plan a table asynchronously (`plan_id`, state `running`) |
//! | `batch.preview` | page the text sample or the invalid rows of a finished plan |
//! | `batch.start` | start a plan as an unattended batch (key required) |
//! | `batch.status` | a batch, a plan or a table |
//! | `batch.rows` | rows of a batch (journal) or the invalid rows of a plan |
//! | `batch.list` | unfinished batches |
//! | `batch.pause`, `batch.resume`, `batch.release`, `batch.cancel` | state changes |
//! | `batch.retry`, `batch.resolve` | requeue failed rows; a person's choice for a doubtful label (key required) |
//! | `batch.delete` | delete a finished batch (key required) |
//! | `batch.discard` | drop a cached table or plan |
//!
//! Deferred: `batch.rank` and `batch.propose` (the command line keeps them), `rows` as a
//! retry scope, `batch.rows` for a table id, the `window` start option.
//!
//! Notes on shape. `template` is a built-in or stored template id; a template in a file is
//! named with `template_source` (an input reference). `mapping` is an input reference to a
//! mapping preset document; `preset_id` names a saved preset. Ids are `tbl_`, `pln_`
//! and `bat_` followed by 26 characters.
//!
//! A start from this API is always unattended: the plan is made with the unattended origin
//! (untrusted values, drivers that passed the hostile-value tests only, the batch layer's
//! caps). Nothing in this crate can make the origin of a person at a keyboard.
//!
//! Cell values appear in no response except the text sample of `batch.preview`, whose rules
//! are the batch layer's (resolved text, Secret values withheld, bounded). Errors are built
//! from constants; audit rows and the effect ledger hold identifiers only.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPlan, BatchSpec, CorePlanHost, PlanHost, PlanOrigin,
    ResumeFrom, RetryOptions, RetryScope, RowRange, StartMode, TemplateRef, plan_batch,
};
use reyin_core::batch_log::{RowFilter, RowState as LogRowState};
use reyin_data::{
    Budget, ColumnMapping, FsPresetStore, HeaderMode, MappingPreset, PresetId, PresetStore,
    ReadOptions, Source, Table, ValidateOptions,
};
use reyin_model::ids::PrinterId;
use serde_json::{Map, Value, json};
use tokio::sync::{Semaphore, watch};

use crate::api::IdemKey;
use crate::api::jobs::new_id;
use crate::api::{
    ApiError, BoxFuture, Call, Field, Handler, HandlerError, Idem, InputRef, Kind, MethodSpec,
    Registry, RegistryError, Reply,
};
use crate::batch_service::{BatchService, Claim, ServiceError, definitely_no_effect};

/// Tables held at once (CA-13).
pub const MAX_TABLES: usize = 4;
/// Plans held at once (CA-13).
pub const MAX_PLANS: usize = 8;
/// How long a table or plan is held.
pub const TTL: Duration = Duration::from_secs(15 * 60);
/// How long `batch.read` waits for the parse before it answers `running`.
const READ_WAIT: Duration = Duration::from_secs(5);
/// Parses and plans that run at once.
const WORK_SLOTS: usize = 2;
/// Wall time of one plan.
const PLAN_WALL_TIME: Duration = Duration::from_secs(120);
/// Wall time of one parse.
const READ_WALL_TIME: Duration = Duration::from_secs(60);
/// Headers returned by `batch.read` (spec: at most 512, each at most 128 characters), also
/// bounded by bytes so the answer fits the response line.
const MAX_HEADERS_BYTES: usize = 32 * 1024;
/// Bytes of rows in one page of `batch.preview`.
const PAGE_BYTES: usize = 40 * 1024;
/// The largest template or mapping document read from a file.
const MAX_DOC_BYTES: u64 = 1024 * 1024;

// ---- state ---------------------------------------------------------------------------------

struct TableData {
    table: Table,
    explicit_header: bool,
    summary: Value,
}

enum Slot<T> {
    /// Discarded while its task still runs: the entry stays (and counts toward the cap)
    /// until the task ends, so a loop of read and discard cannot pile up work.
    Discarded,
    Running,
    Ready(T),
    Failed(ApiError),
}

struct TableEntry {
    created: Instant,
    slot: Slot<Arc<TableData>>,
}

struct PlanData {
    plan: tokio::sync::Mutex<BatchPlan>,
    summary: Value,
    sample: Vec<Value>,
    invalid: Vec<Value>,
    startable: bool,
    invalid_count: u32,
}

impl TableEntry {
    /// Held while fresh, and for as long as its task runs (running or discarded).
    fn keeps(&self) -> bool {
        matches!(self.slot, Slot::Running | Slot::Discarded) || self.created.elapsed() < TTL
    }
}

struct PlanEntry {
    created: Instant,
    slot: Slot<Arc<PlanData>>,
}

impl PlanEntry {
    fn keeps(&self) -> bool {
        matches!(self.slot, Slot::Running | Slot::Discarded) || self.created.elapsed() < TTL
    }
}

/// The cached tables and plans and the batch service behind the methods.
pub struct State {
    svc: Arc<BatchService>,
    tables: Mutex<HashMap<String, TableEntry>>,
    plans: Mutex<HashMap<String, PlanEntry>>,
    work: Arc<Semaphore>,
    /// How many mutating effects ran (after the key check); tests read it.
    #[doc(hidden)]
    pub effects: std::sync::atomic::AtomicUsize,
    /// How long `batch.read` waits before it answers `running`, in milliseconds.
    #[doc(hidden)]
    pub read_wait_ms: std::sync::atomic::AtomicU64,
}

impl State {
    /// Take every parse and plan slot (tests keep background work waiting with it).
    #[doc(hidden)]
    pub fn hold_work(&self) -> Vec<tokio::sync::OwnedSemaphorePermit> {
        (0..WORK_SLOTS)
            .filter_map(|_| Arc::clone(&self.work).try_acquire_owned().ok())
            .collect()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

// ---- errors ----------------------------------------------------------------------------------

/// The wire error of a batch layer error. Built from constants: no message of the batch
/// layer (which may name a field) reaches the caller, and no value ever does.
#[must_use]
pub fn api_error(e: &BatchError) -> ApiError {
    match e {
        BatchError::Core(c) if c.code == reyin_model::ErrorCode::EBatchNotFound => {
            ApiError::not_found()
        }
        BatchError::Data(_) => ApiError::assigned(-32030, "the data could not be read or mapped")
            .with_reyin_code(e.code().as_str()),
        BatchError::Template(_) => ApiError::assigned(-32031, "the template is not valid")
            .with_reyin_code(e.code().as_str()),
        BatchError::InvalidSpec { field } => {
            ApiError::param(field, "invalid", "the value is not valid for this batch")
        }
        BatchError::TooLarge { .. } => ApiError::limit("the batch is larger than a limit allows"),
        BatchError::InvalidState { .. } | BatchError::InvalidRowState { .. } => {
            ApiError::assigned(-32011, "the batch is not in a state that allows this")
        }
        BatchError::IdempotencyConflict => ApiError::batch_idempotency_conflict(),
        BatchError::PlanExpired => ApiError::assigned(-32033, "the plan or table has expired")
            .with_reyin_code("E_BATCH_PLAN_EXPIRED"),
        BatchError::NotResumable => ApiError::assigned(
            -32032,
            "the batch cannot be resumed: its values were not stored",
        )
        .with_reyin_code(e.code().as_str()),
        BatchError::Unknown => ApiError::not_found(),
        BatchError::Busy | BatchError::Store(_) => ApiError::unavailable(),
        other => ApiError::assigned(-32034, "the print engine refused")
            .with_reyin_code(other.code().as_str()),
    }
}

fn service_error(e: ServiceError) -> ApiError {
    match e {
        ServiceError::Batch(b) => api_error(&b),
        ServiceError::TooManyActive => {
            ApiError::limit("too many batches are active").with_retry_after_ms(5_000)
        }
    }
}

fn data_error(e: reyin_data::DataError) -> ApiError {
    let code = reyin_model::Error::from(e).code;
    ApiError::assigned(-32030, "the data could not be read or mapped")
        .with_reyin_code(code.as_str())
}

// ---- ids -------------------------------------------------------------------------------------

pub(crate) fn wire_id(id: &BatchId) -> String {
    format!("bat_{}", id.as_str().to_ascii_lowercase())
}

fn parse_batch(text: &str) -> Result<BatchId, ApiError> {
    text.strip_prefix("bat_")
        .and_then(|rest| rest.to_ascii_uppercase().parse::<BatchId>().ok())
        .ok_or_else(ApiError::not_found)
}

fn param_str<'a>(params: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    params.get(name).and_then(Value::as_str)
}

fn batch_param(params: &Map<String, Value>) -> Result<BatchId, ApiError> {
    parse_batch(param_str(params, "batch_id").unwrap_or(""))
}

// ---- registration ----------------------------------------------------------------------------

const BATCH: &[Field] = &[Field::required("batch_id", Kind::Id("bat_"))];
const READ: &[Field] = &[
    Field::required("source", Kind::InputRef),
    Field::required("options", Kind::Object),
];
const PLAN: &[Field] = &[
    Field::required("table_id", Kind::Id("tbl_")),
    Field::optional("template", Kind::Str(256)),
    Field::optional("template_source", Kind::InputRef),
    Field::optional("mapping", Kind::InputRef),
    Field::optional("preset_id", Kind::Str(128)),
    Field::required("printer", Kind::Str(128)),
    Field::optional("options", Kind::Object),
];
const PREVIEW: &[Field] = &[
    Field::required("plan_id", Kind::Id("pln_")),
    Field::optional("kind", Kind::Str(16)),
    Field::optional("cursor", Kind::Str(16)),
    Field::optional("limit", Kind::Int(1, 100)),
];
const START: &[Field] = &[
    Field::required("plan_id", Kind::Id("pln_")),
    Field::optional("accept_invalid", Kind::Bool),
    Field::optional("start_mode", Kind::Str(16)),
];
const STATUS: &[Field] = &[
    Field::optional("batch_id", Kind::Id("bat_")),
    Field::optional("plan_id", Kind::Id("pln_")),
    Field::optional("table_id", Kind::Id("tbl_")),
    Field::optional("since_seq", Kind::Int(0, i64::MAX)),
];
const ROWS: &[Field] = &[
    Field::optional("batch_id", Kind::Id("bat_")),
    Field::optional("plan_id", Kind::Id("pln_")),
    Field::optional("states", Kind::Array(8)),
    Field::optional("cursor", Kind::Str(16)),
    Field::optional("limit", Kind::Int(1, 100)),
];
const LIST: &[Field] = &[
    Field::optional("states", Kind::Array(8)),
    Field::optional("cursor", Kind::Str(16)),
    Field::optional("limit", Kind::Int(1, 100)),
];
const RETRY: &[Field] = &[
    Field::required("batch_id", Kind::Id("bat_")),
    Field::optional("scope", Kind::Str(32)),
    Field::optional("repin_now", Kind::Bool),
];
const RESOLVE: &[Field] = &[
    Field::required("batch_id", Kind::Id("bat_")),
    Field::required("from", Kind::Str(32)),
    Field::optional("label", Kind::Int(1, 1000)),
];
const DISCARD: &[Field] = &[
    Field::optional("table_id", Kind::Id("tbl_")),
    Field::optional("plan_id", Kind::Id("pln_")),
];

macro_rules! handler {
    ($state:expr, $f:path) => {{
        let state = Arc::clone($state);
        let h: Handler = Arc::new(
            move |call: Call| -> BoxFuture<Result<Reply, HandlerError>> {
                let state = Arc::clone(&state);
                Box::pin(async move { $f(state, call).await })
            },
        );
        h
    }};
}

/// Register the batch methods over a service.
///
/// # Errors
/// A [`RegistryError`] when a name is taken.
pub fn register(
    registry: &mut Registry,
    svc: Arc<BatchService>,
) -> Result<Arc<State>, RegistryError> {
    let state = Arc::new(State {
        svc,
        tables: Mutex::new(HashMap::new()),
        plans: Mutex::new(HashMap::new()),
        work: Arc::new(Semaphore::new(WORK_SLOTS)),
        effects: std::sync::atomic::AtomicUsize::new(0),
        read_wait_ms: std::sync::atomic::AtomicU64::new(
            u64::try_from(READ_WAIT.as_millis()).unwrap_or(5000),
        ),
    });
    let m = |name, mutating, idem, fields| MethodSpec {
        name,
        mutating,
        idem,
        fields,
    };
    registry.register(
        m("batch.read", false, Idem::None, READ),
        handler!(&state, read),
    )?;
    registry.register(
        m("batch.plan", false, Idem::None, PLAN),
        handler!(&state, plan),
    )?;
    registry.register(
        m("batch.preview", false, Idem::None, PREVIEW),
        handler!(&state, preview),
    )?;
    registry.register(
        m("batch.start", true, Idem::Required, START),
        handler!(&state, start),
    )?;
    registry.register(
        m("batch.status", false, Idem::None, STATUS),
        handler!(&state, status),
    )?;
    registry.register(
        m("batch.rows", false, Idem::None, ROWS),
        handler!(&state, rows),
    )?;
    registry.register(
        m("batch.list", false, Idem::None, LIST),
        handler!(&state, list),
    )?;
    registry.register(
        m("batch.pause", true, Idem::Accepts, BATCH),
        handler!(&state, pause),
    )?;
    registry.register(
        m("batch.resume", true, Idem::Accepts, BATCH),
        handler!(&state, resume),
    )?;
    registry.register(
        m("batch.release", true, Idem::Accepts, BATCH),
        handler!(&state, release),
    )?;
    registry.register(
        m("batch.cancel", true, Idem::Accepts, BATCH),
        handler!(&state, cancel),
    )?;
    registry.register(
        m("batch.retry", true, Idem::Required, RETRY),
        handler!(&state, retry),
    )?;
    registry.register(
        m("batch.resolve", true, Idem::Required, RESOLVE),
        handler!(&state, resolve),
    )?;
    registry.register(
        m("batch.delete", true, Idem::Required, BATCH),
        handler!(&state, delete),
    )?;
    registry.register(
        m("batch.discard", false, Idem::None, DISCARD),
        handler!(&state, discard),
    )?;
    Ok(state)
}

// ---- read ------------------------------------------------------------------------------------

fn check_keys(
    obj: &Map<String, Value>,
    allowed: &[&str],
    path: &'static str,
) -> Result<(), ApiError> {
    if obj.keys().all(|k| allowed.contains(&k.as_str())) {
        Ok(())
    } else {
        Err(ApiError::param(path, "unknown_member", "unknown member"))
    }
}

fn read_options(options: &Value) -> Result<(ReadOptions, bool), ApiError> {
    let bad = |c: &'static str, m: &'static str| ApiError::param("options", c, m);
    let obj = options
        .as_object()
        .ok_or_else(|| bad("wrong_type", "expected an object"))?;
    check_keys(obj, &["format", "delimiter", "header"], "options")?;
    let format = match obj.get("format").and_then(Value::as_str) {
        Some("csv") => reyin_data::Format::Csv,
        Some("tsv") => reyin_data::Format::Tsv,
        Some("json") => reyin_data::Format::Json,
        Some("ndjson") => reyin_data::Format::Ndjson,
        _ => return Err(bad("invalid_format", "format is csv, tsv, json or ndjson")),
    };
    let mut o = ReadOptions::for_format(format);
    let (mode, explicit) = match obj.get("header").and_then(Value::as_str) {
        None | Some("present") => (HeaderMode::Present, true),
        Some("absent") => (HeaderMode::Absent, true),
        Some("auto") => (HeaderMode::Auto, false),
        Some(_) => return Err(bad("invalid_header", "header is present, absent or auto")),
    };
    o.header = mode;
    if let Some(d) = obj.get("delimiter") {
        let byte = d
            .as_str()
            .filter(|s| s.len() == 1 && s.is_ascii())
            .and_then(|s| s.bytes().next())
            .ok_or_else(|| bad("invalid_delimiter", "delimiter is one ASCII character"))?;
        o.delimiter = Some(byte);
    }
    o.budget.wall_time = READ_WALL_TIME;
    Ok((o, explicit))
}

fn headers_json(table: &Table) -> (Vec<Value>, bool) {
    let mut out = Vec::new();
    let mut bytes = 0;
    for h in table.headers.iter().take(512) {
        let text: String = h.chars().take(128).collect();
        bytes += text.len() + 4;
        if bytes > MAX_HEADERS_BYTES {
            return (out, true);
        }
        out.push(Value::String(text));
    }
    (out, table.headers.len() > 512)
}

fn table_summary(table: &Table) -> Value {
    let (headers, truncated) = headers_json(table);
    let errors = table
        .diagnostics
        .iter()
        .filter(|d| matches!(d.severity, reyin_data::Severity::Error))
        .count();
    json!({
        "format": table.source.format.as_str(),
        "rows": table.rows.len(),
        "columns": table.headers.len(),
        "headers": headers,
        "headers_truncated": truncated,
        "header_needs_confirmation": table.header_decision.needs_confirmation,
        "report": {"diagnostics": table.diagnostics.len(), "errors": errors},
    })
}

async fn read(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let source = InputRef::parse(call.params.get("source").unwrap_or(&Value::Null))?;
    let (options, explicit) = read_options(call.params.get("options").unwrap_or(&Value::Null))?;
    let data = call
        .ctx
        .read_input(source, crate::api::input::MAX_INPUT_BYTES)
        .await?;
    let id = new_id("tbl_").ok_or_else(ApiError::unavailable)?;
    {
        let mut tables = lock(&s.tables);
        tables.retain(|_, e| e.keeps());
        if tables.len() >= MAX_TABLES {
            return Err(ApiError::limit("too many tables are held")
                .with_retry_after_ms(5_000)
                .into());
        }
        tables.insert(
            id.clone(),
            TableEntry {
                created: Instant::now(),
                slot: Slot::Running,
            },
        );
    }
    let (done_tx, mut done_rx) = watch::channel(false);
    let state = Arc::clone(&s);
    let task_id = id.clone();
    tokio::spawn(async move {
        let outcome = parse_table(&state, data.bytes, options, explicit).await;
        let mut tables = lock(&state.tables);
        if matches!(tables.get(&task_id).map(|e| &e.slot), Some(Slot::Discarded)) {
            tables.remove(&task_id);
        } else if let Some(entry) = tables.get_mut(&task_id) {
            entry.slot = match outcome {
                Ok(d) => Slot::Ready(d),
                Err(e) => Slot::Failed(e),
            };
        }
        drop(tables);
        let _ = done_tx.send(true);
    });
    let wait = Duration::from_millis(s.read_wait_ms.load(std::sync::atomic::Ordering::Relaxed));
    let _ = tokio::time::timeout(wait, done_rx.wait_for(|d| *d)).await;
    Ok(Reply::new(table_view(&s, &id)?).target(id))
}

async fn parse_table(
    s: &Arc<State>,
    bytes: Vec<u8>,
    options: ReadOptions,
    explicit: bool,
) -> Result<Arc<TableData>, ApiError> {
    let _permit = s.work.acquire().await.map_err(|_| ApiError::internal())?;
    let table =
        tokio::task::spawn_blocking(move || reyin_data::read(Source::Bytes(&bytes), &options))
            .await
            .map_err(|_| ApiError::internal())?
            .map_err(data_error)?;
    let summary = table_summary(&table);
    Ok(Arc::new(TableData {
        table,
        explicit_header: explicit,
        summary,
    }))
}

fn table_view(s: &State, id: &str) -> Result<Value, ApiError> {
    let mut tables = lock(&s.tables);
    tables.retain(|_, e| e.keeps());
    let entry = tables.get(id).ok_or_else(expired)?;
    let remaining = TTL.saturating_sub(entry.created.elapsed()).as_secs();
    let expires = now_secs() + i64::try_from(remaining).unwrap_or(0);
    match &entry.slot {
        Slot::Discarded => Err(expired()),
        Slot::Running => {
            Ok(json!({"table_id": id, "state": "running", "seq": 1, "expires_at": expires}))
        }
        Slot::Failed(e) => Err(e.clone()),
        Slot::Ready(d) => {
            let mut v = d.summary.clone();
            if let Some(o) = v.as_object_mut() {
                o.insert("table_id".into(), json!(id));
                o.insert("state".into(), json!("ready"));
                o.insert("seq".into(), json!(2));
                o.insert("expires_at".into(), json!(expires));
            }
            Ok(v)
        }
    }
}

fn expired() -> ApiError {
    ApiError::assigned(-32033, "the plan or table has expired")
        .with_reyin_code("E_BATCH_PLAN_EXPIRED")
}

// ---- plan ------------------------------------------------------------------------------------

struct PlanParams {
    copies: u32,
    chunk_size: u32,
    range: Option<RowRange>,
    confirm_header: bool,
}

fn plan_options(options: Option<&Value>) -> Result<PlanParams, ApiError> {
    let mut p = PlanParams {
        copies: 1,
        chunk_size: 500,
        range: None,
        confirm_header: false,
    };
    let Some(v) = options else { return Ok(p) };
    let bad = |c: &'static str| ApiError::param("options", c, "the value is not valid");
    let obj = v.as_object().ok_or_else(|| bad("wrong_type"))?;
    check_keys(
        obj,
        &["copies", "chunk_size", "range", "confirm_header"],
        "options",
    )?;
    let int = |name: &str| -> Result<Option<u32>, ApiError> {
        match obj.get(name) {
            None => Ok(None),
            Some(n) => n
                .as_u64()
                .filter(|n| (1..=1000).contains(n))
                .and_then(|n| u32::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| bad("out_of_range")),
        }
    };
    p.copies = int("copies")?.unwrap_or(1);
    p.chunk_size = int("chunk_size")?.unwrap_or(500);
    if let Some(r) = obj.get("range") {
        let r = r.as_object().ok_or_else(|| bad("wrong_type"))?;
        check_keys(r, &["first", "last"], "options")?;
        let n = |name: &str| {
            r.get(name)
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
        };
        let first = n("first").ok_or_else(|| bad("invalid_range"))?;
        let last = match r.get("last") {
            None => None,
            Some(_) => Some(n("last").ok_or_else(|| bad("invalid_range"))?),
        };
        p.range = Some(RowRange::new(first, last));
    }
    match obj.get("confirm_header") {
        None => {}
        Some(Value::Bool(b)) => p.confirm_header = *b,
        Some(_) => return Err(bad("wrong_type")),
    }
    Ok(p)
}

async fn doc_of(s: &State, call: &Call) -> Result<reyin_model::label::LabelDocument, ApiError> {
    let id = param_str(&call.params, "template");
    let file = call.params.get("template_source");
    match (id, file) {
        (Some(id), None) => {
            if id.starts_with("builtin:") {
                reyin::templates::builtin::get(id)
                    .ok_or_else(|| ApiError::param("template", "unknown", "no such template"))
            } else {
                let host = CorePlanHost::new(s.svc.manager());
                host.template(id)
                    .await
                    .map_err(|e| {
                        ApiError::assigned(-32034, "the print engine refused")
                            .with_reyin_code(e.code.as_str())
                    })?
                    .ok_or_else(|| ApiError::param("template", "unknown", "no such template"))
            }
        }
        (None, Some(v)) => {
            let data = call
                .ctx
                .read_input(InputRef::parse(v)?, MAX_DOC_BYTES)
                .await?;
            reyin_model::label::LabelDocument::from_json_slice(&data.bytes)
                .map_err(|_| ApiError::assigned(-32031, "the template is not valid"))
        }
        _ => Err(ApiError::param(
            "template",
            "one_of",
            "give exactly one of template and template_source",
        )),
    }
}

async fn mapping_of(s: &State, call: &Call) -> Result<ColumnMapping, ApiError> {
    let bad = |c: &'static str| ApiError::param("mapping", c, "the mapping is not valid");
    match (
        call.params.get("mapping"),
        param_str(&call.params, "preset_id"),
    ) {
        (Some(v), None) => {
            let data = call
                .ctx
                .read_input(InputRef::parse(v)?, MAX_DOC_BYTES)
                .await?;
            Ok(MappingPreset::parse(&data.bytes)
                .map_err(|_| bad("invalid"))?
                .mapping)
        }
        (None, Some(id)) => {
            let store = FsPresetStore::new(s.svc.data_dir().join("mapping-presets"));
            let id = PresetId::new(id).map_err(|_| bad("invalid_id"))?;
            tokio::task::spawn_blocking(move || store.load(&id))
                .await
                .map_err(|_| ApiError::internal())?
                .map(|p| p.mapping)
                .map_err(|_| ApiError::not_found())
        }
        _ => Err(ApiError::param(
            "mapping",
            "one_of",
            "give exactly one of mapping and preset_id",
        )),
    }
}

async fn plan(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let table_id = param_str(&call.params, "table_id").unwrap_or("").to_owned();
    let table = {
        let mut tables = lock(&s.tables);
        tables.retain(|_, e| e.keeps());
        match tables.get(&table_id).map(|e| &e.slot) {
            None | Some(Slot::Discarded) => return Err(expired().into()),
            Some(Slot::Running) => {
                return Err(ApiError::assigned(-32011, "the table is still being read")
                    .with_retry_after_ms(500)
                    .into());
            }
            Some(Slot::Failed(e)) => return Err(e.clone().into()),
            Some(Slot::Ready(d)) => Arc::clone(d),
        }
    };
    let options = plan_options(call.params.get("options"))?;
    let doc = doc_of(&s, &call).await?;
    let mapping = mapping_of(&s, &call).await?;
    let printer = param_str(&call.params, "printer").unwrap_or("").to_owned();
    let id = new_id("pln_").ok_or_else(ApiError::unavailable)?;
    {
        let mut plans = lock(&s.plans);
        plans.retain(|_, e| e.keeps());
        if plans.len() >= MAX_PLANS {
            return Err(ApiError::limit("too many plans are held")
                .with_retry_after_ms(5_000)
                .into());
        }
        plans.insert(
            id.clone(),
            PlanEntry {
                created: Instant::now(),
                slot: Slot::Running,
            },
        );
    }
    let state = Arc::clone(&s);
    let task_id = id.clone();
    tokio::spawn(async move {
        let outcome = make_plan(&state, table, doc, mapping, printer, options).await;
        let mut plans = lock(&state.plans);
        if matches!(plans.get(&task_id).map(|e| &e.slot), Some(Slot::Discarded)) {
            plans.remove(&task_id);
        } else if let Some(entry) = plans.get_mut(&task_id) {
            entry.slot = match outcome {
                Ok(d) => Slot::Ready(d),
                Err(e) => Slot::Failed(e),
            };
        }
    });
    Ok(Reply::new(plan_view(&s, &id)?).target(id))
}

async fn make_plan(
    s: &Arc<State>,
    table: Arc<TableData>,
    doc: reyin_model::label::LabelDocument,
    mapping: ColumnMapping,
    printer: String,
    options: PlanParams,
) -> Result<Arc<PlanData>, ApiError> {
    let _permit = s.work.acquire().await.map_err(|_| ApiError::internal())?;
    let variables = doc.variables.clone();
    let t = Arc::clone(&table);
    let records = tokio::task::spawn_blocking(move || {
        let mut v = ValidateOptions::default();
        v.untrusted = true;
        reyin_data::map(&t.table, &mapping, &variables, &v)
    })
    .await
    .map_err(|_| ApiError::internal())?
    .map_err(data_error)?;
    let manager = s.svc.manager();
    let known = manager
        .printers()
        .await
        .into_iter()
        .any(|p| p.id.0 == printer);
    if !known {
        return Err(ApiError::not_found());
    }
    let mut spec = BatchSpec::new(
        TemplateRef::Document(Box::new(doc)),
        records,
        PrinterId(printer),
    );
    spec.copies = options.copies;
    spec.chunk_size = options.chunk_size;
    spec.range = options.range;
    spec.render_time = Some(time::OffsetDateTime::now_utc());
    spec.header_confirmed = table.explicit_header || options.confirm_header;
    spec.title = "control api batch".to_owned();
    let mut budget = Budget::default();
    budget.wall_time = PLAN_WALL_TIME;
    // Always unattended: a control-API call is never a person at a keyboard.
    let plan = plan_batch(
        &CorePlanHost::new(manager),
        &reyin::templates::Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &budget,
    )
    .await
    .map_err(|e| api_error(&e))?;
    Ok(Arc::new(plan_data(plan)))
}

fn plan_data(plan: BatchPlan) -> PlanData {
    let p = plan.preview();
    let sample: Vec<Value> = p
        .sample
        .iter()
        .map(|r| {
            json!({
                "row_no": r.row_no,
                "texts": r.texts.iter().map(|t| if t.masked {
                    json!({"element": t.element_id, "masked": true})
                } else {
                    json!({"element": t.element_id, "text": t.text, "truncated": t.truncated})
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    let invalid: Vec<Value> = p
        .invalid_rows
        .iter()
        .map(|r| {
            json!({
                "row_no": r.row_no,
                "source_line": r.source_line,
                "kind": format!("{:?}", r.issue.kind),
                "code": r.issue.code.as_str(),
                "data_code": r.issue.data_code,
                "variable": r.issue.variable,
                "message": r.issue.message,
            })
        })
        .collect();
    let summary = json!({
        "counts": {"selected": p.selected, "ready": p.ready, "invalid": p.invalid},
        "labels": p.physical_labels,
        "chunks": p.chunks,
        "contains_secrets": p.contains_secrets,
        "untrusted_values": p.untrusted_values,
        "origin": "unattended",
        "startable": p.startable,
        "blocking": p.blocking.iter().map(|b| json!({
            "slug": b.slug,
            "printer": b.printer.as_ref().map(|x| x.0.clone()),
            "element": b.element,
        })).collect::<Vec<_>>(),
        "notices": p.notices.iter().map(|n| json!({"slug": n.slug, "text": n.text})).collect::<Vec<_>>(),
        "counter_preview": p.counters.iter().map(|c| json!({
            "name": c.name, "first": c.first, "next_after": c.next_after, "illustrative": c.illustrative,
        })).collect::<Vec<_>>(),
        "first_invalid": invalid.iter().take(50).cloned().collect::<Vec<_>>(),
        "sample_rows": sample.len(),
        "invalid_listed": invalid.len(),
    });
    let (startable, invalid_count) = (p.startable, p.invalid);
    PlanData {
        plan: tokio::sync::Mutex::new(plan),
        summary,
        sample,
        invalid,
        startable,
        invalid_count,
    }
}

fn plan_view(s: &State, id: &str) -> Result<Value, ApiError> {
    let mut plans = lock(&s.plans);
    plans.retain(|_, e| e.keeps());
    let entry = plans.get(id).ok_or_else(expired)?;
    let remaining = TTL.saturating_sub(entry.created.elapsed()).as_secs();
    let expires = now_secs() + i64::try_from(remaining).unwrap_or(0);
    match &entry.slot {
        Slot::Discarded => Err(expired()),
        Slot::Running => {
            Ok(json!({"plan_id": id, "state": "running", "seq": 1, "expires_at": expires}))
        }
        Slot::Failed(e) => Err(e.clone()),
        Slot::Ready(d) => {
            let mut v = d.summary.clone();
            if let Some(o) = v.as_object_mut() {
                o.insert("plan_id".into(), json!(id));
                o.insert("state".into(), json!("ready"));
                o.insert("seq".into(), json!(2));
                o.insert("expires_at".into(), json!(expires));
            }
            Ok(v)
        }
    }
}

fn ready_plan(s: &State, id: &str) -> Result<Arc<PlanData>, ApiError> {
    let mut plans = lock(&s.plans);
    plans.retain(|_, e| e.keeps());
    match plans.get(id).map(|e| &e.slot) {
        None | Some(Slot::Discarded) => Err(expired()),
        Some(Slot::Running) => {
            Err(ApiError::assigned(-32011, "the plan is still running").with_retry_after_ms(500))
        }
        Some(Slot::Failed(e)) => Err(e.clone()),
        Some(Slot::Ready(d)) => Ok(Arc::clone(d)),
    }
}

// ---- paging ----------------------------------------------------------------------------------

fn parse_cursor(call: &Call) -> Result<usize, ApiError> {
    match param_str(&call.params, "cursor") {
        None => Ok(0),
        Some(c) => c
            .strip_prefix('n')
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| ApiError::param("cursor", "invalid_cursor", "the cursor is not valid")),
    }
}

fn limit_of(call: &Call) -> usize {
    call.params
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(50)
}

fn page(items: &[Value], call: &Call) -> Result<(Vec<Value>, Option<String>), ApiError> {
    let start = parse_cursor(call)?;
    let limit = limit_of(call);
    let mut out = Vec::new();
    let mut bytes = 0;
    let mut i = start;
    while i < items.len() && out.len() < limit {
        let item = &items[i];
        bytes += item.to_string().len();
        if bytes > PAGE_BYTES && !out.is_empty() {
            break;
        }
        out.push(item.clone());
        i += 1;
    }
    let next = (i < items.len()).then(|| format!("n{i}"));
    Ok((out, next))
}

async fn preview(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let id = param_str(&call.params, "plan_id").unwrap_or("");
    let data = ready_plan(&s, id)?;
    let (key, items) = match param_str(&call.params, "kind") {
        None | Some("sample") => ("rows", &data.sample),
        Some("invalid") => ("invalid", &data.invalid),
        Some(_) => {
            return Err(ApiError::param("kind", "invalid", "kind is sample or invalid").into());
        }
    };
    let (rows, next) = page(items, &call)?;
    Ok(Reply::new(
        json!({"plan_id": id, key: rows, "next_cursor": next}),
    ))
}

// ---- start -----------------------------------------------------------------------------------

async fn start(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let plan_id = param_str(&call.params, "plan_id").unwrap_or("").to_owned();
    let key = call.ctx.idempotency_key.clone().ok_or_else(|| {
        ApiError::param("idempotency_key", "missing", "required member is missing")
    })?;
    let accept_invalid = call
        .params
        .get("accept_invalid")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mode = match param_str(&call.params, "start_mode") {
        None | Some("immediate") => StartMode::Immediate,
        Some("pending") => StartMode::Pending,
        Some(_) => {
            return Err(ApiError::param(
                "start_mode",
                "invalid",
                "start_mode is immediate or pending",
            )
            .into());
        }
    };
    let data = match ready_plan(&s, &plan_id) {
        Ok(d) => d,
        Err(e) if e.code() == -32033 => {
            // The plan is gone (it expired, or the daemon restarted after the batch was
            // made): the key names the batch, and a retry gets it back, never a second one.
            return match s.svc.by_key(&key).await {
                Ok(Some(id)) => {
                    let (rec, seq) = s.svc.record(&id).await.map_err(|e| api_error(&e))?;
                    Ok(started_reply(&id, rec.state.as_str(), seq, false))
                }
                Ok(None) => Err(e.into()),
                Err(e) => Err(api_error(&e).into()),
            };
        }
        Err(e) => return Err(e.into()),
    };
    if !data.startable {
        let none_ready = data.summary["counts"]["ready"] == 0;
        let text = if none_ready {
            "no row of the plan can be printed; see the invalid rows"
        } else {
            "the plan has a blocking finding"
        };
        return Err(ApiError::assigned(-32034, text)
            .with_reyin_code("E_UNSUPPORTED_OPTION")
            .into());
    }
    if data.invalid_count > 0 && !accept_invalid {
        return Err(ApiError::assigned(
            -32011,
            "the plan has invalid rows; pass accept_invalid to skip them",
        )
        .into());
    }
    // One start of a plan at a time; the journal dedupes on the key.
    let mut plan = data.plan.lock().await;
    let (id, started) = s
        .svc
        .start_plan(&mut plan, &key, mode)
        .await
        .map_err(service_error)?;
    drop(plan);
    if started.id_created {
        lock(&s.plans).remove(&plan_id);
    }
    Ok(started_reply(
        &id,
        &started.state.to_string(),
        started.seq,
        started.id_created,
    ))
}

fn started_reply(id: &BatchId, state: &str, seq: u64, created: bool) -> Reply {
    let wire = wire_id(id);
    Reply::new(json!({"batch_id": wire, "state": state, "seq": seq, "created": created}))
        .target(wire)
}

// ---- status, rows, list ----------------------------------------------------------------------

fn counts_json(c: &reyin_core::batch_log::RowCounts) -> Value {
    json!({
        "pending": c.pending, "queued": c.queued, "printing": c.printing,
        "printed": c.printed, "failed": c.failed, "skipped": c.skipped,
        "interrupted": c.interrupted,
    })
}

/// The kind of a stored pause reason (`restart`, `shutdown`, `user`, `error`, `printer`).
fn pause_kind(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn record_json(r: &reyin_core::batch_log::BatchRecord, seq: u64) -> Result<Value, ApiError> {
    let id: BatchId = r.id.parse().map_err(|_| ApiError::internal())?;
    Ok(json!({
        "batch_id": wire_id(&id),
        "state": r.state.as_str(),
        "pause_reason": r.pause_reason.as_deref().map(pause_kind),
        "seq": seq,
        "counts": counts_json(&r.counts),
        "rows": r.row_total,
        "labels": r.label_total,
        "resumable": r.resumable,
        "contains_secrets": r.contains_secrets,
        "printer": r.printer.0,
        "error": r.error_code.map(|c| c.as_str()),
        "started_at": r.created.unix_timestamp(),
        "updated_at": r.updated.unix_timestamp(),
    }))
}

async fn status(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let p = &call.params;
    let given = ["batch_id", "plan_id", "table_id"]
        .iter()
        .filter(|k| p.contains_key(**k))
        .count();
    if given != 1 {
        return Err(ApiError::param(
            "batch_id",
            "one_of",
            "give exactly one of batch_id, plan_id and table_id",
        )
        .into());
    }
    if let Some(t) = param_str(p, "table_id") {
        return Ok(Reply::new(table_view(&s, t)?));
    }
    if let Some(t) = param_str(p, "plan_id") {
        return Ok(Reply::new(plan_view(&s, t)?));
    }
    let id = batch_param(p)?;
    let (rec, seq) = s.svc.record(&id).await.map_err(|e| api_error(&e))?;
    if let Some(since) = p.get("since_seq").and_then(Value::as_u64)
        && since >= seq
    {
        return Ok(Reply::new(
            json!({"batch_id": wire_id(&id), "unchanged": true, "seq": seq}),
        ));
    }
    Ok(Reply::new(record_json(&rec, seq)?))
}

fn states_filter(call: &Call) -> Result<Vec<String>, ApiError> {
    let Some(v) = call.params.get("states") else {
        return Ok(Vec::new());
    };
    v.as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            x.as_str()
                .map(str::to_owned)
                .ok_or_else(|| ApiError::param("states", "wrong_type", "expected strings"))
        })
        .collect()
}

async fn rows(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let p = &call.params;
    if p.contains_key("batch_id") == p.contains_key("plan_id") {
        return Err(ApiError::param(
            "batch_id",
            "one_of",
            "give exactly one of batch_id and plan_id",
        )
        .into());
    }
    if let Some(pid) = param_str(p, "plan_id") {
        let data = ready_plan(&s, pid)?;
        let rows: Vec<Value> = data
            .invalid
            .iter()
            .map(|r| {
                json!({
                    "row_no": r["row_no"], "source_line": r["source_line"],
                    "state": "invalid", "error_code": r["code"],
                })
            })
            .collect();
        let (rows, next) = page(&rows, &call)?;
        return Ok(Reply::new(json!({"rows": rows, "next_cursor": next})));
    }
    let id = batch_param(p)?;
    let mut filter = RowFilter::default();
    for name in states_filter(&call)? {
        filter.states.push(
            LogRowState::parse(&name)
                .ok_or_else(|| ApiError::param("states", "invalid", "not a row state"))?,
        );
    }
    let limit = limit_of(&call);
    filter.limit = u32::try_from(limit + 1).unwrap_or(101);
    filter.from_row = match param_str(p, "cursor") {
        None => None,
        Some(c) => Some(
            c.strip_prefix('r')
                .and_then(|n| n.parse::<u32>().ok())
                .ok_or_else(|| {
                    ApiError::param("cursor", "invalid_cursor", "the cursor is not valid")
                })?,
        ),
    };
    let mut found = s.svc.rows(&id, filter).await.map_err(|e| api_error(&e))?;
    let next = (found.len() > limit).then(|| format!("r{}", found[limit].row_no));
    found.truncate(limit);
    let rows: Vec<Value> = found
        .iter()
        .map(|r| {
            json!({
                "row_no": r.row_no,
                "source_line": r.source_line,
                "state": r.state.as_str(),
                "error_code": r.error_code.map(|c| c.as_str()),
                "job_id": r.job.as_ref().map(|j| j.0.to_string()),
            })
        })
        .collect();
    Ok(Reply::new(json!({"rows": rows, "next_cursor": next})))
}

async fn list(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let wanted = states_filter(&call)?;
    let start = parse_cursor(&call)?;
    let limit = limit_of(&call);
    let all = s
        .svc
        .unfinished_records()
        .await
        .map_err(|e| api_error(&e))?;
    let mut items = Vec::new();
    for r in all
        .iter()
        .filter(|r| wanted.is_empty() || wanted.iter().any(|w| w == r.state.as_str()))
    {
        let id: BatchId = r.id.parse().map_err(|_| ApiError::internal())?;
        items.push(json!({
            "batch_id": wire_id(&id),
            "state": r.state.as_str(),
            "created_at": r.created.unix_timestamp(),
            "counts": counts_json(&r.counts),
        }));
    }
    let end = (start + limit).min(items.len());
    let next = (end < items.len()).then(|| format!("n{end}"));
    let batches = items.get(start..end).unwrap_or_default().to_vec();
    Ok(Reply::new(json!({"batches": batches, "next_cursor": next})))
}

// ---- mutations with the key ledger -----------------------------------------------------------

/// Run an effect once per idempotency key. With a key, the intent is written to the ledger
/// before the effect: a retry after a crash finds it and never runs the effect again (the
/// outcome is then reported unknown unless it was recorded). Without a key the effect runs
/// as it is: these state changes (pause, resume, release, cancel) repeat harmlessly.
async fn deduped<F>(
    s: &State,
    method: &'static str,
    key: Option<IdemKey>,
    effect: F,
) -> Result<Reply, HandlerError>
where
    F: std::future::Future<Output = Result<Value, BatchError>>,
{
    let target_of = |v: &Value| {
        v.get("batch_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let Some(key) = key else {
        s.effects.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        return match effect.await {
            Ok(v) => {
                let t = target_of(&v);
                Ok(Reply::new(v).target(t))
            }
            Err(e) if definitely_no_effect(&e) => Err(api_error(&e).into()),
            Err(_) => Err(HandlerError::Ambiguous),
        };
    };
    let IdemKey {
        key,
        fingerprint: fp,
    } = key;
    let ledger = Arc::clone(s.svc.ledger());
    let (k, l) = (key.clone(), Arc::clone(&ledger));
    let claim = tokio::task::spawn_blocking(move || l.claim_bound(method, &k, &fp))
        .await
        .map_err(|_| HandlerError::from(ApiError::internal()))?
        .map_err(|e| {
            HandlerError::from(if e.kind() == std::io::ErrorKind::StorageFull {
                ApiError::limit(
                    "too many keyed calls have an unknown outcome; check them with batch.status and wait",
                )
                .with_retry_after_ms(60_000)
            } else {
                ApiError::unavailable()
            })
        })?;
    match claim {
        Claim::Done(mut v) => {
            if let Some(o) = v.as_object_mut() {
                o.insert("idempotent_replay".into(), Value::Bool(true));
            }
            let t = target_of(&v);
            return Ok(Reply::new(v).target(t));
        }
        Claim::Unknown => return Err(HandlerError::Ambiguous),
        Claim::Mismatch => return Err(ApiError::idempotency_mismatch().into()),
        Claim::Fresh => {}
    }
    s.effects.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let outcome = effect.await;
    let l = Arc::clone(&ledger);
    let k = key.clone();
    match outcome {
        Ok(v) => {
            let stored = v.clone();
            // A failed write leaves the intent: a retry then reports an unknown outcome
            // instead of running the effect again.
            let _ = tokio::task::spawn_blocking(move || l.finish(method, &k, &stored)).await;
            let t = target_of(&v);
            Ok(Reply::new(v).target(t))
        }
        Err(e) if definitely_no_effect(&e) => {
            let _ = tokio::task::spawn_blocking(move || l.release(method, &k)).await;
            Err(api_error(&e).into())
        }
        Err(_) => Err(HandlerError::Ambiguous),
    }
}

fn snap(id: &BatchId, st: crate::batch_service::Snapshot) -> Value {
    json!({"batch_id": wire_id(id), "state": st.state.to_string(), "seq": st.seq})
}

macro_rules! simple_op {
    ($name:ident, $method:literal, $op:ident) => {
        async fn $name(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
            let id = batch_param(&call.params)?;
            let key = call.ctx.idem_key();
            deduped(&s, $method, key, async {
                s.svc.$op(&id).await.map(|st| snap(&id, st))
            })
            .await
        }
    };
}

simple_op!(pause, "batch.pause", pause);
simple_op!(resume, "batch.resume", resume);
simple_op!(release, "batch.release", release);
simple_op!(cancel, "batch.cancel", cancel);

async fn retry(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let id = batch_param(&call.params)?;
    let scope = match param_str(&call.params, "scope") {
        None | Some("failed") => RetryScope::Failed,
        Some("failed_and_interrupted") => RetryScope::FailedAndInterrupted,
        Some(_) => {
            return Err(ApiError::param(
                "scope",
                "invalid",
                "scope is failed or failed_and_interrupted",
            )
            .into());
        }
    };
    let mut options = RetryOptions::with_scope(scope);
    options.repin_now = call
        .params
        .get("repin_now")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let key = call.ctx.idem_key();
    deduped(&s, "batch.retry", key, async {
        let (report, st) = s.svc.retry(&id, options).await?;
        let mut v = snap(&id, st);
        if let Some(o) = v.as_object_mut() {
            o.insert("requeued".into(), json!(report.retried));
        }
        Ok(v)
    })
    .await
}

async fn resolve(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let id = batch_param(&call.params)?;
    let label = call
        .params
        .get("label")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok());
    let from = match (param_str(&call.params, "from"), label) {
        (Some("first_unconfirmed"), None) => ResumeFrom::FirstUnconfirmed,
        (Some("skip"), None) => ResumeFrom::Skip,
        (Some("label"), Some(n)) => ResumeFrom::Label(n),
        _ => {
            return Err(ApiError::param(
                "from",
                "invalid",
                "from is first_unconfirmed, skip or label (with label)",
            )
            .into());
        }
    };
    let key = call.ctx.idem_key();
    deduped(&s, "batch.resolve", key, async {
        s.svc.resolve(&id, from).await.map(|st| snap(&id, st))
    })
    .await
}

async fn delete(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let id = batch_param(&call.params)?;
    let key = call.ctx.idem_key();
    deduped(&s, "batch.delete", key, async {
        s.svc.delete(&id).await?;
        Ok(json!({"batch_id": wire_id(&id), "deleted": true}))
    })
    .await
}

async fn discard(s: Arc<State>, call: Call) -> Result<Reply, HandlerError> {
    let p = &call.params;
    if p.contains_key("table_id") == p.contains_key("plan_id") {
        return Err(ApiError::param(
            "table_id",
            "one_of",
            "give exactly one of table_id and plan_id",
        )
        .into());
    }
    let (id, found) = if let Some(t) = param_str(p, "table_id") {
        (t, drop_entry(&mut lock(&s.tables), t, |e| &mut e.slot))
    } else {
        let t = param_str(p, "plan_id").unwrap_or("");
        (t, drop_entry(&mut lock(&s.plans), t, |e| &mut e.slot))
    };
    if !found {
        return Err(ApiError::not_found().into());
    }
    Ok(Reply::new(json!({"discarded": true})).target(id))
}

/// Remove a finished entry. An entry whose task still runs is marked discarded and stays
/// counted until the task ends. Returns whether the id was known (and not already discarded).
fn drop_entry<E, T>(
    map: &mut HashMap<String, E>,
    id: &str,
    slot: impl Fn(&mut E) -> &mut Slot<T>,
) -> bool {
    let Some(entry) = map.get_mut(id) else {
        return false;
    };
    match slot(entry) {
        Slot::Discarded => false,
        s @ Slot::Running => {
            *s = Slot::Discarded;
            true
        }
        _ => map.remove(id).is_some(),
    }
}
