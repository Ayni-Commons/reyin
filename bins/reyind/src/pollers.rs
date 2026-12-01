// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The pollers and the schedule runners of the daemon: the first outbound network
//! use of the daemon.
//!
//! ```text
//! enabled flows --sync (1 s)--> wanted pollers --> Poller::run --> GuardedClient --> platform API
//!                                                       |  accept (dedupe key per item)
//!                                                       v
//!                               SqliteDeliveryStore (pending) --> HandOff (EventShaper) --> engine
//! ```
//!
//! Secure properties, each with a test in `tests/pollers.rs`:
//!
//! * **One host per connection.** The client is built from a policy with one entry per
//!   pollable connection: the host the preset names for the owner's `shop` (or the owner's
//!   own `host` for a preset without a pattern), port 443, redirects off, no local exception,
//!   no proxy and no root added. A redirect, a `Link` header or an item that names another host
//!   is refused before a socket opens. The client is not built at all when no connection polls.
//! * **The credential goes to the auth slot only.** The preset's slot (header, Basic or query)
//!   takes the connection's own `poll_secret` (or, without one, its webhook `secret`) from its
//!   own store; the secret reaches no log, status,
//!   audit row, file or error here.
//! * **Fail closed.** A connection whose secret cannot be read does not start a poller (the
//!   status says `secret_missing`); a rejected credential pauses the poller until
//!   `hooks.check_secret` runs; the kill switch and a quarantine stop the pollers at once and
//!   the release starts them again (the cursor is stored, so nothing is listed twice beyond what
//!   the dedupe table absorbs).
//! * **The cursor moves only after every item was accepted** (the [`Poller`] contract) and is
//!   kept in `automation.db`, so a restart resumes where the last complete run stopped.
//! * **A polled item and a webhook delivery are one order.** Both reach the flow through the
//!   same hand-off with the platform's own object as the payload, so the flow's business key and
//!   version (RR-11) make the second one a duplicate.
//! * **Bounded work.** One run asks for at most 20 pages and 5,000 items, every page is a leased
//!   fetch of the per-connection limit, `hooks.poll_now` is refused inside the minimum interval
//!   of a connection and joins a run that is already waiting.
//!
//! Limits: the polling source reads the preset's one list (orders); a flow's poll `resource`
//! must be `orders`. The field map of a preset is not applied to the events (flows address the
//! platform's own fields). A schedule runner starts fresh at each start of the daemon: a tick
//! missed while it was down is not caught up.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use reyin::automation::store::{SqliteCursorStore, SqliteDeliveryStore, SqliteFlowStore};
use reyin_flow::engine::FlowEngine;
use reyin_flow::{
    BoxFuture, CancelSource, Clock, Delivery, FlowError, FlowId, FlowStore as _, ScheduleSource,
    SecretRef, SecretStore, TriggerEvent, TriggerSink, TriggerSpec,
};
use reyin_hooks::client::executor::{Destination, HttpRequestExecutor};
use reyin_hooks::client::notify::{LocalNotices, NotifyExecutor, NotifyTarget};
use reyin_hooks::client::{
    AuthSlot, ConnectionEgress, EgressLimits, EgressPolicy, GuardedClient, HeaderName, HttpError,
    RedirectPolicy,
};
use reyin_hooks::egress::AllowEntry;
use reyin_hooks::fetch_limit::FetchGate;
use reyin_hooks::flow_glue::EventShaper;
use reyin_hooks::inbound::DeliveryStore;
use reyin_hooks::poll::{
    HintRouter, PollConfig, PollControl, PollEndpoint, PollState, Poller, PresetPollSource,
};
use reyin_hooks::preset::{AuthSlot as PresetAuth, PlatformPreset, Presets};
use reyin_hooks::secrets::{SecretSetStore, SecretStoreError};
use reyin_hooks::{ConnectionId, Topic, TriggerName};
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, RwLock, watch};
use tokio::task::JoinHandle;

use crate::config::{AutomationSection, ConnectionSection, EgressSection};

/// The only poll resource: the list both built-in presets describe.
pub const RESOURCE: &str = "orders";
/// How often the wanted pollers are compared with the running ones.
pub const SYNC_EVERY: Duration = Duration::from_secs(1);

// ---- configuration -------------------------------------------------------------------------

/// What a connection needs to poll, after the checks of [`poll_setup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollSetup {
    /// The one host the connection may reach.
    pub host: String,
    /// The API version of the preset path, when it has one.
    pub api_version: Option<String>,
    /// The user of a Basic credential.
    pub api_user: Option<String>,
}

/// A lowercase DNS name that is not an address: the owner's own host for a preset with no
/// host pattern.
fn host_ok(h: &str) -> bool {
    let labels: Vec<&str> = h.split('.').collect();
    h.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| {
            (1..=63).contains(&l.len())
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
        // An all-numeric last label is an address, never a name.
        && labels
            .last()
            .is_some_and(|l| !l.bytes().all(|b| b.is_ascii_digit()))
        && AllowEntry::host(h).is_ok()
}

/// Checks the polling keys of one connection against its preset.
///
/// # Errors
/// A fixed sentence naming the kind of value that is wrong, never the value.
pub fn poll_setup(
    c: &ConnectionSection,
    preset: &PlatformPreset,
) -> Result<Option<PollSetup>, &'static str> {
    if c.shop.is_none() && c.host.is_none() {
        return if c.api_version.is_some() || c.api_user.is_some() {
            Err("api_version and api_user need shop or host")
        } else {
            Ok(None)
        };
    }
    let poll = preset
        .poll()
        .ok_or("the preset of a polling connection has no poll section")?;
    let has_pattern = preset.source_host("probe").is_ok();
    let host = match (&c.shop, &c.host) {
        (Some(_), Some(_)) => return Err("shop and host exclude each other"),
        (Some(shop), None) => preset
            .source_host(shop)
            .map_err(|_| "shop is not a valid shop name for this preset")?,
        (None, Some(host)) => {
            if has_pattern {
                return Err("this preset has a host pattern: set shop, not host");
            }
            if !host_ok(host) {
                return Err("host is not a lowercase DNS name");
            }
            host.clone()
        }
        (None, None) => return Ok(None),
    };
    let needs_version = poll.list_path.contains("{api_version}");
    if needs_version != c.api_version.is_some() {
        return Err(if needs_version {
            "this preset needs api_version"
        } else {
            "this preset has no api version"
        });
    }
    PollEndpoint::new(&host, None, c.api_version.as_deref())
        .map_err(|_| "api_version is not a valid version text")?;
    match (preset.auth(), &c.api_user) {
        (Some(PresetAuth::Basic), Some(u)) => {
            if u.is_empty() || u.len() > 128 || u.contains(':') || !u.is_ascii() {
                return Err("api_user is not a valid user name");
            }
        }
        (Some(PresetAuth::Basic), None) => return Err("this preset needs api_user"),
        (Some(_), None) => {}
        (Some(_), Some(_)) => return Err("this preset takes no api_user"),
        (None, _) => return Err("the preset has no credential slot"),
    }
    if let Some(PresetAuth::Header { template, .. }) = preset.auth()
        && !template.ends_with("{secret}")
    {
        return Err("the preset credential template is not supported");
    }
    Ok(Some(PollSetup {
        host,
        api_version: c.api_version.clone(),
        api_user: c.api_user.clone(),
    }))
}

/// Checks `[automation.egress]` and the polling keys of the connections.
///
/// # Errors
/// A fixed sentence naming the kind of value that is wrong.
pub fn validate_egress(section: &AutomationSection, presets: &Presets) -> Result<(), String> {
    let e = &section.egress;
    let ok = (1..=60).contains(&e.connect_timeout_secs)
        && (1..=120).contains(&e.total_timeout_secs)
        && (1..=60).contains(&e.idle_timeout_secs)
        && (1..=16_384).contains(&e.response_cap_kib)
        && e.host_rate.is_finite()
        && (0.1..=100.0).contains(&e.host_rate)
        && (1..=100).contains(&e.host_burst)
        && (1..=64).contains(&e.max_inflight)
        && (1..=120).contains(&e.fetch_per_minute)
        && (5..=3600).contains(&e.poll_now_min_interval_secs);
    if !ok {
        return Err("[automation.egress] holds a value out of range".into());
    }
    for c in &section.connections {
        let preset = presets
            .get(&c.preset)
            .ok_or("[[automation.connections]] preset is not a known preset")?;
        poll_setup(c, preset).map_err(|m| format!("[[automation.connections]] {m}"))?;
    }
    Ok(())
}

fn limits(e: &EgressSection) -> EgressLimits {
    EgressLimits {
        connect_timeout: Duration::from_secs(e.connect_timeout_secs),
        total_timeout: Duration::from_secs(e.total_timeout_secs),
        idle_timeout: Duration::from_secs(e.idle_timeout_secs),
        max_total_timeout: Duration::from_secs(120),
        response_cap: e.response_cap_kib * 1024,
        request_cap: 1 << 20,
        host_rate: e.host_rate,
        host_burst: e.host_burst,
        max_inflight: e.max_inflight,
    }
}

// ---- the secrets of one connection ---------------------------------------------------------

/// The secret store of the client for one connection: it answers for that connection's secret
/// name and for nothing else (HK-S1).
pub struct OwnSecrets {
    name: SecretRef,
    store: reyin_hooks::secrets::ConnectionSecrets,
}

impl OwnSecrets {
    /// A store for `name` over the connection's own secrets.
    #[must_use]
    pub fn new(name: SecretRef, store: reyin_hooks::secrets::ConnectionSecrets) -> Self {
        Self { name, store }
    }
}

impl SecretStore for OwnSecrets {
    fn get<'a>(
        &'a self,
        r: &'a SecretRef,
    ) -> BoxFuture<'a, Result<reyin_flow::SecretValue, reyin_flow::SecretError>> {
        Box::pin(async move {
            if *r == self.name {
                self.store.get(r).await
            } else {
                Err(reyin_flow::SecretError::NotFound)
            }
        })
    }
}

impl SecretSetStore for OwnSecrets {
    fn get_set<'a>(
        &'a self,
        r: &'a SecretRef,
    ) -> BoxFuture<'a, Result<reyin_hooks::secrets::SecretSet, SecretStoreError>> {
        Box::pin(async move {
            if *r == self.name {
                self.store.get_set(r).await
            } else {
                Err(SecretStoreError::NotFound)
            }
        })
    }

    fn exists<'a>(&'a self, r: &'a SecretRef) -> BoxFuture<'a, Result<bool, SecretStoreError>> {
        Box::pin(async move {
            if *r == self.name {
                self.store.exists(r).await
            } else {
                Ok(false)
            }
        })
    }
}

// ---- seams ---------------------------------------------------------------------------------

/// Builds the outbound client from the policy. The default is [`GuardedClient::new`] (system
/// resolver, bundled public roots).
pub type ClientFactory =
    Box<dyn FnOnce(EgressPolicy, Arc<dyn Clock>) -> Result<GuardedClient, Box<HttpError>> + Send>;

/// Test seams of the start. Nothing here is reachable from a configuration file or the
/// environment: a shipped daemon starts with the default.
#[derive(Default)]
#[doc(hidden)]
pub struct Seams {
    /// Replaces the client (a test server's roots and resolver).
    pub client: Option<ClientFactory>,
    /// The port of every polling host (the default is 443).
    pub port: Option<u16>,
    /// The clock of the schedule runners.
    pub schedule_clock: Option<Arc<dyn Clock>>,
    /// Goes up by one for every secret read or presence check of the secrets catalog (a test
    /// proves a path reads no secret). Records no name and no value.
    pub secret_reads: Option<Arc<std::sync::atomic::AtomicUsize>>,
}

// ---- the module ----------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Poll,
    Reconcile,
}

impl Role {
    fn text(&self) -> &'static str {
        match self {
            Self::Poll => "poll",
            Self::Reconcile => "reconcile",
        }
    }
}

/// One poller the enabled flows ask for.
#[derive(Clone, Debug)]
struct Want {
    connection: String,
    topic: String,
    role: Role,
    name: TriggerName,
    secs: u32,
}

type Key = (String, String);

struct Runner {
    control: PollControl,
    want: Want,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    last_id: Mutex<Option<String>>,
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        self.task.abort();
    }
}

struct Sched {
    every: u32,
    cancel: CancelSource,
    task: JoinHandle<()>,
}

impl Drop for Sched {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.task.abort();
    }
}

/// The tick sink of the schedule runners: it takes the flow lock for reading, like the hand-off,
/// so a tick is never offered while a continuation put briefly disables the flow.
struct LockedSink {
    engine: Arc<FlowEngine>,
    lock: Arc<RwLock<()>>,
}

impl TriggerSink for LockedSink {
    fn deliver<'a>(
        &'a self,
        event: TriggerEvent,
    ) -> BoxFuture<'a, Result<Vec<Delivery>, FlowError>> {
        Box::pin(async move {
            let _g = self.lock.read().await;
            TriggerSink::deliver(&*self.engine, event).await
        })
    }
}

/// Why a wanted poller is not running.
#[derive(Clone, Debug)]
struct Idle {
    connection: String,
    topic: String,
    role: Role,
    reason: &'static str,
}

struct Pollable {
    id: ConnectionId,
    source: Arc<PresetPollSource>,
    secrets: Arc<OwnSecrets>,
    /// The name of the credential the auth slot sends.
    secret: SecretRef,
    /// The credential is the connection's own `poll_secret` (not the webhook secret).
    separate: bool,
}

/// Why `hooks.poll_now` did not start a run.
#[derive(Debug, PartialEq, Eq)]
pub enum PollNowError {
    /// No such connection, or no flow wants that topic.
    NotFound,
    /// The poller exists but is not running (paused, quarantined, no secret).
    Unavailable,
    /// Inside the minimum interval of the connection.
    RateLimited {
        /// When to ask again.
        retry_after_ms: u64,
    },
}

/// The pollers and schedule runners.
pub struct Pollers {
    client: Option<Arc<GuardedClient>>,
    pollable: BTreeMap<String, Pollable>,
    all_connections: Vec<ConnectionId>,
    gate: FetchGate,
    shaper: Arc<EventShaper>,
    cursors: Arc<SqliteCursorStore>,
    deliveries: Arc<SqliteDeliveryStore>,
    flows: Arc<SqliteFlowStore>,
    engine: Arc<FlowEngine>,
    flow_lock: Arc<RwLock<()>>,
    clock: Arc<dyn Clock>,
    schedule_clock: Arc<dyn Clock>,
    max_pending: u64,
    min_interval: Duration,
    running: Mutex<BTreeMap<Key, Runner>>,
    schedules: Mutex<BTreeMap<String, Sched>>,
    idle: Mutex<Vec<Idle>>,
    last_now: Mutex<HashMap<String, Instant>>,
    seq: AtomicU64,
    epoch: u64,
    sync_lock: AsyncMutex<()>,
}

impl std::fmt::Debug for Pollers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pollers").finish_non_exhaustive()
    }
}

/// The trigger name of a poll: the cursor key of the pair (connection, name).
fn poll_name(role: &Role, topic: &str) -> Option<TriggerName> {
    use sha2::{Digest, Sha256};
    let clean: String = topic
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    let h: String = Sha256::digest(topic.as_bytes())
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect();
    TriggerName::parse(&format!("{}-{clean}-{h}", role.text())).ok()
}

/// The cursor key of the poller of a poll flow's resource.
#[must_use]
pub fn poll_trigger_name(resource: &str) -> Option<TriggerName> {
    poll_name(&Role::Poll, resource)
}

async fn stopped(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// The outbound side of the daemon, built before the engine (the `http_request` executor is
/// registered with the engine) and handed to the pollers afterwards.
pub struct Egress {
    client: Option<Arc<GuardedClient>>,
    pollable: BTreeMap<String, Pollable>,
    all_connections: Vec<ConnectionId>,
    destinations: Vec<Destination>,
    /// The notify-webhook connections (`[[automation.notify_webhooks]]`).
    notify_targets: Vec<NotifyTarget>,
    /// Every secret of the configuration: a `notify` message is scrubbed of all of them.
    secrets: Vec<(SecretRef, Arc<dyn SecretSetStore>)>,
}

impl Egress {
    /// Builds the outbound side: the client (only when a connection has an outbound host), the
    /// per-connection poll sources and the destinations the `http_request` step may reach (the
    /// same host, port and credential slot the pollers use, from the same configuration).
    ///
    /// # Errors
    /// A fixed sentence when the configuration or the client cannot be set up.
    pub fn build(
        section: &AutomationSection,
        catalog: Option<&reyin_hooks::secrets::CatalogSecrets>,
        clock: &Arc<dyn Clock>,
        seams: &mut Seams,
    ) -> Result<Self, String> {
        let presets =
            Presets::builtin().map_err(|_| "the built-in presets did not load".to_owned())?;
        let mut pollable = BTreeMap::new();
        let mut connections = Vec::new();
        let mut all = Vec::new();
        let mut destinations = Vec::new();
        for c in &section.connections {
            let id = ConnectionId::parse(&c.name).map_err(|e| e.to_string())?;
            all.push(id.clone());
            let preset = presets.get(&c.preset).ok_or("unknown preset")?;
            let Some(setup) = poll_setup(c, preset).map_err(str::to_owned)? else {
                continue;
            };
            let Some(cat) = catalog else { continue };
            let separate = c.poll_secret.is_some();
            let sref = SecretRef::parse(&if separate {
                crate::automation::poll_secret_name(&c.name)
            } else {
                crate::automation::secret_name(&c.name)
            })
            .ok_or("bad secret name")?;
            let secrets = Arc::new(OwnSecrets::new(
                sref.clone(),
                cat.for_connection(id.clone()),
            ));
            let poll = preset.poll().ok_or("no poll section")?.clone();
            let endpoint = PollEndpoint::new(&setup.host, seams.port, setup.api_version.as_deref())
                .map_err(|_| "bad poll endpoint".to_owned())?;
            let source = Arc::new(
                PresetPollSource::new(id.clone(), endpoint, poll)
                    .map_err(|_| "bad poll source".to_owned())?,
            );
            let slot = match preset.auth() {
                Some(PresetAuth::Header { name, template }) => AuthSlot::Header {
                    name: HeaderName::from_bytes(name.to_ascii_lowercase().as_bytes())
                        .map_err(|_| "bad credential header")?,
                    prefix: template.trim_end_matches("{secret}").to_owned(),
                    secret: sref.clone(),
                },
                Some(PresetAuth::Basic) => AuthSlot::Basic {
                    user: setup.api_user.clone().ok_or("api_user missing")?,
                    secret: sref.clone(),
                },
                Some(PresetAuth::Query { name }) => AuthSlot::Query {
                    name: name.clone(),
                    secret: sref.clone(),
                },
                None => return Err("the preset has no credential slot".into()),
            };
            let mut egress = ConnectionEgress::new(id.clone());
            let mut entry = AllowEntry::host(&setup.host).map_err(|_| "bad host")?;
            if let Some(p) = seams.port {
                entry = entry.with_ports(&[p]).map_err(|_| "bad port")?;
            }
            egress.allow = vec![entry];
            egress.redirects = RedirectPolicy::Off;
            egress = egress.with_auth(slot, Arc::clone(&secrets) as Arc<dyn SecretSetStore>);
            destinations.push(
                Destination::new(&egress, &setup.host, seams.port)
                    .map_err(|_| "bad outbound destination")?,
            );
            connections.push(egress);
            pollable.insert(
                c.name.clone(),
                Pollable {
                    id,
                    source,
                    secrets,
                    secret: sref,
                    separate,
                },
            );
        }
        // The notify-webhook connections: their host and nothing else, no credential slot.
        let mut notify_targets = Vec::new();
        for n in &section.notify_webhooks {
            let id = ConnectionId::parse(&n.name).map_err(|e| e.to_string())?;
            let target = NotifyTarget::parse(id, &n.url, seams.port)
                .map_err(|_| "bad notify-webhook url".to_owned())?;
            connections.push(target.egress().map_err(|_| "bad notify-webhook host")?);
            notify_targets.push(target);
        }
        let mut secrets: Vec<(SecretRef, Arc<dyn SecretSetStore>)> = Vec::new();
        if let Some(cat) = catalog {
            for c in &section.connections {
                let id = ConnectionId::parse(&c.name).map_err(|e| e.to_string())?;
                let mut names = vec![crate::automation::secret_name(&c.name)];
                if c.poll_secret.is_some() {
                    names.push(crate::automation::poll_secret_name(&c.name));
                }
                for name in names {
                    let sref = SecretRef::parse(&name).ok_or("bad secret name")?;
                    secrets.push((
                        sref.clone(),
                        Arc::new(OwnSecrets::new(sref, cat.for_connection(id.clone()))),
                    ));
                }
            }
        }
        let client = if connections.is_empty() {
            None
        } else {
            let policy = EgressPolicy {
                global_allow: Vec::new(),
                connections,
                limits: limits(&section.egress),
            };
            let client = match seams.client.take() {
                Some(f) => f(policy, Arc::clone(clock)).map_err(|_| ()),
                None => GuardedClient::new(policy, Arc::clone(clock)).map_err(|_| ()),
            }
            .map_err(|()| "the outbound client could not be set up".to_owned())?;
            Some(Arc::new(client))
        };
        Ok(Self {
            client,
            pollable,
            all_connections: all,
            destinations,
            notify_targets,
            secrets,
        })
    }

    /// The `notify` executor over this client: `local` goes to `local`, a webhook step reaches
    /// a notify-webhook connection and nothing else.
    #[must_use]
    pub fn notify_executor(&self, local: Arc<dyn LocalNotices>) -> NotifyExecutor {
        NotifyExecutor::new(
            self.client.clone(),
            self.notify_targets.clone(),
            Some(local),
            self.secrets.clone(),
        )
    }

    /// The `http_request` executor over this client: a connection is bound for a step exactly
    /// when it has an outbound host (`shop` or `host`).
    #[must_use]
    pub fn http_executor(&self) -> HttpRequestExecutor {
        HttpRequestExecutor::new(self.client.clone(), self.destinations.clone())
    }
}

impl Pollers {
    /// Builds the module over the outbound side.
    ///
    /// # Errors
    /// A fixed sentence when the module cannot be set up.
    pub fn new(
        egress: Egress,
        section: &AutomationSection,
        stores: Stores,
        clock: Arc<dyn Clock>,
        schedule_clock: Option<Arc<dyn Clock>>,
    ) -> Result<Arc<Self>, String> {
        let Egress {
            client,
            pollable,
            all_connections: all,
            ..
        } = egress;
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Ok(Arc::new(Self {
            client,
            pollable,
            all_connections: all,
            gate: FetchGate::new(section.egress.fetch_per_minute),
            shaper: Arc::new(EventShaper::new(Arc::new(HintRouter::new()))),
            cursors: stores.cursors,
            deliveries: stores.deliveries,
            flows: stores.flows,
            engine: stores.engine,
            flow_lock: stores.flow_lock,
            schedule_clock: schedule_clock.unwrap_or_else(|| Arc::clone(&clock)),
            clock,
            max_pending: section.hooks.max_pending_per_connection,
            min_interval: Duration::from_secs(section.egress.poll_now_min_interval_secs),
            running: Mutex::new(BTreeMap::new()),
            schedules: Mutex::new(BTreeMap::new()),
            idle: Mutex::new(Vec::new()),
            last_now: Mutex::new(HashMap::new()),
            seq: AtomicU64::new(0),
            epoch,
            sync_lock: AsyncMutex::new(()),
        }))
    }

    /// The shaper the hand-off uses.
    #[must_use]
    pub fn shaper(&self) -> Arc<EventShaper> {
        Arc::clone(&self.shaper)
    }

    /// Whether the connection has a poll source (a host, a preset with a poll section and a
    /// credential slot). A flow with a poll trigger can be enabled only then.
    #[must_use]
    pub fn can_poll(&self, connection: &str) -> bool {
        self.pollable.contains_key(connection)
    }

    /// The number of pollers and schedule runners running.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        (
            self.running
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
            self.schedules
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
        )
    }

    /// What the enabled flows ask for.
    fn wants(flows: &[reyin_flow::StoredFlow]) -> (Vec<Want>, BTreeMap<String, u32>) {
        let mut wants: BTreeMap<Key, Want> = BTreeMap::new();
        let mut schedules = BTreeMap::new();
        for f in flows.iter().filter(|f| f.enabled) {
            let (connection, topic, role, secs) = match &f.def.trigger {
                TriggerSpec::Poll {
                    connection,
                    resource,
                    every_secs,
                    ..
                } => (connection, resource.clone(), Role::Poll, *every_secs),
                TriggerSpec::Webhook {
                    connection,
                    topic,
                    reconcile_secs: Some(secs),
                    ..
                } => (connection, topic.clone(), Role::Reconcile, *secs),
                TriggerSpec::Schedule { every_secs } => {
                    schedules.insert(f.def.id.as_str().to_owned(), *every_secs);
                    continue;
                }
                _ => continue,
            };
            let Some(name) = poll_name(&role, &topic) else {
                continue;
            };
            let key = (connection.as_str().to_owned(), name.as_str().to_owned());
            wants
                .entry(key)
                .and_modify(|w| w.secs = w.secs.min(secs))
                .or_insert(Want {
                    connection: connection.as_str().to_owned(),
                    topic,
                    role,
                    name,
                    secs,
                });
        }
        (wants.into_values().collect(), schedules)
    }

    /// Compares the pollers the enabled flows want with the running ones, and starts, restarts
    /// or stops. Run once a second; safe to call at any time.
    #[allow(clippy::too_many_lines)]
    pub async fn sync(&self) {
        let _one = self.sync_lock.lock().await;
        // A flow mutation holds the write lock: waiting here means never seeing the gap in
        // which a continuation put disables an enabled flow.
        let flows = {
            let _g = self.flow_lock.read().await;
            match self.flows.list().await {
                Ok(f) => f,
                Err(_) => return,
            }
        };
        let (wants, schedules) = Self::wants(&flows);

        let collisions = self.bind_from(&flows);

        let engine_paused = self.engine.is_paused();
        let quarantined: BTreeSet<String> = self.engine.quarantined().into_iter().collect();
        let mut start: Vec<Want> = Vec::new();
        let mut keep: BTreeSet<Key> = BTreeSet::new();
        let mut idle = Vec::new();
        for w in wants {
            let key = (w.connection.clone(), w.name.as_str().to_owned());
            let reason = if engine_paused {
                Some("engine_paused")
            } else if w.role == Role::Poll
                && collisions.contains(&(w.connection.clone(), w.topic.clone()))
            {
                Some("topic_collision")
            } else if quarantined.contains(&w.connection) {
                Some("quarantined")
            } else if w.role == Role::Poll && w.topic != RESOURCE {
                Some("resource_not_supported")
            } else if !self.can_poll(&w.connection) {
                Some("not_configured")
            } else if !self.secret_present(&w.connection).await {
                Some("secret_missing")
            } else {
                None
            };
            if let Some(reason) = reason {
                idle.push(Idle {
                    connection: w.connection,
                    topic: w.topic,
                    role: w.role,
                    reason,
                });
                continue;
            }
            let same = self
                .running
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&key)
                .is_some_and(|r| r.want.secs == w.secs && r.want.topic == w.topic);
            keep.insert(key);
            if !same {
                start.push(w);
            }
        }
        // Stop what is no longer wanted or allowed (dropping a runner aborts its task).
        {
            let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            let starting: BTreeSet<Key> = start
                .iter()
                .map(|w| (w.connection.clone(), w.name.as_str().to_owned()))
                .collect();
            running.retain(|k, _| keep.contains(k) && !starting.contains(k));
        }
        for w in start {
            if let Some(r) = self.spawn_poller(&w) {
                self.running
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert((w.connection.clone(), w.name.as_str().to_owned()), r);
            } else {
                idle.push(Idle {
                    connection: w.connection,
                    topic: w.topic,
                    role: w.role,
                    reason: "invalid",
                });
            }
        }
        *self.idle.lock().unwrap_or_else(PoisonError::into_inner) = idle;
        self.sync_schedules(&schedules);
    }

    /// Binds how the events of every connection are shaped (the topics of enabled poll flows
    /// are `poll` events, every other topic a `webhook` event) from the stored flows. The caller
    /// holds the flow lock for reading, as the hand-off loop does before each pass, so a row
    /// is never shaped with topics older than the flows it will meet (a restart with a pending
    /// polled row, a poll flow enabled a moment ago). A poll flow whose resource is also the
    /// topic of an enabled webhook flow of the same connection is not bound as `poll` (its
    /// webhook rows would stop matching): it is reported as `topic_collision` and does not poll.
    /// Returns those collisions.
    fn bind_from(&self, flows: &[reyin_flow::StoredFlow]) -> BTreeSet<Key> {
        let mut webhook_topics: BTreeSet<Key> = BTreeSet::new();
        for f in flows.iter().filter(|f| f.enabled) {
            if let TriggerSpec::Webhook {
                connection, topic, ..
            } = &f.def.trigger
            {
                webhook_topics.insert((connection.as_str().to_owned(), topic.clone()));
            }
        }
        let mut collisions = BTreeSet::new();
        let mut poll_topics: BTreeMap<String, Vec<Topic>> = BTreeMap::new();
        for f in flows.iter().filter(|f| f.enabled) {
            if let TriggerSpec::Poll {
                connection,
                resource,
                ..
            } = &f.def.trigger
                && let Ok(t) = Topic::parse(resource)
            {
                let key = (connection.as_str().to_owned(), resource.clone());
                if webhook_topics.contains(&key) {
                    collisions.insert(key);
                } else {
                    poll_topics.entry(key.0).or_default().push(t);
                }
            }
        }
        for id in &self.all_connections {
            let topics = poll_topics.remove(id.as_str()).unwrap_or_default();
            let _ = self.shaper.bind(id, None, topics);
        }
        collisions
    }

    /// Binds the event shapes from the stored flows. Call it with the flow lock held for
    /// reading (the hand-off loop does); it takes no lock itself.
    pub async fn bind_topics(&self) {
        if let Ok(flows) = self.flows.list().await {
            self.bind_from(&flows);
        }
    }

    /// Whether the connection's credential is its own `poll_secret` (`separate`) or its webhook
    /// secret (`shared`); `None` when the connection does not poll.
    #[must_use]
    pub fn credential(&self, connection: &str) -> Option<&'static str> {
        self.pollable
            .get(connection)
            .map(|p| if p.separate { "separate" } else { "shared" })
    }

    fn sync_schedules(&self, wanted: &BTreeMap<String, u32>) {
        let mut sched = self
            .schedules
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        sched.retain(|id, s| wanted.get(id) == Some(&s.every));
        for (id, every) in wanted {
            if sched.contains_key(id) {
                continue;
            }
            let Some(flow) = FlowId::parse(id) else {
                continue;
            };
            let Ok(source) =
                ScheduleSource::new(Arc::clone(&self.schedule_clock), flow, *every, None)
            else {
                continue;
            };
            let sink = LockedSink {
                engine: Arc::clone(&self.engine),
                lock: Arc::clone(&self.flow_lock),
            };
            let (cancel, token) = CancelSource::new();
            let task = tokio::spawn(async move { source.run(&sink, &token).await });
            sched.insert(
                id.clone(),
                Sched {
                    every: *every,
                    cancel,
                    task,
                },
            );
        }
    }

    fn spawn_poller(&self, w: &Want) -> Option<Runner> {
        let p = self.pollable.get(&w.connection)?;
        let client = Arc::clone(self.client.as_ref()?);
        let topic = Topic::parse(&w.topic).ok()?;
        let cfg = match w.role {
            Role::Poll => PollConfig::poll(p.id.clone(), w.name.clone(), topic, w.secs),
            Role::Reconcile => PollConfig::reconcile(p.id.clone(), w.name.clone(), topic, w.secs),
        }
        .ok()?
        .with_store_limits(Duration::from_secs(7 * 24 * 3600), self.max_pending);
        let poller = Poller::new(
            cfg,
            Arc::clone(&p.source) as Arc<dyn reyin_hooks::poll::PollSource>,
            Arc::clone(&self.deliveries) as Arc<dyn DeliveryStore>,
            Arc::clone(&self.cursors) as Arc<dyn reyin_hooks::poll::CursorStore>,
            client,
            Arc::clone(&self.clock),
            self.gate.clone(),
        );
        let control = poller.control();
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(async move { poller.run(stopped(rx)).await });
        tracing::info!(role = w.role.text(), every_secs = w.secs, "poller started");
        Some(Runner {
            control,
            want: w.clone(),
            stop,
            task,
            last_id: Mutex::new(None),
        })
    }

    async fn secret_present(&self, connection: &str) -> bool {
        let Some(p) = self.pollable.get(connection) else {
            return false;
        };
        p.secrets.exists(&p.secret).await.unwrap_or(false)
    }

    /// Runs the poller of `(connection, topic)` as soon as its backoff and the fetch limit
    /// allow. A request while one is waiting joins it (same `poll_id`); a new request inside
    /// the minimum interval of the connection is refused.
    ///
    /// # Errors
    /// [`PollNowError`].
    pub fn poll_now(&self, connection: &str, topic: &str) -> Result<String, PollNowError> {
        // The engine's own state first: between the kill switch and the next sync a runner may
        // still exist, and a platform call after the switch is what the switch forbids.
        if self.engine.is_paused() || self.engine.quarantined().iter().any(|c| c == connection) {
            let idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
            let running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            let known = idle
                .iter()
                .any(|i| i.connection == connection && i.topic == topic)
                || running
                    .values()
                    .any(|r| r.want.connection == connection && r.want.topic == topic);
            return Err(if known {
                PollNowError::Unavailable
            } else {
                PollNowError::NotFound
            });
        }
        let running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        // A poll flow and a webhook flow with `reconcile_secs` can share a topic: both
        // runners are asked (one request, one id).
        let matching: Vec<&Runner> = running
            .values()
            .filter(|r| r.want.connection == connection && r.want.topic == topic)
            .collect();
        if matching.is_empty() {
            drop(running);
            let idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
            return if idle
                .iter()
                .any(|i| i.connection == connection && i.topic == topic)
            {
                Err(PollNowError::Unavailable)
            } else {
                Err(PollNowError::NotFound)
            };
        }
        let live: Vec<&Runner> = matching
            .into_iter()
            .filter(|r| r.control.health().state != PollState::Paused)
            .collect();
        if live.is_empty() {
            return Err(PollNowError::Unavailable);
        }
        let mut last = self.last_now.lock().unwrap_or_else(PoisonError::into_inner);
        for r in &live {
            if r.control.now_pending()
                && let Some(id) = r
                    .last_id
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            {
                return Ok(id);
            }
        }
        let now = Instant::now();
        if let Some(t) = last.get(connection)
            && let Some(wait) = self.min_interval.checked_sub(now.duration_since(*t))
        {
            return Err(PollNowError::RateLimited {
                retry_after_ms: u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
            });
        }
        last.insert(connection.to_owned(), now);
        let id = format!(
            "poll_{:x}{:04x}",
            self.epoch,
            self.seq.fetch_add(1, Ordering::SeqCst) & 0xffff
        );
        for r in live {
            *r.last_id.lock().unwrap_or_else(PoisonError::into_inner) = Some(id.clone());
            r.control.request_now();
        }
        Ok(id)
    }

    /// Resumes the pollers of a connection whose credential was rejected (after
    /// `hooks.check_secret`: the owner replaced the secret).
    pub fn resume_connection(&self, connection: &str) {
        for r in self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|r| r.want.connection == connection)
        {
            r.control.resume();
        }
    }

    /// The health of the pollers of the connection, for `hooks.status`: counts, states and
    /// error classes only. No cursor, host, address, secret or error text.
    #[must_use]
    pub fn status(&self, connection: &str) -> Vec<Value> {
        let snake = |s: &str| {
            let mut out = String::new();
            for (i, c) in s.chars().enumerate() {
                if c.is_ascii_uppercase() {
                    if i > 0 {
                        out.push('_');
                    }
                    out.push(c.to_ascii_lowercase());
                } else {
                    out.push(c);
                }
            }
            out
        };
        let mut out = Vec::new();
        for r in self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|r| r.want.connection == connection)
        {
            let h = r.control.health();
            out.push(json!({
                "topic": r.want.topic,
                "role": r.want.role.text(),
                "every_secs": r.want.secs,
                "state": snake(&format!("{:?}", h.state)),
                "consecutive_failures": h.consecutive_failures,
                "last_error": h.last_error.map(|k| snake(&format!("{k:?}"))),
                "last_success_at": h.last_success.map(|t| t.as_millis() / 1000),
                "truncated_runs": h.truncated_runs,
                "throttled_runs": h.throttled_runs,
            }));
        }
        for i in self
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|i| i.connection == connection)
        {
            out.push(json!({
                "topic": i.topic,
                "role": i.role.text(),
                "state": "not_running",
                "reason": i.reason,
            }));
        }
        out
    }

    /// Stops everything (the module shuts down).
    pub fn stop_all(&self) {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.schedules
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// The stores and the engine the module works with.
pub struct Stores {
    /// Cursors.
    pub cursors: Arc<SqliteCursorStore>,
    /// Deliveries (poll items are accepted here).
    pub deliveries: Arc<SqliteDeliveryStore>,
    /// Flows.
    pub flows: Arc<SqliteFlowStore>,
    /// The engine.
    pub engine: Arc<FlowEngine>,
    /// The flow lock.
    pub flow_lock: Arc<RwLock<()>>,
}
