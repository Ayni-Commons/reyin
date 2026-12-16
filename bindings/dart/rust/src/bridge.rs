//! Manager registry, owned runtime, callback plumbing and the request/reply bridge
//! shared by the BLE host backend, the DNS-SD registrar and the app key store.
//!
//! The Dart side is a single isolate in practice: callbacks are delivered to the
//! native callback registered at \`reyin_dart_manager_new\` and routed by manager id.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;
use tokio::runtime::{Handle, Runtime};

use crate::error::{GlueError, GlueResult};

/// Callback kinds delivered to Dart.
pub const CALLBACK_RESULT: i32 = 0;
/// A manager event (\`ReyinEvent\` JSON).
pub const CALLBACK_EVENT: i32 = 1;
/// A host BLE request (scan/connect/GATT/write/read/...).
pub const CALLBACK_HOST_REQUEST: i32 = 2;
/// A DNS-SD registrar request.
pub const CALLBACK_NSD_REQUEST: i32 = 3;
/// An app key-store request (load/store/delete).
pub const CALLBACK_KEYSTORE_REQUEST: i32 = 4;
/// A host request that timed out or was cancelled; tear down the native operation.
pub const CALLBACK_HOST_CANCEL: i32 = 5;

/// The Dart callback signature:
/// \`void cb(int32 manager, int32 kind, uint64 request, int32 status, const char* json)\`.
pub type DartCallback = unsafe extern "C" fn(i32, i32, u64, i32, *const std::ffi::c_char);

const MAX_MANAGERS: usize = 16;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONFIG_BYTES: usize = 64 * 1024;

/// Manager construction mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Enabled real transports and drivers.
    System,
    /// The deterministic simulator printer used by tests and examples.
    Simulator,
    /// The host-app BLE backend plus Android USB/SPP providers.
    HostBle,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    data_dir: String,
    mode: Mode,
    #[serde(default)]
    device_name: Option<String>,
    /// PDF input: off by default, because the renderer has no sandbox; when true, hayro
    /// renders PDFs in the app process. The in-app IPP
    /// server advertises PDF only when this is on.
    #[serde(default)]
    pdf_input: bool,
}

/// Providers retained so the Android file-descriptor hooks can register links.
#[derive(Default)]
pub struct Providers {
    /// Android USB provider (host-ble mode).
    #[cfg(target_os = "android")]
    pub usb: Option<Arc<reyin_transport_usb::UsbProvider>>,
    /// Android Bluetooth Classic (SPP) provider (host-ble mode).
    #[cfg(target_os = "android")]
    pub bt: Option<Arc<reyin_transport_bt_classic::BtClassicProvider>>,
}

struct Lifecycle {
    closed: bool,
    in_flight: usize,
}

/// One manager's owned runtime, core manager and callbacks.
pub struct ManagerState {
    /// Stable manager token (positive, never reused).
    pub id: i32,
    /// Retained providers for the Android fd hooks.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub providers: Providers,
    /// Whether the manager uses the host-app mobile backends.
    pub host_mode: bool,
    /// The host BLE connection registry (host mode only).
    pub host_connections: Option<Arc<crate::host::ConnectionRegistry>>,
    /// Data directory (sync store lives below it).
    pub data_dir: std::path::PathBuf,
    /// Sync device name.
    pub device_name: String,
    /// Shared request/reply bridge to Dart.
    pub bridge: Arc<RequestBridge>,
    /// IPP server state (one per manager).
    pub ipp: Mutex<Option<crate::dispatch::IppHandle>>,
    /// Sync client state (one per manager).
    pub sync: Mutex<Option<Arc<crate::syncapi::SyncHandle>>>,
    /// The 6-digit pairing code while a join is in flight.
    pub pairing_code: Mutex<Option<String>>,
    /// Lazily built renderer.
    renderer: OnceLock<Arc<reyin_render::Renderer>>,
    core: Mutex<Option<reyin::Manager>>,
    runtime: Mutex<Option<Runtime>>,
    handle: Handle,
    events: Mutex<Option<tokio::task::JoinHandle<()>>>,
    lifecycle: Mutex<Lifecycle>,
    idle: Condvar,
}

/// Guard tracking one in-flight manager call so free cannot race its callback.
pub struct InFlight {
    state: Arc<ManagerState>,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut lifecycle = self
            .state
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        lifecycle.in_flight = lifecycle.in_flight.saturating_sub(1);
        if lifecycle.in_flight == 0 {
            self.state.idle.notify_all();
        }
    }
}

impl ManagerState {
    /// Spawn one owned task on the manager runtime.
    pub fn spawn(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        self.handle.spawn(future);
    }

    /// The tokio handle of the owned runtime.
    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }

    /// Clone the core manager, failing after shutdown started.
    pub fn core(&self) -> GlueResult<reyin::Manager> {
        self.core
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| GlueError::new("E_CLOSED", "manager is closed"))
    }

    /// The shared bundled-font renderer (created on first use).
    pub fn renderer(&self) -> Arc<reyin_render::Renderer> {
        Arc::clone(self.renderer.get_or_init(|| {
            Arc::new(reyin_render::Renderer::new(reyin_render::FontSet::bundled()))
        }))
    }

    /// Emit one callback to Dart.
    pub fn emit(&self, kind: i32, request_id: u64, status: i32, json: &str) {
        self.bridge.emit(kind, request_id, status, json);
    }

    /// Admit one call; fails once dispose started.
    pub fn begin_call(self: &Arc<Self>) -> GlueResult<InFlight> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if lifecycle.closed {
            return Err(GlueError::new("E_CLOSED", "manager is closed"));
        }
        lifecycle.in_flight += 1;
        drop(lifecycle);
        Ok(InFlight {
            state: Arc::clone(self),
        })
    }

    /// Wait until no calls remain, then refuse new ones.
    ///
    /// The in-flight guard is dropped only after the result callback runs, so a
    /// dispose issued right after a completed call waits here instead of racing the
    /// callback. The wait is bounded; a call that never returns still yields the
    /// retryable busy error.
    pub fn begin_free(self: &Arc<Self>) -> GlueResult<()> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if lifecycle.closed {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        while lifecycle.in_flight > 0 {
            let now = Instant::now();
            if now >= deadline {
                return Err(GlueError::busy("manager still has calls in flight"));
            }
            let (guard, timeout) = self
                .idle
                .wait_timeout(lifecycle, deadline.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner);
            lifecycle = guard;
            if timeout.timed_out() && lifecycle.in_flight > 0 {
                return Err(GlueError::busy("manager still has calls in flight"));
            }
        }
        lifecycle.closed = true;
        Ok(())
    }

    /// Stop every owned task and the core manager, then release the runtime.
    pub fn finish_free(&self) {
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(runtime) = &runtime {
            if let Some(task) = self
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                task.abort();
                let _ = runtime.block_on(task);
            }
            if let Some(sync) = self
                .sync
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                runtime.block_on(sync.stop());
            }
            if let Some(ipp) = self
                .ipp
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                let _ = runtime.block_on(ipp.server.stop());
            }
            self.bridge.shutdown();
            if let Some(core) = self
                .core
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                let _ = runtime.block_on(core.shutdown());
            }
        }
        if let Some(runtime) = runtime {
            runtime.shutdown_timeout(Duration::from_secs(5));
        }
    }

    fn start_events(self: &Arc<Self>) -> GlueResult<()> {
        let mut receiver = self.core()?.events();
        let state = Arc::downgrade(self);
        let task = self.handle.spawn(async move {
            loop {
                let Some(state) = state.upgrade() else {
                    break;
                };
                match receiver.recv().await {
                    Ok(event) => {
                        if let Ok(json) = serde_json::to_string(&event) {
                            state.emit(CALLBACK_EVENT, 0, 0, &json);
                        }
                    }
                    // A lagged bounded receiver drops the oldest events; the
                    // subscription stays open. Documented in the Dart spec.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        *self.events.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        Ok(())
    }
}

static REGISTRY: LazyLock<Mutex<HashMap<i32, Arc<ManagerState>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_MANAGER: AtomicU64 = AtomicU64::new(1);

fn register(state: Arc<ManagerState>) -> GlueResult<()> {
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    if registry.len() >= MAX_MANAGERS {
        return Err(GlueError::busy("too many live managers"));
    }
    if registry.contains_key(&state.id) {
        return Err(GlueError::internal("manager id collision"));
    }
    registry.insert(state.id, state);
    Ok(())
}

/// Look up a live manager token.
pub fn lookup(id: i32) -> GlueResult<Arc<ManagerState>> {
    REGISTRY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&id)
        .cloned()
        .ok_or_else(|| GlueError::new("E_INVALID_DOCUMENT", "unknown manager handle"))
}

/// Remove a manager token after its cleanup finished.
pub fn unregister(id: i32) -> Option<Arc<ManagerState>> {
    REGISTRY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&id)
}

/// Construct a manager from the Dart config JSON.
pub fn create(callback: DartCallback, config_json: &str) -> GlueResult<Arc<ManagerState>> {
    if config_json.len() > CONFIG_BYTES {
        return Err(GlueError::new(
            "E_DOCUMENT_TOO_LARGE",
            "config JSON exceeds 64 KiB",
        ));
    }
    let config: Config =
        serde_json::from_str(config_json).map_err(|_| GlueError::invalid("config JSON"))?;
    if config.data_dir.is_empty() || config.data_dir.contains('\0') {
        return Err(GlueError::invalid("config dataDir"));
    }
    {
        let registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
        if registry.len() >= MAX_MANAGERS {
            return Err(GlueError::busy("too many live managers"));
        }
    }
    let raw_id = NEXT_MANAGER.fetch_add(1, Ordering::SeqCst);
    if raw_id == 0 || raw_id > i32::MAX as u64 {
        return Err(GlueError::internal("manager id space exhausted"));
    }
    let id = raw_id as i32;
    let bridge = Arc::new(RequestBridge::new(id, callback));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("reyin-dart")
        .enable_all()
        .build()
        .map_err(|_| GlueError::internal("failed to start the Reyin runtime"))?;
    let handle = runtime.handle().clone();
    #[allow(unused_mut)]
    let mut providers = Providers::default();
    let host_mode = config.mode == Mode::HostBle;
    let mut host_connections: Option<Arc<crate::host::ConnectionRegistry>> = None;
    let builder = match config.mode {
        Mode::Simulator => {
            let device = reyin::sim::SimDevice::new(
                reyin::sim::Emulator::Zpl,
                "zebra-zd421-203",
                "dart-simulator",
            );
            let provider = reyin::sim::SimProvider::new();
            let _ = provider.add(device);
            let mut builder = reyin::Manager::builder()
                .data_dir(&config.data_dir)
                .transport(Arc::new(provider));
            for driver in reyin::Drivers::all() {
                builder = builder.driver(driver);
            }
            builder
        }
        Mode::System => reyin::manager().data_dir(&config.data_dir),
        Mode::HostBle => {
            let host = crate::host::DartHostBle::new(Arc::clone(&bridge));
            host_connections = Some(host.connections());
            let adapter: Arc<dyn reyin_transport_ble::HostBle> = Arc::new(host);
            let backend = reyin_transport_ble::HostBackend::new(adapter);
            let ble = reyin_transport_ble::BleProvider::with_backend(Arc::new(backend));
            #[allow(unused_mut)]
            let mut builder = reyin::Manager::builder()
                .data_dir(&config.data_dir)
                .transport(Arc::new(ble));
            // Android reaches USB and Classic SPP through registered file descriptors;
            // iOS has no such host links (BLE only) and Apple's Metal-free build of the
            // USB crate is not portable, so those providers are Android-only.
            #[cfg(target_os = "android")]
            {
                let usb = Arc::new(reyin_transport_usb::UsbProvider::new());
                let bt = Arc::new(reyin_transport_bt_classic::BtClassicProvider::new());
                providers.usb = Some(Arc::clone(&usb));
                providers.bt = Some(Arc::clone(&bt));
                builder = builder.transport(usb).transport(bt);
            }
            for driver in reyin::Drivers::all() {
                builder = builder.driver(driver);
            }
            builder
        }
    };
    let builder = if config.pdf_input {
        builder.pdf_backend(Arc::new(reyin::pdf::hayro::HayroBackend))
    } else {
        builder
    };
    let core = runtime
        .block_on(builder.runtime(handle.clone()).build())
        .map_err(GlueError::from)?;
    let state = Arc::new(ManagerState {
        id,
        providers,
        host_mode,
        host_connections,
        data_dir: std::path::PathBuf::from(&config.data_dir),
        device_name: config
            .device_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "reyin-device".to_string()),
        bridge,
        ipp: Mutex::new(None),
        sync: Mutex::new(None),
        pairing_code: Mutex::new(None),
        renderer: OnceLock::new(),
        core: Mutex::new(Some(core)),
        runtime: Mutex::new(Some(runtime)),
        handle,
        events: Mutex::new(None),
        lifecycle: Mutex::new(Lifecycle {
            closed: false,
            in_flight: 0,
        }),
        idle: Condvar::new(),
    });
    register(Arc::clone(&state))?;
    state.start_events()?;
    Ok(state)
}

struct RequestInner {
    manager_id: i32,
    callback: DartCallback,
    next_request: AtomicU64,
    closed: AtomicBool,
    pending_async: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Reply>>>,
    pending_sync: Mutex<HashMap<u64, std::sync::mpsc::SyncSender<Reply>>>,
}

type Reply = Result<serde_json::Value, reyin_model::transport::TransportError>;

/// Duplex request/reply bridge from Rust host hooks to the Dart/native host.
pub struct RequestBridge {
    inner: Arc<RequestInner>,
}

impl RequestBridge {
    /// Build a bridge for one manager.
    pub fn new(manager_id: i32, callback: DartCallback) -> Self {
        Self {
            inner: Arc::new(RequestInner {
                manager_id,
                callback,
                next_request: AtomicU64::new(1),
                closed: AtomicBool::new(false),
                pending_async: Mutex::new(HashMap::new()),
                pending_sync: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Deliver one callback; a panicking callback is contained.
    ///
    /// The callback JSON is an owned allocation transferred to the receiver, which
    /// releases it with `reyin_dart_string_free`. This is required because the Dart
    /// callback is asynchronous (NativeCallable.listener): a borrowed stack buffer
    /// would be invalid by the time Dart reads it.
    #[allow(unsafe_code)]
    pub fn emit(&self, kind: i32, request_id: u64, status: i32, json: &str) {
        let pointer = crate::api::callback_payload(json);
        if pointer.is_null() {
            return;
        }
        let callback = self.inner.callback;
        let manager = self.inner.manager_id;
        // SAFETY: the callback pointer was supplied by the unique caller of
        // manager_new; it must be a valid C function for the manager lifetime.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            callback(manager, kind, request_id, status, pointer);
        }));
    }

    /// Send one request to the host and await its completion.
    pub async fn request(
        &self,
        kind: i32,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, reyin_model::transport::TransportError> {
        use reyin_model::transport::TransportError;
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(TransportError::Gone);
        }
        let request_id = self
            .inner
            .next_request
            .fetch_add(1, Ordering::SeqCst)
            .max(1);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.inner
            .pending_async
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(request_id, sender);
        self.emit(kind, request_id, 0, &payload.to_string());
        match tokio::time::timeout(REQUEST_TIMEOUT, receiver).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(TransportError::Gone),
            Err(_) => {
                self.inner
                    .pending_async
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&request_id);
                self.emit(CALLBACK_HOST_CANCEL, request_id, 0, "{}");
                Err(TransportError::Timeout)
            }
        }
    }

    /// Send one request and block for its completion (the app key store is sync).
    pub fn request_sync(
        &self,
        kind: i32,
        payload: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, reyin_model::transport::TransportError> {
        use reyin_model::transport::TransportError;
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(TransportError::Gone);
        }
        let request_id = self
            .inner
            .next_request
            .fetch_add(1, Ordering::SeqCst)
            .max(1);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        self.inner
            .pending_sync
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(request_id, sender);
        self.emit(kind, request_id, 0, &payload.to_string());
        match receiver.recv_timeout(timeout) {
            Ok(reply) => reply,
            Err(_) => {
                self.inner
                    .pending_sync
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&request_id);
                Err(TransportError::Timeout)
            }
        }
    }

    /// Complete a pending request; stale/duplicate completions are rejected.
    pub fn complete(&self, request_id: u64, status: i32, json: &str) -> GlueResult<()> {
        use reyin_model::transport::TransportError;
        let reply: Reply = if status == 0 {
            serde_json::from_str(json)
                .map_err(|_| reyin_model::transport::TransportError::Unsupported)
        } else {
            Err(match status {
                1 => TransportError::Timeout,
                2 => TransportError::Gone,
                3 => TransportError::Busy("host reported busy".to_string()),
                4 => TransportError::Permission(reyin_model::transport::PermissionKind::Bluetooth),
                5 => TransportError::Pipe("host reported an internal failure".to_string()),
                _ => return Err(GlueError::invalid("host reply status")),
            })
        };
        if let Some(sender) = self
            .inner
            .pending_async
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&request_id)
        {
            let _ = sender.send(reply);
            return Ok(());
        }
        if let Some(sender) = self
            .inner
            .pending_sync
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&request_id)
        {
            let _ = sender.send(reply);
            return Ok(());
        }
        Err(GlueError::invalid("request id"))
    }

    /// Reject every pending request; no callback may run after this returns.
    pub fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.inner
            .pending_async
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.inner
            .pending_sync
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}
