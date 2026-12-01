//! The automation module of the daemon: the flow engine, the webhook listener and
//! their wiring, started when `[automation] enabled = true`.
//!
//! ```text
//! signed delivery -> InboundListener -> SqliteDeliveryStore (pending, 2xx only when durable)
//!                      HandOff loop (here) -> FlowEngine::submit -> claim + run in one transaction
//!                      engine workers -> BatchPrintPort -> FlowBatchHost -> BatchService (pending batch)
//! ```
//!
//! Secure properties of this module, each with a test in `tests/automation.rs`:
//!
//! * **The sweep never depends on a route.** The retention sweep of delivery bodies (24 hours at
//!   most, MD-21 B) and the hand-off loop run whenever the module runs, with no connection
//!   configured and no listener bound.
//! * **Pause and quarantine survive a restart.** The kill switch and the quarantined
//!   connections are written to `automation-state.json` before the engine acts on a pause and
//!   after it acts on a release, and a restart builds the engine from that record, so a restart
//!   never opens what a person closed. A connection the engine quarantines by itself is
//!   recorded before the engine acts (a hook the engine calls first); the one-second look
//!   remains as a retry if that write failed.
//! * **Flow changes do not lose deliveries.** A put of a continuation revision briefly disables
//!   an enabled flow in the store; the hand-off loop and every flow mutation take one lock, so
//!   no delivery is offered in that gap (a disabled flow would drop it).
//! * **Held imports are inert.** Content that is not a continuation (and every `flow.import`)
//!   is kept in `flow-held.json`, outside the flow store, so it cannot run, and only
//!   `flow.approve_import` with the hash the person saw and `confirm: true` moves it into the
//!   store (still disabled, with an approval marker that `flow.set_enabled` checks).
//! * **No secret leaves its connection.** Secrets are read from the environment once, before
//!   the runtime starts, or from owner-only files on each read; the listener resolves a
//!   secret only for the connection that owns it; the engine holds an empty secret store; no
//!   `Debug`, log line, status or error here prints a secret, a locator or a body.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use reyin::Manager;
use reyin::automation::BatchPrintPort;
use reyin::automation::store::{
    AutomationDb, SqliteCursorStore, SqliteDeliveryStore, SqliteFlowStore, SqliteRunStore,
};
use reyin_channel::EndpointPolicy;
use reyin_flow::engine::{ActionRegistry, EngineConfig, EngineDeps, FlowEngine};
use reyin_flow::{
    Alias, BoxFuture, Clock, FlowId, PrintPort, SecretRef, SecretStore, SystemClock, SystemRng,
    TriggerSink,
};
use reyin_hooks::inbound::{
    Exposure, HandOff, InboundConfig, InboundError, InboundListener, Listen, RefeedGate, Retention,
    RouteConfig, TlsPaths, sweep_gated,
};
use reyin_hooks::preset::Presets;
use reyin_hooks::secrets::{
    CatalogSecrets, ConnectionSecrets, EnvSecrets, FileSecrets, SecretLocator, SecretSet,
    SecretSetStore, SecretStoreError,
};
use reyin_hooks::types::ConnectionId;
use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, watch};
use tokio::task::JoinHandle;

use crate::automation_host::{FlowBatchHost, HostCfg, NoPrint, NoSecrets, check_templates};
use crate::batch_service::{BatchService, Ledger};
use crate::config::{AutomationSection, Config};
use crate::pollers::{Egress, Pollers, Seams, Stores};
use reyin_hooks::client::notify::LocalNotices;

/// The record of the kill switch and the quarantined connections.
pub const STATE_FILE: &str = "automation-state.json";
/// The flow revisions held as `imported_inactive`.
pub const HELD_FILE: &str = "flow-held.json";
/// The effect ledger of the flow and connection methods.
pub const EFFECTS_FILE: &str = "flow-effects.json";
/// Held imports kept at once.
pub const MAX_HELD: usize = 32;
/// The largest held-imports file written; the read bound is twice this, so a file this build
/// wrote can always be read back at the next start (a file it could not read would stop the
/// daemon from starting).
pub const MAX_HELD_FILE: usize = 2 * 1024 * 1024;
/// How often the hand-off loop looks at the pending deliveries when nothing is wrong.
const HANDOFF_IDLE: Duration = Duration::from_millis(250);

// ---- early environment ---------------------------------------------------------------------

static EARLY_ENV: OnceLock<Mutex<Option<EnvSecrets>>> = OnceLock::new();

/// The names of the environment secrets the configuration refers to (`env:NAME`).
#[must_use]
pub fn env_secret_names(section: &AutomationSection) -> Vec<String> {
    let mut names: Vec<String> = section
        .connections
        .iter()
        .flat_map(|c| std::iter::once(&c.secret).chain(c.poll_secret.as_ref()))
        .filter_map(|l| match SecretLocator::parse(l) {
            Ok(SecretLocator::Env(n)) => Some(n),
            _ => None,
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Hands the secrets read at the very start of `main` to the daemon (HK-S11). `main` reads
/// them before any thread exists, because the variables are removed from the process
/// environment; the module takes them when it starts.
pub fn stash_env_secrets(env: EnvSecrets) {
    let cell = EARLY_ENV.get_or_init(|| Mutex::new(None));
    *cell.lock().unwrap_or_else(PoisonError::into_inner) = Some(env);
}

fn take_env_secrets() -> Option<EnvSecrets> {
    EARLY_ENV
        .get()?
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
}

// ---- configuration check -------------------------------------------------------------------

/// The listener configuration of `[automation.hooks]` without its routes. Refuses an invalid
/// exposure, address list or header (the listener's own validation runs again at bind).
///
/// # Errors
/// A fixed sentence naming the kind of value that is wrong.
pub fn inbound_base(section: &AutomationSection) -> Result<InboundConfig, String> {
    let h = &section.hooks;
    let mut inbound = InboundConfig::default();
    inbound.listen = Listen::parse(&h.listen)
        .map_err(|_| "[automation.hooks] listen is not a literal address".to_owned())?;
    inbound.exposure = match h.exposure.as_str() {
        "local" => Exposure::Local,
        "tunnel" => Exposure::Tunnel,
        "direct" => Exposure::Direct,
        _ => return Err("[automation.hooks] exposure is local, tunnel or direct".into()),
    };
    inbound.allow_non_loopback = h.allow_non_loopback;
    if let Some(t) = &h.tls {
        // A relative path would depend on the working directory of the process (and so on
        // how the daemon was started); the key is checked on the open handle at the bind.
        if !t.cert.is_absolute() || !t.key.is_absolute() || t.cert == t.key {
            return Err(
                "[automation.hooks.tls] cert and key must be two different absolute paths".into(),
            );
        }
        inbound.tls = Some(TlsPaths {
            cert: t.cert.clone(),
            key: t.key.clone(),
        });
    }
    inbound.trusted_proxies = h
        .trusted_proxies
        .iter()
        .map(|t| {
            t.parse::<ipnet::IpNet>()
                .or_else(|_| t.parse::<std::net::IpAddr>().map(ipnet::IpNet::from))
                .map_err(|_| {
                    "[automation.hooks] trusted_proxies holds an invalid address".to_owned()
                })
        })
        .collect::<Result<_, _>>()?;
    inbound.source_ip_header = h.source_ip_header.clone();
    inbound.allowed_hosts = h.allowed_hosts.clone();
    inbound.limits.max_pending_per_connection = h.max_pending_per_connection;
    // The address gate runs first, as the listener's own bind does (HK-I2, HK-I14): every way a
    // non-loopback address can be unsafe is refused with the registry code and a fixed sentence
    // (no address, no path), whatever else is wrong with the section. Nothing is read or bound
    // here.
    if let Listen::Tcp(addr) = &inbound.listen {
        if let Err(e) = EndpointPolicy::check_bind(*addr, inbound.tls.is_some()) {
            return Err(format!(
                "{}: [automation.hooks] a non-loopback listen needs [automation.hooks.tls]",
                e.code()
            ));
        }
        if !addr.ip().to_canonical().is_loopback() {
            let unsafe_set = if !inbound.allow_non_loopback {
                Some("allow_non_loopback = true")
            } else if inbound.exposure != Exposure::Direct {
                Some("exposure = \"direct\"")
            } else if inbound.allowed_hosts.is_empty() {
                Some("allowed_hosts")
            } else {
                None
            };
            if let Some(missing) = unsafe_set {
                return Err(format!(
                    "E_INSECURE_CHANNEL: [automation.hooks] a non-loopback listen needs {missing}"
                ));
            }
        }
    }
    // Tunnel mode fails closed: it needs the trusted list (with the loopback peer) and the
    // header, and the other mode takes neither.
    inbound
        .validate()
        .map_err(|_| "[automation.hooks] exposure, trusted_proxies, source_ip_header or allowed_hosts are not a valid set".to_owned())?;
    Ok(inbound)
}

/// Checks `[automation]` as far as it can without starting anything.
///
/// # Errors
/// A fixed sentence naming the kind of value that is wrong, never the value.
pub fn validate_config(section: &AutomationSection) -> Result<(), String> {
    let presets = Presets::builtin().map_err(|_| "the built-in presets did not load".to_owned())?;
    let mut seen = BTreeSet::new();
    for c in &section.connections {
        if ConnectionId::parse(&c.name).is_err() || Alias::parse(&c.name).is_none() {
            return Err("[[automation.connections]] name is not a valid connection name".into());
        }
        if !seen.insert(c.name.as_str()) {
            return Err("[[automation.connections]] names must be unique".into());
        }
        if presets.get(&c.preset).is_none() {
            return Err("[[automation.connections]] preset is not a known preset".into());
        }
        if SecretLocator::parse(&c.secret).is_err() {
            return Err("[[automation.connections]] secret must be env:NAME or file:name".into());
        }
        if c.export_fields.len() > 64
            || !c
                .export_fields
                .iter()
                .all(|f| f.starts_with("trigger.payload.") && f.len() <= 128)
        {
            return Err("export_fields must be trigger.payload.<field> paths".into());
        }
    }
    for n in &section.notify_webhooks {
        if ConnectionId::parse(&n.name).is_err()
            || Alias::parse(&n.name).is_none()
            || n.name == "local"
        {
            return Err(
                "[[automation.notify_webhooks]] name is not a valid connection name".into(),
            );
        }
        if !seen.insert(n.name.as_str()) {
            return Err(
                "[[automation.notify_webhooks]] names must be unique and differ from the connections"
                    .into(),
            );
        }
        let id = ConnectionId::parse(&n.name).map_err(|e| e.to_string())?;
        reyin_hooks::client::notify::NotifyTarget::parse(id, &n.url, None).map_err(
            |_| "[[automation.notify_webhooks]] url is not an https URL the daemon can use",
        )?;
        if n.export_fields.len() > 64
            || !n
                .export_fields
                .iter()
                .all(|f| f.starts_with("trigger.payload.") && f.len() <= 128)
        {
            return Err("export_fields must be trigger.payload.<field> paths".into());
        }
    }
    for c in &section.connections {
        if let Some(p) = &c.poll_secret
            && SecretLocator::parse(p).is_err()
        {
            return Err(
                "[[automation.connections]] poll_secret must be env:NAME or file:name".into(),
            );
        }
    }
    let secrets: Vec<&str> = section
        .connections
        .iter()
        .flat_map(|c| std::iter::once(c.secret.as_str()).chain(c.poll_secret.as_deref()))
        .collect();
    if secrets.iter().collect::<BTreeSet<_>>().len() != secrets.len() {
        return Err("two secrets of the configuration must not be the same (HK-S1)".into());
    }
    // The catalog names are `<name>-secret` and `<name>-poll-secret`: a connection `x` with a
    // poll secret and a connection `x-poll` would both own `x-poll-secret`.
    let mut names = BTreeSet::new();
    for c in &section.connections {
        let own = std::iter::once(secret_name(&c.name))
            .chain(c.poll_secret.as_ref().map(|_| poll_secret_name(&c.name)));
        for n in own {
            if !names.insert(n) {
                return Err(
                    "two connections would share a secret name (<name>-poll-secret of one is <name>-secret of another); rename one"
                        .into(),
                );
            }
        }
    }
    for alias in section.printers.keys().chain(section.templates.keys()) {
        if Alias::parse(alias).is_none() {
            return Err("a printer or template alias is not a valid alias".into());
        }
    }
    for (alias, text) in &section.templates {
        if let Some(path) = text.strip_prefix("file:")
            && !Path::new(path).is_absolute()
        {
            return Err(format!(
                "template {alias} must be a file: path that is absolute"
            ));
        }
    }
    if section
        .auto_start_flows
        .iter()
        .any(|f| FlowId::parse(f).is_none())
    {
        return Err("auto_start_flows holds an invalid flow id".into());
    }
    inbound_base(section)?;
    crate::pollers::validate_egress(section, &presets)?;
    if !(1..=1024).contains(&section.hooks.max_pending_per_connection) {
        return Err("[automation.hooks] max_pending_per_connection must be 1 to 1024".into());
    }
    if !(1..=3600).contains(&section.hooks.sweep_interval_secs) {
        return Err("[automation.hooks] sweep_interval_secs must be 1 to 3600".into());
    }
    if !(1..=24).contains(&section.hooks.body_retention_hours) {
        return Err("[automation.hooks] body_retention_hours must be 1 to 24".into());
    }
    Ok(())
}

// ---- local notices -------------------------------------------------------------------------

/// Where a `notify` step to `local` goes: one flow audit row (`local_notice`, the
/// level as its detail, the flow and the run) and a counter that `status` shows. The text is
/// never recorded: it may hold personal data copied from a delivery. A tracing event carries
/// the level, the ids and the length.
pub struct LocalNoticeSink {
    runs: Arc<dyn reyin_flow::RunStore>,
    clock: Arc<dyn Clock>,
    count: AtomicUsize,
}

impl LocalNoticeSink {
    fn new(runs: Arc<dyn reyin_flow::RunStore>, clock: Arc<dyn Clock>) -> Self {
        Self {
            runs,
            clock,
            count: AtomicUsize::new(0),
        }
    }

    /// Notices raised since start.
    #[must_use]
    pub fn count(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }
}

impl LocalNotices for LocalNoticeSink {
    fn raise<'a>(
        &'a self,
        cx: &'a reyin_flow::StepContext,
        level: reyin_hooks::client::notify::Level,
        message_len: usize,
    ) -> BoxFuture<'a, Result<(), reyin_flow::ActionError>> {
        Box::pin(async move {
            let mut row = reyin_flow::AuditEvent::new(
                self.clock.now(),
                reyin_flow::AuditKind::LocalNotice,
                reyin_flow::Actor::System,
            );
            row.flow = Some(cx.flow.clone());
            row.run = Some(cx.run.clone());
            row.detail = Some(level.as_str());
            self.runs.append_audit(row).await.map_err(|_| {
                reyin_flow::ActionError::transient(
                    reyin_flow::ActionErrorCode::Internal,
                    "the notice could not be recorded",
                )
            })?;
            self.count.fetch_add(1, Ordering::Relaxed);
            tracing::info!(
                level = level.as_str(),
                flow = cx.flow.as_str(),
                run = cx.run.as_str(),
                step = cx.step.as_str(),
                message_len,
                "local notice raised"
            );
            Ok(())
        })
    }
}

// ---- small durable files -------------------------------------------------------------------

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir).and_then(|d| d.sync_all())?;
    }
    Ok(())
}

fn read_bounded(path: &Path, max: u64) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read as _;
    match std::fs::File::open(path) {
        Ok(f) => {
            let mut out = Vec::new();
            f.take(max + 1).read_to_end(&mut out)?;
            if out.len() as u64 > max {
                return Err(std::io::Error::other("the file is too large"));
            }
            Ok(Some(out))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The kill switch and the quarantined connections, kept on disk.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StateData {
    /// The global pause (`automation.pause`).
    pub paused: bool,
    /// The quarantined connection names.
    pub quarantined: BTreeSet<String>,
}

/// [`StateData`] with its file.
pub struct StateRecord {
    path: PathBuf,
    data: Mutex<StateData>,
}

impl StateRecord {
    /// Loads the record. An unreadable file is an error, not an empty record: a daemon that
    /// cannot read what a person closed does not start (fail closed).
    ///
    /// # Errors
    /// The file exists and cannot be read or parsed.
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        let path = dir.join(STATE_FILE);
        let data = match read_bounded(&path, 64 * 1024)? {
            Some(b) => serde_json::from_slice(&b)
                .map_err(|_| std::io::Error::other("the automation state file is unreadable"))?,
            None => StateData::default(),
        };
        Ok(Self {
            path,
            data: Mutex::new(data),
        })
    }

    /// A copy of the record.
    #[must_use]
    pub fn get(&self) -> StateData {
        self.data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Changes the record and writes it durably before returning.
    ///
    /// # Errors
    /// The file cannot be written; the record is then unchanged.
    pub fn update(&self, f: impl FnOnce(&mut StateData)) -> std::io::Result<()> {
        let mut g = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = g.clone();
        f(&mut next);
        if next == *g {
            return Ok(());
        }
        write_atomic(
            &self.path,
            &serde_json::to_vec(&next).map_err(std::io::Error::other)?,
        )?;
        *g = next;
        Ok(())
    }
}

/// A flow revision held as `imported_inactive`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Held {
    /// The revision number inside the file.
    pub revision: u32,
    /// The canonical JSON of the flow (at most 32 KiB).
    pub definition: String,
    /// The capability summary hash computed when it was held.
    pub summary_hash: String,
    /// Unix seconds.
    pub held_at: i64,
}

/// The held imports, one per flow id, on disk.
pub struct HeldImports {
    path: PathBuf,
    data: Mutex<BTreeMap<String, Held>>,
}

impl HeldImports {
    /// Loads the file.
    ///
    /// # Errors
    /// The file exists and cannot be read or parsed.
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        let path = dir.join(HELD_FILE);
        let data = match read_bounded(&path, 2 * MAX_HELD_FILE as u64)? {
            Some(b) => serde_json::from_slice(&b)
                .map_err(|_| std::io::Error::other("the held imports file is unreadable"))?,
            None => BTreeMap::new(),
        };
        Ok(Self {
            path,
            data: Mutex::new(data),
        })
    }

    /// The held revision of a flow.
    #[must_use]
    pub fn get(&self, flow: &str) -> Option<Held> {
        self.data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(flow)
            .cloned()
    }

    /// Every held revision, by flow id.
    #[must_use]
    pub fn all(&self) -> Vec<(String, Held)> {
        self.data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Holds a revision (replacing an earlier held one of the same flow).
    ///
    /// # Errors
    /// `StorageFull` at [`MAX_HELD`] flows, or a write error (nothing is held then).
    pub fn put(&self, flow: &str, held: Held) -> std::io::Result<()> {
        let mut g = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = g.clone();
        if !next.contains_key(flow) && next.len() >= MAX_HELD {
            return Err(std::io::Error::new(
                std::io::ErrorKind::StorageFull,
                "too many held imports",
            ));
        }
        next.insert(flow.to_owned(), held);
        let bytes = serde_json::to_vec(&next).map_err(std::io::Error::other)?;
        if bytes.len() > MAX_HELD_FILE {
            // Refused now rather than written: the file must stay readable at the next start.
            return Err(std::io::Error::new(
                std::io::ErrorKind::StorageFull,
                "the held imports would be too large",
            ));
        }
        write_atomic(&self.path, &bytes)?;
        *g = next;
        Ok(())
    }

    /// Forgets the held revision of a flow.
    ///
    /// # Errors
    /// A write error (the entry stays).
    pub fn remove(&self, flow: &str) -> std::io::Result<()> {
        let mut g = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        if !g.contains_key(flow) {
            return Ok(());
        }
        let mut next = g.clone();
        next.remove(flow);
        write_atomic(
            &self.path,
            &serde_json::to_vec(&next).map_err(std::io::Error::other)?,
        )?;
        *g = next;
        Ok(())
    }
}

// ---- the secrets of the listener -----------------------------------------------------------

/// Routes a secret name to the store of the connection that owns it (HK-S1). A name nobody
/// owns is not found.
pub struct ListenerSecrets {
    by_name: HashMap<SecretRef, ConnectionSecrets>,
}

impl SecretStore for ListenerSecrets {
    fn get<'a>(
        &'a self,
        r: &'a SecretRef,
    ) -> BoxFuture<'a, Result<reyin_flow::SecretValue, reyin_flow::SecretError>> {
        Box::pin(async move {
            match self.by_name.get(r) {
                Some(s) => s.get(r).await,
                None => Err(reyin_flow::SecretError::NotFound),
            }
        })
    }
}

impl SecretSetStore for ListenerSecrets {
    fn get_set<'a>(
        &'a self,
        r: &'a SecretRef,
    ) -> BoxFuture<'a, Result<SecretSet, SecretStoreError>> {
        Box::pin(async move {
            match self.by_name.get(r) {
                Some(s) => s.get_set(r).await,
                None => Err(SecretStoreError::NotFound),
            }
        })
    }

    fn exists<'a>(&'a self, r: &'a SecretRef) -> BoxFuture<'a, Result<bool, SecretStoreError>> {
        Box::pin(async move {
            match self.by_name.get(r) {
                Some(s) => s.exists(r).await,
                None => Ok(false),
            }
        })
    }

    /// The file work of a read, for a request that names no connection of ours: the first
    /// owned secret (by name) is read and dropped at once (zeroized), so the work does not
    /// tell a known name from an unknown one.
    fn decoy_read<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some((r, s)) = self.by_name.iter().min_by(|a, b| a.0.cmp(b.0)) {
                let _ = s.get_set(r).await;
            }
        })
    }
}

/// The secret name of a connection (`<name>-secret`).
#[must_use]
pub fn secret_name(connection: &str) -> String {
    format!("{connection}-secret")
}

/// The secret name of a connection's platform API credential (`<name>-poll-secret`).
#[must_use]
pub fn poll_secret_name(connection: &str) -> String {
    format!("{connection}-poll-secret")
}

// ---- the module ----------------------------------------------------------------------------

/// The running automation module.
pub struct Automation {
    /// The flow engine.
    pub engine: Arc<FlowEngine>,
    /// Flow definitions.
    pub flows: Arc<SqliteFlowStore>,
    /// Runs.
    pub runs: Arc<SqliteRunStore>,
    /// Hook deliveries.
    pub deliveries: Arc<SqliteDeliveryStore>,
    /// The host configuration flows are checked against.
    pub host: Arc<HostCfg>,
    /// The batch service, when `[batch]` is on.
    pub batches: Option<Arc<BatchService>>,
    /// Held imports.
    pub held: Arc<HeldImports>,
    /// The kill switch and quarantine record.
    pub record: Arc<StateRecord>,
    /// The effect ledger of the mutating methods.
    pub ledger: Arc<Ledger>,
    /// Taken for writing by every flow mutation and for reading by each hand-off pass.
    pub flow_lock: Arc<RwLock<()>>,
    /// The secrets catalog (for `hooks.check_secret`), when connections exist.
    pub catalog: Option<CatalogSecrets>,
    /// The listener, when a connection is configured.
    pub listener: Option<Arc<InboundListener>>,
    /// The pollers and schedule runners.
    pub pollers: Arc<Pollers>,
    /// The `http_request` executor (also registered with the engine): the flow methods ask it
    /// whether a step names a connection with an outbound host.
    pub http: Arc<reyin_hooks::client::executor::HttpRequestExecutor>,
    /// The `notify` executor (also registered with the engine): the flow methods ask it
    /// whether a step names `local` or a notify-webhook connection.
    pub notify: Arc<reyin_hooks::client::notify::NotifyExecutor>,
    /// The `local` notices raised since start.
    pub notices: Arc<LocalNoticeSink>,
    /// Effects that really ran (tests).
    #[doc(hidden)]
    pub effects: AtomicUsize,
    /// The retention in force.
    pub retention: Retention,
    /// Flows whose new revision was stored but which could not be enabled again: shown as a
    /// warning by `hooks.status` until the person enables or deletes them.
    pub(crate) reenable_failed: Mutex<BTreeSet<String>>,
    /// Wakes the hand-off loop at once and resets its backoff (a resume or a release: what
    /// was held can be offered now, not after up to 60 seconds).
    handoff_wake: Arc<tokio::sync::Notify>,
    /// Runs the start-up recovery left deferred; above zero, a task asks again (see
    /// [`retry_recovery`]).
    recovery_deferred: usize,
    stop: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    stopped: AtomicBool,
}

impl std::fmt::Debug for Automation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Automation").finish_non_exhaustive()
    }
}

async fn stopped(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// How [`retry_recovery`] waits and when it gives up.
#[derive(Clone, Copy, Debug)]
struct RetryPolicy {
    /// The wait before the first new attempt.
    first: Duration,
    /// The longest wait; the wait doubles up to it.
    cap: Duration,
    /// The most attempts.
    max: u32,
}

impl RetryPolicy {
    /// One second, doubling to one minute, 20 attempts (about 15 minutes in all).
    const DAEMON: Self = Self {
        first: Duration::from_secs(1),
        cap: Duration::from_secs(60),
        max: 20,
    };
}

/// The waits before each attempt: `first`, doubling up to `cap`, `max` of them.
fn waits(p: RetryPolicy) -> impl Iterator<Item = Duration> {
    let mut next = p.first;
    (0..p.max).map(move |_| {
        let w = next;
        next = (next * 2).min(p.cap);
        w
    })
}

/// Why [`retry_recovery`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetryEnd {
    /// A call reported no deferred run.
    Done,
    /// The engine is closed.
    Closed,
    /// `max` attempts passed and runs were still deferred.
    GaveUp,
    /// A call failed in a way waiting does not mend (a damaged store).
    Failed,
    /// The module is stopping.
    Stopped,
}

/// Asks the engine again while start-up recovery left runs deferred (no room in the queue, or a
/// short store outage). Each call is safe to repeat: the engine skips runs it already holds and
/// leaves a deferred run untouched. Waits `policy.first`, doubling to `policy.cap`, before each
/// attempt. `recover` returns the number of runs still deferred. The stop signal is only
/// checked while waiting: a call in progress is short and finishes.
async fn retry_recovery<F, Fut>(
    mut recover: F,
    stop: watch::Receiver<bool>,
    policy: RetryPolicy,
) -> RetryEnd
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<usize, reyin_flow::FlowError>>,
{
    let mut stop_wait = Box::pin(stopped(stop));
    for (attempt, wait) in (1..).zip(waits(policy)) {
        tokio::select! {
            biased;
            () = &mut stop_wait => return RetryEnd::Stopped,
            () = tokio::time::sleep(wait) => {}
        }
        match recover().await {
            Ok(0) => {
                tracing::info!(attempt, "deferred flow runs recovered");
                return RetryEnd::Done;
            }
            Err(reyin_flow::FlowError::Draining) => return RetryEnd::Closed,
            Ok(deferred) => tracing::debug!(attempt, deferred, "flow runs still deferred"),
            Err(e) if e.is_transient() => {
                tracing::debug!(attempt, error = %e, "flow recovery retry failed");
            }
            Err(e) => {
                tracing::warn!(error = %e, "flow recovery retry stopped: the call failed");
                return RetryEnd::Failed;
            }
        }
    }
    tracing::warn!(
        attempts = policy.max,
        "flow runs are still deferred; they wait for the next start"
    );
    RetryEnd::GaveUp
}

/// Starts the retry task when start-up recovery left runs deferred; `None` when it left none.
fn spawn_recovery_retry<F, Fut>(
    deferred: usize,
    recover: F,
    stop: watch::Receiver<bool>,
    policy: RetryPolicy,
) -> Option<JoinHandle<()>>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<usize, reyin_flow::FlowError>> + Send,
{
    (deferred > 0).then(|| {
        tokio::spawn(async move {
            retry_recovery(recover, stop, policy).await;
        })
    })
}

impl Automation {
    /// Starts the module over the opened store.
    ///
    /// # Errors
    /// A fixed sentence when the configuration, a secret file, a state file or the listener
    /// cannot be set up. Nothing is left running then.
    pub async fn start(
        config: &Config,
        db: Arc<AutomationDb>,
        manager: &Manager,
        batches: Option<Arc<BatchService>>,
    ) -> Result<Arc<Self>, String> {
        Self::start_with(config, db, manager, batches, Seams::default()).await
    }

    /// [`Automation::start`] with the test seams of the outbound client (a test server's
    /// roots, its port, the clock of the schedule runners). A shipped daemon passes none.
    ///
    /// # Errors
    /// As [`Automation::start`].
    #[doc(hidden)]
    #[allow(clippy::too_many_lines)]
    pub async fn start_with(
        config: &Config,
        db: Arc<AutomationDb>,
        manager: &Manager,
        batches: Option<Arc<BatchService>>,
        seams: Seams,
    ) -> Result<Arc<Self>, String> {
        let mut seams = seams;
        let section = &config.automation;
        validate_config(section)?;
        let dir = &config.data_dir;
        let host = Arc::new(HostCfg::new(section));
        check_templates(&host, manager).await;
        let record = Arc::new(StateRecord::open(dir).map_err(|e| e.to_string())?);
        let held = Arc::new(HeldImports::open(dir).map_err(|e| e.to_string())?);
        let ledger = Arc::new(Ledger::new(dir.join(EFFECTS_FILE)));

        // The secrets catalog.
        let mut env = take_env_secrets();
        let mut builder = CatalogSecrets::builder();
        if let Some(reads) = seams.secret_reads.take() {
            builder = builder.read_counter(reads);
        }
        let mut any_env = false;
        let mut any_file = false;
        for c in &section.connections {
            builder
                .secret_from_config(&secret_name(&c.name), &c.name, &c.secret)
                .map_err(|e| e.to_string())?;
            let mut locators = vec![c.secret.as_str()];
            if let Some(p) = &c.poll_secret {
                builder
                    .secret_from_config(&poll_secret_name(&c.name), &c.name, p)
                    .map_err(|e| e.to_string())?;
                locators.push(p);
            }
            for l in locators {
                match SecretLocator::parse(l) {
                    Ok(SecretLocator::Env(_)) => any_env = true,
                    Ok(SecretLocator::File(_)) => any_file = true,
                    _ => {}
                }
            }
        }
        if any_env {
            // Without the early read the backend is empty: the connection reports its secret
            // missing and every delivery is the uniform 401.
            let backend = match env.take() {
                Some(e) => e,
                None => EnvSecrets::load_from(&mut NoEnv, &[]).map_err(|e| e.to_string())?,
            };
            builder = builder.env(backend);
        }
        if any_file {
            let secrets_dir = dir.join("secrets");
            create_private_dir(&secrets_dir).map_err(|e| e.to_string())?;
            let files = FileSecrets::open(&secrets_dir).map_err(|e| e.to_string())?;
            builder = builder.files(files);
        }
        let catalog = if section.connections.is_empty() {
            None
        } else {
            Some(builder.build().map_err(|e| e.to_string())?)
        };

        // Stores and engine.
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        // The outbound side: one guarded client, one destination per connection that has an
        // outbound host. The `http_request` step reaches those and nothing else.
        let egress = Egress::build(section, catalog.as_ref(), &clock, &mut seams)?;
        let http = Arc::new(egress.http_executor());
        let flows = Arc::new(SqliteFlowStore::new(Arc::clone(&db), Arc::clone(&clock)));
        // Flows stored before schema version 4 have no approval marker and were disabled by
        // the migration: say so once (counts only, no names).
        if let Ok(n) = flows.unapproved_count()
            && n > 0
        {
            tracing::warn!(
                count = n,
                "stored flows have no approval and cannot be enabled: export, import the next revision and approve them"
            );
        }
        let runs = Arc::new(SqliteRunStore::new(Arc::clone(&db)));
        let deliveries = Arc::new(SqliteDeliveryStore::new(Arc::clone(&db)));
        let cursors = Arc::new(SqliteCursorStore::new(Arc::clone(&db)));
        let port: Arc<dyn PrintPort> = match &batches {
            Some(svc) => Arc::new(BatchPrintPort::new(Arc::new(FlowBatchHost::new(
                Arc::clone(svc),
                Arc::clone(&host),
            )))),
            None => Arc::new(NoPrint),
        };
        let saved = record.get();
        let mut cfg = EngineConfig::default();
        cfg.auto_start_flows = section.auto_start_flows.iter().cloned().collect();
        cfg.start_paused = saved.paused;
        cfg.quarantined_connections = saved.quarantined.clone();
        let mut registry = ActionRegistry::with_builtins(&port);
        if !registry.register(Arc::clone(&http) as Arc<dyn reyin_flow::ActionExecutor>) {
            return Err("the http_request executor could not be registered".to_owned());
        }
        let notices = Arc::new(LocalNoticeSink::new(
            Arc::clone(&runs) as Arc<dyn reyin_flow::RunStore>,
            Arc::clone(&clock),
        ));
        let notify =
            Arc::new(egress.notify_executor(Arc::clone(&notices) as Arc<dyn LocalNotices>));
        if !registry.register(Arc::clone(&notify) as Arc<dyn reyin_flow::ActionExecutor>) {
            return Err("the notify executor could not be registered".to_owned());
        }
        let mut deps = EngineDeps::new(
            Arc::clone(&clock),
            Arc::new(SystemRng::new()),
            Arc::new(NoSecrets),
            registry,
            Arc::clone(&flows) as Arc<dyn reyin_flow::FlowStore>,
            Arc::clone(&runs) as Arc<dyn reyin_flow::RunStore>,
        )
        .with_host(Arc::clone(&host) as Arc<dyn reyin_flow::HostAliases + Send + Sync>)
        // The engine tells the record before it quarantines a connection by itself, so a crash
        // right after the switch closes does not reopen it at the next start.
        .with_quarantine_hook({
            let record = Arc::clone(&record);
            Arc::new(move |name: &str| {
                if record
                    .update(|d| {
                        d.quarantined.insert(name.to_owned());
                    })
                    .is_err()
                {
                    tracing::warn!("an automatic quarantine could not be recorded before it began");
                }
            })
        });
        deps.config = cfg;
        let engine = Arc::new(FlowEngine::new(deps));
        // A run the store holds from before this start: resumed at an unfinished idempotent
        // step, or Interrupted for a person. A run with no stored context is never started
        // with a null payload.
        let recovery_deferred = match engine.recover().await {
            Ok(r) => {
                tracing::info!(
                    resumed = r.resumed,
                    interrupted = r.interrupted,
                    failed = r.failed,
                    waiting = r.waiting,
                    deferred = r.deferred,
                    "flow runs recovered"
                );
                r.deferred
            }
            Err(e) => return Err(format!("flow recovery: {e}")),
        };

        // The listener.
        let mut retention = Retention::default();
        retention.body_retention = Duration::from_secs(section.hooks.body_retention_hours * 3600);
        retention.sweep_interval = Duration::from_secs(section.hooks.sweep_interval_secs);
        let gate = RefeedGate::new();
        let (listener, listener_secrets) = match &catalog {
            Some(cat) => {
                let presets = Presets::builtin()
                    .map_err(|_| "the built-in presets did not load".to_owned())?;
                let mut inbound = inbound_base(section)?;
                inbound.retention = retention.clone();
                let mut by_name = HashMap::new();
                for c in &section.connections {
                    let id = ConnectionId::parse(&c.name).map_err(|e| e.to_string())?;
                    let preset = presets.get(&c.preset).ok_or("unknown preset")?;
                    let sref = SecretRef::parse(&secret_name(&c.name)).ok_or("bad secret name")?;
                    inbound.routes.push(
                        RouteConfig::from_preset(id.clone(), preset, sref.clone())
                            .map_err(|e| e.to_string())?,
                    );
                    by_name.insert(sref, cat.for_connection(id));
                }
                let secrets = Arc::new(ListenerSecrets { by_name });
                let l = InboundListener::bind(
                    inbound,
                    Arc::clone(&secrets) as Arc<dyn SecretSetStore>,
                    Arc::clone(&deliveries) as Arc<dyn reyin_hooks::inbound::DeliveryStore>,
                    Arc::clone(&clock),
                )
                .await
                .map_err(|e| match e {
                    // The registry code on every refusal of an unsafe listener, also at the
                    // bind (a key file that is not user-only, an identity that does not load).
                    InboundError::UnsafeBind => format!("E_INSECURE_CHANNEL: listener: {e}"),
                    other => format!("listener: {other}"),
                })?
                .with_refeed_gate(gate.clone());
                (Some(Arc::new(l)), Some(secrets))
            }
            None => (None, None),
        };
        let _ = listener_secrets;

        let flow_lock = Arc::new(RwLock::new(()));
        let pollers = Pollers::new(
            egress,
            section,
            Stores {
                cursors,
                deliveries: Arc::clone(&deliveries),
                flows: Arc::clone(&flows),
                engine: Arc::clone(&engine),
                flow_lock: Arc::clone(&flow_lock),
            },
            Arc::clone(&clock),
            seams.schedule_clock.take(),
        )?;

        let (stop, _) = watch::channel(false);
        let this = Arc::new(Self {
            engine: Arc::clone(&engine),
            flows,
            runs,
            deliveries: Arc::clone(&deliveries),
            host,
            batches,
            held,
            record,
            ledger,
            flow_lock,
            catalog,
            listener,
            pollers,
            http,
            notify,
            notices,
            effects: AtomicUsize::new(0),
            retention: retention.clone(),
            reenable_failed: Mutex::new(BTreeSet::new()),
            handoff_wake: Arc::new(tokio::sync::Notify::new()),
            recovery_deferred,
            stop,
            tasks: Mutex::new(Vec::new()),
            stopped: AtomicBool::new(false),
        });
        this.spawn_tasks(&gate, &clock);
        Ok(this)
    }

    fn spawn_tasks(self: &Arc<Self>, gate: &RefeedGate, clock: &Arc<dyn Clock>) {
        let mut tasks = Vec::new();
        let rx = || self.stop.subscribe();

        // Engine workers.
        for _ in 0..2 {
            let e = Arc::clone(&self.engine);
            tasks.push(tokio::spawn(async move { e.run_worker().await }));
        }

        // The hand-off loop: pending deliveries to the engine. It runs without a listener
        // (a restart re-feeds what was pending) and it takes the flow lock for reading, so a
        // flow mutation never overlaps a pass.
        {
            let handoff = HandOff::new(
                Arc::clone(&self.deliveries) as Arc<dyn reyin_hooks::inbound::DeliveryStore>,
                Arc::clone(&self.engine) as Arc<dyn TriggerSink>,
                Arc::clone(clock),
            )
            .with_gate(gate.clone())
            .with_shaper(self.pollers.shaper());
            let lock = Arc::clone(&self.flow_lock);
            let pollers = Arc::clone(&self.pollers);
            let stop = rx();
            let wake = Arc::clone(&self.handoff_wake);
            tasks.push(tokio::spawn(async move {
                let mut backoff = Duration::from_secs(1);
                let mut stop_wait = Box::pin(stopped(stop));
                loop {
                    let wait = {
                        let _g = lock.read().await;
                        // The event kind of a row comes from the topics the shaper knows:
                        // they are bound from the stored flows before every pass (a restart
                        // with a pending polled row, a flow enabled a moment ago).
                        pollers.bind_topics().await;
                        match handoff.run_once().await {
                            Ok(r) if r.deferred == 0 => {
                                backoff = Duration::from_secs(1);
                                HANDOFF_IDLE
                            }
                            _ => {
                                let w = backoff;
                                backoff = (backoff * 2).min(Duration::from_secs(60));
                                w
                            }
                        }
                    };
                    tokio::select! {
                        biased;
                        () = &mut stop_wait => return,
                        () = tokio::time::sleep(wait) => {}
                        // A resume or a release: look now and start the backoff over.
                        () = wake.notified() => backoff = Duration::from_secs(1),
                    }
                }
            }));
        }

        // Runs the start-up recovery deferred: asked for again with a backoff, no restart needed.
        let engine = Arc::clone(&self.engine);
        tasks.extend(spawn_recovery_retry(
            self.recovery_deferred,
            move || {
                let engine = Arc::clone(&engine);
                async move { engine.recover().await.map(|r| r.deferred) }
            },
            rx(),
            RetryPolicy::DAEMON,
        ));

        // The retention sweep of delivery bodies: not tied to the listener or to any route.
        {
            let store = Arc::clone(&self.deliveries);
            let clock = Arc::clone(clock);
            let retention = self.retention.clone();
            let gate = gate.clone();
            let stop = rx();
            tasks.push(tokio::spawn(async move {
                let mut stop_wait = Box::pin(stopped(stop));
                loop {
                    sweep_gated(&*store, &*clock, &retention, &gate).await;
                    tokio::select! {
                        biased;
                        () = &mut stop_wait => return,
                        () = tokio::time::sleep(retention.sweep_interval) => {}
                    }
                }
            }));
        }

        // The pollers and the schedule runners follow the enabled flows, the kill switch and
        // the quarantine (once a second, and at once at the start).
        {
            let pollers = Arc::clone(&self.pollers);
            let stop = rx();
            tasks.push(tokio::spawn(async move {
                let mut stop_wait = Box::pin(stopped(stop));
                loop {
                    pollers.sync().await;
                    tokio::select! {
                        biased;
                        () = &mut stop_wait => return,
                        () = tokio::time::sleep(crate::pollers::SYNC_EVERY) => {}
                    }
                }
            }));
        }

        // The listener.
        if let Some(l) = &self.listener {
            let l = Arc::clone(l);
            let stop = rx();
            tasks.push(tokio::spawn(async move {
                let _ = l.serve(stopped(stop)).await;
            }));
        }

        // History retention, hourly, and the record of connections the engine quarantined.
        {
            let me = Arc::clone(self);
            let stop = rx();
            tasks.push(tokio::spawn(async move {
                let mut stop_wait = Box::pin(stopped(stop));
                let mut ticks = 0_u32;
                loop {
                    tokio::select! {
                        biased;
                        () = &mut stop_wait => return,
                        () = tokio::time::sleep(Duration::from_secs(1)) => {}
                    }
                    me.sync_record();
                    ticks += 1;
                    if ticks % 3600 == 1 {
                        let _ = me.engine.prune().await;
                    }
                }
            }));
        }
        *self.tasks.lock().unwrap_or_else(PoisonError::into_inner) = tasks;
    }

    /// Writes connections the engine quarantined by itself into the record. It only adds:
    /// a release goes through [`Automation::release`], which removes them.
    pub fn sync_record(&self) {
        let now: BTreeSet<String> = self.engine.quarantined().into_iter().collect();
        let saved = self.record.get();
        if now.difference(&saved.quarantined).next().is_some() {
            let _ = self
                .record
                .update(|d| d.quarantined.extend(now.iter().cloned()));
        }
    }

    /// The kill switch. The record is written first, so a crash between the two leaves the
    /// switch closed after a restart, never open.
    ///
    /// # Errors
    /// The record or the engine's audit row could not be written.
    pub async fn pause(&self, actor: reyin_flow::Actor) -> Result<(), String> {
        self.record
            .update(|d| d.paused = true)
            .map_err(|_| "the pause could not be recorded".to_owned())?;
        let r = self
            .engine
            .pause_all(actor)
            .await
            .map_err(|_| "the pause audit row could not be written".to_owned());
        // The pollers stop now, not at the next look.
        self.pollers.sync().await;
        r
    }

    /// Opens the kill switch. The engine goes first (its audit row comes before the
    /// switch opens); the record follows.
    ///
    /// # Errors
    /// `Forbidden` for the engine itself, or a write error.
    pub async fn resume(&self, actor: reyin_flow::Actor) -> Result<(), reyin_flow::FlowError> {
        self.engine.resume_all(actor).await?;
        let _ = self.record.update(|d| d.paused = false);
        self.handoff_wake.notify_one();
        self.pollers.sync().await;
        Ok(())
    }

    /// Quarantines a connection (record first).
    ///
    /// # Errors
    /// The record or the audit row could not be written.
    pub async fn quarantine(&self, name: &str, actor: reyin_flow::Actor) -> Result<(), String> {
        let alias = Alias::parse(name).ok_or("not a connection")?;
        self.record
            .update(|d| {
                d.quarantined.insert(name.to_owned());
            })
            .map_err(|_| "the quarantine could not be recorded".to_owned())?;
        let r = self
            .engine
            .quarantine(&alias, actor)
            .await
            .map_err(|_| "the quarantine audit row could not be written".to_owned());
        self.pollers.sync().await;
        r
    }

    /// Releases a connection (engine first, then the record).
    ///
    /// # Errors
    /// `Forbidden` for the engine itself, or a write error.
    pub async fn release(
        &self,
        name: &str,
        actor: reyin_flow::Actor,
    ) -> Result<(), reyin_flow::FlowError> {
        let alias = Alias::parse(name).ok_or(reyin_flow::FlowError::UnknownFlow)?;
        self.engine.release_quarantine(&alias, actor).await?;
        let _ = self.record.update(|d| {
            d.quarantined.remove(name);
        });
        self.handoff_wake.notify_one();
        self.pollers.sync().await;
        Ok(())
    }

    /// Unix milliseconds (the clock of the run store).
    #[must_use]
    pub fn engine_now(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(0)
    }

    /// Whether the connection's secret exists and is readable (a presence flag; never a value).
    pub async fn secret_present(&self, connection: &str) -> bool {
        let (Some(cat), Ok(id), Some(sref)) = (
            &self.catalog,
            ConnectionId::parse(connection),
            SecretRef::parse(&secret_name(connection)),
        ) else {
            return false;
        };
        cat.for_connection(id).exists(&sref).await.unwrap_or(false)
    }

    /// The bound address of the listener.
    #[must_use]
    pub fn hooks_addr(&self) -> Option<std::net::SocketAddr> {
        self.listener.as_ref().and_then(|l| l.local_addr())
    }

    /// The summary of the module for the daemon status: counts and flags only, no address,
    /// secret, locator or name.
    #[must_use]
    pub fn status_json(&self) -> serde_json::Value {
        serde_json::json!({
            "paused": self.engine.is_paused(),
            "quarantined": self.engine.quarantined().len(),
            "connections": self.host.connection_names().len(),
            "listening": self.listener.is_some(),
            "pollers": self.pollers.counts().0,
            "schedules": self.pollers.counts().1,
            "queued_runs": self.engine.queued(),
            "local_notices": self.notices.count(),
        })
    }

    /// Stops the module: the listener stops accepting, the hand-off ends, the engine drains.
    pub async fn shutdown(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.stop.send(true);
        self.pollers.stop_all();
        // Intake is shut first. A webhook delivery that arrives from now on is still
        // answered 2xx by the listener once its row is durable (the listener drains on its
        // own `DRAIN_DEADLINE`); the hand-off finds the engine `Draining`, keeps the row
        // `pending` and the next start feeds it again, so the sender never sees a refusal
        // and nothing is lost. Running steps get `ENGINE_DRAIN_DEADLINE`; then the engine
        // cancels what is left and waits at most `reyin_flow::engine::DRAIN_MAX_EXTRA`.
        // Cancelled runs are stored ended before they leave the engine; a cut-off
        // non-idempotent call is left for a person (`needs_decision`).
        let report = self.engine.drain(ENGINE_DRAIN_DEADLINE).await;
        if report.deadline_reached || !report.unsettled.is_empty() {
            tracing::warn!(
                finished = report.finished.len(),
                cancelled = report.cancelled.len(),
                needs_decision = report.needs_decision.len(),
                waiting = report.waiting.len(),
                unsettled = report.unsettled.len(),
                "flow runs were cut off by the shutdown"
            );
        }
        // The engine workers end at once (the queue is empty); the other tasks share one
        // `SHUTDOWN_TASK_WAIT` budget, so the module stops within `AUTOMATION_STOP_MAX`.
        let tasks: Vec<_> =
            std::mem::take(&mut *self.tasks.lock().unwrap_or_else(PoisonError::into_inner));
        let _ = tokio::time::timeout(SHUTDOWN_TASK_WAIT, async {
            for t in tasks {
                let _ = t.await;
            }
        })
        .await;
        self.sync_record();
    }
}

/// How long running flow steps may go on at shutdown before the engine cancels them: the
/// webhook listener's own drain deadline, so both stop on the same budget.
pub const ENGINE_DRAIN_DEADLINE: Duration = reyin_hooks::inbound::DRAIN_DEADLINE;

/// How long shutdown waits, in all, for the background tasks after the drain.
const SHUTDOWN_TASK_WAIT: Duration = Duration::from_secs(15);

/// The longest the automation module takes to stop: the drain deadline, the engine's
/// `DRAIN_MAX_EXTRA` after it, then the shared task wait (10 + 6 + 15 = 31 s).
pub const AUTOMATION_STOP_MAX: Duration = ENGINE_DRAIN_DEADLINE
    .saturating_add(reyin_flow::engine::DRAIN_MAX_EXTRA)
    .saturating_add(SHUTDOWN_TASK_WAIT);

/// Unix seconds.
#[must_use]
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// An environment with nothing in it (the backend when `main` stashed none).
struct NoEnv;

impl reyin_hooks::secrets::EnvSource for NoEnv {
    fn take(&mut self, _key: &str) -> Option<zeroize::Zeroizing<Vec<u8>>> {
        None
    }
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod retry_tests {
    use super::*;
    use reyin_flow::FlowError;
    use std::collections::VecDeque;
    use std::time::Instant;

    type Script = Mutex<VecDeque<Result<usize, FlowError>>>;

    fn policy(first: u64, cap: u64, max: u32) -> RetryPolicy {
        RetryPolicy {
            first: Duration::from_millis(first),
            cap: Duration::from_millis(cap),
            max,
        }
    }

    /// Runs the loop over a script; an empty script keeps answering `fallback`. Returns the end
    /// and the instants of the calls.
    async fn drive(
        script: Vec<Result<usize, FlowError>>,
        fallback: usize,
        p: RetryPolicy,
    ) -> (RetryEnd, Vec<Instant>) {
        let script: Arc<Script> = Arc::new(Mutex::new(script.into()));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = watch::channel(false);
        let (s, c) = (Arc::clone(&script), Arc::clone(&calls));
        let end = retry_recovery(
            move || {
                c.lock().unwrap().push(Instant::now());
                let next = s.lock().unwrap().pop_front();
                async move { next.unwrap_or(Ok(fallback)) }
            },
            rx,
            p,
        )
        .await;
        drop(tx);
        let at = calls.lock().unwrap().clone();
        (end, at)
    }

    #[tokio::test]
    async fn a_deferred_run_is_retried_until_none_is_left() {
        let (end, calls) = drive(vec![Ok(2), Ok(1), Ok(0)], 9, policy(1, 5, 20)).await;
        assert_eq!(end, RetryEnd::Done);
        assert_eq!(calls.len(), 3);
    }

    #[test]
    fn the_wait_doubles_and_is_capped() {
        let ms = |p: RetryPolicy| waits(p).map(|w| w.as_millis()).collect::<Vec<_>>();
        assert_eq!(ms(policy(1, 8, 6)), [1, 2, 4, 8, 8, 8]);
        assert_eq!(ms(policy(1_000, 60_000, 20)).len(), 20);
        let total: u128 = ms(RetryPolicy::DAEMON).iter().sum();
        assert_eq!(total, 903_000, "about 15 minutes in all");
        assert!(ms(policy(5, 5, 0)).is_empty());
    }

    #[tokio::test]
    async fn the_loop_makes_one_call_per_wait() {
        let (end, calls) = drive(vec![], 1, policy(1, 2, 6)).await;
        assert_eq!((end, calls.len()), (RetryEnd::GaveUp, 6));
    }

    #[tokio::test]
    async fn a_store_that_is_damaged_stops_the_retry() {
        let bad = Err(FlowError::Store(reyin_flow::StoreError::Corrupt));
        let (end, calls) = drive(vec![Ok(1), bad], 1, policy(1, 2, 20)).await;
        assert_eq!((end, calls.len()), (RetryEnd::Failed, 2));
        let unavailable = Err(FlowError::Store(reyin_flow::StoreError::Unavailable));
        let (end, calls) = drive(vec![unavailable, Ok(0)], 1, policy(1, 2, 20)).await;
        assert_eq!((end, calls.len()), (RetryEnd::Done, 2));
    }

    #[tokio::test]
    async fn the_retry_task_starts_only_when_runs_are_deferred() {
        let calls = Arc::new(Mutex::new(0u32));
        let counted = |c: &Arc<Mutex<u32>>| {
            let c = Arc::clone(c);
            move || {
                *c.lock().unwrap() += 1;
                async { Ok(0) }
            }
        };
        let (_tx, rx) = watch::channel(false);
        assert!(spawn_recovery_retry(0, counted(&calls), rx.clone(), policy(1, 2, 5)).is_none());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(*calls.lock().unwrap(), 0);
        let task = spawn_recovery_retry(3, counted(&calls), rx, policy(1, 2, 5)).expect("a task");
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("ends")
            .unwrap();
        assert_eq!(
            *calls.lock().unwrap(),
            1,
            "asked again once, then none left"
        );
    }

    #[tokio::test]
    async fn it_stops_after_the_bound_and_never_calls_more() {
        let (end, calls) = drive(vec![], 3, policy(1, 2, 4)).await;
        assert_eq!(end, RetryEnd::GaveUp);
        assert_eq!(calls.len(), 4);
    }

    #[tokio::test]
    async fn a_closed_engine_ends_the_loop() {
        let (end, calls) = drive(vec![Ok(1), Err(FlowError::Draining)], 1, policy(1, 2, 20)).await;
        assert_eq!(end, RetryEnd::Closed);
        assert_eq!(calls.len(), 2);
    }

    #[tokio::test]
    async fn a_failed_call_is_tried_again() {
        let busy = || Err(FlowError::Busy { retry_after: None });
        let (end, calls) = drive(vec![busy(), busy(), Ok(0)], 9, policy(1, 2, 20)).await;
        assert_eq!(end, RetryEnd::Done);
        assert_eq!(calls.len(), 3);
    }

    #[tokio::test]
    async fn the_stop_signal_ends_a_wait_with_no_further_call() {
        let calls = Arc::new(Mutex::new(0u32));
        let (tx, rx) = watch::channel(false);
        let c = Arc::clone(&calls);
        let task = tokio::spawn(retry_recovery(
            move || {
                *c.lock().unwrap() += 1;
                async { Ok(1) }
            },
            rx,
            policy(5, 5, 1000),
        ));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _ = tx.send(true);
        let end = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("ends promptly")
            .unwrap();
        assert_eq!(end, RetryEnd::Stopped);
        let made = *calls.lock().unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(*calls.lock().unwrap(), made);
        // A long wait is cut short too.
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(retry_recovery(
            || async { Ok(1) },
            rx,
            policy(60_000, 60_000, 20),
        ));
        let _ = tx.send(true);
        let end = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("ends promptly")
            .unwrap();
        assert_eq!(end, RetryEnd::Stopped);
    }

    #[tokio::test]
    async fn a_call_in_flight_when_stop_is_set_finishes() {
        let done = Arc::new(Mutex::new(false));
        let (tx, rx) = watch::channel(false);
        let d = Arc::clone(&done);
        let task = tokio::spawn(retry_recovery(
            move || {
                let d = Arc::clone(&d);
                async move {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    *d.lock().unwrap() = true;
                    Ok(1)
                }
            },
            rx,
            policy(5, 5, 1000),
        ));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _ = tx.send(true);
        let end = task.await.unwrap();
        assert_eq!(end, RetryEnd::Stopped);
        assert!(*done.lock().unwrap(), "the call in flight was cut off");
    }
}
