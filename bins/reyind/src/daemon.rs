//! Daemon modes: print server, hub, control socket and shutdown.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reyin::Manager;
use reyin::ipp::{AdminAuth, DnsSdMode, IppConfig, IppServer, TlsMode};
use reyin::sync::audit::AuditLog;
use reyin::sync::hub::{Hub, HubConfig};
use reyin::sync::ids::WorkspaceId;
use reyin::sync::store::Store;
use reyin::sync::transport::{bind_hub, serve_hub};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::channel::{Listener, ListenerAddress};
use crate::config::{
    Config, ControlMode, PdfEngine, ServiceEnv, ServicePlan, control_socket, control_token,
    reject_removed_hub_options, service_plan,
};
use crate::gate::{Surface, check_listeners};
use crate::hub_admin::AdminServer;
use crate::rpc::{ControlServer, ControlState};

/// Errors surfaced by a daemon mode.
#[derive(Debug)]
pub enum DaemonError {
    /// Configuration was incomplete or invalid.
    Config(String),
    /// A service failed to start.
    Service(String),
}

impl std::fmt::Display for DaemonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DaemonError::Config(m) => write!(f, "config: {m}"),
            DaemonError::Service(m) => write!(f, "service: {m}"),
        }
    }
}

impl std::error::Error for DaemonError {}

impl From<std::io::Error> for DaemonError {
    fn from(value: std::io::Error) -> Self {
        DaemonError::Service(value.to_string())
    }
}

/// A started daemon: services plus the paths and tasks needed to stop it.
pub struct Daemon {
    manager: Option<Manager>,
    batches: Option<Arc<crate::batch_service::BatchService>>,
    automation: Option<Arc<crate::automation::Automation>>,
    state: Option<Arc<ControlState>>,
    control: Option<JoinHandle<()>>,
    hub: Option<JoinHandle<()>>,
    admin: Option<JoinHandle<()>>,
    hub_handle: Option<Arc<Hub>>,
    admin_socket: Option<PathBuf>,
    socket: PathBuf,
    token_path: PathBuf,
    owns_control: bool,
    owns_token: bool,
    hub_addrs: Vec<SocketAddr>,
    ipp_addrs: Vec<SocketAddr>,
    _lock: std::fs::File,
}

impl Daemon {
    /// The IPP listen addresses (empty when IPP did not start).
    pub fn ipp_addrs(&self) -> &[SocketAddr] {
        &self.ipp_addrs
    }

    /// The hub listen addresses.
    pub fn hub_addrs(&self) -> &[SocketAddr] {
        &self.hub_addrs
    }

    /// The control socket path.
    pub fn socket(&self) -> &std::path::Path {
        &self.socket
    }

    /// Every listening socket of this daemon with its channel-registry row (CA-28).
    /// The set equals the registry: there is no other listener to configure.
    pub fn listening_set(&self) -> Vec<Listener> {
        let mut set = Vec::new();
        if self.owns_control {
            set.push(Listener {
                registry_id: "control-socket",
                address: ListenerAddress::Unix(self.socket.clone()),
            });
        }
        if let Some(path) = &self.admin_socket {
            set.push(Listener {
                registry_id: "hub-admin-socket",
                address: ListenerAddress::Unix(path.clone()),
            });
        }
        for addr in &self.ipp_addrs {
            set.push(Listener {
                registry_id: "ipp-listener",
                address: ListenerAddress::Tcp(*addr),
            });
        }
        for addr in &self.hub_addrs {
            set.push(Listener {
                registry_id: "sync-hub-listener",
                address: ListenerAddress::Tcp(*addr),
            });
        }
        if let Some(addr) = self.automation.as_ref().and_then(|a| a.hooks_addr()) {
            set.push(Listener {
                registry_id: "webhook-listener",
                address: ListenerAddress::Tcp(addr),
            });
        }
        set
    }

    /// The token file path.
    pub fn token_path(&self) -> &std::path::Path {
        &self.token_path
    }

    /// The automation module, when it runs.
    pub fn automation(&self) -> Option<&Arc<crate::automation::Automation>> {
        self.automation.as_ref()
    }

    /// Stop the control socket, IPP server, hub and manager cleanly.
    pub async fn shutdown(mut self) {
        if let Some(task) = self.control.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some(task) = self.admin.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some(path) = self.admin_socket.take() {
            let _ = tokio::fs::remove_file(path).await;
        }
        if let Some(task) = self.hub.take() {
            task.abort();
            let _ = task.await;
        }
        self.hub_handle = None;
        if let Some(state) = self.state.take() {
            let mut guard = state.ipp.lock().await;
            if let Some(server) = guard.take() {
                let _ = server.stop().await;
            }
        }
        // The flow engine and the listener stop first: no run may start a batch while the
        // batches pause.
        if let Some(automation) = self.automation.take() {
            automation.shutdown().await;
        }
        // Batches pause before the engine stops (DMN-5).
        if let Some(batches) = self.batches.take() {
            batches.shutdown().await;
        }
        self.state = None;
        if let Some(manager) = self.manager.take() {
            let _ = manager.shutdown().await;
        }
        if self.owns_control {
            let _ = tokio::fs::remove_file(&self.socket).await;
            if self.owns_token {
                let _ = tokio::fs::remove_file(&self.token_path).await;
            }
        }
    }
}

/// Whether the IPP section configures TLS (a mode other than `disabled`).
pub fn ipp_tls_configured(config: &Config) -> bool {
    config.ipp.tls.mode != "disabled"
}

/// The listener gate for every address of a configuration, before any socket is
/// bound or any file is created (DMN-8, CH-11). The hub address is checked
/// whenever one is set, enabled or not: a configured non-loopback address is a
/// configuration error, not something to discover when the hub is switched on.
pub fn validate_listeners(config: &Config) -> Result<(), DaemonError> {
    check_listeners(Surface::Ipp, &config.ipp.bind, ipp_tls_configured(config))
        .map_err(DaemonError::Config)?;
    if let Some(bind) = config.hub.bind {
        check_listeners(Surface::Hub, &[bind], false).map_err(DaemonError::Config)?;
    }
    Ok(())
}

/// Start the daemon in print-server mode (and optionally the hub).
pub async fn start(config: &Config, sim: bool, hub_enabled: bool) -> Result<Daemon, DaemonError> {
    start_with_worker(config, sim, hub_enabled, None).await
}

/// [`start`] with the PDF worker executable given. The worker is this executable
/// (`reyind --pdf-worker`); a test binary cannot play that part, so it names the
/// `reyind` binary here. `None` is the normal case.
///
/// # Errors
/// A [`DaemonError`], as for [`start`].
#[doc(hidden)]
pub async fn start_with_worker(
    config: &Config,
    sim: bool,
    hub_enabled: bool,
    worker_exe: Option<PathBuf>,
) -> Result<Daemon, DaemonError> {
    let env = (config.control.mode == ControlMode::Service).then(ServiceEnv::system);
    start_inner(config, sim, hub_enabled, env, worker_exe).await
}

/// [`start`] with the service-mode environment given (tests inject another euid, group
/// database and directory-chain floor; `None` is the default mode).
///
/// # Errors
/// A [`DaemonError`]; service-mode refusals are [`DaemonError::Config`] with the check name.
#[doc(hidden)]
pub async fn start_with(
    config: &Config,
    sim: bool,
    hub_enabled: bool,
    service_env: Option<ServiceEnv>,
) -> Result<Daemon, DaemonError> {
    start_inner(config, sim, hub_enabled, service_env, None).await
}

async fn start_inner(
    config: &Config,
    sim: bool,
    hub_enabled: bool,
    service_env: Option<ServiceEnv>,
    worker_exe: Option<PathBuf>,
) -> Result<Daemon, DaemonError> {
    // Removed hub options (`config::reject_removed_hub_options`) are refused before
    // anything is created, also for a configuration built without `load_with_env`.
    reject_removed_hub_options(config).map_err(|e| DaemonError::Config(e.to_string()))?;
    validate_listeners(config)?;
    // Service mode (CA-30): every name, owner and mode is checked before anything is
    // created; the data directory is made by the installer, never by the daemon.
    let service: Option<ServicePlan> = match (config.control.mode, service_env) {
        (ControlMode::Service, Some(env)) => {
            Some(service_plan(config, &env).map_err(|e| DaemonError::Config(e.to_string()))?)
        }
        (ControlMode::Service, None) => {
            return Err(DaemonError::Config(
                "service mode refused (environment): the service environment is missing".into(),
            ));
        }
        (ControlMode::User, _) => None,
    };
    if let Some(warning) = startup_ipp_service_warning(config) {
        tracing::warn!("{warning}");
    }
    if service.is_none() {
        create_private_dir(&config.data_dir).await?;
    }
    let lock = acquire_instance_lock(&config.data_dir)?;

    let manager = build_manager(config, sim, worker_exe).await?;
    // A provider that fails (for example Bluetooth on a host without an adapter or BlueZ)
    // is logged and skipped: the daemon runs with the providers that work. A journal error
    // still stops the start.
    match manager
        .discover_tolerant(Duration::from_millis(if sim { 50 } else { 500 }))
        .await
    {
        Ok((_, failures)) => {
            if !failures.is_empty() && failures.len() == manager.provider_count() {
                tracing::error!(
                    providers = ?failures.iter().map(|f| f.kind).collect::<Vec<_>>(),
                    "every discovery provider failed at start; no printer can be found until one works"
                );
            }
            for failure in &failures {
                tracing::warn!(
                    provider = ?failure.kind,
                    error = %failure.error,
                    "discovery provider failed at start; continuing without it"
                );
            }
        }
        Err(e) => {
            let _ = manager.shutdown().await;
            return Err(DaemonError::Service(format!("discovery: {e}")));
        }
    }
    let printers = manager.printers().await;

    let mut ipp_addrs = Vec::new();
    let mut ipp = None;
    if config.ipp.enabled && !printers.is_empty() {
        let ipp_config = match ipp_config(config) {
            Ok(config) => config,
            Err(e) => {
                let _ = manager.shutdown().await;
                return Err(e);
            }
        };
        let server = match reyin::ipp::serve(manager.clone(), ipp_config).await {
            Ok(server) => server,
            Err(e) => {
                let _ = manager.shutdown().await;
                return Err(DaemonError::Service(format!("ipp: {e}")));
            }
        };
        if config.ipp.share_new_printers {
            for queue in server.queues() {
                let _ = server.set_shared(&queue.id, true).await;
            }
        }
        ipp_addrs = server.addrs();
        ipp = Some(server);
        tracing::info!(?ipp_addrs, queues = printers.len(), "IPP server started");
    } else if config.ipp.enabled {
        tracing::warn!("IPP enabled but no printers were discovered; not serving IPP");
    }

    let mut hub_task = None;
    let mut hub_handle = None;
    let mut hub_addrs = Vec::new();
    if hub_enabled || config.hub.enabled {
        match start_hub(config).await {
            Ok((task, addrs, hub)) => {
                hub_task = Some(task);
                hub_addrs = addrs;
                hub_handle = Some(hub);
            }
            Err(e) => {
                stop_ipp(ipp).await;
                let _ = manager.shutdown().await;
                return Err(e);
            }
        }
    }

    let token = if config.control.require_token {
        match make_token() {
            Ok(token) => Some(token),
            Err(e) => {
                abort_task(hub_task).await;
                stop_ipp(ipp).await;
                let _ = manager.shutdown().await;
                return Err(DaemonError::Service(format!("entropy: {e}")));
            }
        }
    } else {
        None
    };
    if token.is_none() {
        tracing::warn!(
            "control token is turned off in the configuration file; any process of the daemon user can use the control socket"
        );
    }
    // The file this start owns: the token file, the service token, or (macOS keychain
    // store) the marker that points a host at the keychain item.
    let token_path = match &service {
        Some(_) => control_token(config),
        None => crate::token_store::owned_path(config),
    };
    let socket = control_socket(config);
    if let Some(token) = &token {
        let written = match &service {
            Some(plan) => {
                let (path, token, channel) =
                    (token_path.clone(), token.clone(), plan.channel.clone());
                tokio::task::spawn_blocking(move || {
                    crate::channel::write_service_token(&path, &token, &channel)
                })
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))
                .and_then(|result| result)
            }
            None => crate::token_store::write(config, token).await,
        };
        if let Err(e) = written {
            abort_task(hub_task).await;
            stop_ipp(ipp).await;
            let _ = manager.shutdown().await;
            return Err(DaemonError::Service(format!("write token: {e}")));
        }
    }

    let (api_dispatcher, batches, automation) = match build_dispatcher(config, &manager).await {
        Ok(built) => built,
        Err(message) => {
            abort_task(hub_task).await;
            stop_ipp(ipp).await;
            let _ = manager.shutdown().await;
            return Err(DaemonError::Service(message));
        }
    };
    let state = Arc::new(ControlState {
        manager: manager.clone(),
        ipp: Mutex::new(ipp),
        hub_addrs: hub_addrs.clone(),
        mode: if hub_addrs.is_empty() {
            "print-server"
        } else {
            "print-server+hub"
        },
        data_dir: config.data_dir.clone(),
        version: env!("CARGO_PKG_VERSION"),
        api: api_dispatcher,
        batches: batches.clone(),
        automation: automation.clone(),
    });
    let token_owned = token.is_some();
    let server = ControlServer {
        socket: socket.clone(),
        token,
        state: Arc::clone(&state),
        service: service.as_ref().map(|plan| plan.channel.clone()),
    };
    let listener = match server.bind().await {
        Ok(listener) => listener,
        Err(e) => {
            let mut guard = state.ipp.lock().await;
            if let Some(server) = guard.take() {
                let _ = server.stop().await;
            }
            abort_task(hub_task).await;
            if token_owned {
                let _ = tokio::fs::remove_file(&token_path).await;
            }
            if let Some(a) = &automation {
                a.shutdown().await;
            }
            if let Some(b) = &batches {
                b.shutdown().await;
            }
            let _ = manager.shutdown().await;
            return Err(DaemonError::Service(e.to_string()));
        }
    };
    let control = tokio::spawn(async move {
        if let Err(e) = server.serve_on(listener).await {
            tracing::error!(error = %e, "control socket failed");
        }
    });

    let (admin, admin_socket) = match start_admin(config, &hub_handle).await {
        Ok(value) => value,
        Err(e) => {
            control.abort();
            let _ = control.await;
            abort_task(hub_task).await;
            let mut guard = state.ipp.lock().await;
            if let Some(server) = guard.take() {
                let _ = server.stop().await;
            }
            if let Some(a) = &automation {
                a.shutdown().await;
            }
            if let Some(b) = &batches {
                b.shutdown().await;
            }
            let _ = manager.shutdown().await;
            if token_owned {
                let _ = tokio::fs::remove_file(&token_path).await;
            }
            let _ = tokio::fs::remove_file(&socket).await;
            return Err(e);
        }
    };
    Ok(Daemon {
        manager: Some(manager),
        batches,
        automation,
        state: Some(state),
        control: Some(control),
        hub: hub_task,
        admin,
        admin_socket,
        hub_handle,
        socket,
        token_path,
        owns_control: true,
        owns_token: token_owned,
        hub_addrs,
        ipp_addrs,
        _lock: lock,
    })
}

/// Run a hub-only daemon (no print engine or control socket).
pub async fn start_hub_only(config: &Config) -> Result<Daemon, DaemonError> {
    // Removed hub options (`config::reject_removed_hub_options`) are refused before
    // anything is created, also for a configuration built without `load_with_env`.
    reject_removed_hub_options(config).map_err(|e| DaemonError::Config(e.to_string()))?;
    validate_listeners(config)?;
    create_private_dir(&config.data_dir).await?;
    let lock = acquire_instance_lock(&config.data_dir)?;
    let (task, addrs, hub_handle) = start_hub(config).await?;
    let (admin, admin_socket) = match start_admin(config, &Some(Arc::clone(&hub_handle))).await {
        Ok(value) => value,
        Err(e) => {
            abort_task(Some(task)).await;
            return Err(e);
        }
    };
    Ok(Daemon {
        manager: None,
        batches: None,
        automation: None,
        state: None,
        control: None,
        hub: Some(task),
        admin,
        admin_socket,
        hub_handle: Some(hub_handle),
        socket: control_socket(config),
        token_path: control_token(config),
        owns_control: false,
        owns_token: false,
        hub_addrs: addrs,
        ipp_addrs: Vec::new(),
        _lock: lock,
    })
}

async fn stop_ipp(ipp: Option<IppServer>) {
    if let Some(server) = ipp {
        let _ = server.stop().await;
    }
}

async fn abort_task(task: Option<JoinHandle<()>>) {
    if let Some(task) = task {
        task.abort();
        let _ = task.await;
    }
}

async fn build_manager(
    config: &Config,
    sim: bool,
    worker_exe: Option<PathBuf>,
) -> Result<Manager, DaemonError> {
    let exe = match worker_exe {
        Some(exe) => exe,
        None => std::env::current_exe()
            .map_err(|e| DaemonError::Service(format!("current exe: {e}")))?,
    };
    // A maintainer decision of 2026-11-07: hayro is the default engine and PDFium
    // is an opt-in fallback for documents hayro cannot render. PDFium is compiled
    // in only by the developer feature `pdfium` (AR-1: no real sandbox); a shipped
    // build contains hayro only and refuses `pdf.engine = pdfium`.
    // Neither engine renders inside the daemon: a hostile PDF can ask hayro for
    // gigabytes, so each document is rendered in a child process that has
    // memory, CPU and time limits (reyin-pdf `worker`).
    // That worker is not a sandbox, so PDF input is off unless `[pdf] input = true`; with no backend the
    // manager refuses PDF jobs and IPP stops advertising `application/pdf`.
    let hayro_exe = exe.clone();
    let hayro_spawn = move || {
        let mut command = std::process::Command::new(&hayro_exe);
        command.args(["--pdf-worker", "--pdf-engine", "hayro"]);
        command
    };
    let backend: Arc<dyn reyin_pdf::PdfBackend> = match config.pdf.engine {
        #[cfg(feature = "pdfium")]
        PdfEngine::Pdfium => Arc::new(reyin_pdf::hybrid::HybridBackend::isolated(
            hayro_spawn,
            move || {
                let mut command = std::process::Command::new(&exe);
                command.args(["--pdf-worker", "--pdf-engine", "pdfium"]);
                command
            },
        )),
        // Without the developer feature `pdfium` the config load already refused it
        // (`PdfEngine::ensure_available`); this arm keeps the match total and closed.
        #[cfg(not(feature = "pdfium"))]
        PdfEngine::Pdfium => {
            return Err(DaemonError::Service("PDFium is not in this build".into()));
        }
        PdfEngine::Hayro => Arc::new(reyin_pdf::worker::WorkerBackend::new(hayro_spawn)),
    };
    let builder = if sim {
        let provider = reyin::sim::SimProvider::new();
        provider.add(reyin::sim::SimDevice::new(
            reyin::sim::Emulator::Zpl,
            "zebra-zd421-203",
            "reyind-sim",
        ));
        Manager::builder()
            .driver(Arc::new(reyin_driver_zpl::ZplDriver))
            .transport(Arc::new(provider))
    } else {
        reyin::manager_with(bluetooth_usable().await)
    };
    let builder = if config.pdf.input {
        builder.pdf_backend(backend)
    } else {
        builder
    };
    builder
        .data_dir(&config.data_dir)
        .build()
        .await
        .map_err(|e| DaemonError::Service(format!("manager: {e}")))
}

/// Whether the Bluetooth transports can be used.
///
/// Always true off macOS. On macOS the first Bluetooth use can end the whole process when the
/// program that started the daemon (a terminal, an agent, `launchd`) has no Bluetooth
/// permission, so it is checked in a child first; when it fails the daemon runs without
/// Bluetooth and says why in its log.
#[cfg(target_os = "macos")]
async fn bluetooth_usable() -> bool {
    match reyin::bluetooth_check::unavailable_reason().await {
        None => true,
        Some(reason) => {
            tracing::warn!(%reason, "Bluetooth skipped; continuing with the other transports");
            false
        }
    }
}

#[cfg(not(target_os = "macos"))]
#[allow(clippy::unused_async)]
async fn bluetooth_usable() -> bool {
    true
}

fn ipp_config(config: &Config) -> Result<IppConfig, DaemonError> {
    let tls = match config.ipp.tls.mode.as_str() {
        "disabled" => TlsMode::Disabled,
        "self-signed" => TlsMode::SelfSigned {
            dir: config.data_dir.join("tls"),
        },
        "provided" => TlsMode::Provided {
            cert: config
                .ipp
                .tls
                .cert
                .clone()
                .ok_or_else(|| DaemonError::Config("provided TLS cert missing".into()))?,
            key: config
                .ipp
                .tls
                .key
                .clone()
                .ok_or_else(|| DaemonError::Config("provided TLS key missing".into()))?,
        },
        other => return Err(DaemonError::Config(format!("unknown TLS mode: {other}"))),
    };
    // The daemon's local admin surface is the control socket; IPP admin stays
    // loopback-only. Non-loopback binds are rejected here rather than silently
    // weakening admin auth (the listener gate, DMN-8: both rules apply).
    check_listeners(Surface::Ipp, &config.ipp.bind, ipp_tls_configured(config))
        .map_err(DaemonError::Config)?;
    Ok(IppConfig {
        bind: config.ipp.bind.clone(),
        tls,
        dns_sd: DnsSdMode::Off,
        admin_auth: AdminAuth::LocalOnly,
        web_ui: true,
        ..IppConfig::default()
    })
}

async fn start_hub(
    config: &Config,
) -> Result<(JoinHandle<()>, Vec<SocketAddr>, Arc<Hub>), DaemonError> {
    let bind = config
        .hub
        .bind
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 8640)));
    let db_path = config
        .hub
        .database
        .clone()
        .unwrap_or_else(|| config.data_dir.join("hub.sqlite"));
    check_listeners(Surface::Hub, &[bind], false).map_err(DaemonError::Config)?;
    let root = config
        .hub
        .root_key
        .as_deref()
        .ok_or_else(|| DaemonError::Config("hub.root_key is required for hub mode".into()))?;
    let root_key = parse_hex_32(root)?;
    let workspace = workspace_id(config).await?;
    let hub_config = HubConfig {
        workspace_id: workspace,
        root_ed25519: root_key,
        counter_block_max: 1024,
        lease_seconds: 300,
    };
    let store =
        Store::open_hub(&db_path).map_err(|e| DaemonError::Service(format!("hub store: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| DaemonError::Service(format!("hub db permissions: {e}")))?;
    }
    let mut hub =
        Hub::open(store, hub_config).map_err(|e| DaemonError::Service(format!("hub open: {e}")))?;
    let audit_path = config.data_dir.join("hub-audit.log");
    let audit = AuditLog::open(&audit_path)
        .map_err(|e| DaemonError::Service(format!("hub audit log: {e}")))?;
    hub = hub.with_audit_log(Arc::new(audit));
    let listener = bind_hub(&bind.to_string())
        .await
        .map_err(|e| DaemonError::Service(format!("hub bind: {e}")))?;
    let addr = listener
        .local_addr()
        .map_err(|e| DaemonError::Service(format!("hub addr: {e}")))?;
    let hub = Arc::new(hub);
    let serve_hub_arc = Arc::clone(&hub);
    let task = tokio::spawn(async move {
        if let Err(e) = serve_hub(listener, serve_hub_arc).await {
            tracing::error!(error = %e, "hub server failed");
        }
    });
    tracing::info!(%addr, "sync hub started");
    Ok((task, vec![addr], hub))
}

async fn start_admin(
    config: &Config,
    hub: &Option<Arc<Hub>>,
) -> Result<(Option<JoinHandle<()>>, Option<PathBuf>), DaemonError> {
    let (Some(path), Some(hub)) = (&config.hub.admin_socket, hub) else {
        return Ok((None, None));
    };
    // A same-UID admin peer must authenticate with a token, not just the UID
    // check (HUB-1). Generate/write one per start, next to the control token.
    let token = make_token().map_err(|e| DaemonError::Service(format!("admin token: {e}")))?;
    let admin_token_path = config.data_dir.join("hub-admin.token");
    write_token(&admin_token_path, &token)
        .await
        .map_err(|e| DaemonError::Service(format!("write admin token: {e}")))?;
    let server = AdminServer {
        socket: path.clone(),
        hub: Arc::clone(hub),
        data_dir: config.data_dir.clone(),
        token: Some(token),
    };
    // The bind path validates (and creates) the private parent; a configuration
    // error here is a startup error, never a fallback to a shared directory.
    let listener = server
        .bind()
        .await
        .map_err(|e| DaemonError::Config(format!("hub admin socket {}: {e}", path.display())))?;
    let task = tokio::spawn(async move {
        if let Err(e) = server.serve_on(listener).await {
            tracing::error!(error = %e, "hub admin socket failed");
        }
    });
    Ok((Some(task), Some(path.clone())))
}

async fn workspace_id(config: &Config) -> Result<WorkspaceId, DaemonError> {
    if let Some(text) = &config.hub.workspace_id {
        return text
            .parse()
            .map_err(|_| DaemonError::Config("hub.workspace_id must be a ULID".into()));
    }
    let path = config.data_dir.join("hub.workspace-id");
    match tokio::fs::read_to_string(&path).await {
        Ok(text) => text
            .trim()
            .parse()
            .map_err(|_| DaemonError::Service("hub.workspace-id is corrupt".into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let workspace = WorkspaceId::random();
            write_private(&path, workspace.to_string().as_bytes())
                .await
                .map_err(|e| DaemonError::Service(format!("write workspace id: {e}")))?;
            Ok(workspace)
        }
        Err(e) => Err(DaemonError::Service(format!("read workspace id: {e}"))),
    }
}

fn acquire_instance_lock(dir: &Path) -> Result<std::fs::File, DaemonError> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join("reyind.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|e| DaemonError::Service(format!("open lock: {e}")))?;
    file.try_lock().map_err(|_| {
        DaemonError::Config(format!("another reyind instance holds {}", path.display()))
    })?;
    Ok(file)
}

fn parse_hex_32(text: &str) -> Result<[u8; 32], DaemonError> {
    let bytes = text.trim();
    if bytes.len() != 64 {
        return Err(DaemonError::Config(
            "hub.root_key must be 64 hex characters".into(),
        ));
    }
    let mut key = [0u8; 32];
    for (i, chunk) in bytes.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let part = std::str::from_utf8(chunk)
            .map_err(|_| DaemonError::Config("hub.root_key is not hex".into()))?;
        key[i] = u8::from_str_radix(part, 16)
            .map_err(|_| DaemonError::Config("hub.root_key is not hex".into()))?;
    }
    Ok(key)
}

fn make_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

async fn write_token(path: &Path, token: &str) -> std::io::Result<()> {
    write_private(path, token.as_bytes()).await
}

/// Write `bytes` to a new owner-only file at `path` (its directory made private first).
pub(crate) async fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent).await?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let path = path.to_path_buf();
        let bytes = bytes.to_vec();
        tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_file(&path);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            use std::io::Write;
            file.write_all(&bytes)?;
            file.sync_all()
        })
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?
    }
    #[cfg(not(unix))]
    {
        tokio::fs::write(path, bytes).await
    }
}

async fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(&path)?;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
        })
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?
    }
    #[cfg(not(unix))]
    {
        tokio::fs::create_dir_all(path).await
    }
}

/// The short security summary, printed and logged at every
/// start when the PDFium fallback is enabled.
pub const PDFIUM_WARNING: &str = "PDF renderer: PDFium fallback enabled. Documents \
hayro cannot render go to the C++ PDFium engine in a short-lived worker process \
that runs as the daemon user; a memory-safety bug there can read the daemon data \
directory and control token. This is crash isolation, not a privilege boundary \
(known issue AR-1, see KNOWN-ISSUES.md). Prefer hayro unless you need the coverage.";

/// The summary printed and logged at every start when PDF input is on with
/// hayro (SE-AR1): the residual stays open for a person who turns PDF on.
pub const PDF_INPUT_WARNING: &str = "PDF input is on. PDF files are rendered by hayro in \
a short-lived worker process that runs as the daemon user, with no sandbox; hayro's image \
and colour dependencies use `unsafe` code, so a hostile PDF that finds a memory-safety bug \
there can read the daemon data directory and control token (known issue AR-1, see \
KNOWN-ISSUES.md). Turn it off with `[pdf] input = false` unless you need PDF input.";

/// The summary a start must print and log: one when PDF input is on (PDFium's is
/// stronger), none while PDF input is off (the default).
pub fn startup_pdf_warning(pdf: &crate::config::PdfSection) -> Option<&'static str> {
    match (pdf.input, pdf.engine) {
        (false, _) => None,
        (true, PdfEngine::Hayro) => Some(PDF_INPUT_WARNING),
        (true, PdfEngine::Pdfium) => Some(PDFIUM_WARNING),
    }
}

/// The exposure warning, logged once at start when IPP is on in the Linux service mode
/// (SE-1 M1, T142-S3). The shipped service template turns IPP off.
pub const IPP_SERVICE_MODE_WARNING: &str = "IPP is enabled in service mode. The IPP \
listener has no credential and is outside the control group and allowed_users checks: \
any process of any local account can print on every printer, cancel and hold jobs, read \
job names and send documents to the decoders that run as the service account. Set \
[ipp] enabled = false unless every local account on this host is trusted.";

/// The warning a start must log, when IPP is on in the service mode.
pub fn startup_ipp_service_warning(config: &Config) -> Option<&'static str> {
    (config.control.mode == ControlMode::Service && config.ipp.enabled)
        .then_some(IPP_SERVICE_MODE_WARNING)
}

/// The batch layer's settings from `[batch]`. `auto_resume` is exactly the configured value
/// (false by default), so a restart never resumes printing without a person.
#[must_use]
pub fn batch_config(section: &crate::config::BatchSection) -> reyin_batch::BatchConfig {
    let mut c = reyin_batch::BatchConfig::default();
    c.auto_resume = section.auto_resume;
    c.max_active_batches = section.max_active_batches;
    c.retention = Duration::from_secs(u64::from(section.retention_days) * 24 * 60 * 60);
    c
}

/// The control API dispatcher: off unless `[automation] enabled = true`; then it opens
/// `automation.db` and validates `input_dirs`. With `[batch] enabled` the batch service
/// starts over the built engine (it recovers the journal's unfinished batches, paused,
/// unless `auto_resume`) and the `batch.*` methods are registered; the flow methods are
/// registered by the automation module.
async fn build_dispatcher(
    config: &Config,
    manager: &Manager,
) -> Result<
    (
        crate::api::Dispatcher,
        Option<Arc<crate::batch_service::BatchService>>,
        Option<Arc<crate::automation::Automation>>,
    ),
    String,
> {
    let version = env!("CARGO_PKG_VERSION");
    if !config.automation.enabled {
        return Ok((crate::api::Dispatcher::disabled(version), None, None));
    }
    let inputs = crate::config::input_dirs(config).map_err(|e| e.to_string())?;
    let db = Arc::new(
        reyin::automation::store::AutomationDb::open_in(&config.data_dir)
            .map_err(|e| format!("automation store: {e}"))?,
    );
    let mut registry = crate::api::Registry::new();
    let mut service = None;
    if config.batch.enabled {
        let batch_config = batch_config(&config.batch);
        let started = crate::batch_service::BatchService::start(
            manager.clone(),
            crate::batch_service::Settings {
                config: batch_config,
                data_dir: config.data_dir.clone(),
                tick: crate::batch_service::DEFAULT_TICK,
            },
        )
        .await
        .map_err(|e| format!("batch service: {}", e.code().as_str()))?;
        let summary = started.recovery();
        tracing::info!(
            loaded = summary.loaded,
            failed = summary.failed,
            deferred = summary.deferred,
            auto_resume = config.batch.auto_resume,
            "batch service started"
        );
        if let Err(e) = crate::batch_methods::register(&mut registry, Arc::clone(&started)) {
            started.shutdown().await;
            return Err(format!("batch methods: {e:?}"));
        }
        service = Some(started);
    }
    // The automation module: the flow engine, the hand-off, the sweep and the listener. It
    // starts with the control API and stops before the batch service.
    let automation = match crate::automation::Automation::start(
        config,
        Arc::clone(&db),
        manager,
        service.clone(),
    )
    .await
    {
        Ok(a) => a,
        Err(e) => {
            if let Some(s) = &service {
                s.shutdown().await;
            }
            return Err(format!("automation: {e}"));
        }
    };
    let registered = crate::flow_methods::register(&mut registry, &automation)
        .and_then(|()| crate::hooks_methods::register(&mut registry, &automation));
    if let Err(e) = registered {
        automation.shutdown().await;
        if let Some(s) = &service {
            s.shutdown().await;
        }
        return Err(format!("automation methods: {e:?}"));
    }
    Ok((
        crate::api::Dispatcher::enabled(db, inputs, registry, version),
        service,
        Some(automation),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    #[test]
    fn a_service_mode_start_warns_when_ipp_is_on() {
        use crate::config::{Config, ControlMode};
        let mut config = Config::default();
        for (mode, enabled, warns) in [
            (ControlMode::User, true, false),
            (ControlMode::User, false, false),
            (ControlMode::Service, false, false),
            (ControlMode::Service, true, true),
        ] {
            config.control.mode = mode;
            config.ipp.enabled = enabled;
            assert_eq!(
                super::startup_ipp_service_warning(&config).is_some(),
                warns,
                "{mode:?}, ipp {enabled}"
            );
        }
        let warning = super::IPP_SERVICE_MODE_WARNING;
        // the parts a reader acts on; the wording around them may change
        for needle in ["service mode", "enabled = false"] {
            assert!(warning.contains(needle), "warning must mention {needle:?}");
        }
    }

    #[test]
    fn a_start_warns_only_when_pdf_input_is_on() {
        use crate::config::{PdfEngine, PdfSection};
        let section = |input, engine| PdfSection { input, engine };
        assert_eq!(
            super::startup_pdf_warning(&section(false, PdfEngine::Pdfium)),
            None
        );
        assert_eq!(
            super::startup_pdf_warning(&section(true, PdfEngine::Hayro)),
            Some(super::PDF_INPUT_WARNING)
        );
        assert_eq!(
            super::startup_pdf_warning(&section(true, PdfEngine::Pdfium)),
            Some(super::PDFIUM_WARNING)
        );
        for needle in ["daemon user", "no sandbox", "AR-1", "input = false"] {
            assert!(super::PDF_INPUT_WARNING.contains(needle), "{needle:?}");
        }
    }

    #[test]
    fn the_pdfium_warning_keeps_its_security_content() {
        let warning = super::PDFIUM_WARNING;
        for needle in [
            "PDFium",
            "daemon user",
            "crash isolation",
            "not a privilege boundary",
            "AR-1",
            "KNOWN-ISSUES.md",
            "hayro",
        ] {
            assert!(warning.contains(needle), "warning must mention {needle:?}");
        }
    }

    use super::{acquire_instance_lock, ipp_config, make_token, parse_hex_32, workspace_id};

    #[test]
    fn token_is_64_hex_characters() {
        let token = make_token().expect("entropy");
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(token, make_token().expect("entropy"));
    }

    #[test]
    fn parses_a_32_byte_root_key() {
        let text = "00".repeat(32);
        assert_eq!(parse_hex_32(&text).expect("key"), [0u8; 32]);
        assert!(parse_hex_32("00").is_err());
        assert!(parse_hex_32(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn ipp_config_rejects_non_loopback_and_unknown_tls() {
        let mut config = crate::config::Config::default();
        config.ipp.bind = vec!["203.0.113.1:631".parse().unwrap()];
        assert!(ipp_config(&config).is_err());

        config.ipp.bind = vec!["127.0.0.1:631".parse().unwrap()];
        config.ipp.tls.mode = "self-signed".into();
        assert!(ipp_config(&config).is_ok());

        config.ipp.tls.mode = "bogus".into();
        assert!(ipp_config(&config).is_err());
    }

    #[test]
    fn instance_lock_is_exclusive() {
        let dir = std::env::temp_dir().join(format!("reyind-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _held = acquire_instance_lock(&dir).expect("first lock");
        assert!(acquire_instance_lock(&dir).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn workspace_id_parses_or_generates() {
        let mut config = crate::config::Config::default();
        let valid = reyin::sync::ids::WorkspaceId::random().to_string();
        config.hub.workspace_id = Some(valid);
        assert!(workspace_id(&config).await.is_ok());

        config.hub.workspace_id = Some("not-a-ulid".to_string());
        assert!(workspace_id(&config).await.is_err());

        config.hub.workspace_id = None;
        config.data_dir = std::env::temp_dir().join(format!("reyind-wsid-{}", std::process::id()));
        std::fs::create_dir_all(&config.data_dir).unwrap();
        assert!(workspace_id(&config).await.is_ok());
        assert!(config.data_dir.join("hub.workspace-id").exists());
        std::fs::remove_dir_all(&config.data_dir).ok();
    }
}
