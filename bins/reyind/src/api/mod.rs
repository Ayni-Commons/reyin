//! The control API dispatcher.
//!
//! The new method namespaces (`api.*`, `batch.*`, `flow.*`, `hooks.*`, `connection.*`)
//! go through [`Dispatcher`]; the seven legacy methods stay in `rpc`. The dispatcher is a
//! framework: it owns the method allow-list and registry, strict params validation,
//! the error model with the reserved code range, handler deadlines and bounded
//! concurrency, idempotency for mutating calls and one audit row per mutation. The batch
//! and flow methods register themselves into a [`Registry`]; none is
//! implemented here except `api.info`.
//!
//! Order of a call: method name allow-list, automation switch, registry lookup, strict
//! params, idempotency (mutating calls), then for a mutation an `attempted` audit row
//! (written before the handler; if it cannot be written the handler does not run and the
//! answer is not retryable), the handler under a deadline and a concurrency cap, and the
//! outcome row in the same transaction as the stored idempotent result. A mutation that
//! is still running at the 10 s deadline keeps running; a read is aborted, and its slot
//! is released only when the handler (and any blocking work it started through
//! [`Ctx::blocking`]) has really stopped. When the effect may have happened but the
//! outcome could not be recorded (a panic, [`HandlerError::Ambiguous`], a failed write),
//! the key stays blocked with the `outcome-unknown` error and an `error:ambiguous` audit
//! row, and the answer is `-32603`, not retryable. A key left in progress by a crash is
//! released at start, which is safe only because the daemon is the single writer.
//!
//! A client (one control connection) may hold at most [`MAX_PER_CLIENT`] of the
//! [`MAX_IN_FLIGHT`] slots, so one busy connection cannot starve the others (`-32012`).
//!
//! A control API call is never a local-origin start of a batch (a person at a keyboard):
//! this crate does not depend on `reyin-local-origin`, checked by the test
//! `build::control_api_is_never_local_origin`.

pub mod error;
pub mod input;
pub mod jobs;
pub mod schema;

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use reyin::automation::store::{AuditEntry, AutomationDb, Begin, MAX_RESULT_BYTES, StoreError};
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;

pub use error::{ApiError, ConflictKind, Issue, MAX_ISSUES};
pub use input::{InputData, InputDirs, InputDirsError, InputError, InputRef};
pub use jobs::{JobState, JobView, Jobs};
pub use schema::{Field, Kind};

/// The namespaces the dispatcher serves.
pub const NAMESPACES: &[&str] = &["api", "batch", "flow", "hooks", "connection", "automation"];
/// The seven frozen legacy methods (API 0), served by `rpc`.
pub const LEGACY_METHODS: &[&str] = &[
    "status",
    "printers",
    "add_manual",
    "forget",
    "jobs",
    "share",
    "pair",
];
/// Handler deadline (spec section 2).
pub const HANDLER_DEADLINE: Duration = Duration::from_secs(10);
/// Handlers running at once, over all connections.
pub const MAX_IN_FLIGHT: usize = 8;
/// Largest response line (CA-06).
pub const MAX_RESULT_BYTES_ON_WIRE: usize = 60 * 1024;
/// Deepest JSON nesting accepted in a request line.
pub const MAX_JSON_DEPTH: usize = 16;
/// Slots one client (control connection) may hold at once.
pub const MAX_PER_CLIENT: usize = 4;
/// The caller identity recorded in audit rows (one token, label `control`).
pub const ACTOR: &str = "control";

/// A boxed future.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
/// Unix seconds.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
/// What a failed handler tells the dispatcher.
///
/// **Contract:** `NoEffect` means the method changed nothing, so the idempotency key is
/// released and a retry may run it again; `?` on an [`ApiError`] gives `NoEffect`. A
/// handler that fails after it may have changed something must return
/// [`HandlerError::Ambiguous`]: the key then stays blocked with a distinct error and an
/// audit row, so the effect cannot run twice.
#[derive(Debug, Clone)]
pub enum HandlerError {
    /// Nothing was changed.
    NoEffect(ApiError),
    /// The method may have changed something.
    Ambiguous,
}

impl From<ApiError> for HandlerError {
    fn from(e: ApiError) -> Self {
        Self::NoEffect(e)
    }
}

/// A method handler.
pub type Handler = Arc<dyn Fn(Call) -> BoxFuture<Result<Reply, HandlerError>> + Send + Sync>;

/// What a handler receives: params already validated against its schema.
pub struct Call {
    /// The validated params (the idempotency key is removed).
    pub params: Map<String, Value>,
    /// Shared services.
    pub ctx: Ctx,
}

/// Services a handler may use.
#[derive(Clone)]
pub struct Ctx {
    /// The configured input directories (empty by default).
    pub inputs: Arc<InputDirs>,
    /// Asynchronous jobs behind ids.
    pub jobs: Arc<Jobs>,
    /// The idempotency key of this call, when one was supplied (a handler forwards it,
    /// for example as the batch key).
    pub idempotency_key: Option<String>,
    /// The parameter fingerprint of this call (set with the key): the effect ledger keeps it
    /// next to the key, so a retry with other parameters is a conflict, not a replay.
    idempotency_fingerprint: Option<String>,
    /// The concurrency slot of this call. It is released when every clone is dropped,
    /// including the one a blocking task holds, so work on the blocking pool that
    /// outlives its deadline still counts against the cap.
    slot: Arc<Slot>,
}

/// A concurrency slot and the client's share of it, both given back together.
struct Slot {
    _permit: tokio::sync::OwnedSemaphorePermit,
    _share: Option<Share>,
}

/// One unit of a client's share; dropping it frees the unit.
struct Share {
    shares: Arc<std::sync::Mutex<HashMap<u64, usize>>>,
    client: u64,
}

impl Drop for Share {
    fn drop(&mut self) {
        let mut map = self
            .shares
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(n) = map.get_mut(&self.client) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                map.remove(&self.client);
            }
        }
    }
}

/// The idempotency key of a call and the fingerprint of its parameters.
#[derive(Clone, Debug)]
pub struct IdemKey {
    /// The client's key.
    pub key: String,
    /// SHA-256 of the canonical parameters (hex), without the key.
    pub fingerprint: String,
}

impl Ctx {
    /// The key with the fingerprint of the parameters, when the call carries a key.
    #[must_use]
    pub fn idem_key(&self) -> Option<IdemKey> {
        Some(IdemKey {
            key: self.idempotency_key.clone()?,
            fingerprint: self.idempotency_fingerprint.clone()?,
        })
    }

    /// Run blocking work on the blocking pool while holding this call's slot. It cannot
    /// be cancelled, so the slot stays taken until it really ends.
    ///
    /// # Errors
    /// `-32603` when the task panicked.
    pub async fn blocking<R: Send + 'static>(
        &self,
        work: impl FnOnce() -> R + Send + 'static,
    ) -> Result<R, ApiError> {
        let slot = Arc::clone(&self.slot);
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            work()
        })
        .await
        .map_err(|_| ApiError::internal())
    }

    /// Resolve an input reference (see [`input`]).
    ///
    /// # Errors
    /// `-32014`, or `-32012` when over `max`.
    pub async fn read_input(&self, source: InputRef, max: u64) -> Result<InputData, ApiError> {
        match source {
            InputRef::Inline(text) => input::inline_data(text),
            InputRef::Path(path) => {
                let dirs = Arc::clone(&self.inputs);
                self.blocking(move || dirs.open(&path, max)?.read_all(max))
                    .await?
                    .map_err(ApiError::from)
            }
        }
    }
}

/// A handler's success.
#[derive(Debug, Clone)]
pub struct Reply {
    /// The result object.
    pub result: Value,
    /// The id the audit row records (1 to 128 characters of `[A-Za-z0-9._:-]`, or
    /// empty); anything else is dropped.
    pub target: String,
}

impl Reply {
    /// A reply with no audit target.
    #[must_use]
    pub fn new(result: Value) -> Self {
        Self {
            result,
            target: String::new(),
        }
    }

    /// Set the audit target.
    #[must_use]
    pub fn target(mut self, target: impl Into<String>) -> Self {
        self.target = target.into();
        self
    }
}

/// Whether a method takes an idempotency key (spec section 7 column `Idem`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idem {
    /// Not applicable.
    None,
    /// Accepted.
    Accepts,
    /// Required (CA-05).
    Required,
}

/// A registered method.
#[derive(Debug, Clone, Copy)]
pub struct MethodSpec {
    /// Method name, `namespace.name`.
    pub name: &'static str,
    /// Changes state: audited, idempotent when a key is given.
    pub mutating: bool,
    /// Idempotency key rule.
    pub idem: Idem,
    /// Allowed params (the `idempotency_key` member is added by the dispatcher).
    pub fields: &'static [Field],
}

/// Why a method could not be registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryError {
    /// The name is not `namespace.name` in the allow-list.
    BadName,
    /// The name is taken (or is the built-in `api.info`).
    Duplicate,
    /// The schema declares `idempotency_key` itself, or a key rule on a read method.
    BadSpec,
}

/// The methods a build serves.
#[derive(Default)]
pub struct Registry {
    methods: HashMap<&'static str, (MethodSpec, Handler)>,
}

/// True for `namespace.name` with a namespace in [`NAMESPACES`], one dot, at most 64
/// bytes of `[a-z0-9._]` and a name that starts with a letter. The check runs before any
/// lookup, so a hostile name is never hashed, logged or echoed.
#[must_use]
pub fn valid_method_name(name: &str) -> bool {
    if name.len() > 64
        || !name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_'))
    {
        return false;
    }
    let Some((ns, rest)) = name.split_once('.') else {
        return false;
    };
    NAMESPACES.contains(&ns)
        && rest.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && !rest.contains('.')
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a method.
    ///
    /// # Errors
    /// See [`RegistryError`].
    pub fn register(&mut self, spec: MethodSpec, handler: Handler) -> Result<(), RegistryError> {
        if !valid_method_name(spec.name) {
            return Err(RegistryError::BadName);
        }
        if spec.name == "api.info" || self.methods.contains_key(spec.name) {
            return Err(RegistryError::Duplicate);
        }
        if spec.fields.iter().any(|f| f.name == "idempotency_key")
            || (!spec.mutating && spec.idem != Idem::None)
        {
            return Err(RegistryError::BadSpec);
        }
        self.methods.insert(spec.name, (spec, handler));
        Ok(())
    }
}

/// The dispatcher.
#[derive(Clone)]
pub struct Dispatcher {
    inner: Arc<Inner>,
}

struct Inner {
    db: Option<Arc<AutomationDb>>,
    methods: HashMap<&'static str, (MethodSpec, Handler)>,
    permits: Arc<Semaphore>,
    shares: Arc<std::sync::Mutex<HashMap<u64, usize>>>,
    deadline: Duration,
    jobs: Arc<Jobs>,
    inputs: Arc<InputDirs>,
    clock: Clock,
    version: &'static str,
    features: Vec<&'static str>,
}

fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .unwrap_or(0)
    })
}

impl Dispatcher {
    /// A dispatcher with automation off: `api.info` answers with no features and every
    /// other method of the namespaces returns `-32013`.
    #[must_use]
    pub fn disabled(version: &'static str) -> Self {
        Self {
            inner: Arc::new(Inner {
                db: None,
                methods: HashMap::new(),
                permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
                shares: Arc::default(),
                deadline: HANDLER_DEADLINE,
                jobs: Arc::new(Jobs::new()),
                inputs: Arc::new(InputDirs::empty()),
                clock: system_clock(),
                version,
                features: Vec::new(),
            }),
        }
    }

    /// A dispatcher with automation on, over the store and the registry. Call it once
    /// per daemon start: it releases idempotency keys left `in_progress` by a crash (the
    /// daemon is the only writer, so none can be running). A key whose outcome is
    /// unknown is stored as done and stays blocked.
    #[must_use]
    pub fn enabled(
        db: Arc<AutomationDb>,
        inputs: InputDirs,
        registry: Registry,
        version: &'static str,
    ) -> Self {
        if let Ok(released) = db.idempotency_release_in_progress()
            && released > 0
        {
            tracing::warn!(
                released,
                "released idempotency keys left in progress by a crash"
            );
        }
        let features: Vec<&'static str> = ["batch", "flow", "hooks"]
            .into_iter()
            .filter(|ns| {
                registry
                    .methods
                    .keys()
                    .any(|m| m.split_once('.').is_some_and(|(n, _)| n == *ns))
            })
            .collect();
        Self {
            inner: Arc::new(Inner {
                db: Some(db),
                methods: registry.methods,
                permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
                shares: Arc::default(),
                deadline: HANDLER_DEADLINE,
                jobs: Arc::new(Jobs::new()),
                inputs: Arc::new(inputs),
                clock: system_clock(),
                version,
                features,
            }),
        }
    }

    /// Replace the handler deadline and the clock (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn with_deadline_and_clock(self, deadline: Duration, clock: Clock) -> Self {
        let i = &*self.inner;
        Self {
            inner: Arc::new(Inner {
                db: i.db.clone(),
                methods: i.methods.clone(),
                permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
                shares: Arc::default(),
                deadline,
                jobs: Arc::clone(&i.jobs),
                inputs: Arc::clone(&i.inputs),
                clock,
                version: i.version,
                features: i.features.clone(),
            }),
        }
    }

    /// Whether automation is on.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.inner.db.is_some()
    }

    /// True when `method` belongs to the dispatcher (a valid name in the allow-list).
    #[must_use]
    pub fn serves(method: &str) -> bool {
        valid_method_name(method)
    }

    /// Run one call and build the JSON-RPC response. `id` is already validated.
    pub async fn call(&self, id: &Value, method: &str, params: &Value) -> Value {
        self.run(None, id, method, params).await
    }

    /// [`Dispatcher::call`] for one client (a control connection): the client holds at
    /// most [`MAX_PER_CLIENT`] slots at once.
    pub async fn call_from(&self, client: u64, id: &Value, method: &str, params: &Value) -> Value {
        self.run(Some(client), id, method, params).await
    }

    async fn run(&self, client: Option<u64>, id: &Value, method: &str, params: &Value) -> Value {
        match self.call_inner(client, method, params).await {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(e) => e.response(id),
        }
    }

    async fn call_inner(
        &self,
        client: Option<u64>,
        method: &str,
        params: &Value,
    ) -> Result<Value, ApiError> {
        if !valid_method_name(method) {
            return Err(ApiError::method_not_found());
        }
        let inner = &self.inner;
        let Some(db) = inner.db.clone() else {
            // Automation off: only `api.info` answers, with no features.
            return if method == "api.info" {
                schema::validate(params, &[])?;
                Ok(inner.info())
            } else {
                Err(ApiError::automation_disabled())
            };
        };
        if method == "api.info" {
            schema::validate(params, &[])?;
            return Ok(inner.info());
        }
        let (spec, handler) = inner
            .methods
            .get(method)
            .map(|(s, h)| (*s, Arc::clone(h)))
            .ok_or_else(ApiError::method_not_found)?;
        let mut fields: Vec<Field> = spec.fields.to_vec();
        if spec.idem != Idem::None {
            fields.push(Field {
                name: "idempotency_key",
                kind: Kind::Str(128),
                required: spec.idem == Idem::Required,
            });
        }
        let mut object = schema::validate(params, &fields)?;
        let key = match object.remove("idempotency_key") {
            Some(Value::String(k)) => {
                if !valid_key(&k) {
                    return Err(ApiError::param(
                        "idempotency_key",
                        "invalid_key",
                        "16 to 128 characters of letters, digits and _ : . -",
                    ));
                }
                Some(k)
            }
            _ => None,
        };
        let fingerprint = key.as_ref().map(|_| fingerprint(&object));
        let busy = || ApiError::limit("too many calls are running").with_retry_after_ms(200);
        let share = client.map(|client| {
            let mut map = inner
                .shares
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let n = map.entry(client).or_insert(0);
            if *n >= MAX_PER_CLIENT {
                return Err(busy());
            }
            *n += 1;
            Ok(Share {
                shares: Arc::clone(&inner.shares),
                client,
            })
        });
        let share = share.transpose()?;
        let permit = Arc::clone(&inner.permits)
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let call = Call {
            params: object,
            ctx: Ctx {
                inputs: Arc::clone(&inner.inputs),
                jobs: Arc::clone(&inner.jobs),
                idempotency_key: key.clone(),
                idempotency_fingerprint: fingerprint.clone(),
                slot: Arc::new(Slot {
                    _permit: permit,
                    _share: share,
                }),
            },
        };
        let run = Run {
            inner: Arc::clone(inner),
            db,
            spec,
            handler,
            call,
            key,
            fingerprint,
        };
        let task = tokio::spawn(run.execute());
        let abort = task.abort_handle();
        match tokio::time::timeout(inner.deadline, task).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Err(ApiError::internal()),
            Err(_) => {
                if !spec.mutating {
                    abort.abort();
                }
                if spec.mutating {
                    // It keeps running: a retry must reuse the key, so this is not
                    // marked retryable.
                    Err(ApiError::timeout().not_retryable())
                } else {
                    Err(ApiError::timeout())
                }
            }
        }
    }
}

impl Inner {
    fn info(&self) -> Value {
        json!({
            "api_version": "1.0",
            "daemon_version": self.version,
            "features": self.features,
            "limits": {
                "max_request_line_bytes": 64 * 1024,
                "max_response_line_bytes": MAX_RESULT_BYTES_ON_WIRE,
                "handler_deadline_ms": u64::try_from(self.deadline.as_millis()).unwrap_or(u64::MAX),
                "max_inline_bytes": input::MAX_INLINE_BYTES,
                "max_input_bytes": input::MAX_INPUT_BYTES,
                "max_issues": MAX_ISSUES,
                "max_json_depth": MAX_JSON_DEPTH,
                "max_in_flight": MAX_IN_FLIGHT,
                "idempotency_ttl_seconds": reyin::automation::store::IDEMPOTENCY_TTL_SECS,
                "path_inputs_enabled": !self.inputs.is_empty(),
            },
            "deprecated": [],
            "legacy_methods": LEGACY_METHODS,
        })
    }
}

struct Run {
    inner: Arc<Inner>,
    db: Arc<AutomationDb>,
    spec: MethodSpec,
    handler: Handler,
    call: Call,
    key: Option<String>,
    fingerprint: Option<String>,
}

/// Run a blocking store operation off the async threads.
async fn store<R: Send + 'static>(
    db: &Arc<AutomationDb>,
    f: impl FnOnce(&AutomationDb) -> Result<R, StoreError> + Send + 'static,
) -> Result<R, ApiError> {
    let db = Arc::clone(db);
    tokio::task::spawn_blocking(move || f(&db))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|e| match e {
            StoreError::Full => ApiError::limit("the automation store is full"),
            _ => ApiError::unavailable(),
        })
}

fn safe_target(target: &str) -> String {
    let ok = target.len() <= 128
        && target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if ok { target.to_owned() } else { String::new() }
}

fn valid_key(key: &str) -> bool {
    (16..=128).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Aborts the task it guards when dropped (a read that is cancelled must stop its
/// handler, not detach it).
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The marker stored as the result of a key whose outcome is unknown.
const UNKNOWN_MARKER: &str = r#"{"outcome_unknown":true}"#;

impl Run {
    async fn execute(self) -> Result<Value, ApiError> {
        if !self.spec.mutating {
            return match self.run_handler(true).await {
                Ok(Ok(reply)) => cap(reply.result),
                Ok(Err(HandlerError::NoEffect(e))) => Err(e),
                Ok(Err(HandlerError::Ambiguous)) | Err(()) => Err(ApiError::internal()),
            };
        }
        self.execute_mutating().await
    }

    /// Run the handler in its own task (panic isolation). With `cancel` the handler task
    /// is aborted when this future is dropped, so a read past the deadline really
    /// stops; a mutation is never cancelled. `Err(())` means the handler panicked.
    async fn run_handler(&self, cancel: bool) -> Result<Result<Reply, HandlerError>, ()> {
        let fut = (self.handler)(Call {
            params: self.call.params.clone(),
            ctx: self.call.ctx.clone(),
        });
        let task = tokio::spawn(fut);
        let _guard = cancel.then(|| AbortOnDrop(task.abort_handle()));
        task.await.map_err(|_| ())
    }

    async fn audit_only(&self, target: &str, result: &str) -> Result<(), ApiError> {
        let (method, target, result) = (self.spec.name, safe_target(target), result.to_owned());
        let at = (self.inner.clock)();
        store(&self.db, move |db| {
            db.audit_append(&AuditEntry {
                at,
                method,
                actor: ACTOR,
                target: &target,
                result: &result,
            })
        })
        .await
        .map(|_| ())
        .map_err(|_| ApiError::audit_failed())
    }

    /// The effect may have happened and could not be recorded as success: keep the key
    /// blocked (stored as an unknown outcome, so a retry cannot run it twice) and leave
    /// an operator-visible audit row, both best effort.
    async fn record_ambiguous(&self, target: &str) {
        let _ = self.audit_only(target, "error:ambiguous").await;
        if let (Some(key), Some(fp)) = (self.key.clone(), self.fingerprint.clone()) {
            let method = self.spec.name;
            let _ = store(&self.db, move |db| {
                db.idempotency_complete(method, &key, &fp, UNKNOWN_MARKER)
            })
            .await;
        }
    }

    async fn execute_mutating(self) -> Result<Value, ApiError> {
        let method = self.spec.name;
        if let (Some(key), Some(fp)) = (self.key.clone(), self.fingerprint.clone()) {
            let now = (self.inner.clock)();
            let began = store(&self.db, move |db| {
                db.idempotency_begin(method, &key, &fp, now)
            })
            .await?;
            match began {
                Begin::Started => {}
                Begin::Replay(stored) => {
                    let _ = self.audit_only("", "replay").await;
                    let mut value: Value =
                        serde_json::from_str(&stored).map_err(|_| ApiError::internal())?;
                    if value.get("outcome_unknown").is_some() {
                        return Err(ApiError::outcome_unknown());
                    }
                    if let Some(object) = value.as_object_mut() {
                        object.insert("idempotent_replay".to_owned(), Value::Bool(true));
                    }
                    return Ok(value);
                }
                Begin::InProgress => {
                    let e = ApiError::idempotency_in_progress();
                    let _ = self.audit_only("", &e.audit_result()).await;
                    return Err(e);
                }
                Begin::Mismatch => {
                    let e = ApiError::idempotency_mismatch();
                    let _ = self.audit_only("", &e.audit_result()).await;
                    return Err(e);
                }
                _ => return Err(ApiError::internal()),
            }
        }
        // CA-16, fail closed: the intent row is written before the handler runs, and a
        // call whose intent cannot be audited does not run at all.
        if let Err(e) = self.audit_only("", "attempted").await {
            self.release_key().await;
            return Err(e);
        }
        match self.run_handler(false).await {
            Ok(Ok(reply)) => self.finish_ok(reply).await,
            Ok(Err(HandlerError::NoEffect(e))) => {
                // A definite refusal: nothing happened, so the key is free again.
                let target = e.target.clone().unwrap_or_default();
                let _ = self.audit_only(&target, &e.audit_result()).await;
                self.release_key().await;
                Err(e)
            }
            Ok(Err(HandlerError::Ambiguous)) | Err(()) => {
                self.record_ambiguous("").await;
                Err(ApiError::ambiguous())
            }
        }
    }

    async fn release_key(&self) {
        if let (Some(key), Some(fp)) = (self.key.clone(), self.fingerprint.clone()) {
            let method = self.spec.name;
            let _ = store(&self.db, move |db| {
                db.idempotency_abandon(method, &key, &fp)
            })
            .await;
        }
    }

    /// Outcome audit row and stored result in one transaction.
    async fn finish_ok(&self, reply: Reply) -> Result<Value, ApiError> {
        let method = self.spec.name;
        let target = safe_target(&reply.target);
        let at = (self.inner.clock)();
        // The wire cap is checked before anything is stored: a result that cannot be
        // returned is a handler bug, recorded as an unknown outcome.
        let Ok(result) = cap(reply.result) else {
            self.record_ambiguous(&target).await;
            return Err(ApiError::ambiguous());
        };
        let stored = {
            let full = serde_json::to_string(&result).map_err(|_| ApiError::internal())?;
            if full.len() <= MAX_RESULT_BYTES {
                full
            } else {
                json!({"truncated": true, "target": target}).to_string()
            }
        };
        let (key, fp) = (self.key.clone(), self.fingerprint.clone());
        let t = target.clone();
        let written = store(&self.db, move |db| {
            db.transaction(|tx| {
                tx.audit_append(&AuditEntry {
                    at,
                    method,
                    actor: ACTOR,
                    target: &t,
                    result: "ok",
                })?;
                if let (Some(key), Some(fp)) = (&key, &fp) {
                    tx.idempotency_complete(method, key, fp, &stored)?;
                }
                Ok(())
            })
        })
        .await;
        match written {
            Ok(()) => Ok(result),
            Err(_) => {
                // The effect happened; its record did not. Not retryable, and the key
                // stays blocked.
                self.record_ambiguous(&target).await;
                Err(ApiError::ambiguous())
            }
        }
    }
}

/// CA-06: no result over the response cap.
fn cap(result: Value) -> Result<Value, ApiError> {
    if !result.is_object() {
        return Err(ApiError::internal());
    }
    match serde_json::to_vec(&result) {
        Ok(bytes) if bytes.len() <= MAX_RESULT_BYTES_ON_WIRE - 1024 => Ok(result),
        _ => Err(ApiError::limit(
            "the result is larger than the response limit",
        )),
    }
}

/// SHA-256 of the canonical (sorted-key, no whitespace) params, hex.
fn fingerprint(params: &Map<String, Value>) -> String {
    let mut out = Vec::new();
    canonical(&Value::Object(params.clone()), &mut out);
    reyin::automation::store::fingerprint_of_canonical(&out)
}

fn canonical(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Object(map) => {
            out.push(b'{');
            let keys: BTreeSet<&String> = map.keys().collect();
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                out.extend_from_slice(Value::String(k.clone()).to_string().as_bytes());
                out.push(b':');
                if let Some(v) = map.get(k) {
                    canonical(v, out);
                }
            }
            out.push(b'}');
        }
        Value::Array(items) => {
            out.push(b'[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                canonical(v, out);
            }
            out.push(b']');
        }
        other => out.extend_from_slice(other.to_string().as_bytes()),
    }
}

/// True when the JSON text nests deeper than `max` (objects and arrays), decided by a
/// scan that skips strings, before anything is parsed or allocated.
#[must_use]
pub fn exceeds_depth(line: &[u8], max: usize) -> bool {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for &b in line {
        if in_string {
            match (escaped, b) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max {
                    return true;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_names_are_allow_listed() {
        for ok in [
            "api.info",
            "batch.plan",
            "flow.set_enabled",
            "connection.list",
        ] {
            assert!(valid_method_name(ok), "{ok}");
        }
        for bad in [
            "",
            "status",
            "batch",
            "batch.",
            ".plan",
            "Batch.plan",
            "batch.plan.v2",
            "batch.pl an",
            "batch/plan",
            "admin.shutdown",
            "batch._x",
            "batch.1x",
            &format!("batch.{}", "a".repeat(80)),
        ] {
            assert!(!valid_method_name(bad), "{bad}");
        }
    }

    #[test]
    fn depth_scan_skips_strings() {
        assert!(!exceeds_depth(br#"{"a":"[[[[[[[[[[[[[[[[[[[["}"#, 4));
        assert!(exceeds_depth(b"[[[[[", 4));
        assert!(!exceeds_depth(br#"{"a":"\"[[[[[[["}"#, 2));
    }

    #[test]
    fn fingerprint_ignores_member_order() {
        let a: Map<String, Value> =
            serde_json::from_str(r#"{"b":1,"a":{"y":2,"x":[1,2]}}"#).unwrap_or_default();
        let b: Map<String, Value> =
            serde_json::from_str(r#"{"a":{"x":[1,2],"y":2},"b":1}"#).unwrap_or_default();
        assert_eq!(fingerprint(&a), fingerprint(&b));
        let c: Map<String, Value> =
            serde_json::from_str(r#"{"a":{"x":[1,3],"y":2},"b":1}"#).unwrap_or_default();
        assert_ne!(fingerprint(&a), fingerprint(&c));
    }
}
